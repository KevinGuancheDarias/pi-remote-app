/**
 * In-memory session mirror + history replay buffer (pure, unit-testable).
 *
 * Fed by `message_end` / tool events; on client (re)connect the bridge
 * replays `session_history` as a full substitution — the client replaces
 * its local cache with exactly this.
 */
import type { AgentMsg, HistoryEvent, WireImage } from "./wire.ts";
import { extractToolResultImages } from "./images.ts";

export const MAX_HISTORY_EVENTS = 500;

export interface MirrorMessage {
  role: "user" | "assistant";
  text: string;
  /** Image attachments (user messages only), wire form `{data, mime}`. */
  images?: WireImage[];
  in_reply_to?: string;
  timestamp: number;
}

export class HistoryBuffer {
  private events: HistoryEvent[] = [];
  private truncated = false;

  get length(): number {
    return this.events.length;
  }

  get wasTruncated(): boolean {
    return this.truncated;
  }

  /** Record a finalized message (from message_end). */
  recordMessage(msg: MirrorMessage): void {
    // Assistant text of a later message in the SAME turn gets a "\n\n"
    // paragraph break: the client accumulates a turn's assistant text
    // into one flat string, so without it consecutive messages (and the
    // streamed blocks between them) run together mid-sentence.
    const text =
      msg.role === "assistant" && msg.text && needsParagraphBreak(this.events, msg.in_reply_to)
        ? `\n\n${msg.text}`
        : msg.text;
    const payload: AgentMsg =
      msg.role === "user"
        ? {
            type: "action_ok",
            action: "user_echo",
            // Images ride along so a reconnect replay keeps attachments;
            // the key is omitted entirely for text-only turns.
            data: { text: msg.text, ...(msg.images?.length ? { images: msg.images } : {}) },
          }
        : { type: "agent_chunk", delta: text };
    this.append({
      type: msg.role === "user" ? "user_message" : "agent_message",
      in_reply_to: msg.in_reply_to,
      payload,
    });
  }

  /**
   * Record a finalized thinking block (from message_end), replayed as a
   * `"thinking"` history event. Call BEFORE the assistant-text entry of
   * the same message so replay order matches the transcript.
   */
  recordThinking(thinking: string, inReplyTo?: string): void {
    this.append({
      type: "thinking",
      in_reply_to: inReplyTo,
      payload: { type: "thinking", text: thinking },
    });
  }

  recordEvent(event: HistoryEvent): void {
    this.append(event);
  }

  private append(event: HistoryEvent): void {
    this.events.push(event);
    if (this.events.length > MAX_HISTORY_EVENTS) {
      this.events.shift();
      this.truncated = true;
    }
  }

  /** Full substitution payload for a (re)connecting client. */
  replay(): AgentMsg {
    return {
      type: "session_history",
      events: this.events.slice(),
      truncated: this.truncated,
    };
  }

  /** Wipe (e.g. after a new session). */
  clear(): void {
    this.events = [];
    this.truncated = false;
  }

  /**
   * Flag the replay as truncated. Used by {@link seedHistory}, which
   * drops whole turns from the front to respect the cap and would
   * otherwise never trip the buffer's own shift-based flag.
   */
  markTruncated(): void {
    this.truncated = true;
  }
}

/**
 * Join the text blocks of an assistant/user message content (plain string
 * or multimodal content array) with paragraph breaks, so separate blocks
 * render as separate paragraphs client-side. Lenient by design:
 * unknown/malformed shapes yield "" instead of throwing.
 */
export function extractText(content: unknown): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content
      .filter((c): c is { type: "text"; text: string } => {
        const block = c as { type?: string; text?: string };
        return block?.type === "text" && typeof block.text === "string";
      })
      .map((c) => c.text)
      .join("\n\n");
  }
  return "";
}

/**
 * Paragraph-break rule shared by the live recorder (HistoryBuffer)
 * and the resume seeder (seedHistory): an assistant-text event about to
 * be appended after `events` needs a "\n\n" prefix when the most recent
 * assistant text recorded for the SAME turn (same `in_reply_to`) was
 * non-empty. Thinking / tool-request / tool-result events in between do
 * not reset the rule — they don't touch the client's flat assistant
 * string — but a `user_message` boundary ends the previous turn's run.
 */
export function needsParagraphBreak(
  events: readonly HistoryEvent[],
  inReplyTo: string | undefined,
): boolean {
  for (let i = events.length - 1; i >= 0; i--) {
    const ev = events[i];
    if (ev.type === "user_message") return false;
    if (ev.type !== "agent_message") continue;
    if (ev.in_reply_to !== inReplyTo) return false;
    const delta = (ev.payload as { delta?: unknown }).delta;
    return typeof delta === "string" && delta.length > 0;
  }
  return false;
}

/** Extract image attachment blocks from message content, mapped to the
 * wire form `{data, mime}` (Pi carries `{type:"image", data, mimeType}`).
 * Malformed blocks are skipped defensively — the mirror never throws. */
