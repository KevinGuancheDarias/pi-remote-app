# ADR 0001 — E2EE later, via opaque `ct` payloads

Date: 2026-12-08
Status: accepted

## Context

The relay routes JSON lines between a Pi bridge (inside a live Pi session)
and client apps (PWA today, mobile later). remote-pi ships plaintext-over-WSS:
its `ct` container is `base64(JSON)` and a Noise_XX implementation was rolled
back before release. We want end-to-end encryption of message payloads, but
the relay must remain a dumb auth+route box with zero business logic, and we
do not want to paint ourselves into a corner where adding E2EE later requires
relay changes.

## Decision

1. **The relay never parses `ct`.** Every routed frame carries an opaque
   `ct` payload plus routing metadata (`to`, `from`, `id`, `in_reply_to`)
   in the clear. The relay forwards `ct` verbatim (as a JSON value: object in
   v1, base64 string in v2 — routing does not depend on which).
2. **Two protocol versions.** v1 = plaintext JSON inside `ct` (kept for
   debugging and for the test lab). v2 = sealed box: client generates an
   ephemeral X25519 keypair per connection; the bridge holds a long-lived
   X25519 key issued by `pir setup`; both derive a shared secret via
   X25519 + HKDF-SHA256, and each frame is sealed with ChaCha20-Poly1305
   under a fresh per-frame key (random salt).
3. **Trust model:** the relay vouches for the bridge's X25519 key by
   delivering it inside the `token` frame at client login. A malicious relay
   could substitute its own key — acceptable for a self-hosted single-owner
   deployment, and documented as such. Machine identity of the bridge itself
   remains Ed25519 challenge-response against an allowlist issued by
   `pir setup`.

## Consequences

- v2 can ship as a drop-in: only bridge and client change; the relay is
  unaffected beyond brokering the client's ephemeral pubkey.
- The relay still sees metadata (rooms, ids, timing, sizes). Documented as a
  known limit.
- Frame size cap (~4 MiB) applies to sealed frames too; images are validated
  on both ends before sealing.