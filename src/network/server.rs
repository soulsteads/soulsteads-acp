use futures::StreamExt;
use nix::{
    errno::Errno,
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    fs, os::unix::fs::PermissionsExt, path::Path, process::Stdio, sync::Arc, time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, watch},
    task::JoinSet,
    time,
};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::{HeaderValue, StatusCode, Version, header},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};
use uuid::Uuid;

use super::{
    NetworkError, Result, config,
    config::{Backend, ServeFile},
    http as http_transport,
    router::Router,
    rpc::{Route, Session},
    socket_limits, socket_write, transport_write,
};
use crate::wire;

const CONNECTION_LIMIT: usize = 16;
pub(super) const STARTUP: Duration = Duration::from_secs(10);
pub(super) const IDLE: Duration = Duration::from_secs(15 * 60);
const CLEANUP: Duration = Duration::from_secs(3);
// Native Harness budgets ten seconds to settle active runs after ACP EOF.
const CHILD_EOF_GRACE: Duration = Duration::from_secs(12);

pub(super) struct Policy {
    pub(super) config: ServeFile,
    pub(super) token: [u8; 32],
    tls: Option<TlsAcceptor>,
}

/// Serve the operator's configured ACP endpoint and optional loopback A2A peers.
pub async fn serve(path: &Path) -> Result<()> {
    let policy = Arc::new(Policy::load(path)?);
    let listener = TcpListener::bind(policy.config.listen.expect("validated listener")).await?;
    let peers = super::a2a::Listener::bind(&policy).await?;
    let (stop, _) = watch::channel(false);
    let mut listeners = JoinSet::new();
    for peer in peers {
        listeners.spawn(peer.serve(stop.subscribe()));
    }
    let http = policy
        .config
        .streamable_http
        .then(|| http_transport::Service::new(policy.clone(), stop.subscribe()));
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (scheme, local) = (
        if policy.tls.is_some() { "wss" } else { "ws" },
        listener.local_addr()?,
    );
    eprintln!("soulsteads-acp: listening on {scheme}://{local}/acp");
    let permits = Arc::new(Semaphore::new(CONNECTION_LIMIT));
    let mut connections = JoinSet::new();
    let mut cleanup_failed = false;
    let listener_result = loop {
        tokio::select! {
            _ = term.recv() => break Ok(()),
            _ = interrupt.recv() => break Ok(()),
            Some(_) = listeners.join_next() => break Err(std::io::Error::other("A2A listener stopped")),
            Some(joined) = connections.join_next() => {
                report(joined, &mut cleanup_failed);
            }
            result = listener.accept() => {
                let (stream, _) = match result {
                    Ok(accepted) => accepted,
                    Err(error) => break Err(error),
                };
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    continue;
                };
                let policy = policy.clone();
                let stop = stop.subscribe();
                let http = http.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    accept(stream, policy, stop, http).await
                });
            }
        }
    };
    drop(listener);
    stop.send_replace(true);
    while let Some(joined) = connections.join_next().await {
        report(joined, &mut cleanup_failed);
    }
    while let Some(joined) = listeners.join_next().await {
        report(joined, &mut cleanup_failed);
    }
    if let Some(http) = http {
        http.shutdown().await?;
    }
    if cleanup_failed {
        return Err(NetworkError::ChildCleanup);
    }
    listener_result.map_err(Into::into)
}

fn report(
    joined: std::result::Result<Result<()>, tokio::task::JoinError>,
    cleanup_failed: &mut bool,
) {
    if matches!(joined, Err(_) | Ok(Err(NetworkError::ChildCleanup))) {
        *cleanup_failed = true;
        eprintln!("soulsteads-acp: child cleanup failed");
    }
}