export function extractImages(content: unknown): WireImage[] {
  if (!Array.isArray(content)) return [];
  return content
    .filter(
      (c): c is { type: "image"; data: string; mimeType: string } => {
        const block = c as { type?: string; data?: string; mimeType?: string };
        return (
          block?.type === "image" &&
          typeof block.data === "string" &&
          block.data.length > 0 &&
          typeof block.mimeType === "string"
        );
      },
    )
    .map((c) => ({ data: c.data, mime: c.mimeType }));
}

/** Clamp a string to `max` chars with an ellipsis marker (live mirror cap). */
export function truncate(s: string, max: number): string {
  return s.length > max ? `${s.slice(0, max)}…` : s;
}

/** Join the `thinking` field of every `type === "thinking"` content block
 * of an assistant message. Display-only (never sent to the LLM); returns
 * "" when the message has no thinking blocks or a malformed shape.
 */
export function extractThinking(content: unknown): string {
  if (!Array.isArray(content)) return "";
  return content
    .filter((c): c is { type: "thinking"; thinking: string } => {
      const block = c as { type?: string; thinking?: unknown };
      return block?.type === "thinking" && typeof block.thinking === "string";
    })
    .map((c) => c.thinking)
    .join("\n\n");
}

/**
 * Internal-message filter: messages injected by the bridge itself (queue
 * drains, previews) carry a customType prefix and must never leak into the
 * LLM context or the mirrored history.
 */
export const INTERNAL_PREFIX = "pitether:";

export function isInternalMessage(customType: string | undefined): boolean {
  return !!customType && customType.startsWith(INTERNAL_PREFIX);
}

/**
 * UI-notice convention: any cooperating extension may post a status
 * notification by sending a custom message whose `customType` ends in
 * `-notice` (e.g. `planloop-notice`). The bridge mirrors these to clients
 * as ephemeral toasts — they must never reach the LLM context or the
 * replay history either.
 */
export const NOTICE_SUFFIX = "-notice";

export function isNoticeMessage(customType: string | undefined): boolean {
  return !!customType && customType.endsWith(NOTICE_SUFFIX);
}

/** Filter a message list for the `context` event hook. */
export function filterContext<T extends { customType?: string }>(messages: T[]): T[] {
  return messages.filter((m) => !isInternalMessage(m.customType) && !isNoticeMessage(m.customType));
}

// ---- session-resume seeding ----

/**
 * Join the text blocks of a toolResult message content with newlines —
 * mirrors the live tool_execution_end broadcast (which joins with "\n",
 * unlike extractText's "" join for chat messages).
 */
function toolResultText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((c): c is { type: "text"; text: string } => {
      const block = c as { type?: string; text?: string };
      return block?.type === "text" && typeof block.text === "string";
    })
    .map((c) => c.text)
    .join("\n");
}

/** Entry timestamps: ISO strings in session files, ms in the live path. */
function toTimestamp(ts: unknown): number {
  if (typeof ts === "number" && Number.isFinite(ts)) return ts;
  if (typeof ts === "string") {
    const parsed = Date.parse(ts);
    return Number.isFinite(parsed) ? parsed : 0;
  }
  return 0;
}

/**
 * Seed the replay buffer from a resumed session's entries (the active
 * branch, as returned by `ctx.sessionManager.getEntries()`), so a bridge
 * that restarts with a resumed Pi session replays the existing transcript
 * instead of a full-substitution empty buffer that wipes the client's view.
 *
 * Emits events with the SAME shapes the live message_end /
 * tool_execution_start / tool_execution_end paths broadcast, so the client
 * renders seeded history unchanged. Internal (`pitether:`) and notice
 * (`-notice`) messages are skipped (same filters as the live path); every
 * other entry type (session header, model/thinking changes, compaction,
 * custom entries, …) is skipped. Malformed entries are skipped defensively —
 * the seeder never throws.
 *
 * Within one assistant message the emitted order is thinking → tool calls
 * → text: the text is buffered and flushed after any following toolResult
 * entry (and before the next user entry / at the end), so the replayed
 * transcript reads question → thought → tool call → tool result → answer,
 * matching how the conversation actually unfolded.
 */
