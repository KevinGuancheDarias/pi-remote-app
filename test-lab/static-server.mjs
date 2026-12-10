#!/usr/bin/env node
// Dependency-free static file server for the built PWA (client/dist).
// Env: STATIC_PORT (default 8080), STATIC_ROOT (default ./client/dist).

import { createServer } from "node:http";
import { readFile, stat } from "node:fs/promises";
import { join, normalize, extname } from "node:path";

const PORT = Number(process.env.STATIC_PORT ?? 8080);
const ROOT = process.env.STATIC_ROOT ?? new URL("../client/dist/", import.meta.url).pathname;

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".wasm": "application/wasm",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json",
  ".webmanifest": "application/manifest+json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
};

createServer(async (req, res) => {
  try {
    const url = new URL(req.url ?? "/", `http://localhost:${PORT}`);
    let path = normalize(decodeURIComponent(url.pathname));
    if (path.includes("..")) {
      res.writeHead(400).end("bad path");
      return;
    }
    if (path === "/") path = "/index.html";
    let file = join(ROOT, path);
    const st = await stat(file).catch(() => null);
    if (!st || st.isDirectory()) {
      // SPA fallback: unknown paths serve the app shell.
      file = join(ROOT, "index.html");
    }
    const body = await readFile(file);
    res.writeHead(200, {
      "Content-Type": MIME[extname(file)] ?? "application/octet-stream",
      "Cache-Control": "no-cache",
    });
    res.end(body);
  } catch {
    res.writeHead(404).end("not found");
  }
}).listen(PORT, "0.0.0.0", () => {
  console.log(`[static] serving ${ROOT} on 0.0.0.0:${PORT}`);
});