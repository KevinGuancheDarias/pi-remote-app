//! The Leptos (CSR, WASM) UI: login, chat, controls, WebSocket driver loop
//! with reconnect backoff, E2EE effects, localStorage credentials, and
//! in-page notifications when the tab is hidden.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use gloo_timers::callback::Timeout;
use leptos::prelude::*;
// Typed HTML element markers for `NodeRef<_>` (the underlying widget type
// is web_sys::HtmlInputElement / HtmlTextAreaElement).
use leptos::tachys::html::element::{Input, Textarea};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{HtmlInputElement, Notification, NotificationOptions, WebSocket};

use pitether_protocol::messages::{Action, WireImage};

use crate::state::{AuthInfo, ConnStatus, DiffKind, Driver, Effect, backoff_delay};

const READY_STATE_OPEN: u16 = 1;

// ---- globals ----

/// The single app-wide driver. Created lazily on first use, deliberately
/// OUTSIDE any reactive owner: `ArenaItem` only registers the node with the
/// current owner, and an unregistered node is never disposed. (Pinning it to
/// a kept-alive owner instead still got torn down when leptos cleaned up
/// sibling roots during session churn — an immortal global is the robust
/// shape here.) `RwSignal` is Copy, so the OnceLock handle is cheap.
fn driver() -> RwSignal<Driver> {
    static DRIVER: OnceLock<RwSignal<Driver>> = OnceLock::new();
    *DRIVER.get_or_init(|| RwSignal::new(Driver::default()))
}

/// Shared app state: the live socket plus a one-shot frame to send right
/// after it opens (the `login` frame on first sign-in). Single-socket app,
/// so a thread-local beats threading `Rc<Ui>` through every closure.
struct Ui {
    ws: RefCell<Option<WebSocket>>,
    pending: RefCell<Option<String>>,
    auth: RefCell<Option<AuthInfo>>,
}

impl Ui {
    fn new() -> Self {
        Self {
            ws: RefCell::new(None),
            pending: RefCell::new(None),
            auth: RefCell::new(None),
        }
    }
}

thread_local! {
    static UI: Ui = Ui::new();
}

/// Mutate the driver, returning the closure's result.
fn driver_mut<R>(f: impl FnOnce(&mut Driver) -> R) -> R {
    let mut out: Option<R> = None;
    // Writes stay TRACKED even from event handlers/timers: that is what
    // notifies the view closures. Only reads outside a tracking context use
    // the untracked variants below.
    driver().update(|d| out = Some(f(d)));
    out.expect("driver update ran synchronously")
}

/// Entry point (called from main on wasm32).
pub fn run() {
    console_error_panic_hook::set_once();
    // Touch the driver BEFORE mounting: no reactive owner is current here,
    // so the signal's arena node registers with nobody and is never
    // disposed. If the first access happened inside a component, the node
    // would be owned (and disposed) by that component.
    let _ = driver();
    leptos::mount::mount_to_body(App);
}

// ---- localStorage helpers ----

fn window() -> web_sys::Window {
    web_sys::window().expect("no window")
}

fn local_storage() -> web_sys::Storage {
    window()
        .local_storage()
        .expect("localStorage unavailable")
        .expect("storage blocked")
}

const LS_DEVICE: &str = "pitether.device_id";
const LS_TOKEN: &str = "pitether.token";
const LS_USER: &str = "pitether.user";
const LS_RELAY: &str = "pitether.relay";
const LS_ROOM: &str = "pitether.room";

fn device_id() -> String {
    let mut id = local_storage().get_item(LS_DEVICE).unwrap_or(None);
    if id.is_none() {
        let fresh = uuid::Uuid::new_v4().simple().to_string();
        let _ = local_storage().set_item(LS_DEVICE, &fresh);
        id = Some(fresh);
    }
    id.unwrap_or_default()
}

fn saved_auth() -> Option<AuthInfo> {
    let token = local_storage().get_item(LS_TOKEN).ok()??;
    let user = local_storage()
        .get_item(LS_USER)
        .ok()
        .flatten()
        .unwrap_or_else(|| "owner".to_string());
    Some(AuthInfo {
        token,
        user,
        device_id: device_id(),
        room: "default".to_string(),
    })
}

fn clear_saved_auth() {
    let ls = local_storage();
    let _ = ls.remove_item(LS_TOKEN);
    let _ = ls.remove_item(LS_USER);
}

/// Resolve the relay WS URL: `?relay=` query param wins, then the saved
/// value, then a same-host :3075 default (protocol-matched).
fn relay_url() -> String {
    let loc = window().location();
    if let Ok(search) = loc.search() {
        let search = search.trim_start_matches('?');
        for pair in search.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && key == "relay"
            {
                let url = normalize_ws(&value);
                let _ = local_storage().set_item(LS_RELAY, &url);
                return url;
            }
        }
    }
    if let Ok(Some(saved)) = local_storage().get_item(LS_RELAY)
        && !saved.is_empty()
    {
        return normalize_ws(&saved);
    }
    let proto = if loc.protocol().map(|p| p == "https:").unwrap_or(false) {
        "wss"
    } else {
        "ws"
    };
    format!(
        "{proto}://{}:3075/ws",
        loc.hostname().unwrap_or_else(|_| "localhost".into())
    )
}

