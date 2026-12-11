/**
 * Session-ownership guard for the PiTether bridge.
 *
 * Invariant: exactly ONE AgentSession in this process owns the relay
 * mirror. Pi-subagents (and any multi-session SDK usage) runs each
 * subagent as a separate AgentSession in the same Pi process and loads
 * every discovered extension into it, so the bridge factory runs inside
 * subagent sessions too. Without a guard their `message_update` /
 * `tool_execution_*` events get broadcast to remote clients and recorded
 * in history, and a child `session_shutdown` can tear down the main
 * relay connection.
 *
 * Rule: the FIRST session to call {@link SessionOwnership.claim} owns
 * the mirror; every other pi instance in the process stays silent. On
 * session replacement (reasons `new`/`resume`/`fork`) the owner calls
 * {@link SessionOwnership.markReplacement} so the NEXT `session_start` —
 * a fresh pi instance for the replacement session — may re-claim while
 * the relay connection survives; a real shutdown calls
 * {@link SessionOwnership.release} and any future session_start may
 * claim again.
 */

/** We only ever compare instances, so identity is all we need. */
export type SessionIdentity = object | null;

export class SessionOwnership {
  private owner: SessionIdentity = null;
  private replacementPending = false;

  /**
   * Try to claim ownership for `pi` on `session_start`. Returns true when
   * `pi` becomes (or remains) the owner; false for child sessions, which
   * must not touch any bridge state (ctxRef, thinking defaults, ...).
   */
  claim(pi: SessionIdentity): boolean {
    if (this.owner !== null && this.owner !== pi && !this.replacementPending) return false;
    this.owner = pi;
    this.replacementPending = false;
    return true;
  }

  /** True when events from `pi` belong to the owning session. */
  isOwner(pi: SessionIdentity): boolean {
    return pi === this.owner;
  }

  /** The owner is shutting down for replacement: the next claim() wins. */
  markReplacement(): void {
    this.replacementPending = true;
  }

  /**
   * True between markReplacement() and the next successful claim(): the
   * outgoing session is already torn down, but the replacement session's
   * session_start has not re-claimed yet. Callers that would emit into the
   * (now dead) outgoing session must hold instead — see the bridge's
   * pendingReplacement buffer.
   */
  isReplacementPending(): boolean {
    return this.replacementPending;
  }

  /** The owner shut down for real: forget it; any future claim() wins. */
  release(): void {
    this.owner = null;
    this.replacementPending = false;
  }
}