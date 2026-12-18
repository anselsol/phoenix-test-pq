#!/bin/sh
# Build the WASM signer into web/public/pkg (committed, so Vercel needs no Rust).
# Uses rustup's toolchain: Homebrew rust has no wasm32 target.
set -e
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --target wasm32-unknown-unknown
wasm-bindgen --target web --no-typescript --out-dir ../public/pkg target/wasm32-unknown-unknown/release/pq_wasm.wasm
ls -la ../public/pkg