/// Preferred room: `?room=` URL param wins (and is remembered), then the
/// saved value. `None` lets the state machine auto-join the sole bridged
/// room when the initial `default` room is empty.
fn preferred_room() -> Option<String> {
    let loc = window().location();
    if let Ok(search) = loc.search() {
        let search = search.trim_start_matches('?');
        for pair in search.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && key == "room"
                && !value.is_empty()
            {
                let room = percent_decode(value);
                let _ = local_storage().set_item(LS_ROOM, &room);
                return Some(room);
            }
        }
    }
    local_storage()
        .get_item(LS_ROOM)
        .ok()
        .flatten()
        .filter(|r| !r.is_empty())
}

/// Minimal percent-decoding for query values (no deps).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn normalize_ws(url: &str) -> String {
    let url = percent_decode(url.trim());
    let url = url.trim();
    if url.starts_with("ws://") || url.starts_with("wss://") {
        url.to_string()
    } else if url.starts_with("http://") {
        url.replacen("http://", "ws://", 1)
    } else if url.starts_with("https://") {
        url.replacen("https://", "wss://", 1)
    } else {
        format!("ws://{url}")
    }
}

// ---- notifications ----

fn maybe_notify(aborted: bool) {
    let doc = window().document().expect("no document");
    if !doc.hidden() {
        return; // tab visible: nothing to do
    }
    if Notification::permission() == web_sys::NotificationPermission::Denied {
        return;
    }
    let opts = NotificationOptions::new();
    opts.set_body(if aborted {
        "Run aborted."
    } else {
        "Pi finished responding."
    });
    let _ = Notification::new_with_options("PiTether", &opts);
}

fn request_notification_permission() {
    // Fire-and-forget; the browser prompts once.
    let _ = Notification::request_permission();
}

/// Browser notification for an extension UI notice — only when the tab is
/// hidden (visible tabs get the in-page toast instead).
fn maybe_notify_notice(message: &str) {
    let doc = window().document().expect("no document");
    if !doc.hidden() {
        return;
    }
    if Notification::permission() == web_sys::NotificationPermission::Denied {
        return;
    }
    let opts = NotificationOptions::new();
    opts.set_body(message);
    let _ = Notification::new_with_options("PiTether", &opts);
}

// ---- connection driver ----

fn connect() {
    // Close any previous socket first.
    UI.with(|ui| {
        if let Some(old) = ui.ws.borrow_mut().take() {
            let _ = old.close();
        }
    });
    driver().update(|d| {
        d.on_new_socket();
        d.session.status = ConnStatus::Connecting;
    });

    let url = relay_url();
    let ws = match WebSocket::new(&url) {
        Ok(ws) => ws,
        Err(err) => {
            web_sys::console::error_1(&format!("ws connect failed: {err:?}").into());
            schedule_reconnect();
            return;
        }
    };

    // onopen: send the pending login frame, or resume with the saved token.
    let onopen: Closure<dyn FnMut(web_sys::Event)> =
        Closure::wrap(Box::new(move |_ev: web_sys::Event| {
            let frame = UI.with(|ui| {
                ui.pending.borrow_mut().take().or_else(|| {
                    let auth = ui.auth.borrow();
                    auth.as_ref().and_then(|a| {
                        driver().with_untracked(|d| d.resume_frame(&a.token, &a.device_id).ok())
                    })
                })
            });
            if let Some(frame) = frame {
                send_on_socket(frame);
            }
        }));
    let onopen_js: js_sys::Function = onopen.into_js_value().dyn_into().unwrap();
    ws.set_onopen(Some(&onopen_js));

    // onmessage: feed the state machine, apply effects.
    let onmessage: Closure<dyn FnMut(web_sys::MessageEvent)> =
        Closure::wrap(Box::new(move |ev: web_sys::MessageEvent| {
            let Some(text) = ev.data().as_string() else {
                return;
            };
            let effects = driver_mut(|d| d.handle_text(&text));
            apply_effects(effects);
        }));
    let onmessage_js: js_sys::Function = onmessage.into_js_value().dyn_into().unwrap();
    ws.set_onmessage(Some(&onmessage_js));

    // onclose: mark disconnected, schedule reconnect if we have credentials.
    let onclose: Closure<dyn FnMut(web_sys::CloseEvent)> =
        Closure::wrap(Box::new(move |_ev: web_sys::CloseEvent| {
            UI.with(|ui| ui.ws.borrow_mut().take());
            driver().update(|d| d.on_disconnected());
            let has_auth = UI.with(|ui| ui.auth.borrow().is_some());
            if has_auth {
                schedule_reconnect();
            }
        }));
    let onclose_js: js_sys::Function = onclose.into_js_value().dyn_into().unwrap();
    ws.set_onclose(Some(&onclose_js));

    UI.with(|ui| *ui.ws.borrow_mut() = Some(ws));
}

fn schedule_reconnect() {
    let attempts = driver().with_untracked(|d| d.attempts);
    let delay = backoff_delay(attempts);
    web_sys::console::log_1(
        &format!("reconnecting in {}s (attempt {attempts})", delay.as_secs()).into(),
    );
    gloo_timers::callback::Timeout::new(delay.as_millis() as u32, connect).forget();
}

