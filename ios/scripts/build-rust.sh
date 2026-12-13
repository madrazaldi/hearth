#!/bin/sh
# Builds crates/hearth-ffi as a static library for iOS. Xcode runs this before
# compiling (RUST_TARGET and RUST_PROFILE come from Hearth.xcconfig); run by hand
# it builds for both devices and the simulator.
set -eu

cd "$(dirname "$0")/../.."
export PATH="$HOME/.cargo/bin:$PATH"

profile="${RUST_PROFILE:-debug}"
if [ "${CONFIGURATION:-Debug}" = "Release" ]; then
    profile=release
fi
flag=""
[ "$profile" = release ] && flag="--release"

# Xcode's environment aims the C toolchain at the app's SDK and architectures,
# which breaks the build scripts that compile C for Rust (SQLite, ring). Cargo
# picks the right SDK per target itself.
unset SDKROOT ARCHS PLATFORM_NAME LLVM_TARGET_TRIPLE_SUFFIX 2>/dev/null || true
export IPHONEOS_DEPLOYMENT_TARGET=18.0

targets="${RUST_TARGET:-aarch64-apple-ios aarch64-apple-ios-sim}"
for t in $targets; do
    rustup target add "$t" >/dev/null 2>&1 || true
    cargo build -p hearth-ffi --lib $flag --target "$t"
done
