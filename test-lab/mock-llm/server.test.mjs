import { test } from "node:test";
import assert from "node:assert/strict";

import { createMockServer } from "./server.mjs";

async function withServer(fn) {
  const server = createMockServer();
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const port = server.address().port;
  try {
    await fn(`http://127.0.0.1:${port}`);
  } finally {
    server.closeAllConnections?.();
    await new Promise((r) => server.close(r));
  }
}

function collectSse(text) {
  const chunks = [];
  for (const line of text.split("\n")) {
    if (!line.startsWith("data: ")) continue;
    const payload = line.slice(6).trim();
    if (payload === "[DONE]") continue;
    chunks.push(JSON.parse(payload));
  }
  return chunks;
}

test("healthz + models", async () => {
  await withServer(async (base) => {
    const h = await fetch(`${base}/healthz`);
    assert.equal(h.status, 200);
    const m = await (await fetch(`${base}/v1/models`)).json();
    assert.equal(m.data[0].id, "mock-chat");
  });
});

test("streams a canned reply word by word", async () => {
  await withServer(async (base) => {
    const res = await fetch(`${base}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        model: "mock-chat",
        stream: true,
        messages: [{ role: "user", content: "hi" }],
      }),
    });
    assert.equal(res.headers.get("content-type"), "text/event-stream");
    const chunks = collectSse(await res.text());
    const deltas = chunks.map((c) => c.choices[0].delta.content ?? "");
    const full = deltas.join("");
    assert.ok(full.startsWith("Hello from the mock LLM!"));
    assert.ok(chunks.length > 5, "should be multiple chunks");
    assert.equal(chunks.at(-1).choices[0].finish_reason, "stop");
  });
});

test("tool trigger emits a read tool call, then completes after the result", async () => {
  await withServer(async (base) => {
    const post = async (messages) => {
      const res = await fetch(`${base}/v1/chat/completions`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ model: "mock-chat", stream: true, messages }),
      });
      return collectSse(await res.text());
    };

    const first = await post([{ role: "user", content: "please [TOOL] now" }]);
    const toolCalls = first
      .map((c) => c.choices[0].delta.tool_calls?.[0])
      .filter(Boolean);
    assert.ok(toolCalls.length >= 1);
    assert.equal(toolCalls[0].function.name, "read");
    const args = toolCalls.map((t) => t.function.arguments ?? "").join("");
    assert.deepEqual(JSON.parse(args), { path: "NOTES.md" });
    assert.equal(first.at(-1).choices[0].finish_reason, "tool_calls");

    const second = await post([
      { role: "user", content: "please [TOOL] now" },
      { role: "assistant", content: null, tool_calls: [{}] },
      { role: "tool", tool_call_id: "call_mock_1", content: "file contents" },
    ]);
    const full = second
      .map((c) => c.choices[0].delta.content ?? "")
      .join("");
    assert.ok(full.includes("Tool result received"));
  });
});

test("[SENDIMAGE] fires again in a session that already has tool results", async () => {
  await withServer(async (base) => {
    const post = async (messages) => {
      const res = await fetch(`${base}/v1/chat/completions`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ model: "mock-chat", stream: true, messages }),
      });
      return collectSse(await res.text());
    };

    // Dirty context: an older turn's tool result sits BEFORE the current
    // [SENDIMAGE] user message. The plan must key off "tool result since the
    // last user message", not "any tool result", or the call would be
    // suppressed and the gate E2E (two [SENDIMAGE] turns in one context)
    // would never exercise send_image a second time.
    const dirty = [
      { role: "user", content: "older turn [TOOL]" },
      { role: "assistant", content: null, tool_calls: [{}] },
      { role: "tool", tool_call_id: "call_mock_1", content: "file contents" },
      { role: "assistant", content: "done" },
      { role: "user", content: "please [SENDIMAGE] now" },
    ];
    const first = await post(dirty);
    const toolCalls = first
      .map((c) => c.choices[0].delta.tool_calls?.[0])
      .filter(Boolean);
    assert.ok(toolCalls.length >= 1, "send_image call expected despite older tool results");
    assert.equal(toolCalls[0].function.name, "send_image");
    assert.equal(first.at(-1).choices[0].finish_reason, "tool_calls");

    // Second pass: this turn's tool result now sits after the last user
    // message -> short completion, no new tool call.
    const second = await post([
      ...dirty,
      { role: "assistant", content: null, tool_calls: [{}] },
      { role: "tool", tool_call_id: "call_mock_1", content: "sent" },
    ]);
    const calls2 = second.map((c) => c.choices[0].delta.tool_calls?.[0]).filter(Boolean);
    assert.equal(calls2.length, 0);
    const full = second.map((c) => c.choices[0].delta.content ?? "").join("");
    assert.ok(full.includes("Image sent to the user"));
  });
});

test("non-streaming response shape", async () => {
  await withServer(async (base) => {
    const res = await fetch(`${base}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        model: "mock-chat",
        messages: [{ role: "user", content: [{ type: "text", text: "hi" }] }],
      }),
    });
    const body = await res.json();
    assert.equal(body.choices[0].message.role, "assistant");
    assert.ok(body.choices[0].message.content.startsWith("Hello"));
  });
});

test("slow trigger produces many chunks (cancel testing)", async () => {
  await withServer(async (base) => {
    const res = await fetch(`${base}/v1/chat/completions`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        model: "mock-chat",
        stream: true,
        messages: [{ role: "user", content: "[SLOW] go" }],
      }),
    });
    const chunks = collectSse(await res.text());
    assert.ok(chunks.length >= 40);
    assert.ok(chunks.at(-2).choices[0].delta.content.includes("40/40"));
  });
});