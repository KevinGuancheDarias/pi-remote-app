//! PiTether web client entry point. The UI only exists on wasm32; the
//! native build is a no-op stub so `cargo test --workspace` can compile
//! the bin target without pulling in the browser stack.

fn main() {
    #[cfg(target_arch = "wasm32")]
    pitether_client::app::run();
    #[cfg(not(target_arch = "wasm32"))]
    {
        // The PWA runs in the browser only; native builds do nothing.
    }
}
