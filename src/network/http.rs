//! Authenticated Streamable HTTP transport for the ACP v1 session actor.
use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode, Version,
    body::{Frame, Incoming},
    header,
    server::conn::http2,
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    task::JoinSet,
    time,
};
use uuid::Uuid;

use super::{
    NetworkError, Result,
    json::{Value, parse},
    router::Router,
    rpc::{self, Id, Route, Session},
    server::{self, IDLE, Policy, STARTUP},
};
use crate::wire;

pub(super) const CONNECTION: &str = "acp-connection-id";
pub(super) const SESSION: &str = "acp-session-id";
const MAX_ACTORS: usize = 16;
const MAX_INPUTS: usize = 8;
const MAX_READING_POSTS: usize = 16;
const MAX_OUTPUTS: usize = 32;
const MAX_BUFFERED_OUTPUT: usize = 4 * 1024 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(15);
const DELETE_GRACE: Duration = Duration::from_secs(20);
pub(super) const SSE: &str = "text/event-stream";
pub(super) const JSON: &str = "application/json";

type Body = UnsyncBoxBody<Bytes, Infallible>;
type Reply = Response<Body>;
#[derive(Default)]
struct Registry {
    active: HashMap<Uuid, Arc<Connection>>,
    closed: HashMap<Uuid, time::Instant>,
}

pub(super) struct Service {
    policy: Arc<Policy>,
    connections: Mutex<Registry>,
    actors: Mutex<JoinSet<()>>,
    permits: Arc<Semaphore>,
    post_slots: Arc<Semaphore>,
    stop: watch::Receiver<bool>,
    cleanup_failed: AtomicBool,
}

impl Service {
    pub(super) fn new(policy: Arc<Policy>, stop: watch::Receiver<bool>) -> Arc<Self> {
        Arc::new(Self {
            policy,
            connections: Mutex::new(Registry::default()),
            actors: Mutex::new(JoinSet::new()),
            permits: Arc::new(Semaphore::new(MAX_ACTORS)),
            post_slots: Arc::new(Semaphore::new(MAX_READING_POSTS)),
            stop,
            cleanup_failed: AtomicBool::new(false),
        })
    }

    pub(super) async fn serve(
        self: Arc<Self>,
        io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        mut stop: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut builder = http2::Builder::new(TokioExecutor::new());
        builder
            .timer(TokioTimer::new())
            .max_concurrent_streams(24)
            .max_header_list_size(16 * 1024)
            .max_send_buf_size(64 * 1024)
            .keep_alive_interval(Duration::from_secs(30))
            .keep_alive_timeout(Duration::from_secs(10));
        let connection = builder.serve_connection(
            TokioIo::new(io),
            service_fn(move |request| {
                let service = self.clone();
                async move { Ok::<_, Infallible>(service.request(request).await) }
            }),
        );
        tokio::select! {
            _ = stop.changed() => {}
            _ = connection => {}
        }
        Ok(())
    }

    pub(super) async fn shutdown(&self) -> Result<()> {
        let mut actors = std::mem::take(&mut *self.actors.lock().expect("actor registry"));
        while let Some(result) = actors.join_next().await {
            self.observe_join(result);
        }
        if self.cleanup_failed.load(Ordering::Relaxed) {
            return Err(NetworkError::ChildCleanup);
        }
        Ok(())
    }

    fn observe_join(&self, outcome: std::result::Result<(), tokio::task::JoinError>) {
        if outcome.is_err() {
            self.report_cleanup_failure();
        }
    }

    fn report_cleanup_failure(&self) {
        self.cleanup_failed.store(true, Ordering::Relaxed);
        eprintln!("soulsteads-acp: HTTP child cleanup failed");
    }

