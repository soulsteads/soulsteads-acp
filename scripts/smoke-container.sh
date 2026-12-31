#!/bin/sh
# shellcheck disable=SC2016 # Run quoted commands inside the image.
# Run the installed CLI against disposable private state with no external network.
set -eu
engine=${1:-docker}
image=${2:-localhost/soulsteads-acp:smoke}
suffix=$(od -An -N 8 -tx1 /dev/urandom | tr -d " \n")
volume=$("$engine" volume create "soulsteads-smoke-$suffix")
trap '"$engine" volume rm "$volume" >/dev/null' EXIT
run() {
    "$engine" run --rm --network none --read-only --tmpfs /tmp --cap-drop ALL \
        --security-opt no-new-privileges --mount "type=volume,source=$volume,target=/data" "$@"
}
run --entrypoint sh "$image" -ec '
    test "$(id -u)" = 10001 && test -w /data && test -r /usr/share/doc/soulsteads-acp/NOTICE
'
run "$image" --version
# Exercise the documented stdin-based private provisioning in the fresh volume.
run -i --entrypoint sh "$image" -ec 'umask 077; set -C; cat > /data/client.json' <<'JSON'
{"endpoint":"ws://127.0.0.1:17413/acp","token_file":"/data/bearer"}
JSON
head -c 32 /dev/urandom | od -An -tx1 | tr -d " \n" |
    run -i --entrypoint sh "$image" -ec 'umask 077; set -C; cat > /data/bearer'
run --entrypoint sh "$image" -ec '
    for file in /data/client.json /data/bearer; do
        test "$(stat -c "%u:%g:%a:%h" "$file")" = 10001:10001:600:1
    done
'
if printf "%s\n" "replacement must not be written" |
    run -i --entrypoint sh "$image" -ec 'umask 077; set -C; cat > /data/client.json' >/dev/null 2>&1; then
    echo "Provisioning replaced an existing client config" >&2
    exit 1
fi
if printf "%s\n" "replacement must not be written" |
    run -i --entrypoint sh "$image" -ec 'umask 077; set -C; cat > /data/bearer' >/dev/null 2>&1; then
    echo "Provisioning replaced an existing bearer" >&2
    exit 1
fi
run --entrypoint sh "$image" -ec '
    umask 077
    printf "%s\n" "not a JSON document" > /data/server.json
'
if run "$image" serve --config /data/server.json >/dev/null 2>&1; then
    echo "Invalid server configuration was accepted" >&2
    exit 1
fi
run -i --entrypoint bash "$image" -se <<'CONTAINER'
set -euo pipefail
umask 077
printf '%064d\n' 0 > /data/wrong-bearer
cat > /data/fixture-acp <<'FIXTURE'
#!/bin/sh
set -eu
: > /data/fixture-started
while IFS= read -r line; do
    case "$line" in
        *'"method":"initialize"'*)
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
            ;;
        *'"method":"session/new"'*)
            printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"fixture-session"}}'
            ;;
        *'"method":"session/prompt"'*)
            printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fixture-session","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"container ACP fixture"}}}}'
            printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
            ;;
        *) exit 2 ;;
    esac
done
FIXTURE
chmod 0700 /data/fixture-acp
printf '%s\n' '{"listen":"127.0.0.1:17413","token_file":"/data/bearer","workspace":"/data/workspace","program":"/data/fixture-acp"}' > /data/server.json
printf '%s\n' '{"endpoint":"ws://127.0.0.1:17413/acp","token_file":"/data/wrong-bearer"}' > /data/wrong-client.json
soulsteads-acp serve --config /data/server.json &
listener=$!
client=
cleanup() {
    if [ -n "$client" ]; then
        kill "$client" 2>/dev/null || true
        wait "$client" 2>/dev/null || true
    fi
    kill "$listener" 2>/dev/null || true
    wait "$listener" 2>/dev/null || true
}
trap cleanup EXIT
for attempt in 1 2 3 4 5; do
    if (exec 3<>/dev/tcp/127.0.0.1/17413) 2>/dev/null; then break; fi
    if [ "$attempt" = 5 ]; then echo "ACP listener did not start" >&2; exit 1; fi
    sleep 1
done
if timeout 5 soulsteads-acp connect --config /data/wrong-client.json </dev/null > /tmp/wrong-acp.log 2>&1; then
    echo "ACP accepted the wrong bearer" >&2
    exit 1
fi
grep -F 'ACP network handshake failed' /tmp/wrong-acp.log >/dev/null
test ! -e /data/fixture-started

coproc ACP_CLIENT { timeout --kill-after=2 20 soulsteads-acp connect --config /data/client.json; }
client=$ACP_CLIENT_PID
input=${ACP_CLIENT[1]}
output=${ACP_CLIENT[0]}
send() { printf '%s\n' "$1" >&"$input"; }
expect() {
    local reply
    if ! IFS= read -r -t 5 reply <&"$output" ||
        ! printf '%s\n' "$reply" | grep -F "$1" >/dev/null; then
        printf 'Missing expected ACP fixture reply: %s\n' "$1" >&2
        return 1
    fi
}
send '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}'
expect '"protocolVersion":1'
send '{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/data/workspace","mcpServers":[]}}'
expect '"sessionId":"fixture-session"'
send '{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"fixture-session","prompt":[{"type":"text","text":"Check the installed ACP bridge."}]}}'
expect '"text":"container ACP fixture"'
expect '"stopReason":"end_turn"'
exec {input}>&-
wait "$client"
client=
test -f /data/fixture-started
printf '%s\n' 'Verified authenticated ACP WebSocket and stdio round trip.'
CONTAINER
