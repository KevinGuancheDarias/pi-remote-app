// Dependency-free OpenAI-compatible streaming mock for the PiTether test
// lab. Speaks just enough of POST /v1/chat/completions (stream + non-stream)
// for Pi's `openai-completions` client, with deterministic canned behavior:
//
//   default  -> streams a canned short reply, word by word
//   [TOOL]   -> first pass emits a `read` tool call; after the tool result
//               arrives, streams a canned completion
//   [SLOW]   -> streams 40 numbered chunks 150ms apart (cancel testing)
//
// Env: MOCK_PORT (default 8099), MOCK_DELAY_MS (word delay, default 20).

import { createServer } from "node:http";

const PORT = Number(process.env.MOCK_PORT ?? 8099);
const WORD_DELAY_MS = Number(process.env.MOCK_DELAY_MS ?? 20);
const SLOW_CHUNKS = 40;
const SLOW_DELAY_MS = 150;

const CANNED_REPLY =
  "Hello from the mock LLM! This is a canned **streamed** response. é🌍";
const CANNED_TOOL_DONE = "Tool result received. The read worked. All done.";
const TOOL_NAME = "read";
const TOOL_ARGS = { path: "NOTES.md" };
// Shared convention with e2e/agent-images.spec.js: the spec writes a valid
// PNG to this path before triggering [SENDIMAGE] / [IMGREAD]; the mock
// references it in the tool-call args (it cannot know when the file lands).
const E2E_IMAGE_PATH = "/tmp/pitether-e2e-image.png";

let reqSeq = 0;

function lastUserText(messages) {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const m = messages[i];
    if (m.role !== "user") continue;
    if (typeof m.content === "string") return m.content;
    if (Array.isArray(m.content)) {
      return m.content
        .filter((c) => c.type === "text" || c.type === "input_text")
        .map((c) => c.text ?? "")
        .join(" ");
    }
  }
  return "";
}

function sawToolResult(messages) {
  return messages.some((m) => m.role === "tool");
}

/**
 * True when a tool result arrived AFTER the most recent user message —
 * i.e. the current turn's tool call already came back. Unlike sawToolResult
 * (any tool result in the whole conversation), this stays correct when the
 * same trigger is fired again in a session that already has tool results in
 * its history (e.g. the send_image gate E2E fires [SENDIMAGE] twice in one
 * context: the first turn's result must not suppress the second turn's call).
 */
function sawToolResultSinceLastUser(messages) {
  let lastUser = -1;
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i].role === "user") {
      lastUser = i;
      break;
    }
  }
  if (lastUser < 0) return false;
  return messages.slice(lastUser + 1).some((m) => m.role === "tool");
}

function planFor(messages) {
  const text = lastUserText(messages);
  if (text.includes("[TOOL]")) {
    return sawToolResult(messages)
      ? { kind: "text", text: CANNED_TOOL_DONE, delay: WORD_DELAY_MS }
      : {
          kind: "tool",
          tool: TOOL_NAME,
          args: TOOL_ARGS,
          lead: "Reading the file now. ",
        };
  }
  if (text.includes("[SENDIMAGE]")) {
    // The bridge-registered send_image tool: first pass emits the call,
    // then a short completion once the (text-only) tool result arrives.
    // "Since the last user message" (not "anywhere in history") so a second
    // [SENDIMAGE] turn in an already-tool-using session still fires the call.
    return sawToolResultSinceLastUser(messages)
      ? { kind: "text", text: "Image sent to the user. All done.", delay: WORD_DELAY_MS }
      : {
          kind: "tool",
          tool: "send_image",
          args: { path: E2E_IMAGE_PATH, caption: "e2e chart" },
          lead: "Sending the image now. ",
        };
  }
  if (text.includes("[IMGREAD]")) {
    // Pi's read tool returns image content blocks for image files — the
    // bridge's passive mirroring must surface them on the tool card.
    return sawToolResult(messages)
      ? { kind: "text", text: "Image read. All done.", delay: WORD_DELAY_MS }
      : {
          kind: "tool",
          tool: TOOL_NAME,
          args: { path: E2E_IMAGE_PATH },
          lead: "Reading the image now. ",
        };
  }
  if (text.includes("[SLOW]")) {
    return {
      kind: "slow",
      chunks: Array.from(
        { length: SLOW_CHUNKS },
        (_, i) => `tick ${i + 1}/${SLOW_CHUNKS} — `,
      ),
      delay: SLOW_DELAY_MS,
    };
  }
  return { kind: "text", text: CANNED_REPLY, delay: WORD_DELAY_MS };
}

