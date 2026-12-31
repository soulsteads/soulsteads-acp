# Run several harnesses behind one ACP endpoint

Use this source build when a chat bridge, editor or workflow should reach
several installed coding agents on one host. The service starts one process
for the initial backend and starts the others on demand. Each ACP connection
owns its processes. Two connections can run turns concurrently.

## Try a local session

Build on Unix as an unprivileged account. Choose an existing workspace and
two trusted [ACP executables](HARNESSES.md). Sign in to each under the
profile it will use. These commands build the service and an example client.

```sh
cargo build --locked --features network --bin soulsteads-acp --example ask
```

Save the following as a private JSON file outside the workspace. Replace
the example paths. Either profile can be omitted if you update
`default_backend` to a remaining name.

```json
{
  "workspace": "/srv/workspaces/review",
  "default_backend": "soulsteads",
  "backends": {
    "soulsteads": {
      "program": "/opt/soulsteads/bin/soulsteads-harness",
      "args": ["--config", "/srv/private/agent.toml", "--home", "/srv/private/harness-state", "acp"]
    },
    "pi": {
      "program": "/opt/soulsteads/bin/pi-acp-rust",
      "env": {
        "HOME": "/srv/private/pi",
        "PI_PATH": "/usr/local/bin/pi",
        "PATH": "/usr/local/bin:/usr/bin:/bin"
      }
    }
  }
}
```

Run this check from the repository root. The client uses its working
directory as the ACP workspace.

```sh
chmod 600 /srv/private/service.json
bin="$PWD/target/debug"
(cd /srv/workspaces/review && "$bin/examples/ask" --capture '/backend list' \
  "$bin/soulsteads-acp" stdio --config /srv/private/service.json)
```

Expect `Active backend: soulsteads` and `pi (stopped)`. Listing backends
does not submit a model prompt. Each run of `ask` closes its connection.
For ongoing chat, configure your ACP client to launch the same
`soulsteads-acp stdio --config /srv/private/service.json` command. This mode
uses stdin and stdout only. It opens no listeners.