impl Policy {
    fn load(path: &Path) -> Result<Self> {
        let mut config = load_profiles(path)?;
        for profile in config.backends.values_mut().filter(|p| p.allow_resume) {
            profile.bindings = Some(Arc::default());
        }
        let listen = config
            .listen
            .ok_or(NetworkError::Configuration("missing listener"))?;
        let file = config
            .token_file
            .as_ref()
            .ok_or(NetworkError::Configuration("missing bearer file"))?;
        let token = config::token(file, Some(&config.workspace))?;
        let token = config::token_hash(&token);
        let tls = config
            .tls
            .as_ref()
            .map(|paths| config::server_tls(paths, &config.workspace, config.streamable_http))
            .transpose()?
            .map(TlsAcceptor::from);
        if tls.is_none() && !listen.ip().is_loopback() {
            return Err(NetworkError::Configuration(
                "non-loopback ACP listeners require TLS",
            ));
        }
        if tls.is_none() && config.streamable_http {
            return Err(NetworkError::Configuration(
                "Streamable HTTP requires TLS with HTTP/2",
            ));
        }
        Ok(Self { config, token, tls })
    }
}

pub(super) fn load_profiles(path: &Path) -> Result<ServeFile> {
    if nix::unistd::geteuid().is_root() {
        return Err(NetworkError::Configuration(
            "ACP harness service must run as an unprivileged user",
        ));
    }
    let mut file: ServeFile = config::load(path)?;
    file.prepare()?;
    let workspace = file.workspace.canonicalize()?;
    if !file.workspace.is_absolute()
        || workspace.to_str().is_none()
        || workspace.parent().is_none()
        || !workspace.is_dir()
        || path.canonicalize()?.starts_with(&workspace)
    {
        return Err(NetworkError::Configuration(
            "workspace or profile path is invalid",
        ));
    }
    for config in file.backends.values_mut() {
        config.controls.validate_commands()?;
        let program = config.program.canonicalize()?;
        let metadata = fs::metadata(&program)?;
        if !config.program.is_absolute()
            || !metadata.is_file()
            || metadata.permissions().mode() & 0o111 == 0
            || metadata.permissions().mode() & 0o6000 != 0
            || program.starts_with(&workspace)
        {
            return Err(NetworkError::Configuration("program path is invalid"));
        }
        config.program = program;
        // Do not allow a client-supplied PATH or broad inheritance. An operator
        // may explicitly reference an already injected, process-local variable.
        if config.args.len() > 128
            || config.env.len() + config.pass_env.len() > 128
            || config.args.iter().any(|arg| arg.contains('\0'))
            || config
                .env
                .iter()
                .any(|(name, value)| !env_name(name) || value.contains('\0'))
        {
            return Err(NetworkError::Configuration(
                "invalid operator launch arguments or environment",
            ));
        }
        for name in &config.pass_env {
            if !env_name(name) || config.env.contains_key(name) {
                return Err(NetworkError::Configuration(
                    "invalid operator environment reference",
                ));
            }
            let value = std::env::var(name).map_err(|_| {
                NetworkError::Configuration("operator environment reference unavailable")
            })?;
            config.env.insert(name.clone(), value);
        }
    }
    file.workspace = workspace;
    Ok(file)
}

