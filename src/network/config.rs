use nix::{libc, unistd::geteuid};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read},
    net::SocketAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use url::{Host, Url};

use super::{NetworkError, Result};

const MAX_CONFIG: usize = 64 * 1024;
const MAX_PEM: usize = 256 * 1024;
const INVALID_NATIVE_COMMANDS: &str = "invalid operator native command allowlist";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ServeFile {
    pub(super) listen: Option<SocketAddr>,
    pub(super) token_file: Option<PathBuf>,
    #[serde(default)]
    pub(super) streamable_http: bool,
    pub(super) tls: Option<TlsFiles>,
    pub(super) workspace: PathBuf,
    pub(super) default_backend: Option<String>,
    #[serde(default)]
    pub(super) backends: BTreeMap<String, Backend>,
    // Legacy single-executable profile.
    pub(super) program: Option<PathBuf>,
    #[serde(default)]
    pub(super) args: Vec<String>,
    #[serde(default)]
    pub(super) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) pass_env: Vec<String>,
    #[serde(default)]
    pub(super) allow_approval: bool,
    pub(super) controls: Option<Controls>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Backend {
    pub(super) program: PathBuf,
    #[serde(default)]
    pub(super) args: Vec<String>,
    #[serde(default)]
    pub(super) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) pass_env: Vec<String>,
    #[serde(default)]
    pub(super) allow_approval: bool,
    #[serde(default)]
    pub(super) controls: Controls,
    pub(super) a2a: Option<Peer>,
    #[serde(default)]
    pub(super) allow_resume: bool,
    // Eligibility for explicit carry or handoff, not consent to implicit transfer.
    #[serde(default = "share_by_default")]
    pub(super) share_context: bool,
    #[serde(skip)]
    pub(super) bindings: Option<Arc<super::rpc::Bindings>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Peer {
    pub(super) listen: SocketAddr,
    pub(super) token_file: PathBuf,
}

fn share_by_default() -> bool {
    true
}

impl ServeFile {
    pub(super) fn default_name(&self) -> &str {
        self.default_backend.as_deref().unwrap_or("default")
    }

