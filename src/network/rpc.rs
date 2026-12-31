//! The process boundary admits only ACP v1 traffic for its own session.
use super::commands::{self, Catalog};
use super::json::{Value, parse};
use crate::{
    permissions::{OnceOptions, valid_ids},
    protocol::PermissionOptionKind,
};
use serde_json::json;

// Generated fields are ordinary typed JSON. Retained wire values are
// inserted separately so they do not pass through the SDK's JSON codec.
macro_rules! wire {
    ($($contents:tt)*) => { Value::from(json!($($contents)*)) };
}
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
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
    ConfigCommand,
}

struct Pending {
    kind: Kind,
    deadline: Instant,
    mode: Option<(String, u64)>,
}

#[derive(Clone, Copy)]
pub(super) enum PermissionPolicy {
    Interactive { allow: bool },
    Unattended,
}

struct Approval {
    id: Value,
    native_ids: HashMap<String, String>,
    deadline: Instant,
}

const APPROVE: &str = "allow-once";
const DENY: &str = "reject-once";

#[derive(Default)]
struct Offer {
    choices: Vec<Value>,
    native_ids: HashMap<String, String>,
}

impl Offer {
    fn build(params: &Value, choices: &[Value], managed: bool, allow: bool) -> Option<Self> {
        use PermissionOptionKind::*;
        let tool = &params["toolCall"];
        if tool["toolCallId"].as_str()?.trim().is_empty() {
            return None;
        }
        let options = choices
            .iter()
            .map(|o| {
                let kind = match o["kind"].as_str()? {
                    "allow_once" => AllowOnce,
                    "reject_once" => RejectOnce,
                    "allow_always" => AllowAlways,
                    "reject_always" => RejectAlways,
                    _ => return None,
                };
                Some((option_id(&o["optionId"])?, kind))
            })
            .collect::<Option<Vec<_>>>()?;
        if !valid_ids(options.iter().map(|&(id, _)| id)) {
            return None;
        }

        let mut offer = Self::default();
        // Pi uses this callback for named menu entries, even a single
        // entry. Preserve the exact choices and never invent a default.
        if !managed || tool["rawInput"]["method"] == "select" {
            for (choice, (id, kind)) in choices.iter().zip(options) {
                if kind == RejectOnce || (allow && kind == AllowOnce) {
                    offer.native_ids.insert(id.into(), id.into());
                    offer.choices.push(choice.clone());
                }
            }
            return (!offer.choices.is_empty()).then_some(offer);
        }

        let once = OnceOptions::parse(options.into_iter())?;
        if allow && let Some(id) = once.allow {
            offer
                .choices
                .push(wire!({"optionId":APPROVE,"kind":"allow_once","name":"Approve once"}));
            offer.native_ids.insert(APPROVE.into(), id);
        }
        // A harness without reject_once receives ACP cancellation for denial.
        if let Some(id) = once.reject {
            offer.native_ids.insert(DENY.into(), id);
        }
        if offer.native_ids.is_empty() {
            return None;
        }
        offer
            .choices
            .push(wire!({"optionId":DENY,"kind":"reject_once","name":"Deny once"}));
        Some(offer)
    }
}

pub(super) enum Route {
    Client(Value),
    Child(Value),
    Ignore,
    Manage {
        id: Value,
        argument: String,
        handoff: bool,
    },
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
            Self::Manage { .. } => unreachable!("handled by router"),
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

/// Only IDs issued by this listener for this exact profile can be reopened.
/// Claiming removes a binding until the attached process has shut down.
#[derive(Default)]
pub(super) struct Bindings(Mutex<VecDeque<(String, String)>>);

impl Bindings {
    fn claim(&self, public: &str) -> Option<String> {
        let mut idle = self.0.lock().expect("session bindings");
        let index = idle.iter().position(|(key, _)| key == public)?;
        idle.remove(index).map(|(_, native)| native)
    }

