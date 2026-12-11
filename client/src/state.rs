//! Pure client state machine: connection/auth state, turn model, E2EE
//! session, and the frame handlers that turn wire frames into state
//! transitions plus outbound effects. No I/O — fully unit-testable on
//! native; the WASM app drives this from the WebSocket callbacks.

use pitether_protocol::frames::{Body, Control, RoomInfo, To};
use pitether_protocol::messages::{
    AgentMsg, ClientMsg, HistoryEvent, WireCommand, WireImage, WireModel, WireSubagent,
    WireSubagentEntry,
};
use pitether_protocol::sealed::{EphemeralKeyPair, SharedKey, seal};
use pitether_protocol::{Frame, Result as ProtoResult};
use serde_json::{Value, json};

/// Connection lifecycle as seen by the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}

/// Credentials + room info once the relay accepted us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthInfo {
    pub token: String,
    pub user: String,
    pub device_id: String,
    pub room: String,
}

/// One tool call inside a turn (display-only).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub tool: String,
    pub args: Value,
    pub result: Option<String>,
    pub error: Option<String>,
    pub done: bool,
    /// Image blocks produced by the call: either mirrored from the tool
    /// result (`tool_result.images`) or sent out-of-band by the bridge's
    /// `send_image` tool (`agent_image` frame). Empty for text-only calls.
    pub images: Vec<WireImage>,
    /// Caption for the `send_image` frame, when it carried one.
    pub caption: Option<String>,
}

impl ToolCall {
    pub fn is_complete(&self) -> bool {
        self.done
    }
}

/// One user prompt + everything the agent produced for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: String,
    pub user_text: String,
    pub images: Vec<WireImage>,
    /// Streamed thinking text (display-only; empty = the turn had none).
    pub thinking: String,
    pub assistant: String,
    pub tool_calls: Vec<ToolCall>,
    pub done: bool,
    pub aborted: bool,
}

/// An ephemeral UI notice from the bridge (an extension's status message,
/// e.g. `/planloop off` → "Plan-loop mode OFF."). Rendered as a toast;
/// never part of the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub message: String,
    /// `info` | `warning` | `error`.
    pub level: String,
}

/// The full chat/session state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Session {
    pub status: ConnStatus,
    pub auth: Option<AuthInfo>,
    pub turns: Vec<Turn>,
    /// Monotonic counter of applied `session_history` replays: the view
    /// layer watches it to jump to the latest message after a replay
    /// (session selection / reconnect / F5).
    pub history_applied: u64,
    /// Monotonic counter of transcript-affecting live frames (chunks,
    /// thinking, tool calls/results, done): the view layer watches it to
    /// keep the transcript pinned to the bottom while streaming, as long
    /// as follow mode is on (scroll near the bottom edge).
    pub stream_seq: u64,
    pub busy: bool,
    pub queued: u32,
    pub models: Vec<WireModel>,
    pub current_model: Option<String>,
    /// Slash commands (extensions / prompt templates / skills) of the
    /// connected session, refreshed on connect and every modal open.
    pub commands: Vec<WireCommand>,
    /// True once the bridge says pi-subagents is live in the session.
    pub subagents_supported: bool,
    /// The session's subagents roster (pushed on connect and on lifecycle
    /// events; refreshed on modal open).
    pub subagents: Vec<WireSubagent>,
    /// The agent whose transcript the viewer shows (None = roster list).
    pub subagent_selected: Option<String>,
    /// Full transcript of `subagent_selected` (full substitution per frame).
    pub subagent_transcript: Vec<WireSubagentEntry>,
    /// The bridge dropped entries from `subagent_transcript` (caps hit).
    pub subagent_transcript_truncated: bool,
    /// Whether `subagent_selected` is still running (drives the ~2s
    /// live-refresh re-request); set from each `subagent_transcript` frame.
    pub subagent_running: bool,
    pub thinking_level: Option<String>,
    /// Default expansion state for thinking blocks (`!hideThinkingBlock`
    /// from the bridge's `thinking_config`). Only the INITIAL state: every
    /// block stays toggleable. `false` until the config frame arrives.
    pub thinking_default_expanded: bool,
    /// True once this connection's key exchange completed (outbound sealed).
    pub sealed: bool,
    /// Room listing pushed by the relay (after auth and on demand).
    pub rooms: Vec<RoomInfo>,
    /// Room the user asked for (`?room=` URL param / picker / saved): joined
    /// as soon as the listing arrives, even without a bridge in it.
    pub preferred_room: Option<String>,
    /// Transient: a `join_room` for the persisted room was sent on token
    /// resume and its `RoomJoined` confirmation has not arrived yet. Until
    /// then the `Rooms` listing's "no move needed" branch must not request
    /// models/commands — those frames would route to the relay's default
    /// room (token resume always lands there), flashing a spurious
    /// `bridge_unavailable` banner and an empty transcript.
    pub pending_room_join: bool,
    pub last_error: Option<String>,
    /// The currently displayed UI notice toast (ephemeral: cleared on
    /// dismiss / auto-dismiss timer, never persisted or replayed).
    pub notice: Option<Notice>,
    /// Monotonic counter used to synthesize turn ids when the wire gives
    /// us none (deterministic — no RNG — so tests stay reproducible).
    pub id_seq: u64,
}

/// E2EE session state for the current connection.
#[derive(Debug, Clone, Default)]
pub struct E2eeState {
    shared: Option<SharedKey>,
    /// True between sending `client_key` and receiving `key_exchange_ok`.
    pub awaiting_ok: bool,
}

/// Things the app layer must do (send a frame, notify, persist...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// A fully-encoded wire frame to send over the socket.
    SendFrame(String),
    /// The turn finished — notify if the tab is hidden.
    NotifyDone { aborted: bool },
    /// A UI notice arrived — the toast renders from `session.notice`;
    /// this effect fires the browser notification when the tab is hidden.
    ShowNotice { message: String, level: String },
    /// Connection is ready (post key-exchange on v2): ask for the model list.
    RequestModels,
    /// Connection is ready: ask for the slash-command list.
    RequestCommands,
    /// Save these credentials for reconnects.
    PersistAuth(AuthInfo),
    /// Drop saved credentials (auth rejected).
    ClearAuth,
}

/// Reconnect backoff schedule (seconds), capped at the last entry.
pub const BACKOFF_SECS: [u64; 5] = [1, 2, 5, 10, 30];

/// Backoff delay for reconnect attempt number `attempt` (0-based).
pub fn backoff_delay(attempt: u32) -> std::time::Duration {
    let secs = BACKOFF_SECS
        .get(attempt as usize)
        .copied()
        .unwrap_or_else(|| BACKOFF_SECS[BACKOFF_SECS.len() - 1]);
    std::time::Duration::from_secs(secs)
}

impl Session {
    pub fn new_id(&mut self) -> String {
        self.id_seq += 1;
        format!("c{}", self.id_seq)
    }

    /// The turn streamed events belong to: matched by correlation id, else
    /// the most recent unfinished turn, else a fresh one.
    fn turn_for(&mut self, in_reply_to: Option<&str>) -> &mut Turn {
        if let Some(id) = in_reply_to
            && let Some(pos) = self.turns.iter().position(|t| t.id == id)
        {
            return &mut self.turns[pos];
        }
        if let Some(pos) = self.turns.iter().rposition(|t| !t.done) {
            return &mut self.turns[pos];
        }
        let id = self.new_id();
        self.turns.push(Turn {
            id,
            user_text: String::new(),
            images: Vec::new(),
            thinking: String::new(),
            assistant: String::new(),
            tool_calls: Vec::new(),
            done: false,
            aborted: false,
        });
        let last = self.turns.len() - 1;
        &mut self.turns[last]
    }
}

impl E2eeState {
    pub fn is_active(&self) -> bool {
        self.shared.is_some()
    }

    /// Drop the sealed session (the bridge restarted offering no key:
    /// fall back to plaintext both ways).
    pub fn reset(&mut self) {
        self.shared = None;
        self.awaiting_ok = false;
    }

    /// Start a sealed session: generate the ephemeral keypair, derive the
    /// shared secret from the bridge's (relay-vouched) pubkey, and return
    /// the encoded `client_key` control frame to send.
    pub fn begin(&mut self, bridge_pub_b64: &str) -> ProtoResult<String> {
        let pair = EphemeralKeyPair::generate();
        let pubkey = pair.public_b64();
        self.shared = Some(pair.exchange(bridge_pub_b64)?);
        self.awaiting_ok = true;
        let frame = Frame::control(&Control::ClientKey {
            client: String::new(), // relay fills the real client id
            pubkey,
        })?;
        pitether_protocol::encode_frame(&frame)
    }

    /// Seal an outbound `ct` payload, if a shared secret exists.
    pub fn seal_ct(&self, ct: &Value) -> ProtoResult<Value> {
        match &self.shared {
            Some(key) => {
                let plain = serde_json::to_vec(ct)?;
                Ok(Value::String(seal(key, &plain)?))
            }
            None => Ok(ct.clone()),
        }
    }

    /// Open an inbound sealed `ct`, if we hold a shared secret.
    pub fn open_ct(&self, ct: &Value) -> ProtoResult<Value> {
        if let Value::String(boxed) = ct {
            let key = self
                .shared
                .as_ref()
                .ok_or_else(|| pitether_protocol::Error::Crypto("sealed frame, no key".into()))?;
            let plain = pitether_protocol::sealed::open(key, boxed)?;
            return Ok(serde_json::from_slice(&plain)?);
        }
        Ok(ct.clone())
    }
}

/// The client driver: session + E2EE + reconnect bookkeeping.
#[derive(Debug, Default)]
pub struct Driver {
    pub session: Session,
    pub e2ee: E2eeState,
    /// Consecutive failed connects (resets on auth_ok).
    pub attempts: u32,
}

