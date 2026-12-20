//! A supervised ACP stdio adapter for OpenCode's native REST server.
mod api;
mod turn;

use futures::StreamExt;
use nix::unistd::geteuid;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncWrite, BufReader},
    process::{Child, ChildStdin, Command},
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

use super::{NetworkError, Result, commands, config};
use crate::wire;
use api::Api;
use turn::{Admission, Turn};

const VERSION: &str = "2.6.4";
const STARTUP: Duration = Duration::from_secs(8);
const NATIVE_CLEANUP: Duration = Duration::from_secs(7);
const TURN_LIMIT: Duration = Duration::from_secs(540);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    program: PathBuf,
    workspace: PathBuf,
    profile: PathBuf,
    models: Vec<String>,
    modes: Vec<String>,
    #[serde(default)]
    commands: Vec<String>,
}

impl Profile {
    fn load(path: &Path) -> Result<Self> {
        if geteuid().is_root() {
            return Err(NetworkError::Configuration(
                "OpenCode adapter must run as an unprivileged user",
            ));
        }
        let mut profile: Self = config::load(path)?;
        let invalid = || {
            NetworkError::Configuration("invalid OpenCode workspace, executable or private profile")
        };
        if !profile.workspace.is_absolute()
            || !profile.program.is_absolute()
            || !profile.profile.is_absolute()
        {
            return Err(invalid());
        }
        profile.workspace = profile.workspace.canonicalize().map_err(|_| invalid())?;
        profile.program = profile.program.canonicalize().map_err(|_| invalid())?;
        profile.profile = profile.profile.canonicalize().map_err(|_| invalid())?;
        let native = fs::metadata(&profile.program).map_err(|_| invalid())?;
        let home = fs::metadata(&profile.profile).map_err(|_| invalid())?;
        if !profile.workspace.is_dir()
            || profile.workspace.parent().is_none()
            || profile.workspace.to_str().is_none()
            || !native.is_file()
            || native.mode() & 0o111 == 0
            || native.mode() & 0o6000 != 0
            || !home.is_dir()
            || home.uid() != geteuid().as_raw()
            || home.mode() & 0o7777 != 0o700
            || profile.program.starts_with(&profile.workspace)
            || profile.profile.starts_with(&profile.workspace)
            || profile.workspace.starts_with(&profile.profile)
            || path
                .canonicalize()
                .map_err(|_| invalid())?
                .starts_with(&profile.workspace)
        {
            return Err(invalid());
        }
        let native_config = config::bytes(
            &profile.profile.join("opencode.json"),
            256 * 1024,
            true,
            Some(&profile.workspace),
        )?;
        let native_config: Value = serde_json::from_slice(&native_config)
            .map_err(|_| NetworkError::Configuration("invalid private OpenCode JSON profile"))?;
        if !native_config.is_object()
            || !valid_list(&profile.models, |model| split_model(model).is_some())
            || !valid_list(&profile.modes, valid_component)
            || (!profile.commands.is_empty()
                && !valid_list(&profile.commands, |name| {
                    let command = &native_config["command"][name];
                    native_command(name)
                        && command["template"]
                            .as_str()
                            .is_some_and(|template| !template.trim().is_empty())
                        && command["model"].is_null()
                        && command["agent"].is_null()
                        && command["subtask"] != true
                }))
        {
            return Err(NetworkError::Configuration(
                "invalid OpenCode model, mode or command allowlist",
            ));
        }
        Ok(profile)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", &self.profile)
            .env("XDG_CONFIG_HOME", self.profile.join("config"))
            .env("XDG_CACHE_HOME", self.profile.join("cache"))
            .env("XDG_DATA_HOME", self.profile.join("data"))
            .env("XDG_STATE_HOME", self.profile.join("state"))
            .env("OPENCODE_CONFIG", self.profile.join("opencode.json"))
            .env("OPENCODE_DB", ":memory:")
            .env("OPENCODE_CONFIG_PROJECT_DISABLE", "true")
            .env("OPENCODE_DISABLE_PROJECT_CONFIG", "true")
            .env("OPENCODE_DISABLE_DEFAULT_PLUGINS", "true")
            .env("OPENCODE_DISABLE_EXTERNAL_SKILLS", "true")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "true")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "true")
            .env("OPENCODE_DISABLE_SHARE", "true")
            .env("OPENCODE_DISABLE_LSP_DOWNLOAD", "true")
            .current_dir(&self.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }
}

fn valid_list(values: &[String], valid: impl Fn(&str) -> bool) -> bool {
    (1..=32).contains(&values.len())
        && values.iter().all(|value| valid(value))
        && values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

pub(super) fn valid_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':' | b'/')
        })
}

