// Multi-room E2E: multiple Pi instances behind ONE relay.
//
// Uses test-lab/fake-bridge.mjs (dep-free Node script, real Ed25519
// handshake with the lab's bridge identity) against the running lab relay.
//
//   1. Collision guard: a second bridge dialing into the room the lab's Pi
//      already holds must be rejected with `room_already_open` (one bridge
//      per room — this stays true after the multi-room fix).
//   2. The fix: the SAME identity in a DIFFERENT room authenticates fine
//      while the lab's Pi bridge stays online — two concurrent instances,
//      one relay.
//
// Prereq: the lab is up (`test-lab/run.sh`). The lab bridge config is read
// from $LAB_BRIDGE_CONFIG (default: test-lab/.artifacts/bridge.json); the
// containerised CI copies it out of the lab container.
import { test, expect } from "@playwright/test";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const FAKE_BRIDGE = join(HERE, "..", "fake-bridge.mjs");
const relayUrl = `ws://127.0.0.1:${process.env.RELAY_PORT ?? 13075}/ws`;
const bridgeConfig =
  process.env.LAB_BRIDGE_CONFIG ?? join(HERE, "..", ".artifacts", "bridge.json");
const room = process.env.LAB_ROOM ?? "default";

/**
 * Run the fake bridge, resolving with { code, out } once it exits.
 * `holdMs`: after AUTH_OK, kill the child this long after the marker so
 * the caller can observe a live connection; 0 = let it exit on its own.
 */
function runFakeBridge(roomName, { timeout = 10, holdMs = 0 } = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(
      process.execPath,
      [
        FAKE_BRIDGE,
        "--config",
        bridgeConfig,
        "--relay",
        relayUrl,
        "--room",
        roomName,
        "--timeout",
        String(timeout),
      ],
      { stdio: ["ignore", "pipe", "pipe"] },
    );
    let out = "";
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      child.kill("SIGKILL");
      resolve(result);
    };
    child.stdout.on("data", (chunk) => {
      out += chunk.toString();
      if (out.includes("AUTH_OK") && holdMs >= 0) {
        // Give the room slot a moment, then tear down.
        setTimeout(() => finish({ code: 0, out }), holdMs);
      }
    });
    child.on("error", reject);
    child.on("exit", (code) => finish({ code, out }));
    setTimeout(() => finish({ code: -1, out, timeout: true }), (timeout + 10) * 1000);
  });
}

test.describe("multiple Pi instances behind one relay", () => {
  test.skip(
    !existsSync(bridgeConfig),
    `lab bridge config not found at ${bridgeConfig}`,
  );

  test("second bridge in the SAME room is rejected (room_already_open)", async () => {
    // The lab's Pi bridge holds `room`; a second instance must be refused.
    const { code, out } = await runFakeBridge(room, { timeout: 10 });
    expect(out).toContain("ERROR room_already_open");
    expect(code).toBe(2);
  });

  test("same identity in a DIFFERENT room authenticates (concurrent instances)", async () => {
    // While the lab's bridge keeps `room`, a second instance in its own
    // room gets in — the actual multi-instance fix.
    const { code, out } = await runFakeBridge("e2e-second-pi", { holdMs: 500 });
    expect(out).toContain("AUTH_OK");
    expect(out).not.toContain("ERROR");
    expect(code).toBe(0);
  });
});