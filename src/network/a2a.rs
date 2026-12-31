//! Optional A2A v1 text tasks. Each loopback address and bearer grants access
//! to exactly one operator-selected profile. No ACP session is shared.
use super::{
    NetworkError, Result, config,
    router::Worker,
    server::{Policy, bearer_valid},
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode, body::Incoming, header, server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinSet,
    time::timeout,
};
use uuid::Uuid;

const WORKING: &str = "TASK_STATE_WORKING";
const FAILED: &str = "TASK_STATE_FAILED";
const CANCELED: &str = "TASK_STATE_CANCELED";
const COMPLETED: &str = "TASK_STATE_COMPLETED";
const MAX_TASKS: usize = 64;
const MAX_RUNNING: usize = 4;
const CANCEL_WAIT: Duration = Duration::from_secs(7);

pub(super) struct Listener {
    socket: TcpListener,
    state: Arc<State>,
}

struct State {
    policy: Arc<Policy>,
    name: String,
    token: [u8; 32],
    url: String,
    registry: Mutex<Registry>,
}

#[derive(Default)]
struct Registry {
    tasks: VecDeque<Arc<Task>>,
    jobs: JoinSet<Result<()>>,
    cleanup_failed: bool,
}

struct Task {
    id: String,
    context: String,
    message_id: String,
    status: watch::Sender<Value>,
    cancel: watch::Sender<bool>,
}

impl Task {
    fn snapshot(&self, state: &str) -> Value {
        json!({"id":self.id, "contextId":self.context,"status":{"state":state}})
    }

    fn running(&self) -> bool {
        self.status.borrow()["status"]["state"] == WORKING
    }

    async fn cancel_and_wait(&self, wait: Duration) -> std::result::Result<Value, Value> {
        let mut status = self.status.subscribe();
        let finished = || json!({"code":-32002,"message":"Task already finished"});
        if status.borrow()["status"]["state"] != WORKING {
            return Err(finished());
        }
        self.cancel.send_replace(true);
        // Only the worker publishes terminal status. Timing out stops waiting, not the worker.
        let _ = timeout(
            wait,
            status.wait_for(|task| task["status"]["state"] != WORKING),
        )
        .await;
        let status = status.borrow();
        match status["status"]["state"].as_str() {
            Some(CANCELED) => Ok(status.clone()),
            Some(WORKING) => Err(
                json!({"code":-32000,"message":"Cancellation not confirmed; use GetTask",
                "data":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","domain":"a2a-protocol.org",
                "reason":"CANCELLATION_WAIT_TIMEOUT","metadata":{"taskId":self.id,"contextId":self.context}}]}),
            ),
            _ => Err(finished()),
        }
    }

    async fn run(&self, policy: Arc<Policy>, name: String, text: String) -> Result<()> {
        let profile = &policy.config.backends[&name];
        let workspace = &policy.config.workspace;
        let mut worker = Worker::open(profile, workspace, self.context.clone()).await?;
        let result = worker
            .peer_turn(profile, workspace, &text, self.cancel.subscribe())
            .await;
        worker.finish().await?;
        let status = match result? {
            Some(text) => {
                let mut task = self.snapshot(COMPLETED);
                task["artifacts"] = json!([{"artifactId":self.id,"parts":[{"text":text,"mediaType":"text/plain"}]}]);
                // Keep receipts within the native Harness peer's 16 KiB limit.
                if task.to_string().len() > 15 * 1024 {
                    return Err(NetworkError::Protocol);
                }
                task
            }
            None => self.snapshot(CANCELED),
        };
        self.status.send_replace(status);
        Ok(())
    }
}

impl Listener {
    pub(super) async fn bind(policy: &Arc<Policy>) -> Result<Vec<Self>> {
        let mut listeners = Vec::new();
        let mut tokens = vec![policy.token];
        for (name, profile) in &policy.config.backends {
            let Some(peer) = &profile.a2a else { continue };
            if !peer.listen.ip().is_loopback() {
                return Err(NetworkError::Configuration(
                    "A2A requires a loopback address",
                ));
            }
            let token = config::token_hash(&config::token(
                &peer.token_file,
                Some(&policy.config.workspace),
            )?);
            if tokens.contains(&token) {
                return Err(NetworkError::Configuration(
                    "use a distinct bearer for each A2A peer",
                ));
            }
            tokens.push(token);
            let socket = TcpListener::bind(peer.listen).await?;
            let url = format!("http://{}/a2a", socket.local_addr()?);
            listeners.push(Self {
                socket,
                state: Arc::new(State {
                    policy: policy.clone(),
                    name: name.clone(),
                    token,
                    url,
                    registry: Mutex::default(),
                }),
            });
        }
        Ok(listeners)
    }