    pub(super) fn save(&self, public: String, native: String) {
        let mut idle = self.0.lock().expect("session bindings");
        if idle.len() >= 1024 {
            idle.pop_front();
        }
        idle.push_back((public, native));
    }
}

// These fields follow the public session across worker switches.
#[derive(Default)]
pub(super) struct Connection {
    seen: HashSet<Id>,
    pub(super) history: super::context::History,
}

#[derive(Default)]
pub(super) struct Session {
    initialized: bool,
    pub(super) bindings: Option<Arc<Bindings>>,
    load: bool,
    resume: bool,
    attaching: Option<(String, String)>,
    pub(super) backend: Option<String>,
    pub(super) choices: HashSet<String>,
    pub(super) image: bool,
    pending: HashMap<Id, Pending>,
    pub(super) connection: Connection,
    pub(super) share_context: bool,
    pub(super) context_cursor: u64,
    // A routed connection has one public session ID across native sessions.
    public: Option<String>,
    settings: Option<Value>,
    legacy_approval_ids: HashSet<Id>,
    approvals: HashMap<Id, Approval>,
    session: Option<String>,
    controls: SessionControls,
    catalog: Option<Catalog>,
    published_catalog: Option<Value>,
    last_turn: Option<String>,
    pub(super) reply_text: Option<String>,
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

    pub(super) fn detachable(&self) -> Option<(Arc<Bindings>, String, String)> {
        if self.has_pending() || !(self.load || self.resume) {
            return None;
        }
        Some((
            self.bindings.clone()?,
            self.public.clone()?,
            self.session.clone()?,
        ))
    }

    pub(super) fn managed(public: String) -> Self {
        Self {
            public: Some(public),
            catalog: Some(Catalog::managed()),
            ..Self::default()
        }
    }

    // Re-publish the selected session's filtered state, including empty
    // snapshots when the previous backend offered more controls.
    pub(super) fn snapshot(&mut self) -> Vec<Route> {
        self.published_catalog = None;
        let mut update = wire!({"sessionUpdate":"config_option_update"});
        update["configOptions"] = self.settings.clone().unwrap_or_else(|| wire!([]));
        let mut routes = vec![Route::Client(self.command_update(update))];
        if let Some(mode) = &self.controls.mode {
            routes.push(Route::Client(self.command_update(wire!({
                "sessionUpdate":"current_mode_update","currentModeId":mode
            }))));
        }
        routes.extend(self.catalog_update());
        routes
    }

    pub(super) fn text_turn(&mut self, id: Value, text: String) -> Route {
        let mut request = wire!({"jsonrpc":"2.0","method":"session/prompt","params":{
            "sessionId":self.session, "prompt":[{"type":"text","text":text}]
        }});
        self.cancelled = false;
        self.track(
            self::id(&id).expect("validated request"),
            Kind::Prompt,
            &request,
        );
        request["id"] = id;
        Route::Child(request)
    }