    async fn request(self: &Arc<Self>, request: Request<Incoming>) -> Reply {
        let (parts, body) = request.into_parts();
        let headers = parts.headers;
        if parts.version != Version::HTTP_2 {
            return status(StatusCode::HTTP_VERSION_NOT_SUPPORTED);
        }
        if parts.uri.path() != "/acp" || parts.uri.query().is_some() {
            return status(StatusCode::NOT_FOUND);
        }
        if !server::bearer_valid(&headers, &self.policy.token) {
            let mut reply = status(StatusCode::UNAUTHORIZED);
            reply.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
            return reply;
        }
        if headers.contains_key(header::ORIGIN) {
            return status(StatusCode::FORBIDDEN);
        }
        if *self.stop.borrow() {
            return status(StatusCode::SERVICE_UNAVAILABLE);
        }

        let (Ok(connection), Ok(session)) = (
            scope_header(&headers, CONNECTION),
            scope_header(&headers, SESSION),
        ) else {
            return status(StatusCode::BAD_REQUEST);
        };
        if parts.method == Method::POST {
            return self.post(&headers, body, connection, session).await;
        }
        if !matches!(parts.method, Method::GET | Method::DELETE) {
            let mut reply = status(StatusCode::METHOD_NOT_ALLOWED);
            reply.headers_mut().insert(
                header::ALLOW,
                header::HeaderValue::from_static("GET, POST, DELETE"),
            );
            return reply;
        }
        if headers.contains_key(header::CONTENT_LENGTH)
            && !headers
                .get(header::CONTENT_LENGTH)
                .is_some_and(|value| value == "0")
        {
            return status(StatusCode::BAD_REQUEST);
        }
        if !hyper::body::Body::is_end_stream(&body) {
            return status(StatusCode::BAD_REQUEST);
        }
        let Some(connection) = connection else {
            return status(StatusCode::BAD_REQUEST);
        };
        if parts.method == Method::DELETE {
            if session.is_some() {
                return status(StatusCode::BAD_REQUEST);
            }
            return status(self.delete(connection));
        }
        let Some(handle) = self.lookup(connection) else {
            return status(StatusCode::NOT_FOUND);
        };
        match parts.method {
            Method::GET => {
                if headers.contains_key("last-event-id") {
                    return status(StatusCode::BAD_REQUEST);
                }
                if !accepts_sse(&headers) {
                    return status(StatusCode::NOT_ACCEPTABLE);
                }
                match handle.subscribe(session) {
                    Ok(receiver) => stream_response(receiver, handle.stop.clone()),
                    Err(code) => status(code),
                }
            }
            _ => status(StatusCode::BAD_REQUEST),
        }
    }

