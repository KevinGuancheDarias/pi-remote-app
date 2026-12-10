import { test } from "node:test";
import assert from "node:assert/strict";

import {
  HistoryBuffer,
  extractThinking,
  isInternalMessage,
  isNoticeMessage,
  filterContext,
  NOTICE_SUFFIX,
  MAX_HISTORY_EVENTS,
} from "../src/history.ts";

test("records assistant and user messages", () => {
  const h = new HistoryBuffer();
  h.recordMessage({ role: "user", text: "hi", timestamp: 1 });
  h.recordMessage({ role: "assistant", text: "hello", in_reply_to: "m1", timestamp: 2 });
  assert.equal(h.length, 2);
  const replay = h.replay();
  assert.equal(replay.type, "session_history");
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.equal(replay.events.length, 2);
  assert.equal(replay.events[0].type, "user_message");
  assert.equal(replay.events[1].in_reply_to, "m1");
  assert.equal(replay.truncated, false);
});

test("truncates at MAX_HISTORY_EVENTS and flags it", () => {
  const h = new HistoryBuffer();
  for (let i = 0; i < MAX_HISTORY_EVENTS + 10; i++) {
    h.recordMessage({ role: "assistant", text: `msg ${i}`, timestamp: i });
  }
  assert.equal(h.length, MAX_HISTORY_EVENTS);
  assert.equal(h.wasTruncated, true);
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.equal(replay.truncated, true);
  // oldest events dropped
  assert.notEqual((replay.events[0].payload as { delta?: string }).delta, "msg 0");
});

test("extractThinking joins thinking blocks, ignores other shapes", () => {
  // Mixed blocks: only type==="thinking" text blocks contribute, joined in
  // order; text blocks and tool calls are ignored.
  const content = [
    { type: "thinking", thinking: "first thought", thinkingSignature: "sig" },
    { type: "text", text: "answer" },
    { type: "thinking", thinking: "second thought" },
    { type: "toolCall", name: "bash" },
  ];
  assert.equal(extractThinking(content), "first thought\n\nsecond thought");
  // Missing/non-string fields are skipped, not stringified.
  assert.equal(
    extractThinking([{ type: "thinking" }, { type: "thinking", thinking: 42 }]),
    "",
  );
  // Non-array / empty content.
  assert.equal(extractThinking("plain string"), "");
  assert.equal(extractThinking(undefined), "");
  assert.equal(extractThinking([]), "");
});

test("thinking history entry precedes the assistant text of the same turn", () => {
  // Mirrors the message_end call site: recordThinking BEFORE recordMessage,
  // so replay shows the thinking block above the answer.
  const h = new HistoryBuffer();
  h.recordMessage({ role: "user", text: "q", in_reply_to: "m1", timestamp: 1 });
  h.recordThinking("pondering...", "m1");
  h.recordMessage({ role: "assistant", text: "answer", in_reply_to: "m1", timestamp: 2 });
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.equal(replay.events.length, 3);
  assert.deepEqual(
    replay.events.map((e) => e.type),
    ["user_message", "thinking", "agent_message"],
  );
  const thinking = replay.events[1];
  assert.equal(thinking.in_reply_to, "m1");
  assert.deepEqual(thinking.payload, { type: "thinking", text: "pondering..." });
});

test("clear wipes the buffer", () => {
  const h = new HistoryBuffer();
  h.recordMessage({ role: "user", text: "x", timestamp: 1 });
  h.clear();
  assert.equal(h.length, 0);
  assert.equal(h.wasTruncated, false);
});

test("internal message filter", () => {
  assert.ok(isInternalMessage("pitether:preview"));
  assert.ok(isInternalMessage("pitether:mesh"));
  assert.ok(!isInternalMessage("other:thing"));
  assert.ok(!isInternalMessage(undefined));

  const messages = [
    { role: "user", content: "a" },
    { role: "custom", customType: "pitether:preview", content: "secret" },
    { role: "assistant", content: "b" },
  ];
  const filtered = filterContext(messages);
  assert.equal(filtered.length, 2);
  assert.ok(filtered.every((m) => m.customType !== "pitether:preview"));
});

test("notice message classification (-notice suffix)", () => {
  assert.ok(isNoticeMessage("planloop-notice"));
  assert.ok(isNoticeMessage("some-ext-notice"));
  assert.ok(!isNoticeMessage("pitether:preview"));
  assert.ok(!isNoticeMessage("notices"));
  assert.ok(!isNoticeMessage("notice"));
  assert.ok(!isNoticeMessage(undefined));
  assert.equal(NOTICE_SUFFIX, "-notice");
});

test("core invariant: notices never enter the LLM context or history", () => {
  // filterContext strips notices alongside internal messages — the only
  // channel left is the explicit ui_notice broadcast.
  const messages = [
    { role: "user", content: "a" },
    { role: "custom", customType: "planloop-notice", content: "Plan-loop mode OFF." },
    { role: "custom", customType: "pitether:preview", content: "internal" },
    { role: "assistant", content: "b" },
  ];
  const filtered = filterContext(messages);
  assert.equal(filtered.length, 2);
  assert.ok(filtered.every((m) => m.customType === undefined));

  // HistoryBuffer only records what the bridge hands it; a `-notice`
  // customType must never be recorded (asserted at the message_end call
  // site), so replay stays clean even if notices stream past.
  const h = new HistoryBuffer();
  h.recordMessage({ role: "user", text: "q", timestamp: 1 });
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.equal(replay.events.length, 1);
});