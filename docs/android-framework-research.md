# Native Android apps in Rust — what people actually use (survey, Nov/Dec 2026)

> **Update (post-survey):** the owner dropped QR pairing — clients now log in with
> username/password + platform device-id binding (ANDROID_ID). That voids the
> barcode-scanner-plugin advantage in the Tauri ranking below; notifications and
> background-WS support remain the deciding factors.

Verified against the GitHub API (release dates + stars pulled Dec 2026), official docs, and 2025–2026 practitioner write-ups. Context: pi-remote-app — chat UI with streaming markdown, collapsible tool panels, image attach, QR pairing, persistent background WebSocket, notifications.

## Ecosystem snapshot (checked via GitHub API)

| Project | Latest release | Stars | Android status |
|---|---|---|---|
| Tauri | v2.13.0, 2026-11-28 | 113.6k | Mobile **stable** since Tauri 2.0 (Oct 2024); standard APK/AAB output for Play |
| Dioxus | v0.7.11 (2026-11-27); v0.8.0-alpha.4 | 40.1k | Native mobile renderer; `dx bundle --platform android` emits signed AAB |
| iced | 0.14.0, 2025-12-07 | 32.2k | **Officially unsupported on mobile** ([issue #302](https://github.com/iced-rs/iced/issues/302)); only community forks (`iced_android`) |
| Slint | v1.19.1, 2026-11-24 | 24.9k | Supported (embedded-toolkit positioning); iOS tech-preview added in [1.12](https://slint.dev/blog/slint-1.12-released), very active repo |
| `android-activity` (rust-mobile) | 0.6.x | 0.4k | Glue crate; low maintenance |

## Options, assessed for this app

### (a) Tauri Mobile v2 — web UI + Rust core
- **Maturity:** the winner on activity — 2.13.0 shipped Nov 28, 2026; mobile has been a stable, first-class target since 2.0. Emits real Play-Store artifacts via an Android Studio project under the hood.
- **Features map almost perfectly:** official [`@tauri-apps/plugin-notification`](https://v2.tauri.app/reference/javascript/notification/) (incl. scheduled notifications) and official [`plugin-barcode-scanner`](https://v2.tauri.app/plugin/barcode-scanner/) (Android/iOS, QR included). Background WebSocket requires a foreground service / WorkManager pattern — documented but DIY ([example](https://thomas.pedot.cc/articles/tauri-android-workmanager-background-tasks)).
- **Real-world evidence:** Erik Horton shipped [4 personal Tauri mobile apps in 2025](https://blog.erikhorton.com/2025/10/05/4-mobile-apps-with-tauri-a-retrospective.html) — one in daily family use (blood-pressure tracker); verdict "will definitely use Tauri for future projects." Gripes: Rust compile times, UI testing, a few missing plugin APIs.
- **Catch for you:** the UI is HTML/JS — your Leptos WASM client is *not* directly reusable as the mainstream path (you'd rewrite the chat UI in TS, or run the Leptos WASM app inside the WebView, which works but is off the beaten path).

### (b) Dioxus mobile (0.7.x) — pure-Rust fullstack
- **Maturity:** v0.7 is stable (0.7.11 Nov 2026), 0.8 in alpha. Mobile fixes landed through 0.7.x patches (Android `OPENSSLDIR`, Xcode builds).
- **Play Store readiness:** real — `dx` produces signed AABs; **Zwipe**, a full-stack Dioxus app, [is live on both Play Store and App Store](https://github.com/scadoshi/zwipe).
- **Catch:** the React-like renderer on mobile is the least mature target; notifications/camera/foreground services need custom plugin work (no equivalent of Tauri's plugin workspace). React-like model ≠ Leptos, so no code reuse for you either.

### (c) Kotlin/Compose shell + Rust core (cargo-ndk, `android-activity`, UniFFI)
- The "boring" production answer for perf-critical cores (e.g. [Greptime's Rust-on-Android write-up](https://greptime.com/blogs/2025-04-14-rust-in-android-edge-based-practice); [mobile-architecture pattern posts](https://ferdinandofurci.dev/blog/rust_mobile/)). Best notification/background/camera story of all — it's just Android. But it defeats the goal: you write the whole UI in Kotlin.
- Pure-`android-activity`+Rust-UI apps (e.g. [Local Desktop, Jul 2025](https://localdesktop.github.io/blog/2025/07/02/we-built-an-android-app-with-rust-and-we-are-glad-that-we-decided-to/)) work but the author flags showstoppers for chat: **onscreen keyboard doesn't work**, no notification plumbing — fine for a Linux-desktop emulator, wrong shape for a messaging app.

### (d) iced — not viable on Android
Officially desktop-only per maintainers; anything mobile is a community fork. 0.14 (Dec 2025) didn't change this. Skip.

### (e) Slint — viable but self-supply
Active (1.19.x, Nov 2026), Android-supported, small binary — great for embedded/control-panel UIs, and it's the strongest "pure Rust native UI" candidate after Dioxus for *simple* apps. But chat streaming + markdown + camera + notifications all mean wiring Android APIs yourself through Rust; no plugin ecosystem. Also, Slint UI ≠ Leptos, so no reuse.

## Comparison for THIS app

| Need | Tauri 2 | Dioxus 0.7 | Slint 1.19 | Kotlin+Rust core | iced |
|---|---|---|---|---|---|
| Streaming chat + markdown UI | ✅ WebView, trivial | ✅ | ⚠️ build it | ✅ (Compose) | ❌ no Android |
| QR scanning | ✅ official plugin | ⚠️ custom | ❌ DIY | ✅ ML Kit | — |
| Notifications | ✅ official plugin | ⚠️ custom | ❌ DIY | ✅ | — |
| Background WebSocket | ⚠️ foreground-service recipe | ⚠️ DIY | ⚠️ DIY | ✅ WorkManager | — |
| Reuse Leptos web client | ⚠️ only via WebView hack | ❌ | ❌ | ❌ | — |
| Play Store path | ✅ | ✅ (proven: Zwipe) | ⚠️ | ✅ | — |

## Recommendation ranking (best → worst for pi-remote-app)

1. **Tauri Mobile v2** — only option where notifications + QR scanning are official plugins and a WebView renders streaming markdown for free; huge, very active ecosystem. Cost: rewrite the UI in JS/TS (or experiment with hosting the Leptos WASM build inside the WebView).
2. **Dioxus 0.7 mobile** — best pure-Rust choice with a real Play-Store-published app; expect to hand-roll notification/camera glue and accept a less-battle-tested renderer.
3. **Kotlin shell + Rust core** — technically the most robust for background WS/notifications, but it's a Kotlin UI project in disguise; wrong fit if the goal is "Rust dev, no Kotlin."
4. **Slint** — fine as a toolkit, but every platform feature you need is your job; better for embedded-style UIs than a chat client.
5. **`android-activity` + custom Rust UI** — keyboard/notification gaps make it wrong for a chat app (proven by Local Desktop's own caveats).
6. **iced** — not an option; mobile explicitly out of scope.

**Bottom line:** the pragmatic sweet spot is indeed **Tauri Mobile v2** — with the honest caveat that it does *not* reuse your Leptos frontend (Tauri's model is HTML/JS UI + Rust commands). If keeping 100% Rust is the hard requirement, **Dioxus mobile** is the credible 2026 answer, now with production precedent.

## Key sources
- Tauri 2.0 GA: https://v2.tauri.app/blog/tauri-20/ · CLI mobile: https://v2.tauri.app/reference/cli/
- Tauri 4-app retrospective (Oct 2025): https://blog.erikhorton.com/2025/10/05/4-mobile-apps-with-tauri-a-retrospective.html
- Barcode/QR plugin: https://v2.tauri.app/plugin/barcode-scanner/ · Notifications: https://v2.tauri.app/reference/javascript/notification/
- Tauri Android background tasks: https://thomas.pedot.cc/articles/tauri-android-workmanager-background-tasks
- Dioxus 0.7: https://dioxuslabs.com/blog/release-070/ · live app: https://github.com/scadoshi/zwipe · Android bundling: https://github.com/DioxusLabs/dioxus/pull/3608
- Slint 1.12 (iOS/WGPU): https://slint.dev/blog/slint-1.12-released
- iced mobile out-of-scope: https://github.com/iced-rs/iced/issues/302 · fork: https://github.com/Santuzius/iced_android
- Rust+NDK production post: https://greptime.com/blogs/2025-04-14-rust-in-android-edge-based-practice
- Pure-Rust NativeActivity app + caveats: https://localdesktop.github.io/blog/2025/07/02/we-built-an-android-app-with-rust-and-we-are-glad-that-we-decided-to/
- Release/star data: GitHub API, repos iced-rs/iced, slint-ui/slint, DioxusLabs/dioxus, tauri-apps/tauri, rust-mobile/android-activity (queried Dec 2026)