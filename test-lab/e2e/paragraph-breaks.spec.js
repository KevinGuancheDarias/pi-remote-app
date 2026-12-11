// PiTether E2E: paragraph breaks between streamed text blocks.
//
// The mock LLM's [TOOL] plan produces the canonical multi-block turn:
// assistant message 1 streams lead text + a tool call, the tool runs,
// then assistant message 2 streams the completion — all in ONE turn.
// The client accumulates a turn's assistant text into one flat string,
// so the bridge must insert "\n\n" at block/message boundaries or the
// texts run together ("...now.Tool result...") in a single paragraph.
//
// Prereq: the lab is up (`test-lab/run.sh`).
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const LAB_CTL = join(HERE, "..", "lab-ctl.sh");

const relayUrl = `ws://127.0.0.1:${process.env.RELAY_PORT ?? 13075}/ws`;
const user = process.env.LAB_USER ?? "lab";
const password = process.env.LAB_PASS ?? "labpass";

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

test.describe("paragraph breaks between text blocks", () => {
  test("multi-message turn renders as separate paragraphs (live stream)", async ({ page }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "please [TOOL] now");

    // Wait for the whole turn: tool result AND the second assistant
    // message (the busy bar clearing means agent_settled fired).
    const tool = page.locator("details.tool").last();
    await expect(tool).toBeVisible({ timeout: 30_000 });
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Tool result received",
      { timeout: 30_000 },
    );
    await expect(page.locator(".busybar")).toHaveCount(0, { timeout: 30_000 });

    // The assistant message holds BOTH streamed texts ...
    const assistant = page.locator(".msg.assistant").last();
    await expect(assistant).toContainText("Reading the file now.");
    // ... as TWO separate paragraphs, not one run-on blob: the rendered
    // markdown has one <p> per text block (the regression glued them
    // into a single <p> reading "...now.Tool result...").
    const paragraphs = assistant.locator("div p");
    await expect(paragraphs).toHaveCount(2);
    await expect(paragraphs.nth(0)).toHaveText("Reading the file now.");
    await expect(paragraphs.nth(1)).toHaveText("Tool result received. The read worked. All done.");
    // Belt and braces: no zero-separator run-together anywhere in the
    // message text (the pre-fix blob read "...now.Tool result...").
    const text = (await assistant.innerText()) ?? "";
    expect(text).not.toMatch(/now\.Tool/);
  });

  test("multi-message turn keeps its paragraph breaks after a replay", async ({ page }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "please [TOOL] now");
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Tool result received",
      { timeout: 30_000 },
    );
    await expect(page.locator(".busybar")).toHaveCount(0, { timeout: 30_000 });

    // Reconnect forces a full session_history replay: the recorded
    // history must carry the SAME breaks as the live stream (this is
    // the live-mirror == resumed-replay parity, end to end).
    execFileSync("bash", [LAB_CTL, "kill", "relay"]);
    await expect(page.locator(".dot.down")).toBeVisible({ timeout: 15_000 });
    execFileSync("bash", [LAB_CTL, "start", "relay"]);
    await page.waitForSelector(".dot.ok", { timeout: 60_000 });

    const assistant = page.locator(".msg.assistant").last();
    await expect(assistant).toContainText("Reading the file now.");
    const paragraphs = assistant.locator("div p");
    await expect(paragraphs).toHaveCount(2, { timeout: 20_000 });
    await expect(paragraphs.nth(0)).toHaveText("Reading the file now.");
    await expect(paragraphs.nth(1)).toHaveText("Tool result received. The read worked. All done.");
  });
});