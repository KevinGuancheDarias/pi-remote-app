/**
 * Wire protocol types + frame helpers (pure, no I/O — unit-testable).
 * Mirrors the Rust `pitether-protocol` crate exactly.
 */

/** Routing target: "bridge", "all", or {"client": id}. */
export type To = "bridge" | "all" | { client: string };

export interface WireImage {
  data: string; // base64
  mime: string;
}

export type Control =
  | { kind: "hello"; pubkey: string; room: string; x25519?: string; e2ee: boolean }
  | { kind: "challenge"; nonce: string }
  | { kind: "auth"; sig: string }
  | { kind: "auth_ok"; user?: string; bridge_x25519?: string }
  | { kind: "login"; user: string; password: string; device_id: string; version: number }
  | {
      kind: "token";
      token: string;
      user: string;
      device_id: string;
      room: string;
      bridge_x25519?: string;
      version: number;
    }
  | { kind: "auth_token"; token: string; device_id: string; version: number }
  | { kind: "client_key"; client: string; pubkey: string }
  | { kind: "key_exchange_ok"; client: string }
  | { kind: "client_connected"; client: string }
  | { kind: "client_left"; client: string }
  | { kind: "rooms"; rooms: Array<{ name: string; has_bridge: boolean; bridge_x25519?: string }> }
  | { kind: "list_rooms" }
  | { kind: "join_room"; room: string }
  | { kind: "room_joined"; room: string; bridge_x25519?: string; version: number }
  | { kind: "error"; code: string; message: string }
  | { kind: "pong" };

export interface Envelope {
  to: To;
  from?: string;
  id: string;
  in_reply_to?: string;
  /** Opaque: plaintext JSON (v1) or base64 sealed box (v2). */
  ct: unknown;
}

export interface Frame {
  type: "control" | "msg";
  body: Control | Envelope;
}

// ---- message vocabulary (inside ct) ----

export type Action =
  | { action: "compact" }
  | { action: "new" }
  | { action: "model_set"; provider: string; model_id: string }
  | { action: "thinking_set"; level: string }
  | { action: "list_models" }
  | { action: "run_command"; text: string }
  | { action: "list_commands" }
  | { action: "list_subagents" }
  | { action: "get_subagent"; id: string };

export type ClientMsg =
  | { type: "user_message"; text: string; images?: WireImage[] }
  | { type: "cancel" }
  | ({ type: "action" } & Action);

export interface HistoryEvent {
  type: string;
  in_reply_to?: string;
  payload: unknown;
}

export interface WireModel {
  id: string;
  name: string;
  provider: string;
  reasoning?: boolean;
  context_window?: number;
}

/** One slash command (extension command, prompt template, or skill). */
export interface WireCommand {
  /** Invokable name WITHOUT the leading slash (may be suffixed, e.g. "review:1"). */
  name: string;
  description?: string;
  /** "extension" | "prompt" | "skill". */
  source: string;
}

/** One subagent in the roster (mapped from pi-subagents' SubagentInfo). */
export interface WireSubagent {
  id: string;
  /** Agent type name (wire field is `type`). */
  type: string;
  description: string;
  /** pi-subagents status, passed through: running|queued|completed|error|stopped|aborted. */
  status: string;
  /** Nesting depth: a top-level agent is 1. */
  depth: number;
  /** Set for nested agents: the agent that spawned this one. */
  parent_agent_id?: string;
  /** Set for workflow agents: the workflow run that spawned this one. */
  workflow_id?: string;
  /** Epoch millis. */
  started_at: number;
  /** Epoch millis; absent while running. */
  completed_at?: number;
  /** Time so far (until completed_at). */
  duration_ms: number;
  tool_uses: number;
  result?: string;
  error?: string;
  /** True when the agent's Pi session file exists (transcript available). */
  has_session_file: boolean;
}

/** One entry of a subagent transcript (parsed from the agent session JSONL). */
export interface WireSubagentEntry {
  /** "user_text" | "agent_text" | "thinking" | "tool_call" | "tool_result" | "compaction". */
  type: string;
  /** Entry text (already truncated by the bridge). */
  text?: string;
  /** Tool name (tool_call / tool_result entries). */
  tool?: string;
  /** Correlates a tool_result with its tool_call. */
  tool_call_id?: string;
  /** Tool arguments (tool_call entries only). */
  args?: unknown;
  /** Tool failure message (tool_result entries only). */
  error?: string;
}

