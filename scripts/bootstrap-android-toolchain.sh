#!/usr/bin/env bash
# Bootstrap portable JDK 21, Android cmdline-tools, SDK (API 35), NDK r27c,
# cargo-ndk, and Rust Android targets into a local tools directory (.tools/android).
#
# On Linux aarch64/arm64 hosts (where Google's x86_64 NDK host binaries cannot run),
# this downloads official Google NDK r27c (authentic Android sysroot, headers,
# libc++ and clang runtime libs) and overlays official LLVM 18.1.8 aarch64-linux-gnu
# host compiler/linker binaries inside .tools/android/ndk (never mutating ~/.local).
#
# Usage:
#   ./scripts/bootstrap-android-toolchain.sh
#   source .tools/android/env.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TOOLS_DIR="${HANDCASH_ANDROID_TOOLS_DIR:-$ROOT/.tools/android}"
NDK_VERSION="${HANDCASH_ANDROID_NDK_VERSION:-27.2.12479018}"
NDK_RELEASE_TAG="${HANDCASH_ANDROID_NDK_TAG:-r27c}"
LLVM_AARCH64_VERSION="${HANDCASH_LLVM_AARCH64_VERSION:-18.1.8}"
FRESH="${HANDCASH_ANDROID_TOOLS_FRESH:-0}"

mkdir -p "$TOOLS_DIR/bin" "$TOOLS_DIR/downloads"

os="$(uname -s)"
arch="$(uname -m)"
case "$os" in
  Darwin)
    sdk_zip="commandlinetools-mac-11076708_latest.zip"
    ndk_zip="android-ndk-${NDK_RELEASE_TAG}-darwin.dmg"
    adoptium_os="mac"
    if [[ "$arch" == "arm64" || "$arch" == "aarch64" ]]; then
      jdk_arch="aarch64"
    else
      jdk_arch="x64"
    fi
    ;;
  Linux)
    sdk_zip="commandlinetools-linux-11076708_latest.zip"
    ndk_zip="android-ndk-${NDK_RELEASE_TAG}-linux.zip"
    adoptium_os="linux"
    if [[ "$arch" == "aarch64" || "$arch" == "arm64" ]]; then
      jdk_arch="aarch64"
    else
      jdk_arch="x64"
    fi
    ;;
  *)
    echo "Unsupported OS: $os" >&2
    exit 1
    ;;
esac

# 1. Portable JDK 21
JDK_LINK="$TOOLS_DIR/jdk"
resolve_jdk_home() {
  local base="$1"
  if [[ -x "$base/bin/java" ]]; then
    echo "$base"
    return 0
  fi
  if [[ -x "$base/Contents/Home/bin/java" ]]; then
    echo "$base/Contents/Home"
    return 0
  fi
  return 1
}

JAVA_HOME_RESOLVED="$(resolve_jdk_home "$JDK_LINK" || true)"
if [[ -z "$JAVA_HOME_RESOLVED" && "$FRESH" != "1" ]]; then
  for candidate in "$HOME/.local/jdk"/jdk-21*; do
    if [[ -d "$candidate" ]]; then
      cand_home="$(resolve_jdk_home "$candidate" || true)"
      if [[ -n "$cand_home" ]]; then
        ln -sfn "$cand_home" "$JDK_LINK"
        JAVA_HOME_RESOLVED="$JDK_LINK"
        echo "[bootstrap-android] linked existing JDK 21 -> $JDK_LINK ($cand_home)"
        break
      fi
    fi
  done
fi

