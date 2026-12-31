use super::*;

fn receive(
    session: &mut Session,
    controls: &Controls,
    message: serde_json::Value,
) -> Vec<Route> {
    session
        .child(
            &message.to_string(),
            PermissionPolicy::Interactive { allow: false },
            controls,
        )
        .unwrap()
}

fn send(session: &mut Session, id: i64, method: &str, params: serde_json::Value) -> Route {
    session
        .client(
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string(),
            Path::new("/workspace"),
        )
        .unwrap()
}

fn setting(current: &str, choices: &[&str]) -> serde_json::Value {
    json!({"id":"effort","name":"Effort","type":"select","currentValue":current,
        "options":choices.iter().map(|choice| json!({"name":choice,"value":choice})).collect::<Vec<_>>()})
}

#[test]
fn concurrent_permissions_are_single_use_and_expire_independently() {
    let mut session = Session::managed("public".into());
    session.session = Some("native".into());
    session.text_turn(wire!(1), "run".into());
    let request = |session: &mut Session, number: i64| {
        let request = wire!({"params":{"sessionId":"native", "toolCall":{"toolCallId":format!("call-{number}")},
            "options":[{"kind":"allow_once","optionId":format!("yes-{number}")},
                       {"kind":"reject_once","optionId":format!("no-{number}")}]}});
        let Route::Client(offer) = session
            .child_request(
                "session/request_permission",
                &wire!(number),
                &request,
                PermissionPolicy::Interactive { allow: true },
            )
            .unwrap()
        else {
            panic!("expected a permission callback")
        };
        id(&offer["id"]).unwrap()
    };
    let answer = |session: &mut Session, key: &Id, choice: &str| {
        session.approval(
            wire!({"result":{"outcome":{"outcome":"selected","optionId":choice}}}),
            key.clone(),
        )
    };

    let first = request(&mut session, 10);
    let second = request(&mut session, 20);
    let third = request(&mut session, 30);
    assert!(
        matches!(answer(&mut session, &second, APPROVE), Route::Child(reply)
        if reply["id"] == 20 && reply["result"]["outcome"]["optionId"] == "yes-20")
    );
    assert!(matches!(answer(&mut session, &second, DENY), Route::Ignore));
    session.approvals.get_mut(&first).unwrap().deadline = Instant::now();
    assert!(
        matches!(session.expire().unwrap().as_slice(), [Route::Child(reply)]
        if *reply == cancelled(&wire!(10)))
    );
    assert!(matches!(
        answer(&mut session, &first, APPROVE),
        Route::Ignore
    ));
    assert!(
        matches!(answer(&mut session, &third, DENY), Route::Child(reply)
        if reply["id"] == 30 && reply["result"]["outcome"]["optionId"] == "no-30")
    );

    let late = request(&mut session, 10);
    session.approvals.get_mut(&late).unwrap().deadline = Instant::now();
    assert!(
        matches!(answer(&mut session, &late, APPROVE), Route::Child(reply)
        if reply == cancelled(&wire!(10)))
    );
    let pending = request(&mut session, 10);
    session
        .client_value(
            wire!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"public"}}),
            Path::new("/"),
        )
        .unwrap();
    assert!(
        matches!(session.cancelled_approvals().next(), Some(Route::Child(reply))
        if reply == cancelled(&wire!(10)))
    );
    assert!(matches!(
        answer(&mut session, &pending, APPROVE),
        Route::Ignore
    ));
}

