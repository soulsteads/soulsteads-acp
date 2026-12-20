//! OpenCode's authenticated loopback REST and event stream.
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Full};
use hyper::{
    Method, Request, Response, StatusCode,
    body::Incoming,
    client::conn::http1,
    header::{self, HeaderValue},
};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use tokio::{net::TcpStream, task::JoinHandle, time::timeout};
use url::Url;

use crate::network::{NetworkError, Result};

const REQUEST_LIMIT: Duration = Duration::from_secs(5);
const EVENT_LIMIT: usize = 256 * 1024;
const MODEL_CATALOG_LIMIT: usize = 8 * 1024 * 1024;

pub(super) struct Api {
    address: SocketAddrV4,
    auth: HeaderValue,
}

impl Api {
    pub(super) fn new(announced: &str, password: &str) -> Result<Self> {
        let url = Url::parse(announced).map_err(|_| NetworkError::Protocol)?;
        let port = url.port().filter(|port| *port > 0);
        let Some(port) = port.filter(|port| {
            url.as_str() == format!("http://127.0.0.1:{port}/")
                && url.path() == "/"
                && announced.strip_suffix('/').unwrap_or(announced)
                    == format!("http://127.0.0.1:{port}")
        }) else {
            return Err(NetworkError::Protocol);
        };
        let mut auth = HeaderValue::from_str(&format!(
            "Basic {}",
            STANDARD.encode(format!("opencode:{password}"))
        ))
        .map_err(|_| NetworkError::Protocol)?;
        auth.set_sensitive(true);
        Ok(Self {
            address: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            auth,
        })
    }

    pub(super) async fn verify(&self) -> Result<()> {
        let reply = timeout(
            REQUEST_LIMIT,
            self.exchange(Method::GET, "/api/session/active", None, false),
        )
        .await
        .map_err(|_| NetworkError::Timeout)??;
        if reply.response.status() != StatusCode::UNAUTHORIZED
            || !self.get("/api/session/active").await?["data"].is_object()
        {
            return Err(NetworkError::Protocol);
        }
        Ok(())
    }

    pub(super) async fn get(&self, path: &str) -> Result<Value> {
        self.request(Method::GET, path, None, None).await
    }

    pub(super) async fn post(&self, path: &str, body: Option<Value>) -> Result<Value> {
        self.request(Method::POST, path, body, None).await
    }

    pub(super) async fn command(&self, path: &str, body: Value) -> Result<()> {
        self.request(Method::POST, path, Some(body), Some(StatusCode::NO_CONTENT))
            .await
            .map(drop)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        required_status: Option<StatusCode>,
    ) -> Result<Value> {
        timeout(REQUEST_LIMIT, async {
            let mut reply = self.exchange(method, path, body, true).await?;
            let status = reply.response.status();
            if !status.is_success() || required_status.is_some_and(|required| required != status) {
                return Err(NetworkError::Protocol);
            }
            if status == StatusCode::NO_CONTENT {
                return Ok(Value::Null);
            }
            if !typed(&reply.response, "application/json") {
                return Err(NetworkError::Protocol);
            }
            let limit = if path.starts_with("/api/model?") {
                MODEL_CATALOG_LIMIT
            } else {
                crate::wire::MAX_FRAME
            };
            let mut json = BytesMut::new();
            while let Some(data) = reply.chunk().await? {
                if json.len() + data.len() > limit {
                    return Err(NetworkError::Protocol);
                }
                json.extend_from_slice(&data);
            }
            serde_json::from_slice(&json).map_err(|_| NetworkError::Protocol)
        })
        .await
        .map_err(|_| NetworkError::Timeout)?
    }

    pub(super) async fn events(&self) -> Result<Events> {
        timeout(REQUEST_LIMIT, async {
            let reply = self.exchange(Method::GET, "/api/event", None, true).await?;
            if reply.response.status() != StatusCode::OK
                || !typed(&reply.response, "text/event-stream")
            {
                return Err(NetworkError::Protocol);
            }
            let mut events = Events {
                reply,
                buffer: BytesMut::new(),
                scanned: 0,
            };
            if events.read().await?["type"] != "server.connected" {
                return Err(NetworkError::Protocol);
            }
            Ok(events)
        })
        .await
        .map_err(|_| NetworkError::Timeout)?
    }

