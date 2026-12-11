import { test } from "node:test";
import assert from "node:assert/strict";

import {
  HistoryBuffer,
  extractImages,
  extractText,
  extractThinking,
  isInternalMessage,
  isNoticeMessage,
  filterContext,
  seedHistory,
  NOTICE_SUFFIX,
  MAX_HISTORY_EVENTS,
} from "../src/history.ts";

/** Minimal valid 1x1 PNG (base64), for image-block seeding tests. */
const PNG_1PX =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=";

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

// ---- paragraph breaks between streamed text blocks / messages ----

test("extractText joins multiple text blocks with a paragraph break", () => {
  // The regression: text blocks used to join with "", gluing separate
  // paragraphs of one message into a single run-on block.
  assert.equal(
    extractText([{ type: "text", text: "first para" }, { type: "text", text: "second para" }]),
    "first para\n\nsecond para",
  );
  // Single block / plain string pass through unchanged.
  assert.equal(extractText([{ type: "text", text: "only" }]), "only");
  assert.equal(extractText("plain string"), "plain string");
  // Non-text blocks are skipped; joined blocks keep the break rule.
  assert.equal(
    extractText([
      { type: "text", text: "a" },
      { type: "image", data: "x", mimeType: "image/png" },
      { type: "text", text: "b" },
    ]),
    "a\n\nb",
  );
  assert.equal(extractText(undefined), "");
});

test("recordMessage prepends a paragraph break between assistant messages of the same turn", () => {
  const h = new HistoryBuffer();
  h.recordMessage({ role: "user", text: "q", timestamp: 1 });
  h.recordMessage({ role: "assistant", text: "first", in_reply_to: "m1", timestamp: 2 });
  h.recordMessage({ role: "assistant", text: "second", in_reply_to: "m1", timestamp: 3 });
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.equal(replay.events.length, 3);
  const deltas = replay.events
    .filter((e) => e.type === "agent_message")
    .map((e) => (e.payload as { delta: string }).delta);
  assert.deepEqual(deltas, ["first", "\n\nsecond"]);
});

test("recordMessage does NOT prepend across turn boundaries", () => {
  const h = new HistoryBuffer();
  h.recordMessage({ role: "assistant", text: "turn one", in_reply_to: "m1", timestamp: 1 });
  h.recordMessage({ role: "user", text: "q2", timestamp: 2 });
  h.recordMessage({ role: "assistant", text: "turn two", in_reply_to: "m2", timestamp: 3 });
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  const deltas = replay.events
    .filter((e) => e.type === "agent_message")
    .map((e) => (e.payload as { delta: string }).delta);
  // A user_message between them ends the previous turn's run: no break.
  assert.deepEqual(deltas, ["turn one", "turn two"]);
  // …and a different in_reply_to never breaks even without a user entry.
  const h2 = new HistoryBuffer();
  h2.recordMessage({ role: "assistant", text: "a", in_reply_to: "x", timestamp: 1 });
  h2.recordMessage({ role: "assistant", text: "b", in_reply_to: "y", timestamp: 2 });
  const r2 = h2.replay();
  if (r2.type !== "session_history") throw new Error("unreachable");
  assert.deepEqual(
    r2.events.map((e) => (e.payload as { delta: string }).delta),
    ["a", "b"],
  );
});

test("recordMessage prepends across thinking/tool events of the same turn", () => {
  // The live tool-call interleaving: text -> tool request/result ->
  // more text, all one turn. The tool events don't touch the client's
  // flat assistant string, so the break rule looks past them.
  const h = new HistoryBuffer();
  h.recordMessage({ role: "user", text: "q", in_reply_to: "m1", timestamp: 1 });
  h.recordMessage({ role: "assistant", text: "checking...", in_reply_to: "m1", timestamp: 2 });
  h.recordEvent({
    type: "tool_request",
    in_reply_to: "m1",
    payload: { type: "tool_request", tool_call_id: "c1", tool: "read", args: {} },
  });
  h.recordEvent({
    type: "tool_result",
    in_reply_to: "m1",
    payload: { type: "tool_result", tool_call_id: "c1", result: "file" },
  });
  h.recordMessage({ role: "assistant", text: "all done.", in_reply_to: "m1", timestamp: 3 });
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  const deltas = replay.events
    .filter((e) => e.type === "agent_message")
    .map((e) => (e.payload as { delta: string }).delta);
  assert.deepEqual(deltas, ["checking...", "\n\nall done."]);
});

