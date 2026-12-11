import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  SubagentViewer,
  parseSessionFile,
  toWireSubagent,
  MAX_TEXT_CHARS,
  MAX_TRANSCRIPT_ENTRIES,
  type SubagentEventBus,
} from "../src/subagents.ts";
import type { WireSubagent } from "../src/wire.ts";

/** Tiny in-process event bus stand-in for `pi.events`. */
class FakeBus implements SubagentEventBus {
  private handlers = new Map<string, Array<(data: unknown) => void>>();

  on(channel: string, handler: (data: unknown) => void): () => void {
    const list = this.handlers.get(channel) ?? [];
    list.push(handler);
    this.handlers.set(channel, list);
    return () => {
      const current = this.handlers.get(channel) ?? [];
      const i = current.indexOf(handler);
      if (i >= 0) current.splice(i, 1);
    };
  }

  emit(channel: string, data: unknown): void {
    for (const h of (this.handlers.get(channel) ?? []).slice()) h(data);
  }

  handlerCount(channel: string): number {
    return (this.handlers.get(channel) ?? []).length;
  }
}

const info = (over: Record<string, unknown> = {}): Record<string, unknown> => ({
  id: "agt_1",
  type: "general-purpose",
  description: "Do a thing",
  status: "running",
  depth: 1,
  startedAt: 1_700_000_000_000,
  durationMs: 1234,
  toolUses: 2,
  ...over,
});

test("toWireSubagent maps the SubagentInfo subset and omits empties", () => {
  const w = toWireSubagent(info()) as WireSubagent;
  assert.equal(w.id, "agt_1");
  assert.equal(w.type, "general-purpose");
  assert.equal(w.status, "running");
  assert.equal(w.depth, 1);
  assert.equal(w.tool_uses, 2);
  assert.equal(w.has_session_file, false);
  assert.ok(!("parent_agent_id" in w));
  assert.ok(!("workflow_id" in w));
  assert.ok(!("completed_at" in w));
  // Missing id -> null (never a roster entry).
  assert.equal(toWireSubagent({ description: "x" }), null);
  // Lenient on odd field types.
  const bad = toWireSubagent(info({ depth: "deep", toolUses: null }));
  assert.equal(bad?.depth, 1);
  assert.equal(bad?.tool_uses, 0);
});

test("parseSessionFile maps the Pi session JSONL conversation", () => {
  const lines = [
    JSON.stringify({ type: "session", version: 3, id: "s1" }),
    JSON.stringify({ type: "model_change", provider: "p", modelId: "m" }),
    "not json at all {",
    JSON.stringify({
      type: "message",
      message: {
        role: "user",
        content: [{ type: "text", text: "do the thing" }],
      },
    }),
    JSON.stringify({
      type: "message",
      message: {
        role: "assistant",
        content: [
          { type: "thinking", thinking: "hm let me" },
          { type: "text", text: "on it" },
          { type: "toolCall", id: "tc1", name: "bash", arguments: { command: "ls" } },
        ],
      },
    }),
    JSON.stringify({
      type: "message",
      message: {
        role: "toolResult",
        toolCallId: "tc1",
        toolName: "bash",
        content: [{ type: "text", text: "file.txt" }],
        isError: false,
      },
    }),
    JSON.stringify({
      type: "message",
      message: {
        role: "toolResult",
        toolCallId: "tc2",
        toolName: "read",
        content: [{ type: "text", text: "nope" }],
        isError: true,
      },
    }),
    JSON.stringify({
      type: "message",
      message: { role: "system", content: "", sections: {} },
    }),
    JSON.stringify({ type: "custom", customType: "subagents:record", data: { id: "x" } }),
    JSON.stringify({ type: "compaction", summary: "earlier work" }),
  ];
  const { entries, truncated } = parseSessionFile(lines.join("\n"));
  assert.equal(truncated, false);
  assert.deepEqual(
    entries.map((e) => e.type),
    [
      "user_text",
      "thinking",
      "agent_text",
      "tool_call",
      "tool_result",
      "tool_result",
      "compaction",
    ],
  );
  assert.equal(entries[0].text, "do the thing");
  assert.equal(entries[1].text, "hm let me");
  assert.equal(entries[2].text, "on it");
  assert.equal(entries[3].tool, "bash");
  assert.equal(entries[3].tool_call_id, "tc1");
  assert.deepEqual(entries[3].args, { command: "ls" });
  assert.equal(entries[4].text, "file.txt");
  assert.equal(entries[4].error, undefined);
  // isError results land in `error`, not `text`.
  assert.equal(entries[5].error, "nope");
  assert.equal(entries[6].text, "earlier work");
});

test("parseSessionFile caps: truncates texts, caps entries, flags it", () => {
  const long = "x".repeat(MAX_TEXT_CHARS + 500);
  const one = JSON.stringify({
    type: "message",
    message: { role: "user", content: [{ type: "text", text: long }] },
  });
  const { entries } = parseSessionFile(one);
  assert.equal(entries.length, 1);
  assert.ok((entries[0].text ?? "").length <= MAX_TEXT_CHARS + 1);
  assert.ok((entries[0].text ?? "").endsWith("…"));

  const many = Array(MAX_TRANSCRIPT_ENTRIES + 10)
    .fill(one)
    .join("\n");
  const capped = parseSessionFile(many);
  assert.equal(capped.entries.length, MAX_TRANSCRIPT_ENTRIES);
  assert.equal(capped.truncated, true);
});

