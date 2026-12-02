#!/usr/bin/env bash
# Build, install, and run Superapp v2 on Galaxy Fold 8 (or foldable AVD).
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

VERB="${1:-build}"
ADB="$SDK/platform-tools/adb"

# 1. Cross-compile shared Rust core + JNI bridge for arm64-v8a
echo "==> Building libsuperapp_android.so (aarch64-linux-android, release)..."
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android29-clang" \
  cargo build --release -p superapp-android-jni --target aarch64-linux-android --offline

mkdir -p "$ROOT/android/app/src/main/jniLibs/arm64-v8a"
cp "$ROOT/target/aarch64-linux-android/release/libsuperapp_android.so" \
   "$ROOT/android/app/src/main/jniLibs/arm64-v8a/libsuperapp_android.so"

# 2. Ensure android/local.properties points to local SDK
printf 'sdk.dir=%s\n' "$SDK" > "$ROOT/android/local.properties"

# 3. Assemble debug APK with Gradle
echo "==> Assembling Superapp v2 Android APK..."
(cd "$ROOT/android" && "$GRADLE_BIN" :app:assembleDebug --offline --no-daemon)

APK="$ROOT/android/app/build/outputs/apk/debug/app-debug.apk"
echo "==> APK ready: $APK"

if [ "$VERB" = "build" ]; then
  exit 0
fi

# 4. Install and launch on connected Galaxy Fold 8 / emulator
echo "==> Installing APK via adb..."
"$ADB" install -r "$APK"
"$ADB" shell am start -S -n dev.superapp.v2/.MainActivity
echo "==> Launched dev.superapp.v2/.MainActivity"
