# Network ACP

Install the standalone ACP binary on Unix with
`cargo install --locked --path . --features network`. From a checkout you
can also run `cargo build --locked --features network --bin soulsteads-acp`.
The Rust library without this feature keeps its local stdio interface.

## Serve a fixed harness profile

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

The harness receives one ACP session per connection at the exact canonical
workspace. It can stream updates and request permission from the client. The
wrapper offers one-time deny and, when `allow_approval` is explicitly enabled,
one-time allow. The harness policy still decides when a request is needed and
which operations are allowed. Client-provided MCP, external content references,
additional workspace paths, and client filesystem or terminal callbacks are
unavailable on this profile. Inline images depend on advertised harness support.
The wrapper checks the negotiated image capability before forwarding any image
block. It supports text and negotiated inline images on this restricted ACP v1
profile.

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
No command creates a new session or automatically repeats a lost request.

Idle local command results have text updates and a normal ACP prompt result.
For a client that supports concurrent requests, control responses during a
turn carry the message in the prompt result's
`_meta["soulsteads-acp/control"].message` field, keeping that text out of the
running turn's stream. Most typed clients should use the ordinary
`session/cancel` notification to interrupt their active prompt and wait
for its terminal result. Existing typed config, mode and cancellation
controls remain available where the adapter and profile permit them.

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
An orderly listener shutdown announces a WebSocket close. An idle stdio
bridge exits cleanly. A remote close with unanswered requests makes the bridge
exit with an error and yields no fabricated ACP terminal reply.
Reconnect negotiates a fresh ACP connection. The current profile advertises
neither loading nor resuming saved sessions. No prompt or permission is replayed.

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

The typed client takes the exact remote workspace directly. Omit
`workspace_alias` from its endpoint configuration. Subscribe before prompting
to consume live `session/update` notifications, or use
`start_text_prompt` for bounded text capture. The first network increment uses
ACP v1 JSON-RPC over WebSocket. Streamable HTTP is a separate transport.
Request IDs may be signed 64-bit integers or strings of up to 256 UTF-8 bytes.
Unsupported request IDs receive a JSON-RPC invalid-request error with a null ID
and are not forwarded to the harness.
Opaque JSON numbers, such as an integer in a raw tool result, retain their
precision across both the WebSocket listener and the stdio bridge.
The typed Rust client continues to use the ACP SDK's native JSON value types.
Applications requiring the original numeric representation can read the
bridge's ACP JSON-RPC stream.
