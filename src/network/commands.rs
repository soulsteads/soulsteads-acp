//! Connection-scoped ACP command catalog and input parsing.
use std::collections::{BTreeMap, BTreeSet};

use super::{config::Controls, json::Value};

const HELP: &str = "Show the commands available in this session";
const STATUS: &str = "Show the observed activity and last native turn result";
const MODEL: &str = "Show or select a permitted native model";
const MODE: &str = "Show or select a permitted native mode";
const CANCEL: &str = "Request cancellation when a native turn is active";

pub(super) enum Input<'a> {
    Ordinary,
    Invalid,
    Command { name: &'a str, argument: &'a str },
}

pub(super) fn input(blocks: &[Value]) -> Input<'_> {
    scoped_input(blocks, false)
}

fn scoped_input(blocks: &[Value], managed: bool) -> Input<'_> {
    match blocks {
        [block] => block_input(block, managed),
        _ if blocks
            .iter()
            .any(|block| !matches!(block_input(block, managed), Input::Ordinary)) =>
        {
            Input::Invalid
        }
        _ => Input::Ordinary,
    }
}

fn block_input(block: &Value, managed: bool) -> Input<'_> {
    let Some(original) = block["text"].as_str().filter(|_| block["type"] == "text") else {
        return Input::Ordinary;
    };
    let leading = original.trim_start_matches(|ch: char| ch == ' ' || forbidden(ch));
    let Some(rest) = leading.strip_prefix('/') else {
        return Input::Ordinary;
    };
    let text = rest.trim_end_matches(' ');
    let (name, argument) = text
        .split_once(' ')
        .map_or((text, ""), |(name, arg)| (name, arg.trim_matches(' ')));
    if !command_shaped(name, managed) {
        if !original.chars().any(forbidden) {
            return Input::Ordinary;
        }
        if name
            .split_once(forbidden)
            .is_some_and(|(prefix, _)| command_token(prefix))
        {
            return Input::Invalid;
        }
        // Ignore invisible characters only when recognizing a malformed
        // command. Never strip them and then dispatch a repaired string.
        let candidate: String = text
            .chars()
            .filter_map(|ch| {
                if ch.is_whitespace() {
                    Some(' ')
                } else if forbidden(ch) {
                    None
                } else {
                    Some(ch)
                }
            })
            .collect();
        return if command_shaped(candidate.split(' ').next().unwrap_or(""), managed) {
            Input::Invalid
        } else {
            Input::Ordinary
        };
    }
    if !command_token(name) || original.chars().any(forbidden) {
        return Input::Invalid;
    }
    Input::Command { name, argument }
}

fn command_shaped(name: &str, managed: bool) -> bool {
    let prefix = name.split(|ch| !command_char(ch)).next().unwrap_or("");
    command_token(name) || (!name.contains('/') && reserved(prefix, managed))
}