fn env_name(name: &str) -> bool {
    let mut chars = name.bytes();
    chars
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

trait WireStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> WireStream for T {}

async fn accept(
    stream: TcpStream,
    policy: Arc<Policy>,
    mut stop: watch::Receiver<bool>,
    http: Option<Arc<http_transport::Service>>,
) -> Result<()> {
    let stream: Box<dyn WireStream> = if let Some(tls) = &policy.tls {
        let tls_stream = tokio::select! {
            _ = stop.changed() => return Ok(()),
            result = time::timeout(STARTUP, tls.accept(stream)) => result
                .map_err(|_| NetworkError::Timeout)?
                .map_err(|_| NetworkError::Handshake)?,
        };
        if tls_stream.get_ref().1.alpn_protocol() == Some(b"h2") {
            return http
                .ok_or(NetworkError::Handshake)?
                .serve(tls_stream, stop)
                .await;
        }
        Box::new(tls_stream)
    } else {
        Box::new(stream)
    };
    let handshake = async {
        accept_hdr_async_with_config(
            stream,
            |request: &Request, response| authorize(request, response, &policy.token),
            Some(socket_limits()),
        )
        .await
        .map_err(|_| NetworkError::Handshake)
    };
    let mut socket = tokio::select! {
        _ = stop.changed() => return Ok(()),
        result = time::timeout(STARTUP, handshake) => result.map_err(|_| NetworkError::Timeout)??,
    };
    let mut session = Router::initial(&policy.config);
    let startup = tokio::select! {
        _ = stop.changed() => None,
        result = time::timeout(STARTUP, initialize(&mut socket, &policy.config, &mut session)) => {
            Some(result.map_err(|_| NetworkError::Timeout)??)
        }
    };
    let Some(first) = startup else {
        service_close(&mut socket, CloseCode::Away).await;
        return Ok(());
    };
    let Some(first) = first else {
        return Ok(());
    };
    let mut router = Router::start(&policy.config, session)?;
    let drive = async {
        router.deliver(Route::Child(first)).await?;
        let idle = time::sleep(IDLE);
        tokio::pin!(idle);
        loop {
            let deadline = router.session().deadline();
            tokio::select! {
                _ = &mut idle => break Err(NetworkError::Timeout),
                _ = wait_deadline(deadline) => {
                    for next in router.session_mut().expire()? {
                        dispatch(&mut socket, router.deliver(next).await?).await?;
                    }
                }
                received = socket.next() => {
                    let Some(received) = received else { break Ok(()); };
                    match received.map_err(|_| NetworkError::Closed)? {
                        Message::Text(text) => {
                            let next = router.session_mut().client(&text, &policy.config.workspace)?;
                            dispatch(&mut socket, router.deliver(next).await?).await?;
                        }
                        Message::Ping(_) => super::flush(&mut socket).await?,
                        Message::Close(_) => {
                            let _ = super::flush(&mut socket).await;
                            break Ok(());
                        }
                        _ => {}
                    }
                }
                event = router.next() => {
                    let Some(messages) = router.receive(event).await? else { break Ok(()); };
                    dispatch(&mut socket, messages).await?;
                }
            }
            idle.as_mut().reset(time::Instant::now() + IDLE);
        }
    };
    let result = tokio::select! {
        biased;
        _ = stop.changed() => None,
        result = drive => Some(result),
    };
    if result.is_none() {
        let code = if router.session().has_pending() {
            CloseCode::Restart
        } else {
            CloseCode::Away
        };
        let (_, cleanup) = tokio::join!(service_close(&mut socket, code), router.finish());
        return cleanup;
    }
    drop(socket);
    router.finish().await?;
    result.unwrap_or(Ok(()))
}

async fn service_close(socket: &mut WebSocketStream<Box<dyn WireStream>>, code: CloseCode) {
    let _ = super::send(
        socket,
        Message::Close(Some(CloseFrame {
            code,
            reason: "ACP listener stopping".into(),
        })),
    )
    .await;
}

pub(super) async fn wait_deadline(deadline: Option<time::Instant>) {
    if let Some(deadline) = deadline {
        time::sleep_until(deadline).await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn initialize(
    socket: &mut WebSocketStream<Box<dyn WireStream>>,
    config: &ServeFile,
    session: &mut Session,
) -> Result<Option<super::json::Value>> {
    while let Some(message) = socket.next().await {
        match message.map_err(|_| NetworkError::Closed)? {
            Message::Text(text) => match session.client(&text, &config.workspace)? {
                Route::Child(value) => return Ok(Some(value)),
                Route::Client(value) => socket_write(socket, &value).await?,
                Route::Ignore => {}
                Route::Control { .. } | Route::Manage { .. } => return Err(NetworkError::Protocol),
            },
            Message::Ping(_) => super::flush(socket).await?,
            Message::Close(_) => {
                let _ = super::flush(socket).await;
                break;
            }
            _ => {}
        }
    }
    Ok(None)
}

async fn dispatch(
    socket: &mut WebSocketStream<Box<dyn WireStream>>,
    messages: Vec<super::json::Value>,
) -> Result<()> {
    for value in messages {
        socket_write(socket, &value).await?;
    }
    Ok(())
}

/// Host a local ACP client directly, without opening a network listener.
pub async fn stdio(path: &Path) -> Result<()> {
    let config = load_profiles(path)?;
    let mut session = Router::initial(&config);
    let mut input = wire::incoming(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let first = loop {
        tokio::select! {
            _ = term.recv() => return Ok(()),
            _ = interrupt.recv() => return Ok(()),
            line = input.next() => {
                let Some(line) = line else { return Ok(()); };
                match session.client(&line?, &config.workspace)? {
                    Route::Child(value) => break value,
                    Route::Client(value) => transport_write(&mut output, &value).await?,
                    Route::Ignore => {}
                    _ => return Err(NetworkError::Protocol),
                }
            }
        }
    };
    let mut router = Router::start(&config, session)?;
    let drive = async {
        router.deliver(Route::Child(first)).await?;
        loop {
            let deadline = router.session().deadline();
            let messages = tokio::select! {
                _ = wait_deadline(deadline) => {
                    let mut messages = Vec::new();
                    for route in router.session_mut().expire()? {
                        messages.extend(router.deliver(route).await?);
                    }
                    messages
                }
                line = input.next() => {
                    let Some(line) = line else { break Ok(()); };
                    let route = router.session_mut().client(&line?, &config.workspace)?;
                    router.deliver(route).await?
                }
                event = router.next() => {
                    let Some(messages) = router.receive(event).await? else { break Ok(()); };
                    messages
                }
            };
            for message in messages {
                transport_write(&mut output, &message).await?;
            }
        }
    };
    let result = tokio::select! {
        _ = term.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
        result = drive => result,
    };
    router.finish().await?;
    result
}

#[allow(clippy::result_large_err)]
fn authorize(
    request: &Request,
    mut response: Response,
    token_hash: &[u8; 32],
) -> std::result::Result<Response, ErrorResponse> {
    let uri = request.uri();
    let headers = request.headers();
    if uri.path() != "/acp" || uri.scheme().is_some() || uri.authority().is_some() {
        return Err(reject(StatusCode::NOT_FOUND));
    }
    if request.version() != Version::HTTP_11
        || uri.query().is_some()
        || headers.contains_key(header::TRANSFER_ENCODING)
        || headers
            .get_all(header::CONTENT_LENGTH)
            .iter()
            .any(|v| v != "0")
    {
        return Err(reject(StatusCode::BAD_REQUEST));
    }
    if headers.contains_key(header::ORIGIN) {
        return Err(reject(StatusCode::FORBIDDEN));
    }
    if !bearer_valid(headers, token_hash) {
        let mut denied = reject(StatusCode::UNAUTHORIZED);
        denied
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return Err(denied);
    }
    let connection = Uuid::new_v4().to_string();
    response.headers_mut().insert(
        "acp-connection-id",
        HeaderValue::from_str(&connection).expect("UUID is a valid header"),
    );
    Ok(response)
}

pub(super) fn bearer_valid(headers: &hyper::HeaderMap, token_hash: &[u8; 32]) -> bool {
    let mut authorization = headers.get_all(header::AUTHORIZATION).iter();
    let bearer = authorization.next().map(HeaderValue::as_bytes);
    let valid = bearer.is_some_and(|header| {
        let Some((scheme, token)) = header.split_at_checked(7) else {
            return false;
        };
        scheme.eq_ignore_ascii_case(b"Bearer ")
            && (32..=128).contains(&token.len())
            && bool::from(token_hash.ct_eq(&config::token_hash(token)))
    });
    valid && authorization.next().is_none()
}

fn reject(status: StatusCode) -> ErrorResponse {
    let mut response = ErrorResponse::new(None);
    *response.status_mut() = status;
    response
}

pub(super) struct OwnedChild {
    pub(super) child: Child,
    group: Option<Pid>,
}

impl OwnedChild {
    pub(super) fn start(config: &Backend, workspace: &Path) -> Result<Self> {
        let mut command = Command::new(&config.program);
        command
            .args(&config.args)
            .current_dir(workspace)
            .env_clear()
            .envs(&config.env)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let child = command.spawn()?;
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .ok_or(NetworkError::ChildCleanup)?;
        Ok(Self {
            child,
            group: Some(Pid::from_raw(group)),
        })
    }

    pub(super) async fn finish(mut self, drain: impl Future<Output = ()>) -> Result<()> {
        // Keep the leader unreaped until its group is signalled, even when
        // the executable exited normally. This pins the owned group identity.
        let _ = time::timeout(CHILD_EOF_GRACE, async {
            tokio::select! {
                _ = self.leader_exited() => {}
                _ = drain => self.leader_exited().await,
            }
        })
        .await;
        self.kill_group()?;
        time::timeout(CLEANUP, self.child.wait())
            .await
            .map_err(|_| NetworkError::ChildCleanup)?
            .map_err(|_| NetworkError::ChildCleanup)?;
        Ok(())
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn leader_exited(&self) {
        use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};
        let group = self.group.expect("child group is pinned during cleanup");
        let flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT | WaitPidFlag::WNOHANG;
        loop {
            match waitid(Id::Pid(group), flags) {
                Ok(WaitStatus::Exited(..) | WaitStatus::Signaled(..)) => return,
                Ok(_) | Err(Errno::EINTR) => time::sleep(Duration::from_millis(20)).await,
                Err(_) => return std::future::pending().await,
            }
        }
    }

    #[cfg(target_os = "macos")]
    async fn leader_exited(&self) {
        let group = self.group.expect("child group is pinned during cleanup");
        let Some(pid) = rustix::process::Pid::from_raw(group.as_raw()) else {
            return std::future::pending().await;
        };
        loop {
            match macos_child_exit(pid) {
                Ok(Some(_)) => return,
                Ok(None) | Err(rustix::io::Errno::INTR) => {
                    time::sleep(Duration::from_millis(20)).await;
                }
                Err(_) => return std::future::pending().await,
            }
        }
    }

    #[cfg(not(any(
        target_os = "macos",
        all(target_os = "linux", not(target_env = "uclibc"))
    )))]
    async fn leader_exited(&self) {
        // Retain the cooperative window where no non-reaping wait is available.
        std::future::pending::<()>().await;
    }

    fn kill_group(&mut self) -> Result<()> {
        if let Some(group) = self.group {
            match killpg(group, Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => self.group = None,
                #[cfg(target_os = "macos")]
                Err(Errno::EPERM)
                    if self.child.id() == u32::try_from(group.as_raw()).ok()
                        && macos_group_has_only_exited_leader(group) =>
                {
                    self.group = None;
                }
                Err(_) => return Err(NetworkError::ChildCleanup),
            }
        }
        Ok(())
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.kill_group();
    }
}

