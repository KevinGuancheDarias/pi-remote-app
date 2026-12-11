/**
 * Subagents viewer: roster + full transcripts of the session's
 * pi-subagents (github.com/tintinweb/pi-subagents).
 *
 * pi-subagents is NEVER imported — the bridge has zero runtime deps and a
 * separate module root. Everything goes over the `pi.events` bus, exactly
 * as documented in pi-subagents' docs/rpc.md:
 *
 * - Lifecycle events (`subagents:created|started|completed|failed|
 *   compacted|disposed`) each carry the public `SubagentInfo` shape; the
 *   roster is built from them. `subagents:ready` is the capability signal.
 * - `subagents:rpc:list` is the authoritative snapshot request (request id
 *   on `subagents:rpc:list`, reply on `subagents:rpc:list:reply:<id>` as
 *   `{ success, data: { agents } }`); it catches clients that connected
 *   mid-session, before any lifecycle event reached us.
 * - Transcripts come from each agent's `sessionFile` (a Pi session JSONL,
 *   persisted by pi-subagents' default `rememberAgents: true`), parsed
 *   leniently and size-capped like the HistoryBuffer.
 */
import { readFileSync } from "node:fs";

import type { WireSubagent, WireSubagentEntry } from "./wire.ts";

/** Per-text cap, mirroring the tool-result truncation in index.ts. */
export const MAX_TEXT_CHARS = 4000;
/** Hard cap on transcript entries (oldest dropped, `truncated` flagged). */
export const MAX_TRANSCRIPT_ENTRIES = 2000;
/** How long to wait for a `subagents:rpc:list` reply before falling back. */
export const RPC_LIST_TIMEOUT_MS = 1000;

/** The slice of `pi.events` we use (see the Pi extension API's EventBus). */
export interface SubagentEventBus {
  on(channel: string, handler: (data: unknown) => void): () => void;
  emit(channel: string, data: unknown): void;
}

export interface SubagentViewerOptions {
  /** Fired (throttle in the caller) whenever the roster changed. */
  onRosterChange?: (agents: WireSubagent[], supported: boolean) => void;
  log?: (level: "info" | "warn" | "error", msg: string) => void;
}

/** Roster events that should trigger a client-facing roster push. */
const BROADCAST_EVENTS = new Set([
  "subagents:created",
  "subagents:started",
  "subagents:completed",
  "subagents:failed",
  "subagents:disposed",
]);

/** The SubagentInfo fields we mirror (pi-subagents leaves unknown ones out). */
interface SubagentInfoLike {
  id?: unknown;
  type?: unknown;
  description?: unknown;
  status?: unknown;
  depth?: unknown;
  parentAgentId?: unknown;
  workflowId?: unknown;
  startedAt?: unknown;
  completedAt?: unknown;
  durationMs?: unknown;
  toolUses?: unknown;
  result?: unknown;
  error?: unknown;
  sessionFile?: unknown;
}

function str(v: unknown): string | undefined {
  return typeof v === "string" ? v : undefined;
}

function num(v: unknown, fallback = 0): number {
  return typeof v === "number" && Number.isFinite(v) ? v : fallback;
}

/** Map a raw SubagentInfo payload to the wire shape (lenient on fields). */
export function toWireSubagent(info: SubagentInfoLike): WireSubagent | null {
  const id = str(info.id);
  if (!id) return null;
  const parentAgentId = str(info.parentAgentId);
  const workflowId = str(info.workflowId);
  const result = str(info.result);
  const error = str(info.error);
  const sessionFile = str(info.sessionFile);
  return {
    id,
    type: str(info.type) ?? "",
    description: str(info.description) ?? "",
    status: str(info.status) ?? "",
    depth: num(info.depth, 1),
    ...(parentAgentId !== undefined ? { parent_agent_id: parentAgentId } : {}),
    ...(workflowId !== undefined ? { workflow_id: workflowId } : {}),
    started_at: num(info.startedAt),
    ...(typeof info.completedAt === "number" ? { completed_at: info.completedAt } : {}),
    duration_ms: num(info.durationMs),
    tool_uses: num(info.toolUses),
    ...(result !== undefined ? { result } : {}),
    ...(error !== undefined ? { error } : {}),
    has_session_file: Boolean(sessionFile),
  };
}

function truncate(s: string, max: number): string {
  return s.length > max ? `${s.slice(0, max)}…` : s;
}

/** Join the `text` field of every text content block; strings pass through. */
function contentText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((c): c is { type: "text"; text: string } => {
      const block = c as { type?: string; text?: unknown };
      return block?.type === "text" && typeof block.text === "string";
    })
    .map((c) => c.text)
    .join("");
}

/**
 * Parse one Pi session JSONL into transcript entries (pure, exported for
 * tests). Lenient: unparseable lines and unknown entry types are skipped;
 * `custom` entries (pi-subagents' own records, pulse snapshots, ...) never
 * reach the transcript. Caps: each text is truncated to MAX_TEXT_CHARS and
 * at most MAX_TRANSCRIPT_ENTRIES entries are kept (`truncated` when the
 * cap bites — newest entries win, matching the HistoryBuffer's shift).
 */