test("core invariant: live mirror and resumed replay produce identical text", () => {
  // The regression this fix exists for: a turn with two assistant
  // messages around a tool call must render the same whether it was
  // streamed live (recordMessage path) or replayed from a resumed
  // session's entries (seedHistory path).
  const live = new HistoryBuffer();
  live.recordMessage({ role: "user", text: "do the thing", in_reply_to: undefined, timestamp: 1 });
  live.recordMessage({ role: "assistant", text: "Reading the file now.", in_reply_to: "t1", timestamp: 2 });
  live.recordEvent({
    type: "tool_request",
    in_reply_to: "t1",
    payload: { type: "tool_request", tool_call_id: "call_1", tool: "read", args: { path: "NOTES.md" } },
  });
  live.recordEvent({
    type: "tool_result",
    in_reply_to: "t1",
    payload: { type: "tool_result", tool_call_id: "call_1", result: "file contents" },
  });
  live.recordMessage({ role: "assistant", text: "All done.", in_reply_to: "t1", timestamp: 3 });

  const entries = [
    {
      type: "message",
      timestamp: 1,
      message: { role: "user", content: [{ type: "text", text: "do the thing" }] },
    },
    {
      type: "message",
      timestamp: 2,
      message: {
        role: "assistant",
        content: [
          { type: "text", text: "Reading the file now." },
          { type: "toolCall", id: "call_1", name: "read", arguments: { path: "NOTES.md" } },
        ],
      },
    },
    {
      type: "message",
      timestamp: 2.5,
      message: {
        role: "toolResult",
        toolCallId: "call_1",
        toolName: "read",
        content: [{ type: "text", text: "file contents" }],
        isError: false,
      },
    },
    {
      type: "message",
      timestamp: 3,
      message: { role: "assistant", content: [{ type: "text", text: "All done." }] },
    },
  ];
  const seeded = new HistoryBuffer();
  seedHistory(seeded, entries, idFactory("t"));

  const liveReplay = live.replay();
  const seededReplay = seeded.replay();
  if (liveReplay.type !== "session_history" || seededReplay.type !== "session_history") {
    throw new Error("unreachable");
  }
  // Event ORDER differs by design (the seeder defers a message's text
  // until after any trailing toolResult so the replay reads
  // question -> tool call -> tool result -> answer), but the ACCUMULATED
  // assistant text must be identical: both paths carry the "\n\n" break
  // between the two messages of the turn.
  const liveDeltas = liveReplay.events
    .filter((e) => e.type === "agent_message")
    .map((e) => (e.payload as { delta: string }).delta);
  const seededDeltas = seededReplay.events
    .filter((e) => e.type === "agent_message")
    .map((e) => (e.payload as { delta: string }).delta);
  assert.deepEqual(seededDeltas, liveDeltas);
  assert.deepEqual(liveDeltas, ["Reading the file now.", "\n\nAll done."]);
  // And the client's flat accumulator ends up with the exact same string.
  assert.equal(seededDeltas.join(""), liveDeltas.join(""));
  // Full parity for the agent_message events themselves (payload +
  // correlation), independent of where they sit in the sequence.
  assert.deepEqual(
    seededReplay.events.filter((e) => e.type === "agent_message"),
    liveReplay.events.filter((e) => e.type === "agent_message"),
  );
});

test("seedHistory breaks within one message's text blocks via extractText", () => {
  // A resumed assistant message carrying two text blocks: the recorded
  // delta keeps the internal paragraph break AND a following message of
  // the same turn gets its own break.
  const entries = [
    { type: "message", timestamp: 1, message: { role: "user", content: "q" } },
    {
      type: "message",
      timestamp: 2,
      message: {
        role: "assistant",
        content: [{ type: "text", text: "para one" }, { type: "text", text: "para two" }],
      },
    },
    {
      type: "message",
      timestamp: 3,
      message: { role: "assistant", content: [{ type: "text", text: "para three" }] },
    },
  ];
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory("t"));
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  const deltas = replay.events
    .filter((e) => e.type === "agent_message")
    .map((e) => (e.payload as { delta: string }).delta);
  assert.deepEqual(deltas, ["para one\n\npara two", "\n\npara three"]);
});