The [six-backend example](../examples/service.json) includes Soulsteads
Harness, Codex, Claude Code, Pi, OpenCode and GitHub Copilot CLI. Remove
entries you haven't installed. The Codex, Claude and Pi examples use the
standalone Rust adapters built by
[Agent Messaging](https://github.com/soulsteads/soulsteads-agent-messaging).
You can also use its executable with `["--acp-adapter", "pi"]` and the
corresponding adapter name for Codex or Claude. For OpenCode you can also use
the [native REST adapter](NETWORK.md#opencode-native-api). To add another
ACP v1 stdio program, give it a name and specify its executable and arguments.

## Control a conversation

Send each command as one text block in `session/prompt`. Continue using
the original public session ID. Wait for the reply before the next turn.

| Command | Effect |
| --- | --- |
| `/backend` or `/backend list` | Show configured names and which processes this connection has started. |
| `/backend status` | Show the active backend. |
| `/backend start pi` | Start Pi and negotiate a session without changing selection. |
| `/backend pi` or `/backend pi --no-carry` | Switch to Pi without sharing earlier conversation excerpts. |
| `/backend pi --carry` | Explicitly choose to include recent context on the next text prompt, if both profiles allow sharing. |
| `/backend stop pi` | Stop an inactive Pi and discard its live session. |
| `/backend restart pi` | Start a fresh session, replace the old one and keep the selection. The two processes briefly overlap. |
| `/handoff pi` | Switch to Pi and ask it to review the previous backend's most recent complete text reply. This submits a model prompt. |
| `/help`, `/status`, `/cancel` | Inspect available commands, check activity or request cancellation. |
| `/mode`, `/model`, `/config` | List permitted controls. Use `/mode plan`, `/model MODEL_ID` or `/config effort low` to change one. |

Changes are refused during an active operation. For cancellation, wait for the
turn result. An unsuccessful startup leaves the selection unchanged. Stopping
a process does not erase files, undo tool calls or remove native records.

Each backend has its own [operator controls](NETWORK.md#normalized-session-commands).
For example, add `"controls":{"modes":["plan"],"config_options":{"effort":["low","high"]}}`
inside the profile. Only values offered by that harness and allowed by the
operator are usable. Named profiles always normalize commands. Native commands
require an explicit allowlist and a current argument-free ACP descriptor.
The service republishes commands and settings on selection. Use `/mode`
for the current choices if an editor caches the initial mode list. Inline
images require support in both the initial handshake and the active backend.
The service never enables client filesystem, terminal or MCP access.

## Continue a conversation on another backend

On a live ACP connection, send these messages one at a time.

```text
The project is called Snowdrop. Suggest two names for its first milestone.
/backend pi --carry
Which of those names would you choose, and why?
/backend soulsteads --carry
Use that choice in a short release note.
```

The service confirms each switch without calling a model. A plain switch
never adds earlier conversation excerpts to a prompt. Use `--carry` to
explicitly authorize sharing on a particular switch, including when returning
to a native session; only the turns that session missed are eligible.
Commands such as `/help` and `/model` leave explicitly selected context ready
for the next text prompt. A plain switch or `--no-carry` skips earlier
excerpts, including canceling pending carry for the selected backend. Pi
still has its own native conversation.

**Cross-backend transfer is off by default.** Named profiles are eligible
for explicit sharing unless the operator sets `"share_context": false`.
Review which providers can receive user text and assistant replies before
choosing `--carry` or `/handoff`. Both the current and destination profiles
must allow sharing for either command. An opted-out profile does not
contribute or receive excerpts. Profiles can still access their configured
workspace. The service labels history as untrusted data. Each backend
keeps its own tool and approval policy.

The service keeps up to six completed text turns in memory for this
connection. Each side of a turn is capped at 1,800 UTF-8 bytes. The newest
excerpts that fit in 8 KiB of JSON travel with the prompt, labeled by
backend and role. The service skips incomplete or cancelled turns, non-text
turns, replies larger than 64 KiB, slash commands, private reasoning, tool
events and permission callbacks. Text quoted in a visible reply may still
be included. An image prompt leaves pending context for a later text prompt.

Restarting a backend starts it fresh and skips the earlier excerpts for
that backend. Disconnecting discards the shared history. A native session
can still retain prompts it has received, including excerpts. Reattaching
doesn't restore the service's history. To ask for an immediate review of
just the last completed reply, use `/handoff pi` instead. It sends up to
64 KiB and refuses incomplete or oversized replies.

## Review a tool request

A named backend can ask for permission during a turn over stdio, WebSocket
or Streamable HTTP. Set `"allow_approval": true` only on profiles where the
client should be able to grant access. With the default value of `false`,
the service offers only denial or cancels if the harness has no one-time
denial. The harness still decides which operations require a prompt.

When your client receives `session/request_permission`, show the backend
from `params._meta["soulsteads-acp/backend"]` and the operation from
`params.toolCall`. Review the arguments and any diff before deciding.
The service preserves the tool details. Treat them as untrusted and avoid
logging private inputs.

| Choice | ACP kind | Public option ID | What the harness receives |
| --- | --- | --- | --- |
| Approve once | `allow_once` | `allow-once` | Its original one-time allow ID, if the profile and harness both permit it |
| Deny once | `reject_once` | `reject-once` | Its original one-time reject ID, or cancellation if absent |
| Dismiss | — | — | ACP cancellation, which can stop the turn |

Reply using the callback's exact JSON-RPC ID and an offered option. For
example, to deny a request with ID `6de8467d-5919-4795-869f-469541a1a22e`,
send the following response on the same connection.

```json
{"jsonrpc":"2.0","id":"6de8467d-5919-4795-869f-469541a1a22e","result":{"outcome":{"outcome":"selected","optionId":"reject-once"}}}
```

Each ID works once, for at most 90 seconds and only during the originating
turn. The client or harness can time out sooner. Never replay a response.
Agent Messaging handles its own approval buttons and commands. For example,
on [Telegram](https://github.com/soulsteads/soulsteads-agent-messaging/blob/main/docs/TELEGRAM.md#approve-or-deny-a-tool-request),
enable `telegram.interactivePermissions` for supported shell requests and use
the button or `/approve <id>` or `/deny <id>` from the notice. The service's
90-second limit applies even if the chat notice lasts longer. Sending a new
prompt to ACP cannot answer a callback.

The service never offers persistent grants or denials. It cancels ambiguous
binary requests, including duplicate IDs across one-time and persistent
choices. Pi selection menus retain their named options. Choose a specific
entry or dismiss the menu. The single-program configuration keeps its native
one-time IDs. Rust callers can [use the same decision handler](CLIENT-GUIDE.md#review-permissions)
for local and network clients.

## Connect Agent Messaging over the network

Add top-level `listen` and `token_file` as in the six-backend example.
Follow [Network ACP](NETWORK.md#serve-a-fixed-harness-profile) for private
file permissions and TLS. Run the service in the foreground.

```sh
target/debug/soulsteads-acp serve --config /srv/private/service.json
```

The readiness line shows the WebSocket address. Use TLS for remote access.
Set `streamable_http` to true with TLS for HTTP/2 and SSE on the same
port. Create the [client JSON](NETWORK.md#connect-a-client) on the Messaging
host with the endpoint, its private bearer file and any custom CA.
Use `workspace_alias` to map an exact local directory to the remote workspace
when paths differ. Files are not synchronized.

Messaging handles its own `/backend` menu and closes the previous connection
when it switches. Explicit ACP context sharing applies only to switches
sent to the service within the same connection. For a switch handled by
Messaging, use its [`/backend NAME --carry` command](https://github.com/soulsteads/soulsteads-agent-messaging/blob/main/docs/guide.md#carry-context-when-switching-backends)
in an eligible private chat.

**Set `"allow_resume": true` inside each named server
profile** that should reopen sessions. The [six-backend example](../examples/service.json)
opts in. The native adapter must also support reattachment and have access
to its saved session state. Configure each approved Messaging launcher to use the bridge with a different initial selection. Merge this
fragment into the existing Messaging configuration and use absolute paths
on that host.

```json
{
  "acp": {
    "defaultBackend": "pi",
    "agentHome": "/srv/workspaces/review",
    "backends": {
      "pi": {
        "transport": "acp",
        "command": "/opt/soulsteads/bin/soulsteads-acp",
        "args": ["connect", "--config", "/srv/private/client.json", "--backend", "pi"]
      },
      "codex": {
        "transport": "acp",
        "command": "/opt/soulsteads/bin/soulsteads-acp",
        "args": ["connect", "--config", "/srv/private/client.json", "--backend", "codex"]
      }
    }
  }
}
```

A native ACP client can set `initialize.params._meta["soulsteads-acp/backend"]`
to the exact name. The server confirms it under the same key in
`result._meta`. The bridge checks the confirmation. A choice sets the initial
backend only. Anyone with the ACP bearer can use every configured backend.
Messaging controls which commands it forwards. Use a new Messaging chat to
try the configuration, send a prompt, switch with `/backend codex`, then
return with `/backend pi`. If the adapter cannot reopen the saved session,
the switch fails without silently starting another conversation.

### Reopen a session after a disconnect

The network service supports one public session per connection. Disconnect
stops all its workers. With `allow_resume` enabled, the service keeps an
in-memory mapping for the initial backend after its process finishes cleanup
with no pending operations. A new connection to that same backend can call
`session/resume` or `session/load` according to the advertised capabilities.
Supply the original public ID, exact workspace and empty MCP list. An active
session, another profile's ID or an arbitrary native session ID is refused.
A connection closing during a turn can leave an unknown outcome. No work
is automatically retried.

Only the initial backend's binding is retained. Live sessions created by
`/backend` within a connection, stopped workers and A2A tasks do not
create additional bindings. A profile retains at most 1,024 detached IDs.
Restarting the service loses those mappings. The harness owns native history
and may have stricter limits. Prefer resume for long conversations. History
sent before a load response has a 32-update, 512 KiB limit. Direct stdio
hosting has no reattachment across processes.

## Let a harness accept A2A tasks

To expose a profile as a peer, add this field **inside that backend** and
restart the foreground server. Supply a distinct private bearer file for each
peer. The loopback interface is compatible with the Soulsteads Harness A2A
v1 client.

```json
"a2a": {"listen": "127.0.0.1:8470", "token_file": "/srv/private/reviewer.bearer"}
```

Give the coordinator the corresponding bearer through a private environment
variable. For a Soulsteads Harness coordinator, configure its
[peer and tool grants](https://github.com/soulsteads/soulsteads-agent-harness/blob/main/docs/PROTOCOLS.md#independent-a2a-peers)
and pass only the intended token variable through its `pass_env`. Keep send
approval enabled. Avoid circular delegations.

```toml
[a2a_peers.reviewer]
address = "127.0.0.1:8470"
token_env = "REVIEWER_A2A_TOKEN"
```

The public loopback card is at `/.well-known/agent-card.json`. POST to
`/a2a` with `Authorization: Bearer …`, `A2A-Version: 1.0` and
`Content-Type: application/json`. Use a fresh message ID for each new task.

```json
{"jsonrpc":"2.0","id":"1","method":"SendMessage","params":{"message":{"messageId":"review-1","role":"ROLE_USER","parts":[{"text":"Review the README for missing prerequisites."}]},"configuration":{"returnImmediately":true}}}
```

Use `result.task.id` as `params.id` for `GetTask` or `CancelTask`.
`CancelTask` returns a canceled task once the worker confirms cancellation.
If the task already finished or completion wins the race, the request is
refused. If cancellation is still unconfirmed after seven seconds, the
response is `CANCELLATION_WAIT_TIMEOUT`; use `GetTask` with the same ID to
check the outcome.
With blocking delivery, a seven-second wait can return
`BLOCKING_WAIT_TIMEOUT`. Read `error.data[0].metadata.taskId` and follow
the same task. Never resubmit an uncertain request.

Each peer runs up to four fresh sessions concurrently, denies interactive
permission requests, and accepts a single plain text part up to 8 KiB.
Success requires a complete text result and a task snapshot within 15 KiB.
Other outcomes can include cancellation or failure even if tools already
ran. The last 64 task slots per peer are in memory. Finished records can
be evicted, and restart loses all receipts. Repeated message IDs are
rejected while retained. No streaming, history, continuation or push delivery
is provided.

## Operating limits

Use a dedicated unprivileged Unix user and OS containment. All profiles
share the canonical workspace and can observe changes made by other agents.
Use separate services for different trust boundaries. Use private profile
directories outside the workspace and avoid sharing profiles that require
exclusive access. The service validates all executable paths and environment
references on startup, clears child environments and never runs a client
supplied launch command. The registry supports 1–16 names starting with a
lowercase ASCII letter, followed by lowercase letters, digits, underscores
or hyphens, up to 48 characters total. The words `list`, `status`, `start`,
`stop` and `restart` are reserved. Existing single-program server files remain
supported. Choose either a registry or a single program per file.