    pub(super) fn prepare(&mut self) -> Result<()> {
        let invalid =
            NetworkError::Configuration("choose a single program or a named backend registry");
        if let Some(program) = self.program.take() {
            if self.default_backend.is_some() || !self.backends.is_empty() {
                return Err(invalid);
            }
            self.backends.insert(
                "default".into(),
                Backend {
                    program,
                    args: std::mem::take(&mut self.args),
                    env: std::mem::take(&mut self.env),
                    pass_env: std::mem::take(&mut self.pass_env),
                    allow_approval: self.allow_approval,
                    controls: self.controls.take().unwrap_or_default(),
                    a2a: None,
                    allow_resume: false,
                    share_context: false,
                    bindings: None,
                },
            );
        } else if self.default_backend.is_none()
            || !self.backends.contains_key(self.default_name())
            || self.backends.len() > 16
            || !self.args.is_empty()
            || !self.env.is_empty()
            || !self.pass_env.is_empty()
            || self.allow_approval
            || self.controls.is_some()
        {
            return Err(invalid);
        } else {
            for (name, backend) in &mut self.backends {
                if !super::commands::backend_name(name) {
                    return Err(NetworkError::Configuration("invalid backend name"));
                }
                if backend
                    .controls
                    .native_commands
                    .iter()
                    .any(|name| super::commands::registry_command(name))
                {
                    return Err(NetworkError::Configuration(INVALID_NATIVE_COMMANDS));
                }
                backend.controls.normalized_commands = true;
            }
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Controls {
    #[serde(default)]
    pub(super) modes: Vec<String>,
    #[serde(default)]
    pub(super) config_options: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub(super) normalized_commands: bool,
    #[serde(default)]
    pub(super) native_commands: Vec<String>,
}

impl Controls {
    pub(super) fn validate_commands(&self) -> Result<()> {
        if (!self.normalized_commands && !self.native_commands.is_empty())
            || self.native_commands.len() > 64
            || self
                .native_commands
                .iter()
                .any(|name| !super::commands::native_name(name))
        {
            return Err(NetworkError::Configuration(INVALID_NATIVE_COMMANDS));
        }
        Ok(())
    }

    pub(super) fn mode(&self, mode: &str) -> bool {
        self.modes.iter().any(|allowed| allowed == mode)
    }

    pub(super) fn setting(&self, config: &str, value: &str) -> bool {
        self.config_options
            .get(config)
            .is_some_and(|values| values.iter().any(|allowed| allowed == value))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TlsFiles {
    cert_file: PathBuf,
    key_file: PathBuf,
}

/// Operator-supplied network endpoint and credential references.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    /// Exact ACP endpoint, including the /acp path.
    pub endpoint: String,
    /// Owner-only bearer token file.
    pub token_file: PathBuf,
    /// Optional private trust roots in PEM format, replacing the public roots.
    pub ca_file: Option<PathBuf>,
    /// Optional exact workspace mapping used by the stdio bridge.
    pub workspace_alias: Option<WorkspaceAlias>,
}

/// Map one local ACP workspace path to the operator-provisioned remote path.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceAlias {
    pub local: PathBuf,
    pub remote: PathBuf,
}

impl Endpoint {
    /// Read a bounded endpoint configuration from a private regular file.
    pub fn from_file(path: &Path) -> Result<Self> {
        load(path)
    }
}

pub(super) fn load<D: serde::de::DeserializeOwned>(path: &Path) -> Result<D> {
    let data = bytes(path, MAX_CONFIG, true, None)?;
    serde_json::from_slice(&data)
        .map_err(|_| NetworkError::Configuration("invalid JSON configuration"))
}

pub(super) fn token(path: &Path, outside: Option<&Path>) -> Result<Vec<u8>> {
    let data = bytes(path, 130, true, outside)?;
    let value = data.strip_suffix(b"\n").unwrap_or(&data);
    let value = value.strip_suffix(b"\r").unwrap_or(value);
    let mut unpadded = value;
    while let Some(prefix) = unpadded.strip_suffix(b"=") {
        unpadded = prefix;
    }
    if !(32..=128).contains(&value.len())
        || unpadded.is_empty()
        || !unpadded
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte))
    {
        return Err(NetworkError::Configuration("invalid bearer token file"));
    }
    Ok(value.to_vec())
}

pub(super) fn token_hash(value: &[u8]) -> [u8; 32] {
    Sha256::digest(value).into()
}

pub(super) fn server_tls(
    tls: &TlsFiles,
    workspace: &Path,
    streamable_http: bool,
) -> Result<Arc<ServerConfig>> {
    let chain = certificates(&tls.cert_file, Some(workspace))?;
    let key = bytes(&tls.key_file, MAX_PEM, true, Some(workspace))?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(key.as_slice()))
        .ok()
        .flatten()
        .ok_or(NetworkError::Configuration("invalid TLS private key"))?;
    let mut config =
        ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|_| NetworkError::Configuration("invalid TLS versions"))?
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .map_err(|_| NetworkError::Configuration("invalid TLS certificate and key"))?;
    if streamable_http {
        config.alpn_protocols.push(b"h2".to_vec());
    }
    config.alpn_protocols.push(b"http/1.1".to_vec());
    Ok(Arc::new(config))
}

pub(super) fn client_tls(ca_file: Option<&Path>) -> Result<Arc<ClientConfig>> {
    tls_client(ca_file, b"http/1.1")
}

