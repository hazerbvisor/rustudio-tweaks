#!/usr/bin/env bash
# Build an unsigned device IPA with x86sim's installed Darwin SDK.
set -euo pipefail
cd "$(dirname "$0")/../.."
dev="${X86SIM_DEV_HOME:-$HOME/.local/share/x86sim-dev}"
export PATH="$dev/bin:$PATH"
for tool in cargo python3 clang clang++ llvm-ar llvm-ranlib ld64.lld magick flock; do
    command -v "$tool" >/dev/null || { echo "Missing $tool. See tools/ios/README.md." >&2; exit 1; }
done
if [[ ! -x "$dev/bin/xcrun" || ! -x "$dev/swift/usr/bin/swiftc" ||
      ! -x "$dev/swift-frontend/usr/bin/swift-frontend" ]]; then
    echo "Install x86sim's Swift and Darwin SDK first. See tools/ios/README.md." >&2
    exit 1
fi
SDKROOT=$(xcrun --sdk iphoneos --show-sdk-path)
if [[ ! -f "$SDKROOT/usr/include/stdio.h" || ! -x "$SDKROOT/../../usr/bin/actool" ]]; then
    echo "Incomplete iPhoneOS SDK. See tools/ios/README.md." >&2
    exit 1
fi
export SDKROOT IPHONEOS_DEPLOYMENT_TARGET=15.0
export CARGO_TARGET_DIR="$PWD/target/ios-linux/cargo"
export CC_aarch64_apple_ios=clang CXX_aarch64_apple_ios=clang++
export AR_aarch64_apple_ios=llvm-ar RANLIB_aarch64_apple_ios=llvm-ranlib
mkdir -p target/ios-linux
exec 9>target/ios-linux/build.lock
flock 9
# Cargo tracks this value in build.rs even when Git packs the current branch.
RUSTUDIO_IOS_HEAD=$(git rev-parse --verify HEAD 2>/dev/null || echo archive)
export RUSTUDIO_IOS_HEAD
cargo build --release --locked -p rustudio-ios --target aarch64-apple-ios
python3 tools/ios/package-linux.py "$dev"
