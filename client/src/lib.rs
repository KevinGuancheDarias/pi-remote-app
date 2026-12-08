//! PiTether web client.
//!
//! `state` is the pure, I/O-free state machine (unit-testable on native);
//! `app` is the Leptos/WASM UI that drives it from WebSocket callbacks.

pub mod state;

#[cfg(target_arch = "wasm32")]
pub mod app;

pub use state::{ConnStatus, DiffKind, DiffLine, Driver, Effect, Session, ToolCall, Turn};
