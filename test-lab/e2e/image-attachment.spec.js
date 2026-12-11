// PiTether E2E: image attachments across the real stack
// (PWA -> relay -> bridge -> Pi -> mock LLM).
//
// Regression suite for the silent-drop bug: the client accepted images up
// to 10 MB (protocol::MAX_IMAGE_BYTES) while the relay capped WS frames at
// 4 MB and killed oversized connections WITHOUT an error frame. The frame
// cap now fits a sealed max image (~16/9× inflation) and oversized frames
// fail loudly; history replays also carry attachments and same-room
// rejoins no longer wipe the transcript.
//
// Prereq: the lab is up (`test-lab/run.sh`). Test images are generated
// in-memory as valid noise PNGs (no fixtures needed). The relay-kill test
// drives the LOCAL lab control script, so it is excluded in CI the same
// way pitether.spec.js's is (`--grep-invert "relay kill"`).
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import zlib from "node:zlib";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const LAB_CTL = join(HERE, "..", "lab-ctl.sh");
const relayUrl = `ws://127.0.0.1:${process.env.RELAY_PORT ?? 13075}/ws`;
const user = process.env.LAB_USER ?? "lab";
const password = process.env.LAB_PASS ?? "labpass";

// ---- in-memory PNG generation (noise is incompressible, so file size
// tracks width*height*3; valid PNGs keep every layer honest) ----

const CRC_TABLE = (() => {
  const t = new Int32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c;
  }
  return t;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = CRC_TABLE[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([len, body, crc]);
}

function pngBuffer(width, height) {
  const sig = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 2; // color type: truecolor RGB
  const stride = width * 3 + 1; // per-scanline filter byte + RGB
  const raw = Buffer.alloc(stride * height);
  for (let i = 1; i < raw.length; i++) {
    if (i % stride !== 0) raw[i] = Math.floor(Math.random() * 256);
  }
  const idat = zlib.deflateSync(raw, { level: 1 });
  return Buffer.concat([
    sig,
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", idat),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

const IMG_SMALL = { name: "small.png", mimeType: "image/png", buffer: pngBuffer(300, 300) }; // ~0.3 MB
const IMG_BIG = { name: "big.png", mimeType: "image/png", buffer: pngBuffer(1400, 1200) }; // ~5 MB
const IMG_MAX = { name: "max.png", mimeType: "image/png", buffer: pngBuffer(1900, 1750) }; // ~9.9 MB
const IMG_HUGE = { name: "huge.png", mimeType: "image/png", buffer: pngBuffer(2100, 1900) }; // ~12 MB

async function login(page) {
  await page.goto(`/?relay=${encodeURIComponent(relayUrl)}`);
  await page.getByLabel("User").fill(user);
  await page.getByLabel("Password").fill(password);
  for (let attempt = 0; ; attempt += 1) {
    const loginBtn = page.getByRole("button", { name: "Login" });
    if ((await loginBtn.count()) === 0) {
      // already in the chat view
    } else {
      await loginBtn.click();
    }
    const ok = await page
      .locator(".dot.ok")
      .waitFor({ state: "visible", timeout: 10_000 })
      .then(() => true)
      .catch(() => false);
    if (ok) break;
    if (attempt >= 6) throw new Error("login failed after retries");
    await page.waitForTimeout(2_000);
  }
  await expect(page.locator(".badge.sealed")).toBeVisible({ timeout: 15_000 });
}

async function attachAndSend(page, file, text) {
  await page.locator(".attach-row input[type=file]").setInputFiles(file);
  await page.locator(".composer textarea").fill(text);
  await page.getByRole("button", { name: "Send" }).click();
}

test.describe("image attachments", () => {
  test("small image (~0.3 MB) travels end-to-end and gets a reply", async ({ page }) => {
    await login(page);
    await attachAndSend(page, IMG_SMALL, "describe this");
    // The user message renders the attachment as a real thumbnail (the
    // old "{n} image(s)" hint is gone — see agent-images.spec.js).
    await expect(page.locator(".msg.user").last().locator("img.thumb")).toHaveCount(1);
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Hello from the mock LLM",
      { timeout: 30_000 },
    );
  });

  // Regression: this exact send used to die silently at the relay (5 MB
  // image -> ~9 MB sealed frame > the old 4 MB cap -> connection killed
  // with no error frame, message lost).
  test("large image (~5 MB) travels end-to-end and gets a reply", async ({ page }) => {
    await login(page);
    await attachAndSend(page, IMG_BIG, "describe this");
    await expect(page.locator(".msg.user").last().locator("img.thumb")).toHaveCount(1);
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Hello from the mock LLM",
      { timeout: 30_000 },
    );
    // The connection stayed up: still sealed/connected after the turn.
    await expect(page.locator(".dot.ok")).toBeVisible();
    await expect(page.locator(".badge.sealed")).toBeVisible();
  });

  // Boundary of the new cap: a max-size image seals to a ~17.6 MB frame,
  // just under the 20 MiB frame limit — and the bridge (Node WebSocket)
  // must ingest it.
  test("max-size image (~9.9 MB) travels end-to-end", async ({ page }) => {
    await login(page);
    await attachAndSend(page, IMG_MAX, "describe this");
    await expect(page.locator(".msg.user").last().locator("img.thumb")).toHaveCount(1);
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Hello from the mock LLM",
      { timeout: 60_000 },
    );
  });

  test("oversized image (~12 MB) is rejected client-side with a visible error", async ({
    page,
  }) => {
    await login(page);
    await page.locator(".attach-row input[type=file]").setInputFiles(IMG_HUGE);
    // Validation rejects before anything is sent: no chip, clear error.
    await expect(page.locator(".attach-row .chip")).toHaveCount(0);
    await expect(page.locator(".errorbar")).toContainText("image exceeds", {
      timeout: 10_000,
    });
  });

  // Covers both reconnect fixes: the same-room rejoin no longer wipes the
  // transcript, and the history replay carries attachments through.
  test("relay kill during an image turn -> reconnect -> attachment survives", async ({
    page,
  }) => {
    await login(page);
    await attachAndSend(page, IMG_SMALL, "remember this pic");
    await expect(page.locator(".msg.user").last()).toContainText("remember this pic");
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Hello from the mock LLM",
      { timeout: 30_000 },
    );

    execFileSync("bash", [LAB_CTL, "kill", "relay"]);
    await expect(page.locator(".dot.down")).toBeVisible({ timeout: 15_000 });
    execFileSync("bash", [LAB_CTL, "start", "relay"]);

    // Client reconnects (backoff <= 5s), the bridge replays its history —
    // and the replayed turn still carries the attachment.
    await page.waitForSelector(".dot.ok", { timeout: 60_000 });
    const pic = page.locator(".msg.user", { hasText: "remember this pic" });
    await expect(pic).toBeVisible({ timeout: 30_000 });
    await expect(pic.locator("img.thumb")).toHaveCount(1);
  });
});