fn apply_effects(effects: Vec<Effect>) {
    for effect in effects {
        match effect {
            Effect::SendFrame(frame) => send_on_socket(frame),
            Effect::PersistAuth(auth) => {
                let ls = local_storage();
                let _ = ls.set_item(LS_TOKEN, &auth.token);
                let _ = ls.set_item(LS_USER, &auth.user);
                UI.with(|ui| *ui.auth.borrow_mut() = Some(auth));
                driver().update(|d| d.on_connected());
                request_notification_permission();
            }
            Effect::ClearAuth => {
                clear_saved_auth();
                UI.with(|ui| *ui.auth.borrow_mut() = None);
            }
            Effect::NotifyDone { aborted } => maybe_notify(aborted),
            Effect::ShowNotice { message, .. } => maybe_notify_notice(&message),
            Effect::RequestModels => {
                if let Some(frame) =
                    driver_mut(|d| d.send_action(Action::ListModels).ok().flatten())
                {
                    send_on_socket(frame);
                }
            }
            Effect::RequestCommands => {
                if let Some(frame) =
                    driver_mut(|d| d.send_action(Action::ListCommands).ok().flatten())
                {
                    send_on_socket(frame);
                }
            }
        }
    }
}

/// Dispatch composer text through the right path: a leading `/` is a
/// slash command (bridge `run_command` → Pi's command path, never plain
/// text to the LLM); anything else is a normal user message.
fn dispatch_composer_text(text: &str) {
    let frame = if text.starts_with('/') {
        driver_mut(|d| d.send_run_command(text).ok().flatten())
    } else {
        driver_mut(|d| d.send_user_message(text, Vec::new()).ok().flatten())
    };
    if let Some(frame) = frame {
        send_on_socket(frame);
    }
}

fn send_on_socket(frame: String) {
    UI.with(|ui| {
        if let Some(ws) = ui.ws.borrow().as_ref()
            && ws.ready_state() == READY_STATE_OPEN
        {
            let _ = ws.send_with_str(&frame);
        }
    });
}

/// The one join path, shared by the room picker and the closed-sessions
/// modal: remember the choice (LS + preferred_room pin) and send
/// `join_room` over the live socket.
fn join_room(room: &str) {
    let _ = local_storage().set_item(LS_ROOM, room);
    driver().update(|d| d.session.preferred_room = Some(room.to_string()));
    if let Some(frame) = driver_mut(|d| d.join_room_frame(room).ok()) {
        send_on_socket(frame);
    }
}

// ---- components ----

#[component]
fn App() -> impl IntoView {
    // `?room=` / saved room: joined as soon as the relay's listing arrives.
    driver().update(|d| d.session.preferred_room = preferred_room());
    // Resume with a saved token, if present. Seed BOTH the app-level auth
    // (used by onopen/reconnect) and the driver's session.auth (the
    // `logged_in` UI gate) — seeding only the former made a page reload
    // show the login form even though the socket authenticated.
    if let Some(mut auth) = saved_auth() {
        if let Some(room) = preferred_room() {
            auth.room = room;
        }
        UI.with(|ui| *ui.auth.borrow_mut() = Some(auth.clone()));
        driver().update(|d| d.resume_with(auth));
        connect();
    }

    // Gate the login/chat branch on a memoized bool: reading the whole
    // Driver signal here would re-evaluate (and fully REMOUNT ChatView) on
    // every state change — chunks, busy flags, anything — which is both a
    // focus-killer and, once a history replay lands, an update storm.
    let logged_in = Memo::new(move |_| driver().with(|d| d.session.auth.is_some()));
    view! {
        <div class="app">
            <StatusBar />
            <NoticeToast />
            {move || {
                if logged_in.get() {
                    view! { <ChatView /> }.into_any()
                } else {
                    view! { <LoginView /> }.into_any()
                }
            }}
            <ErrorBar />
        </div>
    }
}

#[component]
fn StatusBar() -> impl IntoView {
    view! {
        <header class="statusbar">
            <span class="brand">"PiTether"</span>
            <StatusDot />
            <RoomPicker />
            <ClosedRoomsButton />
            <SealedBadge />
        </header>
    }
}

/// Room switcher: one Pi instance per room. Shows ONLY the live sessions
/// (plus the current room even when its bridge is gone, labelled
/// "(offline)"), most recently connected first; closed sessions live
/// behind the `○ N` button (see `ClosedRoomsButton`). `●` marks rooms
/// with a live bridge. Switching clears the local transcript and re-runs
/// the E2EE key exchange — the new bridge replays its history
/// (`session_history`).
#[component]
fn RoomPicker() -> impl IntoView {
    view! {
        {move || {
            let (rooms, current) = driver().with(|d| {
                (
                    d.session.rooms.clone(),
                    d.session.auth.as_ref().map(|a| a.room.clone()),
                )
            });
            if rooms.len() <= 1 && current.is_none() {
                return ().into_any();
            }
            let (picker, _) = crate::state::split_rooms(&rooms, current.as_deref());
            view! {
                <select
                    class="room-picker"
                    title="Room — one Pi instance per room"
                    on:change=move |ev| {
                        let room = event_target_value(&ev);
                        if room.is_empty() || Some(&room) == current.as_ref() {
                            return;
                        }
                        join_room(&room);
                    }
                >
                    {picker
                        .into_iter()
                        .map(|r| {
                            let selected = current.as_deref() == Some(r.name.as_str());
                            let value = r.name.clone();
                            let label = if r.has_bridge {
                                format!("● {}", r.name)
                            } else {
                                format!("{} (offline)", r.name)
                            };
                            view! { <option value=value selected=selected>{label}</option> }
                        })
                        .collect_view()}
                </select>
            }
            .into_any()
        }}
    }
}

