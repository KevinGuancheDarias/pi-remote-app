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