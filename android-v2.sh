#!/usr/bin/env bash
# Build, test, install, and run Superapp v2 on Samsung Galaxy Fold 8.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
SDK="${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}"
NDK="${ANDROID_NDK_HOME:-$SDK/ndk/28.2.13676358}"
JAVA_HOME="${JAVA_HOME:-/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home}"
export JAVA_HOME ANDROID_HOME="$SDK" ANDROID_SDK_ROOT="$SDK"

GRADLE_BIN="$(ls "$HOME"/.gradle/wrapper/dists/gradle-9.8.1-bin/*/gradle-9.8.1/bin/gradle 2>/dev/null | head -n 1 || true)"
if [ -z "$GRADLE_BIN" ]; then
  GRADLE_BIN="$(command -v gradle || true)"
fi
[ -n "$GRADLE_BIN" ] || { echo "gradle 9.8.1 not found" >&2; exit 1; }

CARGO_BIN="${CARGO_BIN:-cargo}"
VERB="${1:-build}"
case "$VERB" in
  build|test|run) ;;
  *)
    echo "Usage: $0 [build|test|run]" >&2
    exit 2
    ;;
esac

ADB="$SDK/platform-tools/adb"
SERIAL="${ANDROID_SERIAL:-R3GL70B5D3N}"

# 1. Cross-compile shared Rust core + JNI bridge + QuickJS-NG for arm64-v8a (API 31 matching minSdk = 31)
echo "==> Building libsuperapp_android.so (aarch64-linux-android, release, API 31)..."
export PATH="$HOME/.cargo/bin:$PATH"
NDK_TOOLCHAIN="$NDK/toolchains/llvm/prebuilt/darwin-x86_64"
CC_aarch64_linux_android="$NDK_TOOLCHAIN/bin/aarch64-linux-android31-clang" \
AR_aarch64_linux_android="$NDK_TOOLCHAIN/bin/llvm-ar" \
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_TOOLCHAIN/bin/aarch64-linux-android31-clang" \
LIBCLANG_PATH="$NDK_TOOLCHAIN/lib" \
BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--sysroot=$NDK_TOOLCHAIN/sysroot -target aarch64-linux-android31" \
  "$CARGO_BIN" +stable build --release -p superapp-android-jni --target aarch64-linux-android --offline

mkdir -p "$ROOT/android/app/src/main/jniLibs/arm64-v8a"
cp "$ROOT/target/aarch64-linux-android/release/libsuperapp_android.so" \
   "$ROOT/android/app/src/main/jniLibs/arm64-v8a/libsuperapp_android.so"

# 2. Ensure android/local.properties points to local SDK
printf 'sdk.dir=%s\n' "$SDK" > "$ROOT/android/local.properties"

# 3. Run JVM unit tests when requested
if [ "$VERB" = "test" ]; then
  echo "==> Running Android JVM unit tests..."
  (cd "$ROOT/android" && "$GRADLE_BIN" :app:testDebugUnitTest --offline --no-daemon)
  exit 0
fi

# 4. Assemble debug APK with Gradle
echo "==> Assembling Superapp v2 Android APK..."
(cd "$ROOT/android" && "$GRADLE_BIN" :app:assembleDebug --offline --no-daemon)

APK="$ROOT/android/app/build/outputs/apk/debug/app-debug.apk"
echo "==> APK ready: $APK"

if [ "$VERB" = "build" ]; then
  exit 0
fi

# 5. Install and cold-launch on Galaxy Fold 8
echo "==> Installing APK via adb (-s $SERIAL)..."
"$ADB" -s "$SERIAL" install -r "$APK"
"$ADB" -s "$SERIAL" shell am start -W -S -n dev.superapp.v2/.MainActivity
echo "==> Launched dev.superapp.v2/.MainActivity on $SERIAL"
