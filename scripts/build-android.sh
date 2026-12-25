#!/usr/bin/env bash
# Build the Svara Android native library for all configured ABIs and assemble the debug APK.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ANDROID_HOME="${ANDROID_HOME:-/opt/android-sdk}"
ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/26.1.10909125}"
API_LEVEL="${API_LEVEL:-26}"
ABIS="${ABIS:-arm64-v8a armeabi-v7a x86_64}"
NDK_TOOLCHAIN="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64"

export ANDROID_HOME
export ANDROID_NDK_HOME

usage() {
  cat <<'EOF'
Usage: scripts/build-android.sh [options]

Options:
  --rust-only     Build and install the Rust native libraries only (skip Gradle).
  --gradle-only   Assemble the Android APK only (skip Rust builds).
  -h, --help      Show this help message.

Environment variables:
  ANDROID_HOME       Android SDK root (default: /opt/android-sdk)
  ANDROID_NDK_HOME   Android NDK root (default: $ANDROID_HOME/ndk/26.1.10909125)
  API_LEVEL          Android API level for clang wrappers (default: 26)
  ABIS               Space-separated ABIs (default: arm64-v8a armeabi-v7a x86_64)
EOF
}

RUST_ONLY=0
GRADLE_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --rust-only)
      RUST_ONLY=1
      ;;
    --gradle-only)
      GRADLE_ONLY=1
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown option '$arg'" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [ "$RUST_ONLY" -eq 1 ] && [ "$GRADLE_ONLY" -eq 1 ]; then
  echo "Error: --rust-only and --gradle-only cannot be combined" >&2
  exit 1
fi

die() {
  echo "Error: $*" >&2
  exit 1
}

if [ "$GRADLE_ONLY" -eq 0 ]; then
  command -v cargo >/dev/null 2>&1 || die "cargo not found in PATH. Install Rust via https://rustup.rs/"
  [ -d "$ANDROID_NDK_HOME" ] || die "Android NDK not found at '$ANDROID_NDK_HOME'. Set ANDROID_NDK_HOME or ANDROID_HOME."
  [ -d "$NDK_TOOLCHAIN/bin" ] || die "NDK LLVM toolchain not found at '$NDK_TOOLCHAIN/bin'. Check ANDROID_NDK_HOME."

  LLVM_AR="$NDK_TOOLCHAIN/bin/llvm-ar"
  [ -x "$LLVM_AR" ] || die "NDK archiver not found or not executable: '$LLVM_AR'"

  cd "$REPO_ROOT"

  for abi in $ABIS; do
    case "$abi" in
      arm64-v8a)
        target="aarch64-linux-android"
        clang_prefix="aarch64-linux-android${API_LEVEL}-clang"
        ;;
      armeabi-v7a)
        target="armv7-linux-androideabi"
        clang_prefix="armv7a-linux-androideabi${API_LEVEL}-clang"
        ;;
      x86_64)
        target="x86_64-linux-android"
        clang_prefix="x86_64-linux-android${API_LEVEL}-clang"
        ;;
      *)
        die "unsupported ABI '$abi' (expected one of: arm64-v8a armeabi-v7a x86_64)"
        ;;
    esac

    clang="$NDK_TOOLCHAIN/bin/$clang_prefix"
    [ -x "$clang" ] || die "NDK clang for '$abi' not found or not executable: '$clang' (check API_LEVEL=$API_LEVEL)"

    target_underscore="${target//-/_}"
    target_upper="$(printf '%s' "$target_underscore" | tr '[:lower:]' '[:upper:]')"

    export "CC_${target_underscore}=$clang"
    export "AR_${target_underscore}=$LLVM_AR"
    export "CARGO_TARGET_${target_upper}_LINKER=$clang"

    echo "==> Building svara-android for $abi ($target)"
    cargo build --release -p svara-android --target "$target"

    jni_dir="$REPO_ROOT/android/app/src/main/jniLibs/$abi"
    mkdir -p "$jni_dir"
    so_path="$REPO_ROOT/target/$target/release/libsvara_android.so"
    [ -f "$so_path" ] || die "expected shared library missing: '$so_path'"
    cp "$so_path" "$jni_dir/libsvara_android.so"
    echo "    Installed $jni_dir/libsvara_android.so"
  done
fi

if [ "$RUST_ONLY" -eq 0 ]; then
  cd "$REPO_ROOT"
  if [ -x "$REPO_ROOT/android/gradlew" ]; then
    gradle_cmd="$REPO_ROOT/android/gradlew"
  elif command -v gradle >/dev/null 2>&1; then
    gradle_cmd="gradle"
  else
    die "gradle not found in PATH and android/gradlew is not present"
  fi

  if [ ! -f "$REPO_ROOT/android/local.properties" ]; then
    printf 'sdk.dir=%s\n' "$ANDROID_HOME" > "$REPO_ROOT/android/local.properties"
    echo "Wrote android/local.properties (sdk.dir=$ANDROID_HOME)"
  fi

  echo "==> Assembling debug APK with $gradle_cmd"
  "$gradle_cmd" -p android assembleDebug

  apk_path="$REPO_ROOT/android/app/build/outputs/apk/debug/app-debug.apk"
  [ -f "$apk_path" ] || die "APK not found after assembleDebug: '$apk_path'"
  echo "APK: $apk_path"
fi