fn valid_component(value: &str) -> bool {
    valid_label(value) && !value.contains(['/', ':']) && value != "." && value != ".."
}

fn split_model(value: &str) -> Option<(&str, &str)> {
    let (provider, model) = value.split_once('/')?;
    (valid_component(provider) && valid_label(model) && value.len() <= 160)
        .then_some((provider, model))
}

fn native_command(name: &str) -> bool {
    commands::native_name(name)
        && !matches!(name, "compact" | "init" | "review" | "goal" | "automation")
}

fn native_id<'a>(value: &'a Value, prefix: &str) -> Option<&'a str> {
    value.as_str().filter(|id| {
        id.len() > prefix.len()
            && id.len() <= 160
            && id.starts_with(prefix)
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

struct Native {
    child: Child,
    lease: ChildStdin,
    output: tokio::task::JoinHandle<()>,
    api: Api,
}

impl Native {
    async fn start(profile: &Profile) -> Result<Self> {
        let version = profile.command().arg("--version").spawn()?;
        let mut version = version;
        let mut version_stdout = wire::incoming(version.stdout.take().ok_or(NetworkError::Closed)?);
        let version_ok = timeout(STARTUP, async {
            let line = version_stdout.next().await.ok_or(NetworkError::Closed)??;
            let expected = format!("opencode v{VERSION}");
            if line.trim() != expected || !version.wait().await?.success() {
                return Err(NetworkError::Configuration(
                    "unsupported native OpenCode version",
                ));
            }
            Ok(())
        })
        .await
        .map_err(|_| NetworkError::Timeout)?;
        version_ok?;

        let password = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut child = profile
            .command()
            .args(["serve", "--stdio", "--hostname", "127.0.0.1", "--port", "0"])
            .env("OPENCODE_PASSWORD", &password)
            .spawn()?;
        let lease = child.stdin.take().ok_or(NetworkError::Closed)?;
        let stdout = child.stdout.take().ok_or(NetworkError::Closed)?;
        let mut reader = BufReader::new(stdout);
        let api = timeout(STARTUP, async {
            use tokio::io::{AsyncBufReadExt, AsyncReadExt};
            let mut line = Vec::new();
            let count = (&mut reader)
                .take(8193)
                .read_until(b'\n', &mut line)
                .await?;
            if count > 8192 || line.last() != Some(&b'\n') {
                return Err(NetworkError::Protocol);
            }
            let ready: Value = serde_json::from_slice(&line).map_err(|_| NetworkError::Protocol)?;
            let url = ready["url"].as_str().ok_or(NetworkError::Protocol)?;
            let api = Api::new(url, &password)?;
            api.verify().await?;
            Ok(api)
        })
        .await;
        let api = match api.map_err(|_| NetworkError::Timeout).and_then(|api| api) {
            Ok(api) => api,
            Err(error) => {
                drop(lease);
                let _ = child.kill().await;
                return Err(error);
            }
        };
        let output = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
        });
        Ok(Self {
            child,
            lease,
            output,
            api,
        })
    }

    async fn finish(mut self) -> Result<()> {
        drop(self.lease);
        let stopped = timeout(NATIVE_CLEANUP, self.child.wait()).await;
        self.output.abort();
        match stopped {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(_) => Err(NetworkError::ChildCleanup),
            Err(_) => {
                self.child
                    .kill()
                    .await
                    .map_err(|_| NetworkError::ChildCleanup)?;
                Err(NetworkError::ChildCleanup)
            }
        }
    }
}

struct Session {
    id: String,
    mode: String,
    model: String,
    modes: Vec<Value>,
    models: Vec<Value>,
    commands: Vec<Value>,
}

