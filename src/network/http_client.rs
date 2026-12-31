//! ACP stdio and typed clients on the same authenticated h2 transport.
use bytes::{Buf, Bytes, BytesMut};
use futures::StreamExt;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode, Uri, Version,
    body::Incoming,
    client::conn::http2::{self, SendRequest},
    header::{self, HeaderValue},
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::ServerName;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::pending,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
    time,
};
use tokio_rustls::TlsConnector;

use super::{
    Endpoint, NetworkError, Result, config,
    http::{
        CONNECTION, JSON, SESSION, SSE, Scope, agent_event, load_update, request_scope, session_id,
        valid_envelope,
    },
    json::Value,
    rpc::{self, Id, Route},
    server::STARTUP,
    transport_write,
};
use crate::wire;

const MAX_PENDING: usize = 128;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_DRAIN_EVENTS: usize = 128;
const MAX_DRAIN_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct Client {
    writer: SendRequest<Full<Bytes>>,
    driver: JoinHandle<std::result::Result<(), hyper::Error>>,
    uri: Uri,
    authorization: HeaderValue,
    connection_id: Option<String>,
    session_id: Option<String>,
    connection: Option<Events>,
    session: Option<Events>,
    pending: HashMap<Id, Pending>,
    prompts: VecDeque<Id>,
    sent_ids: HashSet<Id>,
    callback_ids: HashSet<Id>,
    live_callbacks: HashSet<Id>,
}

#[derive(Clone)]
struct Pending {
    attachment: Option<String>,
    kind: Reply,
    scope: Scope,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    New,
    Load,
    Prompt,
    Other,
}

