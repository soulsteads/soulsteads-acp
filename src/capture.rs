use crate::Error;
use serde_json::Value;
use std::collections::HashSet;

pub(crate) const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOL_IDS: usize = 1024;
const MAX_TOOL_ID_BYTES: usize = 1024;

/// Which assistant text is captured for a one-shot workflow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextMode {
    /// Include all assistant message text in arrival order.
    All,
    /// Discard commentary before each new tool call, but ignore tool status
    /// updates and repeated declarations of an already observed tool ID.
    AfterLastTool,
}

pub(crate) struct Capture {
    mode: TextMode,
    limit: usize,
    text: String,
    exceeded: bool,
    tools: HashSet<String>,
}

impl Capture {
    pub(crate) fn new(mode: TextMode, limit: usize) -> Result<Self, Error> {
        if !(1..=MAX_TEXT_BYTES).contains(&limit) {
            return Err(Error::InvalidTextLimit);
        }
        Ok(Self {
            mode,
            limit,
            text: String::new(),
            exceeded: false,
            tools: HashSet::new(),
        })
    }

    pub(crate) fn update(&mut self, update: &Value) {
        if self.exceeded {
            return;
        }
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                if let Some(chunk) = update["content"]["text"].as_str() {
                    if chunk.len() > self.limit - self.text.len() {
                        self.exceeded = true;
                    } else {
                        self.text.push_str(chunk);
                    }
                }
            }
            Some("tool_call") if self.mode == TextMode::AfterLastTool => {
                if let Some(id) = update["toolCallId"].as_str()
                    && !self.tools.contains(id)
                {
                    if id.len() > MAX_TOOL_ID_BYTES || self.tools.len() >= MAX_TOOL_IDS {
                        self.exceeded = true;
                    } else {
                        self.tools.insert(id.to_owned());
                        self.text.clear();
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(self) -> Result<String, Error> {
        if self.exceeded {
            Err(Error::CaptureLimit)
        } else {
            Ok(self.text)
        }
    }
}
