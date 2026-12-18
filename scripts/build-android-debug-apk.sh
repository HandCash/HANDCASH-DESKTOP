#!/usr/bin/env bash
# Build the pure-Rust HandCash Android debug APK (arm64-v8a + x86_64)
# with mandatory 16 KB ELF page alignment (Android 15+).
#
# Usage:
#   ./scripts/build-android-debug-apk.sh
#   HANDCASH_ANDROID_PROFILE=mobile-release ./scripts/build-android-debug-apk.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TOOLS_DIR="${HANDCASH_ANDROID_TOOLS_DIR:-$ROOT/.tools/android}"
PROFILE="${HANDCASH_ANDROID_PROFILE:-dev}"
API_LEVEL="${HANDCASH_ANDROID_API_LEVEL:-29}"

if [[ ! -f "$TOOLS_DIR/env.sh" ]]; then
  "$ROOT/scripts/bootstrap-android-toolchain.sh"
fi
# shellcheck disable=SC1090
source "$TOOLS_DIR/env.sh"

JNI_LIBS_DIR="$ROOT/mobile-android/app/src/main/jniLibs"
rm -rf "$JNI_LIBS_DIR/arm64-v8a" "$JNI_LIBS_DIR/x86_64"
mkdir -p "$JNI_LIBS_DIR"

PAGE_FLAGS="-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384"
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$PAGE_FLAGS"
if [[ "$PROFILE" == "dev" ]]; then
  export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-line-tables-only}"
fi

CARGO_ARGS=(build -p handcash-mobile-app --lib)
if [[ "$PROFILE" != "dev" ]]; then
  CARGO_ARGS+=(--profile "$PROFILE")
fi

echo "[android-debug-apk] compiling libhandcash_mobile_app.so for arm64-v8a + x86_64 (API $API_LEVEL, profile=$PROFILE)..."
(cd "$ROOT/native-desktop" && cargo ndk -t arm64-v8a -t x86_64 -P "$API_LEVEL" -o "$JNI_LIBS_DIR" "${CARGO_ARGS[@]}")

READELF="$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -maxdepth 3 -path '*/bin/llvm-readelf' | head -n 1 || true)"
for abi in arm64-v8a x86_64; do
  so="$JNI_LIBS_DIR/$abi/libhandcash_mobile_app.so"
  if [[ ! -f "$so" ]]; then
    echo "ERROR: Missing built shared library: $so" >&2
    exit 1
  fi
  # Copy libc++_shared.so alongside our cdylib if DT_NEEDED references it.
  if [[ -n "$READELF" ]] && "$READELF" -d "$so" | grep -q 'libc++_shared.so'; then
    triple="aarch64-linux-android"
    [[ "$abi" == "x86_64" ]] && triple="x86_64-linux-android"
    cxx_so="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/$triple/libc++_shared.so"
    if [[ ! -f "$cxx_so" ]]; then
      cxx_so="$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -path "*/sysroot/usr/lib/$triple/libc++_shared.so" | head -n 1 || true)"
    fi
    if [[ -f "$cxx_so" ]]; then
      cp -f "$cxx_so" "$JNI_LIBS_DIR/$abi/libc++_shared.so"
    fi
  fi
  # Verify 16 KB ELF LOAD segment alignment (p_align >= 0x4000).
  if [[ -n "$READELF" ]]; then
    bad_align="$("$READELF" -lW "$so" | awk '/^  LOAD/ { align = strtonum($NF); if (align < 16384) print $0 }' || true)"
    if [[ -n "$bad_align" ]]; then
      echo "ERROR: $so has LOAD segment with < 16 KB alignment:" >&2
      echo "$bad_align" >&2
      exit 1
    fi
    echo "[android-debug-apk] verified 16 KB ELF alignment: $so ($(du -h "$so" | awk '{print $1}'))"
  fi
done

GRADLE_ARGS=(assembleDebug --no-daemon)
if [[ -n "${ANDROID_AAPT2_OVERRIDE:-}" && -x "$ANDROID_AAPT2_OVERRIDE" ]]; then
  GRADLE_ARGS+=("-Pandroid.aapt2FromMavenOverride=$ANDROID_AAPT2_OVERRIDE")
fi

echo "[android-debug-apk] assembling Gradle debug APK (io.handcash.mobile)..."
(cd "$ROOT/mobile-android" && ./gradlew "${GRADLE_ARGS[@]}")

APK="$ROOT/mobile-android/app/build/outputs/apk/debug/app-debug.apk"
if [[ ! -f "$APK" ]]; then
  echo "ERROR: Expected debug APK not found at $APK" >&2
  exit 1
fi

# Confirm both ABIs are packaged inside the APK and APK meets 16 KB zip alignment.
unzip -l "$APK" | grep -E 'lib/(arm64-v8a|x86_64)/libhandcash_mobile_app[.]so'
ZIPALIGN="$ANDROID_HOME/build-tools/35.0.0/zipalign"
if [[ -x "$ZIPALIGN" ]]; then
  "$ZIPALIGN" -c -P 16 4 "$APK"
  echo "[android-debug-apk] verified 16 KB APK zipalign: $APK"
fi
SHA="$(sha256sum "$APK" | awk '{print $1}')"
echo "[android-debug-apk] APK ready: $APK"
echo "[android-debug-apk] Size: $(du -h "$APK" | awk '{print $1}')  SHA-256: $SHA"
