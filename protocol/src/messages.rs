//! Application message vocabulary carried inside the routing envelope's
//! `ct` payload. This is what the client and bridge actually exchange.

use serde::{Deserialize, Serialize};

/// An image attachment on the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireImage {
    /// Standard base64 of the raw image bytes.
    pub data: String,
    /// e.g. `image/png`.
    pub mime: String,
}

/// One event in a `session_history` replay (full substitution).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryEvent {
    /// Event kind: `user_message` | `agent_chunk` | `thinking` |
    /// `tool_request` | `tool_result` | `agent_image` | `agent_done` | `error`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Turn correlation id.
    pub in_reply_to: Option<String>,
    /// The inner payload, same shape as live `ct` bodies.
    pub payload: serde_json::Value,
}

/// Actions the client can ask the bridge to perform.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Compact the session context.
    Compact,
    /// Start a brand-new session.
    New,
    /// Switch model: `{ "provider": "...", "model_id": "..." }` params.
    ModelSet { provider: String, model_id: String },
    /// Set thinking level.
    ThinkingSet { level: String },
    /// Ask for the available model list.
    ListModels,
    /// Run a slash-command line (e.g. `"/review:1 extra args"`) through
    /// Pi's command path — never to the LLM as plain text.
    RunCommand { text: String },
    /// Ask for the available slash-command list.
    ListCommands,
    /// Ask for the roster of subagents that ran in this session
    /// (pi-subagents integration; empty + `supported: false` when the
    /// extension isn't installed).
    ListSubagents,
    /// Ask for one subagent's full transcript (by agent id).
    GetSubagent { id: String },
}

/// Client → bridge payloads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// A prompt. `id` correlates the turn via `in_reply_to`.
    UserMessage {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        images: Option<Vec<WireImage>>,
    },
    /// Abort the active run (deny-by-default is Pi's own semantics).
    Cancel,
    /// Run a session action.
    Action(Action),
}

/// Bridge → client payloads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMsg {
    /// Streamed assistant text delta.
    AgentChunk { delta: String },
    /// Streamed assistant *thinking* delta (display-only; correlated by
    /// `in_reply_to` like `agent_chunk`). Always streamed regardless of the
    /// owner's `hideThinkingBlock` preference — that setting only decides
    /// the client-side default expansion (see `ThinkingConfig`).
    ThinkingChunk { delta: String },
    /// Thinking-display config (bridge → client sync), sent to each client
    /// right after connect alongside `ThinkingLevel`. `default_expanded` is
    /// `!hideThinkingBlock`: it only sets the *initial* expansion state of
    /// thinking blocks; every block stays toggleable either way.
    ThinkingConfig {
        #[serde(default)]
        default_expanded: bool,
    },
    /// A tool call started (display-only).
    ToolRequest {
        tool_call_id: String,
        tool: String,
        args: serde_json::Value,
    },
    /// A tool call finished (display-only). `images` carries image blocks
    /// the tool's result produced (passive mirroring — e.g. codemode image
    /// generation); absent for text-only results. The bridge caps the
    /// total so a sealed frame fits the relay's frame ceiling.
    ToolResult {
        tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        images: Option<Vec<WireImage>>,
    },
    /// An image the agent intentionally sent to the client (the bridge's
    /// `send_image` tool). Correlated by `tool_call_id` so the client
    /// renders it inside that tool's card; the pixels travel out-of-band
    /// (the tool's own result stays text-only, keeping the LLM context
    /// small). `images` is capped by the bridge so a sealed frame fits the
    /// relay's frame ceiling.
    AgentImage {
        tool_call_id: String,
        images: Vec<WireImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    /// The turn (or the whole run) finished.
    AgentDone {
        #[serde(default)]
        aborted: bool,
    },
    /// Busy state mirror.
    BusyState {
        busy: bool,
        #[serde(default)]
        queued: u32,
    },
    /// The session's active thinking level (bridge → client sync). Sent to
    /// each client right after connect/replay and broadcast whenever Pi's
    /// effective level changes (terminal UI, model switch, clamping).
    ThinkingLevel { level: String },
    /// Full history substitution (reconnect recovery).
    SessionHistory {
        events: Vec<HistoryEvent>,
        #[serde(default)]
        truncated: bool,
    },
    /// Action succeeded.
    ActionOk {
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
    /// Action failed.
    ActionError { action: String, message: String },
    /// Model list response to `Action::ListModels`.
    ModelsList {
        models: Vec<WireModel>,
        current: Option<String>,
    },
    /// Slash-command list response to `Action::ListCommands`.
    CommandsList { commands: Vec<WireCommand> },
    /// Subagent roster (response to `Action::ListSubagents`, also pushed
    /// on roster lifecycle events). `supported` is the capability signal:
    /// false when pi-subagents isn't installed in the session.
    SubagentsList {
        supported: bool,
        agents: Vec<WireSubagent>,
    },
    /// One subagent's full transcript (response to `Action::GetSubagent`).
    /// Full substitution, same recovery pattern as `SessionHistory`;
    /// `running` tells the client to re-request while it streams live.
    SubagentTranscript {
        id: String,
        running: bool,
        truncated: bool,
        entries: Vec<WireSubagentEntry>,
    },
    /// Ephemeral UI notice (bridge → client): an extension's status message
    /// (e.g. `/planloop off` → "Plan-loop mode OFF.") mirrored out of the
    /// session as a toast. Never enters the LLM context or history replay.
    UiNotice {
        message: String,
        /// `info` | `warning` | `error`; defaults to `info`.
        #[serde(default = "default_notice_level")]
        level: String,
    },
    /// Error notification.
    Error { code: String, message: String },
    /// Bridge → client: sealed-box session established (sent plaintext,
    /// once, right after the key exchange; marks the connection sealed).
    KeyExchangeOk,
}

/// Default level for a `ui_notice` frame.
fn default_notice_level() -> String {
    "info".to_string()
}

/// One slash command (extension command, prompt template, or skill).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireCommand {
    /// Invokable name without the leading slash (may be suffixed, e.g. `review:1`).
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `extension` | `prompt` | `skill`.
    pub source: String,
}