test("seedHistory carries tool-result image blocks (passive mirroring parity)", () => {
  // A resumed session's toolResult entries with image blocks (e.g. `read`
  // on a picture) must produce the same tool_result payload shape the live
  // tool_execution_end path broadcasts — same extractor, same budget — or
  // a replay would silently drop mirrored images.
  const png = { type: "image", data: PNG_1PX, mimeType: "image/png" };
  const entries = [
    { type: "message", timestamp: 1, message: { role: "user", content: "look" } },
    {
      type: "message",
      timestamp: 2,
      message: {
        role: "toolResult",
        toolCallId: "call_9",
        toolName: "read",
        content: [{ type: "text", text: "Read image file" }, png, { type: "image", data: "", mimeType: "image/png" }],
        isError: false,
      },
    },
  ];
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory("t"));
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  const ev = replay.events.find((e) => e.type === "tool_result");
  assert.ok(ev);
  assert.deepEqual(ev!.payload, {
    type: "tool_result",
    tool_call_id: "call_9",
    result: "Read image file",
    images: [{ data: PNG_1PX, mime: "image/png" }],
  });

  // Error results mirror images too (a failed read can still carry a
  // partial/processed image block in some providers' shapes).
  const h2 = new HistoryBuffer();
  seedHistory(
    h2,
    [
      { type: "message", timestamp: 1, message: { role: "user", content: "look" } },
      {
        type: "message",
        timestamp: 2,
        message: {
          role: "toolResult",
          toolCallId: "call_8",
          content: [pngBlock()],
          isError: true,
        },
      },
    ],
    idFactory("t"),
  );
  const replay2 = h2.replay();
  if (replay2.type !== "session_history") throw new Error("unreachable");
  const ev2 = replay2.events.find((e) => e.type === "tool_result");
  assert.ok(ev2);
  const p = ev2!.payload as { error?: string; images?: Array<{ data: string; mime: string }> };
  assert.equal(p.error, "tool error");
  assert.equal(p.images?.length, 1);
});

/** A valid image content block for the seed tests above. */
function pngBlock(): { type: "image"; data: string; mimeType: string } {
  return { type: "image", data: PNG_1PX, mimeType: "image/png" };
}

test("clear wipes the buffer", () => {
  const h = new HistoryBuffer();
  h.recordMessage({ role: "user", text: "x", timestamp: 1 });
  h.clear();
  assert.equal(h.length, 0);
  assert.equal(h.wasTruncated, false);
});

// ---- seedHistory: resume seeding from session entries ----

/** Deterministic synthetic turn ids for assertions. */
function idFactory(prefix = "t"): () => string {
  let n = 0;
  return () => `${prefix}${++n}`;
}

test("seedHistory replays a resumed turn in order with a synthetic turn id", () => {
  const entries = [
    // session header + non-message entries are ignored
    { type: "session", version: 3, id: "uuid", timestamp: "2024-12-03T14:00:00.000Z" },
    {
      type: "message",
      id: "a1",
      parentId: null,
      timestamp: "2024-12-03T14:00:01.000Z",
      message: { role: "user", content: [{ type: "text", text: "do the thing" }] },
    },
    {
      type: "message",
      id: "b2",
      parentId: "a1",
      timestamp: 1733234402000,
      message: {
        role: "assistant",
        content: [
          { type: "thinking", thinking: "hmm" },
          { type: "toolCall", id: "call_1", name: "bash", arguments: { command: "ls" } },
          { type: "text", text: "checking..." },
        ],
      },
    },
    {
      type: "message",
      id: "c3",
      parentId: "b2",
      timestamp: "2024-12-03T14:00:03.000Z",
      message: {
        role: "toolResult",
        toolCallId: "call_1",
        toolName: "bash",
        content: [{ type: "text", text: "file.txt" }],
        isError: false,
      },
    },
    { type: "model_change", provider: "openai", modelId: "gpt-4o" },
  ];
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory("u"));
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.deepEqual(
    replay.events.map((e) => e.type),
    ["user_message", "thinking", "tool_request", "tool_result", "agent_message"],
  );
  // Every event after the user entry carries the user entry's synthetic
  // turn id (the user_message itself has none, as in the live path).
  assert.equal(replay.events[0].in_reply_to, undefined);
  for (const e of replay.events.slice(1)) {
    assert.equal(e.in_reply_to, "u1", `event ${e.type} lost correlation`);
  }
  // tool_request payload mirrors the live tool_execution_start broadcast.
  assert.deepEqual(replay.events[2].payload, {
    type: "tool_request",
    tool_call_id: "call_1",
    tool: "bash",
    args: { command: "ls" },
  });
  // tool_result payload mirrors the live tool_execution_end broadcast.
  assert.deepEqual(replay.events[3].payload, {
    type: "tool_result",
    tool_call_id: "call_1",
    result: "file.txt",
  });
});

