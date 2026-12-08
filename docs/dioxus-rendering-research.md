# How Dioxus renders on Android (v0.7.x, inspected Nov 2026)

Sources inspected: dioxuslabs/dioxus `main` @ `db54dff` (Dec 2026) and crates.io metadata for 0.5.6–0.7.10; 0.7 official docs; release notes; GitHub issues/discussions. Latest stable: **0.7.10** (Jul 2026); 0.8.0-alpha.4 is in flight.

## Verdict

**Dioxus mobile on Android is neither Flutter-style nor native-Widgets-style — it is a WebView.** The default (and only practical) renderer draws your UI with **Android System WebView (Chromium)** — the same engine as Tauri Mobile and Capacitor. Rust runs 100% of the UI logic (components, virtual-DOM diffing), but the final pixels are HTML/CSS rendered by WebView, not native Views, not Compose, and not a custom Skia canvas. The "full Rust, no HTML" feeling is true at the *source* level (you write RSX, never HTML), but underneath it is genuinely HTML.

An experimental second renderer, **"native"** (`dioxus-native`, new in 0.7.0), *is* Flutter-style: it draws HTML/CSS itself via GPU (winit window + blitz, Servo's engine, + anyrender backends: vello GPU default, skia optional). But it is **not production-ready on Android** (see §4) and it still doesn't use native widgets — it would be "Flutter with CSS semantics."

## 1. Rendering trace (default `--renderer webview`, what Android/iOS map to)

`dx` maps the `dioxus/mobile` feature to the **Webview** renderer ([platform.rs](https://github.com/DioxusLabs/dioxus/blob/main/packages/dx/src/platform.rs): `Renderer::Webview => "mobile"` feature on Android/iOS). Pipeline:

1. Rust RSX → VirtualDom (`dioxus-vdom`), diffs computed **in Rust** via `dioxus-interpreter-js` (`MutationState`).
2. DOM mutations are serialized and streamed over a **local WebSocket** (batched with `sledgehammer`) into the WebView — [packages/desktop/src/edits.rs](https://github.com/DioxusLabs/dioxus/blob/main/packages/desktop/src/edits.rs).
3. A small JS interpreter inside the WebView applies mutations to a real DOM; Chromium paints it.
4. The WebView is hosted by **wry** (`dioxus-desktop` is literally described as "WebView renderer for Dioxus"; [Cargo.toml](https://github.com/DioxusLabs/dioxus/blob/main/packages/desktop/Cargo.toml)).

Note: `dioxus-mobile` (the old crate) was always just a JNI shim over `dioxus-desktop` — its 0.5.6/0.6.2 deps are `dioxus-desktop` + `jni`, no skia/softbuffer. It was removed in stable 0.7. No `skrifa`/`skia-safe`/`softbuffer` anywhere in the default path.

The experimental native path ([packages/native](https://github.com/DioxusLabs/dioxus/tree/main/packages/native)): `blitz-dom`/`blitz-paint` + `anyrender_vello_gpu`/`anyrender_skia` + winit; `android-activity` dep exists but Android is broken/experimental (below).

## 2. What `dx bundle --platform android` generates

A full Gradle project from templates in [packages/dx/assets/android/](https://github.com/DioxusLabs/dioxus/tree/main/packages/dx/assets/android). The Kotlin is trivial glue — `MainActivity.kt` is exactly:

```kotlin
class MainActivity : WryActivity()   // wry's Kotlin layer
```

plus a templated `AndroidManifest.xml` (permissions, deep links, optional foreground service) — no UI in Kotlin/XML. The Rust `.so` loads via `ANativeActivity_onCreate`; [packages/desktop/src/mobile.rs](https://github.com/DioxusLabs/dioxus/blob/main/packages/desktop/src/mobile.rs) exposes JNI trampolines (`Java_dev_dioxus_main_Rust_*`) that wry calls. **All UI decisions happen in Rust at runtime**; the boundary is: Kotlin = activity lifecycle + WebView hosting, Rust = vdom, WebView = painting.

## 3. Spectrum position

- **Flutter**: own renderer (Skia/Impeller) drawing pixels; engine bundled in APK; no platform widgets by default.
- **React Native / MAUI**: map to *native* Android Views/Compose (old architecture even shipped a JS bridge to real widgets).
- **Tauri Mobile / Capacitor / Dioxus mobile**: system WebView. Tauri uses a web (JS) frontend; Dioxus keeps the frontend logic in Rust and ships only a tiny DOM-applier JS. So Dioxus ≈ "Tauri where the UI is Rust." It sits with the WebView camp, but with less generated/boundary code than RN.

## 4. Practical consequences for pi-remote-app

| Concern | WebView renderer (0.7.x default) | Native renderer (experimental) |
|---|---|---|
| Text/fonts/ICU/complex scripts | Full Chromium: system fonts, ICU, shaping, RTL — excellent | blitz has `system-fonts`, `text-transform-icu`, `complex-scripts` features; younger |
| TalkBack | Inherits Chromium WebView a11y; works if you emit `role`/`aria-*`; no free native semantics | AccessKit planned/flagged (`accessibility` feature) |
| IME/keyboard | Real Chromium input handling — works well; known quirks: viewport shrinks when keyboard opens ([#3778](https://github.com/DioxusLabs/dioxus/discussions/3778)); open bug: `button onclick` doesn't fire on Android WebView ([#5786](https://github.com/DioxusLabs/dioxus/issues/5786), Aug 2026, still open) | Untested territory on Android |
| Long streaming chat scroll | Good: diffs in Rust, batched binary edits over WebSocket; WebView scrolls natively | vello GPU path promising, immature |
| App size | Small — **no bundled engine**, uses shared System WebView; APK ≈ Rust lib + assets (vs Flutter bundling Skia/Impeller) | Larger (winit+vello/blitz) |
| Maturity 2026 | 0.7.10 stable, hot-reload via Subsecond Rust hot-patching; Tauri-proven model. Caveat: ancient devices (Android 7 / Chromium 52 WebView) can't run the interpreter ([#5712](https://github.com/DioxusLabs/dioxus/discussions/5712)) | `dx serve --android --renderer native` fails to build (android-activity duplicate-link error, [#5712](https://github.com/DioxusLabs/dioxus/discussions/5712)); desktop-first |

**Tauri Mobile, for contrast**: identical rendering substrate — a Rust core plus an HTML/CSS/JS frontend inside Android System WebView via wry; Dioxus just removes the human-written HTML/JS layer by generating the DOM from Rust RSX.

**Bottom line for Kevin**: pick Dioxus if "never touch Kotlin/HTML, all UI in Rust" is the goal and WebView-grade rendering (Chromium quality, TalkBack-via-aria, small APK, but no native Material widgets, background-service/notifications need plugin work) is acceptable. It is *not* Flutter — and the Flutter-like renderer exists but isn't shippable on Android yet.