/// One subagent in the roster (the subset of pi-subagents' `SubagentInfo`
/// the viewer needs — the bridge maps it, the client never sees the raw
/// event payload).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireSubagent {
    pub id: String,
    /// Agent type name. `type` is a Rust keyword — renamed on the wire.
    #[serde(rename = "type")]
    pub type_: String,
    pub description: String,
    /// pi-subagents status, passed through as-is:
    /// `running` | `queued` | `completed` | `error` | `stopped` | `aborted`.
    pub status: String,
    /// Nesting depth: a top-level agent is 1.
    pub depth: u32,
    /// Set for nested agents: the agent that spawned this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    /// Set for workflow agents: the workflow run that spawned this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// Epoch millis.
    pub started_at: u64,
    /// Epoch millis; absent while running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<u64>,
    /// Time so far (until `completed_at`).
    pub duration_ms: u64,
    #[serde(default)]
    pub tool_uses: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// True when the agent's Pi session file exists — the client may then
    /// request a full transcript via `Action::GetSubagent`.
    #[serde(default)]
    pub has_session_file: bool,
}

/// One entry of a subagent transcript (parsed from the agent's Pi session
/// JSONL, size-capped by the bridge).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireSubagentEntry {
    /// `user_text` | `agent_text` | `thinking` | `tool_call` |
    /// `tool_result` | `compaction`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Entry text: user/assistant text, thinking, tool result body, or the
    /// compaction summary. Already truncated by the bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Tool name (`tool_call` / `tool_result` entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Correlates a `tool_result` with its `tool_call`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Tool arguments (`tool_call` entries only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<serde_json::Value>,
    /// Tool failure message (`tool_result` entries only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A model entry for the picker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireModel {
    pub id: String,
    pub name: String,
    pub provider: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub context_window: Option<u64>,
}

