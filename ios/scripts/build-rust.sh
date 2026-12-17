#!/usr/bin/env bash
# Builds the Rust side of the iPad app: rust/ as build/SwarmMobile.xcframework (device and
# Simulator) and its Swift bindings as build/SwarmMobile.swift. Run it before building the app in
# Xcode, and after changing rust/ or the crates it uses.
#
# Usage: scripts/build-rust.sh [--sim]    (--sim: the Simulator only, for a faster build)
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../rust"
OUT=../build
TARGETS=(aarch64-apple-ios-sim aarch64-apple-ios)
[ "${1:-}" = --sim ] && TARGETS=(aarch64-apple-ios-sim)
export IPHONEOS_DEPLOYMENT_TARGET=17.0

for target in "${TARGETS[@]}"; do
    rustup target add "$target" >/dev/null 2>&1
    cargo build -q --release --lib --target "$target"
done

rm -rf "$OUT/SwarmMobile.xcframework" "$OUT/bindings"
mkdir -p "$OUT/bindings/headers"
cargo run -q --features bindgen --bin uniffi-bindgen-swift -- \
    "target/${TARGETS[0]}/release/libswarm_mobile.a" "$OUT/bindings" --swift-sources --headers --modulemap \
    --module-name swarm_mobileFFI --modulemap-filename module.modulemap
mv "$OUT/bindings/"*.h "$OUT/bindings/module.modulemap" "$OUT/bindings/headers/"
mv "$OUT/bindings/swarm_mobile.swift" "$OUT/SwarmMobile.swift"

args=()
for target in "${TARGETS[@]}"; do
    args+=(-library "target/$target/release/libswarm_mobile.a" -headers "$OUT/bindings/headers")
done
xcodebuild -create-xcframework "${args[@]}" -output "$OUT/SwarmMobile.xcframework" >/dev/null
echo "built ios/build/SwarmMobile.xcframework"
