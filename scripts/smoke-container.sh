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
run --entrypoint sh "$image" -ec '
    umask 077
    printf "%s\n" "not a JSON document" > /data/server.json
'
if run "$image" serve --config /data/server.json >/dev/null 2>&1; then
    echo "Invalid server configuration was accepted" >&2
    exit 1
fi
run --entrypoint sh "$image" -ec '
    umask 077
    head -c 32 /dev/urandom | od -An -tx1 | tr -d " \n" > /data/bearer
    printf "%s\n" "{\"listen\":\"127.0.0.1:17413\",\"token_file\":\"/data/bearer\",\"workspace\":\"/data/workspace\",\"program\":\"/usr/bin/false\"}" > /data/server.json
    soulsteads-acp serve --config /data/server.json &
    listener=$!
    trap "kill $listener 2>/dev/null || true" EXIT
    for _ in 1 2 3 4 5; do
        if bash -c "exec 3<>/dev/tcp/127.0.0.1/17413" 2>/dev/null; then exit 0; fi
        sleep 1
    done
    exit 1
'
