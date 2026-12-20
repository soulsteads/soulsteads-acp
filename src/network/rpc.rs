//! The process boundary admits only ACP v1 traffic for its own session.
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

const MAX_IDS: usize = 8192;
const MAX_PENDING: usize = 64;
const MAX_APPROVALS: usize = 32;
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
}

struct Pending {
    kind: Kind,
    deadline: Instant,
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
    cancelled: bool,
    early_bytes: usize,
    early: Vec<Value>,
}

#[derive(Default)]
struct SessionControls {
    modes: HashSet<String>,
    mode_active: bool,
    settings: HashMap<String, HashSet<String>>,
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
    pub(super) fn client(&mut self, input: &str, workspace: &Path) -> Result<Route> {
        let mut value = match parse(input) {
            Ok(value) => value,
            Err(_) => return Ok(Route::Client(error(&Value::Null, -32700, "Parse error"))),
        };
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
        let control_active = self.pending(Kind::Mode) || self.pending(Kind::ConfigOption);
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
            "session/prompt"
                if self.matches_session(&value) && !prompt_active && !control_active =>
            {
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
            },
        );
        Ok(Route::Child(value))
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
                return Ok(self.accept_update(value, controls).into_iter().collect());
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
        let Some(Pending { kind, .. }) = self.pending.remove(&key) else {
            return Err(NetworkError::Protocol);
        };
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
                        .filter_map(|update| self.accept_update(update, controls)),
                );
                return Ok(outgoing);
            }
            Kind::Prompt => self.approvals.clear(),
            Kind::ConfigOption => {
                if let Some(result) = value.get_mut("result") {
                    if !result.is_object() {
                        return Err(NetworkError::Protocol);
                    }
                    self.controls.project_settings(result, controls, true);
                }
            }
            _ => {}
        }
        Ok(vec![Route::Client(value)])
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

    fn accept_update(&mut self, mut value: Value, controls: &Controls) -> Option<Route> {
        let update = value.pointer_mut("/params/update")?;
        match update["sessionUpdate"].as_str() {
            Some("config_option_update") => self.controls.project_settings(update, controls, true),
            Some("current_mode_update") => {
                self.controls.mode_active = option_id(&update["currentModeId"])
                    .is_some_and(|mode| self.controls.modes.contains(mode));
                if !self.controls.mode_active {
                    return None;
                }
            }
            _ => {}
        }
        Some(Route::Client(value))
    }

    fn pending(&self, kind: Kind) -> bool {
        self.pending.values().any(|pending| pending.kind == kind)
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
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
        } else if let Some(object) = result.as_object_mut() {
            object.remove("modes");
        }
    }

    fn project_settings(&mut self, value: &mut Value, controls: &Controls, required: bool) {
        self.settings.clear();
        let Some(object) = value.as_object_mut() else {
            return;
        };
        if !object.contains_key("configOptions") && !required {
            return;
        }
        let mut filtered = Vec::new();
        let mut seen = HashSet::new();
        if let Some(settings) = object.get("configOptions").and_then(Value::as_array) {
            for mut item in settings.iter().cloned() {
                let Some(id) = option_id(&item["id"]).map(str::to_owned) else {
                    continue;
                };
                if !seen.insert(id.clone()) {
                    // Ambiguous snapshots cannot grant any control authority.
                    self.settings.clear();
                    filtered.clear();
                    break;
                }
                if let Some(choices) = project_select(&mut item, controls, &id) {
                    self.settings.insert(id, choices);
                    filtered.push(item);
                }
            }
        }
        object.insert("configOptions".to_owned(), Value::Array(filtered));
    }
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
    fn session_choices_are_authoritative_and_images_require_negotiation() {
        let mut session = Session::default();
        let controls = Controls {
            modes: vec!["plan".into(), "unknown".into()],
            config_options: [(
                "effort".into(),
                vec!["low".into(), "mid".into(), "unknown".into()],
            )]
            .into(),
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