export type AgentMsg =
  | { type: "agent_chunk"; delta: string }
  | { type: "thinking_chunk"; delta: string }
  | { type: "thinking_config"; default_expanded: boolean }
  | { type: "tool_request"; tool_call_id: string; tool: string; args: unknown }
  | { type: "tool_result"; tool_call_id: string; result?: string; error?: string; images?: WireImage[] }
  | { type: "agent_image"; tool_call_id: string; images: WireImage[]; caption?: string }
  | { type: "agent_done"; aborted?: boolean }
  | { type: "busy_state"; busy: boolean; queued?: number }
  | { type: "thinking_level"; level: string }
  | { type: "session_history"; events: HistoryEvent[]; truncated?: boolean }
  | { type: "action_ok"; action: string; data?: unknown }
  | { type: "action_error"; action: string; message: string }
  | { type: "models_list"; models: WireModel[]; current?: string }
  | { type: "commands_list"; commands: WireCommand[] }
  | { type: "subagents_list"; supported: boolean; agents: WireSubagent[] }
  | { type: "subagent_transcript"; id: string; running: boolean; truncated: boolean; entries: WireSubagentEntry[] }
  | { type: "ui_notice"; message: string; level?: string }
  | { type: "error"; code: string; message: string }
  | { type: "key_exchange_ok" };

// ---- frame helpers ----

export function encodeControl(control: Control): string {
  return JSON.stringify({ type: "control", body: control });
}

export function encodeMsg(env: Envelope): string {
  return JSON.stringify({ type: "msg", body: env });
}

export function decodeFrame(text: string): Frame {
  const frame = JSON.parse(text) as Frame;
  if (frame.type !== "control" && frame.type !== "msg") {
    throw new Error(`unknown frame type: ${String(frame.type)}`);
  }
  return frame;
}

export function asControl(frame: Frame): Control {
  if (frame.type !== "control") throw new Error("frame is not a control frame");
  return frame.body as Control;
}

export function asEnvelope(frame: Frame): Envelope {
  if (frame.type !== "msg") throw new Error("frame is not a msg frame");
  return frame.body as Envelope;
}

let counter = 0;
/** Fresh envelope id (UUIDv4 via WebCrypto-free fallback is fine here). */
export function newId(): string {
  counter += 1;
  const rand = Math.random().toString(36).slice(2, 10);
  return `${Date.now().toString(36)}-${counter}-${rand}`;
}

/** Is this ct a sealed v2 box (base64 string) rather than plaintext JSON? */
export function isSealedCt(ct: unknown): boolean {
  return typeof ct === "string";
}

// ---- slash-command helpers (pure) ----

export type CommandResolution =
  | { ok: true; command: string; /** The command line to deliver: trimmed. */ text: string }
  | { ok: false; error: string };

/**
 * Validate a command line against the session's known commands.
 *
 * The text must start with `/` (leading/trailing whitespace tolerated for
 * validation) and its first token (the part before the first space) must
 * name a command from `pi.getCommands()` — names there carry no leading
 * slash. Never falls back: an unknown command is an error, not a
 * plain-text message (that is the whole point of the feature).
 *
 * On success, `text` is the TRIMMED line: callers must deliver exactly
 * that, because Pi's command dispatch/expansion anchors on
 * `text.startsWith("/")` with no trim — an untrimmed "  /deploy" would
 * reach the LLM as a plain user message.
 */
export function resolveCommand(
  text: string,
  commands: ReadonlyArray<Pick<WireCommand, "name">>,
): CommandResolution {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/")) {
    return { ok: false, error: "not a slash command: must start with '/'" };
  }
  const token = trimmed.split(/\s+/)[0] ?? "";
  const name = token.slice(1);
  if (name.length === 0) {
    return { ok: false, error: "empty command name" };
  }
  if (!commands.some((c) => c.name === name)) {
    return { ok: false, error: `unknown command: /${name}` };
  }
  return { ok: true, command: name, text: trimmed };
}