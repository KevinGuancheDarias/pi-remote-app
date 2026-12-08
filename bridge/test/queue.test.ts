import { test } from "node:test";
import assert from "node:assert/strict";

import { MessageQueue } from "../src/queue.ts";

/** Seed the pending queue directly (tests only). */
function seed<T>(q: MessageQueue<T>, items: T[]): void {
  const internals = q as unknown as {
    pending: Array<{ payload: T; seq: number }>;
    seq: number;
  };
  for (const payload of items) {
    internals.seq += 1;
    internals.pending.push({ payload, seq: internals.seq });
  }
}

test("idle: messages emit directly", () => {
  const q = new MessageQueue<string>();
  const emitted: Array<[string, string]> = [];
  assert.equal(q.push("a", (p, d) => (emitted.push([p, d]), false)), "direct");
  assert.equal(q.push("b", (p, d) => (emitted.push([p, d]), false)), "direct");
  assert.deepEqual(emitted, [
    ["a", "direct"],
    ["b", "direct"],
  ]);
});

test("busy: messages steer, nothing queues", () => {
  const q = new MessageQueue<string>();
  const emitted: Array<[string, string]> = [];
  q.markBusy();
  assert.equal(q.push("a", (p, d) => (emitted.push([p, d]), false)), "steer");
  assert.equal(q.push("b", (p, d) => (emitted.push([p, d]), false)), "steer");
  assert.deepEqual(emitted, [
    ["a", "steer"],
    ["b", "steer"],
  ]);
  assert.equal(q.queued, 0);
});

test("drain emits queued items in order", () => {
  const q = new MessageQueue<string>();
  seed(q, ["one", "two", "three"]);
  assert.equal(q.queued, 3);
  const order: string[] = [];
  const n = q.markIdleAndDrain((p) => {
    order.push(p);
    return false; // no run started
  });
  assert.equal(n, 3);
  assert.deepEqual(order, ["one", "two", "three"]);
  assert.equal(q.queued, 0);
});

test("drain stops when an emit starts a run; remainder waits for next settle", () => {
  const q = new MessageQueue<string>();
  seed(q, ["a", "b", "c"]);
  const order: string[] = [];
  const n = q.markIdleAndDrain((p) => {
    order.push(p);
    return p === "b"; // run started on the second item
  });
  assert.equal(n, 2);
  assert.deepEqual(order, ["a", "b"]);
  assert.equal(q.queued, 1);
  assert.equal(q.busy, true);

  // Next settle drains the rest.
  const n2 = q.markIdleAndDrain((p) => {
    order.push(p);
    return false;
  });
  assert.equal(n2, 1);
  assert.deepEqual(order, ["a", "b", "c"]);
  assert.equal(q.queued, 0);
});

test("push during drain queues instead of emitting", () => {
  const q = new MessageQueue<string>();
  seed(q, ["first"]);
  const order: string[] = [];
  let pushed = false;
  q.markIdleAndDrain((p) => {
    order.push(`drain:${p}`);
    // Reentrant push while draining -> queued, emitted after (only once —
    // pushing on every emit would loop forever).
    if (!pushed) {
      pushed = true;
      q.push("added", () => false);
    }
    return false;
  });
  assert.deepEqual(order, ["drain:first", "drain:added"]);
  assert.equal(q.queued, 0);
});

test("counters reflect state", () => {
  const q = new MessageQueue<string>();
  assert.equal(q.busy, false);
  assert.equal(q.queued, 0);
  q.markBusy();
  assert.equal(q.busy, true);
  q.markIdleAndDrain(() => false);
  assert.equal(q.busy, false);
});