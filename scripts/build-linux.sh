#!/usr/bin/env bash
# Build Lilac for Linux x86_64 (development / verification platform).
#
# Prerequisites (Ubuntu 24.04 / Debian):
#   sudo apt-get install -y build-essential clang lld cmake pkg-config \
#     libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-dev libx11-xcb-dev \
#     libxcb1-dev libxcb-xkb-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
#     libvulkan-dev libfontconfig-dev libfreetype-dev libdbus-1-dev libssl-dev \
#     libasound2-dev libgl1-mesa-dev libegl1-mesa-dev mesa-vulkan-drivers
#   (headless CI/VM also needs Xvfb or Wayland + Mesa lavapipe to actually show a window)
#
# Usage:
#   scripts/build-linux.sh [--debug] [--locked] [--skip-tests]
# Outputs:
#   dist/lilac                              stripped release binary
#   dist/lilac-<ver>-linux-x64.tar.gz       portable tarball (release only)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

DEBUG=0
LOCKED=0
SKIP_TESTS=0
for arg in "$@"; do
  case "$arg" in
    --debug) DEBUG=1 ;;
    --locked) LOCKED=1 ;;
    --skip-tests) SKIP_TESTS=1 ;;
    -h|--help) sed -n '2,18p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo not found in PATH (install Rust stable via https://rustup.rs)" >&2
  exit 1
fi

echo "==> Rust: $(rustc --version)"

if [ "$SKIP_TESTS" -eq 0 ]; then
  echo "==> Testing core crates (UI crates are built but not tested headlessly)"
  cargo test --workspace --exclude lilac --exclude lilac-terminal-view
fi

BUILD_ARGS=(build)
if [ "$DEBUG" -eq 0 ]; then BUILD_ARGS+=(--release); fi
if [ "$LOCKED" -eq 1 ]; then BUILD_ARGS+=(--locked); fi

echo "==> cargo ${BUILD_ARGS[*]}"
cargo "${BUILD_ARGS[@]}"

PROFILE_DIR="release"
if [ "$DEBUG" -eq 1 ]; then PROFILE_DIR="debug"; fi
SRC="target/$PROFILE_DIR/lilac"
if [ ! -f "$SRC" ]; then
  echo "error: built binary not found at $SRC" >&2
  exit 1
fi

VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
VERSION="${VERSION:-0.0.0}"

mkdir -p dist
cp -f "$SRC" dist/lilac
chmod +x dist/lilac

if [ "$DEBUG" -eq 0 ]; then
  TAR="dist/lilac-${VERSION}-linux-x64.tar.gz"
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  cp dist/lilac "$STAGE/lilac"
  for f in README.md LICENSE LICENSE-MIT LICENSE-APACHE; do
    [ -f "$f" ] && cp "$f" "$STAGE/"
  done
  tar -C "$STAGE" -czf "$TAR" .
  echo "==> Portable tarball: $TAR ($(du -h "$TAR" | cut -f1))"
  rm -rf "$STAGE"
  trap - EXIT
fi

ls -lh dist/lilac
file dist/lilac || true
if command -v sha256sum >/dev/null 2>&1; then sha256sum dist/lilac; fi

cat <<'EOF'

==> Done.
    Run: ./dist/lilac
    Note: a display server (X11/Wayland) and a Vulkan-capable driver are required.
    For headless machines: Mesa lavapipe (mesa-vulkan-drivers) + Xvfb / weston headless.
    AppImage is not built by this script (needs appimagetool + FUSE); bundle dist/lilac
    together with packaging/linux/lilac.desktop and packaging/windows/lilac-256.png (icon)
    on a Linux desktop, or run appimagetool in a release pipeline.
EOF