    async fn post(
        self: &Arc<Self>,
        headers: &HeaderMap,
        body: Incoming,
        connection: Option<&str>,
        session: Option<&str>,
    ) -> Reply {
        if !headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|media| {
                media
                    .split(';')
                    .next()
                    .is_some_and(|media| media.trim().eq_ignore_ascii_case(JSON))
            })
        {
            return status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let Ok(slot) = self.post_slots.clone().try_acquire_owned() else {
            return status(StatusCode::TOO_MANY_REQUESTS);
        };
        let body =
            match time::timeout(STARTUP, Limited::new(body, wire::MAX_FRAME - 1).collect()).await {
                Ok(Ok(body)) => body.to_bytes(),
                Ok(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
                    return status(StatusCode::PAYLOAD_TOO_LARGE);
                }
                Ok(Err(_)) => return status(StatusCode::BAD_REQUEST),
                Err(_) => return status(StatusCode::REQUEST_TIMEOUT),
            };
        let Ok(value) = std::str::from_utf8(&body)
            .map_err(|_| ())
            .and_then(|input| parse(input).map_err(|_| ()))
        else {
            return json_response(
                StatusCode::BAD_REQUEST,
                &rpc::error(&Value::Null, -32700, "Parse error"),
            );
        };
        if !valid_envelope(&value) {
            return json_response(
                StatusCode::BAD_REQUEST,
                &rpc::error(&Value::Null, -32600, "Invalid Request"),
            );
        }
        if value["method"] == "initialize" {
            if connection.is_some() || session.is_some() || rpc::id(&value["id"]).is_none() {
                return status(StatusCode::BAD_REQUEST);
            }
            return self.initialize(value).await;
        }
        let Some(connection) = connection else {
            return status(StatusCode::BAD_REQUEST);
        };
        let Some(handle) = self.lookup(connection) else {
            return status(StatusCode::NOT_FOUND);
        };
        let (reply, received) = oneshot::channel();
        if handle
            .input
            .try_send(Post {
                value,
                session: session.map(str::to_owned),
                reply,
                _slot: slot,
            })
            .is_err()
        {
            return status(if *handle.stop.borrow() {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::TOO_MANY_REQUESTS
            });
        }
        match time::timeout(STARTUP, received).await {
            Ok(Ok(code)) => status(code),
            Ok(Err(_)) => status(StatusCode::NOT_FOUND),
            Err(_) => status(StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    fn lookup(&self, raw: &str) -> Option<Arc<Connection>> {
        let key = connection_id(raw)?;
        let handle = self
            .connections
            .lock()
            .expect("connection registry")
            .active
            .get(&key)?
            .clone();
        let alive = !*handle.stop.borrow();
        alive.then_some(handle)
    }

    fn delete(&self, raw: &str) -> StatusCode {
        let Some(key) = connection_id(raw) else {
            return StatusCode::NOT_FOUND;
        };
        let mut registry = self.connections.lock().expect("connection registry");
        if let Some(handle) = registry.active.remove(&key) {
            handle.stop.send_replace(true);
            return StatusCode::ACCEPTED;
        }
        // The stock TS SDK drops its SSE readers before issuing DELETE.
        // Retain only a short-lived acknowledgement marker, without any data
        // or authorization to reopen the attachment.
        if registry
            .closed
            .remove(&key)
            .is_some_and(|deadline| deadline > time::Instant::now())
        {
            StatusCode::ACCEPTED
        } else {
            StatusCode::NOT_FOUND
        }
    }

    fn finished(&self, key: Uuid) {
        let mut registry = self.connections.lock().expect("connection registry");
        if registry.active.remove(&key).is_none() {
            return;
        }
        let now = time::Instant::now();
        registry.closed.retain(|_, deadline| *deadline > now);
        if registry.closed.len() < MAX_ACTORS * 4 {
            registry.closed.insert(key, now + DELETE_GRACE);
        }
    }

    async fn initialize(self: &Arc<Self>, value: Value) -> Reply {
        let Ok(permit) = self.permits.clone().try_acquire_owned() else {
            return status(StatusCode::TOO_MANY_REQUESTS);
        };
        let mut session = Router::initial(&self.policy.config);
        let first = match session.client_value(value, &self.policy.config.workspace) {
            Ok(Route::Child(value)) => value,
            Ok(Route::Client(error)) => return json_response(StatusCode::BAD_REQUEST, &error),
            _ => return status(StatusCode::BAD_REQUEST),
        };
        let key = Uuid::new_v4();
        let (handle, actor) = Connection::new();
        let (reply, initialized) = oneshot::channel();
        {
            let mut actors = self.actors.lock().expect("actor registry");
            while let Some(result) = actors.try_join_next() {
                self.observe_join(result);
            }
            if *self.stop.borrow() {
                return status(StatusCode::SERVICE_UNAVAILABLE);
            }
            self.connections
                .lock()
                .expect("connection registry")
                .active
                .insert(key, handle.clone());
            let service = self.clone();
            actors.spawn(async move {
                let _permit = permit;
                let result = actor
                    .run(&service.policy, session, first, reply, service.stop.clone())
                    .await;
                service.finished(key);
                handle.stop.send_replace(true);
                if matches!(result, Err(NetworkError::ChildCleanup)) {
                    service.report_cleanup_failure();
                }
            });
        }
        let mut value = match time::timeout(STARTUP, initialized).await {
            Ok(Ok(value)) => value,
            _ => return status(StatusCode::BAD_GATEWAY),
        };
        if value["result"].is_object() {
            value["result"]["connectionId"] = Value::String(key.to_string());
            let mut reply = json_response(StatusCode::OK, &value);
            reply.headers_mut().insert(
                CONNECTION,
                key.to_string().parse().expect("UUID is a header value"),
            );
            reply
        } else {
            json_response(StatusCode::BAD_REQUEST, &value)
        }
    }
}

fn connection_id(raw: &str) -> Option<Uuid> {
    let key = Uuid::parse_str(raw).ok()?;
    (key.to_string() == raw).then_some(key)
}

pub(super) fn scope_header<'a>(
    headers: &'a HeaderMap,
    key: &str,
) -> std::result::Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(key).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| ())?;
    if value.is_empty() || value.len() > 256 || values.next().is_some() {
        return Err(());
    }
    Ok(Some(value))
}

