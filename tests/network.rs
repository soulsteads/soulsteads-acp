use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use soulsteads_acp::{
    PermissionDecision, Permissions, TextMode,
    network::{Endpoint, NetworkClient},
    protocol::{PermissionOptionId, SessionId, StopReason},
};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest, http::HeaderValue},
};
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const STEP: Duration = Duration::from_secs(10);
const TEARDOWN: Duration = Duration::from_secs(17);

fn fixture() {
    let session = Uuid::new_v4().to_string();
    let mut request = Value::Null;
    let mut prompt = String::new();
    let mut tree = None;
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    let mut send = |value: Value| {
        writeln!(&mut stdout, "{value}").unwrap();
        stdout.flush().unwrap();
    };
    for input in std::io::stdin().lock().lines() {
        let input: Value = serde_json::from_str(&input.unwrap()).unwrap();
        let result = |value| json!({"jsonrpc":"2.0","id":input["id"],"result":value});
        match input["method"].as_str() {
            Some("initialize") => {
                assert_eq!(input["params"]["clientCapabilities"]["terminal"], false);
                send(result(
                    json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true}}),
                ));
            }
            Some("session/new") => {
                assert_eq!(
                    input["params"]["cwd"],
                    json!(std::env::current_dir().unwrap())
                );
                assert_eq!(input["params"]["mcpServers"], json!([]));
                send(result(json!({
                    "sessionId":session,
                    "modes":{
                        "currentModeId":"plan",
                        "availableModes":[
                            {"id":"plan","name":"Plan"},
                            {"id":"adapter-disabled","name":"Disabled"},
                            {"id":"full-access","name":"Full access"}
                        ]
                    }
                })));
            }
            Some("session/set_mode") => {
                assert_eq!(input["params"]["sessionId"], session);
                assert_eq!(input["params"]["modeId"], "adapter-disabled");
                send(json!({"jsonrpc":"2.0","id":input["id"],
                    "error":{"code":-32602,"message":"Fixture native mode is unavailable"}}));
            }
            Some("session/prompt") => {
                assert_eq!(input["params"]["sessionId"], session);
                request = input["id"].clone();
                prompt = input["params"]["prompt"][0]["text"]
                    .as_str()
                    .unwrap()
                    .into();
                if prompt == "wait" {
                    continue;
                }
                if prompt == "typed opaque metadata" {
                    for text in ["first ", "second ", "third"] {
                        let mut update = json!({
                            "sessionUpdate":"agent_message_chunk",
                            "content":{"type":"text","text":text},
                        });
                        if text == "second " {
                            update["_meta"] = json!({
                                "$serde_json::private::Number":{"value":"ordinary object metadata"}
                            });
                        }
                        send(json!({"jsonrpc":"2.0","method":"session/update","params":{
                            "sessionId":session,"update":update
                        }}));
                    }
                    send(result(json!({"stopReason":"end_turn"})));
                    continue;
                }
                if prompt == "tree" {
                    let child = std::process::Command::new(std::env::current_exe().unwrap())
                        .arg("--descendant")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .spawn()
                        .unwrap();
                    fs::write(
                        "tree-pids",
                        format!("{} {}\n", std::process::id(), child.id()),
                    )
                    .unwrap();
                    tree = Some(child);
                }
                let options = json!([
                    {"optionId":"yes","kind":"allow_once","name":"Allow once"},
                    {"optionId":"no","kind":"reject_once","name":"Deny"},
                    {"optionId":"always","kind":"allow_always","name":"Always allow"}
                ]);
                send(
                    json!({"jsonrpc":"2.0","id":"approval","method":"session/request_permission",
                    "params":{"sessionId":session,"toolCall":{"toolCallId":"file"},"options":options}}),
                );
            }
            Some("session/cancel") => {
                assert_eq!(input["params"]["sessionId"], session);
                send(json!({"jsonrpc":"2.0","id":request,"result":{"stopReason":"cancelled"}}));
            }
            None if input["id"] == "approval" => {
                let accepted = input["result"]["outcome"]["optionId"] == "yes";
                assert_ne!(input["result"]["outcome"]["optionId"], "always");
                if accepted {
                    fs::write("allowed.txt", &prompt).unwrap();
                }
                let text = if accepted { "approved" } else { "denied" };
                send(json!({"jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId":session,"update":{"sessionUpdate":"agent_message_chunk",
                    "content":{"type":"text","text":text}}
                }}));
                send(json!({"jsonrpc":"2.0","id":request,"result":{"stopReason":"end_turn"}}));
            }
            _ => panic!("unexpected request at fixture boundary"),
        }
    }
    if let Some(mut child) = tree {
        // Stay alive after EOF so the wrapper must stop the owned group.
        let _ = child.wait();
    }
    if prompt == "cooperative shutdown" {
        std::thread::sleep(Duration::from_millis(650));
        fs::write("cooperative-done", b"EOF settled").unwrap();
    }
}