test("attach: ready flips support, lifecycle events build the roster", () => {
  const bus = new FakeBus();
  const changes: WireSubagent[][] = [];
  const viewer = new SubagentViewer();
  viewer.attach(bus, { onRosterChange: (agents) => changes.push(agents) });

  // Not yet ready: nothing supported, empty roster.
  assert.equal(viewer.isSupported, false);
  assert.deepEqual(viewer.agents(), []);

  bus.emit("subagents:ready", {});
  assert.equal(viewer.isSupported, true);

  bus.emit("subagents:started", info());
  bus.emit("subagents:completed", info({ status: "completed", result: "done", completedAt: 2 }));
  // started/completed both broadcast; ready/compacted do not.
  assert.equal(changes.length, 2);
  assert.equal(viewer.agents().length, 1);
  assert.equal(viewer.agents()[0].status, "completed");
  assert.equal(viewer.agents()[0].result, "done");

  // disposed broadcasts but keeps the roster.
  bus.emit("subagents:disposed", {});
  assert.equal(changes.length, 3);
  assert.equal(viewer.agents().length, 1);

  // detached: listeners gone, roster kept until reset().
  viewer.detach();
  assert.equal(bus.handlerCount("subagents:started"), 0);
  bus.emit("subagents:started", info({ id: "agt_2" }));
  assert.equal(viewer.agents().length, 1);
  viewer.reset();
  assert.equal(viewer.isSupported, false);
  assert.deepEqual(viewer.agents(), []);
});

test("list(): merges the rpc:list reply over the event-built roster", async () => {
  const bus = new FakeBus();
  const viewer = new SubagentViewer();
  viewer.attach(bus);
  bus.emit("subagents:ready", {});
  bus.emit("subagents:started", info({ id: "agt_evt" }));

  // pi-subagents side: answer the list request.
  bus.on("subagents:rpc:list", (data) => {
    const { requestId } = data as { requestId: string };
    bus.emit(`subagents:rpc:list:reply:${requestId}`, {
      success: true,
      data: {
        agents: [
          info({ id: "agt_mid", sessionFile: "/tmp/mid.jsonl" }),
          info({ id: "agt_evt", status: "completed", result: "r" }),
        ],
      },
    });
  });

  const { supported, agents } = await viewer.list();
  assert.equal(supported, true);
  const byId = new Map(agents.map((a) => [a.id, a]));
  // New (client connected mid-session) + refreshed entry.
  assert.equal(byId.get("agt_mid")?.status, "running");
  assert.equal(byId.get("agt_mid")?.has_session_file, true);
  assert.equal(byId.get("agt_evt")?.status, "completed");
  assert.equal(byId.get("agt_evt")?.result, "r");
});

test("list(): falls back to the event-built roster when no reply comes", async () => {
  const bus = new FakeBus();
  const viewer = new SubagentViewer();
  viewer.attach(bus);
  bus.emit("subagents:ready", {});
  bus.emit("subagents:started", info());
  // No handler for subagents:rpc:list -> timeout path.
  const { supported, agents } = await viewer.list();
  assert.equal(supported, true);
  assert.equal(agents.length, 1);
  assert.equal(agents[0].id, "agt_1");
});

test("list(): error replies leave the roster untouched", async () => {
  const bus = new FakeBus();
  const viewer = new SubagentViewer();
  viewer.attach(bus);
  bus.emit("subagents:ready", {});
  bus.on("subagents:rpc:list", (data) => {
    const { requestId } = data as { requestId: string };
    bus.emit(`subagents:rpc:list:reply:${requestId}`, { success: false, error: "boom" });
  });
  const { agents } = await viewer.list();
  assert.deepEqual(agents, []);
});

test("transcript(): parses the agent's session file", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitether-subagents-"));
  const file = join(dir, "agent.jsonl");
  writeFileSync(
    file,
    [
      JSON.stringify({ type: "session", version: 3, id: "s" }),
      JSON.stringify({
        type: "message",
        message: { role: "user", content: [{ type: "text", text: "go" }] },
      }),
      JSON.stringify({
        type: "message",
        message: { role: "assistant", content: [{ type: "text", text: "ok" }] },
      }),
    ].join("\n"),
  );
  const bus = new FakeBus();
  const viewer = new SubagentViewer();
  viewer.attach(bus);
  bus.emit("subagents:started", info({ sessionFile: file }));

  const t = viewer.transcript("agt_1");
  assert.ok(t);
  assert.equal(t.id, "agt_1");
  assert.equal(t.running, true);
  assert.equal(t.truncated, false);
  assert.deepEqual(
    t.entries.map((e) => e.type),
    ["user_text", "agent_text"],
  );

  // Unknown id -> null; no session file -> empty entries.
  assert.equal(viewer.transcript("nope"), null);
  bus.emit("subagents:started", info({ id: "agt_2", status: "completed" }));
  const t2 = viewer.transcript("agt_2");
  assert.ok(t2);
  assert.equal(t2.running, false);
  assert.deepEqual(t2.entries, []);

  // Unreadable file -> empty entries, no throw.
  bus.emit("subagents:started", info({ id: "agt_3", sessionFile: join(dir, "gone.jsonl") }));
  const t3 = viewer.transcript("agt_3");
  assert.ok(t3);
  assert.deepEqual(t3.entries, []);
});