if [[ -z "$JAVA_HOME_RESOLVED" ]]; then
  echo "[bootstrap-android] downloading portable Temurin JDK 21 (${adoptium_os}/${jdk_arch})..."
  mkdir -p "$TOOLS_DIR/jdk-dist"
  tmp_jdk="$TOOLS_DIR/downloads/jdk21.tar.gz"
  curl -fSL -C - "https://api.adoptium.net/v3/binary/latest/21/ga/${adoptium_os}/${jdk_arch}/jdk/hotspot/normal/eclipse?project=jdk" -o "$tmp_jdk"
  tar -xzf "$tmp_jdk" -C "$TOOLS_DIR/jdk-dist"
  rm -f "$tmp_jdk"
  for candidate in "$TOOLS_DIR/jdk-dist"/jdk-21*; do
    cand_home="$(resolve_jdk_home "$candidate" || true)"
    if [[ -n "$cand_home" ]]; then
      ln -sfn "$cand_home" "$JDK_LINK"
      JAVA_HOME_RESOLVED="$JDK_LINK"
      break
    fi
  done
fi

if [[ -z "$JAVA_HOME_RESOLVED" || ! -x "$JAVA_HOME_RESOLVED/bin/java" ]]; then
  echo "ERROR: Failed to provision JDK 21 under $TOOLS_DIR" >&2
  exit 1
fi
export JAVA_HOME="$(cd "$JAVA_HOME_RESOLVED" && pwd -P)"
export PATH="$JAVA_HOME/bin:$PATH"
echo "[bootstrap-android] JAVA_HOME=$JAVA_HOME"
java -version 2>&1 | head -n 2

# 2. Android cmdline-tools + SDK (API 35)
SDK_DIR="$TOOLS_DIR/android-sdk"
if [[ ! -e "$SDK_DIR" && "$FRESH" != "1" && -x "$HOME/.local/android-sdk/cmdline-tools/latest/bin/sdkmanager" ]]; then
  ln -sfn "$HOME/.local/android-sdk" "$SDK_DIR"
  echo "[bootstrap-android] linked existing Android SDK -> $SDK_DIR ($HOME/.local/android-sdk)"
fi

