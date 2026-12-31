# Run ACP in a container

From the repository root, build the Linux image with Docker or Podman and
check it using disposable, network-isolated state.

```sh
engine=docker  # or podman
image=localhost/soulsteads-acp:local
"$engine" build -t "$image" .
sh scripts/smoke-container.sh "$engine" "$image"
volume=soulsteads-acp-data
"$engine" volume create "$volume"
```

The smoke test checks that the installed client rejects a wrong bearer and
completes one authenticated WebSocket prompt against a local fixture. It
checks the streamed reply and terminal result over the stdio bridge. The full
Docker and Podman matrix runs with the manually dispatched **Rust CI** workflow
for release-candidate qualification, not on every routine pull request.

The default command displays help. The image runs as UID/GID 10001 and
uses a private home under `/data`. Use a dedicated local volume. Avoid host
home directories, credentials in build contexts and engine sockets.

## Run a bridge

This image includes the CLI with its `network` feature. To connect an existing
stdio client to an authorized remote harness, first provision its private
configuration and bearer in the fresh named volume. Obtain the bearer file
from the operator through a private channel. Replace the example endpoint
and the local bearer-file path below; the bearer goes through stdin, not a
command-line argument or environment variable.

```sh
"$engine" run --rm -i --network none --read-only --tmpfs /tmp --cap-drop ALL \
  --security-opt no-new-privileges --mount "type=volume,source=$volume,target=/data" \
  --entrypoint sh "$image" \
  -ec 'umask 077; set -C; cat > /data/client.json' <<'JSON'
{"endpoint":"wss://acp.example.test:7413/acp","token_file":"/data/bearer"}
JSON
"$engine" run --rm -i --network none --read-only --tmpfs /tmp --cap-drop ALL \
  --security-opt no-new-privileges --mount "type=volume,source=$volume,target=/data" \
  --entrypoint sh "$image" \
  -ec 'umask 077; set -C; cat > /data/bearer' < "$HOME/.private/acp-client.bearer"
```

Both writes run as the image's UID/GID 10001 with mode `0600` and refuse
existing files. A named volume alone does not provision them. Use a fresh
volume for this setup; inspect a failed or partial setup before retrying.
The [network guide](NETWORK.md#connect-a-client) documents the client schema
and optional private CA file; its path must likewise be inside the container.
Use `wss` with TLS outside loopback. Preserve stdin without allocating a terminal.

```sh
"$engine" run --rm -i --read-only --tmpfs /tmp -v "$volume:/data" "$image" \
  connect --config /data/client.json
```

A server also needs a reviewed agent executable available in its own image,
a private server configuration and a dedicated workspace. The standalone image
contains no agent or credentials. The combined suite includes Harness.
[Server setup](NETWORK.md#serve-a-fixed-harness-profile) documents the authority
you grant by selecting a program and any environment variables to pass through.
Do not publish plaintext listeners beyond loopback.