fn accepts_sse(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| {
            let mut fields = part.trim().split(';');
            fields.next() == Some(SSE)
                && !fields.any(|part| {
                    part.trim()
                        .strip_prefix("q=")
                        .and_then(|q| q.parse::<f32>().ok())
                        .is_some_and(|q| q <= 0.0)
                })
        })
}

pub(super) fn valid_envelope(value: &Value) -> bool {
    value.is_object()
        && value["jsonrpc"] == "2.0"
        && if value.get("method").is_some() {
            value["method"].is_string()
                && value.get("result").is_none()
                && value.get("error").is_none()
                && (value.get("id").is_none() || rpc::id(&value["id"]).is_some())
        } else {
            rpc::id(&value["id"]).is_some()
                && (value.get("result").is_some() != value.get("error").is_some())
        }
}

fn status(code: StatusCode) -> Reply {
    Response::builder()
        .status(code)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::new()).boxed_unsync())
        .expect("valid HTTP response")
}

fn json_response(code: StatusCode, value: &Value) -> Reply {
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, JSON)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(value.to_string())).boxed_unsync())
        .expect("valid JSON response")
}

struct Post {
    value: Value,
    session: Option<String>,
    reply: oneshot::Sender<StatusCode>,
    _slot: OwnedSemaphorePermit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Connection,
    Session,
}

/// The method and its protocol-owned session parameter determine the POST route.
pub(super) fn request_scope(value: &Value) -> Result<(Scope, Option<&str>)> {
    let method = value["method"].as_str().ok_or(NetworkError::Protocol)?;
    let param = value["params"].get("sessionId");
    match method {
        "initialize" | "authenticate" | "session/new" | "session/list" if param.is_some() => {
            return Err(NetworkError::Protocol);
        }
        // A load or resume is an attachment request on the connection.
        // The session stream can only open after it succeeds.
        "session/load" | "session/resume" => {
            session_id(param.ok_or(NetworkError::Protocol)?).ok_or(NetworkError::Protocol)?;
            return Ok((Scope::Connection, None));
        }
        "session/prompt"
        | "session/cancel"
        | "session/fork"
        | "session/set_mode"
        | "session/set_config_option"
            if param.is_none() =>
        {
            return Err(NetworkError::Protocol);
        }
        _ => {}
    }
    match param {
        None => Ok((Scope::Connection, None)),
        Some(param) => Ok((
            Scope::Session,
            Some(session_id(param).ok_or(NetworkError::Protocol)?),
        )),
    }
}

pub(super) fn session_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty() && id.len() <= 256 && id.bytes().all(|byte| byte.is_ascii_graphic())
    })
}

