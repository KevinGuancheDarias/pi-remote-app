import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";

import {
  ed25519PrivateFromSecret,
  ed25519PublicFromPrivate,
  signNonce,
  verifySig,
  x25519PublicFromSecret,
  sharedSecret,
  seal,
  open,
  sealJson,
  openJson,
} from "../src/crypto.ts";

test("ed25519 sign/verify round-trip", () => {
  const secret = randomBytes(32).toString("base64");
  const priv = ed25519PrivateFromSecret(secret);
  const pub = ed25519PublicFromPrivate(priv);
  const nonce = randomBytes(32).toString("base64");
  const sig = signNonce(secret, nonce);
  assert.ok(verifySig(pub, nonce, sig));
  assert.ok(!verifySig(pub, nonce + "x", sig));
});

test("ed25519 pubkey matches a known vector", () => {
  // All-zero seed: public key verified against ed25519-dalek (protocol crate)
  // and python cryptography — hex 3b6a27bcceb6a42d62a3a8d02a6f0d73653215771de243a63ac048a18b59da29.
  const secret = Buffer.alloc(32, 0).toString("base64");
  const priv = ed25519PrivateFromSecret(secret);
  const pub = ed25519PublicFromPrivate(priv);
  assert.equal(pub, "O2onvM62pC1io6jQKm8Nc2UyFXcd4kOmOsBIoYtZ2ik=");
  // sanity: signature verifies
  const sig = signNonce(secret, "challenge");
  assert.ok(verifySig(pub, "challenge", sig));
});

test("x25519 shared secret agrees both directions", () => {
  const aSecret = randomBytes(32).toString("base64");
  const bSecret = randomBytes(32).toString("base64");
  const aPub = x25519PublicFromSecret(aSecret);
  const bPub = x25519PublicFromSecret(bSecret);
  const sharedA = sharedSecret(aSecret, bPub);
  const sharedB = sharedSecret(bSecret, aPub);
  assert.ok(sharedA.equals(sharedB));
});

test("seal/open round-trip", () => {
  const aSecret = randomBytes(32).toString("base64");
  const bSecret = randomBytes(32).toString("base64");
  const sharedA = sharedSecret(aSecret, x25519PublicFromSecret(bSecret));
  const sharedB = sharedSecret(bSecret, x25519PublicFromSecret(aSecret));
  const msg = { type: "agent_chunk", delta: "hello é🌍" };
  const sealed = sealJson(sharedA, msg);
  assert.deepEqual(openJson(sharedB, sealed), msg);
});

test("wrong key fails to open", () => {
  const s1 = randomBytes(32).toString("base64");
  const s2 = randomBytes(32).toString("base64");
  const s3 = randomBytes(32).toString("base64");
  const shared1 = sharedSecret(s1, x25519PublicFromSecret(s2));
  const shared3 = sharedSecret(s3, x25519PublicFromSecret(s2));
  const sealed = sealJson(shared1, { a: 1 });
  assert.throws(() => openJson(shared3, sealed));
});

test("tampered box fails", () => {
  const s1 = randomBytes(32).toString("base64");
  const s2 = randomBytes(32).toString("base64");
  const shared = sharedSecret(s1, x25519PublicFromSecret(s2));
  const sealed = Buffer.from(sealJson(shared, { a: 1 }), "base64");
  sealed[sealed.length - 1] ^= 1;
  assert.throws(() => open(shared, sealed.toString("base64")));
});

test("per-frame keys differ (random salt)", () => {
  const s1 = randomBytes(32).toString("base64");
  const s2 = randomBytes(32).toString("base64");
  const shared = sharedSecret(s1, x25519PublicFromSecret(s2));
  const a = sealJson(shared, { x: 1 });
  const b = sealJson(shared, { x: 1 });
  assert.notEqual(a, b);
});

test("raw seal/open matches byte format", () => {
  const s1 = randomBytes(32).toString("base64");
  const s2 = randomBytes(32).toString("base64");
  const shared = sharedSecret(s1, x25519PublicFromSecret(s2));
  const plaintext = Buffer.from("binary\x00\xff data");
  const sealed = seal(shared, plaintext);
  assert.ok(open(shared, sealed).equals(plaintext));
});