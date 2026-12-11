# Implementation Plan

Companion to [README.md](README.md). Context for this plan: a full reverse-engineering
report of remote-pi v0.7.0 (wire protocol, SDK integration, mesh/daemon internals) is
available at `~/sandbox/remote-pi-investigation/REPORT.md` on the dev machine; protocol
ideas below reference it.

## 1. Goals & non-goals

**Goal:** run `pi` normally on my machine; from my phone, watch the session stream, send
prompts (queued or steering), see tool calls, and run a small set of session actions.
One user, one relay I host.

**Non-goals (v1):** agent mesh (Pi↔Pi), daemon supervision/cron fleet, multi-tenant
hosting, app-store distribution, E2EE across multiple devices/owners (single owner only).

**Explicit differentiators vs remote-pi 0.7.0:**

1. **E2E encryption of message payloads** — relay routes opaque ciphertext (their `ct` is
   plain base64(JSON); Noise code was rolled back).
2. **Small surface** — no mesh, no notary blob, no supervisor. Every piece must earn
   its complexity.
3. **Tracks current Pi** — built against today's extension API (e.g. `agent_settled`,
   `deliverAs`), not a 4-month-old snapshot.

## 2. Architecture

```
 phone / browser ──wss──┐
                        ├──►  relay (Rust, this repo)  ◄──wss── Pi bridge (TS extension, inside pi)
 2nd device   ──wss──┘         auth + route only,                sendUserMessage / event mirroring
                               zero message parsing (v2: E2EE)
                    ▲
        pir CLI (Rust) ── account setup, relay control, tunnel, service install
```

**Language policy: Rust for everything possible.** Relay, CLI, and shared protocol
 types are Rust. The bridge is TypeScript by hard constraint (Pi's extension loader is
 Node/jiti; MCP servers cannot drive the session loop) — keep it a minimal pipe.

- **Bridge** = a Pi extension package (distributed via `pi install npm:...` or git).
  Runs inside the live session; never creates its own AgentSession (validated by the
  remote-pi investigation — that is the whole trick).
- **Relay** = single-purpose WS router: accepts two classes of client (bridge, phone),
  authenticates each once, routes framed messages between them by room. No business logic.
- **CLI (`pir`)** = Rust binary: `pir setup` (config + account/user creation with
  Argon2id password hash), `pir relay` (run/install the relay as a service), `pir tunnel`,
  `pir devices` (list/revoke device tokens). All operational tooling lives here, not in
  the bridge.
- **Web client** = **Leptos** (Rust→WASM, decided). Installable PWA; shares the
  `protocol` crate's serde frame types with the relay/CLI where shapes match.
- **Android app** = pending framework research (see §5 open questions).

### Wire protocol (v1 sketch)

Transport: JSON lines over WebSocket. Frames:

- Bridge auth: `hello{pubkey, room}` → `challenge{nonce}` → `auth{sig}` (Ed25519
  challenge-response — proven design, keep it; machine identity, not user-facing).
- Client auth: **username + password login, then device binding** (owner decision —
  no QR pairing anywhere).
  1. `login{user, password}` → relay verifies against an Argon2id hash → returns a
     long-lived bearer token bound to the reported `device_id`.
  2. `device_id` comes from the platform (Android: `Settings.Secure.ANDROID_ID`,
     which since Android 8 is scoped per app-signing-key + user + device — stable and
     unguessable enough for a self-hosted single-user relay; never treat it as a secret).
  3. New device_id on first login = auto-enrolled (single-owner system); optional
     `pir devices` CLI to list/revoke tokens later.
  Password travels only over TLS to our own relay; token storage on the client is the
  platform keystore.
- Routing envelope: `{room, to, id, ct}` where v1 `ct` = JSON (plaintext over wss,
  documented honestly); v2 `ct` = sealed box (X25519 + ChaCha20-Poly1305), relay never
  parses it.
