//! Exercise the public crate against a real child and independent JSON fixtures.
use serde_json::{Value, json};
use soulsteads_acp::{
    Client, Error, Launch, PermissionDecision, Permissions, TextMode, protocol::*,
};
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
    let mut authenticated = false;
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
                let mut result =
                    json!({"protocolVersion":protocol,"agentCapabilities":{"loadSession":true}});
                if case == "auth" {
                    result["authMethods"] = json!([
                        {"id":"fixture-login","name":"Fixture login"},
                        {"id":"fixture-terminal","name":"Terminal login","type":"terminal"}
                    ]);
                }
                send(response(result));
            }
            Some("authenticate") => {
                assert_eq!(case, "auth");
                assert_eq!(v["params"]["methodId"], "fixture-login");
                authenticated = true;
                send(response(json!({})));
            }
            Some("session/new") => {
                if case == "auth" && !authenticated {
                    send(json!({"jsonrpc":"2.0","id":v["id"],"error":{
                        "code":-32000,"message":"Authentication required"
                    }}));
                } else {
                    send(response(json!({"sessionId":"fixture"})));
                }
            }
            Some("session/load" | "session/resume") => {
                assert_eq!(v["params"]["sessionId"], "fixture");
                send(response(json!({})));
            }
            Some("session/list") => {
                assert_eq!(v["params"]["cwd"], json!(std::env::current_dir().unwrap()));
                if v["params"].get("cursor").is_none() {
                    send(response(json!({
                        "sessions":[{"sessionId":"fixture","cwd":v["params"]["cwd"]}],
                        "nextCursor":"next"
                    })));
                } else {
                    assert_eq!(v["params"]["cursor"], "next");
                    send(response(json!({"sessions":[]})));
                }
            }
            Some("session/set_mode") => {
                assert_eq!(v["params"]["sessionId"], "fixture");
                if v["params"]["modeId"] == "reject" {
                    send(json!({"jsonrpc":"2.0","id":v["id"], "error":{
                        "code":-32601,"message":"Mode control unavailable"
                    }}));
                } else {
                    assert_eq!(v["params"]["modeId"], "plan");
                    send(response(json!({})));
                }
            }
            Some("session/set_config_option") => {
                assert_eq!(v["params"]["sessionId"], "fixture");
                match v["params"]["configId"].as_str() {
                    Some("model") => {
                        assert_eq!(v["params"]["value"], "fixture-model");
                        send(response(
                            json!({"configOptions":[{"id":"model","name":"Model","type":"select",
                            "currentValue":"fixture-model","options":[{"value":"fixture-model","name":"Fixture model"}]}]}),
                        ));
                    }
                    Some("verbose") => {
                        assert_eq!(v["params"]["type"], "boolean");
                        assert_eq!(v["params"]["value"], true);
                        send(response(json!({"configOptions":[]})));
                    }
                    other => panic!("unexpected fixture option {other:?}"),
                }
            }
            Some("session/prompt") => {
                pending = v["id"].clone();
                session = v["params"]["sessionId"].as_str().unwrap().to_owned();
                if case == "hang-turn" {
                    continue;
                }
                if case == "capture" {
                    let update = |sid: &str, payload: Value| json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":payload}});
                    let chunk = |text| json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}});
                    send(update(&session, chunk("planning ")));
                    send(update(
                        &session,
                        json!({"sessionUpdate":"tool_call","toolCallId":"a"}),
                    ));
                    send(update(&session, chunk("intermediate ")));
                    send(update(
                        &session,
                        json!({"sessionUpdate":"tool_call","toolCallId":"b"}),
                    ));
                    send(update(&session, chunk("final ")));
                    send(update("another-session", chunk("foreign")));
                    send(update(
                        &session,
                        json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"not output"}}),
                    ));
                    send(update(
                        &session,
                        json!({"sessionUpdate":"tool_call","toolCallId":"b"}),
                    ));
                    send(update(
                        &session,
                        json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed"}),
                    ));
                    for _ in 0..400 {
                        send(update(&session, chunk("é")));
                    }
                    send(response(json!({"stopReason":"end_turn"})));
                    continue;
                }
                send(
                    json!({"jsonrpc":"2.0","method":"session/request_permission","id":"permission","params":{
                        "sessionId":session, "toolCall":{"toolCallId":"fixture-tool"},
                        "options":[{"optionId":"never","kind":"reject_always","name":"Never"},
                                   {"optionId":"negative","kind":"reject_once","name":"No"},
                                   {"optionId":"yes","kind":"allow_once","name":"Allow fixture tool"},
                                   {"optionId":"always","kind":"allow_always","name":"Always"}]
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
                    Some("selected") if v["result"]["outcome"]["optionId"] == "negative" => {
                        "denied"
                    }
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
    for (choice, expected) in [
        (PermissionDecision::ApproveOnce, "selected"),
        (PermissionDecision::DenyOnce, "denied"),
        (PermissionDecision::Cancel, "cancelled"),
    ] {
        verify_permission(
            Some(Permissions::once(move |request| async move {
                assert_eq!(request.options.len(), 2);
                assert_eq!(request.tool_call.tool_call_id.0.as_ref(), "fixture-tool");
                choice
            })),
            expected,
        )
        .await;
    }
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

    let mut auth = Client::connect(launch("auth"), None).await.unwrap();
    assert!(matches!(
        auth.new_session(vec![]).await,
        Err(Error::Protocol(_))
    ));
    for id in ["unadvertised", "fixture-terminal"] {
        assert!(matches!(
            auth.authenticate(AuthMethodId::new(id)).await,
            Err(Error::UnsupportedAuthMethod)
        ));
    }
    auth.authenticate(AuthMethodId::new("fixture-login"))
        .await
        .unwrap();
    assert_eq!(
        auth.new_session(vec![]).await.unwrap().session_id,
        SessionId::new("fixture")
    );
    auth.shutdown().await.unwrap();

    let controls = Client::connect(launch("turn"), None).await.unwrap();
    let page = controls.list_sessions(None).await.unwrap();
    assert_eq!(page.sessions[0].session_id, SessionId::new("fixture"));
    assert_eq!(page.sessions[0].cwd, controls.working_directory());
    assert_eq!(page.next_cursor.as_deref(), Some("next"));
    assert!(
        controls
            .list_sessions(page.next_cursor)
            .await
            .unwrap()
            .sessions
            .is_empty()
    );
    let id = controls.new_session(vec![]).await.unwrap().session_id;
    controls
        .set_session_mode(id.clone(), SessionModeId::new("plan"))
        .await
        .unwrap();
    assert!(matches!(
        controls
            .set_session_mode(id.clone(), SessionModeId::new("reject"))
            .await,
        Err(Error::Protocol(_))
    ));
    let options = controls
        .set_session_config_option(
            id.clone(),
            SessionConfigId::new("model"),
            SessionConfigOptionValue::value_id(SessionConfigValueId::new("fixture-model")),
        )
        .await
        .unwrap();
    assert_eq!(options.config_options[0].id, SessionConfigId::new("model"));
    controls
        .set_session_config_option(
            id,
            SessionConfigId::new("verbose"),
            SessionConfigOptionValue::boolean(true),
        )
        .await
        .unwrap();
    controls.shutdown().await.unwrap();

    let client = Client::connect(launch("capture"), None).await.unwrap();
    let session = client.new_session(vec![]).await.unwrap().session_id;
    let mut listener = client.subscribe();
    let final_text = format!("final {}", "é".repeat(400));
    let completed = client
        .start_text_prompt(
            session.clone(),
            vec![],
            TextMode::AfterLastTool,
            final_text.len(),
        )
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(completed.response.stop_reason, StopReason::EndTurn);
    assert_eq!(completed.text, final_text);
    assert!(matches!(
        listener.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
    ));
    assert!(matches!(
        client.start_text_prompt(session.clone(), vec![], TextMode::All, 0),
        Err(Error::InvalidTextLimit)
    ));
    assert!(matches!(
        client
            .start_text_prompt(
                session.clone(),
                vec![],
                TextMode::AfterLastTool,
                final_text.len() - 1
            )
            .unwrap()
            .finish()
            .await,
        Err(Error::CaptureLimit)
    ));
    let all = format!("planning intermediate {final_text}");
    let completed = client
        .start_text_prompt(session, vec![], TextMode::All, all.len())
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert_eq!(completed.text, all);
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
    println!(
        "ACP stdio lifecycle, permissions, cancellation, framing, and bounded text capture passed"
    );
}
