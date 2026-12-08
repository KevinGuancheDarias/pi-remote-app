# pi-remote-app

Remote control for the [Pi coding agent](https://github.com/earendil-works/pi) from your
phone — a small, self-hosted stack you own.

> **Status: planning.** See [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md).

## What it is

Pi keeps running on your machine exactly as you use it today (terminal, tmux, wherever).
This project adds three pieces so you can follow and drive your sessions from a phone:

| Piece | Tech | Role |
|---|---|---|
| **Bridge** | TypeScript (Pi extension) | Runs *inside* a live Pi session. Mirrors output/tool activity to the relay; turns incoming phone prompts into agent turns via the Pi extension API. The only TS component — Pi extensions must be JS/TS (loaded by jiti in Node). |
| **Relay** | Rust (this repo) | Thin WebSocket router: authenticates the bridge and clients, routes messages, nothing more. Self-hosted; you control the trust boundary. |
| **CLI** | Rust (this repo) | Setup wizard, account management (user/password + Argon2id), relay control/tunnel, service install, device-token revoke — all user-facing tooling is Rust. The bridge stays a thin pipe into it. |
| **Client** | Web app: **Leptos** (Rust→WASM) | Chat UI with streaming output, tool-call visibility, and session actions (compact, new session, model/thinking switch). |
| **Android app** | **Dioxus 0.7** (Rust) | Native Android, UI 100% Rust (WebView-rendered — no HTML/JS/Kotlin to write). See `docs/dioxus-rendering-research.md`. |

## Why not just use remote-pi?

[remote-pi](https://github.com/jacobaraujo7/remote_pi) pioneered this space, but its
extension layer has been frozen since August 2026 while Pi's API keeps moving, the project
pivoted to a different product ("Cockpit"), and it ships no end-to-end encryption (the relay
sees plaintext) and no phone-side tool approval. We take the proven design ideas (see
*Prior art* below) and rebuild the pieces we need, owned and maintained here.

## Prior art & attribution

- **remote-pi** (`pi-extension` is MIT): source of the core architectural insight — drive Pi
  from *inside* an extension rather than reimplementing a session client. Protocol ideas
  (challenge-response auth, steer-delivery, session history sync) are adapted,
  not copied, except where MIT-licensed extension code is directly reused (then attributed).
- **PiRC**, **Pi-Remote**, **pi-telegram**: active alternatives studied during design;
  consulted for feature scope. No code reused.

## Scope

In: phone → Pi remote control, self-hosted relay, session actions, notifications.
Out (for now): agent mesh (multi-Pi messaging), daemon fleet / cron supervision,
multi-machine roaming beyond the relay.

**Language policy: Rust for everything possible.** Relay, CLI, protocol types, and
server-side tooling are Rust. The bridge is TypeScript by hard constraint (Pi's
extension loader is Node/jiti); keep it minimal and stateless where possible.
The web client's language (TS vs Rust→WASM) is an open decision, not a default.

## License

MIT (decide finally in phase 0 — see plan).