    pub(super) async fn serve(self, mut stop: watch::Receiver<bool>) -> Result<()> {
        eprintln!(
            "soulsteads-acp: A2A {} on {}",
            self.state.name, self.state.url
        );
        let slots = Arc::new(Semaphore::new(16));
        let mut connections = JoinSet::new();
        let result = loop {
            tokio::select! {
                _ = stop.changed() => break Ok(()),
                Some(_) = connections.join_next() => {}
                accepted = self.socket.accept() => {
                    let (socket, _) = match accepted {
                        Ok(pair) => pair,
                        Err(err) => break Err(NetworkError::Io(err)),
                    };
                    let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
                    let state = self.state.clone();
                    connections.spawn(async move {
                        let _permit = permit;
                        let service = service_fn(move |req| {
                            let state = state.clone();
                            async move { Ok::<_,Infallible>(state.http(req).await) }
                        });
                        let connection = http1::Builder::new().keep_alive(false).max_buf_size(32*1024)
                            .serve_connection(TokioIo::new(socket), service);
                        let _ = timeout(Duration::from_secs(15), connection).await;
                    });
                }
            }
        };
        connections.shutdown().await;
        let mut registry = std::mem::take(&mut *self.state.registry.lock().expect("task registry"));
        for task in registry.tasks {
            task.cancel.send_replace(true);
        }
        while let Some(joined) = registry.jobs.join_next().await {
            registry.cleanup_failed |= !matches!(joined, Ok(Ok(())));
        }
        if registry.cleanup_failed {
            return Err(NetworkError::ChildCleanup);
        }
        result
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rpc {
    jsonrpc: String,
    id: Value,
    method: String,
    params: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Send {
    message: Message,
    #[serde(default)]
    configuration: Configuration,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
struct Configuration {
    return_immediately: bool,
    history_length: u32,
    accepted_output_modes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Message {
    message_id: String,
    role: String,
    parts: [Part; 1],
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Part {
    text: String,
    media_type: Option<String>,
}

type Reply = Response<Full<Bytes>>;
fn response(status: StatusCode, body: Value) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("static response headers")
}

impl State {
    async fn http(&self, request: Request<Incoming>) -> Reply {
        let headers = request.headers();
        if headers.contains_key(header::ORIGIN) || request.uri().query().is_some() {
            return response(StatusCode::FORBIDDEN, Value::Null);
        }
        if request.method() == Method::GET && request.uri().path() == "/.well-known/agent-card.json"
        {
            return response(
                StatusCode::OK,
                json!({
                    "name":self.name, "version":env!("CARGO_PKG_VERSION"),
                    "description":"Run a fresh ACP text task",
                    "supportedInterfaces":[{"url":self.url,"protocolBinding":"JSONRPC","protocolVersion":"1.0"}],
                    "capabilities":{"streaming":false,"pushNotifications":false},
                    "securitySchemes":{"bearer":{"httpAuthSecurityScheme":{"scheme":"Bearer"}}},
                    "securityRequirements":[{"schemes":{"bearer":{"list":[]}}}],
                    "defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],
                    "skills":[{"id":"run-task","name":"Run a task","description":"Return one text reply","tags":["general"]}]
                }),
            );
        }
        if request.method() != Method::POST || request.uri().path() != "/a2a" {
            return response(StatusCode::NOT_FOUND, Value::Null);
        }
        if !bearer_valid(headers, &self.token) {
            let mut denied = response(StatusCode::UNAUTHORIZED, Value::Null);
            denied.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
            return denied;
        }
        if headers.get("a2a-version").is_none_or(|v| v != "1.0")
            || !headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(';').next() == Some("application/json"))
        {
            return response(StatusCode::BAD_REQUEST, Value::Null);
        }
        let Ok(Ok(body)) = timeout(
            Duration::from_secs(3),
            Limited::new(request.into_body(), 32 * 1024).collect(),
        )
        .await
        else {
            return response(StatusCode::BAD_REQUEST, Value::Null);
        };
        let Ok(rpc) = serde_json::from_slice::<Rpc>(&body.to_bytes()) else {
            return response(StatusCode::BAD_REQUEST, Value::Null);
        };
        if rpc.jsonrpc != "2.0"
            || !(rpc.id.is_i64() || rpc.id.as_str().is_some_and(|s| s.len() <= 256))
        {
            return response(StatusCode::BAD_REQUEST, Value::Null);
        }
        let mut reply = json!({"jsonrpc":"2.0","id":rpc.id});
        match self.dispatch(&rpc.method, rpc.params).await {
            Ok(result) => reply["result"] = result,
            Err(error) => reply["error"] = error,
        }
        response(StatusCode::OK, reply)
    }

    async fn dispatch(&self, method: &str, params: Value) -> std::result::Result<Value, Value> {
        let invalid = || json!({"code":-32602,"message":"Invalid text task parameters"});
        match method {
            "SendMessage" => {
                let send: Send = serde_json::from_value(params).map_err(|_| invalid())?;
                let [part] = send.message.parts;
                if send.message.role != "ROLE_USER"
                    || send.message.message_id.trim().is_empty()
                    || send.message.message_id.len() > 256
                    || part.text.trim().is_empty()
                    || part.text.len() > 8192
                    || part.media_type.is_some_and(|v| v != "text/plain")
                    || send.configuration.history_length != 0
                    || send
                        .configuration
                        .accepted_output_modes
                        .iter()
                        .any(|v| v != "text/plain")
                {
                    return Err(invalid());
                }
                let task = self.admit(send.message.message_id, part.text)?;
                let mut status = task.status.subscribe();
                if !send.configuration.return_immediately
                    && task.running()
                    && timeout(Duration::from_secs(7), status.changed())
                        .await
                        .is_err()
                    && task.running()
                {
                    return Err(
                        json!({"code":-32000,"message":"Use GetTask for the admitted task",
                        "data":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","domain":"a2a-protocol.org",
                        "reason":"BLOCKING_WAIT_TIMEOUT","metadata":{"taskId":task.id,"contextId":task.context}}]}),
                    );
                }
                Ok(json!({"task":*status.borrow()}))
            }
            "GetTask" | "CancelTask" => {
                let id = params["id"].as_str().ok_or_else(invalid)?;
                if !params.as_object().is_some_and(|o| {
                    o.keys()
                        .all(|k| k == "id" || (k == "historyLength" && params[k] == 0))
                }) {
                    return Err(invalid());
                }
                let task = self
                    .registry
                    .lock()
                    .expect("task registry")
                    .tasks
                    .iter()
                    .find(|t| t.id == id)
                    .cloned()
                    .ok_or_else(|| json!({"code":-32001,"message":"Unknown task"}))?;
                if method == "CancelTask" {
                    return task.cancel_and_wait(CANCEL_WAIT).await;
                }
                Ok(task.status.borrow().clone())
            }
            _ => Err(json!({"code":-32601,"message":"Unknown method"})),
        }
    }

    fn admit(&self, message_id: String, text: String) -> std::result::Result<Arc<Task>, Value> {
        let mut registry = self.registry.lock().expect("task registry");
        while let Some(joined) = registry.jobs.try_join_next() {
            registry.cleanup_failed |= !matches!(joined, Ok(Ok(())));
        }
        if registry.tasks.iter().any(|t| t.message_id == message_id) {
            return Err(json!({"code":-32602,"message":"Message already admitted"}));
        }
        if registry.jobs.len() >= MAX_RUNNING || registry.cleanup_failed {
            return Err(json!({"code":-32000,"message":"Peer unavailable"}));
        }
        if registry.tasks.len() >= MAX_TASKS {
            let index = registry
                .tasks
                .iter()
                .position(|t| !t.running())
                .expect("more slots than workers");
            registry.tasks.remove(index);
        }
        let task = Arc::new(Task {
            id: Uuid::new_v4().to_string(),
            context: Uuid::new_v4().to_string(),
            message_id,
            status: watch::channel(Value::Null).0,
            cancel: watch::channel(false).0,
        });
        task.status.send_replace(task.snapshot(WORKING));
        registry.tasks.push_back(task.clone());
        let policy = self.policy.clone();
        let name = self.name.clone();
        registry.jobs.spawn(async move {
            if let Err(error) = task.run(policy, name, text).await {
                task.status.send_replace(task.snapshot(FAILED));
                if matches!(error, NetworkError::ChildCleanup) {
                    return Err(error);
                }
            }
            Ok(())
        });
        Ok(registry.tasks.back().expect("inserted task").clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working_task() -> Task {
        let task = Task {
            id: "task".into(),
            context: "context".into(),
            message_id: "message".into(),
            status: watch::channel(Value::Null).0,
            cancel: watch::channel(false).0,
        };
        task.status.send_replace(task.snapshot(WORKING));
        task
    }

    async fn publish_after_cancel(task: &Task, terminal: &str) {
        let mut request = task.cancel.subscribe();
        timeout(Duration::from_secs(1), request.wait_for(|cancel| *cancel))
            .await
            .unwrap()
            .unwrap();
        task.status.send_replace(task.snapshot(terminal));
    }

    #[tokio::test]
    async fn cancel_returns_confirmed_canceled_snapshot() {
        let task = working_task();
        let (reply, ()) = tokio::join!(
            task.cancel_and_wait(Duration::from_secs(1)),
            publish_after_cancel(&task, CANCELED),
        );
        assert_eq!(reply.unwrap(), task.snapshot(CANCELED));
    }

    #[tokio::test]
    async fn cancel_reports_not_cancelable_if_completion_wins() {
        let task = working_task();
        let (reply, ()) = tokio::join!(
            task.cancel_and_wait(Duration::from_secs(1)),
            publish_after_cancel(&task, COMPLETED),
        );
        assert_eq!(reply.unwrap_err()["code"], -32002);
        assert_eq!(*task.status.borrow(), task.snapshot(COMPLETED));
    }

    #[tokio::test]
    async fn cancel_wait_timeout_does_not_terminalize_task() {
        let task = working_task();
        let error = task.cancel_and_wait(Duration::ZERO).await.unwrap_err();
        assert_eq!(error["code"], -32000);
        assert_eq!(error["data"][0]["reason"], "CANCELLATION_WAIT_TIMEOUT");
        assert!(task.running());
        publish_after_cancel(&task, CANCELED).await;
        assert_eq!(*task.status.borrow(), task.snapshot(CANCELED));
    }
}
