#!/bin/bash
# Build "YTM Lite.app" for Apple Silicon. Run on a Mac with Rust installed (https://rustup.rs).
set -euo pipefail
cd "$(dirname "$0")"
rustup target add aarch64-apple-darwin
cargo test --release
cargo build --release --target aarch64-apple-darwin
OUT=dist-mac; APP="$OUT/YTM Lite.app"
rm -rf "$OUT"; mkdir -p "$APP/Contents/MacOS"
cp target/aarch64-apple-darwin/release/ytm-lite "$APP/Contents/MacOS/"
cp packaging/macos/Info.plist "$APP/Contents/"
codesign --force --deep -s - "$APP"          # ad-hoc signature (required to run on Apple Silicon)
cp setup-mac.sh README-mac.md "$OUT/"
(cd "$OUT" && zip -qry YTM-Lite-mac-arm64.zip "YTM Lite.app" setup-mac.sh README-mac.md)
echo "Built $OUT/YTM-Lite-mac-arm64.zip"
