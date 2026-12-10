# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html)
(see the versioning policy in [AGENTS.md](AGENTS.md)).

## [Unreleased] — 1.2.0 (development)

## [1.1.0] - 2026-12-10

### Added

- **Per-instance rooms for multiple Pi sessions in the same directory**:
  the bridge's derived room name now carries the session identity — the
  session NAME when the session has one, otherwise the first 8 chars of the
  session id (UUIDv7, unique by construction, so no collision handling) —
  flattened through the existing sanitizer (e.g.
  `kgdl-server02-owge-my-work`, `kgdl-server02-owge-01a0a42a`). An explicit
  `room` pin in `bridge.json` keeps absolute precedence, and the room is
  resolved at relay-connect time; the PWA room picker already lists every
  instance as its own session, so there are no client changes. (Cosmetic:
  renaming the session or the `new` action does not rename the live room —
  it picks up the new identity on the next connect.)

- **Live room picker**: the relay now pushes the refreshed room listing to
  every authenticated client when a bridge registers or disconnects, so
  newly opened Pi sessions appear in the PWA session picker without a page
  reload.

- **Collapsible thinking blocks in the PWA**: the model's thinking streams
  live (`thinking_chunk` frames), is recorded in the session history for
  reconnect replays, and renders Pi-style — a muted `▸ Thinking...` row that
  expands on click into italic thinking text and collapses again. The Pi
  `hideThinkingBlock` setting (via `pi.getSettings()`) is sent as a
  `thinking_config` frame and only decides the initial expanded/collapsed
  state; toggling always works. Thinking is display-only and never enters
  the LLM context.

- **Scripted releases**: `scripts/release.sh X.Y.Z` verifies the tree, tags
  `vX.Y.Z`, and rolls master to the next development version.

### Changed

- The project now maintains this changelog; every change must be recorded
  here under the appropriate version header (policy in AGENTS.md).
- README carries an explicit AI-generation disclaimer (all code AI-generated
  with a local Qwen 4 model, no human code review; functionality tested
  locally only); CI cancels superseded runs on pull-request updates.
- **Decluttered session picker**: the PWA room picker now lists only LIVE
  sessions (plus the current room even when its bridge is gone, labelled
  "(offline)"), most recently connected first. Closed sessions move behind
  a new `○ N` button in the status bar that opens a modal — most recently
  disconnected first; picking one joins it exactly like the picker, and
  both lists update live as bridges come and go. Powered by an additive
  `last_seen` field on the room listing (`RoomInfo`): the relay stamps
  bridge connect/disconnect times (old peers default to 0).

## [1.0.0] - 2026-12-10

First tagged release — working v1 of the PiTether stack.

### Added

- **Relay** (Rust, axum/tokio): WebSocket router with Ed25519 challenge-
  response bridge auth, user/password login issuing device-bound tokens
  (Argon2id), multi-room registry (one bridge + N clients per room),
  login-only rate limiting, JSONL audit log, and opaque `ct` routing
  envelopes that never inspect payload contents.
- **Bridge** (TypeScript Pi extension): mirrors a live Pi session to the
  relay — streamed chunks, tool calls, busy state, session-history replay
  on reconnect, mid-turn steering with an app-owned queue drained at
  `agent_settled`, image attachments, model/thinking pickers, compact and
  new-session actions.
- **E2EE (v2)**: X25519 key exchange brokered by the relay (vouched
  bridge key + ephemeral client keys), HKDF-SHA256 + ChaCha20-Poly1305
  sealed boxes with fresh salts; plaintext v1 fallback with a 🔒 badge.
- **CLI (`pir`)**: `pir setup` (data dir, user account, bridge identity,
  optional bridge install into `~/.pi/agent/extensions`), `pir relay run`,
  `pir devices list/revoke`.
- **Client (Leptos PWA)**: login, streaming markdown chat, collapsible tool
  calls with diffs, model/thinking pickers, compact/new/cancel, image
  attach, reconnect with history replay, in-page notifications.
- **Multi-Pi-instance support**: multiple rooms per relay, client room
  listing/switching (`rooms`, `list_rooms`, `join_room`, `room_joined`,
  `client_left`), bridge rooms auto-derived from hostname + working
  directory, PWA room picker with silent auto-join.
- **Slash commands from the PWA**: `list_commands`/`run_command` with a
  modal + autocomplete; commands dispatch through Pi's command path
  (`expandPromptTemplates`), never to the LLM as plain text.
- **Extension UI notices**: `-notice` custom-message convention mirrored to
  clients as ephemeral toasts (`ui_notice`), filtered from LLM context and
  history.
- **Test lab**: dependency-free mock OpenAI-compatible LLM, container image
  running the whole stack, Playwright E2E suite (login → stream → tool call
  → cancel → relay-kill/reconnect/history → two browsers → room collision
  and multi-room specs).

### Security

- Bridge machine identity via Ed25519 allowlist; client devices bound to
  login-issued bearer tokens, revocable via `pir devices revoke`.
- Secret files written with 0600 permissions; key material gitignored.