// Darwin excludes zombies from POSIX process-group signaling. An existing
// group containing only its unreaped leader can therefore return EPERM.
#[cfg(target_os = "macos")]
fn macos_group_has_only_exited_leader(group: Pid) -> bool {
    use libproc::processes::{ProcFilter, pids_by_type};

    let Some(pid) = rustix::process::Pid::from_raw(group.as_raw()) else {
        return false;
    };
    let Ok(leader) = u32::try_from(group.as_raw()) else {
        return false;
    };
    if leader <= 1 || !matches!(macos_child_exit(pid), Ok(Some(_))) {
        return false;
    }

    // Darwin's group query sizes its buffer for the system process count
    // plus slack. The locked enumeration includes live and zombie members.
    macos_is_sole_member(
        leader,
        pids_by_type(ProcFilter::ByProgramGroup { pgrpid: leader }),
    )
}

#[cfg(target_os = "macos")]
fn macos_child_exit(
    pid: rustix::process::Pid,
) -> rustix::io::Result<Option<rustix::process::WaitIdStatus>> {
    use rustix::process::{WaitId, WaitIdOptions, waitid};

    // The Darwin P_PID selector observes the owned child; NOWAIT keeps
    // its PID pinned until the group membership check and final reap.
    waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )
    .map(|status| {
        status.filter(|status| {
            status.raw_signo() == nix::libc::SIGCHLD
                && (status.exited() || status.killed() || status.dumped())
        })
    })
}