/// Dispatch a `ct` payload from either direction (bridge parses both).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Inner {
    Client(ClientMsg),
    Agent(AgentMsg),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_message_roundtrip() {
        let m = ClientMsg::UserMessage {
            text: "hi".into(),
            images: Some(vec![WireImage {
                data: "AAEC".into(),
                mime: "image/png".into(),
            }]),
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains("\"type\":\"user_message\""));
        assert_eq!(serde_json::from_str::<ClientMsg>(&json).unwrap(), m);
    }

    #[test]
    fn thinking_level_roundtrip() {
        let m = AgentMsg::ThinkingLevel {
            level: "high".into(),
        };
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(json, r#"{"type":"thinking_level","level":"high"}"#);
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
    }

    #[test]
    fn thinking_chunk_roundtrip() {
        let m = AgentMsg::ThinkingChunk { delta: "hm".into() };
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(json, r#"{"type":"thinking_chunk","delta":"hm"}"#);
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
    }

    #[test]
    fn thinking_config_roundtrip() {
        let m = AgentMsg::ThinkingConfig {
            default_expanded: true,
        };
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(
            json,
            r#"{"type":"thinking_config","default_expanded":true}"#
        );
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
        // Missing field defaults to false (never expands by surprise).
        let bare: AgentMsg = serde_json::from_str(r#"{"type":"thinking_config"}"#).unwrap();
        assert_eq!(
            bare,
            AgentMsg::ThinkingConfig {
                default_expanded: false
            }
        );
    }

    #[test]
    fn tool_result_with_images_roundtrip() {
        let m = AgentMsg::ToolResult {
            tool_call_id: "tc1".into(),
            result: Some("done".into()),
            error: None,
            images: Some(vec![WireImage {
                data: "AAEC".into(),
                mime: "image/png".into(),
            }]),
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains("\"images\":[{\"data\":\"AAEC\",\"mime\":\"image/png\"}]"));
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
        // Text-only results omit the key entirely.
        let bare = AgentMsg::ToolResult {
            tool_call_id: "tc2".into(),
            result: None,
            error: Some("boom".into()),
            images: None,
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert!(!json.contains("images"));
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), bare);
    }

    #[test]
    fn agent_image_roundtrip() {
        let m = AgentMsg::AgentImage {
            tool_call_id: "tc1".into(),
            images: vec![
                WireImage {
                    data: "AAEC".into(),
                    mime: "image/png".into(),
                },
                WireImage {
                    data: "AAE=".into(),
                    mime: "image/jpeg".into(),
                },
            ],
            caption: Some("the chart".into()),
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.starts_with(r#"{"type":"agent_image","tool_call_id":"tc1""#));
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
        // Caption omitted when None; missing caption defaults to None.
        let bare = AgentMsg::AgentImage {
            tool_call_id: "tc2".into(),
            images: vec![],
            caption: None,
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert!(!json.contains("caption"));
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), bare);
    }

    #[test]
    fn agent_chunk_roundtrip() {
        let m = AgentMsg::AgentChunk {
            delta: "tok".into(),
        };
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(json, r#"{"type":"agent_chunk","delta":"tok"}"#);
    }

    #[test]
    fn action_roundtrip() {
        let a = Action::ModelSet {
            provider: "anthropic".into(),
            model_id: "claude-x".into(),
        };
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(
            json,
            r#"{"action":"model_set","provider":"anthropic","model_id":"claude-x"}"#
        );
        assert_eq!(serde_json::from_str::<Action>(&json).unwrap(), a);
    }

    #[test]
    fn run_command_action_roundtrip() {
        let a = Action::RunCommand {
            text: "/review:1 extra args".into(),
        };
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(
            json,
            r#"{"action":"run_command","text":"/review:1 extra args"}"#
        );
        assert_eq!(serde_json::from_str::<Action>(&json).unwrap(), a);
    }

    #[test]
    fn list_commands_action_roundtrip() {
        let a = Action::ListCommands;
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(json, r#"{"action":"list_commands"}"#);
        assert_eq!(serde_json::from_str::<Action>(&json).unwrap(), a);
    }

    #[test]
    fn commands_list_roundtrip() {
        let m = AgentMsg::CommandsList {
            commands: vec![
                WireCommand {
                    name: "review:1".into(),
                    description: Some("Review a file".into()),
                    source: "extension".into(),
                },
                WireCommand {
                    name: "deploy".into(),
                    description: None,
                    source: "prompt".into(),
                },
            ],
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.starts_with(r#"{"type":"commands_list""#));
        assert!(
            json.contains(
                r#"{"name":"review:1","description":"Review a file","source":"extension"}"#
            )
        );
        // description omitted when None
        assert!(json.contains(r#"{"name":"deploy","source":"prompt"}"#));
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
    }

    #[test]
    fn ui_notice_roundtrip() {
        let m = AgentMsg::UiNotice {
            message: "Plan-loop mode OFF.".into(),
            level: "warning".into(),
        };
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(
            json,
            r#"{"type":"ui_notice","message":"Plan-loop mode OFF.","level":"warning"}"#
        );
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
        // Missing level defaults to info.
        let bare: AgentMsg =
            serde_json::from_str(r#"{"type":"ui_notice","message":"hi"}"#).unwrap();
        assert_eq!(
            bare,
            AgentMsg::UiNotice {
                message: "hi".into(),
                level: "info".into()
            }
        );
    }

    #[test]
    fn list_subagents_actions_roundtrip() {
        let a = Action::ListSubagents;
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(json, r#"{"action":"list_subagents"}"#);
        assert_eq!(serde_json::from_str::<Action>(&json).unwrap(), a);
        let a = Action::GetSubagent { id: "agt_1".into() };
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(json, r#"{"action":"get_subagent","id":"agt_1"}"#);
        assert_eq!(serde_json::from_str::<Action>(&json).unwrap(), a);
    }

    #[test]
    fn subagents_list_roundtrip() {
        let m = AgentMsg::SubagentsList {
            supported: true,
            agents: vec![WireSubagent {
                id: "agt_1".into(),
                type_: "general-purpose".into(),
                description: "Explore the codebase".into(),
                status: "running".into(),
                depth: 1,
                parent_agent_id: None,
                workflow_id: None,
                started_at: 1_700_000_000_000,
                completed_at: None,
                duration_ms: 1234,
                tool_uses: 7,
                result: None,
                error: None,
                has_session_file: true,
            }],
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.starts_with(r#"{"type":"subagents_list","supported":true"#));
        // `type` rename + optional fields omitted when None.
        assert!(json.contains(r#""type":"general-purpose""#));
        assert!(!json.contains("parent_agent_id"));
        assert!(!json.contains("completed_at"));
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
        // Missing optionals default to None/0/false on the way back in.
        let bare: AgentMsg = serde_json::from_str(
            r#"{"type":"subagents_list","supported":false,"agents":[{"id":"a","type":"t","description":"","status":"completed","depth":1,"started_at":1,"duration_ms":0}]}"#,
        )
        .unwrap();
        assert_eq!(
            bare,
            AgentMsg::SubagentsList {
                supported: false,
                agents: vec![WireSubagent {
                    id: "a".into(),
                    type_: "t".into(),
                    description: String::new(),
                    status: "completed".into(),
                    depth: 1,
                    parent_agent_id: None,
                    workflow_id: None,
                    started_at: 1,
                    completed_at: None,
                    duration_ms: 0,
                    tool_uses: 0,
                    result: None,
                    error: None,
                    has_session_file: false,
                }],
            }
        );
    }

    #[test]
    fn subagent_transcript_roundtrip() {
        let m = AgentMsg::SubagentTranscript {
            id: "agt_1".into(),
            running: true,
            truncated: false,
            entries: vec![
                WireSubagentEntry {
                    kind: "user_text".into(),
                    text: Some("do the thing".into()),
                    tool: None,
                    tool_call_id: None,
                    args: None,
                    error: None,
                },
                WireSubagentEntry {
                    kind: "tool_call".into(),
                    text: None,
                    tool: Some("bash".into()),
                    tool_call_id: Some("tc1".into()),
                    args: Some(serde_json::json!({"command": "ls"})),
                    error: None,
                },
                WireSubagentEntry {
                    kind: "tool_result".into(),
                    text: Some("file.txt".into()),
                    tool: Some("bash".into()),
                    tool_call_id: Some("tc1".into()),
                    args: None,
                    error: None,
                },
            ],
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.starts_with(r#"{"type":"subagent_transcript","id":"agt_1""#));
        // Entry `type` rename; text omitted when None.
        assert!(json.contains(r#"{"type":"user_text","text":"do the thing"}"#));
        assert_eq!(serde_json::from_str::<AgentMsg>(&json).unwrap(), m);
    }

    #[test]
    fn untagged_inner_dispatch() {
        let inner: Inner = serde_json::from_str(r#"{"type":"cancel"}"#).unwrap();
        assert!(matches!(inner, Inner::Client(ClientMsg::Cancel)));
        let inner: Inner =
            serde_json::from_str(r#"{"type":"agent_done","aborted":false}"#).unwrap();
        assert!(matches!(inner, Inner::Agent(AgentMsg::AgentDone { .. })));
    }
}
