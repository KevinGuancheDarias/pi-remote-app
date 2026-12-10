# PiTether

Remote-control the [Pi coding agent](https://github.com/earendil-works/pi) from your
phone — a small, self-hosted stack you own. Pi keeps running on your machine exactly
as you use it today; PiTether mirrors the session to a relay you host and lets a
browser/PWA drive it.

> **Status: working v1.** Relay, CLI, bridge extension, and PWA client are
> implemented and covered by an automated test lab (see `test-lab/`). The Android
> app (Dioxus) is deliberately not built yet. Design history:
> [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md), [docs/adr/](docs/adr/).

## Quickstart

Prereqs: Rust (edition 2024), Node 22+, Pi 1.8+, and [trunk](https://trunkrs.dev/)
for the PWA build.

```bash
# 1. Build the stack
cargo build --release -p pitether-relay -p pir

# 2. One-time setup: creates the data dir, your user account (Argon2id),
#    the bridge machine identity (Ed25519 + X25519), and the bridge config.
./target/release/pir setup --install-bridge
#    -> relay users/bridge allowlist in ~/.local/share/pitether
#    -> bridge config + extension installed for Pi (~/.pi/agent/extensions/pitether)

# 3. Start the relay
./target/release/pir relay run

# 4. Build and serve the PWA (any static server works)
cd client && trunk build && cd ..
./test-lab/static-server.mjs   # serves client/dist on :8080

# 5. Start Pi normally (the bridge extension loads with it), then open
#    http://localhost:8080/?relay=ws://localhost:3075/ws and log in.
```

Device management: `pir devices list`, `pir devices revoke <device_id>`.

### Multiple Pi instances

One relay serves many Pi instances: each bridge owns one **room**, and rooms
are fully independent sessions (one bridge + N clients each — no cross-room
routing, no mesh). By default the bridge derives its room from the machine
and working directory (`hostname/project` sanitized), so a second Pi in a
different project directory needs **zero configuration** — it simply appears
as its own room in the PWA's room picker. Pin a room explicitly with
`pir setup --room <name>` (older configs with `"room": "default"` keep
working). The PWA auto-joins the sole bridged room when the default one is
empty, so the single-Pi quickstart above is unaffected.

## Architecture

| Piece | Tech | Role |
|---|---|---|
| **Bridge** (`bridge/`) | TypeScript (Pi extension) | Runs *inside* a live Pi session via Pi's extension API. Mirrors messages/tool activity to the relay; turns incoming prompts into agent turns (steer mid-turn, app-owned queue drained at `agent_settled`). TS by hard constraint: Pi loads extensions through jiti in Node. Zero runtime deps. |
| **Relay** (`relay/`) | Rust (axum/tokio) | Thin WebSocket router: Ed25519 challenge-response for the bridge, user/password login issuing device-bound tokens for clients, multi-room registry (each room: one bridge + N clients; clients move between rooms with `join_room`), login-only rate limiting, JSONL audit log. Routes the opaque `ct` payload verbatim — it never parses it. |
| **CLI** (`pir/`) | Rust | `pir setup` (account + identities + bridge install), `pir relay run`, `pir devices`. |
| **Protocol** (`protocol/`) | Rust | Shared wire types (control frames, routing envelope, message vocabulary) and crypto (Ed25519, Argon2id, X25519/HKDF/ChaCha20-Poly1305 sealed boxes). |
| **Client** (`client/`) | Leptos (Rust→WASM) PWA | Login, streaming markdown chat, collapsible tool calls with diff views, model/thinking pickers, compact/new/cancel, image attach, reconnect with `session_history` replay, in-page notifications. |
| **Test lab** (`test-lab/`) | Node + podman + Playwright | Dependency-free mock OpenAI-compatible LLM, a container image running the whole stack, and an automated E2E suite (login → stream → tool call → cancel → relay-kill/reconnect/history → two browsers). |

### Wire protocol (sketch)

JSON lines over one WebSocket. Control frames (`hello`/`challenge`/`auth` for the
bridge; `login`/`token`/`auth_token`/`client_key` for clients) plus a routing
envelope `{to, from, id, in_reply_to, ct}`. `ct` is **opaque**: plaintext JSON
(v1, for debugging) or a base64 sealed box (v2, E2EE). The relay treats it as a
blob, so sealing/unsealing is a drop-in layer.

### E2EE (v2)

The bridge holds a long-lived X25519 key; the relay vouches for it by delivering
it inside the `token`/`auth_ok` frames. Each client connection generates an
ephemeral X25519 keypair, brokers its public half through the relay
(`client_key`), and both sides derive a shared secret (HKDF-SHA256 +
ChaCha20-Poly1305, fresh salt per frame). The client shows a 🔒 badge once the
key exchange completes; without it (bridge offline at login, or debugging) the
session runs plaintext v1.

## Honest limits

- **Web token lives in `localStorage`**, bound to a generated device id UUID.
  The web has no keystore; treat the browser profile as the trust boundary.
  (`pir devices revoke` kills a leaked device.)
- **The relay sees metadata**: who is connected, when, room membership, frame
  sizes, and routing (`to`/`from`/`id`/`in_reply_to`). With v2 the *content* is
  sealed, but with v1 (or a bridge that offers no X25519 key) it is not.
- **Notifications are in-page only** (Notification API when the tab is hidden).
  No VAPID push — that needs an external push service; it is out of scope for a
  self-hosted single-user stack.
- **Single user, single relay, one bridge session per room.** No multi-tenancy,
  no agent mesh, no phone-side tool approval (approvals stay in Pi's own UI).
- **Tunnels are not implemented** — reach the relay with your own reverse proxy
  or wire guard; the relay speaks plain ws/wss on one port.

## Why not just use remote-pi?

[remote-pi](https://github.com/jacobaraujo7/remote_pi) pioneered this space, but its
extension layer has been frozen while Pi's API keeps moving, it pivoted to a different
product, and it ships no end-to-end encryption. We take the proven design ideas and
rebuild the pieces we need, owned and maintained here.

## Prior art & attribution

- **remote-pi** (`pi-extension` is MIT): source of the core architectural insight — drive
  Pi from *inside* an extension rather than reimplementing a session client. Protocol
  *ideas* (challenge-response auth, steer delivery, session history sync) are adapted;
  no unlicensed code from its `relay/` or `app/` directories is reused.
- **PiRC**, **Pi-Remote**, **pi-telegram**: studied for feature scope only. No code reuse.

## Development

```bash
cargo test --workspace          # protocol + relay + pir + client state machine
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cd bridge && npm test && npm run typecheck   # bridge unit tests + tsc
node --test test-lab/mock-llm/server.test.mjs # mock LLM
./test-lab/run.sh               # boot the full local lab (mock + relay + Pi + PWA)
cd test-lab/e2e && npm install && npx playwright install chromium \
  && WEB_PORT=8080 npx playwright test   # automated E2E against the lab
```

## License

MIT — see [LICENSE](LICENSE).