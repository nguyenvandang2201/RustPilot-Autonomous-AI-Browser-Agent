//! Entry point of the web UI (built by `trunk`).

#[cfg(target_arch = "wasm32")]
fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(rp_web::App);
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("rp-web runs in the browser: build it with `trunk build` in crates/rp-web.");
}