test("seedHistory keeps a turn boundary for empty-text (attachment-style) user entries", () => {
  const entries = [
    {
      type: "message",
      id: "a",
      timestamp: 1,
      message: {
        role: "user",
        content: [{ type: "image", data: "x", mimeType: "image/png" }],
      },
    },
    {
      type: "message",
      id: "b",
      timestamp: 2,
      message: { role: "assistant", content: [{ type: "text", text: "answer" }] },
    },
  ];
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory("e"));
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  // The image-only user entry still emits a (empty-text) user_message:
  // without it the answer would merge into a previous turn's card.
  assert.deepEqual(replay.events.map((e) => e.type), ["user_message", "agent_message"]);
  // …and it carries the attachment itself, so the replay renders the
  // image instead of an empty text bubble.
  assert.deepEqual(
    (replay.events[0].payload as { data?: { text?: string; images?: unknown } }).data,
    { text: "", images: [{ data: "x", mime: "image/png" }] },
  );
  assert.equal(replay.events[1].in_reply_to, "e1");
});

test("recordMessage carries user image attachments into the echo", () => {
  const h = new HistoryBuffer();
  h.recordMessage({
    role: "user",
    text: "look",
    images: [{ data: "AAA", mime: "image/png" }],
    timestamp: 1,
  });
  h.recordMessage({ role: "user", text: "plain", timestamp: 2 });
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.deepEqual(
    (replay.events[0].payload as { data?: unknown }).data,
    { text: "look", images: [{ data: "AAA", mime: "image/png" }] },
  );
  // Text-only turns omit the key entirely (older clients keep working).
  assert.deepEqual((replay.events[1].payload as { data?: unknown }).data, { text: "plain" });
});

test("extractImages maps Pi image blocks to the wire form and skips malformed ones", () => {
  assert.deepEqual(extractImages([{ type: "image", data: "x", mimeType: "image/png" }]), [
    { data: "x", mime: "image/png" },
  ]);
  assert.deepEqual(
    extractImages([
      { type: "text", text: "hi" },
      { type: "image", data: "", mimeType: "image/png" }, // empty data: skipped
      { type: "image", data: "y" }, // no mime: skipped
      { type: "image", data: "z", mimeType: "image/webp" },
      "junk",
      null,
    ]),
    [{ data: "z", mime: "image/webp" }],
  );
  assert.deepEqual(extractImages("plain string"), []);
  assert.deepEqual(extractImages(undefined), []);
});

test("seedHistory carries image attachments from resumed session entries", () => {
  const entries = [
    {
      type: "message",
      id: "a",
      timestamp: 1,
      message: {
        role: "user",
        content: [
          { type: "image", data: "IMG", mimeType: "image/jpeg" },
          { type: "text", text: "what is this?" },
        ],
      },
    },
  ];
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory("s"));
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.deepEqual(
    (replay.events[0].payload as { data?: unknown }).data,
    { text: "what is this?", images: [{ data: "IMG", mime: "image/jpeg" }] },
  );
});