#[cfg(target_os = "macos")]
fn macos_is_sole_member(leader: u32, members: std::io::Result<Vec<u32>>) -> bool {
    matches!(members, Ok(members) if members == [leader])
}

#[cfg(all(test, target_os = "macos"))]
mod macos_cleanup_tests {
    use super::*;
    use nix::libc;

    fn launch(group: libc::pid_t) -> Child {
        let mut command = Command::new("/bin/cat");
        command
            .process_group(group)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command.spawn().unwrap()
    }

    async fn reap(child: &mut Child) -> std::process::ExitStatus {
        time::timeout(CLEANUP, child.wait()).await.unwrap().unwrap()
    }

    #[test]
    fn darwin_cleanup_rejects_denied_or_ambiguous_membership() {
        let leader = 123;
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(!macos_is_sole_member(leader, Err(denied)));
        assert!(!macos_is_sole_member(leader, Ok(vec![])));
        assert!(!macos_is_sole_member(leader, Ok(vec![456])));
        assert!(!macos_is_sole_member(leader, Ok(vec![123, 456])));
        assert!(macos_is_sole_member(leader, Ok(vec![123])));
    }

    #[tokio::test]
    async fn darwin_cooperative_child_finishes_before_the_eof_grace() {
        let child = launch(0);
        let group = Pid::from_raw(i32::try_from(child.id().unwrap()).unwrap());
        let mut process = OwnedChild {
            child,
            group: Some(group),
        };
        assert!(
            time::timeout(Duration::from_millis(80), process.leader_exited())
                .await
                .is_err()
        );
        drop(process.child.stdin.take());
        // A fast child is still owned until finish signals the group and reaps it.
        time::timeout(CLEANUP, process.finish(std::future::pending()))
            .await
            .expect("cooperative child exhausted the EOF grace")
            .unwrap();
    }