impl Session {
    async fn open(api: &Api, profile: &Profile) -> Result<Self> {
        let mode = &profile.modes[0];
        let model = &profile.models[0];
        let created = api.post("/api/session", Some(json!({
            "location": {"directory": profile.workspace}, "agent": mode, "model": model_value(model)
        }))).await?;
        let id = native_id(&created["data"]["id"], "ses_").ok_or(NetworkError::Protocol)?;
        let mut session = Self {
            id: id.into(),
            mode: mode.clone(),
            model: model.clone(),
            modes: Vec::new(),
            models: Vec::new(),
            commands: Vec::new(),
        };
        session.verify(api, profile).await?;
        // OpenCode can report an empty catalog just after creating a project.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            session.refresh(api, profile).await?;
            if session.models.iter().any(|row| row["value"] == *model)
                && session.modes.iter().any(|row| row["id"] == *mode)
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(NetworkError::Protocol);
            }
            sleep(Duration::from_millis(75)).await;
        }
        Ok(session)
    }

    async fn refresh(&mut self, api: &Api, profile: &Profile) -> Result<()> {
        let path = |name: &str| {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.append_pair(
                "location[directory]",
                profile.workspace.to_str().expect("validated workspace"),
            );
            format!("/api/{name}?{}", query.finish())
        };
        let agent_path = path("agent");
        let model_path = path("model");
        let command_path = path("command");
        let (modes, models, catalog) = tokio::try_join!(
            api.get(&agent_path),
            api.get(&model_path),
            api.get(&command_path)
        )?;
        self.modes = approved_choices(&modes, &profile.modes, |row| {
            let id = row["id"].as_str()?;
            (row["hidden"] == false && row["mode"] == "primary").then(|| {
                (
                    id.to_owned(),
                    json!({"id":id,"name":label(&row["name"], id),
                                     "description":label(&row["description"], id)}),
                )
            })
        })?;
        self.models = approved_choices(&models, &profile.models, |row| {
            let identifier = format!("{}/{}", row["providerID"].as_str()?, row["id"].as_str()?);
            (row["enabled"] == true).then(|| {
                (
                    identifier.clone(),
                    json!({"value":identifier,"name":label(&row["name"], &identifier)}),
                )
            })
        })?;
        self.commands = approved_choices(&catalog, &profile.commands, |row| {
            let name = row["name"].as_str()?;
            native_command(name).then(|| {
                (
                    name.to_owned(),
                    json!({"name":name,"description":label(&row["description"],name)}),
                )
            })
        })?;
        Ok(())
    }

    fn path(&self, suffix: &str) -> String {
        format!("/api/session/{}{suffix}", self.id)
    }

    async fn info(&self, api: &Api, profile: &Profile) -> Result<Value> {
        let result = api.get(&self.path("")).await?;
        let info = &result["data"];
        if info["id"] != self.id
            || info["location"]["directory"].as_str() != profile.workspace.to_str()
        {
            return Err(NetworkError::Protocol);
        }
        Ok(info.clone())
    }

    async fn verify(&self, api: &Api, profile: &Profile) -> Result<Value> {
        let info = self.info(api, profile).await?;
        if info["agent"] != self.mode || info["model"] != model_value(&self.model) {
            return Err(NetworkError::Protocol);
        }
        Ok(info)
    }

    fn config_options(&self) -> Value {
        json!([{"id":"model","name":"Model","category":"model","type":"select",
                "currentValue":self.model,"options":self.models}])
    }

    fn opened(&self) -> Value {
        json!({"sessionId":self.id,
               "modes":{"currentModeId":self.mode,"availableModes":self.modes},
               "configOptions":self.config_options()})
    }

    async fn change(
        &mut self,
        api: &Api,
        profile: &Profile,
        choice: &str,
        model: bool,
    ) -> Result<Change> {
        self.verify(api, profile).await?;
        self.refresh(api, profile).await?;
        let available = if model {
            self.models.iter().any(|row| row["value"] == choice)
        } else {
            self.modes.iter().any(|row| row["id"] == choice)
        };
        if !available {
            return Ok(Change::Unavailable);
        }
        if model {
            api.post(
                &self.path("/model"),
                Some(json!({"model":model_value(choice)})),
            )
            .await?;
            self.model = choice.into();
        } else {
            api.post(&self.path("/agent"), Some(json!({"agent":choice})))
                .await?;
            self.mode = choice.into();
        }
        self.verify(api, profile).await?;
        self.refresh(api, profile).await?;
        Ok(Change::Confirmed)
    }
}

enum Change {
    Unavailable,
    Confirmed,
}

fn label<'a>(value: &'a Value, fallback: &'a str) -> &'a str {
    value
        .as_str()
        .filter(|label| {
            !label.is_empty() && label.len() <= 512 && !label.chars().any(char::is_control)
        })
        .unwrap_or(fallback)
}

fn approved_choices(
    snapshot: &Value,
    allowed: &[String],
    row: impl Fn(&Value) -> Option<(String, Value)>,
) -> Result<Vec<Value>> {
    let mut offered = BTreeMap::new();
    let items = snapshot["data"].as_array().ok_or(NetworkError::Protocol)?;
    for (name, value) in items
        .iter()
        .filter_map(row)
        .filter(|(name, _)| allowed.contains(name))
    {
        match offered.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(Some(value));
            }
            Entry::Occupied(mut entry) => {
                entry.insert(None);
            }
        }
    }
    Ok(allowed
        .iter()
        .filter_map(|name| offered.remove(name).flatten())
        .collect())
}