if [[ ! -x "$SDK_DIR/cmdline-tools/latest/bin/sdkmanager" ]]; then
  echo "[bootstrap-android] downloading Android cmdline-tools ($sdk_zip)..."
  mkdir -p "$SDK_DIR/cmdline-tools"
  tmp_sdk="$TOOLS_DIR/downloads/cmdline-tools.zip"
  tmp_extract="$TOOLS_DIR/cmdline-tools-extract"
  curl -fSL -C - "https://dl.google.com/android/repository/${sdk_zip}" -o "$tmp_sdk"
  rm -rf "$tmp_extract" "$SDK_DIR/cmdline-tools/latest"
  unzip -q "$tmp_sdk" -d "$tmp_extract"
  mkdir -p "$SDK_DIR/cmdline-tools/latest"
  mv "$tmp_extract/cmdline-tools"/* "$SDK_DIR/cmdline-tools/latest/"
  rm -rf "$tmp_sdk" "$tmp_extract"
fi

export ANDROID_HOME="$(cd "$SDK_DIR" && pwd -P)"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
SDKMANAGER="$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager"

SDK_PACKAGES=()
[[ -d "$ANDROID_HOME/platform-tools" ]] || SDK_PACKAGES+=("platform-tools")
[[ -d "$ANDROID_HOME/platforms/android-35" ]] || SDK_PACKAGES+=("platforms;android-35")
[[ -d "$ANDROID_HOME/build-tools/35.0.0" ]] || SDK_PACKAGES+=("build-tools;35.0.0")
if [[ "$os" == "Darwin" && ! -d "$ANDROID_HOME/ndk/$NDK_VERSION/toolchains/llvm/prebuilt" ]]; then
  SDK_PACKAGES+=("ndk;${NDK_VERSION}")
fi

if (( ${#SDK_PACKAGES[@]} > 0 )); then
  echo "[bootstrap-android] installing SDK packages: ${SDK_PACKAGES[*]}..."
  "$SDKMANAGER" --sdk_root="$ANDROID_HOME" "${SDK_PACKAGES[@]}" < <(yes)
fi

# 3. Android NDK r27+ (kept under .tools/android/ndk on Linux for isolation & resumable curl)
if [[ "$os" == "Darwin" ]]; then
  ANDROID_NDK_HOME="$ANDROID_HOME/ndk/$NDK_VERSION"
else
  ANDROID_NDK_HOME="$TOOLS_DIR/ndk/$NDK_VERSION"
  if [[ ! -d "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot" ]]; then
    if [[ "$FRESH" != "1" && -d "$ANDROID_HOME/ndk/$NDK_VERSION/toolchains/llvm/prebuilt/linux-x86_64/sysroot" && "$arch" == "x86_64" ]]; then
      mkdir -p "$TOOLS_DIR/ndk"
      ln -sfn "$ANDROID_HOME/ndk/$NDK_VERSION" "$ANDROID_NDK_HOME"
      echo "[bootstrap-android] linked existing NDK $NDK_VERSION -> $ANDROID_NDK_HOME"
    else
      ndk_archive="$TOOLS_DIR/downloads/${ndk_zip}"
      echo "[bootstrap-android] downloading official Google Android NDK ${NDK_RELEASE_TAG} (${ndk_zip})..."
      curl -fSL -C - --retry 3 --retry-delay 2 "https://dl.google.com/android/repository/${ndk_zip}" -o "$ndk_archive"
      echo "[bootstrap-android] extracting Android NDK ${NDK_RELEASE_TAG}..."
      rm -rf "$TOOLS_DIR/ndk-extract" "$ANDROID_NDK_HOME"
      mkdir -p "$TOOLS_DIR/ndk-extract" "$TOOLS_DIR/ndk"
      unzip -q "$ndk_archive" -d "$TOOLS_DIR/ndk-extract"
      mv "$TOOLS_DIR/ndk-extract/android-ndk-${NDK_RELEASE_TAG}" "$ANDROID_NDK_HOME"
      rm -rf "$TOOLS_DIR/ndk-extract" "$ndk_archive"
    fi
  fi
fi

if [[ ! -d "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" ]]; then
  echo "ERROR: Android NDK $NDK_VERSION not installed at $ANDROID_NDK_HOME" >&2
  exit 1
fi
export ANDROID_NDK_HOME

# On Linux aarch64, overlay native static aarch64 build-tools/platform-tools AND official LLVM 18 aarch64 host binaries
# into the isolated .tools/android/ndk copy while keeping Google NDK's official Android sysroot & lib/clang/18 runtimes.
AAPT2_OVERRIDE=""
if [[ "$os" == "Linux" && ("$arch" == "aarch64" || "$arch" == "arm64") ]]; then
  if ! "$ANDROID_HOME/build-tools/35.0.0/aapt2" version >/dev/null 2>&1 || ! "$ANDROID_HOME/platform-tools/adb" --version >/dev/null 2>&1; then
    AARCH64_TOOLS_URL="${ANDROID_AARCH64_SDK_TOOLS_URL:-https://github.com/lzhiyong/android-sdk-tools/releases/download/37.0.0/android-sdk-tools-static-aarch64.zip}"
    AARCH64_TOOLS_ZIP="$TOOLS_DIR/downloads/android-sdk-tools-static-aarch64.zip"
    echo "[bootstrap-android] installing native Linux aarch64 Android SDK tools (aapt2, zipalign, adb)..."
    curl -fSL -C - --retry 3 --retry-delay 2 --retry-all-errors "$AARCH64_TOOLS_URL" -o "$AARCH64_TOOLS_ZIP"
    rm -rf "$TOOLS_DIR/aarch64-sdk-tools"
    unzip -q "$AARCH64_TOOLS_ZIP" -d "$TOOLS_DIR/aarch64-sdk-tools"
    chmod +x "$TOOLS_DIR/aarch64-sdk-tools/build-tools"/* "$TOOLS_DIR/aarch64-sdk-tools/platform-tools"/*
    cp -f "$TOOLS_DIR/aarch64-sdk-tools/build-tools"/* "$ANDROID_HOME/build-tools/35.0.0/"
    cp -f "$TOOLS_DIR/aarch64-sdk-tools/platform-tools"/* "$ANDROID_HOME/platform-tools/"
    rm -rf "$TOOLS_DIR/aarch64-sdk-tools" "$AARCH64_TOOLS_ZIP"
  fi
  AAPT2_OVERRIDE="$ANDROID_HOME/build-tools/35.0.0/aapt2"
  "$AAPT2_OVERRIDE" version >/dev/null
  echo "[bootstrap-android] Linux aarch64 aapt2 verified: $AAPT2_OVERRIDE"

  NDK_PREBUILT="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64"
  LLVM_DIR="$TOOLS_DIR/llvm-${LLVM_AARCH64_VERSION}-aarch64"
  if [[ ! -x "$LLVM_DIR/bin/clang" ]]; then
    llvm_tar="$TOOLS_DIR/downloads/clang+llvm-${LLVM_AARCH64_VERSION}-aarch64-linux-gnu.tar.xz"
    llvm_url="https://github.com/llvm/llvm-project/releases/download/llvmorg-${LLVM_AARCH64_VERSION}/clang%2Bllvm-${LLVM_AARCH64_VERSION}-aarch64-linux-gnu.tar.xz"
    echo "[bootstrap-android] downloading official LLVM ${LLVM_AARCH64_VERSION} for Linux aarch64..."
    curl -fSL -C - --retry 3 --retry-delay 2 "$llvm_url" -o "$llvm_tar"
    echo "[bootstrap-android] extracting LLVM ${LLVM_AARCH64_VERSION}..."
    rm -rf "$TOOLS_DIR/llvm-extract" "$LLVM_DIR"
    mkdir -p "$TOOLS_DIR/llvm-extract"
    tar -xJf "$llvm_tar" -C "$TOOLS_DIR/llvm-extract"
    mv "$TOOLS_DIR/llvm-extract/clang+llvm-${LLVM_AARCH64_VERSION}-aarch64-linux-gnu" "$LLVM_DIR"
    rm -rf "$TOOLS_DIR/llvm-extract" "$llvm_tar"
  fi

  # Wire native aarch64 clang/clang++/lld/llvm-* into NDK's linux-x86_64/bin (what cargo-ndk invokes),
  # pointing clang's --resource-dir at Google NDK's official lib/clang/<major> runtime directory.
  NDK_CLANG_RES="$(find "$NDK_PREBUILT/lib/clang" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n 1)"
  rm -f "$NDK_PREBUILT/bin/clang" "$NDK_PREBUILT/bin/clang++" "$NDK_PREBUILT/bin/clang-18"
  printf '#!/usr/bin/env bash
exec "%s/bin/clang" -resource-dir="%s" -B"%s/bin" --sysroot="%s/sysroot" "$@"
' "$LLVM_DIR" "$NDK_CLANG_RES" "$NDK_PREBUILT" "$NDK_PREBUILT" > "$NDK_PREBUILT/bin/clang"
  printf '#!/usr/bin/env bash
exec "%s/bin/clang++" -resource-dir="%s" -B"%s/bin" --sysroot="%s/sysroot" "$@"
' "$LLVM_DIR" "$NDK_CLANG_RES" "$NDK_PREBUILT" "$NDK_PREBUILT" > "$NDK_PREBUILT/bin/clang++"
  chmod +x "$NDK_PREBUILT/bin/clang" "$NDK_PREBUILT/bin/clang++"
  ln -sfn "$NDK_PREBUILT/bin/clang" "$NDK_PREBUILT/bin/clang-18"
  for tool in llvm-ar llvm-ranlib llvm-strip llvm-objcopy llvm-objdump llvm-readobj llvm-readelf llvm-nm llvm-strings llvm-size llvm-symbolizer; do
    if [[ -x "$LLVM_DIR/bin/$tool" ]]; then
      ln -sfn "$LLVM_DIR/bin/$tool" "$NDK_PREBUILT/bin/$tool"
    fi
  done
  if "$LLVM_DIR/bin/lld" -flavor gnu --version >/dev/null 2>&1; then
    ln -sfn "$LLVM_DIR/bin/lld" "$NDK_PREBUILT/bin/lld"
    ln -sfn "$LLVM_DIR/bin/lld" "$NDK_PREBUILT/bin/ld.lld"
  else
    RUST_SYSROOT="$(rustc --print sysroot)"
    RUST_LLD="$(find "$RUST_SYSROOT/lib/rustlib" -path '*/bin/rust-lld' | head -n 1 || true)"
    if [[ -z "$RUST_LLD" || ! -x "$RUST_LLD" ]]; then
      echo "ERROR: LLVM lld cannot execute and rust-lld was not found in $RUST_SYSROOT" >&2
      exit 1
    fi
    rm -f "$NDK_PREBUILT/bin/lld" "$NDK_PREBUILT/bin/ld.lld"
    printf '#!/usr/bin/env bash\nexec "%s" "$@"\n' "$RUST_LLD" > "$NDK_PREBUILT/bin/lld"
    printf '#!/usr/bin/env bash\nexec "%s" -flavor gnu "$@"\n' "$RUST_LLD" > "$NDK_PREBUILT/bin/ld.lld"
    chmod +x "$NDK_PREBUILT/bin/lld" "$NDK_PREBUILT/bin/ld.lld"
    echo "[bootstrap-android] wired rust-lld as NDK ld.lld: $RUST_LLD"
  fi
  ln -sfn "$NDK_PREBUILT" "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-aarch64"
