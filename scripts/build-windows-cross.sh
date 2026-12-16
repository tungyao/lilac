#!/usr/bin/env bash
# Cross-compile Lilac for Windows x64 from Linux.
#
# Primary (verified) path: x86_64-pc-windows-gnu with mingw-w64 + rustup target.
#   Needs: sudo apt-get install -y gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64
#          rustup target add x86_64-pc-windows-gnu
#   (ring builds its C/asm with x86_64-w64-mingw32-gcc; winresource uses
#    x86_64-w64-mingw32-windres + x86_64-w64-mingw32-ar.)
#
# Fallback: --msvc uses cargo-xwin (LLVM clang/lld + llvm-rc, no Windows SDK needed):
#   cargo install cargo-xwin --locked
#   rustup target add x86_64-pc-windows-msvc
#
# Usage:
#   scripts/build-windows-cross.sh [--debug|--release] [--check] [--msvc] [--locked]
# Env:
#   CARGO_TARGET_DIR=/tmp/opencode/target-win   (optional separate target dir)
#
# Outputs (GNU build):
#   dist/lilac.exe
#   dist/lilac-<ver>-windows-x64-portable.zip (release only)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

MODE="release"
CHECK_ONLY=0
USE_MSVC=0
LOCKED=0
for arg in "$@"; do
  case "$arg" in
    --debug) MODE="debug" ;;
    --release) MODE="release" ;;
    --check) CHECK_ONLY=1 ;;
    --msvc) USE_MSVC=1 ;;
    --locked) LOCKED=1 ;;
    -h|--help) sed -n '2,21p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo not found in PATH" >&2
  exit 1
fi

TARGET="x86_64-pc-windows-gnu"
if [ "$USE_MSVC" -eq 1 ]; then TARGET="x86_64-pc-windows-msvc"; fi

if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
  echo "==> Installing Rust target $TARGET"
  rustup target add "$TARGET"
fi

if [ "$USE_MSVC" -eq 0 ]; then
  for tool in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-windres x86_64-w64-mingw32-ar; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      echo "error: missing $tool (install gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64)" >&2
      exit 1
    fi
  done
  # ring (and other C deps) pick up the mingw cross compiler through the target prefix.
  export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-gcc}"
  export AR_x86_64_pc_windows_gnu="${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}"
  echo "==> Cross toolchain: $(${CC_x86_64_pc_windows_gnu} --version | head -n1)"
else
  if ! command -v cargo-xwin >/dev/null 2>&1; then
    echo "error: cargo-xwin not found. Install with: cargo install cargo-xwin --locked" >&2
    exit 1
  fi
  if ! command -v clang >/dev/null 2>&1 || ! command -v llvm-rc >/dev/null 2>&1; then
    echo "error: --msvc needs clang and llvm-rc in PATH (apt install clang lld llvm)" >&2
    exit 1
  fi
fi

# gpui_renderer_d3d11 needs precompiled Direct3D shader bytecode when the build host is not
# Windows: debug builds otherwise embed empty placeholder shaders (renderer cannot start) and
# release builds abort in its build.rs. packaging/windows/shaders holds the 16 .cso blobs
# compiled from gpui_renderer_d3d11 0.3.0's HLSL (see scripts/generate-win-shaders.sh).
SHADERS_DIR="$ROOT/packaging/windows/shaders"
MISSING_SHADERS=0
for m in quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite; do
  for s in vs ps; do
    [ -f "$SHADERS_DIR/${m}_${s}.cso" ] || MISSING_SHADERS=1
  done
done
if [ "$MISSING_SHADERS" -eq 1 ]; then
  echo "error: missing precompiled shaders in $SHADERS_DIR (run scripts/generate-win-shaders.sh)." >&2
  echo "       (or build natively on Windows where fxc.exe compiles the shaders automatically)" >&2
  exit 1
fi
export GPUI_SHADERS_DIR="${GPUI_SHADERS_DIR:-$SHADERS_DIR}"
echo "==> GPUI_SHADERS_DIR=$GPUI_SHADERS_DIR"

echo "==> Target: $TARGET (mode: $MODE, target dir: ${CARGO_TARGET_DIR:-$ROOT/target})"
echo "==> Rust: $(rustc --version)"

CARGO_ARGS=()
if [ "$USE_MSVC" -eq 1 ]; then CARGO_ARGS+=(xwin); fi
if [ "$CHECK_ONLY" -eq 1 ]; then
  CARGO_ARGS+=(check)
else
  CARGO_ARGS+=(build)
  if [ "$MODE" = "release" ]; then CARGO_ARGS+=(--release); fi
fi
CARGO_ARGS+=(--target "$TARGET")
if [ "$LOCKED" -eq 1 ]; then CARGO_ARGS+=(--locked); fi

echo "==> cargo ${CARGO_ARGS[*]}"
cargo "${CARGO_ARGS[@]}"

if [ "$CHECK_ONLY" -eq 1 ]; then
  echo "==> cargo check passed for $TARGET"
  exit 0
fi

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
EXE="$TARGET_DIR/$TARGET/$MODE/lilac.exe"
if [ ! -f "$EXE" ]; then
  echo "error: built exe not found at $EXE" >&2
  exit 1
fi

VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
VERSION="${VERSION:-0.0.0}"

mkdir -p dist
cp -f "$EXE" dist/lilac.exe
ls -lh dist/lilac.exe
file dist/lilac.exe || true

if [ "$MODE" = "release" ]; then
  ZIP="dist/lilac-${VERSION}-windows-x64-portable.zip"
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  cp dist/lilac.exe "$STAGE/lilac.exe"
  for f in README.md LICENSE LICENSE-MIT LICENSE-APACHE; do
    [ -f "$f" ] && cp "$f" "$STAGE/"
  done
  rm -f "$ZIP"
  if command -v zip >/dev/null 2>&1; then
    (cd "$STAGE" && zip -9 -q -r "$ROOT/$ZIP" .)
  else
    python3 - "$STAGE" "$ZIP" <<'PY'
import os, sys, zipfile
stage, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for name in sorted(os.listdir(stage)):
        z.write(os.path.join(stage, name), name)
PY
  fi
  rm -rf "$STAGE"
  trap - EXIT
  echo "==> Portable zip: $ZIP ($(du -h "$ZIP" | cut -f1))"
else
  echo "==> Debug build copied to dist/lilac.exe"
fi

if command -v sha256sum >/dev/null 2>&1; then sha256sum dist/lilac.exe; fi
