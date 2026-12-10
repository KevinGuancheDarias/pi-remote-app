# ADR 0002 — Multiple Pi instances via independent rooms (not a mesh)

Date: 2026-12-09
Status: accepted

## Context

The relay enforced "one bridge per room" with a single global room
(`default_room`): a second Pi instance behind the same relay was rejected
with `room_already_open` and could never connect. Users legitimately run
several Pi instances (different machines, or two projects side by side on
one machine) and want to reach each from the phone.

AGENTS.md draws a hard line: **no peers feature**. remote-pi's "peers"
(multi-Pi agent mesh, cross-PC forwarding, leader election) is explicitly
out of scope. The fix must therefore be *isolation*, not *interconnection*.

## Decision

1. **Rooms are the multi-instance unit.** A room stays exactly "one bridge +
   N clients". Two Pi instances = two rooms behind one relay. There is no
   cross-room routing, no sibling discovery, no bridge-to-bridge channel —
   ever. The relay remains auth + routing only.
2. **Bridge-side default room is derived, not configured.** If
   `bridge.json` has an explicit `room`, it wins (back-compat). Otherwise the
   bridge derives `sanitize(hostname + "/" + basename(cwd))` — two instances
   in different project directories auto-separate with zero config.
   `pir setup --room` still pins one explicitly.
3. **Clients roam rooms on one connection.** New control frames:
   `rooms` (relay → client listing after auth and on `list_rooms`),
   `join_room` (client → relay), `room_joined` (confirmation), and
   `client_left` (relay → bridge, so it drops stale sealed-session state).
   Joining a room moves the client's registration; the old bridge is told
   the client left, the new one replays its `session_history`.
4. **E2EE is per room.** `room_joined` carries the new room's bridge
   X25519 key (relay-vouched, same trust model as ADR 0001) and the client
   restarts its ephemeral key exchange. No shared key ever spans two rooms.
5. **`room_already_open` remains the invariant.** A second bridge in an
   occupied room is still rejected and disconnected — now covered by a
   regression test (`relay/tests/room_collision.rs`) and a container E2E
   (`test-lab/e2e/rooms.spec.js` via `test-lab/fake-bridge.mjs`), so the
   one-bridge-per-room guarantee cannot silently regress.
6. **Single-Pi UX is preserved.** The PWA auto-joins the sole bridged room
   when its initial (`default`) room has no bridge, so the quickstart
   flow — which never mentions rooms — keeps working with derived room
   names. A `?room=` URL param (remembered in localStorage) and a room
   picker in the status bar cover explicit selection.

## Consequences

- One relay process, one port, one data dir serves any number of Pi
  instances; the allowlist in `bridges.json` is global (machine identity is
  not room-scoped).
- Room listings only contain rooms a bridge has claimed at least once (plus
  the configured default) — the relay is stateless about rooms that never
  existed, which keeps it a dumb router.
- Deliberately *not* built: cross-room message forwarding, peer rosters,
  `list_peers`/`agent_send`, leader election. If a task smells like any of
  those, it belongs to a different product decision — ask the owner first.