/// The wrapper emits only session updates and live permission requests.
pub(super) fn agent_event(
    value: &Value,
    scope: Scope,
    attached: Option<&str>,
) -> Result<Option<Id>> {
    if scope != Scope::Session
        || attached.is_none()
        || session_id(&value["params"]["sessionId"]) != attached
        || value.get("result").is_some()
        || value.get("error").is_some()
    {
        return Err(NetworkError::Protocol);
    }
    match value["method"].as_str() {
        Some("session/update")
            if value.get("id").is_none() && value["params"]["update"].is_object() =>
        {
            Ok(None)
        }
        Some("session/request_permission") => {
            Ok(Some(rpc::id(&value["id"]).ok_or(NetworkError::Protocol)?))
        }
        _ => Err(NetworkError::Protocol),
    }
}

/// Before attachment the connection stream can carry only the pending load's
/// updates, not callbacks or traffic for another session.
pub(super) fn load_update(value: &Value, loading: Option<&str>) -> Result<()> {
    if value["method"] != "session/update" {
        return Err(NetworkError::Protocol);
    }
    agent_event(value, Scope::Session, loading).map(|_| ())
}

struct Message {
    bytes: Bytes,
    _permit: OwnedSemaphorePermit,
}

struct Streams {
    session_id: Option<String>,
    connection: Option<mpsc::Receiver<Message>>,
    session: Option<mpsc::Receiver<Message>>,
}

struct Connection {
    input: mpsc::Sender<Post>,
    streams: Arc<Mutex<Streams>>,
    stop: watch::Sender<bool>,
}

struct Actor {
    input: mpsc::Receiver<Post>,
    streams: Arc<Mutex<Streams>>,
    connection: mpsc::Sender<Message>,
    session: mpsc::Sender<Message>,
    budget: Arc<Semaphore>,
    stop: watch::Receiver<bool>,
    shutdown: watch::Sender<bool>,
    routes: HashMap<Id, ReplyRoute>,
}

struct ReplyRoute {
    scope: Scope,
    load: bool,
}

impl Connection {
    fn new() -> (Arc<Self>, Actor) {
        let (input, from_http) = mpsc::channel(MAX_INPUTS);
        let (connection, connection_stream) = mpsc::channel(MAX_OUTPUTS);
        let (session, session_stream) = mpsc::channel(MAX_OUTPUTS);
        let (stop, stopped) = watch::channel(false);
        let streams = Arc::new(Mutex::new(Streams {
            connection: Some(connection_stream),
            session: Some(session_stream),
            session_id: None,
        }));
        let handle = Arc::new(Self {
            input,
            streams: streams.clone(),
            stop: stop.clone(),
        });
        let actor = Actor {
            input: from_http,
            streams,
            connection,
            session,
            budget: Arc::new(Semaphore::new(MAX_BUFFERED_OUTPUT)),
            stop: stopped,
            shutdown: stop,
            routes: HashMap::new(),
        };
        (handle, actor)
    }

    fn subscribe(
        &self,
        session: Option<&str>,
    ) -> std::result::Result<mpsc::Receiver<Message>, StatusCode> {
        let mut streams = self.streams.lock().expect("stream subscriptions");
        if *self.stop.borrow() {
            return Err(StatusCode::NOT_FOUND);
        }
        let selected = match session {
            None => &mut streams.connection,
            Some(session) if streams.session_id.as_deref() == Some(session) => &mut streams.session,
            Some(_) => return Err(StatusCode::NOT_FOUND),
        };
        selected.take().ok_or(StatusCode::CONFLICT)
    }
}

struct StreamLease {
    input: mpsc::Receiver<Message>,
    tick: time::Interval,
    stop: watch::Sender<bool>,
}

