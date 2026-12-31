# Network ACP

Use network ACP when a client cannot launch the agent directly on the same
machine. Choose a [multi-backend service](SERVICE.md) for live switching,
direct stdio hosting, Agent Messaging and A2A tasks. The single-profile
configuration below runs one trusted harness in a fixed workspace.

| Goal | Path |
| --- | --- |
| Serve one fixed native agent | [Serve a fixed harness profile](#serve-a-fixed-harness-profile) |
| Use authenticated HTTP/2 instead of WebSocket | [Serve Streamable HTTP](#serve-streamable-http-on-the-same-listener) |
| Run the qualified OpenCode native adapter | [OpenCode native API](#opencode-native-api) |
| Offer exact, operator-approved session commands | [Normalized session commands](#normalized-session-commands) |
| Attach an existing stdio or typed Rust caller | [Connect a client](#connect-a-client) |

A local stdio caller needs neither a bearer nor a listener; see the
[local client guide](CLIENT-GUIDE.md). Remote authentication is not a sandbox
or a grant to use arbitrary workspaces, models or tools.

Use the [native release packages](RELEASES.md), or install the standalone ACP binary from a reviewed Unix checkout with
`cargo install --locked --path . --features network`. From a checkout you
can also run `cargo build --locked --features network --bin soulsteads-acp`.
The Rust library without this feature keeps its local stdio interface.

## Serve a fixed harness profile

**Before you start:**

- Select the trusted harness executable, canonical workspace and private
  agent profile.
- Prepare a private bearer file and, for TLS, the certificate chain and key.
  Give the intended client its bearer through a separate private file.
- Decide the tool, approval and process-containment policy before the
  listener starts.

Run `soulsteads-acp serve --config /srv/private/server.json` with this
operator-owned JSON file. Use absolute paths for the configuration, executable,
workspace, token, certificates and key. The configuration is an owner-only
regular file located outside the workspace.

```json
{
  "listen": "127.0.0.1:7413",
  "token_file": "/srv/private/acp.bearer",
  "workspace": "/srv/workspaces/review",
  "program": "/opt/soulsteads/bin/soulsteads-harness",
  "args": [
    "--config", "/srv/private/harness.toml",
    "--home", "/srv/private/harness-state",
    "acp"
  ],
  "env": {},
  "pass_env": [],
  "allow_approval": false,
  "tls": {
    "cert_file": "/srv/private/acp-chain.pem",
    "key_file": "/srv/private/acp-key.pem"
  }
}
```

The sample selects the native Soulsteads Harness. An installed ACP adapter
can be used instead. Select the harness's own trusted profile and authentication,
tool policy, workspace policy, and containment before starting. The executable
must be outside the workspace. The child is run directly with a cleared
environment. Use `env` for nonsecret overrides and `pass_env` for specific
variables already present in the service environment. Keep credentials out of
the JSON, arguments and source control.

Use `wss://host:7413/acp` for TLS. The key and bearer are owned by the
service user, mode `0400` or `0600`, with one filesystem link and outside
the workspace. The bearer file contains 32 to 128 bearer characters and may
end with a newline. Give the client the intended bearer through its own
private file. Supply a certificate chain valid for the DNS name or IP used by
the client. Omit `tls` only for explicit plaintext loopback use. A WebSocket
upgrade sends the bearer as the HTTP `Authorization` header. The endpoint
rejects query strings and browser Origin headers. An `Acp-Connection-Id`
identifies one upgrade and carries no authority.

Each harness receives one ACP session per connection at the exact canonical
workspace. It can stream updates and request permission from the client. The
wrapper offers one-time deny and, when `allow_approval` is explicitly enabled,
one-time allow. The harness policy still decides when a request is needed and
which operations are allowed. Client-provided MCP, external content references,
additional workspace paths, and client filesystem or terminal callbacks are
unavailable on this profile. Inline images depend on advertised harness support.
The wrapper checks the negotiated image capability before forwarding any image
block. It supports text and negotiated inline images on this restricted ACP v1
profile.

### Serve Streamable HTTP on the same listener

Set top-level `"streamable_http": true` in the server JSON with TLS configured.
The HTTPS endpoint is `https://host:7413/acp` over negotiated HTTP/2. The
existing `wss://host:7413/acp` remains available on the same TLS listener
over HTTP/1.1. Both use the existing bearer and native child policy. This
feature is off by default and requires TLS, including on loopback.

The ACP Streamable HTTP transport proposal uses an initialize POST, one
connection SSE stream, one session SSE stream and individual POSTs for
requests and callbacks. Authenticated DELETE closes the connection. Opening
a second stream for either scope is refused. Every operation checks the
bearer, and POST is accepted only into a bounded, exact connection/session
route. HTTP 202 acknowledges admission. ACP responses arrive on the owning
SSE stream and match the outbound request ID by type and value. Initialize
returns its result as JSON. Connection SSE carries replies to connection
requests, including `session/new`. Session SSE carries replies to session
requests and the attached session's `session/update` and
`session/request_permission` frames. The shipped client checks the stream,
attached session ID, and permission callback ID before forwarding ACP traffic.

The listener supports the official Rust 5.9 callback shape, which omits the
session header. Only the exact live, typed permission request in that
authenticated connection can be answered this way. Any supplied session
header must match. The session must have been created over this HTTP
connection. HTTP and WebSocket connection IDs are distinct.

Open the connection SSE stream within ten seconds of initialization. Closing
either subscribed stream ends the attachment and settles its child. A short
acknowledgement window lets clients issue their closing DELETE after dropping
SSE. It cannot reopen a stream or dispatch work. There is no SSE event replay
or automatic recovery. Single-program profiles
cannot reopen saved sessions. A [named profile with reattachment enabled](SERVICE.md#reopen-a-session-after-a-disconnect)
accepts `session/load` or `session/resume` on the connection stream before
attaching a session. Send the original ID in the parameters and omit the
session header for this request. If a successful load includes history, its
`session/update` notifications arrive on the connection stream before the
load response. Subscribe to the session stream after that response.
Use a qualified HTTP/2 client with a CA that authenticates this listener.

Remote mode and string configuration controls require a separate operator
allowlist. For example, `"controls":{"modes":["plan"],"config_options":{"effort":["low"]}}`
makes these exact native values available only when the harness offers them.
Choose entries that fit the profile's account, model, and security policy.
The defaults remove remote configurability. A mode catalogue or a select setting
is omitted if its actual current value cannot appear in the permitted choices.
The wrapper does not substitute a different current value. Full native
configuration snapshots replace the allowed choices and take effect on the next
request. A native current-mode notification can suspend mode changes if its
value is outside the published catalogue. It cannot add a choice. Mode changes,
configuration changes and prompts are serial within a connection.

### OpenCode native API

The installed network binary includes an adapter for OpenCode 2.6.4. It owns
one OpenCode `serve` process per session and translates the authenticated
native REST API and its event stream into ACP. The same adapter works over
local stdio, WSS and Streamable HTTP. Use
`soulsteads-acp opencode --config /srv/private/opencode-adapter.json`
as a local ACP executable, or set the network server's `program` to the
absolute path to `soulsteads-acp` and use these settings.

```json
{
  "args": ["opencode", "--config", "/srv/private/opencode-adapter.json"],
  "allow_approval": true,
  "controls": {
    "normalized_commands": true,
    "modes": ["build", "plan"],
    "config_options": {"model": ["review-provider/review-model"]},
    "native_commands": ["review-summary"]
  }
}
```

Use the same canonical workspace in the network server file and the private
adapter file.

```json
{
  "program": "/opt/opencode/2.6.4/opencode",
  "workspace": "/srv/workspaces/review",
  "profile": "/srv/private/opencode",
  "models": ["review-provider/review-model"],
  "modes": ["build", "plan"],
  "commands": ["review-summary"]
}
```

The operator owns the profile directory, mode `0700`, and its native
`opencode.json`, mode `0400` or `0600`. Place the native provider settings
and any supported login references in that private profile. The adapter
sets the child's home to that directory and places its XDG configuration,
cache, data and state in the corresponding `config`, `cache`, `data`,
and `state` subdirectories. The installed executable and profile are outside
the workspace. The profile selects the provider's tool policy and the
operator supplies OS containment. Use a dedicated native profile for each
trust boundary.

The first model and mode entries are selected when a session is created.
Available options must also be advertised by the native server. Remote
clients receive the intersection with the network profile's controls.
The optional `commands` list selects reviewed argument-free commands defined
under `command` in the private `opencode.json`. Each command uses the session's
model and primary agent. A native command template may use inference.
It must have a native command entry and complete in the same session.

Each session uses an OpenCode database in memory and a generated native
server password separate from the network bearer. This profile supports
fresh sessions, text prompts, typed mode/model selection, and one-time
permission decisions on exact paths inside the workspace. Configure
OpenCode to ask for the reads that require an ACP approval. Other kinds
of native permission requests receive a rejection. A refused native
read and an explicit cancel can both interrupt execution in OpenCode.
The ACP result distinguishes `refusal` from `cancelled` and reports the
native outcome in `_meta["soulsteads-acp/opencode"]`.

The adapter confirms cancellation and completion against the live native
session and its recorded messages. If the native turn loses its stream or
its completion cannot be confirmed, the connection ends with the original
turn unresolved. A fresh connection creates fresh native state.

[OpenCode server documentation](https://opencode.ai/docs/server/)

### Normalized session commands

Enable the optional command interface with `"normalized_commands": true`
inside `controls`. It uses the ordinary ACP per-session
`available_commands_update` notification and a single text block in
`session/prompt`. The wrapper updates the catalogue when the native settings
or command list changes. Profiles without the option keep their existing ACP
behavior.

| Command | Behavior |
| --- | --- |
| `/help` | Lists the current session commands. |
| `/status` | Reports observed ACP activity and the latest native turn result, if any. |
| `/model` or `/model EXACT_ID` | Lists values or selects an offered model from the existing operator allowlist through `session/set_config_option`. |
| `/mode` or `/mode EXACT_ID` | Lists values or selects an offered mode from the existing operator allowlist through `session/set_mode`. |
| `/cancel` | Requests cancellation of this session's active turn. The original turn result is the confirmation. |

Use lowercase exact names and a single line with ordinary ASCII spaces.
Control characters, Unicode line or space separators, and invisible formatting
inside a command are refused. For literal slash text, put it
in prose or quote it, for example `Explain "/retry"`. Unknown bare commands
and unsupported reserved commands are refused before inference. There are no
implicit aliases. Normalized names take precedence over native names.

An operator can add qualified native commands to
`"native_commands": ["session"]` inside `controls`. Such an exact,
argument-free command is forwarded only when the bound adapter currently
advertises it without an input descriptor. Duplicate descriptors for a name
make that command unavailable. For example, the Pi adapter implements `/session` with a native
statistics request. Only enable commands whose behavior you have verified
for your configured adapter and version. `/retry` stays unavailable through
this interface until same-session recovery with native receipts is qualified.
On a single-program profile, no command creates a new session or automatically repeats a lost request.

Idle local command results have text updates and a normal ACP prompt result.
For a client that supports concurrent requests, control responses during a
turn carry the message in the prompt result's
`_meta["soulsteads-acp/control"].message` field, keeping that text out of the
running turn's stream. Most typed clients should use the ordinary
`session/cancel` notification to interrupt their active prompt and wait
for its terminal result. Existing typed config, mode and cancellation
controls remain available where the adapter and profile permit them.

## Disconnect, cancellation and recovery

Run the service as a dedicated user with access confined to the selected
profile and workspace. A process group gives ordinary Unix descendant cleanup
on disconnect, while full containment of a child that deliberately leaves its
group requires operator-provided OS isolation. Clients of one bearer share
the profile's workspace and effects, so provision separate user/profile/workspace
scopes for different trust boundaries. A disconnect closes the child and waits
for group teardown. The wrapper closes the child's stdin and allows up to twelve
seconds for cooperative shutdown, draining trailing output during that window.
This lets a harness stop its own tools and finish writing its records. The
wrapper then signals only the process group it created and waits for its direct
child. For tools running separately, the harness or the operator's isolation
must provide cleanup. An interrupted operation may already have taken effect.
### Interpret a connection ending

| Observation | Client behavior |
| --- | --- |
| Orderly remote WebSocket shutdown | Remote sends a closing frame; an idle WSS bridge exits cleanly. |
| Remote HTTPS event stream ends while idle | Bridge exits with `ACP HTTPS event stream ended`. SSE EOF alone cannot establish an orderly remote shutdown. |
| One HTTPS stream ends cleanly with a reply pending on the other | Client stops sending requests and briefly drains the remaining stream. It delivers a buffered reply only when the remaining stream ends cleanly and all outstanding replies arrive. No permission decisions are sent during the drain; it cannot recover a lost reply. |
| Local stdin closes on an idle bridge | Closes WSS or completes authenticated HTTPS DELETE for an initialized connection. |
| Remote close with an unanswered request | Reports unknown outcome; emits no ACP terminal reply for the request. |

Reconnect negotiates a fresh ACP connection. The single-program profile advertises
neither loading nor resuming saved sessions. No prompt or permission is replayed.
Inspect actual effects before making another request.

## Connect a client

Native ACP WebSocket clients can dial the endpoint directly. For a stdio-only
caller, set its ACP executable to `/opt/soulsteads/bin/soulsteads-acp` and its
arguments to `connect --config /srv/private/client.json`. Set the caller's ACP
workspace to the same canonical path passed to the server. The bridge writes
only ACP JSON-RPC frames to stdout.

```json
{
  "endpoint": "wss://acp.example.test:7413/acp",
  "token_file": "/srv/private/review-client.bearer",
  "ca_file": "/srv/private/review-ca.pem"
}
```

A custom `ca_file` selects private trust roots. Omit it for public Web PKI.
Both cases verify the TLS hostname or IP against the server certificate.
An `https://` endpoint selects Streamable HTTP with required h2 ALPN for
either the typed client or the `connect` bridge. An explicit `wss://` selects
WebSocket. Neither scheme retries requests or falls back to the other.
For a bridge whose caller and server use different fixed workspace paths, an
explicit `"workspace_alias":{"local":"/bridge/work","remote":"/srv/workspaces/review"}`
rewrites only that exact ACP cwd. It does not mount or copy files, rewrite
tool output paths, or provision an invocation workspace.

A Rust caller can use the same typed prompt and permission APIs as the local
client.

```no_run
use soulsteads_acp::network::{Endpoint, NetworkClient};
use std::path::{Path, PathBuf};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let endpoint = Endpoint::from_file(Path::new("/srv/private/client.json"))?;
let client = NetworkClient::connect(endpoint, PathBuf::from("/srv/workspaces/review"), None).await?;
let session = client.new_session(vec![]).await?.session_id;
let turn = client.start_prompt(session, vec!["Review the workspace.".into()])?;
let result = turn.finish().await?;
println!("{:?}", result.stop_reason);
client.close().await;
# Ok(())
# }
```

## Check the connection and its limits

The typed client takes the exact remote workspace directly. Omit
`workspace_alias` from its endpoint configuration. Subscribe before prompting
to consume live `session/update` notifications, or use
`start_text_prompt` for bounded text capture. Both transports use ACP v1
JSON-RPC and the same session policy.
Request IDs may be signed 64-bit integers or strings of up to 256 UTF-8 bytes.
Unsupported request IDs receive a JSON-RPC invalid-request error with a null ID
and are not forwarded to the harness.
Opaque JSON numbers, such as an integer in a raw tool result, retain their
precision across both the WebSocket listener and the stdio bridge.
The typed Rust client continues to use the ACP SDK's native JSON value types.
Applications requiring the original numeric representation can read the
bridge's ACP JSON-RPC stream.
