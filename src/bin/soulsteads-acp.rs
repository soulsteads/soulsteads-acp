use soulsteads_acp::network::{
    Endpoint, NetworkError, bridge_backend, bridge_opencode, bridge_stdio, serve, stdio,
};
use std::path::PathBuf;

fn main() {
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(NetworkError::Io)
        .and_then(|runtime| {
            let result = runtime.block_on(run());
            // An open caller stdin may leave Tokio's blocking reader waiting
            // after the remote transport closes. The bridge has finished IO.
            runtime.shutdown_background();
            result
        });
    if let Err(error) = result {
        eprintln!("soulsteads-acp: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), NetworkError> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "Usage: soulsteads-acp <serve|stdio|connect|opencode> --config ABSOLUTE_JSON_PATH\n       soulsteads-acp connect --config ABSOLUTE_JSON_PATH --backend NAME"
        );
        return Ok(());
    }
    if args == ["--version"] {
        println!("soulsteads-acp {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    match args.as_slice() {
        [command, flag, path, select, backend]
            if command == "connect" && flag == "--config" && select == "--backend" =>
        {
            let name = backend
                .to_str()
                .ok_or(NetworkError::Configuration("invalid backend name"))?;
            return bridge_backend(Endpoint::from_file(&PathBuf::from(path))?, Some(name)).await;
        }
        [command, flag, path] if flag == "--config" => {
            let path = PathBuf::from(path);
            match command.to_str() {
                Some("stdio") => return stdio(&path).await,
                Some("serve") => return serve(&path).await,
                Some("connect") => return bridge_stdio(Endpoint::from_file(&path)?).await,
                Some("opencode") => return bridge_opencode(&path).await,
                _ => {}
            }
        }
        _ => {}
    }
    Err(NetworkError::Configuration(
        "expected <serve|stdio|connect|opencode> --config ABSOLUTE_JSON_PATH",
    ))
}