test("seedHistory truncates at turn boundaries, never mid-turn", () => {
  const entries: unknown[] = [];
  const turns = Math.ceil((MAX_HISTORY_EVENTS + 50) / 2);
  for (let i = 0; i < turns; i++) {
    entries.push({
      type: "message",
      id: `u${i}`,
      timestamp: i,
      message: { role: "user", content: [{ type: "text", text: `q${i}` }] },
    });
    entries.push({
      type: "message",
      id: `a${i}`,
      timestamp: i,
      message: { role: "assistant", content: [{ type: "text", text: `r${i}` }] },
    });
  }
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory("c"));
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.ok(replay.events.length <= MAX_HISTORY_EVENTS);
  assert.equal(replay.truncated, true);
  // The replay opens on a turn boundary (a user message), never with
  // orphaned thinking/tool events or a half turn.
  assert.equal(replay.events[0].type, "user_message");
  assert.equal(
    (replay.events[0].payload as { data?: { text?: string } }).data?.text,
    `q${turns - MAX_HISTORY_EVENTS / 2}`,
  );
});

test("seedHistory skips internal and notice messages", () => {
  const entries = [
    {
      type: "message",
      timestamp: 1,
      message: { role: "user", content: [{ type: "text", text: "real prompt" }] },
    },
    {
      type: "message",
      timestamp: 2,
      message: { role: "user", customType: "pitether:preview", content: "internal" },
    },
    {
      type: "message",
      timestamp: 3,
      message: { role: "custom", customType: "foo-notice", content: "a toast" },
    },
    {
      type: "message",
      timestamp: 4,
      message: { role: "assistant", content: [{ type: "text", text: "answer" }] },
    },
  ];
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory());
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.deepEqual(
    replay.events.map((e) => e.type),
    ["user_message", "agent_message"],
  );
  const payload = JSON.stringify(replay.events);
  assert.ok(!payload.includes("internal"));
  assert.ok(!payload.includes("toast"));
});

test("seedHistory of a long session keeps the most recent MAX_HISTORY_EVENTS", () => {
  const entries = Array.from({ length: MAX_HISTORY_EVENTS + 10 }, (_, i) => ({
    type: "message",
    timestamp: i,
    message: { role: "user", content: [{ type: "text", text: `msg ${i}` }] },
  }));
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory());
  assert.equal(h.length, MAX_HISTORY_EVENTS);
  assert.equal(h.wasTruncated, true);
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.equal(replay.truncated, true);
  // Oldest 10 shifted out; the most recent survives.
  const first = replay.events[0].payload as { data?: { text?: string } };
  const last = replay.events[replay.events.length - 1].payload as { data?: { text?: string } };
  assert.equal(first.data?.text, `msg 10`);
  assert.equal(last.data?.text, `msg ${MAX_HISTORY_EVENTS + 9}`);
});

test("seedHistory skips garbage entries without throwing", () => {
  const entries: unknown[] = [
    null,
    42,
    "nonsense",
    [],
    { type: "unknown_future_type" },
    { type: "message" }, // no message field
    { type: "message", message: null },
    { type: "message", message: { role: "user" } }, // no content: no event, no throw
    {
      type: "message",
      message: { role: "assistant", content: [null, 5, { type: "text" }, { type: "text", text: "ok" }] },
    },
  ];
  const h = new HistoryBuffer();
  seedHistory(h, entries, idFactory());
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.deepEqual(
    replay.events.map((e) => e.type),
    ["agent_message"],
  );
  assert.equal(replay.truncated, false);
});

test("seedHistory records tool errors with the 'tool error' fallback", () => {
  const h = new HistoryBuffer();
  seedHistory(
    h,
    [
      {
        type: "message",
        timestamp: 1,
        message: { role: "user", content: "q" },
      },
      {
        type: "message",
        timestamp: 2,
        message: {
          role: "toolResult",
          toolCallId: "call_9",
          toolName: "bash",
          content: [],
          isError: true,
        },
      },
      {
        type: "message",
        timestamp: 3,
        message: {
          role: "toolResult",
          toolCallId: "call_a",
          toolName: "bash",
          content: [{ type: "text", text: "boom" }],
          isError: true,
        },
      },
    ],
    idFactory(),
  );
  const replay = h.replay();
  if (replay.type !== "session_history") throw new Error("unreachable");
  assert.deepEqual(replay.events[1].payload, {
    type: "tool_result",
    tool_call_id: "call_9",
    error: "tool error",
  });
  assert.deepEqual(replay.events[2].payload, {
    type: "tool_result",
    tool_call_id: "call_a",
    error: "boom",
  });
  // Both results correlate with the user entry's turn id.
  assert.equal(replay.events[1].in_reply_to, "t1");
  assert.equal(replay.events[2].in_reply_to, "t1");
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