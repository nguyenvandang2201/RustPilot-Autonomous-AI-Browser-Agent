# rp-web

The web UI of `rustpilot serve`: Leptos (client-side rendering) compiled to WebAssembly.

## Build

```sh
rustup target add wasm32-unknown-unknown
cargo install trunk --locked        # or a prebuilt binary from github.com/trunk-rs/trunk
cd crates/rp-web
trunk build --release               # writes dist/
cd ../..
cargo run -p rustpilot -- serve     # serves crates/rp-web/dist on http://127.0.0.1:7878
```

`rustpilot serve` picks up `crates/rp-web/dist` by itself when run from the repository
root; elsewhere pass `--web-dir`.

## Develop

```sh
cargo run -p rustpilot -- serve --allow-origin http://127.0.0.1:8080
cd crates/rp-web && trunk serve     # http://127.0.0.1:8080, rebuilds on change
```

## Layout

- `src/view.rs`: formatting helpers, tested natively (`cargo test -p rp-web`).
- `src/api.rs`: REST calls; `src/socket.rs`: the WebSocket, reconnecting and resuming
  from the last event seen.
- `src/pages/`: Dashboard, New task, Task (live view and timeline), History.
- `src/components/`: live view, timeline, task rows.

Text from web pages is shown as text only: the UI never uses `inner_html`.
