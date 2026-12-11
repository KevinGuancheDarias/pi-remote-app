# AGENTS.md — pi-remote-app

Full context for AI agents working in this repo. Read this before touching anything.

## What this project is

**pi-remote-app** is a small, self-hosted stack for remote-controlling the
[Pi coding agent](https://github.com/earendil-works/pi) (earendil-works) from a
phone/browser. Pi runs normally on the user's machine; this project adds:

1. **Bridge** — a TypeScript **Pi extension** that runs *inside* a live Pi session
   (lives in `bridge/`, own package.json, NOT part of the cargo workspace). TypeScript
   is a hard constraint: Pi loads extensions via jiti in its Node process; there is no
   Rust path to the in-process extension API (MCP servers can't drive the session loop).
2. **Relay** — a Rust WebSocket router (this repo's main artifact; crates under the
   cargo workspace, e.g. `relay/`). Auth + routing only, no business logic.
3. **CLI** — Rust binaries in this repo for all user-facing tooling: setup/account
   wizard, relay control, tunnel, service install, device-token management.
4. **Client** — installable PWA/web app built with **Leptos** (Rust→WASM, decided).
5. **Android app** — **Dioxus 0.7 mobile** (decided): UI 100% Rust, WebView-rendered
   (Rust VDOM → DOM mutations in Android System WebView). Notifications/background-WS
   glue will be hand-rolled; spike-test WebView `button onclick` bug (#5786) early.
   Do not propose Tauri/Flutter/Kotlin-shell alternatives without new evidence —
   rationale in `docs/dioxus-rendering-research.md` and plan §5.
   Login is user/password + ANDROID_ID device binding, so no QR-scanner requirement.

The core architectural insight (validated by reverse-engineering remote-pi v0.7.0):
**do not reimplement an agent-session client** — the bridge drives Pi purely through the
extension API (`pi.sendUserMessage`, `pi.on(...)` events, `ctx.compact()/newSession()`,
`pi.setModel/setThinkingLevel`) and mirrors session events back out. The daemon story,
if ever needed, is just `pi --mode rpc` with the same extension loaded inside.

## Read first

- `README.md` — scope, non-goals, prior art.
- `IMPLEMENTATION_PLAN.md` — the authoritative plan: phases 0–5 with exit criteria,
  wire-protocol sketch, risks. Follow it; don't invent architecture it didn't sanction.
- Investigation report (on the dev machine, not in this repo):
  `~/sandbox/remote-pi-investigation/REPORT.md` — complete reverse-engineered spec of
  remote-pi 0.7.0 (wire protocol, message vocabulary, SDK integration map, trust model).
  Use it as the reference when designing protocol details.

## Product constraints (do not violate)

- **Single user, one self-hosted relay.** No multi-tenancy, no cloud dependency.
- **Out of scope (for now):** agent mesh (Pi↔Pi messaging), daemon fleet/cron
  supervision, app-store distribution. If a task smells like mesh/supervisor work,
  stop and ask.
- **No peers feature — decided, not deferred.** The relay's "peers" concept from
  remote-pi (multi-Pi agent mesh, cross-PC forwarding, peer rosters, `list_peers` /
  `agent_send`, UDS broker, leader election) is explicitly NOT part of this project
  and must not be designed in, stubbed in, or left hook-points for. A relay room is
  exactly one bridge session + its clients. Don't add peer-to-peer routing, sibling
  discovery, or anything resembling the mesh — "just in case" was considered and
  rejected by the owner.
- **E2E-encryption-friendly from day 1:** routing frames carry an opaque `ct` payload
  so sealing it later is a drop-in. v1 may ship plaintext-over-wss but must not add
  relay-side parsing that would break that.
- **Tool approval from the phone is OUT of scope** (owner decision): no
  `tool_call` gate, no `ui_request/ui_response` prompts — approvals are answered
  in Pi's own UI/terminal. Relay rate limiting is **login-only** (brute-force
  protection).
- **Track current Pi APIs.** The predecessor project froze and rotted because Pi's
  extension API churns. Prefer stable events (`agent_settled`, not `agent_end`, for
  idle detection). Pin a peer-dependency range and test against latest Pi.

## Key protocol facts worth knowing (from the remote-pi investigation)

- Transport: JSON lines over WebSocket; relay pings ~25s; client watchdog ~70s idle;
  reconnect backoff `[1,2,5,10,30]s` then capped at 30s.
- Bridge auth: Ed25519 challenge-response (`hello{pubkey,room}` → `challenge{nonce}` →
  `auth{sig}`); client auth: user/password login → bearer token bound to the platform
  device id (Android: ANDROID_ID). No QR pairing — decided by owner.
- Client auth is **user/password login + platform device-id binding** (owner decision —
  NO QR pairing anywhere in this project; ignore any QR/pairing-URI design in the
  remote-pi report). Bridge↔relay keeps Ed25519 challenge-response (machine identity).
- Turn correlation: client assigns each message an `id`; every streamed event carries
  `in_reply_to` = that id. No other turn identifier needed.
- Mid-turn prompts: `sendUserMessage(content, {deliverAs:"steer"})` — the SDK requires
  `deliverAs` when a turn is already running; a separate app-owned queue drains at
  `agent_end` when idle.
- Reconnect recovery: bridge keeps an in-memory message buffer (fed by `message_end`)
  and replays `session_history` as full substitution — client replaces its local cache.
- Internal/preview messages injected into the session must be filtered from `context`
  events and compaction so they never leak to the LLM.
- Images: multimodal content array `[{type:"image",data,mimeType},{type:"text",text}]`;
  wire form `{data:base64, mime}`; validate strictly (size cap, mime whitelist).
- Proven message vocabulary (~35 types in remote-pi) is catalogued in the report §5 —
  start from it, trimmed.

## Prior art & licensing

- **remote-pi** (github.com/jacobaraujo7/remote_pi): the `pi-extension` part is **MIT**
  — extension-level code may be adapted **with attribution**. Its `relay/` (Rust) and
  `app/` (Flutter) have **no license files** (repo-wide decision pending) — do NOT copy
  code from those directories into this repo. Protocol *ideas* are fine; their code is off-limits.
- PiRC / Pi-Remote / pi-telegram: studied for feature scope only. No code reuse.

## Repo conventions

- Default branch: **`master`**.
- **Language policy: Rust for everything possible.** Relay, CLI tools, shared protocol
  types, and the Leptos web client are Rust. The bridge is TS by hard constraint (Pi
  extension loader is Node/jiti) — keep it minimal: pairing/config handoff and the event
  mirror, nothing else. Android framework choice pending research (plan §5).
- License: **MIT** (decided by owner).
- **Versioning: Semantic Versioning (semver).** `MAJOR.MINOR.PATCH`, tagged as `vX.Y.Z`
  (annotated tag on `master`, pushed with the release commit). Bump in lockstep:
  workspace `Cargo.toml` (`version.workspace = true` crates follow), `Cargo.lock`,
  `bridge/package.json` + `package-lock.json`. Wire-protocol changes follow semver:
  additive frames = MINOR, breaking = MAJOR. 1.0.0 is the first tagged release
  (working v1: relay + bridge + CLI + PWA, E2EE, multi-room).
  **Never bump versions by hand:** use `./scripts/release.sh X.Y.Z`, which
  verifies, tags `vX.Y.Z`, and rolls master to the next dev version
  (minor +1 by default, `--next` to override, `--dry-run` to preview).
  **Every change must be recorded in `CHANGELOG.md`** (Keep a Changelog
  format): add an entry under the current dev version's `## [Unreleased]`
  header as you go — the version header always sits above all of its
  changes. `release.sh` handles the release-time bookkeeping: it renames
  `[Unreleased]` to the released version (with date) and opens a fresh dev
  section, so never hand-edit version headers.
- Rust: edition 2024, `cargo fmt` + `cargo clippy -D warnings` clean before commit.
  (Phase 0 — `cargo init`, CI, license file — not yet done; if starting it, follow
  IMPLEMENTATION_PLAN.md §3 Phase 0.)
- Commits: conventional style (`feat:`, `fix:`, `docs:`, `chore:`), scoped when useful
  (`relay:`, `bridge:`).
- Git identity: global config is `KevinGuancheDarias <kevin@kevinguanchedarias.com>`
  (owner decision, 2026-12-08 — history was rewritten from the GitHub noreply email).
  Don't set per-repo identity overrides.
- Keep artifacts grouped: bridge work in `bridge/`, relay in its crate dir, docs in
  `docs/` (ADRs live there per the plan).

## Verification policy (owner decision, 2026-12-11)

**E2E-test every change before claiming it is fixed/implemented.** Unit tests,
typechecks, and builds are necessary but NOT sufficient: the `/reload` button
shipped passing 52/52 unit tests and then failed on the first real click
("unknown command"). Before saying a change works, exercise it through the real
path end-to-end (for the bridge: a live Pi session loading the extension; for
the PWA: the built app in a browser; for the relay: a real WS connection), or
state plainly that it is untested and say what is missing. "Tests green" is
never a substitute for "I ran it".

## Environment notes

- Dev machine: Linux server (`KGDL-SERVER02`), cargo at `/mnt/development/cargo/bin`,
  gh CLI authenticated as `KevinGuancheDarias`.
- The user already self-hosts a remote-pi relay at `http://192.168.74.1:3074` (legacy;
  unrelated to this project's relay, but explains why self-hosting matters to him).
- Pi itself is installed as release 1.8.x under `~/.pi/agent/install/releases/`; its docs
  (`docs/extensions.md`, `docs/sdk.md`) are the ground truth for bridge API questions —
  there is also an `introspect` agent type available for Pi SDK lookups.