/// Closed-sessions access point for the status bar: a small `○ N` button
/// (N = number of offline rooms) that opens a modal listing them, most
/// recently disconnected first. Hidden entirely when nothing is closed.
/// Both lists are reactive: when a closed session's bridge returns it
/// leaves the modal for the main picker on its own; when the modal is
/// open and the current room goes offline, it appears in the list.
#[component]
fn ClosedRoomsButton() -> impl IntoView {
    let open = RwSignal::new(false);

    // Esc closes the modal (the command modal gets this for free from its
    // focused input; this one has none).
    let _esc = leptos::leptos_dom::helpers::window_event_listener(
        leptos::ev::keydown,
        move |ev: web_sys::KeyboardEvent| {
            if open.get_untracked() && ev.key() == "Escape" {
                open.set(false);
            }
        },
    );

    view! {
        {move || {
            let (rooms, current) = driver().with(|d| {
                (
                    d.session.rooms.clone(),
                    d.session.auth.as_ref().map(|a| a.room.clone()),
                )
            });
            let (_, closed) = crate::state::split_rooms(&rooms, current.as_deref());
            if closed.is_empty() {
                return ().into_any();
            }
            let label = format!("○ {}", closed.len());
            view! {
                <>
                    <button
                        type="button"
                        class="closed-rooms-btn"
                        title="Closed sessions (no live bridge) — most recent first"
                        on:click=move |_| open.set(true)
                    >
                        {label}
                    </button>
                    <ClosedRoomsModal open=open />
                </>
            }
            .into_any()
        }}
    }
}

/// Modal listing the closed (offline) sessions; clicking an entry joins it
/// through the same path as the room picker, then closes.
#[component]
fn ClosedRoomsModal(open: RwSignal<bool>) -> impl IntoView {
    view! {
        {move || {
            if !open.get() {
                return ().into_any();
            }
            let (rooms, current) = driver().with(|d| {
                (
                    d.session.rooms.clone(),
                    d.session.auth.as_ref().map(|a| a.room.clone()),
                )
            });
            let (_, closed) = crate::state::split_rooms(&rooms, current.as_deref());
            view! {
                <div class="modal-overlay">
                    <div class="modal" role="dialog" aria-label="Closed sessions">
                        <div class="modal-title">"Closed sessions — most recent first"</div>
                        <div class="cmd-list">
                            {if closed.is_empty() {
                                Some(view! { <div class="cmd-empty">"no closed sessions"</div> })
                            } else {
                                None
                            }}
                            {closed
                                .into_iter()
                                .map(|r| {
                                    let name = r.name.clone();
                                    let join_name = name.clone();
                                    view! {
                                        <button
                                            type="button"
                                            class="cmd-row room-row"
                                            on:click=move |_| {
                                                join_room(&join_name);
                                                open.set(false);
                                            }
                                        >
                                            <span class="cmd-name">{format!("○ {name}")}</span>
                                        </button>
                                    }
                                })
                                .collect_view()}
                        </div>
                        <div class="modal-actions">
                            <button
                                type="button"
                                on:click=move |_| open.set(false)
                            >
                                "Cancel"
                            </button>
                        </div>
                    </div>
                </div>
            }
            .into_any()
        }}
    }
}

#[component]
fn StatusDot() -> impl IntoView {
    view! {
        {move || {
            let status = driver().with(|d| d.session.status);
            let (cls, label) = match status {
                ConnStatus::Connected => ("dot ok", "connected"),
                ConnStatus::Connecting => ("dot wait", "connecting…"),
                ConnStatus::Disconnected => ("dot down", "offline"),
            };
            let klass = cls.to_string();
            view! { <span class=klass>{label}</span> }
        }}
    }
}

#[component]
fn SealedBadge() -> impl IntoView {
    view! {
        {move || {
            let sealed = driver().with(|d| d.session.sealed);
            if sealed {
                view! { <span class="badge sealed" title="Payloads are end-to-end encrypted">"E2EE"</span> }
            } else {
                view! { <span class="badge" title="Plaintext payloads (bridge offered no X25519 key)">"v1"</span> }
            }
        }}
    }
}

#[component]
fn ErrorBar() -> impl IntoView {
    view! {
        {move || {
            let err = driver().with(|d| d.session.last_error.clone());
            match err {
                Some(msg) => view! {
                    <div
                        class="errorbar"
                        on:click=move |_| driver().update(|d| d.session.last_error = None)
                    >
                        {msg} " ✕"
                    </div>
                }
                    .into_any(),
                None => ().into_any(),
            }
        }}
    }
}

/// Ephemeral toast for extension UI notices (`ui_notice` frames): rendered
/// right below the status bar, styled per level, auto-dismissed after a
/// few seconds and on click. A fresh notice restarts the timer.
#[component]
fn NoticeToast() -> impl IntoView {
    // Pending auto-dismiss timer; replaced whenever a new notice lands.
    let timer: Rc<RefCell<Option<Timeout>>> = Rc::new(RefCell::new(None));

    leptos::prelude::Effect::new(move |prev: Option<String>| {
        let current = driver().with(|d| {
            d.session
                .notice
                .as_ref()
                .map(|n| n.message.clone())
                .unwrap_or_default()
        });
        // Only (re)arm the timer when the toast actually changed — an
        // unrelated signal update must not restart the dismiss countdown.
        if !current.is_empty() && prev.as_deref() != Some(current.as_str()) {
            if let Some(t) = timer.borrow_mut().take() {
                t.cancel();
            }
            let timer_for_closure = Rc::clone(&timer);
            let expected = current.clone();
            let handle = Timeout::new(DISMISS_MS, move || {
                timer_for_closure.borrow_mut().take();
                // Guard: only dismiss the notice this timer was armed for,
                // so a click-dismissed then re-arranged toast isn't clobbered.
                driver().update(|d| {
                    if d.session
                        .notice
                        .as_ref()
                        .is_some_and(|n| n.message == expected)
                    {
                        d.session.notice = None;
                    }
                });
            });
            *timer.borrow_mut() = Some(handle);
        }
        current
    });

    view! {
        {move || {
            let notice = driver().with(|d| d.session.notice.clone());
            match notice {
                Some(n) => view! {
                    <div
                        class=format!("toast {}", n.level)
                        title="Dismiss"
                        on:click=move |_| driver().update(|d| d.session.notice = None)
                    >
                        {n.message}
                    </div>
                }
                    .into_any(),
                None => ().into_any(),
            }
        }}
    }
}