impl Client {
    pub(super) async fn dial(endpoint: &Endpoint) -> Result<Self> {
        let address = config::endpoint(&endpoint.endpoint)?;
        if address.scheme() != "https" {
            return Err(NetworkError::Configuration(
                "Streamable HTTP client requires HTTPS",
            ));
        }
        let host = match address.host().ok_or(NetworkError::Handshake)? {
            url::Host::Domain(name) => name.to_owned(),
            url::Host::Ipv4(ip) => ip.to_string(),
            url::Host::Ipv6(ip) => ip.to_string(),
        };
        let name = ServerName::try_from(host.clone()).map_err(|_| NetworkError::Handshake)?;
        let port = address
            .port_or_known_default()
            .ok_or(NetworkError::Handshake)?;
        let uri = address
            .as_str()
            .parse::<Uri>()
            .map_err(|_| NetworkError::Handshake)?;
        let roots = config::tls_client(endpoint.ca_file.as_deref(), b"h2")?;
        let authorization = super::client::authorization(endpoint)?;
        let (writer, connection) = time::timeout(STARTUP, async {
            let tcp = TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|_| NetworkError::Handshake)?;
            let tls = TlsConnector::from(roots)
                .connect(name, tcp)
                .await
                .map_err(|_| NetworkError::Handshake)?;
            if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
                return Err(NetworkError::Handshake);
            }
            http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
                .await
                .map_err(|_| NetworkError::Handshake)
        })
        .await
        .map_err(|_| NetworkError::Timeout)??;
        Ok(Self {
            writer,
            driver: tokio::spawn(connection),
            uri,
            authorization,
            connection_id: None,
            session_id: None,
            connection: None,
            session: None,
            pending: HashMap::new(),
            prompts: VecDeque::new(),
            sent_ids: HashSet::new(),
            callback_ids: HashSet::new(),
            live_callbacks: HashSet::new(),
        })
    }

    pub(super) async fn bridge(
        mut self,
        endpoint: Endpoint,
        input: impl AsyncRead + Send + Unpin + 'static,
        mut output: impl AsyncWrite + Unpin,
        backend: Option<&str>,
    ) -> Result<()> {
        let mut input = wire::incoming(input);
        let result = async {
            loop {
                tokio::select! {
                    line = input.next() => {
                        let Some(line) = line else { break Ok(()); };
                        match rpc::mapped_line(&line?, endpoint.workspace_alias.as_ref(), backend)? {
                            Route::Child(value) => {
                                if let Some(value) = self.post(value, backend).await? {
                                    transport_write(&mut output, &value).await?;
                                }
                            }
                            Route::Client(value) => transport_write(&mut output, &value).await?,
                            Route::Ignore => {}
                            Route::Control { .. } | Route::Manage { .. } => break Err(NetworkError::Protocol),
                        }
                    }
                    value = next_event(&mut self.connection) => {
                        match value? {
                            Some(value) => self.receive(value, Scope::Connection, false, &mut output).await?,
                            None => return self.drain(Scope::Session, &mut output).await,
                        }
                    }
                    value = next_event(&mut self.session) => {
                        match value? {
                            Some(value) => self.receive(value, Scope::Session, false, &mut output).await?,
                            None => return self.drain(Scope::Connection, &mut output).await,
                        }
                    }
                }
            }
        }
        .await;
        let remote_end = matches!(
            result,
            Err(NetworkError::EventStreamEnded | NetworkError::Interrupted)
        );
        let closed = if remote_end {
            Ok(())
        } else {
            self.delete().await
        };
        if !self.pending.is_empty() {
            return Err(NetworkError::Interrupted);
        }
        result.and(closed)
    }

    async fn drain(&mut self, scope: Scope, output: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        if self.pending.is_empty() {
            return Err(NetworkError::EventStreamEnded);
        }
        if self.pending.values().any(|request| request.scope != scope) {
            return Err(NetworkError::Interrupted);
        }
        let mut buffered = Vec::new();
        let result = time::timeout(DRAIN_TIMEOUT, async {
            for count in 0..=MAX_DRAIN_EVENTS {
                let feed = match scope {
                    Scope::Connection => &mut self.connection,
                    Scope::Session => &mut self.session,
                };
                if feed.is_none() {
                    return Err(NetworkError::Interrupted);
                }
                let Some(value) = next_event(feed).await? else {
                    return if self.pending.is_empty() {
                        Ok(())
                    } else {
                        Err(NetworkError::Interrupted)
                    };
                };
                // Hold validated output until the sibling finishes cleanly.
                // The drain cannot subscribe, dispatch a callback, or POST.
                if count == MAX_DRAIN_EVENTS {
                    return Err(NetworkError::Interrupted);
                }
                self.receive(value, scope, true, &mut buffered).await?;
                if buffered.len() > MAX_DRAIN_BYTES {
                    return Err(NetworkError::Interrupted);
                }
            }
            Err(NetworkError::Interrupted)
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            return Err(NetworkError::Interrupted);
        }
        time::timeout(super::WRITE_TIMEOUT, async {
            output.write_all(&buffered).await?;
            output.flush().await
        })
        .await
        .map_err(|_| NetworkError::Interrupted)?
        .map_err(|_| NetworkError::Interrupted)?;
        Err(NetworkError::EventStreamEnded)
    }

    async fn request(
        &mut self,
        method: Method,
        scoped: bool,
        value: Option<&Value>,
    ) -> Result<Response<Incoming>> {
        let mut request = Request::builder()
            .method(method.clone())
            .version(Version::HTTP_2)
            .uri(self.uri.clone())
            .header(header::AUTHORIZATION, self.authorization.clone());
        if let Some(connection) = &self.connection_id {
            request = request.header(CONNECTION, connection);
        }
        if scoped {
            request = request.header(
                SESSION,
                self.session_id.as_ref().ok_or(NetworkError::Protocol)?,
            );
        }
        if let Some(value) = value {
            let bytes = Bytes::from(value.to_string());
            if bytes.len() >= wire::MAX_FRAME {
                return Err(NetworkError::Protocol);
            }
            request = request
                .header(header::CONTENT_TYPE, JSON)
                .header(header::ACCEPT, JSON);
            self.send(
                request
                    .body(Full::new(bytes))
                    .map_err(|_| NetworkError::Protocol)?,
            )
            .await
        } else {
            if method == Method::GET {
                request = request.header(header::ACCEPT, SSE);
            }
            self.send(
                request
                    .body(Full::new(Bytes::new()))
                    .map_err(|_| NetworkError::Protocol)?,
            )
            .await
        }
    }

    async fn send(&mut self, request: Request<Full<Bytes>>) -> Result<Response<Incoming>> {
        time::timeout(STARTUP, async {
            self.writer.ready().await?;
            self.writer.send_request(request).await
        })
        .await
        .map_err(|_| NetworkError::Timeout)?
        .map_err(|_| NetworkError::Closed)
    }

    async fn post(&mut self, value: Value, backend: Option<&str>) -> Result<Option<Value>> {
        if !valid_envelope(&value) {
            return Ok(Some(rpc::error(&Value::Null, -32600, "Invalid Request")));
        }
        if self.connection_id.is_none() {
            return self.initialize(&value, backend).await.map(Some);
        }
        let Some(method) = value["method"].as_str() else {
            let id = rpc::id(&value["id"]).ok_or(NetworkError::Protocol)?;
            if self.live_callbacks.remove(&id) {
                let response = self.request(Method::POST, true, Some(&value)).await?;
                if !matches!(
                    response.status(),
                    StatusCode::ACCEPTED | StatusCode::NOT_FOUND
                ) {
                    return Err(NetworkError::Protocol);
                }
            }
            return Ok(None);
        };
        let id = rpc::id(&value["id"]);
        let Ok((scope, session)) = request_scope(&value) else {
            return Ok(id.map(|_| rpc::error(&value["id"], -32602, "Invalid ACP request scope")));
        };
        if session.is_some() && session != self.session_id.as_deref() {
            // Use the ACP error form for an obviously foreign local request.
            // The remote side has never seen its input.
            return Ok(id.map(|_| {
                rpc::error(
                    &value["id"],
                    -32602,
                    "ACP session is outside the connection",
                )
            }));
        }
        if let Some(id) = &id
            && (self.pending.len() >= MAX_PENDING
                || self.sent_ids.len() >= rpc::MAX_IDS
                || !self.sent_ids.insert(id.clone()))
        {
            return Err(NetworkError::Protocol);
        }
        let response = self
            .request(Method::POST, scope == Scope::Session, Some(&value))
            .await;
        if response.is_err() && id.is_some() {
            // A failed POST exchange does not establish whether the server
            // accepted the request. Do not attempt a retry.
            return Err(NetworkError::Interrupted);
        }
        let response = response?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(NetworkError::Protocol);
        }
        if let Some(id) = id {
            let kind = match method {
                "session/new" | "session/resume" => Reply::New,
                "session/load" => Reply::Load,
                "session/prompt" => {
                    self.prompts.push_back(id.clone());
                    Reply::Prompt
                }
                _ => Reply::Other,
            };
            let attachment = match method {
                "session/load" | "session/resume" => {
                    session_id(&value["params"]["sessionId"]).map(str::to_owned)
                }
                _ => None,
            };
            self.pending.insert(
                id,
                Pending {
                    kind,
                    scope,
                    attachment,
                },
            );
        }
        Ok(None)
    }

    async fn initialize(&mut self, value: &Value, backend: Option<&str>) -> Result<Value> {
        let id = rpc::id(&value["id"]).ok_or(NetworkError::Protocol)?;
        if value["method"] != "initialize" || request_scope(value)?.0 != Scope::Connection {
            return Err(NetworkError::Protocol);
        }
        let response = self
            .request(Method::POST, false, Some(value))
            .await
            .map_err(|error| match error {
                NetworkError::Closed | NetworkError::Timeout => NetworkError::Interrupted,
                other => other,
            })?;
        if response.status() != StatusCode::OK && response.status() != StatusCode::BAD_REQUEST {
            return Err(NetworkError::Protocol);
        }
        let accepted = response.status() == StatusCode::OK;
        let cid = super::http::scope_header(response.headers(), CONNECTION)
            .map_err(|_| NetworkError::Protocol)?
            .map(str::to_owned);
        let body = time::timeout(
            STARTUP,
            Limited::new(response.into_body(), wire::MAX_FRAME - 1).collect(),
        )
        .await
        .map_err(|_| NetworkError::Interrupted)?
        .map_err(|error| {
            if error.is::<http_body_util::LengthLimitError>() {
                NetworkError::Protocol
            } else {
                NetworkError::Interrupted
            }
        })?
        .to_bytes();
        let initialized = parse_json_frame(&body)?;
        if !valid_envelope(&initialized)
            || initialized.get("method").is_some()
            || rpc::id(&initialized["id"]).as_ref() != Some(&id)
        {
            return Err(NetworkError::Protocol);
        }
        if !accepted {
            return if initialized.get("error").is_some() {
                Ok(initialized)
            } else {
                Err(NetworkError::Protocol)
            };
        }
        let cid = cid.ok_or(NetworkError::Protocol)?;
        self.connection_id = Some(cid.clone());
        if initialized.get("error").is_some()
            || initialized["result"]["protocolVersion"] != 1
            || initialized["result"]
                .get("connectionId")
                .is_some_and(|mirror| mirror.as_str() != Some(&cid))
        {
            return Err(NetworkError::Protocol);
        }
        super::client::verify_backend(&initialized, backend)?;
        self.connection = Some(self.subscribe(false).await.map_err(|error| match error {
            NetworkError::Closed | NetworkError::Timeout => NetworkError::Interrupted,
            other => other,
        })?);
        self.sent_ids.insert(id);
        Ok(initialized)
    }

    async fn subscribe(&mut self, scoped: bool) -> Result<Events> {
        let response = self.request(Method::GET, scoped, None).await?;
        if response.status() != StatusCode::OK
            || !response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(';').next() == Some(SSE))
        {
            return Err(NetworkError::Protocol);
        }
        Ok(Events {
            body: response.into_body(),
            buffer: BytesMut::new(),
            data: Vec::new(),
        })
    }

    async fn receive(
        &mut self,
        value: Value,
        scope: Scope,
        draining: bool,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<()> {
        if value.get("method").is_some() {
            if scope == Scope::Connection {
                let loading = session_id(&value["params"]["sessionId"]).filter(|session| {
                    self.session_id.is_none()
                        && self.pending.values().any(|pending| {
                            pending.kind == Reply::Load
                                && pending.attachment.as_deref() == Some(*session)
                        })
                });
                load_update(&value, loading)?;
            } else if let Some(id) = agent_event(&value, scope, self.session_id.as_deref())? {
                if self.prompts.is_empty()
                    || self.live_callbacks.len() >= rpc::MAX_APPROVALS
                    || self.callback_ids.len() >= rpc::MAX_IDS
                    || !self.callback_ids.insert(id.clone())
                {
                    return Err(NetworkError::Protocol);
                }
                if draining {
                    return Ok(());
                }
                self.live_callbacks.insert(id);
            }
        } else {
            let id = rpc::id(&value["id"]).ok_or(NetworkError::Protocol)?;
            let pending = self
                .pending
                .get(&id)
                .cloned()
                .ok_or(NetworkError::Protocol)?;
            if pending.scope != scope
                || value.get("result").is_some() == value.get("error").is_some()
            {
                return Err(NetworkError::Protocol);
            }
            if let Some(result) = value.get("result") {
                if matches!(pending.kind, Reply::New | Reply::Load) {
                    let session = match pending.attachment.as_deref() {
                        Some(requested) => {
                            if result
                                .get("sessionId")
                                .is_some_and(|id| session_id(id) != Some(requested))
                            {
                                return Err(NetworkError::Protocol);
                            }
                            requested
                        }
                        None => session_id(&result["sessionId"]).ok_or(NetworkError::Protocol)?,
                    };
                    if draining || self.session_id.is_some() || scope != Scope::Connection {
                        return Err(NetworkError::Protocol);
                    }
                    self.session_id = Some(session.to_owned());
                    self.session = Some(self.subscribe(true).await?);
                } else if let Some(session) = result.get("sessionId")
                    && (scope != Scope::Session
                        || session_id(session) != self.session_id.as_deref())
                {
                    return Err(NetworkError::Protocol);
                }
            }
            transport_write(output, &value).await?;
            if pending.kind == Reply::Prompt {
                if self.prompts.front() == Some(&id) {
                    self.prompts.pop_front();
                    self.live_callbacks.clear();
                } else {
                    self.prompts.retain(|prompt| prompt != &id);
                }
            }
            self.pending.remove(&id);
            return Ok(());
        }
        transport_write(output, &value).await
    }

    async fn delete(&mut self) -> Result<()> {
        if self.connection_id.is_none() {
            return Ok(());
        }
        let response = self.request(Method::DELETE, false, None).await?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(NetworkError::Closed);
        }
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

struct Events {
    body: Incoming,
    buffer: BytesMut,
    data: Vec<u8>,
}

async fn next_event(feed: &mut Option<Events>) -> Result<Option<Value>> {
    let Some(feed) = feed else {
        return pending().await;
    };
    loop {
        while let Some(end) = feed.buffer.iter().position(|&byte| byte == b'\n') {
            let mut line = feed.buffer.split_to(end + 1);
            line.truncate(end);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            if line.is_empty() && !feed.data.is_empty() {
                let value = std::mem::take(&mut feed.data);
                return parse_json_frame(&value).map(Some);
            }
            if let Some(data) = line.strip_prefix(b"data:") {
                let data = data.strip_prefix(b" ").unwrap_or(data);
                let separator = usize::from(!feed.data.is_empty());
                if feed.data.len() + data.len() + separator >= wire::MAX_FRAME {
                    return Err(NetworkError::Protocol);
                }
                if separator != 0 {
                    feed.data.push(b'\n');
                }
                feed.data.extend_from_slice(data);
            }
        }
        let frame = match feed.body.frame().await {
            Some(Ok(frame)) => frame,
            None if feed.buffer.is_empty() && feed.data.is_empty() => return Ok(None),
            _ => return Err(NetworkError::EventStreamEnded),
        };
        if let Ok(mut data) = frame.into_data() {
            if feed.buffer.len() + data.remaining() > wire::MAX_FRAME + 64 * 1024 {
                return Err(NetworkError::Protocol);
            }
            feed.buffer
                .extend_from_slice(&data.copy_to_bytes(data.remaining()));
        }
    }
}

fn parse_json_frame(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes).map_err(|_| NetworkError::Protocol)?;
    super::client::parse_line(text)
}