fi

# Verify NDK clang executes.
CLANG_BIN="$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -maxdepth 3 -path '*/bin/clang' | head -n 1 || true)"
if [[ -z "$CLANG_BIN" ]] || ! "$CLANG_BIN" --version >/dev/null 2>&1; then
  echo "ERROR: NDK clang ($CLANG_BIN) could not execute on $os/$arch." >&2
  exit 1
else
  echo "[bootstrap-android] NDK clang verified: $("$CLANG_BIN" --version | head -n 1)"
fi

# 4. cargo-ndk in local tools bin
if [[ ! -x "$TOOLS_DIR/bin/cargo-ndk" ]]; then
  if command -v cargo-ndk >/dev/null 2>&1 && [[ "$FRESH" != "1" ]]; then
    ln -sfn "$(command -v cargo-ndk)" "$TOOLS_DIR/bin/cargo-ndk"
  else
    echo "[bootstrap-android] installing cargo-ndk into $TOOLS_DIR/bin..."
    cargo install cargo-ndk --locked --root "$TOOLS_DIR"
  fi
fi
PATH="$TOOLS_DIR/bin:$PATH" cargo ndk --version

# 5. Rust Android targets (aarch64 + x86_64)
installed_targets="$(cd "$ROOT/native-desktop" && rustup target list --installed)"
for target in aarch64-linux-android x86_64-linux-android; do
  if ! grep -qx "$target" <<< "$installed_targets"; then
    echo "[bootstrap-android] installing Rust target $target..."
    (cd "$ROOT/native-desktop" && rustup target add "$target")
  fi
done

# 6. Emit sourceable environment script
{
  printf '# Auto-generated by scripts/bootstrap-android-toolchain.sh
'
  printf 'export JAVA_HOME="%s"
' "$JAVA_HOME"
  printf 'export ANDROID_HOME="%s"
' "$ANDROID_HOME"
  printf 'export ANDROID_SDK_ROOT="%s"
' "$ANDROID_HOME"
  printf 'export ANDROID_NDK_HOME="%s"
' "$ANDROID_NDK_HOME"
  printf 'export HANDCASH_ANDROID_TOOLS_DIR="%s"
' "$TOOLS_DIR"
  printf 'export PATH="%s/bin:%s/bin:%s/platform-tools:%s/cmdline-tools/latest/bin:$PATH"
' "$TOOLS_DIR" "$JAVA_HOME" "$ANDROID_HOME" "$ANDROID_HOME"
  if [[ -n "$AAPT2_OVERRIDE" ]]; then
    printf 'export ANDROID_AAPT2_OVERRIDE="%s"
' "$AAPT2_OVERRIDE"
  fi
} > "$TOOLS_DIR/env.sh"

echo "[bootstrap-android] ready! Source: $TOOLS_DIR/env.sh"
