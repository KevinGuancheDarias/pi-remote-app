/**
 * App-owned message queue + busy-state machine (pure, unit-testable).
 *
 * Pi requires `deliverAs` when a turn is already running; the bridge sends
 * directly when idle and steers when busy. This module owns ordering:
 * messages that arrive during a drain (idle but a run is starting) queue up
 * and are emitted in order at `agent_settled`, one per settle once a run
 * has started.
 */

export type Delivery = "direct" | "steer" | "queued";

export interface QueueItem<T> {
  payload: T;
  seq: number;
}

/**
 * Emit callback. Returns true when emitting started (or joined) a Pi run —
 * the drain then stops so the next item waits for the following settle.
 */
export type EmitFn<T> = (payload: T, delivery: Delivery) => boolean;

export class MessageQueue<T> {
  private pending: QueueItem<T>[] = [];
  private seq = 0;
  private _busy = false;
  private _draining = false;

  get busy(): boolean {
    return this._busy;
  }

  get queued(): number {
    return this.pending.length;
  }

  /**
   * Accept an incoming message.
   * - busy -> emit as "steer" (Pi injects it into the running turn)
   * - idle, not draining -> emit as "direct"
   * - idle but draining -> queue for agent_settled
   */
  push(payload: T, onEmit: EmitFn<T>): Delivery {
    this.seq += 1;
    if (this._busy) {
      onEmit(payload, "steer");
      return "steer";
    }
    if (this._draining) {
      this.pending.push({ payload, seq: this.seq });
      return "queued";
    }
    onEmit(payload, "direct");
    return "direct";
  }

  /** Called on agent_start: the session is busy. */
  markBusy(): void {
    this._busy = true;
  }

  /**
   * Called on agent_settled: mark idle, then drain queued items in order.
   * Stops as soon as an emit reports a started run (the item that follows
   * waits for the next settle) or the queue empties.
   */
  markIdleAndDrain(onEmit: EmitFn<T>): number {
    this._busy = false;
    this._draining = true;
    let drained = 0;
    try {
      while (this.pending.length > 0 && !this._busy) {
        const item = this.pending.shift() as QueueItem<T>;
        const started = onEmit(item.payload, "direct");
        drained += 1;
        if (started) this._busy = true;
      }
    } finally {
      this._draining = false;
    }
    return drained;
  }

  /** Test/inspection helper. */
  drainState(): { busy: boolean; draining: boolean; queued: number } {
    return { busy: this._busy, draining: this._draining, queued: this.pending.length };
  }
}