#[test]
fn normalized_catalog_and_commands_reuse_the_scoped_native_session() {
    let mut session = Session::new(true);
    let policy = Controls {
        normalized_commands: true,
        native_commands: vec!["compact".to_owned()],
        modes: vec!["plan".to_owned(), "build".to_owned()],
        config_options: [("model".to_owned(), vec!["m1".to_owned(), "m2".to_owned()])].into(),
    };
    let child_reply = |id, result| json!({"jsonrpc":"2.0","id":id,"result":result});
    let update = |sid, update| {
        json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":sid,"update":update
        }})
    };
    let prompt = |session: &mut Session, id, text| {
        send(
            session,
            id,
            "session/prompt",
            json!({
                "sessionId":"session","prompt":[{"type":"text","text":text}]
            }),
        )
    };
    let offered = |commands| json!({"sessionUpdate":"available_commands_update","availableCommands":commands});
    send(&mut session, 1, "initialize", json!({"protocolVersion":1}));
    receive(
        &mut session,
        &policy,
        child_reply(1, json!({"protocolVersion":1})),
    );
    send(&mut session, 2, "session/new", json!({"cwd":"/workspace"}));
    let new = receive(
        &mut session,
        &policy,
        child_reply(
            2,
            json!({
                "sessionId":"session",
                "modes":{"currentModeId":"plan","availableModes":[
                    {"id":"plan","name":"Plan"},{"id":"build","name":"Build"}
                ]},
                "configOptions":[{"id":"model","name":"Model","category":"model","type":"select",
                    "currentValue":"m1","options":[{"value":"m1","name":"First"},{"value":"m2","name":"Second"}]}]
            }),
        ),
    );
    assert!(
        matches!(&new[..], [Route::Client(_), Route::Client(catalog)]
        if catalog.to_string().contains("available_commands_update") && !catalog.to_string().contains("compact"))
    );
    let native = receive(
        &mut session,
        &policy,
        update(
            "session",
            offered(json!([
                {"name":"compact","description":"Native compaction"},
                {"name":"help","description":"Native conflict"},
                {"name":"retry","description":"Unverified retry"}
            ])),
        ),
    );
    assert!(matches!(&native[..], [Route::Client(catalog)]
        if catalog.to_string().contains("Native compaction") && !catalog.to_string().contains("Native conflict")));
    assert!(
        matches!(prompt(&mut session, 3, "/help"), Route::Control { update: Some(update), .. }
        if update.to_string().contains("/compact"))
    );
    for (id, text) in [
        (4, "/retry"),
        (5, "/unknown"),
        (6, "/compact help"),
        (7, "/cancel!"),
    ] {
        assert!(
            matches!(prompt(&mut session, id, text), Route::Client(error)
            if error["error"]["code"] == -32602)
        );
    }
    assert!(matches!(send(&mut session, 17, "session/prompt", json!({
        "sessionId":"session","prompt":[{"type":"text","text":"ordinary"},{"type":"text","text":"/retry"}]
    })), Route::Client(error) if error["error"]["code"] == -32602));
    assert!(
        matches!(prompt(&mut session, 8, "/model m2"), Route::Child(request)
        if request["method"] == "session/set_config_option" && request["params"]["value"] == "m2")
    );
    let applied = receive(
        &mut session,
        &policy,
        child_reply(
            8,
            json!({
                "configOptions":[{"id":"model","name":"Model","category":"model","type":"select",
                    "currentValue":"m2","options":[{"value":"m1","name":"First"},{"value":"m2","name":"Second"}]}]
            }),
        ),
    );
    assert!(matches!(&applied[..], [Route::Control { reply, .. }]
        if reply["id"] == 8 && reply.to_string().contains("Current model: m2")));
    assert!(
        matches!(prompt(&mut session, 9, "/mode build"), Route::Child(request)
        if request["method"] == "session/set_mode" && request["params"]["modeId"] == "build")
    );
    let mode_change = receive(
        &mut session,
        &policy,
        child_reply(9, serde_json::Value::Null),
    );
    assert!(matches!(&mode_change[..], [Route::Control {reply, ..}]
        if reply["result"]["stopReason"] == "end_turn"
            && reply.to_string().contains("Current mode: build")));
    assert!(
        matches!(prompt(&mut session, 10, "/mode"), Route::Control { reply, .. }
        if reply.to_string().contains("Current mode: build"))
    );
    assert!(
        matches!(prompt(&mut session, 11, " /compact  "), Route::Child(request)
        if request["params"]["prompt"].as_array().unwrap()[0]["text"] == "/compact")
    );
    assert!(
        matches!(prompt(&mut session, 12, "/cancel"), Route::Control { child: Some(request), update: None, .. }
        if request["method"] == "session/cancel" && request["params"]["sessionId"] == "session")
    );
    assert!(matches!(
        prompt(&mut session, 13, "/cancel"),
        Route::Control {
            child: None,
            update: None,
            ..
        }
    ));
    receive(
        &mut session,
        &policy,
        child_reply(11, json!({"stopReason":"cancelled"})),
    );
    assert!(
        matches!(prompt(&mut session, 14, "/status"), Route::Control { reply, .. }
        if reply.to_string().contains("Last native turn: cancelled"))
    );
    receive(&mut session, &policy, update("session", offered(json!([]))));
    assert!(
        matches!(prompt(&mut session, 15, "/compact"), Route::Client(error) if error["error"]["code"] == -32602)
    );
    assert!(
        matches!(prompt(&mut session, 16, "Explain /retry"), Route::Child(request)
        if request["params"]["prompt"].as_array().unwrap()[0]["text"] == "Explain /retry")
    );
    receive(
        &mut session,
        &policy,
        child_reply(16, json!({"stopReason":"end_turn"})),
    );
    send(
        &mut session,
        19,
        "session/set_mode",
        json!({"sessionId":"session","modeId":"plan"}),
    );
    let plain = receive(
        &mut session,
        &policy,
        child_reply(19, serde_json::Value::Null),
    );
    assert!(
        matches!(&plain[..], [Route::Client(response)] if matches!(response["result"], Value::Null))
    );
    assert!(
        matches!(prompt(&mut session, 20, "/mode"), Route::Control {reply, ..}
        if reply.to_string().contains("Current mode: plan"))
    );
    assert!(matches!(
        prompt(&mut session, 21, "/model m2"),
        Route::Child(_)
    ));
    assert!(matches!(
        session.child(
            &child_reply(21, serde_json::Value::Null).to_string(),
            PermissionPolicy::Interactive { allow: false },
            &policy
        ),
        Err(NetworkError::Protocol)
    ));
}