    #[tokio::test]
    async fn darwin_cleanup_requires_the_pinned_group_to_contain_only_the_exited_leader() {
        use std::{io::Write, os::unix::process::ExitStatusExt};

        let leader = launch(0);
        let group = Pid::from_raw(i32::try_from(leader.id().unwrap()).unwrap());
        let mut member = launch(group.as_raw());
        let mut process = OwnedChild {
            child: leader,
            group: Some(group),
        };
        assert!(!macos_group_has_only_exited_leader(group));
        drop(process.child.stdin.take());
        // Wait for an actual non-reaping exit witness. A live group member
        // must still make the production proof reject the group.
        time::timeout(CLEANUP, async {
            loop {
                let pid = rustix::process::Pid::from_raw(group.as_raw()).unwrap();
                if let Some(status) = macos_child_exit(pid).unwrap() {
                    assert!(status.exited());
                    break;
                }
                time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(!macos_group_has_only_exited_leader(group));
        assert!(member.try_wait().unwrap().is_none());
        assert_eq!(killpg(group, Signal::SIGKILL), Ok(()));
        assert_eq!(reap(&mut member).await.signal(), Some(libc::SIGKILL));
        assert!(macos_group_has_only_exited_leader(group));

        // The owned leader remains pinned. Record the real OS result rather
        // than manufacture an EPERM on systems that treat the group as gone.
        let signal_result = killpg(group, Signal::SIGKILL);
        writeln!(
            std::io::stderr().lock(),
            "Darwin exited-only owned ACP group signal: {signal_result:?}"
        )
        .unwrap();
        assert!(matches!(
            signal_result,
            Ok(()) | Err(Errno::EPERM) | Err(Errno::ESRCH)
        ));
        process.kill_group().unwrap();
        assert!(process.group.is_none());
        assert!(reap(&mut process.child).await.success());
        assert!(!macos_group_has_only_exited_leader(group));
    }
}