struct ServerProcess {
    child: Child,
    diagnostics: tokio::task::JoinHandle<ShutdownDiagnostics>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ShutdownDiagnostics {
    websocket_cleanup_failed: bool,
    http_cleanup_failed: bool,
    unclean_child_exit: bool,
    stderr_read_failed: bool,
}

impl ShutdownDiagnostics {
    fn observe(&mut self, line: &str) {
        match line {
            "soulsteads-acp: child cleanup failed" => self.websocket_cleanup_failed = true,
            "soulsteads-acp: HTTP child cleanup failed" => self.http_cleanup_failed = true,
            "soulsteads-acp: ACP child did not stop cleanly" => self.unclean_child_exit = true,
            _ => {}
        }
    }
}

fn diagnose_shutdown_markers() {
    for (line, expected) in [
        (
            "soulsteads-acp: child cleanup failed",
            ShutdownDiagnostics {
                websocket_cleanup_failed: true,
                ..ShutdownDiagnostics::default()
            },
        ),
        (
            "soulsteads-acp: HTTP child cleanup failed",
            ShutdownDiagnostics {
                http_cleanup_failed: true,
                ..ShutdownDiagnostics::default()
            },
        ),
        (
            "soulsteads-acp: ACP child did not stop cleanly",
            ShutdownDiagnostics {
                unclean_child_exit: true,
                ..ShutdownDiagnostics::default()
            },
        ),
    ] {
        let mut diagnostics = ShutdownDiagnostics::default();
        diagnostics.observe(&format!("prefix {line}"));
        diagnostics.observe(&format!("{line}: fixture-only redaction canary"));
        assert_eq!(diagnostics, ShutdownDiagnostics::default());
        diagnostics.observe(line);
        assert_eq!(diagnostics, expected);
    }
}

struct Settings {
    root: tempfile::TempDir,
    workspace: PathBuf,
    token_file: PathBuf,
    token: String,
}

impl Settings {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let token_file = root.path().join("bearer");
        let token = Uuid::new_v4().simple().to_string();
        private_file(&token_file, token.as_bytes());
        Self {
            root,
            workspace,
            token_file,
            token,
        }
    }

    fn endpoint(&self, address: &str) -> Endpoint {
        Endpoint {
            endpoint: address.into(),
            token_file: self.token_file.clone(),
            ca_file: None,
            workspace_alias: None,
        }
    }