export function parseSessionFile(
  text: string,
): { entries: WireSubagentEntry[]; truncated: boolean } {
  const entries: WireSubagentEntry[] = [];
  let truncated = false;
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    let obj: Record<string, unknown>;
    try {
      obj = JSON.parse(trimmed) as Record<string, unknown>;
    } catch {
      continue; // garbage line: skip, do not flag
    }
    if (entries.length >= MAX_TRANSCRIPT_ENTRIES) {
      truncated = true;
      break;
    }
    const push = (entry: WireSubagentEntry): void => {
      if (entries.length >= MAX_TRANSCRIPT_ENTRIES) {
        truncated = true;
        return;
      }
      entries.push(entry);
    };
    if (obj.type === "message") {
      const msg = obj.message as
        | { role?: unknown; content?: unknown; toolCallId?: unknown; toolName?: unknown; isError?: unknown }
        | undefined;
      if (!msg || typeof msg !== "object") continue;
      if (msg.role === "user") {
        const t = truncate(contentText(msg.content), MAX_TEXT_CHARS);
        if (t) push({ type: "user_text", text: t });
        continue;
      }
      if (msg.role === "assistant") {
        const content = Array.isArray(msg.content) ? msg.content : [];
        for (const part of content) {
          const block = part as { type?: unknown };
          if (block?.type === "thinking") {
            const thinking = (part as { thinking?: unknown }).thinking;
            if (typeof thinking === "string" && thinking) {
              push({ type: "thinking", text: truncate(thinking, MAX_TEXT_CHARS) });
            }
          } else if (block?.type === "text") {
            const t = (part as { text?: unknown }).text;
            if (typeof t === "string" && t) {
              push({ type: "agent_text", text: truncate(t, MAX_TEXT_CHARS) });
            }
          } else if (block?.type === "toolCall") {
            const tc = part as { id?: unknown; name?: unknown; arguments?: unknown };
            push({
              type: "tool_call",
              tool: str(tc.name) ?? "",
              tool_call_id: str(tc.id),
              args: tc.arguments ?? null,
            });
          }
        }
        continue;
      }
      if (msg.role === "toolResult") {
        const body = truncate(contentText(msg.content), MAX_TEXT_CHARS);
        const isError = msg.isError === true;
        push({
          type: "tool_result",
          tool: str(msg.toolName) ?? "",
          tool_call_id: str(msg.toolCallId),
          ...(isError ? { error: body || "tool error" } : { text: body }),
        });
        continue;
      }
      // "system" and anything else: not part of the conversation.
      continue;
    }
    if (obj.type === "compaction") {
      const summary = str(obj.summary);
      push({ type: "compaction", ...(summary ? { text: truncate(summary, MAX_TEXT_CHARS) } : {}) });
      continue;
    }
    // session / model_change / custom / ...: skipped.
  }
  return { entries, truncated };
}

export interface SubagentTranscript {
  id: string;
  running: boolean;
  truncated: boolean;
  entries: WireSubagentEntry[];
}

export class SubagentViewer {
  private supported = false;
  /** id -> wire roster entry (insertion-ordered). */
  private roster = new Map<string, WireSubagent>();
  /** id -> session file path (transcript source; not on the wire). */
  private sessionFiles = new Map<string, string>();
  private unsubs: Array<() => void> = [];
  private opts: SubagentViewerOptions = {};
  private attached = false;
  /** The bus of the most recent attach (the owning session's). */
  private lastBus: SubagentEventBus | null = null;
  /** Guard against concurrent rpc:list round-trips. */
  private listing: Promise<{ supported: boolean; agents: WireSubagent[] }> | null = null;

  /**
   * Register the lifecycle listeners on the OWNING session's bus.
   * Idempotent per bus: re-attaching (session replacement) drops the old
   * subscriptions first and keeps the roster (session-scoped state lives
   * until `reset()`).
   */
  attach(events: SubagentEventBus, opts: SubagentViewerOptions = {}): void {
    this.detach();
    this.opts = opts;
    this.attached = true;
    this.lastBus = events;
    const lifecycle = [
      "subagents:created",
      "subagents:started",
      "subagents:completed",
      "subagents:failed",
      "subagents:compacted",
      "subagents:disposed",
    ];
    this.unsubs.push(
      events.on("subagents:ready", () => {
        // Capability signal: pi-subagents is live in this session.
        this.supported = true;
      }),
    );
    for (const channel of lifecycle) {
      this.unsubs.push(
        events.on(channel, (data) => {
          if (channel === "subagents:disposed") {
            // Session is going away: keep the roster (session-scoped view),
            // just push the final state.
            this.notify(channel);
            return;
          }
          const wire = toWireSubagent((data ?? {}) as SubagentInfoLike);
          if (!wire) return;
          this.roster.set(wire.id, wire);
          const sessionFile = str((data as SubagentInfoLike | undefined)?.sessionFile);
          if (sessionFile) this.sessionFiles.set(wire.id, sessionFile);
          this.notify(channel);
        }),
      );
    }
  }

