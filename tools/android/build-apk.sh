#!/usr/bin/env bash
# Builds a signed Android APK for Rustudio using the Android SDK/NDK directly
# (no Gradle required).
#
#   tools/android/build-apk.sh                 # arm64-v8a release APK (real devices)
#   tools/android/build-apk.sh --arm32         # armeabi-v7a 32-bit ARM release APK
#   tools/android/build-apk.sh --x86_64        # x86_64 APK (local Android emulator)
#   tools/android/build-apk.sh --universal     # arm64-v8a + x86_64 APK
#   tools/android/build-apk.sh --profile agent # faster incremental build profile
#
# Output: target/android/rustudio-<version>-<abi>.apk
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT=$(pwd)

ABIS=("arm64-v8a")
OUT_SUFFIX="arm64-v8a"
PROFILE="release-android"
LOCKED="--locked"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --arm64)
            ABIS=("arm64-v8a")
            OUT_SUFFIX="arm64-v8a"
            ;;
        --arm32|--armeabi-v7a)
            ABIS=("armeabi-v7a")
            OUT_SUFFIX="armeabi-v7a"
            ;;
        --x86_64)
            ABIS=("x86_64")
            OUT_SUFFIX="x86_64"
            ;;
        --universal)
            ABIS=("arm64-v8a" "x86_64")
            OUT_SUFFIX="universal"
            ;;
        --profile)
            shift
            PROFILE="${1:?missing profile name}"
            ;;
        --unlocked)
            LOCKED=""
            ;;
        *)
            echo "unknown option: $1" >&2
            exit 2
            ;;
    esac
    shift
done

# Locate Android SDK / NDK / build-tools / platform.
SDK="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Android/Sdk}}"
if [ ! -d "$SDK" ]; then
    echo "Android SDK not found at $SDK (set ANDROID_SDK_ROOT or ANDROID_HOME)" >&2
    exit 1
fi

NDK="${ANDROID_NDK_HOME:-$(ls -1d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -n 1)}"
if [ -z "$NDK" ] || [ ! -d "$NDK" ]; then
    echo "Android NDK not found under $SDK/ndk" >&2
    exit 1
fi