impl Driver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next_backoff(&self) -> std::time::Duration {
        backoff_delay(self.attempts)
    }

    pub fn on_connected(&mut self) {
        self.attempts = 0;
        self.session.status = ConnStatus::Connected;
    }

    /// A fresh socket means a fresh bridge session: drop the old key
    /// exchange state and re-seed the model picker.
    pub fn on_new_socket(&mut self) {
        self.e2ee = E2eeState::default();
        self.session.sealed = false;
    }

    pub fn on_disconnected(&mut self) {
        self.session.status = ConnStatus::Disconnected;
        self.attempts = self.attempts.saturating_add(1);
    }

    /// Build the `login` control frame.
    pub fn login_frame(&self, user: &str, password: &str, device_id: &str) -> ProtoResult<String> {
        let frame = Frame::control(&Control::Login {
            user: user.to_string(),
            password: password.to_string(),
            device_id: device_id.to_string(),
            version: pitether_protocol::PROTOCOL_V2,
        })?;
        pitether_protocol::encode_frame(&frame)
    }

    /// Seed saved credentials before the resume handshake (page reload).
    /// Without this `session.auth` stays `None`, the arriving `AuthOk`
    /// hits the no-auth branch, and the UI shows the login form even
    /// though the socket authenticates.
    pub fn resume_with(&mut self, auth: AuthInfo) {
        self.session.auth = Some(auth);
    }

    /// Build the `auth_token` control frame (reconnect with saved token).
    pub fn resume_frame(&self, token: &str, device_id: &str) -> ProtoResult<String> {
        let frame = Frame::control(&Control::AuthToken {
            token: token.to_string(),
            device_id: device_id.to_string(),
            version: pitether_protocol::PROTOCOL_V2,
        })?;
        pitether_protocol::encode_frame(&frame)
    }

    /// Build a `list_rooms` request frame.
    pub fn list_rooms_frame(&self) -> ProtoResult<String> {
        let frame = Frame::control(&Control::ListRooms)?;
        pitether_protocol::encode_frame(&frame)
    }

    /// Build a `join_room` frame: moves this connection into another room
    /// (rooms are independent sessions; no cross-room routing).
    pub fn join_room_frame(&self, room: &str) -> ProtoResult<String> {
        let frame = Frame::control(&Control::JoinRoom {
            room: room.to_string(),
        })?;
        pitether_protocol::encode_frame(&frame)
    }

    /// Encode + seal (when sealed) a routed message to the bridge,
    /// wrapping `ct` in the routing envelope.
    fn send_to_bridge(&mut self, ct: &Value, in_reply_to: Option<&str>) -> ProtoResult<String> {
        let id = self.session.new_id();
        self.send_envelope(id, ct, in_reply_to)
    }

    /// Like `send_to_bridge`, but with an explicit envelope id — the caller
    /// pre-allocated it (e.g. as a turn id) and events will correlate on it.
    fn send_with_id(&mut self, id: &str, ct: &Value) -> ProtoResult<String> {
        self.send_envelope(id.to_string(), ct, None)
    }

    fn send_envelope(
        &mut self,
        id: String,
        ct: &Value,
        in_reply_to: Option<&str>,
    ) -> ProtoResult<String> {
        let sealed = self.e2ee.seal_ct(ct)?;
        let body = Body {
            to: To::Bridge,
            from: None,
            id,
            in_reply_to: in_reply_to.map(str::to_string),
            ct: sealed,
        };
        let frame = Frame::msg(&body)?;
        pitether_protocol::encode_frame(&frame)
    }

    /// Compose a user prompt: records the turn, sends the frame.
    pub fn send_user_message(
        &mut self,
        text: &str,
        images: Vec<WireImage>,
    ) -> ProtoResult<Option<String>> {
        if text.is_empty() && images.is_empty() {
            return Ok(None);
        }
        let id = self.session.new_id();
        let turn_id = id.clone();
        self.session.turns.push(Turn {
            id: turn_id,
            user_text: text.to_string(),
            images: images.clone(),
            thinking: String::new(),
            assistant: String::new(),
            tool_calls: Vec::new(),
            done: false,
            aborted: false,
        });
        let ct = serde_json::to_value(ClientMsg::UserMessage {
            text: text.to_string(),
            images: if images.is_empty() {
                None
            } else {
                Some(images)
            },
        })?;
        Ok(Some(self.send_to_bridge(&ct, Some(&id))?))
    }

    /// Dispatch a slash-command line through the bridge's `run_command`
    /// action (Pi's command path — never plain text to the LLM). The turn
    /// is recorded up front with the envelope's id so streamed events
    /// (in_reply_to = that id) attach to it, exactly like a user message.
    pub fn send_run_command(&mut self, text: &str) -> ProtoResult<Option<String>> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let id = self.session.new_id();
        let ct = serde_json::to_value(ClientMsg::Action(
            pitether_protocol::messages::Action::RunCommand {
                text: text.to_string(),
            },
        ))?;
        let frame = self.send_with_id(&id, &ct)?;
        self.session.turns.push(Turn {
            id,
            user_text: text.to_string(),
            images: Vec::new(),
            thinking: String::new(),
            assistant: String::new(),
            tool_calls: Vec::new(),
            done: false,
            aborted: false,
        });
        Ok(Some(frame))
    }

    /// Ask for the subagents roster (modal open; the bridge also pushes
    /// one on connect and on lifecycle events).
    pub fn send_list_subagents(&mut self) -> ProtoResult<Option<String>> {
        let ct = serde_json::to_value(ClientMsg::Action(
            pitether_protocol::messages::Action::ListSubagents,
        ))?;
        Ok(Some(self.send_to_bridge(&ct, None)?))
    }

    /// Ask for one subagent's transcript (selection + ~2s live refresh
    /// while the agent is still running).
    pub fn send_get_subagent(&mut self, id: &str) -> ProtoResult<Option<String>> {
        let ct = serde_json::to_value(ClientMsg::Action(
            pitether_protocol::messages::Action::GetSubagent { id: id.to_string() },
        ))?;
        Ok(Some(self.send_to_bridge(&ct, None)?))
    }

    /// Drop all subagents viewer state (room switch).
    fn reset_subagents(&mut self) {
        self.session.subagents_supported = false;
        self.session.subagents.clear();
        self.clear_subagent_selection();
    }

    /// Drop the transcript view (selection change / modal close / swept
    /// agent), keeping the roster.
    pub fn clear_subagent_selection(&mut self) {
        self.session.subagent_selected = None;
        self.session.subagent_transcript.clear();
        self.session.subagent_transcript_truncated = false;
        self.session.subagent_running = false;
    }

    pub fn send_cancel(&mut self) -> ProtoResult<Option<String>> {
        let ct = serde_json::to_value(ClientMsg::Cancel)?;
        Ok(Some(self.send_to_bridge(&ct, None)?))
    }

    pub fn send_action(
        &mut self,
        action: pitether_protocol::messages::Action,
    ) -> ProtoResult<Option<String>> {
        let ct = serde_json::to_value(ClientMsg::Action(action))?;
        Ok(Some(self.send_to_bridge(&ct, None)?))
    }

    /// Feed one raw WebSocket text message into the state machine.
    pub fn handle_text(&mut self, raw: &str) -> Vec<Effect> {
        let frame = match pitether_protocol::decode_frame(raw) {
            Ok(f) => f,
            Err(e) => {
                self.session.last_error = Some(format!("bad frame: {e}"));
                return Vec::new();
            }
        };
        match frame.r#type.as_str() {
            "control" => match frame.as_control() {
                Ok(control) => self.handle_control(&control),
                Err(e) => {
                    self.session.last_error = Some(format!("bad control: {e}"));
                    Vec::new()
                }
            },
            "msg" => match frame.as_msg() {
                Ok(body) => self.handle_body(&body),
                Err(e) => {
                    self.session.last_error = Some(format!("bad msg: {e}"));
                    Vec::new()
                }
            },
            other => {
                self.session.last_error = Some(format!("unknown frame type {other}"));
                Vec::new()
            }
        }
    }

    fn handle_control(&mut self, control: &Control) -> Vec<Effect> {
        match control {
            Control::Token {
                token,
                user,
                device_id,
                room,
                bridge_x25519,
                ..
            } => {
                let auth = AuthInfo {
                    token: token.clone(),
                    user: user.clone(),
                    device_id: device_id.clone(),
                    room: room.clone(),
                };
                self.session.auth = Some(auth.clone());
                let mut effects = vec![Effect::PersistAuth(auth)];
                if let Some(pubkey) = bridge_x25519 {
                    effects.extend(self.begin_e2ee(pubkey));
                }
                // v1 (no bridge key): the relay pushes a `rooms` listing
                // right after `token`; model-list requests and any silent
                // room auto-join hang off that frame, so an empty initial
                // room never fires a doomed `list_models`.
                effects
            }
            Control::AuthOk {
                user,
                bridge_x25519,
                ..
            } => {
                let _ = user;
                match (self.session.auth.clone(), bridge_x25519) {
                    (Some(auth), Some(pubkey)) => {
                        let mut effects = self.begin_e2ee(pubkey);
                        effects.push(Effect::PersistAuth(auth.clone()));
                        if let Some(join) = self.rejoin_persisted_room(&auth) {
                            effects.push(join);
                        }
                        effects
                    }
                    // v1 resume: still "connected" — the status flip runs
                    // through PersistAuth, so never drop it here (this path
                    // hits whenever the client outpaces the bridge on a
                    // relay restart). RequestModels waits for the `rooms`
                    // listing the relay sends right after `auth_ok`.
                    (Some(auth), None) => {
                        let mut effects = vec![Effect::PersistAuth(auth.clone())];
                        if let Some(join) = self.rejoin_persisted_room(&auth) {
                            effects.push(join);
                        }
                        effects
                    }
                    (None, _) => Vec::new(),
                }
            }
            Control::ListRooms => match self.list_rooms_frame() {
                Ok(frame) => vec![Effect::SendFrame(frame)],
                Err(_) => Vec::new(),
            },
            Control::Rooms { rooms } => {
                self.session.rooms.clone_from(rooms);
                let target = auto_join_room(
                    &self.session.rooms,
                    self.session.auth.as_ref().map(|a| a.room.as_str()),
                    self.session.preferred_room.as_deref(),
                );
                match target {
                    Some(room) => match self.join_room_frame(&room) {
                        Ok(frame) => vec![Effect::SendFrame(frame)],
                        Err(_) => Vec::new(),
                    },
                    // Resume rejoin still in flight: request nothing — the
                    // frames would route to the default room. The `RoomJoined`
                    // the relay answers the join with re-requests both in the
                    // right room. (Any auto-join move above supersedes ours
                    // and its `RoomJoined` clears the flag.)
                    None if self.session.pending_room_join => Vec::new(),
                    // No move needed: if the current room has a plaintext
                    // (v1) bridge and no key exchange is in flight, the
                    // channel is up — ask for models.
                    None if self.current_room_has_bridge()
                        && !self.session.sealed
                        && !self.e2ee.awaiting_ok =>
                    {
                        vec![Effect::RequestModels, Effect::RequestCommands]
                    }
                    None => Vec::new(),
                }
            }
            Control::RoomJoined {
                room,
                bridge_x25519,
                ..
            } => {
                // A same-room rejoin (reconnect/resume) is NOT a fresh
                // room: the relay notifies the bridge at auth time, so the
                // bridge's replay + roster frames can land BEFORE this
                // control frame — wiping here would destroy exactly the
                // data that just arrived (the replay is the authoritative
                // full substitution either way). Only a genuine room change
                // invalidates local state, and E2EE is per-room.
                let same_room = self.session.auth.as_ref().is_some_and(|a| a.room == *room);
                if let Some(auth) = &mut self.session.auth {
                    auth.room = room.clone();
                }
                if !same_room {
                    self.session.turns.clear();
                    // Subagents are session-scoped too: the fresh bridge
                    // pushes its own roster on connect.
                    self.reset_subagents();
                }
                self.session.busy = false;
                self.session.queued = 0;
                // Commands belong to the old session: drop the stale list
                // (the fresh bridge re-sends its own on RequestCommands).
                self.session.commands.clear();
                self.session.pending_room_join = false;
                self.on_new_socket();
                let mut effects = match &self.session.auth {
                    Some(auth) => vec![Effect::PersistAuth(auth.clone())],
                    None => Vec::new(),
                };
                match bridge_x25519 {
                    Some(pubkey) => effects.extend(self.begin_e2ee(pubkey)),
                    None => {
                        effects.push(Effect::RequestModels);
                        effects.push(Effect::RequestCommands);
                    }
                }
                effects
            }
            Control::Error { code, message } => {
                self.session.last_error = Some(format!("{code}: {message}"));
                if code == "auth_failed" || code == "rate_limited" {
                    // Drop the session state too (not just the app-side
                    // effect): a rejected resume must fall back to the
                    // login form, which is gated on session.auth.
                    self.session.auth = None;
                    self.session.pending_room_join = false;
                    vec![Effect::ClearAuth]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Token resume drops the connection into the relay's default room
    /// (the resume frame carries no room), while the persisted auth records
    /// the room we were actually in — which may have the only bridge. Send
    /// an explicit `join_room` for it (the relay's handler is move/idempotent)
    /// and raise the pending flag so the `rooms` listing that arrives right
    /// after `auth_ok` does not fire requests into the default room.
    fn rejoin_persisted_room(&mut self, auth: &AuthInfo) -> Option<Effect> {
        match self.join_room_frame(&auth.room) {
            Ok(frame) => {
                self.session.pending_room_join = true;
                Some(Effect::SendFrame(frame))
            }
            Err(e) => {
                self.session.last_error = Some(format!("join_room failed: {e}"));
                None
            }
        }
    }

    /// Whether the room this connection currently sits in has a live bridge.
    fn current_room_has_bridge(&self) -> bool {
        let Some(auth) = &self.session.auth else {
            return false;
        };
        self.session
            .rooms
            .iter()
            .any(|r| r.name == auth.room && r.has_bridge)
    }

    fn begin_e2ee(&mut self, bridge_pub: &str) -> Vec<Effect> {
        match self.e2ee.begin(bridge_pub) {
            Ok(frame) => vec![Effect::SendFrame(frame)],
            Err(e) => {
                self.session.last_error = Some(format!("key exchange failed: {e}"));
                Vec::new()
            }
        }
    }

    fn handle_body(&mut self, body: &Body) -> Vec<Effect> {
        let rekey = self.rekey_if_bridge_restarted(body);
        let mut effects = self.handle_body_inner(body);
        effects.extend(rekey);
        effects
    }

    /// Plaintext arriving while sealed means the bridge restarted (e.g.
    /// Pi's `/reload` invalidated the old extension runner and a fresh
    /// instance reconnected): the `client_key` handshake is gone, so
    /// re-run the key exchange from the room listing's bridge pubkey —
    /// or fall back to plaintext both ways when the bridge offers no
    /// key (v1).
    fn rekey_if_bridge_restarted(&mut self, body: &Body) -> Vec<Effect> {
        if !self.session.sealed || matches!(body.ct, Value::String(_)) {
            return Vec::new();
        }
        let room = self.session.auth.as_ref().map(|a| a.room.as_str());
        let pubkey = room
            .and_then(|r| self.session.rooms.iter().find(|x| x.name == r))
            .and_then(|r| r.bridge_x25519.clone());
        match pubkey {
            Some(pubkey) => self.begin_e2ee(&pubkey),
            None => {
                self.session.sealed = false;
                self.e2ee.reset();
                Vec::new()
            }
        }
    }

    fn handle_body_inner(&mut self, body: &Body) -> Vec<Effect> {
        let ct = match self.e2ee.open_ct(&body.ct) {
            Ok(v) => v,
            Err(e) => {
                self.session.last_error = Some(format!("undecryptable frame: {e}"));
                return Vec::new();
            }
        };
        let msg: AgentMsg = match serde_json::from_value(ct) {
            Ok(m) => m,
            Err(e) => {
                self.session.last_error = Some(format!("unknown message: {e}"));
                return Vec::new();
            }
        };
        self.apply_agent_msg(msg, body.in_reply_to.as_deref())
    }

    fn apply_agent_msg(&mut self, msg: AgentMsg, in_reply_to: Option<&str>) -> Vec<Effect> {
        match msg {
            AgentMsg::AgentChunk { delta } => {
                self.session
                    .turn_for(in_reply_to)
                    .assistant
                    .push_str(&delta);
                self.session.stream_seq += 1;
                Vec::new()
            }
            AgentMsg::ThinkingChunk { delta } => {
                // Display-only: append to the current turn's thinking text,
                // same correlation rules as AgentChunk.
                self.session.turn_for(in_reply_to).thinking.push_str(&delta);
                self.session.stream_seq += 1;
                Vec::new()
            }
            AgentMsg::ThinkingConfig { default_expanded } => {
                // Sets the INITIAL expansion state for future thinking
                // blocks only; already-rendered blocks are untouched.
                self.session.thinking_default_expanded = default_expanded;
                Vec::new()
            }
            AgentMsg::ToolRequest {
                tool_call_id,
                tool,
                args,
            } => {
                let turn = self.session.turn_for(in_reply_to);
                turn.tool_calls.push(ToolCall {
                    id: tool_call_id,
                    tool,
                    args,
                    result: None,
                    error: None,
                    done: false,
                    images: Vec::new(),
                    caption: None,
                });
                self.session.stream_seq += 1;
                Vec::new()
            }
            AgentMsg::ToolResult {
                tool_call_id,
                result,
                error,
                images,
            } => {
                let turn = self.session.turn_for(in_reply_to);
                if let Some(tc) = turn
                    .tool_calls
                    .iter_mut()
                    .rev()
                    .find(|tc| tc.id == tool_call_id && !tc.done)
                {
                    tc.result = result;
                    tc.error = error;
                    tc.done = true;
                    // Only overwrite when the frame carries images: a
                    // `send_image` call's result is text-only and must not
                    // wipe the pixels its `agent_image` frame already
                    // attached (the two arrive out of order by design).
                    if let Some(imgs) = images {
                        tc.images = imgs;
                    }
                }
                self.session.stream_seq += 1;
                Vec::new()
            }
            AgentMsg::AgentImage {
                tool_call_id,
                images,
                caption,
            } => {
                let turn = self.session.turn_for(in_reply_to);
                // Correlated by tool call id; the bridge broadcasts this
                // DURING execute(), so the call is typically still running
                // — match by id regardless of `done`.
                if let Some(tc) = turn
                    .tool_calls
                    .iter_mut()
                    .rev()
                    .find(|tc| tc.id == tool_call_id)
                {
                    tc.images.extend(images);
                    if caption.is_some() {
                        tc.caption = caption;
                    }
                }
                // A tool call we've never seen (shouldn't happen: the
                // tool_request always precedes execution) is dropped
                // defensively rather than inventing a card for it.
                self.session.stream_seq += 1;
                Vec::new()
            }
            AgentMsg::AgentDone { aborted } => {
                if let Some(turn) = self.session.turns.iter_mut().rev().find(|t| !t.done) {
                    turn.done = true;
                    turn.aborted = aborted;
                }
                self.session.busy = false;
                self.session.stream_seq += 1;
                vec![Effect::NotifyDone { aborted }]
            }
            AgentMsg::BusyState { busy, queued } => {
                self.session.busy = busy;
                self.session.queued = queued;
                Vec::new()
            }
            AgentMsg::ThinkingLevel { level } => {
                // The picker must reflect the session's real level (set in
                // Pi's own UI, a model switch, or from another device) —
                // not silently default to "off".
                self.session.thinking_level = Some(level);
                Vec::new()
            }
            AgentMsg::SessionHistory { events, .. } => {
                apply_history(&mut self.session, &events);
                self.session.history_applied += 1;
                Vec::new()
            }
            AgentMsg::ModelsList { models, current } => {
                self.session.models = models;
                self.session.current_model = current;
                Vec::new()
            }
            AgentMsg::CommandsList { commands } => {
                self.session.commands = commands;
                Vec::new()
            }
            AgentMsg::SubagentsList { supported, agents } => {
                self.session.subagents_supported = supported;
                // A vanished selection (swept record) drops its transcript.
                let selected_gone = self
                    .session
                    .subagent_selected
                    .as_ref()
                    .is_some_and(|id| !agents.iter().any(|a| a.id == *id));
                self.session.subagents = agents;
                if selected_gone {
                    self.clear_subagent_selection();
                }
                Vec::new()
            }
            AgentMsg::SubagentTranscript {
                id,
                running,
                truncated,
                entries,
            } => {
                // Only the selected agent's transcript lands (a late reply
                // for a previous selection must not clobber the new one).
                if self.session.subagent_selected.as_deref() == Some(id.as_str()) {
                    self.session.subagent_transcript = entries;
                    self.session.subagent_transcript_truncated = truncated;
                    self.session.subagent_running = running;
                }
                Vec::new()
            }
            AgentMsg::UiNotice { message, level } => {
                self.session.notice = Some(Notice {
                    message: message.clone(),
                    level: level.clone(),
                });
                vec![Effect::ShowNotice { message, level }]
            }
            AgentMsg::ActionOk { action, data } => {
                match action.as_str() {
                    "thinking_set" => {
                        self.session.thinking_level = data
                            .as_ref()
                            .and_then(|d| d.get("level"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    // A new session wiped the bridge's history mirror; the
                    // client must drop its local transcript to stay in sync.
                    "new" => {
                        self.session.turns.clear();
                    }
                    _ => {}
                }
                Vec::new()
            }
            AgentMsg::ActionError { message, .. } => {
                self.session.last_error = Some(message);
                Vec::new()
            }
            AgentMsg::KeyExchangeOk => {
                self.e2ee.awaiting_ok = false;
                self.session.sealed = true;
                // Only now is the channel fully up: request the model and
                // slash-command lists.
                vec![Effect::RequestModels, Effect::RequestCommands]
            }
            AgentMsg::Error { code, message } => {
                self.session.last_error = Some(format!("{code}: {message}"));
                Vec::new()
            }
        }
    }
}

/// Decide whether the client should silently move rooms after the listing
/// arrives. Two rules, in order:
/// 1. An explicitly preferred room (`?room=` param / picker) different from
///    the current one wins — even when it is absent from the listing or has
///    no bridge in it (the user asked for it; the relay accepts joining
///    rooms no bridge has claimed yet).
/// 2. Otherwise, the single-Pi UX guard: when the initial room has NO
///    bridge but exactly one other room does, join it (bridges now derive
///    per-working-directory room names, so a plain `default` login would
///    otherwise sit in an empty room).
pub fn auto_join_room(
    rooms: &[RoomInfo],
    current: Option<&str>,
    preferred: Option<&str>,
) -> Option<String> {
    if let Some(pref) = preferred {
        // An explicit choice pins the room: no implicit moves on top of it.
        return (Some(pref) != current).then(|| pref.to_string());
    }
    let current_has_bridge =
        current.is_some_and(|cur| rooms.iter().any(|r| r.name == cur && r.has_bridge));
    if current_has_bridge {
        return None;
    }
    let with_bridge: Vec<&str> = rooms
        .iter()
        .filter(|r| r.has_bridge && Some(r.name.as_str()) != current)
        .map(|r| r.name.as_str())
        .collect();
    match with_bridge.as_slice() {
        [only] => Some((*only).to_string()),
        _ => None,
    }
}

/// Split a room listing for the session picker UI:
/// - **picker**: rooms with a live bridge, PLUS the current room even when
///   it is offline (the user never loses sight of where they are);
/// - **closed**: offline rooms other than the current one.
///
/// Both lists are ordered by most recent first (`last_seen` descending —
/// connect time for live rooms, disconnect time for closed ones), ties
/// broken by name ascending so the ordering is deterministic.
pub fn split_rooms(rooms: &[RoomInfo], current: Option<&str>) -> (Vec<RoomInfo>, Vec<RoomInfo>) {
    fn is_current(r: &RoomInfo, current: Option<&str>) -> bool {
        Some(r.name.as_str()) == current
    }
    let mut picker: Vec<RoomInfo> = rooms
        .iter()
        .filter(|r| r.has_bridge || is_current(r, current))
        .cloned()
        .collect();
    let mut closed: Vec<RoomInfo> = rooms
        .iter()
        .filter(|r| !r.has_bridge && !is_current(r, current))
        .cloned()
        .collect();
    let by_recency = |a: &RoomInfo, b: &RoomInfo| {
        b.last_seen
            .cmp(&a.last_seen)
            .then_with(|| a.name.cmp(&b.name))
    };
    picker.sort_by(by_recency);
    closed.sort_by(by_recency);
    (picker, closed)
}

/// Case-insensitive substring filter on command names — the modal
/// dropdown autocompletes while the user types. Matches the FIRST token
/// only (a leading `/` is ignored), so a half-typed command line with
/// args ("/rev please") still filters down to `/review:1`.
pub fn filter_commands(commands: &[WireCommand], query: &str) -> Vec<WireCommand> {
    let q = query
        .trim()
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if q.is_empty() {
        return commands.to_vec();
    }
    commands
        .iter()
        .filter(|c| c.name.to_lowercase().contains(&q))
        .cloned()
        .collect()
}

/// Rebuild the transcript from a `session_history` replay — full
/// substitution: whatever was there is replaced, exactly.
pub fn apply_history(session: &mut Session, events: &[HistoryEvent]) {
    let mut turns: Vec<Turn> = Vec::new();
    for ev in events {
        match ev.kind.as_str() {
            "user_message" => {
                let text = ev
                    .payload
                    .get("data")
                    .and_then(|d| d.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                // Attachments ride in the echo's `data.images` (wire form
                // `{data, mime}`); replays without the key simply rebuild
                // text-only turns. Malformed entries are skipped.
                let images = ev
                    .payload
                    .get("data")
                    .and_then(|d| d.get("images"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| serde_json::from_value::<WireImage>(v.clone()).ok())
                            .collect()
                    })
                    .unwrap_or_default();
                turns.push(Turn {
                    // User-message replay events carry no `in_reply_to`
                    // (the bridge records the user echo without one), so a
                    // bare `unwrap_or_default()` would hand EVERY replayed
                    // turn the same empty-string id — and the transcript's
                    // keyed `For` (app.rs TurnList) collapses duplicate
                    // keys to a single turn. Fall back to a unique
                    // positional id instead.
                    id: ev
                        .in_reply_to
                        .clone()
                        .unwrap_or_else(|| format!("replay-{}", turns.len())),
                    user_text: text,
                    images,
                    thinking: String::new(),
                    assistant: String::new(),
                    tool_calls: Vec::new(),
                    done: true,
                    aborted: false,
                });
            }
            "thinking" => {
                // Full substitution per replayed turn: `turns` is rebuilt
                // from scratch, so appending the (complete) recorded text
                // here is idempotent with the live stream — and keeps every
                // thinking block when a turn had several assistant messages.
                let text = ev
                    .payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(turn) = turns.last_mut() {
                    turn.thinking.push_str(text);
                }
            }
            "agent_message" => {
                let delta = ev
                    .payload
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(turn) = turns.last_mut() {
                    turn.assistant.push_str(delta);
                }
            }
            "tool_request" => {
                // Mirror of the live ToolRequest handling: without this
                // arm, replayed transcripts showed no tool cards at all
                // (and the tool_result below had nothing to pair with).
                if let Some(turn) = turns.last_mut() {
                    turn.tool_calls.push(ToolCall {
                        id: ev
                            .payload
                            .get("tool_call_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        tool: ev
                            .payload
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        args: ev.payload.get("args").cloned().unwrap_or(Value::Null),
                        result: None,
                        error: None,
                        done: false,
                        images: Vec::new(),
                        caption: None,
                    });
                }
            }
            "tool_result" => {
                let id = ev.payload.get("tool_call_id").and_then(Value::as_str);
                let result = ev
                    .payload
                    .get("result")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let error = ev
                    .payload
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                // Mirrors the live arm: only overwrite images when the
                // recorded result carries them, so a text-only result
                // never wipes an `agent_image` attachment.
                let images = ev
                    .payload
                    .get("images")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| serde_json::from_value::<WireImage>(v.clone()).ok())
                            .collect::<Vec<WireImage>>()
                    });
                if let (Some(turn), Some(id)) = (turns.last_mut(), id)
                    && let Some(tc) = turn.tool_calls.iter_mut().rev().find(|tc| tc.id == id)
                {
                    tc.result = result;
                    tc.error = error;
                    tc.done = true;
                    if let Some(imgs) = images {
                        tc.images = imgs;
                    }
                }
            }
            "agent_image" => {
                // Mirror of the live AgentImage arm: attach to the tool
                // call the bridge correlated the image with.
                let id = ev.payload.get("tool_call_id").and_then(Value::as_str);
                let images = ev
                    .payload
                    .get("images")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| serde_json::from_value::<WireImage>(v.clone()).ok())
                            .collect::<Vec<WireImage>>()
                    })
                    .unwrap_or_default();
                let caption = ev
                    .payload
                    .get("caption")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let (Some(turn), Some(id)) = (turns.last_mut(), id)
                    && let Some(tc) = turn.tool_calls.iter_mut().rev().find(|tc| tc.id == id)
                {
                    tc.images.extend(images);
                    if caption.is_some() {
                        tc.caption = caption;
                    }
                }
            }
            _ => {}
        }
    }
    session.turns = turns;
}

/// One renderable block of a subagent transcript: tool results are folded
/// back into their `tool_call` (paired by id) so the UI can reuse the main
/// transcript's `ToolCallCard`.
#[derive(Debug, Clone, PartialEq)]
pub enum SubagentBlock {
    UserText(String),
    AgentText(String),
    Thinking(String),
    ToolCall(ToolCall),
    Compaction(Option<String>),
}

/// Group raw transcript entries into render blocks (pure, unit-testable).
pub fn group_subagent_entries(entries: &[WireSubagentEntry]) -> Vec<SubagentBlock> {
    let mut blocks: Vec<SubagentBlock> = Vec::new();
    let mut tool_index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for e in entries {
        match e.kind.as_str() {
            "user_text" => blocks.push(SubagentBlock::UserText(e.text.clone().unwrap_or_default())),
            "agent_text" => {
                blocks.push(SubagentBlock::AgentText(e.text.clone().unwrap_or_default()))
            }
            "thinking" => blocks.push(SubagentBlock::Thinking(e.text.clone().unwrap_or_default())),
            "tool_call" => {
                let tc = ToolCall {
                    id: e.tool_call_id.clone().unwrap_or_default(),
                    tool: e.tool.clone().unwrap_or_default(),
                    args: e.args.clone().unwrap_or(Value::Null),
                    result: None,
                    error: None,
                    done: false,
                    // Subagent transcripts carry no image blocks (the
                    // wire shape has none); keep the shape uniform.
                    images: Vec::new(),
                    caption: None,
                };
                if !tc.id.is_empty() {
                    tool_index.insert(tc.id.clone(), blocks.len());
                }
                blocks.push(SubagentBlock::ToolCall(tc));
            }
            "tool_result" => {
                let result = e.text.clone();
                let error = e.error.clone();
                let paired = e
                    .tool_call_id
                    .as_deref()
                    .and_then(|id| tool_index.get(id).copied())
                    .and_then(|i| blocks.get_mut(i));
                match paired {
                    Some(SubagentBlock::ToolCall(tc)) => {
                        tc.result = result;
                        tc.error = error;
                        tc.done = true;
                    }
                    // Unpaired (e.g. its call was dropped by a cap): show
                    // it as a completed, nameless call.
                    _ => blocks.push(SubagentBlock::ToolCall(ToolCall {
                        id: e.tool_call_id.clone().unwrap_or_default(),
                        tool: e.tool.clone().unwrap_or_default(),
                        args: Value::Null,
                        result,
                        error,
                        done: true,
                        images: Vec::new(),
                        caption: None,
                    })),
                }
            }
            "compaction" => blocks.push(SubagentBlock::Compaction(e.text.clone())),
            _ => {}
        }
    }
    blocks
}

/// Render assistant markdown to sanitized HTML.
pub fn render_markdown(md: &str) -> String {
    use pulldown_cmark::{Options, Parser, html};
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH);
    let parser = Parser::new_ext(md, options);
    let mut raw = String::new();
    html::push_html(&mut raw, parser);
    let mut config = ammonia::Builder::new();
    config.link_rel(Some("noopener noreferrer"));
    config.clean(&raw).to_string()
}

