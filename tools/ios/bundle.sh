#!/bin/sh
# Builds Rustudio for iOS as an unsigned sideloadable .ipa (or a Simulator .app).
#
#   tools/ios/bundle.sh              # aarch64-apple-ios -> target/ios/rustudio-<version>-ios.ipa
#   tools/ios/bundle.sh --sim        # aarch64-apple-ios-sim -> target/ios/Rustudio-sim.app
#
# Requires macOS with Xcode, rustup target aarch64-apple-ios (or -sim), and xcodegen.
set -eu

cd "$(dirname "$0")/../.."
ROOT=$(pwd)

SIM=0
for a in "$@"; do
    case "$a" in
        --sim) SIM=1 ;;
        *) echo "unknown option: $a" >&2; exit 2 ;;
    esac
done

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
CORE_VERSION="${VERSION%%[-+]*}"
BUILD_NUM="${IOS_BUILD_NUMBER:-1}"
BUNDLE_ID="${IOS_BUNDLE_ID:-io.github.rippelz.rustudio}"

export IPHONEOS_DEPLOYMENT_TARGET=15.0

if [ "$SIM" = 1 ]; then
    TARGET="aarch64-apple-ios-sim"
    SDK="iphonesimulator"
    ARCH="arm64"
else
    TARGET="aarch64-apple-ios"
    SDK="iphoneos"
    ARCH="arm64"
fi

rustup target add "$TARGET" >/dev/null 2>&1 || true

# Build the Rust static library for iOS.
cargo build -p rustudio-ios --release --locked --target "$TARGET"

OUT="$ROOT/target/ios"
STAGE="$OUT/stage"
rm -rf "$STAGE"
mkdir -p "$STAGE/lib" "$STAGE/resources" "$STAGE/Assets.xcassets/AppIcon.appiconset"

cp "$ROOT/target/$TARGET/release/librustudio_ios.a" "$STAGE/lib/librustudio_ios.a"
cp -R "$ROOT/tools/ios/Sources" "$STAGE/Sources"
cp "$ROOT/tools/ios/Info.plist" "$STAGE/Info.plist"
cp "$ROOT/tools/ios/LaunchScreen.storyboard" "$STAGE/LaunchScreen.storyboard"
cp "$ROOT/tools/ios/project.yml" "$STAGE/project.yml"

# Bundled runtime resources (found by rustudio_core::paths::resource next to the executable).
cp "$ROOT/api-dump.json" "$STAGE/resources/api-dump.json"
if [ -d "$ROOT/plugins" ]; then
    cp -R "$ROOT/plugins" "$STAGE/resources/plugins"
fi

# Generate iOS universal single-size AppIcon asset catalog from existing 1024px icon.
cp "$ROOT/assets/icons/rustudio-1024.png" "$STAGE/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png"
cat > "$STAGE/Assets.xcassets/Contents.json" << 'EOF'
{
  "info": { "author": "xcode", "version": 1 }
}
EOF
cat > "$STAGE/Assets.xcassets/AppIcon.appiconset/Contents.json" << 'EOF'
{
  "images": [
    {
      "filename": "AppIcon-1024.png",
      "idiom": "universal",
      "platform": "ios",
      "size": "1024x1024"
    }
  ],
  "info": { "author": "xcode", "version": 1 }
}
EOF

(cd "$STAGE" && xcodegen generate --spec project.yml)

DERIVED="$OUT/derived"
rm -rf "$DERIVED"

xcodebuild \
    -project "$STAGE/Rustudio.xcodeproj" \
    -scheme Rustudio \
    -configuration Release \
    -sdk "$SDK" \
    -arch "$ARCH" \
    -derivedDataPath "$DERIVED" \
    MARKETING_VERSION="$CORE_VERSION" \
    CURRENT_PROJECT_VERSION="$BUILD_NUM" \
    PRODUCT_BUNDLE_IDENTIFIER="$BUNDLE_ID" \
    CODE_SIGNING_ALLOWED=NO \
    CODE_SIGNING_REQUIRED=NO \
    CODE_SIGN_IDENTITY="" \
    build

BUILT_APP="$DERIVED/Build/Products/Release-$SDK/Rustudio.app"
test -d "$BUILT_APP"
# Guard against xcodegen/xcodebuild stripping our Info.plist or LaunchScreen.
plutil -p "$BUILT_APP/Info.plist" | grep -q "UILaunchStoryboardName"
plutil -p "$BUILT_APP/Info.plist" | grep -q "CADisableMinimumFrameDurationOnPhone"
test -d "$BUILT_APP/LaunchScreen.storyboardc"

if [ "$SIM" = 1 ]; then
    SIM_APP="$OUT/Rustudio-sim.app"
    rm -rf "$SIM_APP"
    cp -R "$BUILT_APP" "$SIM_APP"
    echo "$SIM_APP"
else
    PAYLOAD_DIR="$OUT/payload_root"
    rm -rf "$PAYLOAD_DIR"
    mkdir -p "$PAYLOAD_DIR/Payload"
    cp -R "$BUILT_APP" "$PAYLOAD_DIR/Payload/Rustudio.app"
    # Ad-hoc sign so the Mach-O carries an LC_CODE_SIGNATURE load command and
    # _CodeSignature/CodeResources; zsign-based on-device signers (KSign,
    # Feather, ESign) expect an existing signature slot when re-signing, while
    # SideStore, AltStore, Sideloadly, TrollStore, and LiveContainer all accept
    # and re-sign ad-hoc bundles cleanly.
    codesign --force --sign - "$PAYLOAD_DIR/Payload/Rustudio.app"
    codesign --verify --strict "$PAYLOAD_DIR/Payload/Rustudio.app"

    IPA="$OUT/rustudio-$VERSION-ios.ipa"
    rm -f "$IPA"
    (cd "$PAYLOAD_DIR" && zip -qry "$IPA" Payload)
    rm -rf "$PAYLOAD_DIR"
    echo "$IPA"
fi
