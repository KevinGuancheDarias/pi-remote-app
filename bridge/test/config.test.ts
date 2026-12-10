import { test } from "node:test";
import { strict as assert } from "node:assert";
import { mkdtempSync, writeFileSync } from "node:fs";
import { hostname, tmpdir } from "node:os";
import { join } from "node:path";

import { loadConfig, sanitizeRoom, deriveRoom } from "../src/config.ts";

test("sanitizeRoom lowercases and maps disallowed chars to '-'", () => {
  assert.equal(sanitizeRoom("KGDL-SERVER02/pi-remote-app"), "kgdl-server02-pi-remote-app");
  assert.equal(sanitizeRoom("a b!c@d#"), "a-b-c-d-");
  assert.equal(sanitizeRoom("keep._-all9"), "keep._-all9");
  assert.equal(sanitizeRoom(""), "");
});

test("deriveRoom combines hostname and cwd basename", () => {
  const room = deriveRoom("/home/kevin/projects/pi-remote-app");
  assert.equal(room, sanitizeRoom(`${hostname()}/pi-remote-app`));
  // A different project dir on the same machine derives a different room —
  // the whole point: two Pi instances auto-separate with zero config.
  const other = deriveRoom("/home/kevin/work/other-repo");
  assert.notEqual(room, other);
});

test("loadConfig prefers an explicit room and falls back to derived", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitether-cfg-"));
  const base = {
    relay_url: "ws://localhost:3075/ws",
    ed25519_secret_b64: "x".repeat(44),
    x25519_secret_b64: "y".repeat(44),
  };

  // Explicit room (back-compat with old bridge.json files).
  const explicitPath = join(dir, "explicit.json");
  writeFileSync(explicitPath, JSON.stringify({ ...base, room: "default" }));
  const explicit = loadConfig(explicitPath);
  assert.equal(explicit?.room, "default");
  assert.equal(explicit?.roomExplicit, true);

  // No room field: derived from hostname + cwd.
  const derivedPath = join(dir, "derived.json");
  writeFileSync(derivedPath, JSON.stringify(base));
  const derived = loadConfig(derivedPath);
  assert.equal(derived?.room, deriveRoom());
  assert.equal(derived?.roomExplicit, false);

  // Empty room string also counts as unset.
  const emptyPath = join(dir, "empty.json");
  writeFileSync(emptyPath, JSON.stringify({ ...base, room: "" }));
  assert.equal(loadConfig(emptyPath)?.roomExplicit, false);

  // Garbage config: null.
  const badPath = join(dir, "bad.json");
  writeFileSync(badPath, "{ not json");
  assert.equal(loadConfig(badPath), null);
});