const DISMISS_MS: u32 = 6000;

#[component]
fn LoginView() -> impl IntoView {
    let user = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let relay = RwSignal::new(relay_url());

    let on_submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let u = user.get();
        let p = password.get();
        if u.is_empty() || p.is_empty() {
            return;
        }
        let url = normalize_ws(&relay.get());
        let _ = local_storage().set_item(LS_RELAY, &url);
        driver().update(|d| d.session.preferred_room = preferred_room());
        let frame = driver_mut(|d| d.login_frame(&u, &p, &device_id()).ok()).unwrap_or_default();
        UI.with(|ui| *ui.pending.borrow_mut() = Some(frame));
        connect();
    };

    view! {
        <main class="login">
            <h2>"Sign in"</h2>
            <form on:submit=on_submit>
                <label>"User"
                    <input
                        prop:value=move || user.get()
                        on:input=move |ev| user.set(event_target_value(&ev))
                    />
                </label>
                <label>"Password"
                    <input
                        type="password"
                        prop:value=move || password.get()
                        on:input=move |ev| password.set(event_target_value(&ev))
                    />
                </label>
                <label>"Relay URL"
                    <input
                        prop:value=move || relay.get()
                        on:input=move |ev| relay.set(event_target_value(&ev))
                    />
                </label>
                <button type="submit">"Login"</button>
            </form>
            <p class="hint">
                "The browser keeps its token in localStorage and binds it to a generated device id — no keystore on the web."
            </p>
        </main>
    }
}

/// Value of an `input`/`textarea`/`select` event target.
fn event_target_value(ev: &web_sys::Event) -> String {
    use wasm_bindgen::JsCast;
    let Some(target) = ev.target() else {
        return String::new();
    };
    if let Some(i) = target.dyn_ref::<HtmlInputElement>() {
        return i.value();
    }
    if let Some(t) = target.dyn_ref::<web_sys::HtmlTextAreaElement>() {
        return t.value();
    }
    if let Some(s) = target.dyn_ref::<web_sys::HtmlSelectElement>() {
        return s.value();
    }
    String::new()
}

#[component]
fn ChatView() -> impl IntoView {
    let input = RwSignal::new(String::new());
    // Pending image attachments: (name, mime, base64).
    let attachments: RwSignal<Vec<(String, String, String)>> = RwSignal::new(Vec::new());
    let modal_open = RwSignal::new(false);
    let textarea_ref: NodeRef<Textarea> = NodeRef::new();

    let on_send = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let text = input.get().trim().to_string();
        let images: Vec<WireImage> = attachments
            .get()
            .into_iter()
            .map(|(_, mime, data)| WireImage { data, mime })
            .collect();
        if text.is_empty() && images.is_empty() {
            return;
        }
        if text.starts_with('/') {
            // Slash command: dispatch via the bridge's run_command path.
            // Attachments have no meaning on a command line — say so
            // instead of silently dropping them (or leaking the text).
            if !images.is_empty() {
                driver().update(|d| {
                    d.session.last_error =
                        Some("slash commands cannot carry attachments".to_string())
                });
                return;
            }
            dispatch_composer_text(&text);
        } else if let Some(frame) =
            driver_mut(|d| d.send_user_message(&text, images.clone()).ok().flatten())
        {
            send_on_socket(frame);
        }
        input.set(String::new());
        attachments.set(Vec::new());
    };

    let on_keydown = move |ev: web_sys::KeyboardEvent| {
        if ev.key() == "Enter" && !ev.shift_key() {
            ev.prevent_default();
            let text = input.get().trim().to_string();
            if text.is_empty() {
                return;
            }
            dispatch_composer_text(&text);
            input.set(String::new());
            attachments.set(Vec::new());
        }
    };

    view! {
        <main class="chat">
            <Controls />
            <TurnList />
            <BusyBar />
            <form class="composer" on:submit=on_send>
                <AttachRow attachments=attachments.clone() />
                <textarea
                    node_ref=textarea_ref
                    rows=2
                    placeholder="Message Pi… (Enter to send, Shift+Enter for newline)"
                    prop:value=move || input.get()
                    on:input=move |ev| input.set(event_target_value(&ev))
                    on:keydown=on_keydown
                />
                <div class="composer-row">
                    <button
                        type="button"
                        class="slash"
                        title="Slash commands"
                        on:click=move |_| modal_open.set(true)
                    >
                        "/"
                    </button>
                    <button type="submit">"Send"</button>
                </div>
            </form>
            <CommandModal
                open=modal_open
                input=input
                textarea_ref=textarea_ref
            />
        </main>
    }
}