- Message vocabulary: start from remote-pi's proven set (~35 types) trimmed to what we
  ship: `user_message{text, images?}`, `agent_chunk{delta}`, `tool_request/tool_result`,
  `agent_done`, `error`, `cancel`, `session_sync`, actions (`compact`, `new`, `model_set`,
  `thinking_set`, `list_models` → `action_ok/action_error`). No approval prompts
  (`ui_request/ui_response`) — out of scope. Correlate turns by client-assigned
  message id (`in_reply_to`).
- Subagents viewer (pi-subagents integration, additive MINOR frames): actions
  `list_subagents` / `get_subagent{id}`; replies `subagents_list{supported, agents[]}`
  (roster, also pushed on lifecycle events) and `subagent_transcript{id, running,
  truncated, entries[]}` (full substitution, like `session_history`). The bridge reads
  pi-subagents only over its `pi.events` bus — never imports it.
- Liveness: relay pings; clients watchdog ~70s idle; reconnect with `[1,2,5,10,30]s` cap.
- History sync on reconnect: bridge keeps an in-memory buffer fed by `message_end` and
  replays `session_history` (full substitution, client replaces local cache).

### Pi bridge responsibilities (from the investigation)

- No pairing UI at all: the bridge authenticates to the relay with its Ed25519 key
  (challenge-response) and clients authenticate separately with user/password → device
  token. The bridge just accepts any token-bearing client in its room.
- Inbound prompt: `pi.sendUserMessage(content, {deliverAs: "steer"})`; queue-and-drain
  for messages arriving mid-busy-turn; images as multimodal content array.
- Outbound: subscribe `message_update` (text deltas), `tool_execution_start/end`,
  `agent_end`, `turn_start/end`; mirror `input` for terminal typing; publish busy/model
  state.
- Actions: `ctx.compact()`, `ctx.newSession()`, `pi.setModel()`, `pi.setThinkingLevel()`,
  `ctx.modelRegistry.getAvailable()`.
- Hygiene: filter internal preview messages from `context` events and compaction so they
  never reach the LLM; dedupe double-loads; clean teardown on `session_shutdown`.

## 3. Phases

### Phase 0 — Scaffolding (½ day)

- `cargo init` workspace: crates `relay` (binary), `pir` (CLI binary),
  `protocol` (shared types: frames, envelope, crypto helpers, reused by relay+CLI),
  `bridge` stays TS outside the workspace (documented).
- License: **MIT** (decided) — add the LICENSE file here.
- CI: fmt, clippy, test on GitHub Actions. rustfmt + cargo-deny.
- ADR-style note in `docs/` recording the E2EE-later decision and why.

### Phase 1 — Relay MVP (1–2 days)

- axum/tokio WS server; two roles (bridge, client); Ed25519 challenge-response for
  bridge; token auth for clients; room registry; route `{room,to,ct}` frames verbatim.
- Single-user assumption; config via env/file; structured logs (no message bodies).
- Integration test: fake bridge + fake client talk through it.
- **Exit criterion:** two processes on separate machines hold a conversation via the relay.

### Phase 2 — Bridge MVP + CLI setup (2–3 days)

- `pir` CLI (Rust): setup wizard, account creation (Argon2id), relay start/install.
- TS extension in `bridge/` (own subfolder, its own package.json; pi package manifest)
  kept minimal: pairing handoff from `pir`, relay connect with auth + reconnect, prompt
  intake (steer + queue-drain), event mirroring, `session_sync` buffer.
- Manual test with the phase-1 relay using a throwaway web client (wscat or a 50-line
  HTML page).
- **Exit criterion:** send a prompt from the browser client, watch the real session
  stream back, kill wifi mid-turn, reconnect, get history.