function sseChunk(res, delta, finishReason = null) {
  const payload = {
    id: `chatcmpl-mock-${(reqSeq += 1)}`,
    object: "chat.completion.chunk",
    created: Math.floor(Date.now() / 1000),
    model: "mock-chat",
    choices: [{ index: 0, delta, finish_reason: finishReason }],
  };
  res.write(`data: ${JSON.stringify(payload)}\n\n`);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function streamResponse(res, plan) {
  res.writeHead(200, {
    "Content-Type": "text/event-stream",
    "Cache-Control": "no-cache",
    Connection: "keep-alive",
  });
  sseChunk(res, { role: "assistant", content: "" });

  if (plan.kind === "text") {
    const words = plan.text.split(/(?<= )/);
    for (const w of words) {
      sseChunk(res, { content: w });
      await sleep(plan.delay);
    }
  } else if (plan.kind === "slow") {
    for (const c of plan.chunks) {
      sseChunk(res, { content: c });
      await sleep(plan.delay);
    }
  } else if (plan.kind === "tool") {
    // A short lead-in text, then the tool call in two argument deltas.
    for (const w of plan.lead.split(/(?<= )/)) {
      sseChunk(res, { content: w });
      await sleep(plan.delay);
    }
    sseChunk(res, {
      tool_calls: [
        {
          index: 0,
          id: "call_mock_1",
          type: "function",
          function: { name: plan.tool, arguments: "" },
        },
      ],
    });
    const args = JSON.stringify(plan.args);
    const half = Math.ceil(args.length / 2);
    sseChunk(res, {
      tool_calls: [
        { index: 0, function: { arguments: args.slice(0, half) } },
      ],
    });
    sseChunk(res, {
      tool_calls: [
        { index: 0, function: { arguments: args.slice(half) } },
      ],
    });
  }

  const finish =
    plan.kind === "tool" ? "tool_calls" : "stop";
  sseChunk(res, {}, finish);
  res.write("data: [DONE]\n\n");
  res.end();
}

function jsonResponse(res, plan) {
  const message =
    plan.kind === "tool"
      ? {
          role: "assistant",
          content: plan.lead,
          tool_calls: [
            {
              id: "call_mock_1",
              type: "function",
              function: { name: plan.tool, arguments: JSON.stringify(plan.args) },
            },
          ],
        }
      : { role: "assistant", content: plan.text };
  res.writeHead(200, { "Content-Type": "application/json" });
  res.end(
    JSON.stringify({
      id: `chatcmpl-mock-${(reqSeq += 1)}`,
      object: "chat.completion",
      created: Math.floor(Date.now() / 1000),
      model: "mock-chat",
      choices: [{ index: 0, message, finish_reason: plan.kind === "tool" ? "tool_calls" : "stop" }],
      usage: { prompt_tokens: 10, completion_tokens: 10, total_tokens: 20 },
    }),
  );
}

export function createMockServer() {
  return createServer(async (req, res) => {
    const url = new URL(req.url, `http://localhost:${PORT}`);
    if (req.method === "GET" && url.pathname === "/healthz") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end("{\"ok\":true}");
      return;
    }
    if (req.method === "GET" && url.pathname === "/v1/models") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          object: "list",
          data: [{ id: "mock-chat", object: "model", owned_by: "mock" }],
        }),
      );
      return;
    }
    if (req.method === "POST" && url.pathname === "/v1/chat/completions") {
      let body = "";
      for await (const chunk of req) body += chunk;
      let parsed;
      try {
        parsed = JSON.parse(body);
      } catch {
        res.writeHead(400).end("{\"error\":\"bad json\"}");
        return;
      }
      const messages = parsed.messages ?? [];
      const plan = planFor(messages);
      if (parsed.stream) await streamResponse(res, plan);
      else jsonResponse(res, plan);
      return;
    }
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end("{\"error\":\"not found\"}");
  });
}

// Run standalone when executed directly.
if (process.argv[1] && process.argv[1].endsWith("server.mjs")) {
  createMockServer().listen(PORT, "127.0.0.1", () => {
    console.log(`[mock-llm] listening on 127.0.0.1:${PORT}`);
  });
}