# Use the ACP client

[Back to the project overview](../README.md)

Use the Rust client when your application already has a trusted local ACP
agent and wants to send prompts, consume updates and read the final stop
reason. You do not need a network listener or any other Soulsteads product.
For network hosting, use [Network ACP](NETWORK.md); for a bounded workflow
result, use [Workflow hosts](WORKFLOW-HOSTS.md).

## Install the SDK

Add the Git commit for the [v0.2.1 release](https://github.com/soulsteads/soulsteads-acp/releases/tag/v0.2.1) to your application's `Cargo.toml`:

Replace `REVIEWED_COMMIT_ID` with the exact revision from your reviewed checkout.

```toml
[dependencies]
soulsteads-acp = { git = "https://github.com/soulsteads/soulsteads-acp", rev = "REVIEWED_COMMIT_ID" }
tokio = { version = "1", features = ["macros", "rt"] }
```

The default client communicates with a trusted local ACP executable over stdio. Keep the selected executable, its ACP arguments, and your app's working directory in your own application configuration. The SDK does not install an agent, start a listener, or manage its login. Use [the release's terminal launch guidance](https://github.com/soulsteads/soulsteads-acp/tree/v0.2.1) for the pinned release; features described on main may not have shipped yet.

For the separate network-enabled CLI, use [native packages](RELEASES.md) rather than installing the Cargo example.

To build a reviewed local source checkout (rather than fetch a dependency):

```bash
./build.sh
./build.sh --install-dir ./packages
# Optional native network CLI, instead of the SDK artifact
./build.sh --network --install-dir "$HOME/.soulsteads/bin"
```

The default build keeps networking disabled. The optional install requires
Python 3 and copies a packaged, versioned source `.crate` for local use, not a
standalone library binary. The explicit network mode builds and copies only
the CLI. Each command retains Cargo's cache; nothing is published or started.

## Use it from Rust

Save this ordinary Rust program as `src/main.rs` in your application:

```rust
use soulsteads_acp::{Client, Launch};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().ok_or("Pass an ACP executable path")?;
    let mut launch = Launch::new(program, std::env::current_dir()?);
    launch.args = args.collect();
    let client = Client::connect(launch, None).await?;
    let session = client.new_session(vec![]).await?.session_id;
    let mut updates = client.subscribe();
    let result = client.start_prompt(session, vec!["Hello".into()])?.finish().await?;
    while let Ok(update) = updates.try_recv() {
        println!("{}", update.update);
    }
    println!("{:?}", result.stop_reason);
    client.shutdown().await?;
    Ok(())
}
```

Build it with `cargo build`. To run it, select a trusted installed executable and its ACP-mode arguments:

```sh
cargo run -- /absolute/path/to/agent [agent-args]
```

Replace the path and arguments or omit the arguments if not required. The library does not inherit your shell environment by default. Configure the minimum environment or profile required by your selected agent; only enable environment inheritance deliberately for a trusted executable. Permission requests are declined by default, and the executable still has its normal OS permissions.

For continuous output, drain the update receiver while waiting on the turn,
as the terminal example does. Its bounded channel reports lag to the consumer.
Pass MCP server declarations when creating or attaching a session. Loading or
resuming existing sessions depends on what the agent implements; an error
doesn't silently create a new session.

## Optional session controls

Session controls are optional agent capabilities. `list_sessions` requests one
page for the configured working directory and accepts the previous page's
`next_cursor`. `set_session_mode` and `set_session_config_option` take the IDs and
values advertised by the agent; await the change before starting a prompt.
Agents that do not support a control return their own protocol error.

For one-shot jobs, see [bounded text capture for workflow hosts](../docs/WORKFLOW-HOSTS.md).
This path collects text independently of the live-update subscriber.

<a name="try-it"></a>

## Optional developer example

From this checkout, pass the prompt, executable, and then its normal ACP-mode
arguments:

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

Replace `[agent-args]` with arguments supported by your agent, or omit them.
A successful execution prints the agent's updates and terminal result. If
negotiation fails, verify the precise executable and its ACP-mode arguments
before changing models or authorizing anything.
The example uses the current directory as the workspace, inherits your shell
environment for your existing login, and does not approve permission requests.

See [supported harnesses and launch commands](../docs/HARNESSES.md), including
how to verify your installed version or add another ACP adapter.

## Review permissions

Use `Permissions::once` with `Client::connect` or `NetworkClient::connect`
to handle tool approvals across harnesses. Inspect the request in a trusted
review UI. Return `PermissionDecision::ApproveOnce` for an explicit grant,
`DenyOnce` to refuse the operation or `Cancel` to dismiss the request.
For example, a read-only reviewer can explicitly decline every request.

```rust
use soulsteads_acp::{Client, Launch, PermissionDecision, Permissions};

async fn reviewer(launch: Launch) -> Result<Client, soulsteads_acp::Error> {
    let permissions = Permissions::once(|_request| async {
        PermissionDecision::DenyOnce
    });
    Client::connect(launch, Some(permissions)).await
}
```

The SDK matches the decision to the offered ACP kind. An unavailable
choice, ambiguous request, selection menu or timeout results in cancellation.
Omitting the handler also cancels requests. Use `Permissions::new` for a
client that needs to display and return exact option IDs for custom menus.
A handler can decide only on operations the harness submits for approval.

## What it owns

- Starts a direct subprocess, negotiates ACP v1, and bounds stdio frames.
  The [official Rust SDK](https://github.com/agentclientprotocol/rust-sdk)
  owns the protocol, schema, and JSON-RPC request dispatch.
- Provides typed session and prompt requests, streams updates without stripping
  extension fields, and supports one in-flight turn per subprocess. Explicit
  cancellation is cooperative. A timeout requires a fresh connection, with
  no automatic replay.
- Cancels permission requests by default. A caller may provide a timed
  `Permissions` callback to select an option explicitly offered by the agent
  during the current turn. Client-side file and terminal capabilities aren't
  advertised. This is not a sandbox: the executable runs with your OS
  permissions. The library clears the inherited environment by default.
- Stops and reaps the direct child on explicit shutdown. It doesn't guarantee
  stopping descendant processes or undoing work.

## Verify with a disposable fixture

Development: `cargo test --locked --all-targets` runs independent JSON-RPC
fixtures through real subprocess stdio. To also exercise a real Soulsteads
Harness binary against a no-credentials model fixture:

```sh
cargo build --locked --example ask
python3 scripts/smoke_harness.py target/debug/examples/ask /path/to/soulsteads-harness
```

Python is needed only for this optional integration check, not by the crate
or the terminal example.

Licensed under [Apache-2.0](../LICENSE).
