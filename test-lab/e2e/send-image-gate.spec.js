// PiTether E2E: the send_image remote-turn gate (both branches).
//
// The bridge keeps send_image always-active (true per-turn tool hiding is
// cache-unsafe on providers that re-send the whole tool list) and enforces
// the rule deterministically in execute(): the turn origin is tracked from
// the `input` event's source ("extension" = bridge-injected = remote;
// "interactive"/"rpc" = local). This spec exercises BOTH branches through
// the real path, in one session, so neither is vacuous:
//
//   1. ALLOW: a minimal plaintext (v1) WebSocket client logs into the relay
//      and sends a user_message that triggers the mock LLM's [SENDIMAGE]
//      plan. The bridge injects it via sendUserMessage (input source
//      "extension") -> remoteTurn = true -> the tool must deliver: an
//      agent_image frame plus the "Image sent to the remote user" result.
//   2. REFUSE: with remoteTurn still true from phase 1, the spec injects an
//      RPC prompt (`lab-ctl.sh inject-rpc`) that triggers the same plan.
//      RPC input has source "rpc" -> remoteTurn flips to false -> the tool
//      must refuse with the text-only gate message and must NOT produce an
//      agent_image frame (the bridge broadcasts/records it only on the
//      success path, immediately before the success result text — so the
//      success text's absence in the turn's log region proves it never ran).
//      If the input handler ever stopped firing for RPC input, phase 2 would
//      see the allow-path success instead and fail — that is the point of
//      ordering phase 1 first.
//
// The browser-level allow path (PWA -> relay -> bridge) stays covered by
// agent-images.spec.js, which must keep passing as the regression gate.
//
// Prereq: the LOCAL lab is up (`test-lab/run.sh`) — this spec drives
// lab-ctl.sh's FIFO stdin, so like the relay-kill tests it is skipped when
// the local lab is not running (the containerised CI lab has no lab-ctl.sh).
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const LAB_CTL = join(HERE, "..", "lab-ctl.sh");
const LAB_ART = join(HERE, "..", ".artifacts");
const PI_LOG = join(LAB_ART, "logs", "pi.log");
const PI_PIDFILE = join(LAB_ART, "run", "pi.pid");
const PI_FIFO = join(LAB_ART, "run", "pi.stdin");
const relayUrl = `ws://127.0.0.1:${process.env.RELAY_PORT ?? 13075}/ws`;
const labRoom = process.env.LAB_ROOM ?? "default";
const user = process.env.LAB_USER ?? "lab";
const password = process.env.LAB_PASS ?? "labpass";

// Same 1x1 PNG fixture as agent-images.spec.js, at the path the mock
// references in its send_image tool call: if the gate regressed to allow on
// a local turn, the tool would succeed — and this spec must catch that — so
// the file has to exist.
const PNG_1PX =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=";
const E2E_IMAGE = "/tmp/pitether-e2e-image.png";

// Exact strings the bridge's send_image execute() produces; the refusal is
// matched inside the tool_execution_end result in Pi's RPC event stream, the
// success only ever appears when the tool ran to completion.
const REFUSAL = "send_image: only available on PiTether remote turns";
const SUCCESS = "Image sent to the remote user";

test.beforeAll(() => {
  writeFileSync(E2E_IMAGE, Buffer.from(PNG_1PX, "base64"));
});

