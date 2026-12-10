import { test } from "node:test";
import { strict as assert } from "node:assert";
import { mkdtempSync, writeFileSync } from "node:fs";
import { hostname, tmpdir } from "node:os";
import { join } from "node:path";

import {
  loadConfig,
  sanitizeRoom,
  deriveRoom,
  resolveRoom,
  SESSION_ID_PREFIX_LEN,
} from "../src/config.ts";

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

test("resolveRoom: explicit pin wins over session identity", () => {
  const r = resolveRoom({
    pinned: "default",
    host: "kgdl-server02",
    dir: "/home/kevin/owge",
    sessionName: "my-work",
    sessionId: "01a0a42a-0000-7000-8000-000000000000",
  });
  assert.equal(r.room, "default");
  assert.equal(r.explicit, true);
  // Whitespace-only pin counts as unset.
  const ws = resolveRoom({ pinned: "   ", host: "h", dir: "/d" });
  assert.equal(ws.explicit, false);
});

test("resolveRoom: session name is the discriminator", () => {
  const r = resolveRoom({
    host: "KGDL-SERVER02",
    dir: "/home/kevin/owge",
    sessionName: "my-work",
    sessionId: "01a0a42a-0000-7000-8000-000000000000",
  });
  assert.equal(r.room, "kgdl-server02-owge-my-work");
  assert.equal(r.explicit, false);
});

test("resolveRoom: id prefix when the session is unnamed", () => {
  const r = resolveRoom({
    host: "kgdl-server02",
    dir: "/home/kevin/owge",
    sessionName: "",
    sessionId: "01a0a42a-b0c0-7d00-ae00-123456789abc",
  });
  assert.equal(r.room, "kgdl-server02-owge-01a0a42a");
  assert.equal(SESSION_ID_PREFIX_LEN, 8);
});

test("resolveRoom: ids shorter than the prefix length are used as-is", () => {
  const r = resolveRoom({ host: "h", dir: "/d", sessionId: "abc123" });
  assert.equal(r.room, "h-d-abc123");
});

test("resolveRoom: sanitizer flattens separators in the discriminator", () => {
  const r = resolveRoom({ host: "h", dir: "/d/proj", sessionName: "feature/x v2" });
  assert.equal(r.room, "h-proj-feature-x-v2");
});

test("resolveRoom: no name AND no id falls back to the plain base room", () => {
  const r = resolveRoom({ host: "kgdl-server02", dir: "/home/kevin/owge" });
  assert.equal(r.room, "kgdl-server02-owge");
  assert.equal(r.explicit, false);
  assert.equal(r.room, deriveRoom("/home/kevin/owge", "kgdl-server02"));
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

test("loadConfig applies the session identity to the derived room", () => {
  const dir = mkdtempSync(join(tmpdir(), "pitether-cfg-"));
  const base = {
    relay_url: "ws://localhost:3075/ws",
    ed25519_secret_b64: "x".repeat(44),
    x25519_secret_b64: "y".repeat(44),
  };
  const path = join(dir, "session.json");
  writeFileSync(path, JSON.stringify(base));

  const named = loadConfig(path, { name: "my-work", sessionId: "01a0a42a-b0c0" });
  assert.equal(named?.room, `${deriveRoom()}-my-work`);
  assert.equal(named?.roomExplicit, false);

  const idOnly = loadConfig(path, { name: undefined, sessionId: "01a0a42a-b0c0" });
  assert.equal(idOnly?.room, `${deriveRoom()}-01a0a42a`);

  // A pinned room ignores the session identity entirely.
  const pinnedPath = join(dir, "pinned.json");
  writeFileSync(pinnedPath, JSON.stringify({ ...base, room: "default" }));
  const pinned = loadConfig(pinnedPath, { name: "my-work", sessionId: "01a0a42a-b0c0" });
  assert.equal(pinned?.room, "default");
  assert.equal(pinned?.roomExplicit, true);
});