impl Drop for StreamLease {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

fn stream_response(receiver: mpsc::Receiver<Message>, stop: watch::Sender<bool>) -> Reply {
    let tick = time::interval_at(time::Instant::now() + HEARTBEAT, HEARTBEAT);
    let sse = stream::unfold(
        (
            StreamLease {
                input: receiver,
                tick,
                stop,
            },
            true,
        ),
        |(mut lease, first)| async move {
            let bytes = if first {
                Bytes::from_static(b": connected\n\n")
            } else {
                tokio::select! {
                    biased;
                    input = lease.input.recv() => input?.bytes,
                    _ = lease.tick.tick() => Bytes::from_static(b": keepalive\n\n"),
                }
            };
            Some((Ok::<_, Infallible>(Frame::data(bytes)), (lease, false)))
        },
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, SSE)
        .header(header::CACHE_CONTROL, "no-cache, no-store")
        .header("x-accel-buffering", "no")
        .body(StreamBody::new(sse).boxed_unsync())
        .expect("valid SSE response")
}

impl Actor {
    async fn run(
        mut self,
        policy: &Policy,
        session: Session,
        first: Value,
        reply: oneshot::Sender<Value>,
        mut stop: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut router = Router::start(&policy.config, session)?;
        let mut local_stop = self.stop.clone();
        let drive = async {
            router.deliver(Route::Child(first)).await?;
            let value = time::timeout(STARTUP, async {
                loop {
                    let event = router.next().await;
                    let replies = router.receive(event).await?.ok_or(NetworkError::Closed)?;
                    if let Some(value) = replies.into_iter().next() {
                        return Ok::<_, NetworkError>(value);
                    }
                }
            })
            .await
            .map_err(|_| NetworkError::Timeout)??;
            let initialized = value["result"].is_object();
            reply.send(value).map_err(|_| NetworkError::Closed)?;
            if !initialized {
                return Ok(());
            }
            let idle = time::sleep(IDLE);
            tokio::pin!(idle);
            let subscribe_deadline = time::Instant::now() + STARTUP;
            loop {
                let deadline = router.session().deadline();
                let no_stream = self
                    .streams
                    .lock()
                    .expect("stream subscriptions")
                    .connection
                    .is_some();
                tokio::select! {
                    _ = &mut idle => break Err(NetworkError::Timeout),
                    _ = time::sleep_until(subscribe_deadline), if no_stream => {
                        if self.streams.lock().expect("stream subscriptions").connection.is_some() {
                            break Err(NetworkError::Timeout);
                        }
                    }
                    _ = server::wait_deadline(deadline) => {
                        for route in router.session_mut().expire()? {
                            for message in router.deliver(route).await? {
                                self.emit(message, None)?;
                            }
                        }
                    }
                    incoming = self.input.recv() => {
                        let Some(post) = incoming else { break Ok(()); };
                        self.accept(post, &mut router, policy).await?;
                    }
                    event = router.next() => {
                        let Some(messages) = router.receive(event).await? else { break Ok(()); };
                        self.register_session(router.session())?;
                        self.emit_child_messages(messages, router.session().session_id())?;
                    }
                }
                idle.as_mut().reset(time::Instant::now() + IDLE);
            }
        };
        let result = tokio::select! {
            biased;
            _ = stop.changed() => Ok(()),
            _ = local_stop.changed() => Ok(()),
            result = drive => result,
        };

        // Close both delivery scopes before waiting for the child to drain.
        self.shutdown.send_replace(true);
        drop(self);
        router.finish().await?;
        result
    }

    fn register_session(&self, session: &Session) -> Result<()> {
        if let Some(id) = session.session_id() {
            if !id.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(NetworkError::Protocol);
            }
            let mut streams = self.streams.lock().expect("stream subscriptions");
            if streams.session_id.is_none() {
                streams.session_id = Some(id.to_owned());
            }
        }
        Ok(())
    }

