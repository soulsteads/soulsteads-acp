use super::json::{Value, parse};
use super::{
    Endpoint, NetworkError, Result, config, http_client,
    rpc::{self, Route},
    socket_limits, socket_write, transport_io_error, transport_write,
};
use crate::{Client, Error, Limits, Permissions, wire};
use agent_client_protocol::Lines;
use futures::{SinkExt, StreamExt};
use std::{collections::HashMap, ops::Deref, path::PathBuf, time::Duration};
use tokio::{io, net::TcpStream, task::JoinHandle, time};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{
        Message,
        client::IntoClientRequest,
        http::{HeaderValue, header::AUTHORIZATION},
        protocol::frame::coding::CloseCode,
    },
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// An authenticated ACP v1 client on a network connection. Its session methods
/// use the same SDK and permissions handler as the local client.
pub struct NetworkClient {
    client: Client,
    http: Option<JoinHandle<Result<()>>>,
}

impl NetworkClient {
    /// Dial the operator-selected endpoint and negotiate ACP v1. The working
    /// directory is interpreted by the remote harness. The stdio bridge alias
    /// is unavailable here because the typed caller chooses the remote path.
    pub async fn connect(
        endpoint: Endpoint,
        workspace: PathBuf,
        permissions: Option<Permissions>,
    ) -> std::result::Result<Self, Error> {
        if !workspace.is_absolute() || endpoint.workspace_alias.is_some() {
            return Err(Error::InvalidLaunch);
        }
        if config::endpoint(&endpoint.endpoint).is_ok_and(|url| url.scheme() == "https") {
            let http = http_client::Client::dial(&endpoint)
                .await
                .map_err(|_| Error::Network)?;
            let (sdk, bridge) = io::duplex(64 * 1024);
            let (sdk_input, sdk_output) = io::split(sdk);
            let (bridge_input, bridge_output) = io::split(bridge);
            let http = tokio::spawn(http.bridge(endpoint, bridge_input, bridge_output, None));
            let client = Client::initialize(
                wire::lines(sdk_input, sdk_output),
                None,
                workspace,
                limits(),
                permissions,
            )
            .await?;
            return Ok(Self {
                client,
                http: Some(http),
            });
        }
        let socket = dial(&endpoint).await.map_err(|_| Error::Network)?;
        let (outgoing, incoming) = socket.split();
        let incoming = incoming.filter_map(|item| async {
            match item {
                Ok(Message::Text(text)) => Some(
                    parse_line(&text)
                        .map(|x| x.to_string())
                        .map_err(transport_io_error),
                ),
                Ok(Message::Close(_)) => Some(Err(transport_io_error(NetworkError::Closed))),
                Err(_) => Some(Err(transport_io_error(NetworkError::Closed))),
                _ => None,
            }
        });
        let outgoing = Box::pin(futures::sink::unfold(
            outgoing,
            |mut socket, line: String| async move {
                if line.len() >= wire::MAX_FRAME {
                    return Err(transport_io_error(NetworkError::Protocol));
                }
                time::timeout(
                    super::WRITE_TIMEOUT,
                    socket.send(Message::Text(line.into())),
                )
                .await
                .map_err(|_| transport_io_error(NetworkError::Timeout))?
                .map_err(|_| transport_io_error(NetworkError::Closed))?;
                Ok(socket)
            },
        ));
        let client = Client::initialize(
            Lines::new(outgoing, Box::pin(incoming)),
            None,
            workspace,
            limits(),
            permissions,
        )
        .await?;
        Ok(Self { client, http: None })
    }

    /// End the transport connection and wait for the local driver to stop.
    /// A disconnected client cannot establish whether a remote effect occurred.
    pub async fn close(mut self) {
        self.client.driver.abort();
        let _ = (&mut self.client.driver).await;
        if let Some(mut http) = self.http.take()
            && time::timeout(Duration::from_secs(12), &mut http)
                .await
                .is_err()
        {
            http.abort();
        }
    }
}

impl Deref for NetworkClient {
    type Target = Client;

    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

fn limits() -> Limits {
    Limits {
        request: Duration::from_secs(15),
        prompt: Duration::from_secs(600),
        permission: Duration::from_secs(60),
    }
}

pub(super) fn authorization(endpoint: &Endpoint) -> Result<HeaderValue> {
    let token = config::token(&endpoint.token_file, None)?;
    let mut authorization = b"Bearer ".to_vec();
    authorization.extend_from_slice(&token);
    let mut header =
        HeaderValue::from_bytes(&authorization).map_err(|_| NetworkError::Handshake)?;
    header.set_sensitive(true);
    Ok(header)
}

async fn dial(endpoint: &Endpoint) -> Result<Socket> {
    let address = config::endpoint(&endpoint.endpoint)?;
    let mut request = address
        .as_str()
        .into_client_request()
        .map_err(|_| NetworkError::Handshake)?;
    request
        .headers_mut()
        .insert(AUTHORIZATION, authorization(endpoint)?);
    let connector = if address.scheme() == "wss" {
        Some(Connector::Rustls(config::client_tls(
            endpoint.ca_file.as_deref(),
        )?))
    } else {
        if endpoint.ca_file.is_some() {
            return Err(NetworkError::Configuration("a CA file requires WSS"));
        }
        None
    };
    let (socket, response) = time::timeout(
        Duration::from_secs(10),
        connect_async_tls_with_config(request, Some(socket_limits()), true, connector),
    )
    .await
    .map_err(|_| NetworkError::Timeout)?
    .map_err(|_| NetworkError::Handshake)?;
    let mut ids = response.headers().get_all("acp-connection-id").iter();
    if !ids.next().is_some_and(|id| {
        let bytes = id.as_bytes();
        (1..=256).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_graphic)
    }) || ids.next().is_some()
    {
        return Err(NetworkError::Handshake);
    }
    Ok(socket)
}