function labPiRunning() {
  try {
    const pid = Number(readFileSync(PI_PIDFILE, "utf8").trim());
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

test.describe("send_image remote-turn gate", () => {
  test.skip(
    !labPiRunning() || !existsSync(PI_FIFO),
    "local lab Pi not running with injectable stdin (test-lab/run.sh up?)",
  );

  test("remote turn delivers the image; RPC-injected local turn refuses", async () => {
    // ---- Phase 1 (allow): real client -> relay -> bridge -> sendUserMessage
    // input source "extension" -> remoteTurn = true -> tool must deliver.
    const client = await openPlaintextClient();
    try {
      // The bridge must be live in the room before it can accept prompts.
      await client.waitForBridge(30_000);
      client.send({ type: "user_message", text: "gate check phase 1 [SENDIMAGE] now" });
      const { agentImage, successResult } = await client.waitForTurn(60_000);
      expect(agentImage, "agent_image frame on the remote turn").toBeTruthy();
      expect(agentImage.images).toHaveLength(1);
      expect(successResult, "send_image success result on the remote turn").toContain(SUCCESS);
    } finally {
      client.close();
    }

    // ---- Phase 2 (refuse): RPC-injected prompt -> input source "rpc" ->
    // remoteTurn flips to false -> the same tool call must be refused and no
    // agent_image may ride out. Phase 1 ended on an agent_done frame, so the
    // log snapshot below contains only phase 2's events (1s flush margin).
    await new Promise((r) => setTimeout(r, 1_000));
    const logBefore = statSync(PI_LOG).size;
    execFileSync("bash", [
      LAB_CTL,
      "inject-rpc",
      JSON.stringify({
        id: `gate-rpc-${randomUUID()}`,
        type: "prompt",
        message: "gate check phase 2 [SENDIMAGE] now",
      }),
    ]);
    const region = await waitForTurnRegion(logBefore, REFUSAL, 60_000);

    // The refusal is the tool's actual result (tool_execution_end carries the
    // full text), and the turn settled after it.
    expect(region).toContain(REFUSAL);
    expect(region.indexOf('"agent_settled"')).toBeGreaterThan(region.indexOf(REFUSAL));
    // No allow-path evidence anywhere in the phase-2 region: the success text
    // is produced immediately before the agent_image broadcast, so its absence
    // proves neither the broadcast nor the history record happened.
    expect(region).not.toContain(SUCCESS);
  });
});

// ---- helpers ----

/**
 * Minimal plaintext (protocol v1) PiTether client: login, optional bridge
 * readiness poll, user messages, frame collection. Node's global WebSocket
 * (same dependency-free approach as fake-bridge.mjs) — no browser needed for
 * the gate test. v1 keeps `ct` plaintext because the relay only upgrades to
 * sealed v2 when the client asks for it AND a bridge key is live.
 */
function openPlaintextClient() {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(relayUrl);
    /** Every parsed frame (control + msg), in arrival order. */
    const frames = [];
    /** Pending frame predicates: { check(): boolean, reject(err) }. */
    const waiters = [];
    let loggedIn = false;

    const notify = () => {
      for (let i = waiters.length - 1; i >= 0; i -= 1) {
        if (waiters[i].check()) waiters.splice(i, 1);
      }
    };
    const failWaiters = (err) => {
      for (const w of waiters.splice(0)) w.reject(err);
    };

    ws.onmessage = (ev) => {
      let frame;
      try {
        frame = JSON.parse(
          typeof ev.data === "string" ? ev.data : Buffer.from(ev.data).toString("utf8"),
        );
      } catch {
        return;
      }
      frames.push(frame);
      if (frame.type === "control" && frame.body?.kind === "token" && !loggedIn) {
        loggedIn = true;
        resolve(api);
        return;
      }
      notify();
    };
    const onTransportFail = (err) => {
      if (!loggedIn) reject(err);
      else failWaiters(err);
    };
    ws.onerror = () => onTransportFail(new Error("websocket error connecting to the relay"));
    ws.onclose = () => onTransportFail(new Error("websocket closed"));
    ws.onopen = () => {
      ws.send(
        JSON.stringify({
          type: "control",
          body: {
            kind: "login",
            user,
            password,
            device_id: `e2e-gate-${randomUUID()}`,
            version: 1,
          },
        }),
      );
    };
    setTimeout(() => {
      if (!loggedIn) reject(new Error(`login timed out — is the lab up? (${relayUrl})`));
    }, 20_000);

    const sendControl = (body) => ws.send(JSON.stringify({ type: "control", body }));
    const send = (ct) =>
      ws.send(JSON.stringify({ type: "msg", body: { to: "bridge", id: randomUUID(), ct } }));

    /** Promise that resolves when `pred` matches a frame arriving from now on. */
    function waitForFrame(pred, timeoutMs, what) {
      return new Promise((res, rej) => {
        const timer = setTimeout(() => rej(new Error(`timed out waiting for ${what}`)), timeoutMs);
        // Only frames from this registration onward count: a stale earlier
        // match (e.g. the login-time rooms push) must not satisfy the poll.
        const startIndex = frames.length;
        const check = () => {
          const hit = frames.slice(startIndex).find(pred);
          if (!hit) return false;
          clearTimeout(timer);
          res(hit);
          return true;
        };
        if (!check()) waiters.push({ check, reject: rej });
      });
    }

    const api = {
      ws,
      frames,
      send,
      sendControl,
      /** Poll list_rooms until the lab's bridge is live in `labRoom`. */
      async waitForBridge(timeoutMs) {
        const deadline = Date.now() + timeoutMs;
        for (;;) {
          sendControl({ kind: "list_rooms" });
          const listing = await waitForFrame(
            (f) => f.type === "control" && f.body?.kind === "rooms",
            5_000,
            "rooms listing",
          );
          const info = (listing.body.rooms ?? []).find((r) => r.name === labRoom);
          if (info?.has_bridge) return;
          if (Date.now() > deadline) {
            throw new Error(`bridge not live in room ${labRoom} within ${timeoutMs}ms`);
          }
          await new Promise((r) => setTimeout(r, 500));
        }
      },
      /**
       * Wait until the turn completes (agent_done frame), then report what
       * the gate produced: the agent_image frame and the send_image
       * tool_result text, if any.
       */
      async waitForTurn(timeoutMs) {
        await waitForFrame(
          (f) => f.type === "msg" && f.body?.ct?.type === "agent_done",
          timeoutMs,
          "agent_done",
        );
        const msgs = frames.map((f) => (f.type === "msg" ? f.body.ct ?? {} : null)).filter(Boolean);
        return {
          agentImage: msgs.find((m) => m.type === "agent_image"),
          successResult: msgs
            .filter((m) => m.type === "tool_result")
            .map((m) => m.result ?? m.error ?? "")
            .join("\n"),
        };
      },
      close: () => {
        try {
          ws.close();
        } catch {
          /* already gone */
        }
      },
    };
  });
}

/**
 * Poll Pi's RPC event stream (the lab's pi.log) for the turn started after
 * byte offset `fromBytes`: returns the appended region once `needle` appears
 * AND an agent_settled event follows it (turn fully done), or throws on
 * timeout.
 */
async function waitForTurnRegion(fromBytes, needle, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    let region = "";
    try {
      region = readFileSync(PI_LOG).subarray(fromBytes).toString("utf8");
    } catch {
      /* log not created yet */
    }
    const at = region.indexOf(needle);
    if (at >= 0 && region.indexOf('"agent_settled"', at) >= 0) return region;
    if (Date.now() > deadline) {
      throw new Error(
        `timed out waiting for ${JSON.stringify(needle)} + agent_settled in ${PI_LOG}`,
      );
    }
    await new Promise((r) => setTimeout(r, 250));
  }
}