/// Slash-command picker: a small modal with an autocompleting input.
/// Selecting a command inserts it into the main composer (so args can be
/// appended and sent — composer sends starting with `/` go through the
/// bridge's run_command path); the Run button dispatches the whole line
/// immediately. The command list is re-requested on every open (commands
/// change with session/skills).
#[component]
fn CommandModal(
    open: RwSignal<bool>,
    input: RwSignal<String>,
    textarea_ref: NodeRef<Textarea>,
) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let selected = RwSignal::new(0usize);
    let query_ref: NodeRef<Input> = NodeRef::new();

    // On open: refresh the list, reset the query, focus the input.
    leptos::prelude::Effect::new(move |prev: Option<bool>| {
        let now = open.get();
        if now && prev != Some(true) {
            if let Some(frame) = driver_mut(|d| d.send_action(Action::ListCommands).ok().flatten())
            {
                send_on_socket(frame);
            }
            query.set(String::new());
            selected.set(0);
        }
        if now && let Some(el) = query_ref.get() {
            let _ = el.focus();
        }
        now
    });

    let close = move || open.set(false);

    let on_input = move |ev: web_sys::Event| {
        query.set(event_target_value(&ev));
        selected.set(0);
    };

    let on_keydown = move |ev: web_sys::KeyboardEvent| {
        match ev.key().as_str() {
            "Escape" => {
                ev.prevent_default();
                close();
            }
            "ArrowDown" | "ArrowUp" => {
                ev.prevent_default();
                let n = driver().with(|d| {
                    crate::state::filter_commands(&d.session.commands, &query.get()).len()
                });
                if n == 0 {
                    return;
                }
                if ev.key() == "ArrowDown" {
                    selected.update(|i| *i = (*i + 1).min(n - 1));
                } else {
                    selected.update(|i| *i = i.saturating_sub(1));
                }
            }
            "Enter" => {
                ev.prevent_default();
                let cmds = driver()
                    .with(|d| crate::state::filter_commands(&d.session.commands, &query.get()));
                if let Some(cmd) = cmds.get(selected.get()) {
                    // Insert into the composer; the user appends args.
                    input.set(format!("/{} ", cmd.name));
                    close();
                    if let Some(el) = textarea_ref.get() {
                        let _ = el.focus();
                    }
                } else {
                    let text = query.get().trim().to_string();
                    let name = text
                        .trim_start_matches('/')
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    let exact = !name.is_empty()
                        && driver().with(|d| d.session.commands.iter().any(|c| c.name == name));
                    if exact {
                        // Complete command line: run it right away.
                        if let Some(frame) =
                            driver_mut(|d| d.send_run_command(&text).ok().flatten())
                        {
                            send_on_socket(frame);
                        }
                        close();
                    }
                }
            }
            _ => {}
        }
    };

    let on_run = move |_| {
        let text = query.get().trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some(frame) = driver_mut(|d| d.send_run_command(&text).ok().flatten()) {
            send_on_socket(frame);
        }
        close();
    };

    view! {
        {move || {
            if !open.get() {
                return ().into_any();
            }
            let cmds = driver().with(|d| {
                crate::state::filter_commands(&d.session.commands, &query.get())
            });
            let sel = selected.get().min(cmds.len().saturating_sub(1));
            // Run affordance: enabled when the first token names a known
            // command exactly (args may follow).
            let first = query
                .get()
                .trim()
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string();
            let runnable = !first.is_empty()
                && driver().with(|d| d.session.commands.iter().any(|c| c.name == first));
            view! {
                <div class="modal-overlay">
                    <div class="modal" role="dialog" aria-label="Slash commands">
                        <input
                            node_ref=query_ref
                            type="text"
                            placeholder="/command name…"
                            prop:value=move || query.get()
                            on:input=on_input
                            on:keydown=on_keydown
                        />
                        <div class="cmd-list">
                            {if cmds.is_empty() {
                                Some(view! { <div class="cmd-empty">"no matching commands"</div> })
                            } else {
                                None
                            }}
                            {cmds
                                .into_iter()
                                .enumerate()
                                .map(|(i, c)| {
                                    let cls = if i == sel { "cmd-row sel" } else { "cmd-row" };
                                    let name = c.name.clone();
                                    let insert = move |input: RwSignal<String>,
                                                      textarea_ref: NodeRef<Textarea>,
                                                      open: RwSignal<bool>,
                                                      name: String| {
                                        input.set(format!("/{name} "));
                                        open.set(false);
                                        if let Some(el) = textarea_ref.get() {
                                            let _ = el.focus();
                                        }
                                    };
                                    let input2 = input;
                                    let textarea_ref2 = textarea_ref;
                                    view! {
                                        <div
                                            class=cls
                                            on:click=move |_| {
                                                insert(input2, textarea_ref2, open, name.clone());
                                            }
                                        >
                                            <span class="cmd-name">{format!("/{name}")}</span>
                                            {c.description.clone().map(|desc| view! {
                                                <span class="cmd-desc">{desc}</span>
                                            })}
                                            <span class="cmd-source">{c.source.clone()}</span>
                                        </div>
                                    }
                                })
                                .collect_view()}
                        </div>
                        <div class="modal-actions">
                            <button
                                type="button"
                                class="run"
                                disabled=!runnable
                                on:click=on_run
                            >
                                "Run"
                            </button>
                            <button type="button" on:click=move |_| close()>
                                "Cancel"
                            </button>
                        </div>
                    </div>
                </div>
            }
            .into_any()
        }}
    }
}

