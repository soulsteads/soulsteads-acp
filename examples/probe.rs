//! Check ACP compatibility of an already installed, trusted local executable.
use soulsteads_acp::{Client, Launch};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).peekable();
    let (mut inherit_env, mut new_session) = (false, false);
    loop {
        match args.peek().and_then(|arg| arg.to_str()) {
            Some("--inherit-env") => inherit_env = true,
            Some("--new-session") => new_session = true,
            Some("--") => {
                args.next();
                break;
            }
            _ => break,
        }
        args.next();
    }
    let program = args
        .next()
        .ok_or("Usage: probe [--inherit-env] [--new-session] [--] EXECUTABLE [ARG ...]")?;
    let mut launch = Launch::new(program, std::env::current_dir()?);
    launch.args = args.collect();
    launch.inherit_env = inherit_env;
    let client = Client::connect(launch, None).await?;
    println!("ACP v1 handshake passed");
    let session = if new_session {
        client.new_session(vec![]).await.map(|_| ())
    } else {
        Ok(())
    };
    let stopped = client.shutdown().await;
    session?;
    stopped?;
    if new_session {
        println!("ACP session creation passed");
    }
    Ok(())
}