- **Containerized test lab (podman):** a `Containerfile` image installing Pi + the
  relay + the bridge, configured together. Pi runs headless (`pi --mode rpc` with the
  bridge loaded); a small **mock OpenAI-compatible provider** (canned streamed
  responses) keeps tests deterministic and free of real API tokens. Headless-browser
  tests (Playwright) drive the PWA against it: prompt in → stream out, reconnect +
  history replay, concurrent devices. The same image seeds the Phase 5 one-command
  self-host demo. Keep podman an *asset*, not a dependency — relay and protocol tests
  must run without it.

### Phase 3 — Web client (2–4 days)

- **Leptos** (Rust→WASM), installable PWA: chat view with streaming markdown,
  tool-call collapsibles, diff view for edits, model/thinking pickers, compact/new
  buttons, image attach. Tool-approval prompts are out of scope (answered in Pi's own
  UI/terminal).
- Reconnect + history substitution; multi-device (two browsers) sanity check.
- **Exit criterion:** daily-drivable from the phone on LAN/tailnet.

### Phase 4 — Hardening (2–3 days)

- E2EE: per-session X25519 agreement brokered by the relay after login (bridge pubkey
  delivered to authenticated clients), ChaCha20-Poly1305 sealed `ct`; relay stays a dumb
  router for payloads; document trust model (relay vouches for key exchange).
- Notifications on turn completion (web push); max frame sizes on relay; **rate limiting
  on login only** (brute-force protection — no general request rate limits);
  audit log of auth events.
- Explicitly out of scope: tool approval from phone, general relay rate limiting.

### Phase 5 — Distribution & polish (ongoing)

- Publish bridge as npm package (`pi install npm:pi-remote-app-bridge`); relay release
  binaries + docker; versioned protocol with capability negotiation.
- Native mobile app only if PWA notifications/background prove insufficient.

## 4. Risks & mitigations

| Risk | Mitigation |
|---|---|
| Pi extension API churn (the thing that killed remote-pi) | Pin to peer dep range, CI against latest Pi release, keep bridge surface to stable events only |
| Scope creep toward mesh/daemon | Non-goals list above; every phase has an exit criterion |
| E2EE retrofit pain | Protocol frames carry opaque `ct` from day 1 so encryption is a drop-in, not a rewrite |
| Relay sees metadata even with E2EE | Honest docs; single-user self-hosted; LAN/tailnet default recommendation |
| PWA notification limits on iOS | Fallback: ntfy.sh / Telegram bridge as notification channel; evaluate native app in phase 5 |

## 5. Open questions

- [x] ~~License~~ — **decided: MIT** (owner).
- [x] ~~Repo layout~~ — **decided: monorepo**; `bridge/` (TS) lives in this repo,
      excluded from the cargo workspace (owner).
- [x] ~~Client language~~ — **decided: Leptos** (Rust→WASM) for the web client.
- [x] **Android app framework — decided: Dioxus 0.7 mobile** (owner, 2026-11-30).
      Rationale: only option where the UI is 100% Rust (never touch HTML/JS/Kotlin);
      renders via Android System WebView (Rust VDOM diffed in Rust → DOM mutations over
      local WS), the same substrate as Tauri — so nothing is lost rendering-wise vs the
      JS alternative. Known costs accepted: notifications/background-WS glue is
      hand-rolled; spike-test the `button onclick` Android WebView bug (#5786) early.
      Research: [`docs/android-framework-research.md`](docs/android-framework-research.md),
      [`docs/dioxus-rendering-research.md`](docs/dioxus-rendering-research.md).
      Flutter-in-Rust ruled out (no shippable path in 2026; `dioxus-native` custom
      renderer doesn't build for Android yet — revisit later).
- [x] ~~Android phase timing~~ — **decided (owner):** web client first; the PWA is
      easier to test (headless browser automation) and proves the protocol before the
      Dioxus app (phase 5+).
- [ ] Single relay for many rooms vs one relay per user (recommendation: many rooms,
      one account token — keeps the router dumb)
- [x] ~~Name~~ — **decided: PiTether** (owner). `pi-remote-app` stays the repo name;
      the CLI remains `pir`; bridge package name picked at packaging time (phase 5).
