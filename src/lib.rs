//! Standalone ACP v1 client for a trusted, local stdio agent.
//! There is no model runtime, chat integration, or automatic approval.
#![forbid(unsafe_code)]

mod capture;
#[cfg(all(feature = "network", unix))]
pub mod network;
#[cfg(all(feature = "network", not(unix)))]
compile_error!("The optional network feature currently requires Unix");
mod wire;
pub use capture::TextMode;

use agent_client_protocol::schema::ProtocolVersion;
pub use agent_client_protocol::schema::v1 as protocol;
use agent_client_protocol::{Agent, ConnectionTo, UntypedMessage};
use futures::future::BoxFuture;
use protocol::*;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    future::Future,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    sync::{broadcast, oneshot, watch},
    task::JoinHandle,
};

/// Run a trusted executable directly, with no shell. Environment inheritance
/// is off unless you opt in. The working directory is not a sandbox.
pub struct Launch {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: BTreeMap<OsString, OsString>,
    pub inherit_env: bool,
    pub request_timeout: Duration,
    pub prompt_timeout: Duration,
    pub permission_timeout: Duration,
}

impl Launch {
    pub fn new(program: impl Into<OsString>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: vec![],
            cwd: cwd.into(),
            env: BTreeMap::new(),
            inherit_env: false,
            request_timeout: Duration::from_secs(15),
            prompt_timeout: Duration::from_secs(600),
            permission_timeout: Duration::from_secs(60),
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("ACP launch requires an absolute working directory and nonzero timeouts")]
    InvalidLaunch,
    #[error("agent IO failed")]
    Io(#[from] std::io::Error),
    #[error("agent protocol request failed")]
    Protocol(#[source] Box<agent_client_protocol::Error>),
    #[error("agent did not negotiate ACP v1")]
    Version,
    #[error("agent connection closed")]
    Closed,
    #[error("agent operation timed out; connect a fresh client before retrying")]
    Timeout,
    #[cfg(feature = "network")]
    #[error("ACP network connection failed")]
    Network,
    #[error("authentication method was not advertised for in-protocol authentication")]
    UnsupportedAuthMethod,
    #[error("another prompt is already in progress")]
    Busy,
    #[error("text capture limit must be between 1 byte and 4 MiB")]
    InvalidTextLimit,
    #[error("turn exceeded its bounded text or tool-ID capture; no partial text returned")]
    CaptureLimit,
}

impl From<agent_client_protocol::Error> for Error {
    fn from(e: agent_client_protocol::Error) -> Self {
        Self::Protocol(Box::new(e))
    }
}

/// Raw update preserves agent-specific fields. A slow broadcast subscriber
/// receives `Lagged` rather than silently guessing what it missed.
#[derive(Clone, Debug)]
pub struct Update {
    pub session_id: SessionId,
    pub update: Value,
}

/// Only an offered option ID can be selected. Returning `None` cancels the
/// permission request. Without a handler the default is to cancel.
#[derive(Clone)]
pub struct Permissions(Arc<PermissionHandler>);

type PermissionHandler = dyn Fn(RequestPermissionRequest) -> BoxFuture<'static, Option<PermissionOptionId>>
    + Send
    + Sync;

impl Permissions {
    pub fn new<F, Fut>(handler: F) -> Self
    where
        F: Fn(RequestPermissionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<PermissionOptionId>> + Send + 'static,
    {
        Self(Arc::new(move |request| Box::pin(handler(request))))
    }
}

pub struct Client {
    connection: ConnectionTo<Agent>,
    driver: JoinHandle<()>,
    child: Option<Child>,
    cwd: PathBuf,
    init: InitializeResponse,
    updates: broadcast::Sender<Update>,
    coordinator: Arc<Coordinator>,
    request_timeout: Duration,
    prompt_timeout: Duration,
}

struct Turn {
    session: SessionId,
    cancel: watch::Sender<bool>,
    capture: Option<capture::Capture>,
}

#[derive(Default)]
struct Coordinator {
    turn: Mutex<Option<Turn>>,
    unusable: AtomicBool,
}

struct Limits {
    request: Duration,
    prompt: Duration,
    permission: Duration,
}

impl Limits {
    fn valid(&self) -> bool {
        [self.request, self.prompt, self.permission]
            .iter()
            .all(|limit| !limit.is_zero())
    }
}

impl Client {
    /// Negotiate ACP v1. You can use the same configuration for any compatible
    /// executable, including an adapter for a harness without native ACP.
    pub async fn connect(options: Launch, permissions: Option<Permissions>) -> Result<Self, Error> {
        let limits = Limits {
            request: options.request_timeout,
            prompt: options.prompt_timeout,
            permission: options.permission_timeout,
        };
        if !options.cwd.is_absolute() || !limits.valid() {
            return Err(Error::InvalidLaunch);
        }
        let mut command = Command::new(&options.program);
        command
            .args(&options.args)
            .current_dir(&options.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if !options.inherit_env {
            command.env_clear();
        }
        command.envs(options.env);
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().ok_or(Error::Closed)?;
        let stdin = child.stdin.take().ok_or(Error::Closed)?;
        Self::initialize(
            wire::lines(stdout, stdin),
            Some(child),
            options.cwd,
            limits,
            permissions,
        )
        .await
    }

    async fn initialize(
        transport: impl agent_client_protocol::ConnectTo<agent_client_protocol::Client> + 'static,
        mut child: Option<Child>,
        cwd: PathBuf,
        limits: Limits,
        permissions: Option<Permissions>,
    ) -> Result<Self, Error> {
        let (ready, connected) = oneshot::channel();
        let (updates, _) = broadcast::channel(256);
        let coordinator = Arc::new(Coordinator::default());
        let events = updates.clone();
        let turns = coordinator.clone();
        let capture_turns = coordinator.clone();
        let approval_timeout = limits.permission;
        let driver = tokio::spawn(async move {
            let _ = agent_client_protocol::Client.builder()
                .on_receive_notification(async move |message: UntypedMessage, _cx| {
                    if message.method == "session/update"
                        && let Some(id) = message.params.get("sessionId").and_then(Value::as_str)
                        && let Some(update) = message.params.get("update")
                    {
                        if let Some(turn) = capture_turns.turn.lock().unwrap().as_mut()
                            && turn.session.0.as_ref() == id
                            && let Some(capture) = turn.capture.as_mut()
                        {
                            capture.update(update);
                        }
                        if events.receiver_count() > 0 {
                            let _ = events.send(Update { session_id: SessionId::new(id), update: update.clone() });
                        }
                    }
                    Ok(())
                }, agent_client_protocol::on_receive_notification!())
                .on_receive_request(async move |request: RequestPermissionRequest, responder, _cx| {
                    let mut cancellation = turns.turn.lock().unwrap().as_ref()
                        .filter(|turn| turn.session == request.session_id)
                        .map(|turn| turn.cancel.subscribe());
                    let mut decision = None;
                    if let (Some(permissions), Some(cancel)) = (&permissions, &mut cancellation)
                        && !*cancel.borrow()
                    {
                        let options = request.options.iter().map(|o| o.option_id.clone()).collect::<Vec<_>>();
                        // Do not detach the caller's approval future. Discard
                        // its decision if this turn is cancelled or ends.
                        let result = tokio::select! {
                            biased;
                            _ = cancel.changed() => None,
                            selected = tokio::time::timeout(approval_timeout, (permissions.0)(request)) => selected.ok().flatten(),
                        };
                        decision = result.filter(|id| !*cancel.borrow() && options.contains(id));
                    }
                    // Serialize the final authorization with cancellation/turn end.
                    let _active = turns.turn.lock().unwrap();
                    let decision = decision.filter(|_| cancellation.as_ref().is_some_and(|cancel| !*cancel.borrow()));
                    responder.respond(RequestPermissionResponse::new(match decision {
                        Some(id) => RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)),
                        None => RequestPermissionOutcome::Cancelled,
                    }))
                }, agent_client_protocol::on_receive_request!())
                .connect_with(transport, async move |connection: ConnectionTo<Agent>| {
                    ready.send(connection.clone()).map_err(|_| agent_client_protocol::Error::internal_error())?;
                    connection.incoming_closed().await;
                    Ok(())
                }).await;
        });
        let startup = async {
            let connection = connected.await.map_err(|_| Error::Closed)?;
            let response = connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            if response.protocol_version != ProtocolVersion::V1 {
                return Err(Error::Version);
            }
            Ok((connection, response))
        };
        let setup = tokio::time::timeout(limits.request, startup)
            .await
            .unwrap_or(Err(Error::Timeout));
        let (connection, init) = match setup {
            Ok(pair) => pair,
            Err(error) => {
                driver.abort();
                if let Some(child) = &mut child {
                    let _ = child.kill().await;
                }
                return Err(error);
            }
        };
        Ok(Self {
            connection,
            driver,
            child,
            cwd,
            init,
            updates,
            coordinator,
            request_timeout: limits.request,
            prompt_timeout: limits.prompt,
        })
    }
    pub fn initialized(&self) -> &InitializeResponse {
        &self.init
    }
    pub fn working_directory(&self) -> &Path {
        &self.cwd
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Update> {
        self.updates.subscribe()
    }

    fn available(&self) -> Result<(), Error> {
        if self.driver.is_finished() || self.coordinator.unusable.load(Ordering::Acquire) {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }

    async fn bounded<T>(
        &self,
        future: impl Future<Output = Result<T, agent_client_protocol::Error>>,
    ) -> Result<T, Error> {
        match tokio::time::timeout(self.request_timeout, future).await {
            Ok(result) => result.map_err(Into::into),
            Err(_) => {
                self.coordinator.unusable.store(true, Ordering::Release);
                Err(Error::Timeout)
            }
        }
    }

    /// Explicitly ask the agent to use an in-protocol authentication method
    /// advertised by `initialized()`. The caller chooses the method and
    /// obtains user consent first. Terminal login stays outside this client.
    pub async fn authenticate(
        &mut self,
        method_id: AuthMethodId,
    ) -> Result<AuthenticateResponse, Error> {
        self.available()?;
        if self.coordinator.turn.lock().unwrap().is_some() {
            return Err(Error::Busy);
        }
        if !self
            .init
            .auth_methods
            .iter()
            .any(|method| matches!(method, AuthMethod::Agent(agent) if agent.id == method_id))
        {
            return Err(Error::UnsupportedAuthMethod);
        }
        self.bounded(
            self.connection
                .send_request(AuthenticateRequest::new(method_id))
                .block_task(),
        )
        .await
    }

    pub async fn new_session(
        &self,
        mcp_servers: Vec<McpServer>,
    ) -> Result<NewSessionResponse, Error> {
        self.available()?;
        self.bounded(
            self.connection
                .send_request(NewSessionRequest::new(self.cwd.clone()).mcp_servers(mcp_servers))
                .block_task(),
        )
        .await
    }

    /// Reload history, if supported by the agent. Subscribe before calling.
    pub async fn load_session(
        &self,
        session: SessionId,
        mcp_servers: Vec<McpServer>,
    ) -> Result<LoadSessionResponse, Error> {
        self.available()?;
        self.bounded(
            self.connection
                .send_request(
                    LoadSessionRequest::new(session, self.cwd.clone()).mcp_servers(mcp_servers),
                )
                .block_task(),
        )
        .await
    }

    /// Reattach without replay where the agent supports `session/resume`.
    pub async fn resume_session(
        &self,
        session: SessionId,
        mcp_servers: Vec<McpServer>,
    ) -> Result<ResumeSessionResponse, Error> {
        self.available()?;
        self.bounded(
            self.connection
                .send_request(
                    ResumeSessionRequest::new(session, self.cwd.clone()).mcp_servers(mcp_servers),
                )
                .block_task(),
        )
        .await
    }

    /// List a page of sessions for this client's working directory. Supply a
    /// previous response's opaque `next_cursor` to continue. The agent must
    /// support `sessionCapabilities.list`; this does not discover sessions locally.
    pub async fn list_sessions(
        &self,
        cursor: Option<String>,
    ) -> Result<ListSessionsResponse, Error> {
        self.available()?;
        self.bounded(
            self.connection
                .send_request(
                    ListSessionsRequest::new()
                        .cwd(self.cwd.clone())
                        .cursor(cursor),
                )
                .block_task(),
        )
        .await
    }

    /// Select a mode advertised for this session. Await this before prompting.
    pub async fn set_session_mode(
        &self,
        session: SessionId,
        mode: SessionModeId,
    ) -> Result<SetSessionModeResponse, Error> {
        self.available()?;
        self.bounded(
            self.connection
                .send_request(SetSessionModeRequest::new(session, mode))
                .block_task(),
        )
        .await
    }

    /// Set an agent-advertised configuration value and return its refreshed
    /// options. Await this before prompting; support and validation are agent-owned.
    pub async fn set_session_config_option(
        &self,
        session: SessionId,
        option: SessionConfigId,
        value: impl Into<SessionConfigOptionValue>,
    ) -> Result<SetSessionConfigOptionResponse, Error> {
        self.available()?;
        self.bounded(
            self.connection
                .send_request(SetSessionConfigOptionRequest::new(session, option, value))
                .block_task(),
        )
        .await
    }

    /// Start a single prompt. Dropping the returned handle doesn't abandon the
    /// in-flight request or allow another prompt to race it. Use `cancel`.
    pub fn start_prompt(
        &self,
        session: SessionId,
        prompt: Vec<ContentBlock>,
    ) -> Result<Prompt, Error> {
        self.start(session, prompt, None).map(Prompt)
    }

    /// Capture bounded text as updates arrive, without relying on a broadcast
    /// subscriber to keep up. The caller still owns stop-reason and output
    /// validation. An exceeded bound fails closed instead of returning partial
    /// output. The cap applies in bytes to every retained segment.
    pub fn start_text_prompt(
        &self,
        session: SessionId,
        prompt: Vec<ContentBlock>,
        mode: TextMode,
        max_text_bytes: usize,
    ) -> Result<TextPrompt, Error> {
        let capture = capture::Capture::new(mode, max_text_bytes)?;
        self.start(session, prompt, Some(capture)).map(TextPrompt)
    }

    fn start(
        &self,
        session: SessionId,
        prompt: Vec<ContentBlock>,
        capture: Option<capture::Capture>,
    ) -> Result<JoinHandle<Result<Completed, Error>>, Error> {
        let mut active = self.coordinator.turn.lock().unwrap();
        self.available()?;
        if active.is_some() {
            return Err(Error::Busy);
        }
        let connection = self.connection.clone();
        let (cancel, _) = watch::channel(false);
        *active = Some(Turn {
            session: session.clone(),
            cancel: cancel.clone(),
            capture,
        });
        let response = connection
            .send_request(PromptRequest::new(session.clone(), prompt))
            .block_task();
        let coordinator = self.coordinator.clone();
        let deadline = self.prompt_timeout;
        Ok(tokio::spawn(async move {
            let result = tokio::time::timeout(deadline, response).await;
            let mut active = coordinator.turn.lock().unwrap();
            cancel.send_replace(true);
            let capture = active.take().and_then(|turn| turn.capture);
            match result {
                Ok(response) => Ok(Completed {
                    response: response?,
                    capture,
                }),
                Err(_) => {
                    coordinator.unusable.store(true, Ordering::Release);
                    let _ = connection.send_notification(CancelNotification::new(session));
                    Err(Error::Timeout)
                }
            }
        }))
    }

    /// Signal cancellation only for the indicated in-flight session. This is a
    /// protocol notification, not a guarantee that agent tools have stopped.
    pub fn cancel(&self, session: &SessionId) -> Result<bool, Error> {
        let active = self.coordinator.turn.lock().unwrap();
        if let Some(turn) = active.as_ref().filter(|turn| &turn.session == session) {
            if *turn.cancel.borrow() {
                return Ok(false);
            }
            turn.cancel.send_replace(true);
            self.connection
                .send_notification(CancelNotification::new(session.clone()))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Terminate and reap the direct subprocess. Does not promise to stop
    /// grandchildren or undo agent work.
    pub async fn shutdown(mut self) -> Result<ExitStatus, Error> {
        self.driver.abort();
        let child = self.child.as_mut().ok_or(Error::Closed)?;
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        child.start_kill()?;
        child.wait().await.map_err(Into::into)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

/// Join handle for an in-flight prompt. Drop detaches the wait, not the turn.
pub struct Prompt(JoinHandle<Result<Completed, Error>>);

struct Completed {
    response: PromptResponse,
    capture: Option<capture::Capture>,
}

impl Prompt {
    pub async fn finish(self) -> Result<PromptResponse, Error> {
        self.0
            .await
            .map_err(|_| Error::Closed)?
            .map(|done| done.response)
    }
}

/// A running turn configured for one-shot, bounded assistant text collection.
pub struct TextPrompt(JoinHandle<Result<Completed, Error>>);

/// Captured text and the original agent's protocol stop reason.
pub struct TextResponse {
    pub response: PromptResponse,
    pub text: String,
}

impl TextPrompt {
    pub async fn finish(self) -> Result<TextResponse, Error> {
        let done = self.0.await.map_err(|_| Error::Closed)??;
        let text = done.capture.ok_or(Error::Closed)?.finish()?;
        Ok(TextResponse {
            response: done.response,
            text,
        })
    }
}
