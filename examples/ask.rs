use soulsteads_acp::{Client, Launch, TextMode};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).peekable();
    let capture = args.peek().is_some_and(|arg| arg == "--capture");
    if capture {
        args.next();
    }
    let prompt = args
        .next()
        .and_then(|s| s.into_string().ok())
        .ok_or("Usage: ask [--capture] 'prompt' /path/to/agent [args...]")?;
    let program = args
        .next()
        .ok_or("Expected an ACP executable after the prompt")?;
    let mut launch = Launch::new(program, std::env::current_dir()?);
    launch.args = args.collect();
    // This example runs a trusted, locally installed agent with its usual
    // authenticated profile. The library does not inherit by default.
    launch.inherit_env = true;
    let client = Client::connect(launch, None).await?;
    let session = client.new_session(vec![]).await?.session_id;
    if capture {
        let result = client
            .start_text_prompt(
                session,
                vec![prompt.into()],
                TextMode::AfterLastTool,
                128 * 1024,
            )?
            .finish()
            .await?;
        println!("{}", result.text);
        eprintln!("Stop reason: {:?}", result.response.stop_reason);
        client.shutdown().await?;
        return Ok(());
    }
    let mut updates = client.subscribe();
    let turn = client.start_prompt(session.clone(), vec![prompt.into()])?;
    let done = turn.finish();
    tokio::pin!(done);
    let display = |event: soulsteads_acp::Update| {
        if event.session_id == session
            && event.update["sessionUpdate"] == "agent_message_chunk"
            && let Some(text) = event.update["content"]["text"].as_str()
        {
            print!("{text}");
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }
    };
    loop {
        tokio::select! {
            result = &mut done => {
                // The SDK routes updates preceding the final response first.
                loop {
                    match updates.try_recv() {
                        Ok(event) => display(event),
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                            return Err(format!("missed {n} ACP updates").into());
                        }
                        Err(_) => break,
                    }
                }
                println!();
                eprintln!("Stop reason: {:?}", result?.stop_reason);
                break;
            }
            event = updates.recv() => display(event?),
        }
    }
    client.shutdown().await?;
    Ok(())
}