#[test]
fn session_choices_are_authoritative_and_images_require_negotiation() {
    let mut session = Session::default();
    let controls = Controls {
        modes: vec!["plan".into(), "unknown".into()],
        config_options: [(
            "effort".into(),
            vec!["low".into(), "mid".into(), "unknown".into()],
        )]
        .into(),
        ..Controls::default()
    };
    assert!(matches!(
        send(&mut session, 1, "initialize", json!({"protocolVersion":1})),
        Route::Child(_)
    ));
    receive(
        &mut session,
        &controls,
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}),
    );
    assert!(matches!(
        send(&mut session, 2, "session/new", json!({"cwd":"/workspace"})),
        Route::Child(_)
    ));
    let update = |session_id, choices: serde_json::Value| {
        json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":session_id,"update":{"sessionUpdate":"config_option_update","configOptions":choices}
        }})
    };
    assert!(
        receive(
            &mut session,
            &controls,
            update("scope", json!([setting("mid", &["mid"])]))
        )
        .is_empty()
    );
    let new = receive(
        &mut session,
        &controls,
        json!({"jsonrpc":"2.0","id":2,"result":{
            "sessionId":"scope","modes":{"currentModeId":"full","availableModes":[{"id":"plan","name":"Plan"}]},
            "configOptions":[setting("low", &["low"])]
        }}),
    );
    assert!(
        matches!(&new[..], [Route::Client(msg)] if msg["result"].get("modes").is_none()
        && msg["result"]["configOptions"].as_array().unwrap()[0]["currentValue"] == "low")
    );
    let select = |session: &mut Session, id: i64, value: &str| {
        send(
            session,
            id,
            "session/set_config_option",
            json!({"sessionId":"scope","configId":"effort","value":value}),
        )
    };
    assert!(matches!(
        select(&mut session, 3, "unknown"),
        Route::Client(_)
    ));
    assert!(matches!(select(&mut session, 4, "mid"), Route::Client(_)));
    assert!(matches!(
        send(
            &mut session,
            5,
            "session/prompt",
            json!({"sessionId":"scope","prompt":[
                {"type":"image","mimeType":"image/png","data":"AA=="}
            ]})
        ),
        Route::Client(_)
    ));
    assert!(receive(&mut session, &controls, update("other", json!([]))).is_empty());
    assert!(matches!(select(&mut session, 6, "low"), Route::Child(_)));
    assert!(matches!(select(&mut session, 7, "low"), Route::Client(_)));
    receive(
        &mut session,
        &controls,
        json!({"jsonrpc":"2.0","id":6,"result":{
            "configOptions":[setting("mid", &["mid"])]
        }}),
    );
    assert!(matches!(select(&mut session, 8, "low"), Route::Client(_)));
    receive(
        &mut session,
        &controls,
        update("scope", json!([setting("low", &["low"])])),
    );
    assert!(matches!(select(&mut session, 9, "low"), Route::Child(_)));
}
