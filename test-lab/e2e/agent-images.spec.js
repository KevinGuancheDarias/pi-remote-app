// PiTether E2E: images in both directions (agent→client push + history
// rendering in the web UI).
//
// The mock LLM's [SENDIMAGE] plan makes the agent call the bridge's
// send_image tool; [IMGREAD] makes Pi's read tool return image content
// blocks (the bridge's passive mirroring path). Both must render as
// thumbnails inside the tool card, the lightbox must enlarge them, and a
// relay restart (full history replay) must keep everything. Additionally,
// user-uploaded images must render as real thumbnails in the user message
// (live AND after replay) instead of the old "{n} image(s)" hint.
//
// Prereq: the lab is up (`test-lab/run.sh`). The shared test PNG is
// written to the path the mock references (mock-llm/server.mjs
// E2E_IMAGE_PATH) before the tests run. The relay-kill tests drive the
// LOCAL lab control script, so they are excluded in CI the same way
// paragraph-breaks.spec.js's is (`--grep-invert "relay kill"` is not used
// here; CI skips the whole file via its own lab gating).
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const LAB_CTL = join(HERE, "..", "lab-ctl.sh");
const relayUrl = `ws://127.0.0.1:${process.env.RELAY_PORT ?? 13075}/ws`;
const user = process.env.LAB_USER ?? "lab";
const password = process.env.LAB_PASS ?? "labpass";

// Valid 1x1 PNG (base64) — same fixture as the bridge unit tests. Small
// enough to seal under the relay's frame ceiling, big enough to be a real
// image every layer (browser, Pi read tool, bridge validator) must accept.
const PNG_1PX =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=";
const E2E_IMAGE = "/tmp/pitether-e2e-image.png";

test.beforeAll(() => {
  writeFileSync(E2E_IMAGE, Buffer.from(PNG_1PX, "base64"));
});

async function login(page) {
  await page.goto(`/?relay=${encodeURIComponent(relayUrl)}`);
  await page.getByLabel("User").fill(user);
  await page.getByLabel("Password").fill(password);
  for (let attempt = 0; ; attempt += 1) {
    const loginBtn = page.getByRole("button", { name: "Login" });
    if ((await loginBtn.count()) === 0) {
      // The form is gone: we are in the chat view; just wait for the dot.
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
    const errbar = page.locator(".errorbar");
    const errText = (await errbar.count()) > 0 ? (await errbar.textContent()) ?? "" : "";
    await errbar.click().catch(() => {});
    if (errText.includes("rate_limited")) {
      const m = errText.match(/retry in (\d+)s/);
      await page.waitForTimeout(((m ? Number(m[1]) : 5) + 1) * 1_000);
    } else {
      await page.waitForTimeout(2_000);
    }
  }
  await expect(page.locator(".badge.sealed")).toBeVisible({ timeout: 15_000 });
}

async function freshSession(page) {
  await page.getByRole("button", { name: "New" }).click();
  await page.waitForTimeout(1_000);
}

async function sendPrompt(page, text) {
  await page.locator(".composer textarea").fill(text);
  await page.getByRole("button", { name: "Send" }).click();
}

async function restartRelay(page) {
  execFileSync("bash", [LAB_CTL, "kill", "relay"]);
  await expect(page.locator(".dot.down")).toBeVisible({ timeout: 15_000 });
  execFileSync("bash", [LAB_CTL, "start", "relay"]);
  await page.waitForSelector(".dot.ok", { timeout: 60_000 });
}

test.describe("agent images", () => {
  test("send_image renders in the tool card, lightbox enlarges, replay keeps it", async ({
    page,
  }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "please [SENDIMAGE] now");

    // Wait for the whole turn: the send_image card AND the completion
    // text (busy bar clearing means agent_settled fired).
    const tool = page.locator("details.tool").last();
    await expect(tool).toBeVisible({ timeout: 30_000 });
    await expect(page.locator(".msg.assistant").last()).toContainText("Image sent to the user", {
      timeout: 30_000,
    });
    await expect(page.locator(".busybar")).toHaveCount(0, { timeout: 30_000 });

    // The image rides the agent_image frame into the send_image card.
    // Tool cards are collapsed <details> by default (consistency with all
    // other tools): expand before interacting with the thumbnail.
    const thumb = tool.locator("img.thumb");
    await expect(thumb).toHaveCount(1);
    await expect(thumb).toHaveAttribute("src", /^data:image\/png;base64,/);
    await expect(tool.locator(".img-caption")).toHaveText("e2e chart");
    await tool.locator("summary").click();

    // Click to enlarge; click the overlay to close.
    await thumb.click();
    const lightbox = page.locator(".lightbox");
    await expect(lightbox).toBeVisible();
    await expect(lightbox.locator("img")).toHaveAttribute("src", /^data:image\/png;base64,/);
    await lightbox.click();
    await expect(lightbox).toHaveCount(0);

    // Relay restart => full session_history replay: the bridge-recorded
    // agent_image event must rebuild the same thumbnail.
    await restartRelay(page);
    await expect(
      page.locator("details.tool").last().locator("img.thumb"),
    ).toHaveCount(1, { timeout: 20_000 });
  });

  test("read tool image blocks mirror onto the tool card (passive)", async ({ page }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "please [IMGREAD] now");
    await expect(page.locator(".busybar")).toHaveCount(0, { timeout: 30_000 });

    // Pi's read tool returns {type:"image"} content blocks for image
    // files; the bridge's tool_execution_end mirroring must attach them
    // to the tool_result frame and the card must render the thumbnail.
    const tool = page.locator("details.tool").last();
    await expect(tool).toBeVisible({ timeout: 10_000 });
    await expect(tool.locator("img.thumb")).toHaveCount(1);
    await expect(tool.locator("img.thumb")).toHaveAttribute("src", /^data:image\/png;base64,/);
  });

  test("uploaded image renders as a thumbnail in the user message (live + replay)", async ({
    page,
  }) => {
    await login(page);
    await freshSession(page);
    await page.locator(".attach-row input[type=file]").setInputFiles(E2E_IMAGE);
    await sendPrompt(page, "describe this");
    await expect(page.locator(".msg.assistant").last()).toContainText("Hello from the mock LLM", {
      timeout: 30_000,
    });
    await expect(page.locator(".busybar")).toHaveCount(0, { timeout: 30_000 });

    // The user message shows the actual image, not the old count hint.
    const userMsg = page.locator(".msg.user").last();
    await expect(userMsg.locator("img.thumb")).toHaveCount(1);
    await expect(userMsg.locator("img.thumb")).toHaveAttribute("src", /^data:image\/png;base64,/);
    await expect(userMsg).not.toContainText("image(s)");

    // And it survives a reconnect replay (the user echo carries images).
    await restartRelay(page);
    await expect(
      page.locator(".msg.user").last().locator("img.thumb"),
    ).toHaveCount(1, { timeout: 20_000 });
  });
});