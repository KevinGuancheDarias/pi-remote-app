import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Point the bridge config at a path that does not exist: `session_start`
// claims ownership and then goes idle ("no bridge config") without ever
// touching the relay, so the command wiring is testable without a live
// bridge or Pi process.
process.env.PITETHER_BRIDGE_CONFIG = join(
  mkdtempSync(join(tmpdir(), "pitether-reload-test-")),
  "missing.json",
);

const factory = (await import("../src/index.ts")).default;

interface FakePi {
  cmds: Record<string, { handler: (args: string, ctx: unknown) => Promise<void> }>;
  handlers: Record<string, (event: unknown, ctx: unknown) => Promise<unknown>>;
  pi: unknown;
}

/** Minimal ExtensionAPI stand-in: captures registrations, nothing else. */
function makePi(): FakePi {
  const cmds: FakePi["cmds"] = {};
  const handlers: FakePi["handlers"] = {};
  const pi = {
    registerCommand: (
      name: string,
      def: { handler: (args: string, ctx: unknown) => Promise<void> },
    ) => {
      cmds[name] = def;
    },
    on: (event: string, handler: (event: unknown, ctx: unknown) => Promise<unknown>) => {
      handlers[event] = handler;
    },
    getSettings: () => ({ hideThinkingBlock: false }),
    getCommands: () => Object.keys(cmds).map((name) => ({ name, description: "" })),
    // The subagents viewer attaches to the shared event bus at
    // session_start; a no-op emitter keeps the wiring out of the test.
    events: {
      on: (_event: string, _handler: unknown) => {},
      emit: (_event: string, _payload: unknown) => {},
    },
  };
  return { cmds, handlers, pi };
}

type Factory = typeof factory;

test("pitether-reload calls ctx.reload() on the owning session", async () => {
  const { cmds, handlers, pi } = makePi();
  (factory as Factory)(pi as Parameters<Factory>[0]);
  await handlers["session_start"]({}, { sessionManager: {} });
  let calls = 0;
  await cmds["pitether-reload"].handler("", {
    reload: async () => {
      calls += 1;
    },
  });
  assert.equal(calls, 1);
});

test("pitether-reload is a no-op for child sessions (not the owner)", async () => {
  // The previous test's session already owns the mirror: this factory's
  // session_start claim must fail, and its reload handler must not fire.
  const child = makePi();
  (factory as Factory)(child.pi as Parameters<Factory>[0]);
  await child.handlers["session_start"]({}, { sessionManager: {} });
  let calls = 0;
  await child.cmds["pitether-reload"].handler("", {
    reload: async () => {
      calls += 1;
    },
  });
  assert.equal(calls, 0);
});