#[component]
fn AttachRow(attachments: RwSignal<Vec<(String, String, String)>>) -> impl IntoView {
    let on_files = move |ev: web_sys::Event| {
        let Some(files) = ev
            .target()
            .and_then(|t| t.dyn_into::<HtmlInputElement>().ok())
            .and_then(|i| i.files())
        else {
            return;
        };
        let batch = Rc::new(RefCell::new(attachments.get()));
        for idx in 0..files.length() {
            let Some(file) = files.item(idx) else {
                continue;
            };
            let mime = file.type_();
            let file_name = file.name();
            let Ok(reader) = web_sys::FileReader::new() else {
                continue;
            };
            let batch2 = batch.clone();
            let reader2 = reader.clone();
            let cb: Closure<dyn FnMut(web_sys::ProgressEvent)> =
                Closure::wrap(Box::new(move |_ev: web_sys::ProgressEvent| {
                    let result = reader2.result().ok().and_then(|r| r.as_string());
                    let Some(data_url) = result else { return };
                    let Some(comma) = data_url.find(',') else {
                        return;
                    };
                    let data = data_url[comma + 1..].to_string();
                    match crate::state::validate_attachment(&mime, &data) {
                        Ok(()) => {
                            batch2
                                .borrow_mut()
                                .push((file_name.clone(), mime.clone(), data));
                            attachments.set(batch2.borrow().clone());
                        }
                        Err(e) => driver().update(|d| d.session.last_error = Some(e)),
                    }
                }));
            let cb_js: js_sys::Function = cb.into_js_value().dyn_into().unwrap();
            let _ = reader.set_onload(Some(&cb_js));
            let _ = reader.read_as_data_url(&file);
        }
    };

    view! {
        <div class="attach-row">
            <label class="attach-btn" title="Attach image">
                "📎"
                <input type="file" accept="image/*" style="display:none" on:change=on_files />
            </label>
            {move || {
                attachments
                    .get()
                    .into_iter()
                    .enumerate()
                    .map(|(i, (name, mime, data))| {
                        view! {
                            <span class="chip">
                                <img src=format!("data:{mime};base64,{data}") alt=name.clone() />
                                {name}
                                <button
                                    type="button"
                                    on:click={
                                        let attachments = attachments;
                                        move |_| {
                                            let mut next = attachments.get();
                                            if i < next.len() {
                                                next.remove(i);
                                                attachments.set(next);
                                            }
                                        }
                                    }
                                >
                                    "✕"
                                </button>
                            </span>
                        }
                    })
                    .collect_view()
            }}
        </div>
    }
}

const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

#[component]
fn Controls() -> impl IntoView {
    let on_model = move |ev: web_sys::Event| {
        let value = event_target_value(&ev);
        let Some((provider, model_id)) = value.split_once('/') else {
            return;
        };
        let action = Action::ModelSet {
            provider: provider.to_string(),
            model_id: model_id.to_string(),
        };
        if let Some(frame) = driver_mut(|d| d.send_action(action).ok().flatten()) {
            send_on_socket(frame);
        }
    };
    let on_thinking = move |ev: web_sys::Event| {
        let level = event_target_value(&ev);
        let action = Action::ThinkingSet { level };
        if let Some(frame) = driver_mut(|d| d.send_action(action).ok().flatten()) {
            send_on_socket(frame);
        }
    };
    let do_action = move |action: Action| {
        if let Some(frame) = driver_mut(|d| d.send_action(action).ok().flatten()) {
            send_on_socket(frame);
        }
    };

    let compact = do_action.clone();
    let new_session = do_action.clone();

    view! {
        <div class="controls">
            <select on:change=on_model title="Model">
                <option value="">"model…"</option>
                {move || {
                    let (models, current) = driver().with(|d| {
                        (d.session.models.clone(), d.session.current_model.clone())
                    });
                    models
                        .iter()
                        .map(|m| {
                            let value = format!("{}/{}", m.provider, m.id);
                            let selected = current.as_deref() == Some(value.as_str());
                            view! { <option value=value selected=selected>{m.name.clone()}</option> }
                        })
                        .collect_view()
                }}
            </select>
            <select on:change=on_thinking title="Thinking level">
                {move || {
                    let cur = driver().with(|d| d.session.thinking_level.clone());
                    THINKING_LEVELS
                        .iter()
                        .map(|lvl| {
                            let selected = cur.as_deref() == Some(*lvl);
                            let lvl_str = lvl.to_string();
                            view! { <option value=lvl_str.clone() selected=selected>{lvl_str.clone()}</option> }
                        })
                        .collect_view()
                }}
            </select>
            <button
                type="button"
                title="Compact session context"
                on:click=move |_| compact(Action::Compact)
            >
                "Compact"
            </button>
            <button
                type="button"
                title="Start a new session"
                on:click=move |_| new_session(Action::New)
            >
                "New"
            </button>
            <CancelBtn />
        </div>
    }
}

#[component]
fn CancelBtn() -> impl IntoView {
    view! {
        {move || {
            let busy = driver().with(|d| d.session.busy);
            if busy {
                view! {
                    <button
                        type="button"
                        class="cancel"
                        on:click=move |_| {
                            if let Some(frame) = driver_mut(|d| d.send_cancel().ok().flatten()) {
                                send_on_socket(frame);
                            }
                        }
                    >
                        "Cancel"
                    </button>
                }
                    .into_any()
            } else {
                ().into_any()
            }
        }}
    }
}

