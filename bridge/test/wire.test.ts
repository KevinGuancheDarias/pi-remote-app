import { test } from "node:test";
import assert from "node:assert/strict";

import {
  decodeFrame,
  encodeControl,
  encodeMsg,
  asControl,
  asEnvelope,
  newId,
  isSealedCt,
  resolveCommand,
  type Control,
  type Envelope,
} from "../src/wire.ts";

test("control frame round-trip", () => {
  const control: Control = {
    kind: "hello",
    pubkey: "pk==",
    room: "default",
    x25519: "xk==",
    e2ee: true,
  };
  const frame = decodeFrame(encodeControl(control));
  assert.equal(frame.type, "control");
  assert.deepEqual(asControl(frame), control);
});

test("msg envelope round-trip with plaintext ct", () => {
  const env: Envelope = {
    to: "bridge",
    id: "m-1",
    ct: { type: "user_message", text: "hi" },
  };
  const frame = decodeFrame(encodeMsg(env));
  assert.equal(frame.type, "msg");
  const back = asEnvelope(frame);
  assert.deepEqual(back.to, "bridge");
  assert.deepEqual(back.ct, { type: "user_message", text: "hi" });
});

test("msg envelope round-trip with sealed ct (opaque string)", () => {
  const env: Envelope = {
    to: { client: "abc123" },
    from: "bridge",
    id: "m-2",
    in_reply_to: "m-1",
    ct: "AAECAwQF",
  };
  const back = asEnvelope(decodeFrame(encodeMsg(env)));
  assert.deepEqual(back.to, { client: "abc123" });
  assert.equal(back.ct, "AAECAwQF");
  assert.ok(isSealedCt(back.ct));
  assert.ok(!isSealedCt({ type: "x" }));
});

test("to-client target serializes as object (matches Rust enum)", () => {
  const env: Envelope = { to: { client: "c1" }, id: "1", ct: {} };
  const json = JSON.parse(encodeMsg(env));
  assert.deepEqual(json.body.to, { client: "c1" });
});

test("ids are unique", () => {
  const ids = new Set(Array.from({ length: 100 }, () => newId()));
  assert.equal(ids.size, 100);
});

test("decodeFrame rejects unknown types", () => {
  assert.throws(() => decodeFrame(JSON.stringify({ type: "nope", body: {} })));
});

test("resolveCommand accepts a known command line", () => {
  const commands = [{ name: "review:1" }, { name: "deploy" }, { name: "skill:foo" }];
  assert.deepEqual(resolveCommand("/review:1", commands), {
    ok: true,
    command: "review:1",
    text: "/review:1",
  });
  assert.deepEqual(resolveCommand("/deploy env=prod now", commands), {
    ok: true,
    command: "deploy",
    text: "/deploy env=prod now",
  });
  assert.deepEqual(resolveCommand("  /skill:foo extra ", commands), {
    ok: true,
    command: "skill:foo",
    // Regression: the DELIVERED text is trimmed — Pi anchors command
    // dispatch on startsWith("/") with no trim, so an untrimmed line
    // would reach the LLM as plain text.
    text: "/skill:foo extra",
  });
});

test("resolveCommand rejects non-commands and unknown names", () => {
  const commands = [{ name: "review:1" }];
  // Plain text must never sneak through to the command path...
  const plain = resolveCommand("hello /world", commands);
  assert.equal(plain.ok, false);
  // ...and an unknown command is an error, not a plain-text fallback.
  const unknown = resolveCommand("/nope args", commands);
  assert.equal(unknown.ok, false);
  assert.ok(!unknown.ok && unknown.error.includes("nope"));
  const bare = resolveCommand("/", commands);
  assert.equal(bare.ok, false);
  const empty = resolveCommand("", commands);
  assert.equal(empty.ok, false);
  // Prefix matching is NOT resolution: only exact command names run.
  assert.equal(resolveCommand("/review", commands).ok, false);
});