fn model_value(identifier: &str) -> Value {
    let (provider, model) = split_model(identifier).expect("validated model choice");
    json!({"providerID":provider,"id":model,"variant":"default"})
}

/// Serve ACP v1 on stdio using an owned, private OpenCode REST server.
pub async fn bridge(path: &Path) -> Result<()> {
    let profile = Profile::load(path)?;
    let mut input = wire::incoming(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut initialized = false;
    let mut native = None;
    let result = drive(
        &profile,
        &mut input,
        &mut output,
        &mut initialized,
        &mut native,
    )
    .await;
    if let Some(native) = native {
        return result.and(native.finish().await);
    }
    result
}

async fn drive(
    profile: &Profile,
    input: &mut futures::stream::BoxStream<'static, std::io::Result<String>>,
    output: &mut (impl AsyncWrite + Unpin),
    initialized: &mut bool,
    native: &mut Option<Native>,
) -> Result<()> {
    let mut session: Option<Session> = None;
    while let Some(line) = input.next().await {
        let request = rpc(&line?)?;
        // Responses can settle a permission only while its turn owns the
        // callback. A response arriving while idle has no request to answer.
        let Some(method) = request.get("method") else {
            continue;
        };
        let id = &request["id"];
        if id.is_null() {
            continue;
        }
        let method = method.as_str().unwrap_or("");
        let params = &request["params"];
        if method == "initialize" && !*initialized && params["protocolVersion"] == 1 {
            send(
                output,
                json!({"jsonrpc":"2.0","id":id,"result":{
                    "protocolVersion":1,"agentCapabilities":{"loadSession":false},
                    "agentInfo":{"name":"soulsteads-opencode","version":env!("CARGO_PKG_VERSION")},
                }}),
            )
            .await?;
            *initialized = true;
            continue;
        }
        if !*initialized {
            reject(output, id, "Initialize OpenCode ACP first").await?;
            continue;
        }
        if method == "session/new" && session.is_none() {
            if params["cwd"].as_str() != profile.workspace.to_str()
                || ["mcpServers", "additionalDirectories"].iter().any(|field| {
                    params
                        .get(field)
                        .is_some_and(|value| value.as_array().is_none_or(|rows| !rows.is_empty()))
                })
                || params.get("systemPrompt").is_some()
            {
                reject(
                    output,
                    id,
                    "OpenCode workspace or capabilities are outside the profile",
                )
                .await?;
                continue;
            }
            if native.is_none() {
                *native = Some(Native::start(profile).await?);
            }
            let api = &native.as_ref().expect("started OpenCode").api;
            let opened = Session::open(api, profile).await?;
            result(output, id, opened.opened()).await?;
            catalogue(output, &opened).await?;
            session = Some(opened);
            continue;
        }
        let Some(session) = session
            .as_mut()
            .filter(|session| params["sessionId"] == session.id)
        else {
            reject(output, id, "OpenCode session or method is unavailable").await?;
            continue;
        };
        let api = &native.as_ref().expect("session requires OpenCode").api;
        match method {
            "session/prompt" => {
                let admission = admission(&params["prompt"]);
                let Ok(admission) = admission else {
                    reject(
                        output,
                        id,
                        "OpenCode accepts text and advertised no-argument native commands",
                    )
                    .await?;
                    continue;
                };
                if let Admission::Command(name) = &admission {
                    session.refresh(api, profile).await?;
                    catalogue(output, session).await?;
                    if !session.commands.iter().any(|row| row["name"] == *name) {
                        reject(output, id, "Native OpenCode command is unavailable").await?;
                        continue;
                    }
                }
                let turn = Turn::start(api, profile, session, id.clone(), admission).await?;
                if !turn.run(api, profile, session, input, output).await? {
                    return Ok(());
                }
            }
            "session/set_config_option" | "session/set_mode" => {
                let model = method == "session/set_config_option";
                let choice = if model && params["configId"] == "model" {
                    params["value"].as_str()
                } else if !model {
                    params["modeId"].as_str()
                } else {
                    None
                };
                let Some(choice) = choice else {
                    reject(output, id, "OpenCode selection is unavailable").await?;
                    continue;
                };
                match session.change(api, profile, choice, model).await? {
                    Change::Unavailable => {
                        reject(output, id, "OpenCode selection is unavailable").await?
                    }
                    Change::Confirmed => {
                        if !model {
                            update(
                                output,
                                session,
                                json!({"sessionUpdate":"current_mode_update",
                                "currentModeId":session.mode}),
                            )
                            .await?;
                        }
                        catalogue(output, session).await?;
                        let value = if model {
                            json!({"configOptions":session.config_options()})
                        } else {
                            json!({})
                        };
                        result(output, id, value).await?;
                    }
                }
            }
            _ => reject(output, id, "OpenCode session method is unavailable").await?,
        }
    }
    Ok(())
}

fn admission(prompt: &Value) -> Result<Admission> {
    let blocks = prompt
        .as_array()
        .filter(|blocks| !blocks.is_empty())
        .ok_or(NetworkError::Protocol)?;
    if !blocks
        .iter()
        .all(|block| block["type"] == "text" && block["text"].is_string())
    {
        return Err(NetworkError::Protocol);
    }
    let blocks: Vec<super::json::Value> = blocks.iter().cloned().map(Into::into).collect();
    match commands::input(&blocks) {
        commands::Input::Command { name, argument }
            if argument.is_empty() && native_command(name) =>
        {
            Ok(Admission::Command(name.into()))
        }
        commands::Input::Ordinary => {
            let text = blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if text.trim().is_empty() || text.len() > 256 * 1024 {
                return Err(NetworkError::Protocol);
            }
            Ok(Admission::Prompt(text))
        }
        _ => Err(NetworkError::Protocol),
    }
}

fn rpc(line: &str) -> Result<Value> {
    // Use the shared parser to reject duplicate keys before projecting the
    // typed fields understood by this adapter.
    super::json::parse(line).map_err(|_| NetworkError::Protocol)?;
    let value: Value = serde_json::from_str(line).map_err(|_| NetworkError::Protocol)?;
    if value["jsonrpc"] != "2.0"
        || value.get("id").is_some_and(|id| {
            id.as_i64().is_none() && !id.as_str().is_some_and(|id| id.len() <= 256)
        })
    {
        return Err(NetworkError::Protocol);
    }
    Ok(value)
}

async fn send(output: &mut (impl AsyncWrite + Unpin), value: Value) -> Result<()> {
    timeout(
        super::WRITE_TIMEOUT,
        wire::write(output, &value.to_string()),
    )
    .await
    .map_err(|_| NetworkError::Timeout)?
    .map_err(Into::into)
}

async fn result(output: &mut (impl AsyncWrite + Unpin), id: &Value, result: Value) -> Result<()> {
    send(output, json!({"jsonrpc":"2.0","id":id,"result":result})).await
}

async fn reject(
    output: &mut (impl AsyncWrite + Unpin),
    id: &Value,
    message: &'static str,
) -> Result<()> {
    send(
        output,
        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":message}}),
    )
    .await
}

async fn update(
    output: &mut (impl AsyncWrite + Unpin),
    session: &Session,
    update: Value,
) -> Result<()> {
    send(
        output,
        json!({"jsonrpc":"2.0","method":"session/update",
                       "params":{"sessionId":session.id,"update":update}}),
    )
    .await
}

async fn catalogue(output: &mut (impl AsyncWrite + Unpin), session: &Session) -> Result<()> {
    update(
        output,
        session,
        json!({"sessionUpdate":"available_commands_update","availableCommands":session.commands}),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_stdio_discards_replies_and_still_answers_requests() {
        let profile = Profile {
            program: PathBuf::new(),
            workspace: PathBuf::from("/workspace"),
            profile: PathBuf::new(),
            models: Vec::new(),
            modes: Vec::new(),
            commands: Vec::new(),
        };
        let frames = [
            json!({"jsonrpc":"2.0","id":"late",
                   "result":{"outcome":{"outcome":"cancelled"}}}),
            json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                   "params":{"protocolVersion":1}}),
            json!({"jsonrpc":"2.0","id":"late",
                   "error":{"code":-32603,"message":"Client ended its callback"}}),
            json!({"jsonrpc":"2.0","id":1,"result":null}),
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"unused"}}),
            json!({"jsonrpc":"2.0","id":"late","method":"session/load",
                   "params":{"sessionId":"unused"}}),
        ];
        let mut input = futures::stream::iter(frames.map(|frame| Ok(frame.to_string()))).boxed();
        let mut output = Vec::new();
        let mut initialized = false;
        let mut native = None;
        drive(
            &profile,
            &mut input,
            &mut output,
            &mut initialized,
            &mut native,
        )
        .await
        .unwrap();
        let output: Vec<Value> = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(output.len(), 2, "{output:?}");
        assert_eq!(output[0]["id"], 1);
        assert_eq!(output[0]["result"]["protocolVersion"], 1);
        assert_eq!(output[1]["id"], "late");
        assert_eq!(output[1]["error"]["code"], -32602);
        assert!(native.is_none());
    }
}