#[component]
fn BusyBar() -> impl IntoView {
    view! {
        {move || {
            let (busy, queued) = driver().with(|d| (d.session.busy, d.session.queued));
            if busy || queued > 0 {
                view! {
                    <div class="busybar">
                        {if busy { Some(view! { <span class="spinner" /> "Pi is working…" }) } else { None}}
                        {if queued > 0 { Some(view! { <span>{format!(" {queued} queued")}</span> }) } else { None}}
                    </div>
                }
                    .into_any()
            } else {
                ().into_any()
            }
        }}
    }
}

#[component]
fn TurnList() -> impl IntoView {
    // Auto-scroll to the bottom whenever content grows.
    leptos::prelude::Effect::new(move |prev: Option<usize>| {
        let n = driver().with(|d| {
            d.session.turns.len()
                + d.session
                    .turns
                    .iter()
                    .map(|t| t.assistant.len())
                    .sum::<usize>()
        });
        if prev.is_some() {
            scroll_to_bottom();
        }
        n
    });

    view! {
        <div class="turns">
            // Keyed on the turn id so a TurnCard instance (and its local
            // thinking-block expansion signal) survives streaming updates;
            // the card re-reads its turn reactively from the driver.
            <For
                each=move || driver().with(|d| d.session.turns.clone())
                key=|turn: &crate::state::Turn| turn.id.clone()
                children=|turn: crate::state::Turn| {
                    let turn_id = turn.id;
                    view! { <TurnCard turn_id=turn_id /> }
                }
            />
        </div>
    }
}

fn scroll_to_bottom() {
    if let Some(doc) = window().document()
        && let Some(body) = doc.body()
    {
        let _ = body.scroll_into_view();
    }
}

#[component]
fn TurnCard(turn_id: String) -> impl IntoView {
    // Per-view expansion state for this turn's thinking block: initialized
    // ONCE from the bridge's thinking_config default (the owner's Pi
    // hideThinkingBlock), never persisted — clicking toggles either way.
    let default_expanded = driver().with_untracked(|d| d.session.thinking_default_expanded);
    let (thinking_open, set_thinking_open) = signal(default_expanded);
    let toggle_thinking = move |_| set_thinking_open.update(|v| *v = !*v);

    view! {
        <section class="turn">
            {move || {
                // Reactive read: the card re-renders as its turn updates,
                // while the component instance (and `thinking_open`) stays
                // alive because TurnList keys its For on the turn id.
                let Some(turn) = driver()
                    .with(|d| d.session.turns.iter().find(|t| t.id == turn_id).cloned())
                else {
                    return ().into_any();
                };
                let user = turn.user_text.clone();
                let n_images = turn.images.len();
                let assistant = turn.assistant.clone();
                let tool_calls = turn.tool_calls.clone();
                let aborted = turn.aborted;
                let thinking = turn.thinking.clone();
                let markdown = move || crate::state::render_markdown(&assistant);
                view! {
                    <>
                    <div class="msg user">
                        <p>{user}</p>
                        {if n_images > 0 { Some(view! { <p class="hint">{format!("{} image(s)", n_images)}</p> }) } else { None}}
                    </div>
                    {(!thinking.is_empty()).then(|| view! {
                        <div class="thinking">
                            <div class="thinking-header" on:click=toggle_thinking>
                                {if thinking_open.get() { "▾ Thinking..." } else { "▸ Thinking..." }}
                            </div>
                            {thinking_open.get().then(|| view! {
                                <div class="thinking-body" on:click=toggle_thinking>{thinking.clone()}</div>
                            })}
                        </div>
                    })}
                    {tool_calls
                        .into_iter()
                        .map(|tc| view! { <ToolCallCard tc=tc /> })
                        .collect_view()}
                    <div class="msg assistant">
                        <div inner_html=markdown />
                        {if aborted { Some(view! { <p class="hint">"(aborted)"</p> }) } else { None}}
                    </div>
                    </>
                }
                .into_any()
            }}
        </section>
    }
}

#[component]
fn ToolCallCard(tc: crate::state::ToolCall) -> impl IntoView {
    let args_text = crate::state::format_args(&tc.args);
    let diffs: Vec<(DiffKind, String)> = crate::state::diff_pairs_from_args(&tc.tool, &tc.args)
        .into_iter()
        .flat_map(|(old, new)| {
            crate::state::render_diff(&old, &new)
                .into_iter()
                .map(|l| (l.kind, l.text))
                .collect::<Vec<_>>()
        })
        .collect();
    let status = if tc.error.is_some() {
        "error"
    } else if tc.is_complete() {
        "done"
    } else {
        "running"
    };
    let status_class = format!("tool-status {status}");
    let result = tc.result.clone();
    let error = tc.error.clone();
    let tool = tc.tool.clone();

    view! {
        <details class="tool">
            <summary>
                <span class=status_class>{status}</span>
                {tool}
            </summary>
            <pre class="args">{args_text}</pre>
            <pre class="diff">
                {diffs
                    .into_iter()
                    .map(|(kind, text)| {
                        let cls = match kind {
                            DiffKind::Added => "add",
                            DiffKind::Removed => "del",
                            DiffKind::Context => "ctx",
                        };
                        view! { <span class=cls>{format!("{text}\n")}</span> }
                    })
                    .collect_view()}
            </pre>
            {result.map(|r| view! { <pre class="result">{r}</pre> })}
            {error.map(|e| view! { <pre class="result error">{e}</pre> })}
        </details>
    }
}
