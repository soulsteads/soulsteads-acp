//! The process boundary admits only ACP v1 traffic for its own session.
use super::commands::{self, Catalog};
use super::json::{Value, parse};
use serde_json::json;

// Generated fields are ordinary typed JSON. Retained wire values are
// inserted separately so they do not pass through the SDK's JSON codec.
macro_rules! wire {
    ($($contents:tt)*) => { Value::from(json!($($contents)*)) };
}
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;
use tokio::time::Instant;

use super::{NetworkError, Result, WorkspaceAlias, config::Controls};

pub(super) const MAX_IDS: usize = 8192;
const MAX_PENDING: usize = 64;
pub(super) const MAX_APPROVALS: usize = 32;
const EARLY_UPDATE_BYTES: usize = 512 * 1024;
const EARLY_UPDATE_COUNT: usize = 32;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(600);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Id {
    Integer(i64),
    String(String),
}

pub(super) fn id(value: &Value) -> Option<Id> {
    match value {
        Value::Number(n) if n != "-0" => n.parse().ok().map(Id::Integer),
        Value::String(s) if s.len() <= 256 => Some(Id::String(s.clone())),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Initialize,
    New,
    Prompt,
    Mode,
    ConfigOption,
    ModeCommand,
    ModelCommand,
}

struct Pending {
    kind: Kind,
    deadline: Instant,
    mode: Option<(String, u64)>,
}

struct Approval {
    id: Value,
    options: HashSet<String>,
    deadline: Instant,
}

pub(super) enum Route {
    Client(Value),
    Child(Value),
    Ignore,
    Control {
        child: Option<Value>,
        update: Option<Value>,
        reply: Value,
    },
}

impl Route {
    pub(super) fn split(self) -> (Option<Value>, impl Iterator<Item = Value>) {
        let (child, update, reply) = match self {
            Self::Child(child) => (Some(child), None, None),
            Self::Client(reply) => (None, None, Some(reply)),
            Self::Ignore => (None, None, None),
            Self::Control {
                child,
                update,
                reply,
            } => (child, update, Some(reply)),
        };
        (child, update.into_iter().chain(reply))
    }
}

#[derive(Default)]
pub(super) struct Session {
    initialized: bool,
    image: bool,
    pending: HashMap<Id, Pending>,
    seen: HashSet<Id>,
    approval_ids: HashSet<Id>,
    approvals: HashMap<Id, Approval>,
    session: Option<String>,
    controls: SessionControls,
    catalog: Option<Catalog>,
    published_catalog: Option<Value>,
    last_turn: Option<String>,
    cancelled: bool,
    early_bytes: usize,
    early: Vec<Value>,
}

#[derive(Default)]
struct SessionControls {
    modes: HashSet<String>,
    mode_active: bool,
    settings: HashMap<String, HashSet<String>>,
    mode: Option<String>,
    mode_generation: u64,
    model: Option<(String, String)>,
}

enum Command {
    Prompt,
    Native(String),
    Set {
        method: &'static str,
        params: Value,
        kind: Kind,
    },
    Local(Route),
}

pub(super) fn error(id: &Value, code: i32, message: &'static str) -> Value {
    let mut error = wire!({"jsonrpc":"2.0","error":{"code":code,"message":message}});
    error["id"] = id.clone();
    error
}

fn cancelled(id: &Value) -> Value {
    permission(id, wire!({"outcome":"cancelled"}))
}

fn permission(id: &Value, outcome: Value) -> Value {
    let mut reply = wire!({"jsonrpc":"2.0"});
    reply["id"] = id.clone();
    reply["result"]["outcome"] = outcome;
    reply
}

fn object(value: &Value) -> bool {
    value.is_object() && value["jsonrpc"] == "2.0"
}

fn empty(value: Option<&Value>) -> bool {
    value.is_none_or(|items| items.as_array().is_some_and(Vec::is_empty))
}

impl Session {
    pub(super) fn new(normalized_commands: bool) -> Self {
        Self {
            catalog: normalized_commands.then(Catalog::default),
            ..Self::default()
        }
    }

    pub(super) fn client(&mut self, input: &str, workspace: &Path) -> Result<Route> {
        match parse(input) {
            Ok(value) => self.client_value(value, workspace),
            Err(_) => Ok(Route::Client(error(&Value::Null, -32700, "Parse error"))),
        }
    }

    pub(super) fn client_value(&mut self, mut value: Value, workspace: &Path) -> Result<Route> {
        let invalid = || Route::Client(error(&Value::Null, -32600, "Invalid Request"));
        if !object(&value) || value.get("id").is_some_and(|raw| id(raw).is_none()) {
            return Ok(invalid());
        }
        let request_id = id(&value["id"]);
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            if value.get("method").is_some()
                || value.get("error").is_some() == value.get("result").is_some()
                || request_id.is_none()
            {
                return Ok(invalid());
            }
            return Ok(self.approval(value, request_id.expect("checked response ID")));
        };
        if value.get("error").is_some() || value.get("result").is_some() {
            return Ok(invalid());
        }
        if let Some(id) = &request_id {
            if self.seen.len() >= MAX_IDS || self.pending.len() >= MAX_PENDING {
                return Err(NetworkError::Protocol);
            }
            if !self.seen.insert(id.clone()) {
                return Ok(invalid());
            }
        }
        let prompt_active = self.pending(Kind::Prompt);
        let control_active = self.pending.values().any(|pending| {
            matches!(
                pending.kind,
                Kind::Mode | Kind::ConfigOption | Kind::ModeCommand | Kind::ModelCommand
            )
        });
        if method == "session/cancel" && request_id.is_none() {
            if prompt_active && !self.cancelled && self.matches_session(&value) {
                self.cancelled = true;
                return Ok(Route::Child(wire!({
                    "jsonrpc":"2.0","method":"session/cancel",
                    "params":{"sessionId": self.session}
                })));
            }
            return Ok(Route::Ignore);
        }
        let Some(request_id) = request_id else {
            return Ok(Route::Ignore);
        };
        let reject = |code, message| Ok(Route::Client(error(&value["id"], code, message)));
        let kind = match method {
            "initialize" if !self.initialized && self.pending.is_empty() => {
                if value["params"]["protocolVersion"] != 1 {
                    return reject(-32602, "Only ACP protocol version 1 is available");
                }
                value["params"] = wire!({
                    "protocolVersion":1,
                    "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}
                });
                Kind::Initialize
            }
            _ if !self.initialized => return reject(-32600, "Initialize the connection first"),
            "session/new" if self.session.is_none() && !self.pending(Kind::New) => {
                let params = &value["params"];
                if params["cwd"].as_str() != workspace.to_str()
                    || !empty(params.get("mcpServers"))
                    || !empty(params.get("additionalDirectories"))
                    || params.get("systemPrompt").is_some()
                {
                    return reject(
                        -32602,
                        "Session workspace or capabilities are outside the profile",
                    );
                }
                value["params"] = wire!({"cwd":workspace,"mcpServers":[]});
                Kind::New
            }
            "session/prompt" if self.matches_session(&value) => {
                let Some(content) = value["params"]["prompt"].as_array() else {
                    return reject(-32602, "Prompt content must be an array");
                };
                if content.is_empty()
                    || !content.iter().all(|block| safe_content(block, self.image))
                {
                    return reject(
                        -32602,
                        "Prompt content was not negotiated for this connection",
                    );
                }
                let command = match self.catalog {
                    Some(_) => match commands::input(content) {
                        commands::Input::Ordinary => Command::Prompt,
                        commands::Input::Invalid => {
                            return reject(
                                -32602,
                                "Use one text block and one line for a slash command",
                            );
                        }
                        commands::Input::Command { name, argument } => self.command(
                            name,
                            argument,
                            &value["id"],
                            prompt_active,
                            control_active,
                        ),
                    },
                    None => Command::Prompt,
                };
                match command {
                    Command::Local(route) => return Ok(route),
                    Command::Set {
                        method,
                        params,
                        kind,
                    } => {
                        value["method"] = wire!(method);
                        value["params"] = params;
                        self.track(request_id, kind, &value);
                        return Ok(Route::Child(value));
                    }
                    Command::Prompt if prompt_active || control_active => {
                        return reject(-32602, "Session operation unavailable");
                    }
                    Command::Native(name) => {
                        value["params"] = wire!({"sessionId":self.session,"prompt":[
                            {"type":"text","text":format!("/{name}")}
                        ]});
                        self.cancelled = false;
                        self.track(request_id, Kind::Prompt, &value);
                        return Ok(Route::Child(value));
                    }
                    Command::Prompt => {}
                }
                let content = content.clone();
                value["params"] = wire!({"sessionId":self.session});
                value["params"]["prompt"] = Value::Array(content);
                self.cancelled = false;
                Kind::Prompt
            }
            "session/set_mode" | "session/set_config_option"
                if self.matches_session(&value) && !prompt_active && !control_active =>
            {
                let params = &value["params"];
                if method == "session/set_mode" {
                    let Some(mode) = option_id(&params["modeId"]).filter(|mode| {
                        self.controls.mode_active && self.controls.modes.contains(*mode)
                    }) else {
                        return reject(-32602, "Session mode is outside the profile");
                    };
                    value["params"] = wire!({"sessionId":self.session,"modeId":mode});
                    Kind::Mode
                } else {
                    let Some(config) = option_id(&params["configId"]) else {
                        return reject(-32602, "Invalid session configuration");
                    };
                    let Some(choice) = option_id(&params["value"]).filter(|choice| {
                        self.controls
                            .settings
                            .get(config)
                            .is_some_and(|values| values.contains(*choice))
                    }) else {
                        return reject(-32602, "Session configuration is outside the profile");
                    };
                    if params
                        .get("type")
                        .is_some_and(|kind| kind.as_str() != Some("select"))
                    {
                        return reject(-32602, "Session configuration requires a select value");
                    }
                    value["params"] =
                        wire!({"sessionId":self.session,"configId":config,"value":choice});
                    Kind::ConfigOption
                }
            }
            "session/new" | "session/prompt" | "session/set_mode" | "session/set_config_option" => {
                return reject(-32602, "Session operation unavailable");
            }
            _ => return reject(-32601, "Method unavailable for this profile"),
        };
        self.track(request_id, kind, &value);
        Ok(Route::Child(value))
    }

    fn track(&mut self, request_id: Id, kind: Kind, value: &Value) {
        let timeout = if kind == Kind::Prompt {
            PROMPT_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        };
        self.pending.insert(
            request_id,
            Pending {
                kind,
                deadline: Instant::now() + timeout,
                mode: value["params"]["modeId"]
                    .as_str()
                    .filter(|_| matches!(kind, Kind::Mode | Kind::ModeCommand))
                    .map(|mode| (mode.to_owned(), self.controls.mode_generation)),
            },
        );
    }

    fn command(
        &mut self,
        name: &str,
        argument: &str,
        id: &Value,
        prompt_active: bool,
        control_active: bool,
    ) -> Command {
        let rejected = |message| Command::Local(Route::Client(error(id, -32602, message)));
        let busy = prompt_active || control_active;
        let catalog = self
            .catalog
            .as_ref()
            .expect("normalized command is enabled");
        let entries = catalog.entries(self.controls.model.is_some(), self.controls.mode_active);
        if !entries.contains_key(name) {
            return rejected("Slash command unavailable in this session");
        }
        if !argument.is_empty() && !matches!(name, "model" | "mode") {
            return rejected("This slash command does not accept arguments");
        }
        let text = match name {
            "help" => entries
                .into_iter()
                .map(|(name, description)| format!("/{name} — {description}"))
                .collect::<Vec<_>>()
                .join("\n"),
            "status" => {
                let activity = if prompt_active && self.cancelled {
                    "Cancellation requested"
                } else if prompt_active {
                    "Native turn in progress"
                } else if control_active {
                    "Native control request in progress"
                } else {
                    "No ACP work is in progress"
                };
                match &self.last_turn {
                    Some(last) => format!("{activity}. Last native turn: {last}."),
                    None => format!("{activity}. No native turn result has been observed."),
                }
            }
            "cancel" => {
                let child = if prompt_active && !self.cancelled {
                    self.cancelled = true;
                    Some(self.cancellation())
                } else {
                    None
                };
                let text = if prompt_active {
                    "Cancellation requested; wait for the native turn result."
                } else {
                    "No active native turn to cancel."
                };
                return Command::Local(self.local_result(id, text, !busy, child));
            }
            "model" => {
                let (config_id, current) = self.controls.model.as_ref().expect("model is visible");
                let offered = &self.controls.settings[config_id];
                if argument.is_empty() {
                    format!("Current model: {current}. Available: {}.", list(offered))
                } else if !busy && offered.contains(argument) {
                    return Command::Set {
                        method: "session/set_config_option",
                        params: wire!({"sessionId":self.session,"configId":config_id,"value":argument}),
                        kind: Kind::ModelCommand,
                    };
                } else {
                    return rejected("Model selection is unavailable, not offered, or busy");
                }
            }
            "mode" => {
                let mode = self.controls.mode.as_deref().expect("mode is visible");
                if argument.is_empty() {
                    format!(
                        "Current mode: {mode}. Available: {}.",
                        list(&self.controls.modes)
                    )
                } else if !busy && self.controls.modes.contains(argument) {
                    return Command::Set {
                        method: "session/set_mode",
                        params: wire!({"sessionId":self.session,"modeId":argument}),
                        kind: Kind::ModeCommand,
                    };
                } else {
                    return rejected("Mode selection is unavailable, not offered, or busy");
                }
            }
            _ if catalog.native_offered(name) && !busy => return Command::Native(name.to_owned()),
            _ => return rejected("Native slash command is unavailable while busy"),
        };
        Command::Local(self.local_result(id, &text, !busy, None))
    }

    fn local_result(&self, id: &Value, text: &str, stream: bool, child: Option<Value>) -> Route {
        let update = stream.then(|| {
            self.command_update(wire!({
                "sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":text}
            }))
        });
        let mut reply = wire!({
            "jsonrpc":"2.0",
            "result":{"stopReason":"end_turn","_meta":{"soulsteads-acp/control":{"message":text}}}
        });
        reply["id"] = id.clone();
        Route::Control {
            child,
            update,
            reply,
        }
    }

    fn command_update(&self, update: Value) -> Value {
        let mut notification =
            wire!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":self.session}});
        notification["params"]["update"] = update;
        notification
    }

    fn cancellation(&self) -> Value {
        wire!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.session}})
    }

    fn catalog_update(&mut self) -> Option<Route> {
        self.session.as_ref()?;
        let entries = self
            .catalog
            .as_ref()?
            .entries(self.controls.model.is_some(), self.controls.mode_active);
        let available = wire!(
            entries
                .iter()
                .map(|(name, description)| json!({"name":name,"description":description}))
                .collect::<Vec<_>>()
        );
        if self.published_catalog.as_ref() == Some(&available) {
            return None;
        }
        self.published_catalog = Some(available.clone());
        let mut update = wire!({"sessionUpdate":"available_commands_update"});
        update["availableCommands"] = available;
        Some(Route::Client(self.command_update(update)))
    }

    pub(super) fn child(
        &mut self,
        input: &str,
        allow_approval: bool,
        controls: &Controls,
    ) -> Result<Vec<Route>> {
        let mut value = parse(input).map_err(|_| NetworkError::Protocol)?;
        if !object(&value) {
            return Err(NetworkError::Protocol);
        }
        if let Some(method) = value.get("method") {
            let Some(method) = method.as_str() else {
                return Err(NetworkError::Protocol);
            };
            if value.get("result").is_some() || value.get("error").is_some() {
                return Err(NetworkError::Protocol);
            }
            if let Some(raw_id) = value.get("id") {
                return Ok(vec![self.child_request(
                    method,
                    raw_id,
                    &value,
                    allow_approval,
                )?]);
            }
            if method != "session/update" {
                return Ok(Vec::new());
            }
            if !value
                .pointer("/params/update")
                .is_some_and(Value::is_object)
            {
                return Err(NetworkError::Protocol);
            }
            if self.matches_session(&value) {
                return Ok(self.accept_update(value, controls));
            }
            if self.session.is_none() && self.pending(Kind::New) {
                if self.early.len() >= EARLY_UPDATE_COUNT {
                    return Err(NetworkError::Protocol);
                }
                self.early_bytes += input.len();
                if self.early_bytes > EARLY_UPDATE_BYTES {
                    return Err(NetworkError::Protocol);
                }
                self.early.push(value);
            }
            return Ok(Vec::new());
        }
        if value.get("result").is_some() == value.get("error").is_some() {
            return Err(NetworkError::Protocol);
        }
        let key = id(&value["id"]).ok_or(NetworkError::Protocol)?;
        let Some(Pending { kind, mode, .. }) = self.pending.remove(&key) else {
            return Err(NetworkError::Protocol);
        };
        let mut mapped_success = false;
        match kind {
            Kind::Initialize if value.get("result").is_some() => {
                if value["result"]["protocolVersion"] != 1 {
                    return Err(NetworkError::Protocol);
                }
                let result = value["result"]
                    .as_object_mut()
                    .ok_or(NetworkError::Protocol)?;
                result.insert("authMethods".into(), wire!([]));
                let capabilities = result.get("agentCapabilities");
                self.image = capabilities
                    .and_then(|caps| caps.pointer("/promptCapabilities/image"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                result.insert(
                    "agentCapabilities".into(),
                    wire!({
                        "loadSession":false,
                        "mcpCapabilities":{"http":false,"sse":false},
                        "promptCapabilities":{
                            "image":self.image,
                            "audio":false,"embeddedContext":false
                        }
                    }),
                );
                if let Some(meta) = result.get_mut("_meta").and_then(Value::as_object_mut) {
                    meta.remove("connectionId");
                }
                self.initialized = true;
            }
            Kind::New => {
                let mut early = std::mem::take(&mut self.early);
                self.early_bytes = 0;
                if value.get("result").is_none() {
                    return Ok(vec![Route::Client(value)]);
                }
                self.session = Some(
                    option_id(&value["result"]["sessionId"])
                        .ok_or(NetworkError::Protocol)?
                        .to_owned(),
                );
                let has_settings = value["result"].get("configOptions").is_some();
                let has_modes = value["result"].get("modes").is_some();
                self.controls.project_modes(&mut value["result"], controls);
                self.controls
                    .project_settings(&mut value["result"], controls, false);
                early.retain(|update| {
                    self.matches_session(update)
                        && match update
                            .pointer("/params/update/sessionUpdate")
                            .and_then(Value::as_str)
                        {
                            Some("config_option_update") => !has_settings,
                            Some("current_mode_update") => !has_modes,
                            _ => true,
                        }
                });
                let mut outgoing = vec![Route::Client(value)];
                outgoing.extend(
                    early
                        .into_iter()
                        .flat_map(|update| self.accept_update(update, controls)),
                );
                outgoing.extend(self.catalog_update());
                return Ok(outgoing);
            }
            Kind::Prompt => {
                self.approvals.clear();
                self.last_turn = Some(
                    match value["result"]["stopReason"].as_str() {
                        Some("end_turn") => "end_turn",
                        Some("cancelled") => "cancelled",
                        Some("max_tokens") => "max_tokens",
                        Some("max_turn_requests") => "max_turn_requests",
                        Some("refusal") => "refusal",
                        _ => "no recognized completion returned",
                    }
                    .to_owned(),
                );
            }
            Kind::ConfigOption | Kind::ModelCommand => {
                if let Some(result) = value.get_mut("result") {
                    if result["configOptions"].as_array().is_none() {
                        return Err(NetworkError::Protocol);
                    }
                    self.controls.project_settings(result, controls, true);
                    mapped_success = kind == Kind::ModelCommand;
                }
            }
            Kind::Mode | Kind::ModeCommand => {
                if let Some(result) = value.get("result") {
                    // ACP SetSessionModeResponse permits a null default.
                    // Configuration option responses require a snapshot.
                    if !matches!(result, Value::Null) && !result.is_object() {
                        return Err(NetworkError::Protocol);
                    }
                    if let Some((mode, generation)) = mode
                        && self.controls.mode_generation == generation
                    {
                        self.controls.mode = Some(mode);
                    }
                    mapped_success = kind == Kind::ModeCommand;
                }
            }
            _ => {}
        }
        let route = match kind {
            Kind::ModelCommand | Kind::ModeCommand if mapped_success => {
                let text = match kind {
                    Kind::ModelCommand => self
                        .controls
                        .model
                        .as_ref()
                        .map(|(_, model)| format!("Current model: {model}.")),
                    Kind::ModeCommand => self
                        .controls
                        .mode
                        .as_ref()
                        .map(|mode| format!("Current mode: {mode}.")),
                    _ => unreachable!(),
                };
                self.local_result(
                    &value["id"],
                    text.as_deref().unwrap_or(
                        "Native request returned successfully; current value unavailable.",
                    ),
                    true,
                    None,
                )
            }
            _ => Route::Client(value),
        };
        let mut outgoing = vec![route];
        outgoing.extend(self.catalog_update());
        Ok(outgoing)
    }

    fn child_request(
        &mut self,
        method: &str,
        raw_id: &Value,
        value: &Value,
        allow: bool,
    ) -> Result<Route> {
        let key = id(raw_id).ok_or(NetworkError::Protocol)?;
        if method != "session/request_permission" {
            return Ok(Route::Child(error(
                raw_id,
                -32601,
                "Client capability unavailable",
            )));
        }
        if self.approval_ids.len() >= MAX_IDS || !self.approval_ids.insert(key.clone()) {
            return Err(NetworkError::Protocol);
        }
        if !self.matches_session(value) || self.cancelled || !self.pending(Kind::Prompt) {
            return Ok(Route::Child(cancelled(raw_id)));
        }
        let choices = value["params"]["options"]
            .as_array()
            .ok_or(NetworkError::Protocol)?;
        if choices.len() > MAX_APPROVALS || self.approvals.len() >= MAX_APPROVALS {
            return Err(NetworkError::Protocol);
        }
        let mut allowed = HashSet::new();
        let mut offered = Vec::new();
        for option in choices {
            if let Some(option_id) = option_id(&option["optionId"])
                && (option["kind"] == "reject_once" || (allow && option["kind"] == "allow_once"))
            {
                if !allowed.insert(option_id.to_owned()) {
                    return Err(NetworkError::Protocol);
                }
                offered.push(option.clone());
            }
        }
        if allowed.is_empty() {
            return Ok(Route::Child(cancelled(raw_id)));
        }
        let mut request = value.clone();
        request["params"]["options"] = Value::Array(offered);
        self.approvals.insert(
            key,
            Approval {
                id: raw_id.clone(),
                options: allowed,
                deadline: Instant::now() + APPROVAL_TIMEOUT,
            },
        );
        Ok(Route::Client(request))
    }

    fn approval(&mut self, value: Value, reply_id: Id) -> Route {
        let Some(approval) = self.approvals.remove(&reply_id) else {
            return Route::Ignore;
        };
        let outcome = &value["result"]["outcome"];
        if outcome["outcome"] == "selected"
            && Instant::now() < approval.deadline
            && option_id(&outcome["optionId"])
                .is_some_and(|choice| approval.options.contains(choice))
        {
            return Route::Child(permission(
                &value["id"],
                wire!({"outcome":"selected","optionId":outcome["optionId"].as_str()}),
            ));
        }
        Route::Child(cancelled(&value["id"]))
    }

    fn matches_session(&self, value: &Value) -> bool {
        self.session
            .as_deref()
            .is_some_and(|session| value["params"]["sessionId"] == session)
    }

    fn accept_update(&mut self, mut value: Value, controls: &Controls) -> Vec<Route> {
        let Some(update) = value.pointer_mut("/params/update") else {
            return Vec::new();
        };
        match update["sessionUpdate"].as_str() {
            Some("config_option_update") => self.controls.project_settings(update, controls, true),
            Some("current_mode_update") => {
                self.controls.mode = option_id(&update["currentModeId"])
                    .filter(|mode| self.controls.modes.contains(*mode))
                    .map(str::to_owned);
                self.controls.mode_active = self.controls.mode.is_some();
                self.controls.mode_generation += 1;
                if !self.controls.mode_active {
                    return self.catalog_update().into_iter().collect();
                }
            }
            Some("available_commands_update") if self.catalog.is_some() => {
                self.catalog
                    .as_mut()
                    .expect("command catalog enabled")
                    .replace_native(update, controls);
                return self.catalog_update().into_iter().collect();
            }
            _ => {}
        }
        let mut routes = vec![Route::Client(value)];
        routes.extend(self.catalog_update());
        routes
    }

    fn pending(&self, kind: Kind) -> bool {
        self.pending.values().any(|pending| pending.kind == kind)
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub(super) fn permission_pending(&self, response: &Value) -> bool {
        id(&response["id"]).is_some_and(|id| {
            self.approvals
                .get(&id)
                .is_some_and(|approval| approval.deadline > Instant::now())
        })
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending
            .values()
            .map(|pending| pending.deadline)
            .chain(self.approvals.values().map(|approval| approval.deadline))
            .min()
    }

    pub(super) fn expire(&mut self) -> Result<Vec<Route>> {
        let now = Instant::now();
        if self.pending.values().any(|pending| pending.deadline <= now) {
            return Err(NetworkError::Timeout);
        }
        let mut outcomes = Vec::new();
        self.approvals.retain(|_, approval| {
            if approval.deadline <= now {
                outcomes.push(Route::Child(cancelled(&approval.id)));
                false
            } else {
                true
            }
        });
        Ok(outcomes)
    }

    pub(super) fn cancelled_approvals(&mut self) -> impl Iterator<Item = Route> + use<> {
        let pending = if self.cancelled {
            std::mem::take(&mut self.approvals)
        } else {
            HashMap::new()
        };
        pending
            .into_values()
            .map(|approval| Route::Child(cancelled(&approval.id)))
    }
}

impl SessionControls {
    fn project_modes(&mut self, result: &mut Value, controls: &Controls) {
        let Some(state) = result.get_mut("modes") else {
            return;
        };
        let mut published = HashSet::new();
        let retained =
            serde_json::from_str::<crate::protocol::SessionModeState>(&state.to_string()).is_ok()
                && state["availableModes"].as_array_mut().is_some_and(|modes| {
                    modes.retain(|mode| option_id(&mode["id"]).is_some_and(|id| controls.mode(id)));
                    modes.iter().all(|mode| {
                        published.insert(mode["id"].as_str().expect("checked mode ID").to_owned())
                    })
                })
                && option_id(&state["currentModeId"]).is_some_and(|id| published.contains(id));
        if retained {
            self.modes = published;
            self.mode_active = true;
            self.mode = state["currentModeId"].as_str().map(str::to_owned);
        } else if let Some(object) = result.as_object_mut() {
            object.remove("modes");
        }
    }

    fn project_settings(&mut self, value: &mut Value, controls: &Controls, required: bool) {
        self.settings.clear();
        self.model = None;
        let Some(object) = value.as_object_mut() else {
            return;
        };
        if !object.contains_key("configOptions") && !required {
            return;
        }
        let mut filtered = Vec::new();
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        if let Some(settings) = object.get("configOptions").and_then(Value::as_array) {
            for mut item in settings.iter().cloned() {
                let Some(id) = option_id(&item["id"]).map(str::to_owned) else {
                    continue;
                };
                if !seen.insert(id.clone()) {
                    // Ambiguous snapshots cannot grant any control authority.
                    self.settings.clear();
                    filtered.clear();
                    models.clear();
                    break;
                }
                if let Some(choices) = project_select(&mut item, controls, &id) {
                    if item["category"] == "model"
                        || (item.get("category").is_none() && id == "model")
                    {
                        models.push((
                            id.clone(),
                            item["currentValue"]
                                .as_str()
                                .expect("validated select current")
                                .to_owned(),
                        ));
                    }
                    self.settings.insert(id, choices);
                    filtered.push(item);
                }
            }
        }
        if models.len() == 1 {
            self.model = models.pop();
        }
        object.insert("configOptions".to_owned(), Value::Array(filtered));
    }
}

fn list(options: &HashSet<String>) -> String {
    let mut sorted: Vec<_> = options.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.join(", ")
}

fn project_select(item: &mut Value, controls: &Controls, id: &str) -> Option<HashSet<String>> {
    if item["type"] != "select"
        || serde_json::from_str::<crate::protocol::SessionConfigOption>(&item.to_string()).is_err()
    {
        return None;
    }
    let current = option_id(&item["currentValue"])?.to_owned();
    let options = item.get_mut("options")?.as_array_mut()?;
    let mut accepted = HashSet::new();
    let mut unique = true;
    let mut keep = |option: &Value| {
        if let Some(choice) =
            option_id(&option["value"]).filter(|value| controls.setting(id, value))
        {
            unique &= accepted.insert(choice.to_owned());
            true
        } else {
            false
        }
    };
    options.retain_mut(|option| {
        if let Some(group) = option.get_mut("options").and_then(Value::as_array_mut) {
            group.retain(&mut keep);
            !group.is_empty()
        } else {
            keep(option)
        }
    });
    (unique && accepted.contains(&current)).then_some(accepted)
}

fn option_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty() && s.len() <= 256)
}