fn forbidden(ch: char) -> bool {
    ch.is_control()
        || (ch.is_whitespace() && ch != ' ')
        || matches!(ch,
        '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{06dd}' | '\u{070f}' | '\u{0890}'..='\u{0891}' | '\u{08e2}' |
        '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' |
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' |
        '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' |
        '\u{110bd}' | '\u{110cd}' | '\u{13430}'..='\u{13455}' | '\u{1bca0}'..='\u{1bca3}' |
        '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

fn command_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

fn command_token(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && name.chars().all(command_char)
}

pub(super) fn native_name(name: &str) -> bool {
    name.len() <= 48
        && command_token(name)
        && !name.bytes().any(|b| b.is_ascii_uppercase())
        && (!reserved(name, false) || name == "compact")
}

pub(super) fn backend_name(name: &str) -> bool {
    name.len() <= 48
        && command_token(name)
        && !name.bytes().any(|b| b.is_ascii_uppercase())
        && !matches!(name, "list" | "status" | "start" | "stop" | "restart")
}

pub(super) fn registry_command(name: &str) -> bool {
    ["backend", "handoff", "config"]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

fn reserved(name: &str, managed: bool) -> bool {
    (managed && registry_command(name))
        || [
            "help", "status", "model", "mode", "cancel", "retry", "compact",
        ]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

#[derive(Default)]
pub(super) struct Catalog {
    managed: bool,
    native: BTreeMap<String, String>,
}

impl Catalog {
    pub(super) fn managed() -> Self {
        Self {
            managed: true,
            ..Self::default()
        }
    }

    pub(super) fn is_managed(&self) -> bool {
        self.managed
    }

    pub(super) fn input<'a>(&self, blocks: &'a [Value]) -> Input<'a> {
        scoped_input(blocks, self.managed)
    }

    pub(super) fn replace_native(&mut self, update: &Value, policy: &Controls) {
        self.native.clear();
        if let Some(available) = update["availableCommands"].as_array() {
            let mut seen = BTreeSet::new();
            for command in available {
                let Some(name) = command["name"].as_str().filter(|name| {
                    native_name(name)
                        && !(self.managed && registry_command(name))
                        && policy.native_commands.iter().any(|entry| entry == name)
                }) else {
                    continue;
                };
                if !seen.insert(name) {
                    self.native.remove(name);
                    continue;
                }
                if command
                    .get("input")
                    .is_some_and(|value| !matches!(value, Value::Null))
                {
                    continue;
                }
                let Some(description) = command["description"].as_str().filter(|s| s.len() <= 512)
                else {
                    continue;
                };
                self.native.insert(name.to_owned(), description.to_owned());
            }
        }
    }

    pub(super) fn native_offered(&self, name: &str) -> bool {
        self.native.contains_key(name)
    }

    pub(super) fn entries(&self, model: bool, mode: bool, settings: bool) -> BTreeMap<&str, &str> {
        let mut entries = BTreeMap::from([("help", HELP), ("status", STATUS), ("cancel", CANCEL)]);
        if self.managed {
            if settings {
                entries.insert(
                    "config",
                    "List or set a permitted option with /config ID VALUE",
                );
            }
            entries.insert("backend", "Switch without sharing via /backend NAME; use /backend NAME --carry to explicitly share. Also list, start, stop or restart.");
            entries.insert(
                "handoff",
                "Switch and send the last completed reply to another backend",
            );
        }
        if model {
            entries.insert("model", MODEL);
        }
        if mode {
            entries.insert("mode", MODE);
        }
        entries.extend(
            self.native
                .iter()
                .map(|(name, description)| (name.as_str(), description.as_str())),
        );
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::json::parse;

    #[test]
    fn normalized_commands_require_a_visible_single_line() {
        for text in [
            "/model\u{2028}lab/b",
            "/model\u{2029}lab/b",
            "\n /help",
            "/status\u{0085}",
            "/model\tlab/b",
            "/can\u{200b}cel",
            "/\u{feff}retry",
            "/st\u{200b}ats",
            "/st\u{00a0}ats",
            "/model lab/\u{202e}b",
            "/mode\0safe",
            "/model\0lab/b",
        ] {
            let block = Value::from(serde_json::json!({"type":"text","text":text}));
            assert!(matches!(input(&[block]), Input::Invalid), "{text:?}");
        }
        for text in [
            "Explain /retry\nwithout running it",
            "/srv/work/models",
            "\"/retry\"",
            "/model/inputs",
            "/config.json",
        ] {
            let block = Value::from(serde_json::json!({"type":"text","text":text}));
            assert!(matches!(input(&[block]), Input::Ordinary), "{text:?}");
        }
        let valid = Value::from(serde_json::json!({"type":"text","text":"  /model  lab/b "}));
        assert!(matches!(
            input(&[valid]),
            Input::Command {
                name: "model",
                argument: "lab/b"
            }
        ));
    }

    #[test]
    fn legacy_catalog_keeps_native_registry_command_names() {
        let names = ["config", "backend", "handoff"];
        let controls = Controls {
            normalized_commands: true,
            native_commands: names.map(str::to_owned).to_vec(),
            ..Controls::default()
        };
        let update = Value::from(serde_json::json!({
            "availableCommands": names.map(|name| serde_json::json!({
                "name": name,
                "description": "Native command"
            }))
        }));
        let mut catalog = Catalog::default();
        catalog.replace_native(&update, &controls);
        for name in names {
            assert_eq!(
                catalog.entries(false, false, false).get(name),
                Some(&"Native command"),
                "{name}"
            );
            assert!(catalog.native_offered(name));
        }

        let mut catalog = Catalog::managed();
        catalog.replace_native(&update, &controls);
        for name in names {
            assert!(!catalog.native_offered(name));
            assert_ne!(catalog.entries(false, false, true)[name], "Native command");
        }
    }

    #[test]
    fn catalogue_replacement_revokes_argumentful_or_ambiguous_native_commands() {
        let controls = Controls {
            normalized_commands: true,
            native_commands: ["stats", "compact"].map(str::to_owned).to_vec(),
            ..Controls::default()
        };
        let mut catalog = Catalog::default();
        let snapshots = [
            (
                true,
                true,
                r#"{"availableCommands":[{"name":"stats","description":"Stats"},{"name":"compact","description":"Compact","input":null}]}"#,
            ),
            (
                false,
                true,
                r#"{"availableCommands":[{"name":"stats","description":"Needs input","input":{"hint":"label"}},{"name":"compact","description":"Compact"}]}"#,
            ),
            (
                false,
                false,
                r#"{"availableCommands":[{"name":"stats","description":"ok"},{"name":"stats","description":"malformed","input":true},{"name":"compact","description":"Compact","input":[]}]}"#,
            ),
            (false, false, r#"{"availableCommands":null}"#),
            (
                true,
                false,
                r#"{"availableCommands":[{"name":"stats","description":"Restored"}]}"#,
            ),
        ];
        for (stats, compact, snapshot) in snapshots {
            catalog.replace_native(&parse(snapshot).unwrap(), &controls);
            assert_eq!(catalog.native_offered("stats"), stats);
            assert_eq!(catalog.native_offered("compact"), compact);
        }
    }
}
