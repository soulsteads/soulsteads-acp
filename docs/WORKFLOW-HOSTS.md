# Using ACP in a workflow host

This guide is for hosts that need to return one complete, size-bounded
assistant result to another workflow step. The host keeps control of the
trusted runner, the response schema and the decision to retry. Live progress
is useful for display, but a lagging progress subscriber should not determine
which final text the workflow receives.

For a workflow step that needs a bounded, complete reply, use
`start_text_prompt` rather than rebuilding the result from a best-effort
live stream. For example:

```rust,no_run
use soulsteads_acp::{Client, Launch, TextMode, protocol::StopReason};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client = Client::connect(
    Launch::new("/absolute/path/to/agent", std::env::current_dir()?),
    None, // No interactive permission grants
).await?;
let session = client.new_session(vec![]).await?.session_id;
let output = client.start_text_prompt(
    session,
    vec!["Summarize the supplied notes as one JSON object.".into()],
    TextMode::AfterLastTool,
    128 * 1024,
)?.finish().await?;
if output.response.stop_reason != StopReason::EndTurn {
    return Err("agent did not finish normally".into());
}
let result: serde_json::Value = serde_json::from_str(&output.text)?;
# let _ = result;
client.shutdown().await?;
# Ok(())
# }
```

## Choose the capture mode and limit

Capture happens as ACP notifications arrive. A lagging progress subscriber
does not affect the captured result.

| Capture mode | What is retained |
| --- | --- |
| `AfterLastTool` | Text after the last new tool call ID. Drops pre-tool commentary, thoughts and tool status updates. |
| `All` | Every assistant message chunk. |

Text limits count UTF-8 bytes per retained segment. A segment that ever
exceeds the limit fails closed, even if a later tool call would otherwise
discard it. Unique tool IDs are also bounded; neither limit returns partial
output.

## Validate before acting

A workflow host still owns trusted runner selection, permissions, process
containment, prompt cancellation, retry and replay policy, usage and output
validation, redaction and durable effects. Captured text is neither verified JSON
nor proof an action happened. Do not replay timed-out, cancelled, or ambiguous
attempts based only on the state of the ACP connection. The crate does not import
Forge or its policy.

## Try the terminal example

Try the same collection path in the terminal with
`cargo run --example ask -- --capture 'A small task' /absolute/path/to/agent`.
The optional native Harness smoke accepts `--capture` to qualify this path
against the same loopback fixture as streaming mode.
