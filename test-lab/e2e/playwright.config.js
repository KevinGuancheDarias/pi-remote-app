import { defineConfig } from "@playwright/test";

const webPort = process.env.WEB_PORT ?? "18081";
const relayPort = process.env.RELAY_PORT ?? "13075";

export default defineConfig({
  testDir: ".",
  timeout: 180_000,
  expect: { timeout: 20_000 },
  workers: 1,
  actionTimeout: 10_000,
  screenshot: "only-on-failure",
  reporter: [["list"]],
  use: {
    baseURL: `http://127.0.0.1:${webPort}`,
    viewport: { width: 420, height: 820 },
  },
  metadata: {
    relayUrl: `ws://127.0.0.1:${relayPort}/ws`,
    user: process.env.LAB_USER ?? "lab",
    password: process.env.LAB_PASS ?? "labpass",
  },
});