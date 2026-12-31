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
checks the streamed reply and terminal result over the stdio bridge.

The default command displays help. The image runs as UID/GID 10001 and
uses a private home under `/data`. Use a dedicated local volume. Avoid host
home directories, credentials in build contexts and engine sockets.

## Run a bridge

This image includes the CLI with its `network` feature. To connect an existing
stdio client to an authorized remote harness, put the reviewed client and
bearer files from the [network guide](NETWORK.md#connect-a-client) in the
volume. Use paths inside the container, such as `/data/client.json`. Use
`wss` with TLS outside loopback. Preserve stdin without allocating a terminal.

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
