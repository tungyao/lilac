#!/usr/bin/env bash
# Build the tiny `lilac-sum` remote checksum helper for Linux x86_64/aarch64
# (static musl binaries) and embed-source them under packaging/remote/.
#
# Usage:
#   scripts/build-remote-helper.sh
# Env:
#   CARGO_TARGET_DIR (default: /tmp/opencode/target-helper)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/opencode/target-helper}"
mkdir -p packaging/remote

echo "==> Building lilac-sum for x86_64-unknown-linux-musl"
CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release -p lilac-sum --target x86_64-unknown-linux-musl

echo "==> Building lilac-sum for aarch64-unknown-linux-musl"
if command -v clang >/dev/null 2>&1 && command -v ld.lld >/dev/null 2>&1; then
  CARGO_TARGET_DIR="$TARGET_DIR" \
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=clang \
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS='-C link-arg=--target=aarch64-linux-musl -C link-arg=-fuse-ld=lld' \
    cargo build --release -p lilac-sum --target aarch64-unknown-linux-musl
else
  echo "error: clang and ld.lld are required for aarch64-unknown-linux-musl" >&2
  exit 1
fi

cp -f "$TARGET_DIR/x86_64-unknown-linux-musl/release/lilac-sum" packaging/remote/lilac-sum-linux-x86_64
cp -f "$TARGET_DIR/aarch64-unknown-linux-musl/release/lilac-sum" packaging/remote/lilac-sum-linux-aarch64
chmod +x packaging/remote/lilac-sum-linux-x86_64 packaging/remote/lilac-sum-linux-aarch64
ls -lh packaging/remote/lilac-sum-linux-*
file packaging/remote/lilac-sum-linux-*