    async fn accept(&mut self, post: Post, router: &mut Router<'_>, policy: &Policy) -> Result<()> {
        let scope = match post_scope(&post, router.session()) {
            Ok(scope) => scope,
            Err(code) => {
                let _ = post.reply.send(code);
                return Ok(());
            }
        };

        // A cancelled HTTP task must not admit an item that is merely queued.
        // Once accepted, any response loss leaves the caller's outcome unknown.
        if post.reply.send(StatusCode::ACCEPTED).is_err() {
            return Ok(());
        }
        let id = post.value["method"]
            .is_string()
            .then(|| rpc::id(&post.value["id"]))
            .flatten();
        let load = post.value["method"] == "session/load";
        let route = router
            .session_mut()
            .client_value(post.value, &policy.config.workspace)?;
        let deferred = matches!(route, Route::Child(_) | Route::Manage { handoff: true, .. });
        let messages = router.deliver(route).await?;
        if deferred
            && router.session().has_pending()
            && let Some(id) = id
        {
            self.routes.insert(id, ReplyRoute { scope, load });
        }
        for value in messages {
            self.emit(value, Some(scope))?;
        }
        Ok(())
    }

    fn emit_child_messages(&mut self, messages: Vec<Value>, attached: Option<&str>) -> Result<()> {
        if let Some((reply, replay)) = messages.split_last()
            && reply.get("result").is_some()
            && let Some(id) = rpc::id(&reply["id"])
            && self.routes.get(&id).is_some_and(|route| route.load)
        {
            // A load's bounded replay precedes its success in one stream.
            // The session stream cannot open until the client learns that
            // attachment succeeded. Queue the whole batch as one item so
            // even the full history allowance does not exhaust queue slots.
            let attached = attached.ok_or(NetworkError::Protocol)?;
            let mut bytes = Vec::new();
            for update in replay {
                load_update(update, Some(attached))?;
                append_event(&mut bytes, update)?;
            }
            append_event(&mut bytes, reply)?;
            self.routes.remove(&id);
            return self.emit_bytes(Scope::Connection, Bytes::from(bytes));
        }
        for message in messages {
            self.emit(message, None)?;
        }
        Ok(())
    }

    fn emit(&mut self, value: Value, immediate_scope: Option<Scope>) -> Result<()> {
        let scope = if value.get("method").is_some() {
            let streams = self.streams.lock().expect("stream subscriptions");
            agent_event(&value, Scope::Session, streams.session_id.as_deref())?;
            Scope::Session
        } else if let Some(scope) = immediate_scope {
            scope
        } else {
            let id = rpc::id(&value["id"]).ok_or(NetworkError::Protocol)?;
            self.routes.remove(&id).ok_or(NetworkError::Protocol)?.scope
        };
        let mut bytes = Vec::new();
        append_event(&mut bytes, &value)?;
        self.emit_bytes(scope, Bytes::from(bytes))
    }

    fn emit_bytes(&self, scope: Scope, bytes: Bytes) -> Result<()> {
        let permit = self
            .budget
            .clone()
            .try_acquire_many_owned(bytes.len() as u32)
            .map_err(|_| NetworkError::Closed)?;
        let output = match scope {
            Scope::Connection => &self.connection,
            Scope::Session => &self.session,
        };
        output
            .try_send(Message {
                bytes,
                _permit: permit,
            })
            .map_err(|_| NetworkError::Closed)
    }
}

fn append_event(bytes: &mut Vec<u8>, value: &Value) -> Result<()> {
    let line = value.to_string();
    if line.len() >= wire::MAX_FRAME || line.contains('\n') {
        return Err(NetworkError::Protocol);
    }
    if bytes.len() + line.len() + b"data: \n\n".len() > MAX_BUFFERED_OUTPUT {
        return Err(NetworkError::Closed);
    }
    bytes.extend_from_slice(b"data: ");
    bytes.extend_from_slice(line.as_bytes());
    bytes.extend_from_slice(b"\n\n");
    Ok(())
}