/// Bridge local ACP v1 stdio to the exact configured WebSocket endpoint.
pub async fn bridge_stdio(endpoint: Endpoint) -> Result<()> {
    bridge_backend(endpoint, None).await
}

/// Request one initial backend before the remote service launches a process.
pub async fn bridge_backend(endpoint: Endpoint, backend: Option<&str>) -> Result<()> {
    if backend.is_some_and(|name| !super::commands::backend_name(name)) {
        return Err(NetworkError::Configuration("invalid backend name"));
    }
    config::alias(endpoint.workspace_alias.as_ref())?;
    if config::endpoint(&endpoint.endpoint)?.scheme() == "https" {
        return http_client::Client::dial(&endpoint)
            .await?
            .bridge(endpoint, io::stdin(), io::stdout(), backend)
            .await;
    }
    let mut socket = dial(&endpoint).await?;
    let mut input = wire::incoming(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut pending = HashMap::new();
    loop {
        tokio::select! {
            line = input.next() => {
                let Some(line) = line else {
                    let _ = super::send(&mut socket, Message::Close(None)).await;
                    return Ok(());
                };
                match rpc::mapped_line(&line?, endpoint.workspace_alias.as_ref(), backend)? {
                    Route::Child(value) => {
                        if value["method"].is_string() && let Some(id) = rpc::id(&value["id"]) {
                            let initialize = value["method"] == "initialize";
                            if pending.len() >= rpc::MAX_IDS
                                || (backend.is_some() && pending.get(&id).is_some_and(|prior| initialize || *prior))
                            {
                                return Err(NetworkError::Protocol);
                            }
                            pending.entry(id).or_insert(initialize);
                        }
                        socket_write(&mut socket, &value).await?;
                    }
                    Route::Client(value) => transport_write(&mut output, &value).await?,
                    Route::Ignore => {}
                    Route::Control { .. } | Route::Manage { .. } => return Err(NetworkError::Protocol),
                }
            }
            message = socket.next() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        let value = parse_line(&text)?;
                        if let Some(id) = rpc::id(&value["id"]) {
                            let reply = value.get("method").is_none();
                            let success = value.get("result").is_some();
                            let failure = value.get("error").is_some();
                            // Unrelated frames never consume a named initialize check.
                            if backend.is_some() && pending.get(&id) == Some(&true)
                                && (reply || success || failure)
                            {
                                if !reply || success == failure {
                                    return Err(NetworkError::Protocol);
                                }
                                verify_backend(&value, backend)?;
                            }
                            if reply && success != failure {
                                pending.remove(&id);
                            }
                        }
                        transport_write(&mut output, &value).await?;
                    }
                    Some(Ok(Message::Ping(_))) => super::flush(&mut socket).await?,
                    Some(Ok(Message::Close(frame))) => {
                        let _ = super::flush(&mut socket).await;
                        if !pending.is_empty() {
                            return Err(NetworkError::Interrupted);
                        }
                        return match frame.map(|frame| frame.code) {
                            None | Some(CloseCode::Normal | CloseCode::Away) => Ok(()),
                            _ => Err(NetworkError::Closed),
                        };
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return Err(if pending.is_empty() {
                        NetworkError::Closed
                    } else {
                        NetworkError::Interrupted
                    }),
                }
            }
        }
    }
}

pub(super) fn parse_line(input: &str) -> Result<Value> {
    let value = parse(input).map_err(|_| NetworkError::Protocol)?;
    if value.is_object() && value["jsonrpc"] == "2.0" {
        Ok(value)
    } else {
        Err(NetworkError::Protocol)
    }
}

// A successful initialize result must acknowledge the selected backend. An
// ACP error can be returned normally; the next initialize is checked again.
pub(super) fn verify_backend(value: &Value, expected: Option<&str>) -> Result<()> {
    if let Some(name) = expected
        && value.get("method").is_none()
        && value.get("result").is_some()
        && value.get("error").is_none()
        && value["result"]["_meta"]["soulsteads-acp/backend"] != name
    {
        return Err(NetworkError::Configuration(
            "server did not confirm the requested backend",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notification_is_not_an_initialize_confirmation() {
        let value = parse_line(
            r#"{"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"own","update":{"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"ordinary update"}}
        }}"#,
        )
        .unwrap();
        assert!(verify_backend(&value, Some("beta")).is_ok());
    }
}
