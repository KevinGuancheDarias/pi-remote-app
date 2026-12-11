# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html)
(see the versioning policy in [AGENTS.md](AGENTS.md)).

## [Unreleased] — 1.3.0 (development)

### Added

- **Images in the remote UI, both directions.** The PWA now renders image
  attachments as real thumbnails (click to enlarge in a lightbox) in the
  transcript — user uploads from the replayed history included, not just the
  old "{n} image(s)" hint — and the agent can send images back to the phone:
  a new `send_image` tool (registered by the bridge) pushes an existing image
  file to the connected clients out-of-band (only the path + caption enter
  the LLM context; the tool result stays text-only), and image blocks inside
  any tool result (e.g. `read` on a picture, codemode image generation) are
  mirrored onto the tool card automatically. Wire protocol is additive
  (MINOR): a new `agent_image` frame and an optional `images` field on
  `tool_result`, both carried through history replay. Outbound images are
  validated with the same strict rules as inbound attachments (≤10 MB,
  jpeg/png/webp/gif) and budgeted per frame so sealed boxes stay under the
  relay's frame ceiling.

### Changed

- **`send_image` now works only on PiTether-remote-initiated turns.** The
  tool stays always-active (no `tools`-array churn — true per-turn hiding is
  cache-unsafe on providers that re-send the tool list, e.g. the local
  Strata/Qwen setup), and the rule rides in static tool-description text so
  the system prompt never changes mid-session. Enforcement is deterministic:
  the bridge tracks the turn origin from the `input` event's `source`
  (`"extension"` = injected by the bridge = remote; `"interactive"`/`"rpc"`
  = local) and `execute()` refuses local turns with a text-only result
  telling the model to show or describe the image inline instead — the user
  is at the Pi terminal there. New/reloaded sessions start conservative
  (flag reset at `session_start`).

### Fixed

- **Prompts sent during a session replacement are no longer silently
  dropped.** Clicking "New" (or any session replacement) tears the outgoing
  session down before the fresh one has started; a user message accepted in
  that window was emitted through the outgoing session's `sendUserMessage`,
  which drops it into a dead queue — no turn, no error frame, message gone
  (most visible as the first prompt after "New" vanishing whenever the
  replacement takes longer than the client's settle time). The bridge now
  holds prompts while the replacement is in flight (ownership
  `isReplacementPending`) and delivers them — in order, the first starting
  the new session's turn — from the fresh session's `session_start`.

- **Tool cards survive relay-restart replays.** The bridge broadcast
  `tool_request` but never recorded it in the in-memory history buffer,
  so a reconnect replay carried `tool_result` (and `agent_image`) events
  with nothing to attach them to and the whole tool card vanished from
  the transcript. The start handler now mirrors the broadcast into the
  buffer like every other event (the session-resume seed already
  re-emitted them from the session file — only the buffer had the gap).

- **Assistant text blocks no longer concatenate into one blob.** When a turn
  produced several assistant messages or text blocks (the normal case around
  tool calls), the bridge streamed/recorded them with no boundary marker and
  the client — a dumb append-only consumer — glued them mid-sentence
  ("…proposing a pattern.The state layer…") inside a single paragraph.
  Bridge-only fix, no wire/protocol changes: the live mirror now broadcasts a
  `"\n\n"` separator chunk when a `text_start` arrives in a turn that already
  streamed text; `extractText` joins a message's text blocks with `"\n\n"`
  instead of `""`; and both the live `message_end` recorder and the
  session-resume seeder prepend `"\n\n"` to an assistant message's text when
  the same turn already recorded non-empty assistant text (shared rule,
  unit-tested for live/replay parity). Markdown collapses the extra blank
  lines, so paragraphs render correctly live and after any reconnect replay.
- **Image sends no longer fail silently at the relay.** The protocol's image
  cap (10 MB) and the relay's WebSocket frame cap (4 MiB) were out of step:
  photos above ~2.25 MB passed client-side validation, then the relay killed
  the connection with no error frame and the message was lost without a trace
  (E2EE sealing inflates the wire form ~16/9×: base64 inside the JSON payload,
  then the sealed box base64'd again for the wire). `MAX_FRAME_BYTES` is now
  20 MiB — fits a sealed max-size image with room to spare — and the WS
  transport ceiling sits above it, so oversized frames now get a loud
  `bad_frame` error instead of a silent disconnect. Images above 10 MB are
  still rejected client-side, before anything is sent.
- **Reconnects no longer wipe the transcript.** `room_joined` unconditionally
  cleared the local view, but on a same-room rejoin the bridge's history
  replay and subagent roster frames can land before that control frame —
  wiping exactly the data that just arrived. Only a genuine room change
  invalidates local state now; the replay remains the authoritative
  full substitution.
- **History replays carry image attachments.** The bridge records user
  messages with their `images` (both the live `message_end` mirror and the
  session-resume seeder), and the client rebuilds them on replay — previously
  attachments silently vanished from the transcript after any reconnect.
  Images-only messages (no text) are now recorded in the live mirror too,
  matching the seeder's turn-boundary behaviour.

## [1.2.0] - 2026-12-11

### Added

- **Subagents viewer**: a 🤖 button in the composer (with a running-agents
  badge) opens a roster of the subagents that ran in the session — type,
  description, status, tool-call count, nesting/workflow markers — and taps
  through to the agent's **full conversation** (user/assistant text,
  thinking, tool calls with args and results, compaction dividers). While
  the selected agent is still running, its transcript live-refreshes every
  ~2s (per-message granularity — pi-subagents exposes no token-level child
  stream). New wire frames: `list_subagents`/`get_subagent` actions and
  `subagents_list`/`subagent_transcript` replies. The bridge reads
  pi-subagents strictly over its `pi.events` bus (lifecycle events +
  `subagents:rpc:list`, transcripts parsed from each agent's session file,
  size-capped) and never imports it; the UI degrades gracefully (button
  hidden) when pi-subagents isn't installed.
- **⟳ Reload-session button**: drives a resource hot-reload (extensions,
  skills, templates, themes, keybindings, settings — the conversation is
  not re-read) via a new bridge command `pitether-reload`, which calls
  `ctx.reload()`. Pi's built-in `/reload` cannot be driven remotely: it
  lives in the interactive-mode command layer and is not part of
  `pi.getCommands()`, so the run_command path rejected it as unknown
  (found by E2E testing, not by unit tests). The bridge's reload
  teardown/reconnect re-seeds history, and the client re-runs its key
  exchange when plaintext frames arrive while it still believes the
  session is sealed (the bridge restart loses the old `client_key`
  handshake) — falling back to plaintext when the bridge offers no key.
- **Transcript follows live output while near the bottom**: as streamed
  chunks/tool cards land, the view stays pinned to the latest message as
  long as the scroll sits within ~150px of the bottom edge; scrolling up
  to read history disengages the follow, scrolling back down re-engages
  it (and every fresh replay/reconnect re-arms it). Replaces the old
  unconditional auto-scroll, which targeted the document body instead of
  the transcript scroller and therefore never worked.
- **Session selection jumps to the latest message**: whenever a full
  `session_history` replay lands (picking a session in the picker, a
  reconnect, an F5), the transcript now scrolls to the bottom instead of
  sitting at the top of up to 500 replayed events. The main transcript's
  scroller is the `.turns` container, so this uses a dedicated scroll
  helper rather than the body-level one.

### Fixed

- **The remote UI no longer loses its transcript when the Pi session
  restarts**: the bridge's replay buffer (`session_history` is a full
  substitution) used to start empty after a restart, so the next client
  connect wiped its transcript with nothing. The bridge now seeds the
  buffer from the resumed session's entries at `session_start` (via
  `ctx.sessionManager.getEntries()`), replaying user/assistant messages,
  thinking blocks, and tool calls/results in transcript order — internal
  and notice messages stay filtered out.
