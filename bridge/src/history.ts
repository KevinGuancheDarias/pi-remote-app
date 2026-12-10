/**
 * In-memory session mirror + history replay buffer (pure, unit-testable).
 *
 * Fed by `message_end` / tool events; on client (re)connect the bridge
 * replays `session_history` as a full substitution — the client replaces
 * its local cache with exactly this.
 */
import type { AgentMsg, HistoryEvent } from "./wire.ts";

export const MAX_HISTORY_EVENTS = 500;

export interface MirrorMessage {
  role: "user" | "assistant";
  text: string;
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
    const payload: AgentMsg =
      msg.role === "user"
        ? { type: "action_ok", action: "user_echo", data: { text: msg.text } }
        : { type: "agent_chunk", delta: msg.text };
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
}

/**
 * Join the `thinking` field of every `type === "thinking"` content block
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