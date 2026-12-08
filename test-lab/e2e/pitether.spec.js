// PiTether E2E: full stack (PWA -> relay -> bridge -> Pi -> mock LLM).
//
// Prereq: the lab is up (`test-lab/run.sh`). For the disconnect test the
// suite drives `test-lab/lab-ctl.sh kill relay` / `start relay` directly.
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
  page.on("crash", () => console.log("[page] PAGE CRASHED"));
  page.on("console", (m) => {
    if (m.type() === "error") console.log(`[page error] ${m.text().slice(0, 160)}`);
  });
  await page.goto(`/?relay=${encodeURIComponent(relayUrl)}`);
  await page.getByLabel("User").fill(user);
  await page.getByLabel("Password").fill(password);
  // The relay rate-limits logins (~5/60s per IP — a product feature, not a
  // bug), so retry through the window instead of assuming one shot.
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
      // The relay names the wait: "retry in Ns" — sleep exactly that.
      const m = errText.match(/retry in (\d+)s/);
      await page.waitForTimeout(((m ? Number(m[1]) : 5) + 1) * 1_000);
    } else {
      await page.waitForTimeout(2_000);
    }
  }
  await expect(page.locator(".badge.sealed")).toBeVisible({ timeout: 15_000 });
}

/// Start a brand-new session so each test sees an empty transcript (the
/// bridge clears its history buffer; the mock LLM keys its tool-call
/// decision off the conversation, so stale turns would break it).
async function freshSession(page) {
  await page.getByRole("button", { name: "New" }).click();
  await page.waitForTimeout(1_000);
}

async function sendPrompt(page, text) {
  await page.locator(".composer textarea").fill(text);
  await page.getByRole("button", { name: "Send" }).click();
}

test.describe("PiTether E2E", () => {
  test("login -> prompt -> streamed reply", async ({ page }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "hello world");
    await expect(page.locator(".msg.user").last()).toContainText("hello world");
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Hello from the mock LLM!",
      { timeout: 30_000 },
    );
    // The turn completes: busy indicator disappears.
    await expect(page.locator(".busybar")).toHaveCount(0, { timeout: 30_000 });
  });

  test("tool call renders with result", async ({ page }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "please [TOOL] now");
    const tool = page.locator("details.tool").last();
    await expect(tool).toBeVisible({ timeout: 30_000 });
    await expect(tool).toContainText("read");
    // Expand and check the canned result arrives.
    await tool.locator("summary").click();
    await expect(tool.locator(".result")).toContainText("file contents", {
      timeout: 30_000,
    });
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Tool result received",
      { timeout: 30_000 },
    );
  });

  test("cancel aborts a slow run", async ({ page }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "[SLOW] count");
    await expect(page.locator(".busybar")).toBeVisible();
    await page.getByRole("button", { name: "Cancel" }).click();
    // The run aborts: agent_done(aborted) clears the busy bar.
    await expect(page.locator(".busybar")).toHaveCount(0, { timeout: 30_000 });
    await expect(page.locator(".turn").last().locator(".hint")).toContainText(
      "aborted",
    );
  });

  test("relay kill mid-turn -> reconnect -> history restored", async ({ page }) => {
    await login(page);
    await freshSession(page);
    await sendPrompt(page, "remember this turn");
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Hello from the mock LLM!",
      { timeout: 30_000 },
    );
    const turnsBefore = await page.locator(".turn").count();

    // Kill the relay mid-flight, then bring it back.
    execFileSync("bash", [LAB_CTL, "kill", "relay"]);
    await expect(page.locator(".dot.down")).toBeVisible({ timeout: 15_000 });
    execFileSync("bash", [LAB_CTL, "start", "relay"]);

    // Client reconnects (backoff <= 5s) and the bridge replays history.
    await page.waitForSelector(".dot.ok", { timeout: 60_000 });
    await page.waitForFunction(
      (n) => document.querySelectorAll(".turn").length === n,
      turnsBefore,
      { timeout: 30_000 },
    );
    await expect(page.locator(".msg.user").last()).toContainText(
      "remember this turn",
    );

    // And the stack still works end to end after the restart.
    await sendPrompt(page, "after restart");
    await expect(page.locator(".msg.assistant").last()).toContainText(
      "Hello from the mock LLM!",
      { timeout: 30_000 },
    );
  });

  test("two browsers see the same stream", async ({ browser }) => {
    const ctxA = await browser.newContext();
    const ctxB = await browser.newContext();
    const pageA = await ctxA.newPage();
    const pageB = await ctxB.newPage();
    await login(pageA);
    await login(pageB);
    await freshSession(pageA);

    await sendPrompt(pageA, "broadcast please");
    for (const page of [pageA, pageB]) {
      await expect(page.locator(".msg.assistant").last()).toContainText(
        "Hello from the mock LLM!",
        { timeout: 30_000 },
      );
    }
    await ctxA.close();
    await ctxB.close();
  });
});