BUILD_TOOLS=$(ls -1d "$SDK"/build-tools/* 2>/dev/null | sort -V | tail -n 1)
if [ -z "$BUILD_TOOLS" ] || [ ! -d "$BUILD_TOOLS" ]; then
    echo "Android build-tools not found under $SDK/build-tools" >&2
    exit 1
fi

PLATFORM_DIR=$(ls -1d "$SDK"/platforms/android-* 2>/dev/null | sort -V | tail -n 1)
ANDROID_JAR="$PLATFORM_DIR/android.jar"
if [ ! -f "$ANDROID_JAR" ]; then
    echo "android.jar not found under $SDK/platforms" >&2
    exit 1
fi

HOST_TAG="linux-x86_64"
if [ "$(uname -s)" = "Darwin" ]; then
    HOST_TAG="darwin-x86_64"
fi
TOOLCHAIN="$NDK/toolchains/llvm/prebuilt/$HOST_TAG/bin"
API_LEVEL=28

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
CORE_VERSION="${VERSION%%[-+]*}"
IFS='.' read -r V_MAJ V_MIN V_PAT <<< "${CORE_VERSION:-0.8.0}"
BUILD_NUM_FILE="$ROOT/tools/android/.build-number"
BUILD_NUM=1
if [ -f "$BUILD_NUM_FILE" ]; then
    BUILD_NUM=$(tr -dc '0-9' < "$BUILD_NUM_FILE")
    BUILD_NUM="${BUILD_NUM:-1}"
fi
VERSION_CODE="${ANDROID_VERSION_CODE:-$(( ${V_MAJ:-0} * 10000000 + ${V_MIN:-0} * 100000 + ${V_PAT:-0} * 1000 + ${BUILD_NUM:-1} ))}"
echo "==> Android version: $VERSION (versionCode=$VERSION_CODE, build=$BUILD_NUM)"

GIT_SHA=$(git rev-parse --short HEAD 2>/dev/null || echo "")
export RUSTUDIO_GIT_SHA="$GIT_SHA"

OUT="$ROOT/target/android"
STAGE="$OUT/stage-$OUT_SUFFIX"
rm -rf "$STAGE"
mkdir -p "$STAGE/res" "$STAGE/assets/resources" "$STAGE/classes" "$STAGE/dex" "$STAGE/apk/lib"

# 1. Build Rust shared libraries for each requested ABI.
for ABI in "${ABIS[@]}"; do
    case "$ABI" in
        arm64-v8a)
            RUST_TARGET="aarch64-linux-android"
            CLANG_PREFIX="aarch64-linux-android${API_LEVEL}"
            ENV_KEY="aarch64_linux_android"
            CARGO_LINKER_VAR="CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
            SYSROOT_TRIPLE="aarch64-linux-android"
            ;;
        armeabi-v7a)
            RUST_TARGET="armv7-linux-androideabi"
            CLANG_PREFIX="armv7a-linux-androideabi${API_LEVEL}"
            ENV_KEY="armv7_linux_androideabi"
            CARGO_LINKER_VAR="CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER"
            SYSROOT_TRIPLE="arm-linux-androideabi"
            ;;
        x86_64)
            RUST_TARGET="x86_64-linux-android"
            CLANG_PREFIX="x86_64-linux-android${API_LEVEL}"
            ENV_KEY="x86_64_linux_android"
            CARGO_LINKER_VAR="CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER"
            SYSROOT_TRIPLE="x86_64-linux-android"
            ;;
        *)
            echo "unsupported ABI: $ABI" >&2
            exit 2
            ;;
    esac

    rustup target add "$RUST_TARGET" >/dev/null 2>&1 || true

    echo "==> Building rustudio-android ($ABI / $RUST_TARGET, profile=$PROFILE)"
    CC_BIN="$TOOLCHAIN/${CLANG_PREFIX}-clang"
    CXX_BIN="$TOOLCHAIN/${CLANG_PREFIX}-clang++"
    AR_BIN="$TOOLCHAIN/llvm-ar"

    env \
        "CC_${ENV_KEY}=$CC_BIN" \
        "CXX_${ENV_KEY}=$CXX_BIN" \
        "AR_${ENV_KEY}=$AR_BIN" \
        "${CARGO_LINKER_VAR}=$CC_BIN" \
        cargo build -p rustudio-android --profile "$PROFILE" $LOCKED --target "$RUST_TARGET"

    SO_SRC="$ROOT/target/$RUST_TARGET/$PROFILE/librustudio_android.so"
    mkdir -p "$STAGE/apk/lib/$ABI"
    cp "$SO_SRC" "$STAGE/apk/lib/$ABI/librustudio_android.so"

    # Strip debug symbols on release builds to keep APK size reasonable.
    if [[ "$PROFILE" == release* ]] && [ -x "$TOOLCHAIN/llvm-strip" ]; then
        "$TOOLCHAIN/llvm-strip" --strip-unneeded "$STAGE/apk/lib/$ABI/librustudio_android.so"
    fi

    # Bundle libc++_shared.so if librustudio_android.so links against it.
    if "$TOOLCHAIN/llvm-readelf" -d "$STAGE/apk/lib/$ABI/librustudio_android.so" | grep -q "libc++_shared.so"; then
        CXX_SHARED="$NDK/toolchains/llvm/prebuilt/$HOST_TAG/sysroot/usr/lib/$SYSROOT_TRIPLE/libc++_shared.so"
        cp "$CXX_SHARED" "$STAGE/apk/lib/$ABI/libc++_shared.so"
    fi
done

# 2. Prepare AndroidManifest.xml with version placeholders filled.
sed \
    -e "s/@VERSION_CODE@/$VERSION_CODE/g" \
    -e "s/@VERSION_NAME@/$VERSION/g" \
    "$ROOT/tools/android/AndroidManifest.xml" > "$STAGE/AndroidManifest.xml"

# 3. Stage launcher icons from existing assets/icons/.
mkdir -p \
    "$STAGE/res/mipmap-mdpi" \
    "$STAGE/res/mipmap-hdpi" \
    "$STAGE/res/mipmap-xhdpi" \
    "$STAGE/res/mipmap-xxhdpi" \
    "$STAGE/res/mipmap-xxxhdpi"
cp "$ROOT/assets/icons/rustudio-48.png"  "$STAGE/res/mipmap-mdpi/ic_launcher.png"
cp "$ROOT/assets/icons/rustudio-64.png"  "$STAGE/res/mipmap-hdpi/ic_launcher.png"
cp "$ROOT/assets/icons/rustudio-128.png" "$STAGE/res/mipmap-xhdpi/ic_launcher.png"
cp "$ROOT/assets/icons/rustudio-128.png" "$STAGE/res/mipmap-xxhdpi/ic_launcher.png"
cp "$ROOT/assets/icons/rustudio-256.png" "$STAGE/res/mipmap-xxxhdpi/ic_launcher.png"

# 4. Stage bundled runtime resources (extracted on launch by RustudioActivity).
cp "$ROOT/api-dump.json" "$STAGE/assets/resources/api-dump.json"
if [ -d "$ROOT/plugins" ]; then
    cp -R "$ROOT/plugins" "$STAGE/assets/resources/plugins"
fi

# 5. Compile Java sources -> DEX.
echo "==> Compiling Android Java sources -> classes.dex"
javac \
    --release 11 \
    -classpath "$ANDROID_JAR" \
    -d "$STAGE/classes" \
    "$ROOT"/tools/android/java/io/github/rippelz/rustudio/*.java

"$BUILD_TOOLS/d8" \
    --min-api "$API_LEVEL" \
    --lib "$ANDROID_JAR" \
    --output "$STAGE/dex" \
    $(find "$STAGE/classes" -name '*.class')

# 6. Compile & link resources + assets into base APK with aapt2.
echo "==> Packaging APK with aapt2"
"$BUILD_TOOLS/aapt2" compile --dir "$STAGE/res" -o "$STAGE/res.zip"
"$BUILD_TOOLS/aapt2" link \
    -o "$STAGE/unaligned.apk" \
    -I "$ANDROID_JAR" \
    --manifest "$STAGE/AndroidManifest.xml" \
    -A "$STAGE/assets" \
    "$STAGE/res.zip"

# 7. Add classes.dex and native libraries into the APK archive.
cp "$STAGE/dex/classes.dex" "$STAGE/apk/classes.dex"
if command -v zip >/dev/null 2>&1; then
    (cd "$STAGE/apk" && zip -q -r "$STAGE/unaligned.apk" classes.dex lib)
else
    python3 - "$STAGE/unaligned.apk" "$STAGE/apk" <<'PY'
import os, sys, zipfile
apk_path, root = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(apk_path, "a", compression=zipfile.ZIP_DEFLATED) as zf:
    for dirpath, _, filenames in os.walk(root):
        for name in sorted(filenames):
            full = os.path.join(dirpath, name)
            arc = os.path.relpath(full, root)
            zf.write(full, arc)
PY
fi

# 8. Align and sign APK.
ALIGNED_APK="$STAGE/aligned.apk"
"$BUILD_TOOLS/zipalign" -f -p 4 "$STAGE/unaligned.apk" "$ALIGNED_APK"

KEYSTORE="${ANDROID_KEYSTORE:-$OUT/debug.keystore}"
KS_PASS="${ANDROID_KEYSTORE_PASS:-android}"
KEY_ALIAS="${ANDROID_KEY_ALIAS:-androiddebugkey}"
KEY_PASS="${ANDROID_KEY_PASS:-android}"

if [ ! -f "$KEYSTORE" ]; then
    echo "==> Generating debug keystore at $KEYSTORE"
    keytool -genkeypair -v \
        -keystore "$KEYSTORE" \
        -storepass "$KS_PASS" \
        -alias "$KEY_ALIAS" \
        -keypass "$KEY_PASS" \
        -keyalg RSA \
        -keysize 2048 \
        -validity 10000 \
        -dname "CN=Rustudio Debug,O=Rustudio,C=US" >/dev/null 2>&1
fi

FINAL_APK="$OUT/rustudio-${VERSION}-${OUT_SUFFIX}.apk"
"$BUILD_TOOLS/apksigner" sign \
    --ks "$KEYSTORE" \
    --ks-pass "pass:$KS_PASS" \
    --ks-key-alias "$KEY_ALIAS" \
    --key-pass "pass:$KEY_PASS" \
    --out "$FINAL_APK" \
    "$ALIGNED_APK"

"$BUILD_TOOLS/apksigner" verify "$FINAL_APK"

echo "$FINAL_APK"