    fn matches_client(&self, value: &Value) -> bool {
        self.session_id()
            .is_some_and(|id| value["params"]["sessionId"] == id)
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
            if self.connection.seen.len() >= MAX_IDS || self.pending.len() >= MAX_PENDING {
                return Err(NetworkError::Protocol);
            }
            if !self.connection.seen.insert(id.clone()) {
                return Ok(invalid());
            }
        }
        let prompt_active = self.pending(Kind::Prompt);
        let control_active = self.pending.values().any(|pending| {
            matches!(
                pending.kind,
                Kind::Mode
                    | Kind::ConfigOption
                    | Kind::ModeCommand
                    | Kind::ModelCommand
                    | Kind::ConfigCommand
            )
        });
        if method == "session/cancel" && request_id.is_none() {
            if prompt_active && !self.cancelled && self.matches_client(&value) {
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
                if let Some(choice) = value["params"]["_meta"].get("soulsteads-acp/backend") {
                    let Some(name) = choice.as_str().filter(|name| self.choices.contains(*name))
                    else {
                        return reject(-32602, "Unknown or unavailable backend");
                    };
                    self.backend = Some(name.to_owned());
                }
                value["params"] = wire!({
                    "protocolVersion":1,
                    "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}
                });
                Kind::Initialize
            }
            _ if !self.initialized => return reject(-32600, "Initialize the connection first"),
            "session/new" | "session/load" | "session/resume"
                if self.session.is_none() && !self.pending(Kind::New) =>
            {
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
                if method == "session/new" {
                    value["params"] = wire!({"cwd":workspace,"mcpServers":[]});
                } else {
                    let supported = if method == "session/load" {
                        self.load
                    } else {
                        self.resume
                    };
                    if !supported {
                        return reject(-32601, "Session attachment unavailable");
                    }
                    let Some(public) = params["sessionId"].as_str() else {
                        return reject(-32602, "Missing session ID");
                    };
                    let Some(native) = self.bindings.as_ref().and_then(|b| b.claim(public)) else {
                        return reject(-32602, "Unknown or busy session for this backend");
                    };
                    let request = wire!({"cwd":workspace,"mcpServers":[],"sessionId":native});
                    self.attaching = Some((public.to_owned(), native));
                    value["params"] = request;
                }
                Kind::New
            }
            "session/prompt" if self.matches_client(&value) => {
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
                    Some(ref catalog) => match catalog.input(content) {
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
                if self.share_context
                    && self
                        .connection
                        .history
                        .prepare(&mut value, &mut self.context_cursor)
                        .is_err()
                {
                    return Ok(Route::Client(error(
                        &value["id"],
                        -32602,
                        "Prompt with context is too large. Shorten it or use /backend NAME --no-carry",
                    )));
                }
                self.cancelled = false;
                Kind::Prompt
            }
            "session/set_mode" | "session/set_config_option"
                if self.matches_client(&value) && !prompt_active && !control_active =>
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
        if kind == Kind::Prompt && self.public.is_some() {
            self.reply_text = Some(String::new());
        }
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
        let entries = catalog.entries(
            self.controls.model.is_some(),
            self.controls.mode_active,
            !self.controls.settings.is_empty(),
        );
        if !entries.contains_key(name) {
            return rejected("Slash command unavailable in this session");
        }
        let managed = catalog.is_managed();
        if managed && matches!(name, "backend" | "handoff") {
            let inspect = name == "backend" && matches!(argument, "" | "list" | "status");
            if busy && !inspect {
                return rejected("Wait for the active operation before switching backends");
            }
            return Command::Local(Route::Manage {
                id: id.clone(),
                argument: argument.to_owned(),
                handoff: name == "handoff",
            });
        }
        let accepts_arguments = matches!(name, "model" | "mode") || (managed && name == "config");
        if !argument.is_empty() && !accepts_arguments {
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
            "config" if managed => {
                if argument.is_empty() {
                    return Command::Local(self.local_result(
                        id,
                        &self.settings_text(),
                        !busy,
                        None,
                    ));
                }
                let Some((key, value)) = argument.split_once(' ') else {
                    return rejected("Use /config or /config ID VALUE");
                };
                let value = value.trim_start();
                if busy
                    || !self
                        .controls
                        .settings
                        .get(key)
                        .is_some_and(|choices| choices.contains(value))
                {
                    return rejected("Configuration unavailable, not offered, or busy");
                }
                return Command::Set {
                    method: "session/set_config_option",
                    params: wire!({"sessionId":self.session,"configId":key,"value":value}),
                    kind: Kind::ConfigCommand,
                };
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

    fn settings_text(&self) -> String {
        let mut lines = Vec::new();
        if let Some(items) = self.settings.as_ref().and_then(Value::as_array) {
            for item in items {
                if let (Some(key), Some(current)) =
                    (item["id"].as_str(), item["currentValue"].as_str())
                    && let Some(choices) = self.controls.settings.get(key)
                {
                    lines.push(format!("{key} = {current} ({}).", list(choices)));
                }
            }
        }
        if lines.is_empty() {
            return "No permitted settings available.".into();
        }
        lines.join("\n")
    }

    pub(super) fn local_result(
        &self,
        id: &Value,
        text: &str,
        stream: bool,
        child: Option<Value>,
    ) -> Route {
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
        let entries = self.catalog.as_ref()?.entries(
            self.controls.model.is_some(),
            self.controls.mode_active,
            !self.controls.settings.is_empty(),
        );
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
        policy: PermissionPolicy,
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
                return Ok(vec![self.child_request(method, raw_id, &value, policy)?]);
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
                self.load = self.bindings.is_some()
                    && capabilities.is_some_and(|caps| caps["loadSession"].as_bool() == Some(true));
                self.resume = self.bindings.is_some()
                    && capabilities
                        .is_some_and(|caps| caps["sessionCapabilities"]["resume"].is_object());
                self.image = capabilities
                    .and_then(|caps| caps.pointer("/promptCapabilities/image"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                result.insert(
                    "agentCapabilities".into(),
                    wire!({
                        "loadSession":self.load,
                        "mcpCapabilities":{"http":false,"sse":false},
                        "promptCapabilities":{
                            "image":self.image,
                            "audio":false,"embeddedContext":false
                        }
                    }),
                );
                if self.resume {
                    result
                        .get_mut("agentCapabilities")
                        .expect("projected capabilities")["sessionCapabilities"] =
                        wire!({"resume":{}});
                }
                if let Some(meta) = result.get_mut("_meta").and_then(Value::as_object_mut) {
                    meta.remove("connectionId");
                }
                if let Some(name) = &self.backend {
                    let meta = result
                        .entry("_meta".to_owned())
                        .or_insert_with(|| wire!({}));
                    meta.as_object_mut()
                        .ok_or(NetworkError::Protocol)?
                        .insert("soulsteads-acp/backend".into(), wire!(name));
                }
                self.initialized = true;
            }
            Kind::New => {
                let mut early = std::mem::take(&mut self.early);
                self.early_bytes = 0;
                let attaching = self.attaching.take();
                if value.get("result").is_none() {
                    if let Some((public, native)) = attaching {
                        self.bindings
                            .as_ref()
                            .expect("claimed binding")
                            .save(public, native);
                    }
                    return Ok(vec![Route::Client(value)]);
                }
                let new = attaching.is_none();
                if let Some((public, native)) = attaching {
                    if matches!(value["result"], Value::Null) {
                        value["result"] = wire!({});
                    }
                    let result = value["result"]
                        .as_object_mut()
                        .ok_or(NetworkError::Protocol)?;
                    if result
                        .remove("sessionId")
                        .is_some_and(|id| id.as_str() != Some(&native))
                    {
                        return Err(NetworkError::Protocol);
                    }
                    self.public = Some(public);
                    self.session = Some(native);
                } else {
                    self.session = Some(
                        option_id(&value["result"]["sessionId"])
                            .ok_or(NetworkError::Protocol)?
                            .to_owned(),
                    );
                }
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
                self.settings = value["result"].get("configOptions").cloned();
                if new && let Some(public) = &self.public {
                    value["result"]["sessionId"] = wire!(public);
                }
                let mut outgoing = vec![Route::Client(value)];
                outgoing.extend(
                    early
                        .into_iter()
                        .flat_map(|update| self.accept_update(update, controls)),
                );
                outgoing.extend(self.catalog_update());
                // History belongs to the attachment, before any new prompt.
                // HTTP delivers a load's initial batch on the connection stream.
                if !new {
                    outgoing.rotate_left(1);
                }
                return Ok(outgoing);
            }
            Kind::Prompt => {
                self.approvals.clear();
                if self.cancelled || value["result"]["stopReason"] != "end_turn" {
                    self.reply_text = None;
                }
                if let Some(backend) = &self.backend {
                    self.connection.history.complete(
                        backend,
                        &mut self.context_cursor,
                        self.reply_text.as_deref(),
                    );
                }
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
            Kind::ConfigOption | Kind::ModelCommand | Kind::ConfigCommand => {
                if let Some(result) = value.get_mut("result") {
                    if result["configOptions"].as_array().is_none() {
                        return Err(NetworkError::Protocol);
                    }
                    self.controls.project_settings(result, controls, true);
                    self.settings = result.get("configOptions").cloned();
                    mapped_success = kind != Kind::ConfigOption;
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
            Kind::ModelCommand | Kind::ModeCommand | Kind::ConfigCommand if mapped_success => {
                let text = match kind {
                    Kind::ConfigCommand => Some(self.settings_text()),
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
        policy: PermissionPolicy,
    ) -> Result<Route> {
        let key = id(raw_id).ok_or(NetworkError::Protocol)?;
        if method != "session/request_permission" {
            return Ok(Route::Child(error(
                raw_id,
                -32601,
                "Client capability unavailable",
            )));
        }
        // Named backends may recycle native IDs after a response. Public
        // UUIDs are fresh. Legacy clients echo the native ID, so it must
        // stay unique for their entire connection.
        if self.public.is_some() {
            if self
                .approvals
                .values()
                .any(|approval| approval.id == *raw_id)
            {
                return Err(NetworkError::Protocol);
            }
        } else if self.legacy_approval_ids.len() >= MAX_IDS
            || !self.legacy_approval_ids.insert(key.clone())
        {
            return Err(NetworkError::Protocol);
        }
        if !self.matches_session(value) || self.cancelled || !self.pending(Kind::Prompt) {
            return Ok(Route::Child(cancelled(raw_id)));
        }
        let Some(choices) = value["params"]["options"].as_array() else {
            return Ok(Route::Child(cancelled(raw_id)));
        };
        if choices.len() > MAX_APPROVALS || self.approvals.len() >= MAX_APPROVALS {
            return Err(NetworkError::Protocol);
        }
        let allow = matches!(policy, PermissionPolicy::Interactive { allow: true });
        let Some(offer) = Offer::build(&value["params"], choices, self.public.is_some(), allow)
        else {
            return Ok(Route::Child(cancelled(raw_id)));
        };
        if matches!(policy, PermissionPolicy::Unattended) {
            // No human is on this channel. Only an explicit, unambiguous
            // one-time rejection can be sent in place of cancellation.
            return Ok(Route::Child(match offer.choices.as_slice() {
                [reject] if reject["kind"] == "reject_once" => {
                    let native =
                        &offer.native_ids[reject["optionId"].as_str().expect("validated ID")];
                    permission(raw_id, wire!({"outcome":"selected","optionId":native}))
                }
                _ => cancelled(raw_id),
            }));
        }
        let mut request = value.clone();
        request["params"]["options"] = Value::Array(offer.choices);
        if let Some(name) = &self.backend {
            let meta = &mut request["params"]["_meta"];
            if !matches!(meta, Value::Null | Value::Object(_)) {
                return Ok(Route::Child(cancelled(raw_id)));
            }
            meta["soulsteads-acp/backend"] = wire!(name);
        }
        // Child request IDs are local to each process. Never let an old
        // decision authorize a different process that reused the ID.
        let key = if self.public.is_some() {
            let external = uuid::Uuid::new_v4().to_string();
            request["id"] = wire!(external);
            Id::String(external)
        } else {
            key
        };
        self.approvals.insert(
            key,
            Approval {
                id: raw_id.clone(),
                native_ids: offer.native_ids,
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
        if !self.cancelled
            && outcome["outcome"] == "selected"
            && Instant::now() < approval.deadline
            && let Some(native) = outcome["optionId"]
                .as_str()
                .and_then(|choice| approval.native_ids.get(choice))
        {
            return Route::Child(permission(
                &approval.id,
                wire!({"outcome":"selected","optionId":native}),
            ));
        }
        Route::Child(cancelled(&approval.id))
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
            Some("agent_message_chunk") if self.pending(Kind::Prompt) => {
                if let Some(text) = &mut self.reply_text {
                    let content = &update["content"];
                    if content["type"] == "text"
                        && let Some(chunk) = content["text"].as_str()
                        && text.len() + chunk.len() <= 64 * 1024
                    {
                        text.push_str(chunk);
                    } else {
                        self.reply_text = None;
                    }
                }
            }
            Some("config_option_update") => {
                self.controls.project_settings(update, controls, true);
                self.settings = update.get("configOptions").cloned();
            }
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
        self.session
            .as_deref()
            .map(|native| self.public.as_deref().unwrap_or(native))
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

pub(super) fn mapped_line(
    line: &str,
    alias: Option<&WorkspaceAlias>,
    backend: Option<&str>,
) -> Result<Route> {
    let mut value = parse(line).map_err(|_| NetworkError::Protocol)?;
    if !object(&value) {
        return Err(NetworkError::Protocol);
    }
    if value["method"] == "initialize"
        && let Some(name) = backend
    {
        let params = value["params"]
            .as_object_mut()
            .ok_or(NetworkError::Protocol)?;
        let meta = params
            .entry("_meta".to_owned())
            .or_insert_with(|| wire!({}));
        meta.as_object_mut()
            .ok_or(NetworkError::Protocol)?
            .insert("soulsteads-acp/backend".into(), wire!(name));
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
mod tests;