  /** Drop all subscriptions (does NOT clear the roster; use `reset()`). */
  detach(): void {
    for (const unsub of this.unsubs.splice(0)) {
      try {
        unsub();
      } catch {
        /* bus already gone */
      }
    }
    this.attached = false;
    this.lastBus = null;
  }

  /** Wipe roster + capability (session replacement / real shutdown). */
  reset(): void {
    this.detach();
    this.supported = false;
    this.roster.clear();
    this.sessionFiles.clear();
    this.listing = null;
  }

  get isSupported(): boolean {
    return this.supported;
  }

  /** Snapshot of the roster (insertion order). */
  agents(): WireSubagent[] {
    return Array.from(this.roster.values());
  }

  private notify(channel: string): void {
    if (!BROADCAST_EVENTS.has(channel)) return;
    try {
      this.opts.onRosterChange?.(this.agents(), this.supported);
    } catch (err) {
      this.opts.log?.("warn", `subagents roster broadcast failed: ${String(err)}`);
    }
  }

  /**
   * Authoritative roster: ask pi-subagents for its snapshot (an older
   * extension instance may have missed lifecycle events) and merge the
   * reply over the event-built roster. Falls back to the event-built
   * roster when the RPC is absent or times out (~1s).
   */
  async list(): Promise<{ supported: boolean; agents: WireSubagent[] }> {
    if (this.listing) return this.listing;
    this.listing = this.listInner().finally(() => {
      this.listing = null;
    });
    return this.listing;
  }

  private async listInner(): Promise<{ supported: boolean; agents: WireSubagent[] }> {
    if (!this.attached) {
      return { supported: this.supported, agents: this.agents() };
    }
    const bus = this.bus();
    if (!bus) {
      return { supported: this.supported, agents: this.agents() };
    }
    const requestId = `pitether-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
    const replyChannel = `subagents:rpc:list:reply:${requestId}`;
    const reply = await new Promise<unknown | null>((resolve) => {
      let settled = false;
      const finish = (value: unknown | null): void => {
        if (settled) return;
        settled = true;
        unsub();
        clearTimeout(timer);
        resolve(value);
      };
      const unsub = bus.on(replyChannel, (data) => finish(data ?? null));
      const timer = setTimeout(() => finish(null), RPC_LIST_TIMEOUT_MS);
      try {
        bus.emit("subagents:rpc:list", { requestId });
      } catch (err) {
        this.opts.log?.("warn", `subagents rpc:list emit failed: ${String(err)}`);
        finish(null);
      }
    });
    // Merge: reply entries win; entries the manager already swept stay in
    // the roster (the view is session-scoped, the manager is not).
    for (const info of extractListAgents(reply)) {
      const wire = toWireSubagent(info);
      if (!wire) continue;
      this.roster.set(wire.id, wire);
      const sessionFile = str(info.sessionFile);
      if (sessionFile) this.sessionFiles.set(wire.id, sessionFile);
    }
    return { supported: this.supported, agents: this.agents() };
  }

  /**
   * Full transcript for one agent, or null for an unknown id. Missing /
   * unreadable session file: empty entries (the client then shows the
   * roster's result/error summary instead).
   */
  transcript(id: string): SubagentTranscript | null {
    const agent = this.roster.get(id);
    if (!agent) return null;
    const running = agent.status === "running" || agent.status === "queued";
    const sessionFile = this.sessionFiles.get(id);
    if (!sessionFile) {
      return { id, running, truncated: false, entries: [] };
    }
    let text: string;
    try {
      text = readFileSync(sessionFile, "utf8");
    } catch (err) {
      this.opts.log?.("warn", `subagent session file unreadable (${sessionFile}): ${String(err)}`);
      return { id, running, truncated: false, entries: [] };
    }
    const parsed = parseSessionFile(text);
    return { id, running, truncated: parsed.truncated, entries: parsed.entries };
  }

  /**
   * The event bus of the most recently attached session; null after
   * detach. Tests inject a fake bus through `attach`.
   */
  private bus(): SubagentEventBus | null {
    return this.lastBus;
  }
}

/** Pull the agent list out of a `subagents:rpc:list` reply envelope. */
function extractListAgents(reply: unknown): SubagentInfoLike[] {
  if (!reply || typeof reply !== "object") return [];
  const envelope = reply as { success?: unknown; data?: unknown };
  if (envelope.success !== true) return [];
  const data = envelope.data;
  if (!data || typeof data !== "object") return [];
  const agents = (data as { agents?: unknown }).agents;
  return Array.isArray(agents) ? (agents as SubagentInfoLike[]) : [];
}