pub(super) fn tls_client(ca_file: Option<&Path>, alpn: &[u8]) -> Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    if let Some(path) = ca_file {
        for cert in certificates(path, None)? {
            roots
                .add(cert)
                .map_err(|_| NetworkError::Configuration("invalid CA trust anchor"))?;
        }
    } else {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    let mut config =
        ClientConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|_| NetworkError::Configuration("invalid TLS versions"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols.push(alpn.to_vec());
    Ok(Arc::new(config))
}

fn certificates(
    path: &Path,
    outside: Option<&Path>,
) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>> {
    let pem = bytes(path, MAX_PEM, false, outside)?;
    let certs = rustls_pemfile::certs(&mut BufReader::new(pem.as_slice()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(|_| NetworkError::Configuration("invalid PEM certificate"))?;
    if certs.is_empty() {
        return Err(NetworkError::Configuration("missing PEM certificate"));
    }
    Ok(certs)
}

pub(super) fn endpoint(value: &str) -> Result<Url> {
    let invalid = || NetworkError::Configuration("invalid ACP network endpoint");
    if value.len() > 2048 {
        return Err(invalid());
    }
    let parsed = Url::parse(value).map_err(|_| invalid())?;
    if parsed.path() != "/acp"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host().is_none()
        || parsed.as_str() != value
    {
        return Err(invalid());
    }
    match (parsed.scheme(), parsed.host()) {
        ("wss" | "https", _) => Ok(parsed),
        ("ws", Some(Host::Ipv4(ip))) if ip.is_loopback() => Ok(parsed),
        ("ws", Some(Host::Ipv6(ip))) if ip.is_loopback() => Ok(parsed),
        _ => Err(invalid()),
    }
}

pub(super) fn alias(alias: Option<&WorkspaceAlias>) -> Result<()> {
    if let Some(alias) = alias
        && (!alias.local.is_absolute()
            || !alias.remote.is_absolute()
            || alias.local.to_str().is_none()
            || alias.remote.to_str().is_none())
    {
        return Err(NetworkError::Configuration("invalid workspace alias"));
    }
    Ok(())
}

pub(super) fn bytes(
    path: &Path,
    limit: usize,
    private: bool,
    outside: Option<&Path>,
) -> Result<Vec<u8>> {
    let invalid = || NetworkError::Configuration("invalid configuration, credential, or PEM file");
    if !path.is_absolute() {
        return Err(invalid());
    }
    let canonical = path.canonicalize().map_err(|_| invalid())?;
    if outside.is_some_and(|workspace| canonical.starts_with(workspace)) {
        return Err(invalid());
    }
    let mut file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| invalid())?;
    let opened = file.metadata().map_err(|_| invalid())?;
    let named = fs::metadata(&canonical).map_err(|_| invalid())?;
    if !opened.is_file()
        || opened.dev() != named.dev()
        || opened.ino() != named.ino()
        || path.canonicalize().map_err(|_| invalid())? != canonical
        || opened.len() > limit as u64
        || (private
            && (opened.uid() != geteuid().as_raw()
                || !matches!(opened.mode() & 0o7777, 0o400 | 0o600)
                || opened.nlink() != 1))
    {
        return Err(invalid());
    }
    let mut contents = Vec::new();
    (&mut file)
        .take(limit as u64 + 1)
        .read_to_end(&mut contents)
        .map_err(|_| invalid())?;
    if contents.len() > limit {
        return Err(invalid());
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_profile_allows_native_registry_command_names() {
        let controls = json!({
            "normalized_commands": true, "native_commands": ["config", "backend", "handoff"]
        });
        let mut profile: ServeFile = serde_json::from_value(json!({
            "workspace": "/work", "program": "/usr/bin/true", "controls": controls
        }))
        .unwrap();
        profile.prepare().unwrap();
        profile.backends[profile.default_name()]
            .controls
            .validate_commands()
            .unwrap();
    }

    #[test]
    fn named_registry_reserves_its_builtin_command_names() {
        for name in ["config", "backend", "handoff"] {
            let mut profile: ServeFile = serde_json::from_value(json!({
                "workspace": "/work", "default_backend": "agent", "backends": {
                    "agent": {"program": "/usr/bin/true", "controls": {"native_commands": [name]}}
                }
            }))
            .unwrap();
            let result = profile.prepare().and_then(|()| {
                profile.backends[profile.default_name()]
                    .controls
                    .validate_commands()
            });
            assert!(
                matches!(
                    result,
                    Err(NetworkError::Configuration(
                        "invalid operator native command allowlist"
                    ))
                ),
                "{name}: {result:?}"
            );
        }
    }
}
