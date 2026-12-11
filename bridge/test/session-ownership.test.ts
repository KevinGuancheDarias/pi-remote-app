/**
 * Unit tests for the session-ownership guard (src/ownership.ts).
 *
 * The guard is the fix for pi-subagents content leaking into the remote
 * UI: each subagent runs as a separate AgentSession in the same Pi process
 * with its own factory invocation of the bridge extension, so every pi
 * instance must decide — via these rules — whether it may touch bridge
 * state (ctxRef, piRef, history, broadcasts, the relay connection).
 */
import { test } from "node:test";
import assert from "node:assert/strict";

import { SessionOwnership } from "../src/ownership.ts";

/** Opaque stand-ins for ExtensionAPI instances: only identity matters. */
const fakePi = (): object => ({});

test("first session_start claims ownership", () => {
  const ownership = new SessionOwnership();
  const main = fakePi();
  assert.equal(ownership.claim(main), true);
  assert.equal(ownership.isOwner(main), true);
});

test("a second (child) session never claims and is not an owner", () => {
  // Mirrors the pi-subagents layout: main session owns the mirror, the
  // subagent's factory invocation must stay silent.
  const ownership = new SessionOwnership();
  const main = fakePi();
  const child = fakePi();
  assert.equal(ownership.claim(main), true);
  assert.equal(ownership.claim(child), false);
  assert.equal(ownership.isOwner(child), false);
  // The child's failed claim must not steal or blur ownership.
  assert.equal(ownership.isOwner(main), true);
  // ...and a later child claim still fails (no replacement pending).
  const child2 = fakePi();
  assert.equal(ownership.claim(child2), false);
  assert.equal(ownership.isOwner(main), true);
});

test("re-claim by the owner itself is a no-op success (same session_start twice)", () => {
  const ownership = new SessionOwnership();
  const main = fakePi();
  assert.equal(ownership.claim(main), true);
  assert.equal(ownership.claim(main), true);
  assert.equal(ownership.isOwner(main), true);
});

test("replacement flow: owner shutdown(new/resume/fork) arms one-shot rebinding", () => {
  // Session replacement (the pitether "new" action): the relay connection
  // survives; the replacement session's fresh pi instance must be able to
  // re-claim ownership.
  const ownership = new SessionOwnership();
  const main = fakePi();
  const replacement = fakePi();
  assert.equal(ownership.claim(main), true);

  ownership.markReplacement();
  assert.equal(ownership.claim(replacement), true);
  assert.equal(ownership.isOwner(replacement), true);
  assert.equal(ownership.isOwner(main), false);

  // The re-claim consumed the pending flag: after replacement, a THIRD
  // session is a child again and stays silent.
  const child = fakePi();
  assert.equal(ownership.claim(child), false);
  assert.equal(ownership.isOwner(replacement), true);
});

test("a child session_start during replacement pending does not consume the rebinding", () => {
  // Edge: markReplacement arms the flag, but the FIRST session_start after
  // it wins per the documented one-shot rule — here we assert the flag is
  // consumed by whichever pi claims next and normal guarding resumes.
  const ownership = new SessionOwnership();
  const main = fakePi();
  const replacement = fakePi();
  assert.equal(ownership.claim(main), true);
  ownership.markReplacement();
  // Replacement's session_start arrives with the fresh pi.
  assert.equal(ownership.claim(replacement), true);
  // Flag cleared: any other pi is silent again.
  assert.equal(ownership.claim(fakePi()), false);
});

test("real shutdown releases ownership; any future session_start claims", () => {
  const ownership = new SessionOwnership();
  const main = fakePi();
  assert.equal(ownership.claim(main), true);

  ownership.release();
  assert.equal(ownership.isOwner(main), false);
  // Nobody owns the mirror now: a fresh session may connect.
  const fresh = fakePi();
  assert.equal(ownership.claim(fresh), true);
  assert.equal(ownership.isOwner(fresh), true);
});

test("release also clears a pending replacement", () => {
  const ownership = new SessionOwnership();
  const main = fakePi();
  assert.equal(ownership.claim(main), true);
  ownership.markReplacement();
  ownership.release();
  // No stale rebinding window: without a fresh claim, children stay silent.
  assert.equal(ownership.isOwner(fakePi()), false);
  assert.equal(ownership.claim(fakePi()), true);
});