    async fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        authorization: bool,
    ) -> Result<Reply> {
        // No DNS, proxy, discovery, redirect, retry or borrowed browser cookies.
        let stream = TcpStream::connect(self.address).await?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| NetworkError::Closed)?;
        let task = Connection(tokio::spawn(connection));
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, self.address.to_string())
            .header(header::CONNECTION, "close")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if authorization {
            request = request.header(header::AUTHORIZATION, &self.auth);
        }
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map_or_else(Bytes::new, |body| Bytes::from(body.to_string()));
        let request = request
            .body(Full::new(body))
            .map_err(|_| NetworkError::Protocol)?;
        // Connection aborts the socket if sending is cancelled or deadlines
        // elapse before Reply takes ownership.
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| NetworkError::Closed)?;
        Ok(Reply {
            response,
            _task: task,
        })
    }
}

fn typed(response: &Response<Incoming>, content_type: &str) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(';').next() == Some(content_type))
}

struct Connection(JoinHandle<std::result::Result<(), hyper::Error>>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Reply {
    response: Response<Incoming>,
    _task: Connection,
}

impl Reply {
    async fn chunk(&mut self) -> Result<Option<Bytes>> {
        while let Some(frame) = self.response.body_mut().frame().await {
            let frame = frame.map_err(|_| NetworkError::Closed)?;
            if let Ok(data) = frame.into_data() {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }
}

pub(super) struct Events {
    reply: Reply,
    buffer: BytesMut,
    scanned: usize,
}

impl Events {
    pub(super) async fn read(&mut self) -> Result<Value> {
        loop {
            if let Some(end) = delimiter(&self.buffer, self.scanned) {
                if end > EVENT_LIMIT {
                    return Err(NetworkError::Protocol);
                }
                let frame = self.buffer.split_to(end);
                self.scanned = 0;
                if let Some(event) = decode(&frame)? {
                    return Ok(event);
                }
                continue;
            }
            if self.buffer.len() > EVENT_LIMIT {
                return Err(NetworkError::Protocol);
            }
            // Retain up to three bytes that can start a split CRLF delimiter.
            self.scanned = self.buffer.len().saturating_sub(3);
            let data = self.reply.chunk().await?.ok_or(NetworkError::Closed)?;
            self.buffer.extend_from_slice(&data);
        }
    }
}

fn delimiter(bytes: &[u8], start: usize) -> Option<usize> {
    (start..bytes.len()).find_map(|index| {
        let rest = &bytes[index..];
        if rest.starts_with(b"\n\n") {
            Some(index + 2)
        } else if rest.starts_with(b"\r\n\r\n") {
            Some(index + 4)
        } else {
            None
        }
    })
}

fn decode(frame: &[u8]) -> Result<Option<Value>> {
    let text = std::str::from_utf8(frame).map_err(|_| NetworkError::Protocol)?;
    let payload = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    if payload.is_empty() {
        return Ok(None);
    }
    let event: Value = serde_json::from_str(&payload).map_err(|_| NetworkError::Protocol)?;
    if !event["data"].is_object()
        || !super::valid_label(event["id"].as_str().unwrap_or(""))
        || !super::valid_label(event["type"].as_str().unwrap_or(""))
    {
        return Err(NetworkError::Protocol);
    }
    Ok(Some(event))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_origin_must_be_the_explicit_ipv4_loopback_address() {
        assert!(Api::new("http://127.0.0.1:12345/", "fixture").is_ok());
        for invalid in [
            "http://localhost:4100/",
            "http://127.0.0.2:4100/",
            "http://0.0.0.0:4100/",
            "http://127.1:4100/",
            "http://127.0.0.1:4100/api",
            "http://127.0.0.1:4100/?q=a",
            "http://opencode:fixture@127.0.0.1:4100/",
            "http://127.0.0.1:4100/#secret",
            "https://127.0.0.1:4100/",
        ] {
            assert!(Api::new(invalid, "fixture").is_err(), "{invalid}");
        }
    }

    #[test]
    fn native_sse_accepts_fragmented_and_multiline_frames() {
        let wire = b": ready\r\n\r\ndata: {\"id\":\"evt_1\",\r\ndata: \"type\":\"session.text.delta\",\"data\":{}}\r\n\r\n";
        let first = delimiter(wire, 0).unwrap();
        assert!(decode(&wire[..first]).unwrap().is_none());
        let span = &wire[first..];
        assert!(delimiter(&span[..span.len() - 1], 0).is_none());
        let end = delimiter(span, span.len() - 4).unwrap();
        assert_eq!(decode(&span[..end]).unwrap().unwrap()["id"], "evt_1");
        assert!(decode(b"data: {\"id\":\"evt_1\",\"type\":\"delta\",\"data\":[]}\n\n").is_err());
    }
}
