use futures::{StreamExt, stream::BoxStream};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::AsyncWrite,
    time::{Instant, sleep, sleep_until},
};
use uuid::Uuid;

use super::{
    NetworkError, Profile, Result, Session, TURN_LIMIT,
    api::{Api, Events},
    native_id, reject, result, rpc, send, update, valid_label,
};

const MAX_EVENTS: usize = 4096;
const MAX_TOOLS: usize = 128;
const MAX_APPROVALS: usize = 16;
const MAX_TEXT: usize = 512 * 1024;

pub(super) enum Admission {
    Prompt(String),
    Command(String),
}

pub(super) struct Turn {
    rpc_id: Value,
    events: Events,
    idle: Value,
    expected: Option<String>,
    delivered: Option<String>,
    seen: BTreeSet<String>,
    started: bool,
    cancel_requested: bool,
    denied: bool,
    pending: BTreeMap<String, Permission>,
    seen_permissions: BTreeSet<String>,
    tools: BTreeMap<String, Tool>,
    text: BTreeMap<String, String>,
    bytes: usize,
}

struct Permission {
    id: String,
    call: String,
    resources: Vec<String>,
    paths: Vec<PathBuf>,
}

struct Tool {
    title: String,
    done: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Terminal {
    Succeeded,
    Failed,
    Interrupted,
}

impl Terminal {
    fn from_event(event: &str) -> Option<Self> {
        match event {
            "session.execution.succeeded" => Some(Self::Succeeded),
            "session.execution.failed" => Some(Self::Failed),
            "session.execution.interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    fn outcome(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

impl Turn {
    pub(super) async fn start(
        api: &Api,
        profile: &Profile,
        session: &Session,
        rpc_id: Value,
        admission: Admission,
    ) -> Result<Self> {
        let info = session.verify(api, profile).await?;
        if !native_idle(api, session).await? {
            return Err(NetworkError::Protocol);
        }
        // Subscribe before admission. A prompt acknowledgment confirms only
        // the owned inbox ID. No POST is repeated after an error or timeout.
        let events = api.events().await?;
        let expected = match admission {
            Admission::Prompt(text) => {
                let id = format!("msg_{}", Uuid::new_v4().simple());
                let ack = api.post(
                    &session.path("/prompt"),
                    Some(json!({"id":id,"text":text,"files":[],"delivery":"queue","resume":true})),
                ).await?;
                if ack["data"]["id"] != id {
                    return Err(NetworkError::Interrupted);
                }
                Some(id)
            }
            Admission::Command(name) => {
                api.command(
                    &session.path("/command"),
                    json!({
                        "name":name,"text":"","files":[],"delivery":"queue",
                    }),
                )
                .await?;
                None
            }
        };
        Ok(Self {
            rpc_id,
            events,
            idle: info["time"]["idle"].clone(),
            expected,
            delivered: None,
            seen: BTreeSet::new(),
            started: false,
            cancel_requested: false,
            denied: false,
            pending: BTreeMap::new(),
            seen_permissions: BTreeSet::new(),
            tools: BTreeMap::new(),
            text: BTreeMap::new(),
            bytes: 0,
        })
    }

    pub(super) async fn run(
        mut self,
        api: &Api,
        profile: &Profile,
        session: &Session,
        input: &mut BoxStream<'static, std::io::Result<String>>,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<bool> {
        let deadline = Instant::now() + TURN_LIMIT;
        loop {
            tokio::select! {
                line = input.next() => {
                    let Some(line) = line else {
                        // Transport loss is distinct from an explicit cancel.
                        // Closing the native stdin lease stops the owned server.
                        return Ok(false);
                    };
                    self.client(api, profile, session, output, rpc(&line?)?).await?;
                }
                event = self.events.read() => {
                    if let Some(terminal) = self.event(api, profile, session, output, event?).await? {
                        self.finish(api, profile, session, output, terminal).await?;
                        return Ok(true);
                    }
                }
                _ = sleep_until(deadline) => return Err(NetworkError::Interrupted),
            }
        }
    }

    async fn client(
        &mut self,
        api: &Api,
        profile: &Profile,
        session: &Session,
        output: &mut (impl AsyncWrite + Unpin),
        message: Value,
    ) -> Result<()> {
        if message["method"] == "session/cancel" && message.get("id").is_none() {
            if message["params"]["sessionId"] == session.id && !self.cancel_requested {
                self.cancel_requested = true;
                self.pending.clear();
                let ack = api
                    .post(&session.path("/interrupt?resume=false"), None)
                    .await?;
                if !ack["interrupted"].is_boolean() {
                    return Err(NetworkError::Interrupted);
                }
            }
            return Ok(());
        }
        if message.get("method").is_some() {
            if let Some(id) = message.get("id") {
                reject(output, id, "OpenCode already has an active turn").await?;
            }
            return Ok(());
        }
        let Some(callback) = message["id"].as_str() else {
            return Ok(());
        };
        let Some(permission) = self.pending.remove(callback) else {
            return Ok(());
        };
        let decision = !self.cancel_requested
            && message.get("error").is_none()
            && message["result"]["outcome"]["outcome"] == "selected"
            && message["result"]["outcome"]["optionId"] == "allow-once"
            && resolve_resources(&permission.resources, &profile.workspace).as_ref()
                == Some(&permission.paths);
        self.denied |= settle_permission(api, session, &permission, decision).await? == Some(false);
        Ok(())
    }

    async fn event(
        &mut self,
        api: &Api,
        profile: &Profile,
        session: &Session,
        output: &mut (impl AsyncWrite + Unpin),
        event: Value,
    ) -> Result<Option<Terminal>> {
        let data = &event["data"];
        if data["sessionID"] != session.id {
            return Ok(None);
        }
        if let Some(directory) = event.pointer("/location/directory")
            && directory.as_str() != profile.workspace.to_str()
        {
            return Err(NetworkError::Protocol);
        }
        let id = event["id"].as_str().ok_or(NetworkError::Protocol)?;
        if !self.seen.insert(id.into()) {
            return Ok(None);
        }
        if self.seen.len() > MAX_EVENTS {
            return Err(NetworkError::Interrupted);
        }
        let kind = event["type"].as_str().ok_or(NetworkError::Protocol)?;
        match kind {
            "session.execution.started" => {
                if self.started {
                    return Err(NetworkError::Interrupted);
                }
                self.started = true;
            }
            "session.inbox.delivered" if self.started => {
                let delivered =
                    native_id(&data["inboxID"], "msg_").ok_or(NetworkError::Protocol)?;
                if self.delivered.is_some()
                    || self
                        .expected
                        .as_deref()
                        .is_some_and(|expected| expected != delivered)
                {
                    return Err(NetworkError::Interrupted);
                }
                self.delivered = Some(delivered.into());
            }
            _ if Terminal::from_event(kind).is_some() => {
                if !self.started || (self.delivered.is_none() && !self.cancel_requested) {
                    return Err(NetworkError::Interrupted);
                }
                return Ok(Terminal::from_event(kind));
            }
            _ if self.delivered.is_none() => {}
            "session.text.delta" => {
                let mid =
                    native_id(&data["assistantMessageID"], "msg_").ok_or(NetworkError::Protocol)?;
                let text = data["delta"].as_str().ok_or(NetworkError::Protocol)?;
                self.bytes += text.len();
                if self.bytes > MAX_TEXT {
                    return Err(NetworkError::Interrupted);
                }
                self.text.entry(mid.into()).or_default().push_str(text);
                update(
                    output,
                    session,
                    json!({"sessionUpdate":"agent_message_chunk",
                    "content":{"type":"text","text":text}}),
                )
                .await?;
            }
            "session.tool.input.started"
            | "session.tool.called"
            | "session.tool.success"
            | "session.tool.failed" => {
                self.tool(session, output, kind, data).await?;
            }
            "permission.asked" => self.permission(api, profile, session, output, data).await?,
            _ => {}
        }
        Ok(None)
    }

    async fn tool(
        &mut self,
        session: &Session,
        output: &mut (impl AsyncWrite + Unpin),
        event: &str,
        data: &Value,
    ) -> Result<()> {
        let id = tool_id(&data["assistantMessageID"], &data["id"]).ok_or(NetworkError::Protocol)?;
        if self.tools.len() >= MAX_TOOLS && !self.tools.contains_key(&id) {
            return Err(NetworkError::Interrupted);
        }
        let fresh = !self.tools.contains_key(&id);
        let tool = self.tools.entry(id.clone()).or_insert_with(|| Tool {
            title: super::label(&data["name"], "OpenCode tool").into(),
            done: false,
        });
        if tool.done {
            return Ok(());
        }
        let kind = match tool.title.as_str() {
            "read" | "read_file" => "read",
            "edit" | "write" => "edit",
            "bash" => "execute",
            "grep" | "glob" => "search",
            _ => "other",
        };
        let status = match event {
            "session.tool.input.started" => "pending",
            "session.tool.called" => "in_progress",
            "session.tool.success" => "completed",
            _ => "failed",
        };
        tool.done = matches!(status, "completed" | "failed");
        let mut value = json!({
            "sessionUpdate":if fresh { "tool_call" } else { "tool_call_update" },
            "toolCallId":id,"title":tool.title,"kind":kind,"status":status,
        });
        if let Some(input) = data["input"].as_object() {
            value["rawInput"] = json!(input);
        }
        if tool.done {
            let content: Vec<_> = data["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .map(|text| json!({"type":"content","content":{"type":"text","text":text}}))
                .collect();
            value["content"] = json!(content);
        }
        update(output, session, value).await
    }

    async fn permission(
        &mut self,
        api: &Api,
        profile: &Profile,
        session: &Session,
        output: &mut (impl AsyncWrite + Unpin),
        data: &Value,
    ) -> Result<()> {
        let id = native_id(&data["id"], "per_").ok_or(NetworkError::Protocol)?;
        if !self.seen_permissions.insert(id.to_owned()) {
            return Ok(());
        }
        if self.seen_permissions.len() > MAX_APPROVALS {
            return Err(NetworkError::Interrupted);
        }
        let mut permission = Permission {
            id: id.to_owned(),
            call: tool_id(&data["source"]["messageID"], &data["source"]["id"]).unwrap_or_default(),
            resources: resources(data).unwrap_or_default(),
            paths: Vec::new(),
        };
        let scoped = !self.cancel_requested
            && data["source"]["type"] == "tool"
            && data["action"] == "read"
            && !permission.call.is_empty();
        if scoped && let Some(paths) = resolve_resources(&permission.resources, &profile.workspace)
        {
            permission.paths = paths;
            let callback = format!("opencode-permission-{}", Uuid::new_v4());
            send(
                output,
                json!({"jsonrpc":"2.0","id":callback,"method":"session/request_permission",
                "params":{"sessionId":session.id,"toolCall":{
                    "toolCallId":permission.call,"kind":"read","title":"Read a workspace path",
                    "status":"pending","locations":permission.paths.iter()
                        .map(|path| json!({"path":path})).collect::<Vec<_>>()
                },"options":[
                    {"optionId":"allow-once","name":"Allow once","kind":"allow_once"},
                    {"optionId":"reject-once","name":"Reject","kind":"reject_once"}
                ]}}),
            )
            .await?;
            self.pending.insert(callback, permission);
        } else {
            self.denied |=
                settle_permission(api, session, &permission, false).await? == Some(false);
        }
        Ok(())
    }

    async fn finish(
        &self,
        api: &Api,
        profile: &Profile,
        session: &Session,
        output: &mut (impl AsyncWrite + Unpin),
        terminal: Terminal,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(4);
        let info = loop {
            let info = session.verify(api, profile).await?;
            if info["outcome"] == terminal.outcome()
                && info["time"]["idle"] != self.idle
                && native_idle(api, session).await?
            {
                break info;
            }
            if Instant::now() >= deadline {
                return Err(NetworkError::Interrupted);
            }
            sleep(Duration::from_millis(75)).await;
        };
        if info["time"]["idle"].is_null() || !rules(api, session).await?.is_empty() {
            return Err(NetworkError::Interrupted);
        }
        if let Some(delivered) = &self.delivered {
            let history = api
                .get(&session.path("/message?limit=100&order=desc"))
                .await?;
            let text = (terminal == Terminal::Succeeded).then_some(&self.text);
            if !confirm_history(&history, &session.id, delivered, text) {
                return Err(NetworkError::Interrupted);
            }
        }
        if terminal == Terminal::Failed && !self.denied {
            return send(
                output,
                json!({"jsonrpc":"2.0","id":self.rpc_id,
                "error":{"code":-32603,"message":"Native OpenCode execution failed"}}),
            )
            .await;
        }
        let stop = match terminal {
            Terminal::Succeeded => "end_turn",
            Terminal::Interrupted if self.denied && !self.cancel_requested => "refusal",
            Terminal::Interrupted => "cancelled",
            Terminal::Failed => "refusal",
        };
        result(output, &self.rpc_id, json!({"stopReason":stop,"_meta":{
            "soulsteads-acp/opencode":{"nativeOutcome":terminal.outcome(),"permissionDenied":self.denied}
        }})).await
    }
}

async fn native_idle(api: &Api, session: &Session) -> Result<bool> {
    let active = api.get("/api/session/active").await?;
    let active = active["data"].as_object().ok_or(NetworkError::Protocol)?;
    let inbox = api.get(&session.path("/inbox")).await?;
    let inbox = inbox["data"].as_array().ok_or(NetworkError::Protocol)?;
    Ok(!active.contains_key(&session.id) && inbox.is_empty())
}

async fn rules(api: &Api, session: &Session) -> Result<Vec<Value>> {
    let pending = api.get(&session.path("/permission")).await?;
    let entries = pending["data"].as_array().ok_or(NetworkError::Protocol)?;
    if !entries
        .iter()
        .all(|row| row["sessionID"] == session.id && native_id(&row["id"], "per_").is_some())
    {
        return Err(NetworkError::Protocol);
    }
    Ok(entries.clone())
}

async fn settle_permission(
    api: &Api,
    session: &Session,
    permission: &Permission,
    allow: bool,
) -> Result<Option<bool>> {
    let pending = rules(api, session).await?;
    let matches = pending
        .iter()
        .filter(|row| row["id"] == permission.id)
        .collect::<Vec<_>>();
    if matches.is_empty() {
        return Ok(None);
    }
    let [request] = matches.as_slice() else {
        return Err(NetworkError::Protocol);
    };
    let scoped = request["source"]["type"] == "tool"
        && tool_id(&request["source"]["messageID"], &request["source"]["id"]).as_deref()
            == Some(permission.call.as_str())
        && request["action"] == "read"
        && resources(request).as_ref() == Some(&permission.resources);
    let allow = allow && scoped;
    let decision = if allow { "once" } else { "reject" };
    api.post(
        &session.path(&format!("/permission/{}/reply", permission.id)),
        Some(json!({"decision":decision})),
    )
    .await?;
    Ok(Some(allow))
}

fn tool_id(message: &Value, call: &Value) -> Option<String> {
    let message = native_id(message, "msg_")?;
    let call = call
        .as_str()
        .filter(|call| valid_label(call) && !call.contains(':'))?;
    Some(format!("{message}:{call}"))
}

fn resources(permission: &Value) -> Option<Vec<String>> {
    let paths = permission["resources"].as_array()?;
    if !(1..=8).contains(&paths.len()) {
        return None;
    }
    paths
        .iter()
        .map(|value| {
            let text = value.as_str().filter(|text| text.len() <= 4096)?;
            Some(text.to_owned())
        })
        .collect()
}

fn resolve_resources(resources: &[String], workspace: &Path) -> Option<Vec<PathBuf>> {
    if resources.is_empty() {
        return None;
    }
    resources
        .iter()
        .map(|resource| {
            let path = workspace.join(resource);
            in_workspace(workspace, &path).then_some(path)
        })
        .collect()
}

fn in_workspace(workspace: &Path, path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        && path.to_str().is_some_and(|text| {
            !text.contains(['*', '?', '[', ']']) && !text.chars().any(char::is_control)
        })
        && path
            .canonicalize()
            .is_ok_and(|path| path.starts_with(workspace))
}

fn confirm_history(
    history: &Value,
    session: &str,
    delivery: &str,
    text: Option<&BTreeMap<String, String>>,
) -> bool {
    let Some(rows) = history["data"].as_array() else {
        return false;
    };
    let mut streamed = BTreeSet::new();
    let mut remaining = text.map_or(0, BTreeMap::len);
    for row in rows {
        if row.get("sessionID").is_some_and(|id| id != session) {
            return false;
        }
        if row["id"] == delivery && row["type"] == "user" {
            return remaining == 0;
        }
        if let Some(text) = text
            && row["type"] == "assistant"
            && let Some(mid) = native_id(&row["id"], "msg_")
        {
            let actual: String = row["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .collect();
            if let Some(witness) = text.get(mid) {
                if &actual != witness || !streamed.insert(mid) {
                    return false;
                }
                remaining -= 1;
            } else if !actual.is_empty() {
                return false;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projected_text_requires_matching_native_user_and_assistant_rows() {
        let text = BTreeMap::from([("msg_current".into(), "first second".into())]);
        let mut history = json!({"data":[
            {"id":"msg_current","sessionID":"ses_one","type":"assistant","content":[
                {"type":"text","text":"first "},{"type":"text","text":"second"}]},
            {"id":"msg_input","sessionID":"ses_one","type":"user"},
            {"id":"msg_prior","sessionID":"ses_one","type":"assistant","content":[
                {"type":"text","text":"earlier answer"}]}
        ]});
        assert!(confirm_history(
            &history,
            "ses_one",
            "msg_input",
            Some(&text)
        ));
        assert!(!confirm_history(
            &history,
            "ses_one",
            "msg_input",
            Some(&BTreeMap::new())
        ));
        assert!(!confirm_history(
            &history,
            "ses_one",
            "msg_other",
            Some(&text)
        ));
        assert!(!confirm_history(
            &history,
            "ses_two",
            "msg_input",
            Some(&text)
        ));
        history["data"][0]["content"][0]["text"] = json!("different");
        assert!(!confirm_history(
            &history,
            "ses_one",
            "msg_input",
            Some(&text)
        ));
        assert!(confirm_history(&history, "ses_one", "msg_input", None));
    }

    #[test]
    fn approvals_require_an_existing_exact_workspace_path() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let other = root.path().join("outside");
        std::fs::create_dir(&work).unwrap();
        let work = work.canonicalize().unwrap();
        std::fs::write(&other, "synthetic").unwrap();
        std::fs::write(work.join("ok"), "synthetic").unwrap();
        std::os::unix::fs::symlink(&other, work.join("link")).unwrap();
        assert!(in_workspace(&work, &work.join("ok")));
        assert!(!in_workspace(&work, &work.join("link")));
        assert!(!in_workspace(&work, &work.join("..").join("outside")));
        assert!(!in_workspace(&work, Path::new("relative")));
        assert!(!in_workspace(&work, &work.join("*")));
    }
}