- **Subagent content no longer leaks into the remote UI**: pi-subagents
  runs each subagent as a separate `AgentSession` in the same Pi process
  and loads the bridge extension into it, so child sessions used to
  broadcast their tool calls, thinking, and "Answer -" text to connected
  clients and record them in the session history — and a child
  `session_shutdown` could even stop the main relay connection. The bridge
  now enforces session ownership: the first session to connect owns the
  mirror (`bridge/src/ownership.ts`), every other pi instance in the
  process stays silent, and session replacement (`new`/`resume`/`fork`)
  rebinds ownership to the fresh session while keeping the relay
  connection alive.
- **F5 (page reload) no longer strands the client in the relay's default
  room**: token resume carries no room, so the relay places the connection
  in its default room, while the client compared the persisted room (the
  real one, with the bridge) and decided "no move needed" — every frame
  then routed to the default room, producing a spurious `bridge_unavailable`
  banner and an empty transcript (no history replay). Resume now explicitly
  rejoins the persisted room (`join_room`, which is move/idempotent on the
  relay), holding off model/command requests until the join is confirmed.
- **Replayed transcripts keep tool calls and turn boundaries**: the
  client's history replay had no `tool_request` arm, so F5/reconnect
  dropped every tool card (and its result had nothing to pair with);
  image-only user messages produced no `user_message` event, merging
  their turn into the previous card; and the 500-event cap could cut
  mid-turn. Replays now carry tool calls, keep a boundary per user
  message, and truncate at whole-turn boundaries.
- **Replayed transcripts no longer collapse to a single turn**: bridge
  user-echo replay events carry no `in_reply_to` (live path and history
  seeder alike), so every replayed turn was keyed with the empty-string
  id — and the transcript's keyed `For` dropped all but one card. User
  messages without `in_reply_to` now get unique positional ids on replay.
- **Subagents viewer no longer freezes the tab**: the 🤖 modal was
  instantiated inside a reactive closure tracking the whole driver
  signal, so every state update tore it down and re-created it — and each
  fresh instance's open-effect wrote to the driver, re-triggering the
  closure: a self-sustaining re-mount loop. The modal is now mounted once,
  outside the closure (it hides itself while closed).
- **Relay no longer deadlocks when a peer stops reading**: `send_to_client`
  / `send_to_bridge` awaited the bounded per-connection channel send while
  holding the global rooms mutex, so one stalled peer (a frozen tab, a busy
  Pi) filled its 128-slot out channel and parked the next send **under the
  lock** — freezing every registry operation for every room (unread sockets,
  `CLOSE-WAIT` pile-up, HTTP still fast, CPU idle). The sender is now cloned
  out of the lock before the send; per-connection backpressure is unchanged,
  but a stalled peer can only stall the task sending to it. Regression test
  `stalled_peer_does_not_block_registry` reproduces the deadlock.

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