fn post_scope(post: &Post, session: &Session) -> std::result::Result<Scope, StatusCode> {
    let attached = session.session_id();
    let supplied = post.session.as_deref();
    if post.value.get("method").is_none() {
        // The official Rust transport sends callbacks with only the connection
        // header. Check the actor's live typed approval in this same turn.
        if attached.is_none()
            || supplied.is_some_and(|id| Some(id) != attached)
            || !session.permission_pending(&post.value)
        {
            return Err(StatusCode::NOT_FOUND);
        }
        return Ok(Scope::Session);
    }
    let (scope, param) = request_scope(&post.value).map_err(|_| StatusCode::BAD_REQUEST)?;
    if supplied != param {
        return Err(StatusCode::BAD_REQUEST);
    }
    if scope == Scope::Session && param != attached {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_headers_and_envelopes_are_unambiguous() {
        let mut headers = HeaderMap::new();
        assert_eq!(scope_header(&headers, SESSION), Ok(None));
        headers.append(SESSION, "one".parse().unwrap());
        headers.append(SESSION, "two".parse().unwrap());
        assert!(scope_header(&headers, SESSION).is_err());
        assert!(!valid_envelope(&parse(r#"[]"#).unwrap()));
        assert!(!valid_envelope(
            &parse(r#"{"jsonrpc":"2.0","id":9223372036854775808,"method":"initialize"}"#).unwrap()
        ));
        assert!(valid_envelope(
            &parse(r#"{"jsonrpc":"2.0","id":"42","result":null}"#).unwrap()
        ));
    }

    #[test]
    fn session_events_require_the_owning_stream_and_typed_callback() {
        let update =
            parse(r#"{"method":"session/update","params":{"sessionId":"own","update":{}}}"#)
                .unwrap();
        assert!(agent_event(&update, Scope::Connection, Some("own")).is_err());
        assert!(agent_event(&update, Scope::Session, Some("foreign")).is_err());
        assert_eq!(
            agent_event(&update, Scope::Session, Some("own")).unwrap(),
            None
        );

        let mut permission =
            parse(r#"{"method":"session/request_permission","id":9,"params":{"sessionId":"own"}}"#)
                .unwrap();
        assert_eq!(
            agent_event(&permission, Scope::Session, Some("own")).unwrap(),
            Some(Id::Integer(9))
        );
        permission["id"] = Value::String("9".into());
        assert_eq!(
            agent_event(&permission, Scope::Session, Some("own")).unwrap(),
            Some(Id::String("9".into()))
        );
        permission["params"]["sessionId"] = Value::Null;
        assert!(agent_event(&permission, Scope::Session, Some("own")).is_err());
    }

    #[test]
    fn post_scope_is_bound_to_the_method_and_its_session_parameter() {
        let mut value = parse(r#"{"method":"session/new","params":{}}"#).unwrap();
        assert!(matches!(
            request_scope(&value),
            Ok((Scope::Connection, None))
        ));
        value["params"]["sessionId"] = Value::String("own".into());
        assert!(request_scope(&value).is_err());
        value["method"] = Value::String("session/prompt".into());
        assert!(matches!(
            request_scope(&value),
            Ok((Scope::Session, Some("own")))
        ));
        value["params"]["sessionId"] = Value::Null;
        assert!(request_scope(&value).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn each_sse_scope_can_be_claimed_only_once() {
        let (connection, _) = Connection::new();
        assert!(matches!(
            connection.subscribe(Some("foreign")),
            Err(StatusCode::NOT_FOUND)
        ));
        connection.streams.lock().unwrap().session_id = Some("owned".into());
        let connection_stream = connection.subscribe(None).unwrap();
        let session_stream = connection.subscribe(Some("owned")).unwrap();
        assert!(matches!(
            connection.subscribe(None),
            Err(StatusCode::CONFLICT)
        ));
        assert!(matches!(
            connection.subscribe(Some("owned")),
            Err(StatusCode::CONFLICT)
        ));
        // Dropping even an unpolled body stops the exact actor attachment.
        let reply = stream_response(session_stream, connection.stop.clone());
        assert!(!*connection.stop.borrow());
        drop(reply);
        assert!(*connection.stop.borrow());
        assert!(matches!(
            connection.subscribe(None),
            Err(StatusCode::NOT_FOUND)
        ));
        drop(connection_stream);
    }
}