/// One line of a unified diff for the edit view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Context,
    Added,
    Removed,
}

/// Line diff between old and new text (for edit tool calls).
pub fn render_diff(old: &str, new: &str) -> Vec<DiffLine> {
    use similar::{ChangeTag, TextDiff};
    let diff = TextDiff::from_lines(old, new);
    let mut out = Vec::new();
    for change in diff.iter_all_changes() {
        let kind = match change.tag() {
            ChangeTag::Equal => DiffKind::Context,
            ChangeTag::Insert => DiffKind::Added,
            ChangeTag::Delete => DiffKind::Removed,
        };
        out.push(DiffLine {
            kind,
            text: change.value().trim_end_matches('\n').to_string(),
        });
    }
    out
}

/// Extract (old, new) pairs from an edit-tool `args` payload, if present.
/// Pi's edit tool uses `{ path, edits: [{ oldText, newText }] }`; the write
/// tool uses `{ path, content }` (rendered as pure additions against empty).
pub fn diff_pairs_from_args(tool: &str, args: &Value) -> Vec<(String, String)> {
    if tool == "edit" || tool == "Edit" {
        args.get("edits")
            .and_then(Value::as_array)
            .map(|edits| {
                edits
                    .iter()
                    .filter_map(|e| {
                        let old = e.get("oldText").and_then(Value::as_str)?;
                        let new = e.get("newText").and_then(Value::as_str)?;
                        Some((old.to_string(), new.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else if (tool == "write" || tool == "Write")
        && let Some(content) = args.get("content").and_then(Value::as_str)
    {
        vec![(String::new(), content.to_string())]
    } else {
        Vec::new()
    }
}

/// Decoded byte length of a base64 string (no padding games needed for the
/// client-side cap check).
pub fn decoded_b64_len(b64: &str) -> usize {
    let padding = b64.ends_with("==") as usize + b64.ends_with('=') as usize;
    (b64.len() * 3) / 4 - padding.min(2)
}

/// Client-side mirror of the bridge's strict image validation: reject early
/// so the user sees why, instead of a round-trip error.
pub fn validate_attachment(mime: &str, data_b64: &str) -> std::result::Result<(), String> {
    if !pitether_protocol::IMAGE_MIME_WHITELIST.contains(&mime) {
        return Err(format!("unsupported image type: {mime}"));
    }
    if data_b64.is_empty() {
        return Err("empty image data".into());
    }
    if data_b64.starts_with("data:") {
        return Err("image data must be raw base64".into());
    }
    if decoded_b64_len(data_b64) > pitether_protocol::MAX_IMAGE_BYTES {
        return Err(format!(
            "image exceeds {} bytes",
            pitether_protocol::MAX_IMAGE_BYTES
        ));
    }
    Ok(())
}

/// Pretty-print tool args for the collapsible detail view.
pub fn format_args(args: &Value) -> String {
    serde_json::to_string_pretty(args).unwrap_or_else(|_| json!(args).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitether_protocol::messages::Action;
    use pitether_protocol::sealed::X25519KeyPair;

    /// Encode a bridge → client msg frame (optionally sealed with the
    /// "bridge" side of a keypair).
    fn bridge_frame(
        id: &str,
        in_reply_to: Option<&str>,
        ct: &Value,
        key: Option<&SharedKey>,
    ) -> String {
        let ct_value = match key {
            Some(k) => Value::String(seal(k, &serde_json::to_vec(ct).unwrap()).unwrap()),
            None => ct.clone(),
        };
        let body = Body {
            to: To::Client("me".into()),
            from: Some("bridge".into()),
            id: id.into(),
            in_reply_to: in_reply_to.map(Into::into),
            ct: ct_value,
        };
        pitether_protocol::encode_frame(&Frame::msg(&body).unwrap()).unwrap()
    }

    fn chunk(delta: &str) -> Value {
        json!({"type": "agent_chunk", "delta": delta})
    }

    fn thinking_chunk(delta: &str) -> Value {
        json!({"type": "thinking_chunk", "delta": delta})
    }

    #[test]
    fn backoff_schedule() {
        assert_eq!(backoff_delay(0).as_secs(), 1);
        assert_eq!(backoff_delay(1).as_secs(), 2);
        assert_eq!(backoff_delay(2).as_secs(), 5);
        assert_eq!(backoff_delay(3).as_secs(), 10);
        assert_eq!(backoff_delay(4).as_secs(), 30);
        assert_eq!(backoff_delay(99).as_secs(), 30);
    }

    #[test]
    fn user_message_records_turn_and_encodes_frame() {
        let mut d = Driver::new();
        let frame = d.send_user_message("hello", vec![]).unwrap().unwrap();
        assert_eq!(d.session.turns.len(), 1);
        assert_eq!(d.session.turns[0].user_text, "hello");
        let parsed = pitether_protocol::decode_frame(&frame).unwrap();
        let body = parsed.as_msg().unwrap();
        assert_eq!(body.to, To::Bridge);
        assert!(body.ct.get("text").is_some());
    }

    #[test]
    fn chunks_attach_by_correlation_then_fallback_to_last_open_turn() {
        let mut d = Driver::new();
        let frame = d.send_user_message("q", vec![]).unwrap().unwrap();
        let turn_id = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap()
            .id;
        d.handle_text(&bridge_frame("e1", Some(&turn_id), &chunk("Hel"), None));
        d.handle_text(&bridge_frame("e2", None, &chunk("lo!"), None));
        assert_eq!(d.session.turns.len(), 1);
        assert_eq!(d.session.turns[0].assistant, "Hello!");
    }

    #[test]
    fn tool_request_result_pairing() {
        let mut d = Driver::new();
        d.handle_text(&bridge_frame(
            "t1",
            None,
            &json!({"type":"tool_request","tool_call_id":"tc1","tool":"bash","args":{"command":"ls"}}),
            None,
        ));
        d.handle_text(&bridge_frame(
            "t2",
            None,
            &json!({"type":"tool_result","tool_call_id":"tc1","result":"file.txt"}),
            None,
        ));
        let turn = &d.session.turns[0];
        assert_eq!(turn.tool_calls.len(), 1);
        assert!(turn.tool_calls[0].is_complete());
        assert_eq!(turn.tool_calls[0].result.as_deref(), Some("file.txt"));
    }

    /// `agent_image` frames attach their pixels (and caption) to the tool
    /// call they correlate with — including while the call is still
    /// running (the bridge broadcasts during `execute`). A follow-up
    /// text-only `tool_result` must NOT wipe them: `send_image` results
    /// carry no images by design, and the two frames race by design.
    #[test]
    fn agent_image_attaches_to_tool_call_and_survives_text_result() {
        let mut d = Driver::new();
        d.handle_text(&bridge_frame(
            "a1",
            None,
            &json!({"type":"tool_request","tool_call_id":"tc1","tool":"send_image","args":{"path":"/tmp/x.png"}}),
            None,
        ));
        d.handle_text(&bridge_frame(
            "a2",
            None,
            &json!({"type":"agent_image","tool_call_id":"tc1",
                    "images":[{"data":"AAEC","mime":"image/png"}],"caption":"the chart"}),
            None,
        ));
        // Still running: image is attached, call not done.
        assert_eq!(d.session.turns[0].tool_calls[0].images.len(), 1);
        assert_eq!(
            d.session.turns[0].tool_calls[0].caption.as_deref(),
            Some("the chart")
        );
        assert!(!d.session.turns[0].tool_calls[0].is_complete());
        d.handle_text(&bridge_frame(
            "a3",
            None,
            &json!({"type":"tool_result","tool_call_id":"tc1","result":"image sent"}),
            None,
        ));
        let tc = &d.session.turns[0].tool_calls[0];
        assert!(tc.is_complete());
        assert_eq!(
            tc.images.len(),
            1,
            "text-only result must not wipe agent_image pixels"
        );
        assert_eq!(tc.caption.as_deref(), Some("the chart"));
    }

    /// Passive mirroring: a `tool_result` carrying `images` fills the tool
    /// call's image list (e.g. codemode-generated picture books).
    #[test]
    fn tool_result_carries_images() {
        let mut d = Driver::new();
        d.handle_text(&bridge_frame(
            "m1",
            None,
            &json!({"type":"tool_request","tool_call_id":"tc9","tool":"codemode","args":{}}),
            None,
        ));
        d.handle_text(&bridge_frame(
            "m2",
            None,
            &json!({"type":"tool_result","tool_call_id":"tc9","result":"ok",
                    "images":[{"data":"AAE=","mime":"image/jpeg"}]}),
            None,
        ));
        let tc = &d.session.turns[0].tool_calls[0];
        assert_eq!(tc.images.len(), 1);
        assert_eq!(tc.images[0].mime, "image/jpeg");
        assert!(tc.caption.is_none());
    }

    /// Replay parity: `agent_image` and image-carrying `tool_result`
    /// history events rebuild the same tool-call state the live frames
    /// produce (and a text-only result after an agent_image stays a no-op).
    #[test]
    fn apply_history_rebuilds_tool_images() {
        let mut d = Driver::new();
        let events = vec![
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: None,
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"plot it"}}),
            },
            HistoryEvent {
                kind: "tool_request".into(),
                in_reply_to: Some("t1".into()),
                payload: json!({"type":"tool_request","tool_call_id":"tc1","tool":"send_image","args":{"path":"/tmp/x.png"}}),
            },
            HistoryEvent {
                kind: "agent_image".into(),
                in_reply_to: Some("t1".into()),
                payload: json!({"type":"agent_image","tool_call_id":"tc1",
                                "images":[{"data":"AAEC","mime":"image/png"}],"caption":"the chart"}),
            },
            HistoryEvent {
                kind: "tool_result".into(),
                in_reply_to: Some("t1".into()),
                payload: json!({"type":"tool_result","tool_call_id":"tc1","result":"image sent"}),
            },
        ];
        d.handle_text(&bridge_frame(
            "h1",
            None,
            &json!({"type":"session_history","events":events,"truncated":false}),
            None,
        ));
        let tc = &d.session.turns[0].tool_calls[0];
        assert_eq!(tc.images.len(), 1);
        assert_eq!(tc.images[0].data, "AAEC");
        assert_eq!(tc.caption.as_deref(), Some("the chart"));
        assert!(tc.is_complete());
    }

    #[test]
    fn agent_done_closes_turn_and_notifies() {
        let mut d = Driver::new();
        d.session.busy = true;
        d.handle_text(&bridge_frame("d0", None, &chunk("working…"), None));
        let effects = d.handle_text(&bridge_frame(
            "d1",
            None,
            &json!({"type":"agent_done","aborted":false}),
            None,
        ));
        assert_eq!(effects, vec![Effect::NotifyDone { aborted: false }]);
        assert!(d.session.turns[0].done);
        assert!(!d.session.busy);
    }

    #[test]
    fn thinking_level_frame_updates_session_state() {
        let mut d = Driver::new();
        // Regression: without this frame the picker defaulted to "off"
        // even when the Pi session ran at a higher thinking level.
        assert_eq!(d.session.thinking_level, None);
        d.handle_text(&bridge_frame(
            "t1",
            None,
            &json!({"type":"thinking_level","level":"high"}),
            None,
        ));
        assert_eq!(d.session.thinking_level.as_deref(), Some("high"));
        // A later change (e.g. model switch clamping to off) also lands.
        d.handle_text(&bridge_frame(
            "t2",
            None,
            &json!({"type":"thinking_level","level":"off"}),
            None,
        ));
        assert_eq!(d.session.thinking_level.as_deref(), Some("off"));
    }

    #[test]
    fn thinking_chunks_accumulate_and_interleave_with_text_and_tools() {
        let mut d = Driver::new();
        let frame = d.send_user_message("q", vec![]).unwrap().unwrap();
        let turn_id = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap()
            .id;
        // Thinking streams first, then text, then a tool call, then more
        // thinking/text for the same turn — all on the same correlation id
        // (fallback: last open turn).
        d.handle_text(&bridge_frame(
            "k1",
            Some(&turn_id),
            &thinking_chunk("let me "),
            None,
        ));
        d.handle_text(&bridge_frame("k2", None, &chunk("answer"), None));
        d.handle_text(&bridge_frame(
            "k3",
            None,
            &json!({"type":"tool_request","tool_call_id":"tc1","tool":"bash","args":{}}),
            None,
        ));
        d.handle_text(&bridge_frame("k4", None, &thinking_chunk("now done"), None));
        let turn = &d.session.turns[0];
        assert_eq!(turn.thinking, "let me now done");
        assert_eq!(turn.assistant, "answer");
        assert_eq!(turn.tool_calls.len(), 1);
        // A done turn closes correlation; a fresh thinking chunk without an
        // id lands on the newest open turn (none here: new turn).
        d.handle_text(&bridge_frame(
            "k5",
            None,
            &json!({"type":"agent_done","aborted":false}),
            None,
        ));
        d.handle_text(&bridge_frame("k6", None, &thinking_chunk("late"), None));
        assert_eq!(d.session.turns.len(), 2);
        assert_eq!(d.session.turns[1].thinking, "late");
    }

    #[test]
    fn thinking_config_stores_default_expanded() {
        let mut d = Driver::new();
        // Default before the config frame arrives: collapsed.
        assert!(!d.session.thinking_default_expanded);
        d.handle_text(&bridge_frame(
            "c1",
            None,
            &json!({"type":"thinking_config","default_expanded":true}),
            None,
        ));
        assert!(d.session.thinking_default_expanded);
        // hideThinkingBlock=true on the owner's Pi -> start collapsed.
        d.handle_text(&bridge_frame(
            "c2",
            None,
            &json!({"type":"thinking_config","default_expanded":false}),
            None,
        ));
        assert!(!d.session.thinking_default_expanded);
    }

    #[test]
    fn history_replay_restores_thinking_and_is_idempotent() {
        let mut d = Driver::new();
        // Live state first (partially streamed), then a full replay must
        // substitute it — never duplicate it.
        d.send_user_message("q", vec![]).unwrap();
        d.handle_text(&bridge_frame("h0", None, &thinking_chunk("partial"), None));
        let events = vec![
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: Some("m1".into()),
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"q"}}),
            },
            HistoryEvent {
                kind: "thinking".into(),
                in_reply_to: Some("m1".into()),
                payload: json!({"type":"thinking","text":"full thought"}),
            },
            HistoryEvent {
                kind: "agent_message".into(),
                in_reply_to: Some("m1".into()),
                payload: chunk("answer"),
            },
        ];
        let frame = bridge_frame(
            "h1",
            None,
            &json!({"type":"session_history","events":events,"truncated":false}),
            None,
        );
        d.handle_text(&frame);
        assert_eq!(d.session.turns.len(), 1);
        assert_eq!(d.session.turns[0].thinking, "full thought");
        assert_eq!(d.session.turns[0].assistant, "answer");
        // Replaying the same history again substitutes, not appends.
        d.handle_text(&frame);
        assert_eq!(d.session.turns[0].thinking, "full thought");
        assert_eq!(d.session.turns[0].assistant, "answer");
    }

    #[test]
    fn room_switch_drops_streamed_thinking() {
        let mut d = Driver::new();
        d.session.auth = Some(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
        });
        d.send_user_message("q", vec![]).unwrap();
        d.handle_text(&bridge_frame(
            "s1",
            None,
            &thinking_chunk("secret musing"),
            None,
        ));
        assert_eq!(d.session.turns[0].thinking, "secret musing");
        let joined = Frame::control(&Control::RoomJoined {
            room: "other".into(),
            bridge_x25519: None,
            version: 1,
        })
        .unwrap();
        d.handle_text(&pitether_protocol::encode_frame(&joined).unwrap());
        assert!(
            d.session.turns.is_empty(),
            "fresh room replays its own history"
        );
    }

    #[test]
    fn thinking_set_action_ok_records_level() {
        let mut d = Driver::new();
        d.handle_text(&bridge_frame(
            "t3",
            None,
            &json!({"type":"action_ok","action":"thinking_set","data":{"level":"medium"}}),
            None,
        ));
        assert_eq!(d.session.thinking_level.as_deref(), Some("medium"));
    }

    #[test]
    fn busy_state_mirrors() {
        let mut d = Driver::new();
        d.handle_text(&bridge_frame(
            "b1",
            None,
            &json!({"type":"busy_state","busy":true,"queued":2}),
            None,
        ));
        assert!(d.session.busy);
        assert_eq!(d.session.queued, 2);
    }

    #[test]
    fn session_history_full_substitution() {
        let mut d = Driver::new();
        d.send_user_message("stale", vec![]).unwrap();
        let events = vec![
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: Some("m1".into()),
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"first"}}),
            },
            HistoryEvent {
                kind: "agent_message".into(),
                in_reply_to: Some("m1".into()),
                payload: chunk("Hello "),
            },
            HistoryEvent {
                kind: "agent_message".into(),
                in_reply_to: Some("m1".into()),
                payload: chunk("there"),
            },
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: Some("m2".into()),
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"second"}}),
            },
        ];
        let frame = bridge_frame(
            "h1",
            None,
            &json!({"type":"session_history","events":events,"truncated":false}),
            None,
        );
        d.handle_text(&frame);
        assert_eq!(d.session.turns.len(), 2);
        assert_eq!(d.session.turns[0].user_text, "first");
        assert_eq!(d.session.turns[0].assistant, "Hello there");
        assert_eq!(d.session.turns[1].user_text, "second");
        // Ids come from `in_reply_to` when present.
        assert_eq!(d.session.turns[0].id, "m1");
        assert_eq!(d.session.turns[1].id, "m2");
        assert_eq!(d.session.history_applied, 1);
        // Replaying the same history again substitutes, not appends — and
        // ticks the replay counter once more (the view layer jumps to the
        // bottom on every tick).
        d.handle_text(&frame);
        assert_eq!(d.session.turns.len(), 2);
        assert_eq!(d.session.turns[1].assistant, "");
        assert_eq!(d.session.history_applied, 2);
    }

    /// Regression: the bridge's user-echo replay events carry no
    /// `in_reply_to` (neither the live path nor the history seeder
    /// attaches one), so `apply_history` must hand each turn a unique
    /// id — otherwise every replayed turn shares the empty-string key
    /// and the transcript's keyed `For` collapses them to one card.
    #[test]
    fn apply_history_replay_turns_get_unique_ids() {
        let mut d = Driver::new();
        let events = vec![
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: None,
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"first"}}),
            },
            HistoryEvent {
                kind: "agent_message".into(),
                in_reply_to: None,
                payload: chunk("one"),
            },
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: None,
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"second"}}),
            },
            HistoryEvent {
                kind: "agent_message".into(),
                in_reply_to: None,
                payload: chunk("two"),
            },
        ];
        d.handle_text(&bridge_frame(
            "h1",
            None,
            &json!({"type":"session_history","events":events,"truncated":false}),
            None,
        ));
        assert_eq!(d.session.turns.len(), 2);
        let ids: Vec<&str> = d.session.turns.iter().map(|t| t.id.as_str()).collect();
        assert_ne!(ids[0], ids[1]);
        assert!(ids.iter().all(|id| !id.is_empty()));
        assert_eq!(d.session.turns[0].user_text, "first");
        assert_eq!(d.session.turns[0].assistant, "one");
        assert_eq!(d.session.turns[1].user_text, "second");
        assert_eq!(d.session.turns[1].assistant, "two");
    }

    /// Regression: image attachments must survive reconnects — the bridge
    /// records them in the user echo (`data.images`), and the replay has to
    /// rebuild them or the transcript silently loses every attachment.
    #[test]
    fn apply_history_rebuilds_image_attachments() {
        let mut d = Driver::new();
        let events = vec![
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: None,
                payload: json!({"type":"action_ok","action":"user_echo","data":{
                    "text":"look","images":[{"data":"AAA","mime":"image/png"}]
                }}),
            },
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: None,
                // Malformed attachment entries are skipped, not fatal.
                payload: json!({"type":"action_ok","action":"user_echo","data":{
                    "text":"broken","images":[{"data":"only-data"},{"nope":true}]
                }}),
            },
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: None,
                // Text-only turns (no `images` key) still rebuild.
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"plain"}}),
            },
        ];
        d.handle_text(&bridge_frame(
            "h1",
            None,
            &json!({"type":"session_history","events":events,"truncated":false}),
            None,
        ));
        assert_eq!(d.session.turns.len(), 3);
        assert_eq!(d.session.turns[0].images.len(), 1);
        assert_eq!(d.session.turns[0].images[0].data, "AAA");
        assert_eq!(d.session.turns[0].images[0].mime, "image/png");
        assert!(d.session.turns[1].images.is_empty());
        assert!(d.session.turns[2].images.is_empty());
    }

    /// Regression: a same-room rejoin (reconnect/resume) must NOT wipe the
    /// transcript — the relay notifies the bridge at auth time, so its
    /// replay/roster frames can land BEFORE the room_joined control, and
    /// the replay is the authoritative full substitution anyway. A genuine
    /// room change still clears.
    #[test]
    fn room_joined_same_room_keeps_transcript() {
        let mut d = Driver::new();
        d.session.auth = Some(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
        });
        d.send_user_message("hi", vec![]).unwrap();
        assert_eq!(d.session.turns.len(), 1);

        let joined = Frame::control(&Control::RoomJoined {
            room: "default".into(),
            bridge_x25519: None,
            version: 1,
        })
        .unwrap();
        d.handle_text(&pitether_protocol::encode_frame(&joined).unwrap());
        assert_eq!(
            d.session.turns.len(),
            1,
            "same-room rejoin must not wipe the transcript"
        );

        let moved = Frame::control(&Control::RoomJoined {
            room: "other".into(),
            bridge_x25519: None,
            version: 1,
        })
        .unwrap();
        d.handle_text(&pitether_protocol::encode_frame(&moved).unwrap());
        assert_eq!(d.session.turns.len(), 0, "room change must clear");
        assert_eq!(d.session.auth.as_ref().unwrap().room, "other");
    }

    /// The view layer pins the transcript to the bottom on `stream_seq`
    /// ticks (while follow mode is on): every transcript-affecting live
    /// frame must tick it, and nothing else may.
    #[test]
    fn stream_seq_ticks_on_transcript_affecting_frames() {
        let mut d = Driver::new();
        d.send_user_message("go", vec![]).unwrap();
        let base = d.session.stream_seq;
        let bodies = [
            json!({"type":"agent_chunk","delta":"a"}),
            json!({"type":"thinking_chunk","delta":"t"}),
            json!({"type":"tool_request","tool_call_id":"c1","tool":"bash","args":{}}),
            json!({"type":"tool_result","tool_call_id":"c1","result":"ok"}),
            json!({"type":"agent_done","aborted":false}),
        ];
        for body in bodies {
            d.handle_text(&bridge_frame("s1", None, &body, None));
        }
        assert_eq!(d.session.stream_seq, base + 5);
        // Frames that do not touch the transcript must not tick it.
        d.handle_text(&bridge_frame(
            "s2",
            None,
            &json!({"type":"busy_state","busy":true,"queued":0}),
            None,
        ));
        assert_eq!(d.session.stream_seq, base + 5);
    }

    /// Regression: `apply_history` once had no `tool_request` arm, so
    /// replayed transcripts showed no tool cards (and the results had
    /// nothing to pair with).
    #[test]
    fn apply_history_replays_tool_calls() {
        let mut d = Driver::new();
        let events = vec![
            HistoryEvent {
                kind: "user_message".into(),
                in_reply_to: None,
                payload: json!({"type":"action_ok","action":"user_echo","data":{"text":"run it"}}),
            },
            HistoryEvent {
                kind: "tool_request".into(),
                in_reply_to: Some("t1".into()),
                payload: json!({"type":"tool_request","tool_call_id":"c1","tool":"bash","args":{"command":"ls"}}),
            },
            HistoryEvent {
                kind: "tool_result".into(),
                in_reply_to: Some("t1".into()),
                payload: json!({"type":"tool_result","tool_call_id":"c1","result":"file.txt"}),
            },
        ];
        d.handle_text(&bridge_frame(
            "h1",
            None,
            &json!({"type":"session_history","events":events,"truncated":false}),
            None,
        ));
        assert_eq!(d.session.turns.len(), 1);
        assert_eq!(d.session.turns[0].tool_calls.len(), 1);
        let tc = &d.session.turns[0].tool_calls[0];
        assert_eq!(tc.tool, "bash");
        assert_eq!(tc.result.as_deref(), Some("file.txt"));
        assert!(tc.done);
    }

    /// After a bridge restart (`/reload`) the first frames arrive
    /// plaintext while the client still thinks it is sealed: that must
    /// trigger a fresh key exchange from the room listing's pubkey.
    #[test]
    fn plaintext_while_sealed_triggers_rekey() {
        let mut d = Driver::new();
        let bridge = X25519KeyPair::generate();
        let token_frame = Frame::control(&Control::Token {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "r1".into(),
            bridge_x25519: Some(bridge.public_b64()),
            version: 2,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&token_frame).unwrap());
        let client_key_frame = match &effects[1] {
            Effect::SendFrame(f) => pitether_protocol::decode_frame(f).unwrap(),
            other => panic!("expected SendFrame, got {other:?}"),
        };
        let shared = bridge
            .shared_with(&match client_key_frame.as_control().unwrap() {
                Control::ClientKey { pubkey, .. } => pubkey,
                _ => unreachable!(),
            })
            .unwrap();
        d.handle_text(&bridge_frame(
            "k1",
            None,
            &json!({"type":"key_exchange_ok"}),
            Some(&shared),
        ));
        assert!(d.session.sealed);
        let rooms = Frame::control(&Control::Rooms {
            rooms: vec![pitether_protocol::frames::RoomInfo {
                name: "r1".into(),
                has_bridge: true,
                bridge_x25519: Some(bridge.public_b64()),
                last_seen: 0,
            }],
        })
        .unwrap();
        d.handle_text(&pitether_protocol::encode_frame(&rooms).unwrap());

        // Bridge restarted: a plaintext frame lands while sealed.
        let effects = d.handle_text(&bridge_frame(
            "p1",
            None,
            &json!({"type":"agent_chunk","delta":"hi"}),
            None,
        ));
        let rekey = match &effects[0] {
            Effect::SendFrame(f) => pitether_protocol::decode_frame(f).unwrap(),
            other => panic!("expected a rekey SendFrame, got {other:?}"),
        };
        match rekey.as_control().unwrap() {
            Control::ClientKey { pubkey, .. } => assert!(!pubkey.is_empty()),
            other => panic!("wrong control {other:?}"),
        }
        assert!(d.session.sealed);
    }

    /// No bridge pubkey in the listing (v1 bridge): drop the sealed
    /// state instead of re-keying, so both directions stay plaintext.
    #[test]
    fn plaintext_while_sealed_without_pubkey_falls_back() {
        let mut d = Driver::new();
        d.session.auth = Some(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "r1".into(),
        });
        d.session.sealed = true;
        let rooms = Frame::control(&Control::Rooms {
            rooms: vec![pitether_protocol::frames::RoomInfo {
                name: "r1".into(),
                has_bridge: true,
                bridge_x25519: None,
                last_seen: 0,
            }],
        })
        .unwrap();
        d.handle_text(&pitether_protocol::encode_frame(&rooms).unwrap());

        let effects = d.handle_text(&bridge_frame(
            "p1",
            None,
            &json!({"type":"agent_chunk","delta":"hi"}),
            None,
        ));
        assert!(!d.session.sealed);
        assert!(!d.e2ee.is_active());
        assert!(effects.is_empty());
    }

    #[test]
    fn v2_token_triggers_key_exchange_and_sealing() {
        let mut d = Driver::new();
        let bridge = X25519KeyPair::generate();

        // Relay issues a v2 token with the bridge pubkey.
        let token_frame = Frame::control(&Control::Token {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
            bridge_x25519: Some(bridge.public_b64()),
            version: 2,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&token_frame).unwrap());
        assert_eq!(
            effects[0],
            Effect::PersistAuth(AuthInfo {
                token: "tok".into(),
                user: "kev".into(),
                device_id: "dev".into(),
                room: "default".into(),
            })
        );
        let client_key_frame = match &effects[1] {
            Effect::SendFrame(f) => pitether_protocol::decode_frame(f).unwrap(),
            other => panic!("expected SendFrame, got {other:?}"),
        };
        match client_key_frame.as_control().unwrap() {
            Control::ClientKey { pubkey, .. } => assert!(!pubkey.is_empty()),
            other => panic!("wrong control {other:?}"),
        }
        assert!(!d.session.sealed);

        // Bridge acks sealed.
        let shared = bridge
            .shared_with(&match client_key_frame.as_control().unwrap() {
                Control::ClientKey { pubkey, .. } => pubkey,
                _ => unreachable!(),
            })
            .unwrap();
        let ack = bridge_frame(
            "k1",
            None,
            &json!({"type":"key_exchange_ok"}),
            Some(&shared),
        );
        d.handle_text(&ack);
        assert!(d.session.sealed);

        // Outbound user_message is now sealed; the bridge side can open it.
        let frame = d.send_user_message("secret", vec![]).unwrap().unwrap();
        let body = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap();
        let boxed = body.ct.as_str().expect("ct must be a sealed string");
        let opened: Value =
            serde_json::from_slice(&pitether_protocol::sealed::open(&shared, boxed).unwrap())
                .unwrap();
        assert_eq!(opened["text"], "secret");

        // Inbound plaintext after sealing still works (bridge may lag),
        // and inbound sealed works too.
        d.handle_text(&bridge_frame("a1", None, &chunk("sealed "), Some(&shared)));
        d.handle_text(&bridge_frame("a2", None, &chunk("reply"), None));
        assert_eq!(d.session.turns[0].assistant, "sealed reply");
    }

    #[test]
    fn v1_token_stays_plaintext() {
        let mut d = Driver::new();
        let token_frame = Frame::control(&Control::Token {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
            bridge_x25519: None,
            version: 1,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&token_frame).unwrap());
        assert!(!effects.iter().any(|e| matches!(e, Effect::SendFrame(_))));
        let frame = d.send_user_message("plain", vec![]).unwrap().unwrap();
        let body = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap();
        assert!(body.ct.is_object());
    }

    #[test]
    fn auth_failed_clears_credentials() {
        let mut d = Driver::new();
        let err = Frame::control(&Control::Error {
            code: "auth_failed".into(),
            message: "invalid credentials".into(),
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&err).unwrap());
        assert_eq!(effects, vec![Effect::ClearAuth]);
        assert!(
            d.session
                .last_error
                .as_deref()
                .unwrap()
                .contains("invalid credentials")
        );
    }

    #[test]
    fn models_list_populates_picker() {
        let mut d = Driver::new();
        d.handle_text(&bridge_frame(
            "m1",
            None,
            &json!({"type":"models_list","models":[{"id":"claude","name":"Claude","provider":"anthropic","reasoning":true,"context_window":200000}],"current":"anthropic/claude"}),
            None,
        ));
        assert_eq!(d.session.models.len(), 1);
        assert_eq!(d.session.current_model.as_deref(), Some("anthropic/claude"));
    }

    #[test]
    fn commands_list_populates_state() {
        let mut d = Driver::new();
        d.handle_text(&bridge_frame(
            "cm1",
            None,
            &json!({"type":"commands_list","commands":[
                {"name":"review:1","description":"Review a file","source":"extension"},
                {"name":"deploy","source":"prompt"}
            ]}),
            None,
        ));
        assert_eq!(d.session.commands.len(), 2);
        assert_eq!(d.session.commands[0].name, "review:1");
        assert_eq!(
            d.session.commands[0].description.as_deref(),
            Some("Review a file")
        );
        assert_eq!(d.session.commands[1].source, "prompt");
    }

    #[test]
    fn run_command_builds_frame_and_records_turn() {
        let mut d = Driver::new();
        let frame = d
            .send_run_command("/review:1 please look")
            .unwrap()
            .unwrap();
        let body = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap();
        assert_eq!(body.to, To::Bridge);
        assert_eq!(body.ct["action"], "run_command");
        assert_eq!(body.ct["text"], "/review:1 please look");
        // The turn is pre-recorded under the envelope id, so streamed
        // events (in_reply_to = that id) attach to it.
        assert_eq!(d.session.turns.len(), 1);
        assert_eq!(d.session.turns[0].user_text, "/review:1 please look");
        assert_eq!(d.session.turns[0].id, body.id);
        d.handle_text(&bridge_frame(
            "e1",
            Some(&body.id),
            &chunk("Working…"),
            None,
        ));
        assert_eq!(d.session.turns.len(), 1);
        assert_eq!(d.session.turns[0].assistant, "Working…");
        // Empty input sends nothing.
        assert!(d.send_run_command("   ").unwrap().is_none());
    }

    #[test]
    fn run_command_error_surfaces_via_last_error() {
        let mut d = Driver::new();
        d.send_run_command("/nope").unwrap();
        d.handle_text(&bridge_frame(
            "r1",
            None,
            &json!({"type":"action_error","action":"run_command","message":"unknown command: /nope"}),
            None,
        ));
        assert_eq!(
            d.session.last_error.as_deref(),
            Some("unknown command: /nope")
        );
    }

    #[test]
    fn key_exchange_ok_requests_models_and_commands() {
        let mut d = Driver::new();
        let effects = d.handle_text(&bridge_frame(
            "k",
            None,
            &json!({"type":"key_exchange_ok"}),
            None,
        ));
        assert!(d.session.sealed);
        assert!(effects.contains(&Effect::RequestModels));
        assert!(effects.contains(&Effect::RequestCommands));
    }

    #[test]
    fn ui_notice_stores_toast_and_emits_show_notice() {
        let mut d = Driver::new();
        let effects = d.handle_text(&bridge_frame(
            "u1",
            None,
            &json!({"type":"ui_notice","message":"Plan-loop mode OFF.","level":"info"}),
            None,
        ));
        assert_eq!(
            effects,
            vec![Effect::ShowNotice {
                message: "Plan-loop mode OFF.".into(),
                level: "info".into(),
            }]
        );
        assert_eq!(
            d.session.notice,
            Some(Notice {
                message: "Plan-loop mode OFF.".into(),
                level: "info".into(),
            })
        );
        // Notices never touch the transcript.
        assert!(d.session.turns.is_empty());
        // The app clears it on dismiss / auto-dismiss timer.
        d.session.notice = None;
        assert!(d.session.notice.is_none());
    }

    #[test]
    fn ui_notice_level_defaults_to_info_and_error_surfaces() {
        let mut d = Driver::new();
        // Missing level → serde default "info".
        d.handle_text(&bridge_frame(
            "u2",
            None,
            &json!({"type":"ui_notice","message":"bare"}),
            None,
        ));
        assert_eq!(d.session.notice.as_ref().unwrap().level, "info");
        // Error level is preserved for toast styling.
        d.handle_text(&bridge_frame(
            "u3",
            None,
            &json!({"type":"ui_notice","message":"boom","level":"error"}),
            None,
        ));
        assert_eq!(
            d.session.notice,
            Some(Notice {
                message: "boom".into(),
                level: "error".into(),
            })
        );
        // A newer notice replaces the stale toast.
        d.handle_text(&bridge_frame(
            "u4",
            None,
            &json!({"type":"ui_notice","message":"fresh","level":"warning"}),
            None,
        ));
        assert_eq!(
            d.session.notice,
            Some(Notice {
                message: "fresh".into(),
                level: "warning".into(),
            })
        );
    }

    #[test]
    fn subagents_list_populates_roster_and_button_condition() {
        let mut d = Driver::new();
        // Nothing yet: the composer button stays hidden.
        assert!(!d.session.subagents_supported);
        assert!(d.session.subagents.is_empty());
        d.handle_text(&bridge_frame(
            "sa1",
            None,
            &json!({"type":"subagents_list","supported":true,"agents":[
                {"id":"a1","type":"general-purpose","description":"Explore","status":"running","depth":1,"started_at":1,"duration_ms":5,"tool_uses":3,"has_session_file":true},
                {"id":"a2","type":"review","description":"Review diff","status":"completed","depth":2,"parent_agent_id":"a1","started_at":2,"completed_at":9,"duration_ms":7,"has_session_file":false}
            ]}),
            None,
        ));
        assert!(d.session.subagents_supported);
        assert_eq!(d.session.subagents.len(), 2);
        assert_eq!(d.session.subagents[0].type_, "general-purpose");
        assert_eq!(
            d.session.subagents[1].parent_agent_id.as_deref(),
            Some("a1")
        );
        // A later empty roster (unsupported session) hides the button again.
        d.handle_text(&bridge_frame(
            "sa2",
            None,
            &json!({"type":"subagents_list","supported":false,"agents":[]}),
            None,
        ));
        assert!(!d.session.subagents_supported);
        assert!(d.session.subagents.is_empty());
    }

    #[test]
    fn get_subagent_sends_right_body() {
        let mut d = Driver::new();
        let frame = d.send_get_subagent("a1").unwrap().unwrap();
        let body = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap();
        assert_eq!(body.to, To::Bridge);
        assert_eq!(body.ct["action"], "get_subagent");
        assert_eq!(body.ct["id"], "a1");
        // list_subagents rides the same envelope shape.
        let frame = d.send_list_subagents().unwrap().unwrap();
        let body = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap();
        assert_eq!(body.ct["action"], "list_subagents");
    }

    #[test]
    fn subagent_transcript_populates_only_for_selected_id() {
        let mut d = Driver::new();
        let entries = json!([
            {"type":"user_text","text":"go"},
            {"type":"agent_text","text":"ok"}
        ]);
        // Not selected: dropped.
        d.handle_text(&bridge_frame(
            "st0",
            None,
            &json!({"type":"subagent_transcript","id":"other","running":false,"truncated":false,"entries":entries}),
            None,
        ));
        assert!(d.session.subagent_transcript.is_empty());
        // Selected: stored, running flag kept for the live-refresh poll.
        d.session.subagent_selected = Some("a1".into());
        d.handle_text(&bridge_frame(
            "st1",
            None,
            &json!({"type":"subagent_transcript","id":"a1","running":true,"truncated":true,"entries":entries}),
            None,
        ));
        assert_eq!(d.session.subagent_transcript.len(), 2);
        assert_eq!(d.session.subagent_transcript[0].kind, "user_text");
        assert!(d.session.subagent_running);
        assert!(d.session.subagent_transcript_truncated);
        // A later frame flips running off (poll stops).
        d.handle_text(&bridge_frame(
            "st2",
            None,
            &json!({"type":"subagent_transcript","id":"a1","running":false,"truncated":false,"entries":[]}),
            None,
        ));
        assert!(!d.session.subagent_running);
        assert!(d.session.subagent_transcript.is_empty());
    }

    #[test]
    fn group_subagent_entries_pairs_tool_results_with_calls() {
        let entries = vec![
            WireSubagentEntry {
                kind: "user_text".into(),
                text: Some("go".into()),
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
                args: Some(json!({"command":"ls"})),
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
            WireSubagentEntry {
                kind: "tool_result".into(),
                text: None,
                tool: Some("read".into()),
                tool_call_id: Some("tc-orphan".into()),
                args: None,
                error: Some("nope".into()),
            },
            WireSubagentEntry {
                kind: "compaction".into(),
                text: Some("summary".into()),
                tool: None,
                tool_call_id: None,
                args: None,
                error: None,
            },
            WireSubagentEntry {
                kind: "nonsense".into(),
                text: None,
                tool: None,
                tool_call_id: None,
                args: None,
                error: None,
            },
        ];
        let blocks = group_subagent_entries(&entries);
        // user + (call folded with its result) + orphan result + compaction;
        // the unknown kind is skipped.
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0], SubagentBlock::UserText("go".into()));
        match &blocks[1] {
            SubagentBlock::ToolCall(tc) => {
                assert_eq!(tc.tool, "bash");
                assert!(tc.done, "result folded back in");
                assert_eq!(tc.result.as_deref(), Some("file.txt"));
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }
        // Orphan result: rendered as its own completed block.
        match &blocks[2] {
            SubagentBlock::ToolCall(tc) => {
                assert!(tc.done);
                assert_eq!(tc.error.as_deref(), Some("nope"));
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }
        assert_eq!(blocks[3], SubagentBlock::Compaction(Some("summary".into())));
    }

    #[test]
    fn filter_commands_substring_case_insensitive() {
        let cmds = vec![
            WireCommand {
                name: "review:1".into(),
                description: None,
                source: "extension".into(),
            },
            WireCommand {
                name: "deploy".into(),
                description: None,
                source: "prompt".into(),
            },
            WireCommand {
                name: "skill:foo".into(),
                description: None,
                source: "skill".into(),
            },
        ];
        assert_eq!(filter_commands(&cmds, "").len(), 3);
        assert_eq!(filter_commands(&cmds, "rev").len(), 1);
        assert_eq!(filter_commands(&cmds, "/DE")[0].name, "deploy");
        assert_eq!(filter_commands(&cmds, "skill:")[0].name, "skill:foo");
        // First-token matching: args in the query don't break the filter.
        assert_eq!(filter_commands(&cmds, "/rev please look").len(), 1);
        assert!(filter_commands(&cmds, "zzz").is_empty());
    }

    #[test]
    fn actions_encode() {
        let mut d = Driver::new();
        let frame = d
            .send_action(Action::ModelSet {
                provider: "anthropic".into(),
                model_id: "claude".into(),
            })
            .unwrap()
            .unwrap();
        let body = pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_msg()
            .unwrap();
        assert_eq!(body.ct["action"], "model_set");
        assert_eq!(body.ct["model_id"], "claude");
    }

    #[test]
    fn markdown_is_sanitized() {
        let html = render_markdown("# Hi\n\n<script>alert(1)</script>\n\n[link](https://x.com)");
        assert!(html.contains("<h1>"));
        assert!(!html.contains("<script>"));
        assert!(html.contains("href=\"https://x.com\""));
    }

    #[test]
    fn diff_and_edit_args_extraction() {
        let lines = render_diff("a\nb\nc\n", "a\nB\nc\n");
        assert_eq!(lines[1].kind, DiffKind::Removed);
        assert_eq!(lines[2].kind, DiffKind::Added);

        let args = json!({"path": "f.txt", "edits": [{"oldText": "x", "newText": "y"}]});
        assert_eq!(
            diff_pairs_from_args("edit", &args),
            vec![("x".to_string(), "y".to_string())]
        );
        let args = json!({"path": "g.txt", "content": "new file"});
        assert_eq!(
            diff_pairs_from_args("write", &args),
            vec![(String::new(), "new file".to_string())]
        );
        assert!(diff_pairs_from_args("bash", &json!({})).is_empty());
    }

    #[test]
    fn reload_resume_with_saved_token_stays_logged_in() {
        // Regression: F5 on the phone re-asked for credentials. The app now
        // seeds the driver with the saved token before connecting; the
        // AuthOk must then keep session.auth set (the `logged_in` gate)
        // and flip status via PersistAuth — never ClearAuth.
        let mut d = Driver::new();
        d.resume_with(AuthInfo {
            token: "saved-tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
        });
        assert!(d.session.auth.is_some());

        let auth_ok = Frame::control(&Control::AuthOk {
            user: Some("kev".into()),
            bridge_x25519: None,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&auth_ok).unwrap());
        assert!(
            effects.iter().any(|e| matches!(e, Effect::PersistAuth(_))),
            "resume must emit PersistAuth so the UI flips to connected"
        );
        assert!(
            d.session.auth.is_some(),
            "a successful resume must never fall back to the login form"
        );
        assert_eq!(d.session.auth.as_ref().unwrap().token, "saved-tok");

        // A revoked/stale token must still clear back to the login form.
        let err = Frame::control(&Control::Error {
            code: "auth_failed".into(),
            message: "invalid or revoked token".into(),
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&err).unwrap());
        assert!(effects.contains(&Effect::ClearAuth));
        assert!(d.session.auth.is_none());
    }

    #[test]
    fn v1_token_resume_marks_connected() {
        // The client outpacing the bridge on a relay restart: AuthOk with
        // no bridge key must still persist auth + flip status via the
        // PersistAuth effect (the app calls on_connected on it). The resume
        // also rejoins the persisted room; RequestModels waits for the
        // `RoomJoined` that answers that join.
        let mut d = Driver::new();
        d.session.auth = Some(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
        });
        let auth_ok = Frame::control(&Control::AuthOk {
            user: Some("kev".into()),
            bridge_x25519: None,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&auth_ok).unwrap());
        assert!(
            effects.iter().any(|e| matches!(e, Effect::PersistAuth(_))),
            "v1 resume must emit PersistAuth so the UI flips to connected"
        );
        assert!(!effects.contains(&Effect::RequestModels));

        // The rooms listing follows: current room has a bridge (v1) ->
        // request the model list now.
        let rooms = Frame::control(&Control::Rooms {
            rooms: vec![RoomInfo {
                name: "default".into(),
                has_bridge: true,
                bridge_x25519: None,
                last_seen: 0,
            }],
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&rooms).unwrap());
        assert!(
            !effects.contains(&Effect::RequestModels),
            "the resume rejoin is still pending — requests would route to the default room"
        );

        // The relay confirms the (idempotent) rejoin: now request models.
        let joined = Frame::control(&Control::RoomJoined {
            room: "default".into(),
            bridge_x25519: None,
            version: 1,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&joined).unwrap());
        assert!(effects.contains(&Effect::RequestModels));
    }

    #[test]
    fn resume_auth_ok_rejoins_persisted_room() {
        // Regression: token resume lands the connection in the relay's
        // default room (the resume frame carries no room), while the saved
        // auth records the real room. The client used to compare against
        // auth.room, decide "no move needed", and never send join_room —
        // every frame routed to `default`: spurious bridge_unavailable
        // banner, no history replay, empty transcript.
        let mut d = Driver::new();
        d.resume_with(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "good".into(),
        });

        let auth_ok = Frame::control(&Control::AuthOk {
            user: Some("kev".into()),
            bridge_x25519: None,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&auth_ok).unwrap());
        assert!(
            effects.iter().any(|e| matches!(e, Effect::PersistAuth(_))),
            "resume must still flip the UI to connected"
        );
        // An explicit rejoin of the persisted room goes out...
        let join = effects
            .iter()
            .find_map(|e| match e {
                Effect::SendFrame(f) => Some(f.clone()),
                _ => None,
            })
            .expect("resume must send join_room for the persisted room");
        match pitether_protocol::decode_frame(&join)
            .unwrap()
            .as_control()
            .unwrap()
        {
            Control::JoinRoom { room } => assert_eq!(room, "good"),
            other => panic!("wrong control {other:?}"),
        }
        assert!(d.session.pending_room_join);

        // The rooms listing follows and the good room has a bridge: still
        // no requests — they would route to the default room.
        let rooms = Frame::control(&Control::Rooms {
            rooms: vec![room("default", false, None), room("good", true, None)],
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&rooms).unwrap());
        assert!(!effects.contains(&Effect::RequestModels));
        assert!(!effects.contains(&Effect::RequestCommands));
        assert!(d.session.pending_room_join);

        // The relay answers the join: flag clears, models + commands are
        // requested in the right room.
        let joined = Frame::control(&Control::RoomJoined {
            room: "good".into(),
            bridge_x25519: None,
            version: 1,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&joined).unwrap());
        assert!(!d.session.pending_room_join);
        assert!(effects.contains(&Effect::RequestModels));
        assert!(effects.contains(&Effect::RequestCommands));
    }

    #[test]
    fn resume_dead_room_single_live_moves() {
        // Persisted room has no bridge and exactly one other room does:
        // the AuthOk rejoin (persisted room) goes out first, then the
        // Rooms/auto-join guard sends join_room(live) after it — the relay
        // processes frames in order, so the connection ends in the live room.
        let mut d = Driver::new();
        d.resume_with(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "dead".into(),
        });

        let auth_ok = Frame::control(&Control::AuthOk {
            user: Some("kev".into()),
            bridge_x25519: None,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&auth_ok).unwrap());
        let joins: Vec<String> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::SendFrame(f) => Some(f.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            joins.len(),
            1,
            "only the persisted-room rejoin fires on AuthOk"
        );
        match pitether_protocol::decode_frame(&joins[0])
            .unwrap()
            .as_control()
            .unwrap()
        {
            Control::JoinRoom { room } => assert_eq!(room, "dead"),
            other => panic!("wrong control {other:?}"),
        }

        let rooms = Frame::control(&Control::Rooms {
            rooms: vec![room("dead", false, None), room("live", true, None)],
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&rooms).unwrap());
        assert_eq!(effects.len(), 1);
        match &effects[0] {
            Effect::SendFrame(f) => match pitether_protocol::decode_frame(f)
                .unwrap()
                .as_control()
                .unwrap()
            {
                Control::JoinRoom { room } => assert_eq!(room, "live"),
                other => panic!("wrong control {other:?}"),
            },
            other => panic!("expected SendFrame, got {other:?}"),
        }
    }

    fn room(name: &str, has_bridge: bool, key: Option<&str>) -> RoomInfo {
        RoomInfo {
            name: name.into(),
            has_bridge,
            bridge_x25519: key.map(Into::into),
            last_seen: 0,
        }
    }

    /// A room with an explicit recency timestamp (no bridge key).
    fn room_seen(name: &str, has_bridge: bool, last_seen: u64) -> RoomInfo {
        RoomInfo {
            name: name.into(),
            has_bridge,
            bridge_x25519: None,
            last_seen,
        }
    }

    fn names(rooms: &[RoomInfo]) -> Vec<&str> {
        rooms.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn split_rooms_live_only_picker_and_closed_list_sorted_by_recency() {
        let rooms = vec![
            room_seen("old-live", true, 100),
            room_seen("new-live", true, 300),
            // Tie with new-live on last_seen: name ascending breaks it.
            room_seen("a-live", true, 300),
            room_seen("closed-old", false, 50),
            room_seen("closed-new", false, 200),
        ];
        let (picker, closed) = split_rooms(&rooms, None);
        assert_eq!(names(&picker), vec!["a-live", "new-live", "old-live"]);
        assert_eq!(names(&closed), vec!["closed-new", "closed-old"]);
    }

    #[test]
    fn split_rooms_keeps_current_offline_room_in_picker_not_closed() {
        let rooms = vec![room_seen("here", false, 10), room_seen("there", true, 20)];
        let (picker, closed) = split_rooms(&rooms, Some("here"));
        assert_eq!(names(&picker), vec!["there", "here"]);
        assert!(closed.is_empty(), "the current room is never 'closed'");
    }

    #[test]
    fn split_rooms_empty_listing() {
        let (picker, closed) = split_rooms(&[], None);
        assert!(picker.is_empty() && closed.is_empty());
        // A current room absent from the listing changes nothing.
        let (picker, closed) = split_rooms(&[], Some("gone"));
        assert!(picker.is_empty() && closed.is_empty());
    }

    #[test]
    fn split_rooms_room_flipping_bridge_moves_between_lists() {
        let mut rooms = vec![room_seen("f", true, 5), room_seen("other", false, 9)];
        let (picker, closed) = split_rooms(&rooms, None);
        assert_eq!(names(&picker), vec!["f"]);
        assert_eq!(names(&closed), vec!["other"]);
        // Bridge drops: f joins the closed list, most recent first.
        rooms[0].has_bridge = false;
        let (picker, closed) = split_rooms(&rooms, None);
        assert!(picker.is_empty());
        assert_eq!(names(&closed), vec!["other", "f"]);
        // Bridge returns: f is back in the picker.
        rooms[0].has_bridge = true;
        let (picker, closed) = split_rooms(&rooms, None);
        assert_eq!(names(&picker), vec!["f"]);
        assert_eq!(names(&closed), vec!["other"]);
    }

    #[test]
    fn auto_join_prefers_explicit_room_then_sole_bridge_room() {
        let rooms = vec![
            room("default", false, None),
            room("kgdl-server02-pi-remote-app", true, Some("bx")),
        ];
        // Initial room empty, exactly one other room has a bridge: join it.
        assert_eq!(
            auto_join_room(&rooms, Some("default"), None),
            Some("kgdl-server02-pi-remote-app".to_string())
        );
        // Explicit preference wins even without a bridge in it.
        assert_eq!(
            auto_join_room(&rooms, Some("default"), Some("elsewhere")),
            Some("elsewhere".to_string())
        );
        // Preference already current: no move.
        assert_eq!(
            auto_join_room(&rooms, Some("elsewhere"), Some("elsewhere")),
            None
        );
        // Current room has a bridge: never auto-join away from it.
        let with_default = vec![
            room("default", true, Some("bx")),
            room("other", true, Some("by")),
        ];
        assert_eq!(auto_join_room(&with_default, Some("default"), None), None);
        // Ambiguity (two bridge rooms, current empty): stay put.
        let two = vec![
            room("default", false, None),
            room("a", true, None),
            room("b", true, None),
        ];
        assert_eq!(auto_join_room(&two, Some("default"), None), None);
    }

    #[test]
    fn rooms_frame_triggers_silent_join_room() {
        let mut d = Driver::new();
        d.session.auth = Some(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
        });
        let rooms = Frame::control(&Control::Rooms {
            rooms: vec![
                room("default", false, None),
                room("host-project", true, Some("bx")),
            ],
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&rooms).unwrap());
        assert_eq!(effects.len(), 1);
        let frame = match &effects[0] {
            Effect::SendFrame(f) => pitether_protocol::decode_frame(f).unwrap(),
            other => panic!("expected SendFrame, got {other:?}"),
        };
        match frame.as_control().unwrap() {
            Control::JoinRoom { room } => assert_eq!(room, "host-project"),
            other => panic!("wrong control {other:?}"),
        }
    }

    #[test]
    fn room_joined_resets_transcript_and_e2ee() {
        let mut d = Driver::new();
        d.session.auth = Some(AuthInfo {
            token: "tok".into(),
            user: "kev".into(),
            device_id: "dev".into(),
            room: "default".into(),
        });
        d.send_user_message("stale chat from the old room", vec![])
            .unwrap();
        assert_eq!(d.session.turns.len(), 1);

        let bridge = X25519KeyPair::generate();
        let joined = Frame::control(&Control::RoomJoined {
            room: "host-project".into(),
            bridge_x25519: Some(bridge.public_b64()),
            version: 2,
        })
        .unwrap();
        let effects = d.handle_text(&pitether_protocol::encode_frame(&joined).unwrap());
        assert_eq!(d.session.turns.len(), 0, "local chat must be cleared");
        assert_eq!(d.session.auth.as_ref().unwrap().room, "host-project");
        assert!(
            effects.iter().any(|e| matches!(e, Effect::PersistAuth(_))),
            "UI must flip to connected"
        );
        // Fresh key exchange against the new room's bridge key.
        let client_key = match effects.iter().find_map(|e| match e {
            Effect::SendFrame(f) => Some(f.clone()),
            _ => None,
        }) {
            Some(f) => f,
            None => panic!("expected a client_key frame, got {effects:?}"),
        };
        match pitether_protocol::decode_frame(&client_key)
            .unwrap()
            .as_control()
            .unwrap()
        {
            Control::ClientKey { pubkey, .. } => assert!(!pubkey.is_empty()),
            other => panic!("wrong control {other:?}"),
        }
        assert!(!d.session.sealed);
    }

    #[test]
    fn list_rooms_frame_encodes() {
        let d = Driver::new();
        let frame = d.list_rooms_frame().unwrap();
        match pitether_protocol::decode_frame(&frame)
            .unwrap()
            .as_control()
            .unwrap()
        {
            Control::ListRooms => {}
            other => panic!("wrong control {other:?}"),
        }
    }

    #[test]
    fn new_session_action_clears_local_transcript() {
        let mut d = Driver::new();
        d.send_user_message("stale", vec![]).unwrap();
        assert_eq!(d.session.turns.len(), 1);
        d.handle_text(&bridge_frame(
            "n1",
            None,
            &json!({"type":"action_ok","action":"new"}),
            None,
        ));
        assert_eq!(d.session.turns.len(), 0);
    }

    #[test]
    fn attachment_validation() {
        // Small valid png.
        assert!(validate_attachment("image/png", "iVBORw0KGgo=").is_ok());
        assert!(validate_attachment("image/svg+xml", "iVBORw0KGgo=").is_err());
        assert!(validate_attachment("image/png", "").is_err());
        assert!(validate_attachment("image/png", "data:image/png;base64,AAA").is_err());
        // Oversized: ~11 MB of base64.
        let big = "A".repeat(11 * 1024 * 1024 * 4 / 3);
        assert!(validate_attachment("image/png", &big).is_err());
        assert_eq!(decoded_b64_len("AAAA"), 3);
    }

    #[test]
    fn garbage_frame_sets_error_without_panic() {
        let mut d = Driver::new();
        d.handle_text("not json");
        assert!(d.session.last_error.is_some());
        d.handle_text("{\"type\":\"control\",\"body\":{\"kind\":\"nonsense\"}}");
        assert!(d.session.last_error.is_some());
    }
}

#[cfg(test)]
mod probe_tmp {
    use super::*;
    #[test]
    fn probe_apply_history_on_real_replay() {
        let raw = std::fs::read_to_string("/tmp/replay.json").unwrap();
        let events: Vec<HistoryEvent> = serde_json::from_str(&raw).unwrap();
        let mut s = Session::default();
        apply_history(&mut s, &events);
        eprintln!("turns: {}", s.turns.len());
        for (i, t) in s.turns.iter().enumerate() {
            eprintln!(
                "turn {i}: tools={} thinking={} assistant_start={:?} user={:?}",
                t.tool_calls.len(),
                t.thinking.len(),
                t.assistant.chars().take(50).collect::<String>(),
                t.user_text.chars().take(30).collect::<String>()
            );
        }
    }
}