export function seedHistory(
  history: HistoryBuffer,
  entries: unknown[],
  newId: () => string,
): void {
  // Synthetic turn-correlation id per user entry: events after a user
  // message carry it as in_reply_to, matching the live path (which seeds
  // currentTurnId from the user_message envelope).
  let turnId: string | undefined;
  // Buffered assistant text of the current message (flushed after any
  // trailing toolResult so the answer follows the tool output).
  let pendingText: { text: string; timestamp: number } | null = null;
  // Collected LOCALLY (no cap) so the turn-aware truncation below can
  // drop whole turns from the front; the buffer's own shift-based cap
  // would otherwise cut mid-turn and leave orphaned thinking/tool events.
  const events: HistoryEvent[] = [];
  const flushPendingText = (): void => {
    if (!pendingText) return;
    // Same paragraph-break rule as the live recordMessage path, applied
    // to the locally-built events (which end up recorded verbatim via
    // recordEvent), so a resumed replay matches the live mirror exactly.
    const delta = needsParagraphBreak(events, turnId)
      ? `\n\n${pendingText.text}`
      : pendingText.text;
    events.push({
      type: "agent_message",
      in_reply_to: turnId,
      payload: { type: "agent_chunk", delta },
    });
    pendingText = null;
  };
  for (const raw of entries) {
    try {
      if (raw === null || typeof raw !== "object") continue;
      const entry = raw as { type?: unknown; timestamp?: unknown; message?: unknown };
      if (entry.type !== "message") continue;
      const msg = entry.message;
      if (msg === null || typeof msg !== "object") continue;
      const m = msg as {
        role?: unknown;
        customType?: unknown;
        content?: unknown;
        toolCallId?: unknown;
        isError?: unknown;
      };
      const customType = typeof m.customType === "string" ? m.customType : undefined;
      if (isInternalMessage(customType) || isNoticeMessage(customType)) continue;
      const timestamp = toTimestamp(entry.timestamp);

      if (m.role === "user") {
        // Flush the previous turn's answer before rotating the turn id.
        flushPendingText();
        // A user entry starts a new turn — rotate the correlation id even
        // when the text is empty (e.g. an images-only or malformed entry).
        turnId = newId();
        // Record every structurally valid user entry, even with empty
        // text (images-only / attachment-style): without a
        // `user_message` event the turn has no boundary client-side and
        // its thinking/answer would merge into the previous turn's card.
        // Contentless (garbage) entries are skipped, as before.
        if (Array.isArray(m.content) || typeof m.content === "string") {
          const text = extractText(m.content);
          const images = extractImages(m.content);
          events.push({
            type: "user_message",
            payload: {
              type: "action_ok",
              action: "user_echo",
              // Attachments ride along (same shape as recordMessage) so a
              // resumed session replays images, not just their text.
              data: { text, ...(images.length ? { images } : {}) },
            },
          });
        }
        continue;
      }

      if (m.role === "assistant") {
        // Order mirrors the live transcript: thinking block first, then
        // tool calls; the message text is buffered until after any
        // following toolResult entry.
        flushPendingText();
        const thinking = extractThinking(m.content);
        if (thinking) {
          events.push({
            type: "thinking",
            in_reply_to: turnId,
            payload: { type: "thinking", text: thinking },
          });
        }
        if (Array.isArray(m.content)) {
          for (const part of m.content) {
            if (part === null || typeof part !== "object") continue;
            const p = part as { type?: unknown; id?: unknown; name?: unknown; arguments?: unknown };
            if (p.type !== "toolCall") continue;
            events.push({
              type: "tool_request",
              in_reply_to: turnId,
              payload: {
                type: "tool_request",
                tool_call_id: String(p.id ?? ""),
                tool: String(p.name ?? ""),
                args: p.arguments ?? {},
              },
            });
          }
        }
        const text = extractText(m.content);
        if (text) {
          pendingText = { text, timestamp };
        }
        continue;
      }

      if (m.role === "toolResult") {
        const text = toolResultText(m.content);
        // Passive mirroring parity: the live tool_execution_end path
        // attaches result image blocks to the tool_result event; the seed
        // must produce the same payload or a resumed replay would drop
        // them (same extractor, same budget).
        const images = extractToolResultImages(m.content);
        const toolCallId = String(m.toolCallId ?? "");
        events.push({
          type: "tool_result",
          in_reply_to: turnId,
          payload: {
            type: "tool_result",
            tool_call_id: toolCallId,
            ...(m.isError === true
              ? { error: text || "tool error" }
              : { result: truncate(text, 4000) }),
            ...(images.length ? { images } : {}),
          },
        });
        continue;
      }
      // system / custom roles and anything else: not part of the mirror.
    } catch {
      /* defensive: seeding must never throw */
    }
  }
  flushPendingText();

  // Turn-aware cap: drop whole turns from the front until the remainder
  // fits, starting ON a user_message boundary so the replay never opens
  // mid-turn (orphaned thinking/tool events would otherwise attach to the
  // wrong card client-side).
  let start = Math.max(0, events.length - MAX_HISTORY_EVENTS);
  if (start > 0) {
    // Only when dropping a prefix: advance to the first whole-turn
    // boundary so the replay never opens mid-turn. Short seeds keep
    // their leading events as-is (a session may legitimately start
    // with a non-user entry only in degenerate/garbage inputs).
    while (start < events.length && events[start].type !== "user_message") start++;
  }
  if (start > 0) history.markTruncated();
  for (const event of events.slice(start)) history.recordEvent(event);
}