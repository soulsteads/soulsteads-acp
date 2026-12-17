//! Exercise the public crate against a real child and independent JSON fixtures.
use serde_json::{Value, json};
use soulsteads_acp::{Client, Error, Launch, Permissions, protocol::*};
use std::{
    io::{BufRead, Write},
    time::Duration,
};

fn fixture(case: &str) {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    let mut send = |v: Value| {
        writeln!(stdout, "{v}").unwrap();
        stdout.flush().unwrap();
    };
    let mut pending = Value::Null;
    let mut session = String::new();
    for line in stdin.lock().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let response = |result| json!({"jsonrpc":"2.0","id":v["id"],"result":result});
        match v["method"].as_str() {
            Some("initialize") => {
                if case == "silent" {
                    continue;
                }
                if case == "oversized" {
                    send(response(json!({"pad": "x".repeat(2 * 1024 * 1024)})));
                    continue;
                }
                let protocol = if case == "wrong-version" { 2 } else { 1 };
                send(response(
                    json!({"protocolVersion":protocol,"agentCapabilities":{"loadSession":true}}),
                ));
            }
            Some("session/new") => send(response(json!({"sessionId":"fixture"}))),
            Some("session/load" | "session/resume") => {
                assert_eq!(v["params"]["sessionId"], "fixture");
                send(response(json!({})));
            }
            Some("session/prompt") => {
                pending = v["id"].clone();
                session = v["params"]["sessionId"].as_str().unwrap().to_owned();
                if case == "hang-turn" {
                    continue;
                }
                send(
                    json!({"jsonrpc":"2.0","method":"session/request_permission","id":"permission","params":{
                        "sessionId":session, "toolCall":{"toolCallId":"fixture-tool"},
                        "options":[{"optionId":"yes","kind":"allow_once","name":"Allow fixture tool"}]
                    }}),
                );
            }
            Some("session/cancel") => {
                assert_eq!(v["params"]["sessionId"], session);
                send(json!({"jsonrpc":"2.0","id":pending,"result":{"stopReason":"cancelled"}}));
            }
            None if v["id"] == "permission" => {
                if case == "cancel-turn" {
                    continue;
                }
                let text = match v["result"]["outcome"]["outcome"].as_str() {
                    Some("selected") if v["result"]["outcome"]["optionId"] == "yes" => "selected",
                    Some("cancelled") => "cancelled",
                    _ => panic!("unexpected permission outcome {v}"),
                };
                send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":{
                        "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text},"_meta":{"fixture":true}
                    }}}),
                );
                send(json!({"jsonrpc":"2.0","id":pending,"result":{"stopReason":"end_turn"}}));
            }
            other => panic!("unexpected message {other:?}: {v}"),
        }
    }
}

fn launch(case: &str) -> Launch {
    let mut options = Launch::new(
        std::env::current_exe().unwrap(),
        std::env::current_dir().unwrap(),
    );
    options
        .env
        .insert("SOULSTEADS_ACP_TEST_PEER".into(), case.into());
    options.request_timeout = Duration::from_secs(2);
    options.prompt_timeout = Duration::from_secs(2);
    options
}

async fn verify_permission(handler: Option<Permissions>, expected: &str) {
    let client = Client::connect(launch("turn"), handler).await.unwrap();
    assert!(client.initialized().agent_capabilities.load_session);
    let session = client.new_session(vec![]).await.unwrap().session_id;
    client.load_session(session.clone(), vec![]).await.unwrap();
    client
        .resume_session(session.clone(), vec![])
        .await
        .unwrap();
    let mut events = client.subscribe();
    let turn = client
        .start_prompt(session.clone(), vec!["test".into()])
        .unwrap();
    let result = turn.finish().await.unwrap();
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    let update = events.try_recv().unwrap();
    assert_eq!(update.session_id, session);
    assert_eq!(update.update["content"]["text"], expected);
    assert_eq!(update.update["_meta"]["fixture"], true);
    client.shutdown().await.unwrap();
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Ok(case) = std::env::var("SOULSTEADS_ACP_TEST_PEER") {
        return fixture(&case);
    }
    verify_permission(None, "cancelled").await;
    verify_permission(
        Some(Permissions::new(|_| async {
            Some(PermissionOptionId::new("yes"))
        })),
        "selected",
    )
    .await;
    verify_permission(
        Some(Permissions::new(|_| async {
            Some(PermissionOptionId::new("unoffered"))
        })),
        "cancelled",
    )
    .await;
    let mut slow_permission = launch("turn");
    slow_permission.permission_timeout = Duration::from_millis(30);
    let client = Client::connect(
        slow_permission,
        Some(Permissions::new(|_| std::future::pending())),
    )
    .await
    .unwrap();
    let session = client.new_session(vec![]).await.unwrap().session_id;
    let mut updates = client.subscribe();
    client
        .start_prompt(session, vec!["wait".into()])
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(
        updates.try_recv().unwrap().update["content"]["text"],
        "cancelled"
    );
    client.shutdown().await.unwrap();
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let started = entered.clone();
    let client = Client::connect(
        launch("cancel-turn"),
        Some(Permissions::new(move |_| {
            started.notify_one();
            std::future::pending()
        })),
    )
    .await
    .unwrap();
    let session = client.new_session(vec![]).await.unwrap().session_id;
    let turn = client
        .start_prompt(session.clone(), vec!["wait".into()])
        .unwrap();
    assert!(matches!(
        client.start_prompt(session.clone(), vec![]),
        Err(Error::Busy)
    ));
    tokio::time::timeout(Duration::from_secs(1), entered.notified())
        .await
        .unwrap();
    assert!(!client.cancel(&SessionId::new("other")).unwrap());
    assert!(client.cancel(&session).unwrap());
    assert_eq!(
        turn.finish().await.unwrap().stop_reason,
        StopReason::Cancelled
    );
    assert!(!client.cancel(&session).unwrap());
    client.shutdown().await.unwrap();

    let mut fast_timeout = launch("hang-turn");
    fast_timeout.prompt_timeout = Duration::from_millis(80);
    let client = Client::connect(fast_timeout, None).await.unwrap();
    let session = client.new_session(vec![]).await.unwrap().session_id;
    let turn = client
        .start_prompt(session.clone(), vec!["hang".into()])
        .unwrap();
    assert!(matches!(turn.finish().await, Err(Error::Timeout)));
    assert!(matches!(
        client.start_prompt(session, vec![]),
        Err(Error::Closed)
    ));
    client.shutdown().await.unwrap();

    assert!(matches!(
        Client::connect(launch("wrong-version"), None).await,
        Err(Error::Version)
    ));
    let mut silent = launch("silent");
    silent.request_timeout = Duration::from_millis(100);
    assert!(matches!(
        Client::connect(silent, None).await,
        Err(Error::Timeout)
    ));
    assert!(Client::connect(launch("oversized"), None).await.is_err());
    println!("ACP stdio lifecycle, permissions, cancellation, and framing passed");
}