    async fn start(&self, allow_approval: bool) -> (ServerProcess, String) {
        let config = self.root.path().join("server.json");
        let bytes = json!({
            "listen":"127.0.0.1:0","token_file":self.token_file,
            "workspace":self.workspace,
            "program":std::env::current_exe().unwrap(),"args":["--fixture"],
            "allow_approval":allow_approval,
            "controls":{"modes":["plan","adapter-disabled"]}
        })
        .to_string();
        private_file(&config, bytes.as_bytes());
        let mut process = Command::new(env!("CARGO_BIN_EXE_soulsteads-acp"))
            .arg("serve")
            .arg("--config")
            .arg(config)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(process.stderr.take().unwrap()).lines();
        let ready = timeout(STEP, stderr.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("ACP server exited before readiness");
        let address = ready
            .strip_prefix("soulsteads-acp: listening on ")
            .unwrap()
            .to_owned();
        let diagnostics = tokio::spawn(async move {
            let mut diagnostics = ShutdownDiagnostics::default();
            loop {
                match stderr.next_line().await {
                    Ok(Some(line)) => diagnostics.observe(&line),
                    Ok(None) => break,
                    Err(_) => {
                        diagnostics.stderr_read_failed = true;
                        break;
                    }
                }
            }
            diagnostics
        });
        (
            ServerProcess {
                child: process,
                diagnostics,
            },
            address,
        )
    }
}

fn private_file(path: &Path, contents: &[u8]) {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(contents)
        .unwrap();
}

async fn connect(address: &str, token: &str, origin: bool) -> Result<Socket, Error> {
    let mut request = address.into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    if origin {
        request
            .headers_mut()
            .insert("origin", HeaderValue::from_static("https://example.test"));
    }
    let (socket, response) = timeout(STEP, connect_async(request)).await.unwrap()?;
    assert!(!response.headers()["acp-connection-id"].is_empty());
    Ok(socket)
}

async fn send(socket: &mut Socket, value: &Value) {
    timeout(STEP, socket.send(Message::Text(value.to_string().into())))
        .await
        .unwrap()
        .unwrap();
}

async fn receive(socket: &mut Socket) -> Value {
    let message = timeout(STEP, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

async fn raw_session(address: &str, settings: &Settings) -> (Socket, Value) {
    let mut socket = connect(address, &settings.token, false).await.unwrap();
    send(
        &mut socket,
        &json!([{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}]),
    )
    .await;
    assert_eq!(receive(&mut socket).await["error"]["code"], -32600);
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":1,"clientCapabilities":{"terminal":true}
    }});
    timeout(
        STEP,
        socket.send(Message::Text(
            serde_json::to_string_pretty(&init).unwrap().into(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
    let response = receive(&mut socket).await;
    assert_eq!(response["result"]["protocolVersion"], 1);
    assert_eq!(
        response["result"]["agentCapabilities"]["loadSession"],
        false
    );
    for invalid in [
        json!(9223372036854775808_u64),
        json!(18446744073709551615_u64),
        json!(1.5),
        json!(true),
        json!("é".repeat(129)),
    ] {
        send(
            &mut socket,
            &json!({"jsonrpc":"2.0","id":invalid,
            "method":"session/new","params":{"cwd":settings.workspace}}),
        )
        .await;
        let reply = receive(&mut socket).await;
        assert!(reply["id"].is_null());
        assert_eq!(reply["error"]["code"], -32600);
    }
    for (id, cwd, mcp) in [
        (2, json!("/foreign"), json!([])),
        (
            3,
            json!(settings.workspace),
            json!([{"name":"untrusted","command":"no"}]),
        ),
    ] {
        send(
            &mut socket,
            &json!({"jsonrpc":"2.0","id":id,"method":"session/new","params":{
                "cwd":cwd,"mcpServers":mcp
            }}),
        )
        .await;
        assert_eq!(receive(&mut socket).await["error"]["code"], -32602);
    }
    send(
        &mut socket,
        &json!({"jsonrpc":"2.0","id":4,"method":"session/new","params":{
            "cwd":settings.workspace,"mcpServers":[]
        }}),
    )
    .await;
    let result = receive(&mut socket).await["result"].clone();
    let id = result["sessionId"].clone();
    assert!(id.is_string());
    let offered = result["modes"]["availableModes"].as_array().unwrap();
    assert_eq!(offered.len(), 2);
    assert!(!offered.iter().any(|mode| mode["id"] == "full-access"));
    (socket, id)
}

async fn observe_bridge(settings: &Settings, address: &str) {
    let bridge_path = settings.root.path().join("client.json");
    let bytes = json!({
        "endpoint":address,"token_file":settings.token_file,
        "workspace_alias":{"local":"/operator/alias","remote":settings.workspace}
    })
    .to_string();
    private_file(&bridge_path, bytes.as_bytes());
    let mut bridge = Command::new(env!("CARGO_BIN_EXE_soulsteads-acp"))
        .arg("connect")
        .arg("--config")
        .arg(bridge_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = bridge.stdin.take().unwrap();
    let mut stdout = BufReader::new(bridge.stdout.take().unwrap()).lines();
    for (rpc, result) in [
        (
            json!({"id":1,"method":"initialize","params":{"protocolVersion":1}}),
            "/result/protocolVersion",
        ),
        (
            json!({"id":2,"method":"session/new","params":{"cwd":"/different","mcpServers":[]}}),
            "/error/code",
        ),
        (
            json!({"id":3,"method":"session/new","params":{"cwd":"/operator/alias","mcpServers":[]}}),
            "/result/sessionId",
        ),
    ] {
        let mut rpc = rpc;
        rpc["jsonrpc"] = json!("2.0");
        stdin
            .write_all(format!("{rpc}\n").as_bytes())
            .await
            .unwrap();
        let line = timeout(STEP, stdout.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], rpc["id"]);
        assert!(reply.pointer(result).is_some());
    }
    drop(stdin);
    assert!(
        timeout(STEP, bridge.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

fn is_running(pid: nix::unistd::Pid) -> bool {
    if nix::sys::signal::kill(pid, None).is_err() {
        return false;
    }
    // A sandbox init may reap the already dead descendant asynchronously.
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat"))
        && stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z'))
    {
        return false;
    }
    true
}

async fn stop(process: ServerProcess, stage: &str) {
    use std::{os::unix::process::ExitStatusExt, time::Instant};

    let ServerProcess {
        mut child,
        diagnostics,
    } = process;
    let pid = nix::unistd::Pid::from_raw(child.id().unwrap() as i32);
    let started = Instant::now();
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    let outcome = timeout(TEARDOWN, async {
        let status = child.wait().await?;
        Ok::<_, std::io::Error>((status, diagnostics.await))
    })
    .await;
    eprintln!(
        "ACP shutdown stage={stage} pid={pid} elapsed_ms={}",
        started.elapsed().as_millis()
    );
    let (status, diagnostics) = outcome.unwrap().unwrap();
    eprintln!(
        "ACP shutdown stage={stage} code={:?} signal={:?} diagnostics={diagnostics:?}",
        status.code(),
        status.signal(),
    );
    assert!(status.success());
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if std::env::args().any(|arg| arg == "--fixture") {
        fixture();
        return;
    }
    if std::env::args().any(|arg| arg == "--descendant") {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    diagnose_shutdown_markers();
    let settings = Settings::new();
    let (server, address) = settings.start(true).await;
    for (token, origin, status) in [("wrong", false, 401), (settings.token.as_str(), true, 403)] {
        match connect(&address, token, origin).await {
            Err(Error::Http(response)) => assert_eq!(response.status().as_u16(), status),
            other => panic!("unexpected handshake result {other:?}"),
        }
    }
    let (mut first, first_id) = raw_session(&address, &settings).await;
    let (mut second, second_id) = raw_session(&address, &settings).await;
    assert_ne!(first_id, second_id);
    for (id, mode, expected) in [
        (9, "full-access", "Session mode is outside the profile"),
        (10, "adapter-disabled", "Fixture native mode is unavailable"),
    ] {
        send(
            &mut second,
            &json!({"jsonrpc":"2.0","id":id,"method":"session/set_mode","params":{
                "sessionId":second_id,"modeId":mode
            }}),
        )
        .await;
        let response = receive(&mut second).await;
        assert_eq!(response["error"]["message"], expected);
        assert!(response.get("result").is_none());
    }
    send(
        &mut first,
        &json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{
            "sessionId":first_id,"prompt":[{"type":"text","text":"wait"}]
        }}),
    )
    .await;
    send(
        &mut second,
        &json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{
            "sessionId":first_id,"prompt":[{"type":"text","text":"foreign"}]
        }}),
    )
    .await;
    assert_eq!(receive(&mut second).await["error"]["code"], -32602);
    send(
        &mut first,
        &json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":first_id}}),
    )
    .await;
    assert_eq!(
        receive(&mut first).await["result"]["stopReason"],
        "cancelled"
    );
    send(
        &mut first,
        &json!({"jsonrpc":"2.0","id":6,"method":"session/prompt","params":{
            "sessionId":first_id,"prompt":[{"type":"text","text":"tree"}]
        }}),
    )
    .await;
    assert_eq!(
        receive(&mut first).await["method"],
        "session/request_permission"
    );
    let pids: Vec<_> = fs::read_to_string(settings.workspace.join("tree-pids"))
        .unwrap()
        .split_whitespace()
        .map(|pid| nix::unistd::Pid::from_raw(pid.parse().unwrap()))
        .collect();
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().copied().all(is_running));
    send(
        &mut second,
        &json!({"jsonrpc":"2.0","id":"approval","result":{
            "outcome":{"outcome":"selected","optionId":"yes"}
        }}),
    )
    .await;
    drop(first);
    timeout(TEARDOWN, async {
        while pids.iter().copied().any(is_running) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("disconnected network child group did not stop");
    assert!(!settings.workspace.join("allowed.txt").exists());
    send(
        &mut second,
        &json!({"jsonrpc":"2.0","id":16,"method":"session/prompt","params":{
            "sessionId":second_id,"prompt":[{"type":"text","text":"cooperative shutdown"}]
        }}),
    )
    .await;
    assert_eq!(
        receive(&mut second).await["method"],
        "session/request_permission"
    );
    drop(second);
    timeout(STEP, async {
        while !settings.workspace.join("cooperative-done").is_file() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("stdio child did not finish cooperative shutdown");
    let approve = Permissions::once(|request| async move {
        assert!(
            !request
                .options
                .iter()
                .any(|option| option.option_id == PermissionOptionId::new("always"))
        );
        PermissionDecision::ApproveOnce
    });
    let client = NetworkClient::connect(
        settings.endpoint(&address),
        settings.workspace.clone(),
        Some(approve),
    )
    .await
    .unwrap();
    let session = client.new_session(vec![]).await.unwrap().session_id;
    let captured = client
        .start_text_prompt(
            session.clone(),
            vec!["typed opaque metadata".into()],
            TextMode::All,
            1024,
        )
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(captured.response.stop_reason, StopReason::EndTurn);
    assert_eq!(captured.text, "first second third");
    let response = client
        .start_text_prompt(
            SessionId::new(session.0.as_ref()),
            vec!["evaluator-controlled".into()],
            TextMode::All,
            1024,
        )
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(response.response.stop_reason, StopReason::EndTurn);
    assert_eq!(response.text, "approved");
    assert_eq!(
        fs::read_to_string(settings.workspace.join("allowed.txt")).unwrap(),
        "evaluator-controlled"
    );
    client.close().await;
    observe_bridge(&settings, &address).await;
    stop(server, "approval-enabled").await;

    let denied = Settings::new();
    let (server, address) = denied.start(false).await;
    let approve = Permissions::new(|request| async move {
        assert_eq!(request.options.len(), 1);
        assert_eq!(request.options[0].option_id, PermissionOptionId::new("no"));
        Some(PermissionOptionId::new("yes"))
    });
    let client = NetworkClient::connect(
        denied.endpoint(&address),
        denied.workspace.clone(),
        Some(approve),
    )
    .await
    .unwrap();
    let session = client.new_session(vec![]).await.unwrap().session_id;
    let response = client
        .start_text_prompt(session, vec!["forbidden".into()], TextMode::All, 1024)
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(response.text, "denied");
    assert!(!denied.workspace.join("allowed.txt").exists());
    client.close().await;
    stop(server, "approval-disabled").await;
    println!("network client, stdio bridge, scope, cancellation, and approval controls passed");
}