fn safe_content(value: &Value, image: bool) -> bool {
    let allowed = match value["type"].as_str() {
        Some("text") if value["text"].is_string() => &["type", "text", "annotations"][..],
        Some("image")
            if image
                && value["data"].is_string()
                && matches!(
                    value["mimeType"].as_str(),
                    Some("image/png" | "image/jpeg" | "image/gif" | "image/webp")
                ) =>
        {
            &["type", "data", "mimeType", "annotations"][..]
        }
        _ => return false,
    };
    value
        .as_object()
        .is_some_and(|fields| fields.keys().all(|name| allowed.contains(&name.as_str())))
}

pub(super) fn mapped_line(line: &str, alias: Option<&WorkspaceAlias>) -> Result<Route> {
    let mut value = parse(line).map_err(|_| NetworkError::Protocol)?;
    if !object(&value) {
        return Err(NetworkError::Protocol);
    }
    if let Some(alias) = alias
        && matches!(
            value["method"].as_str(),
            Some(
                "session/new" | "session/list" | "session/load" | "session/resume" | "session/fork"
            )
        )
    {
        if value["params"]["cwd"].as_str() != alias.local.to_str() {
            return Ok(Route::Client(error(
                &value["id"],
                -32602,
                "Unknown configured workspace alias",
            )));
        }
        value["params"]["cwd"] = wire!(alias.remote);
    }
    Ok(Route::Child(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receive(
        session: &mut Session,
        controls: &Controls,
        message: serde_json::Value,
    ) -> Vec<Route> {
        session
            .child(&message.to_string(), false, controls)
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
                false,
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
}
