# Simulator

A page that sends transactions to the engine one at a time and shows the balances after each step. The engine is the same Rust code, compiled to WebAssembly. No server is behind it, and transactions never leave the page. Only the two fonts come from Google.

Run these from the repository root:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
cargo build -p simulator --release --target wasm32-unknown-unknown
wasm-bindgen --target web --no-typescript --out-dir web/pkg target/wasm32-unknown-unknown/release/simulator.wasm
python3 -m http.server --bind 127.0.0.1 --directory web 8000
```

Then open <http://localhost:8000>. A browser does not load WebAssembly from a plain file, so the last command serves the folder locally.
