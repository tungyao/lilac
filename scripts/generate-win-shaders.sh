#!/usr/bin/env bash
# Regenerate packaging/windows/shaders/*.cso (precompiled Direct3D 11 shaders for GPUI 0.3.0).
#
# Why: gpui_renderer_d3d11 0.3.0 compiles its HLSL (src/shaders.hlsl) with fxc.exe on native
# Windows. When cross-compiling from Linux, debug builds otherwise get empty placeholder
# shaders (renderer cannot start) and release builds fail with:
#   "Release builds for Windows compile shaders with fxc.exe, which only runs on Windows.
#    Set GPUI_SHADERS_DIR to a directory containing the .cso files ..."
# These checked-in .cso files are consumed by scripts/build-windows-cross.sh via GPUI_SHADERS_DIR.
# Native Windows builds ignore them and use the real fxc.exe automatically.
#
# The shaders are compiled from gpui_renderer_d3d11 0.3.0 src/shaders.hlsl (Apache-2.0, Zed Industries).
# Tool: vkd3d-compiler from vkd3d >= 2.0 (verified with 2.2; needs SV_ClipDistance/CullDistance HLSL
# support added in vkd3d 2.x. Ubuntu 24.04's 1.2 package cannot compile HLSL at all).
# Build from source:
#   curl -LO https://dl.winehq.org/vkd3d/source/vkd3d-2.2.tar.xz && tar xf vkd3d-2.2.tar.xz
#   cd vkd3d-2.2 && autoreconf -fiv && ./configure --disable-tests --disable-demos && make -j
#   (needs: build-essential flex bison libtool autoconf automake libjson-perl spirv-headers)
#
# Usage:
#   VKD3D_COMPILER=/path/to/vkd3d-2.2/vkd3d-compiler scripts/generate-win-shaders.sh [path/to/shaders.hlsl]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT/packaging/windows/shaders"
GPUI_RENDERER_VERSION="0.3.0"

MODULES=(quad opaque_quad shadow path_tile underline monochrome_sprite subpixel_sprite polychrome_sprite)

COMPILER="${VKD3D_COMPILER:-$(command -v vkd3d-compiler || true)}"
if [ -z "$COMPILER" ] || [ ! -x "$COMPILER" ]; then
  echo "error: vkd3d-compiler not found. Set VKD3D_COMPILER=/path/to/vkd3d-compiler (>= 2.0)." >&2
  exit 1
fi
if ! "$COMPILER" --help 2>&1 | grep -q -- "--profile"; then
  echo "error: $COMPILER is too old to compile HLSL (needs --profile; vkd3d >= 2.0). Build from https://dl.winehq.org/vkd3d/source/." >&2
  exit 1
fi

HLSL="${1:-}"
if [ -z "$HLSL" ]; then
  CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
  HLSL="$(find "$CARGO_HOME_DIR/registry/src" -path "*/gpui_renderer_d3d11-${GPUI_RENDERER_VERSION}/src/shaders.hlsl" 2>/dev/null | head -n1 || true)"
fi
if [ -z "$HLSL" ] || [ ! -f "$HLSL" ]; then
  echo "error: gpui_renderer_d3d11 ${GPUI_RENDERER_VERSION} src/shaders.hlsl not found in cargo registry." >&2
  echo "       Run 'cargo fetch' first, or pass the path explicitly." >&2
  exit 1
fi

echo "==> HLSL source: $HLSL"
echo "==> Compiler:    $("$COMPILER" --version 2>&1 | head -n1)"
mkdir -p "$OUT_DIR"

for module in "${MODULES[@]}"; do
  # gpui's build.rs pairs entry points <module>_vertex / <module>_fragment with vs_4_1 / ps_4_1.
  "$COMPILER" -p vs_4_1 -e "${module}_vertex" --strip-debug \
    -o "$OUT_DIR/${module}_vs.cso" "$HLSL"
  "$COMPILER" -p ps_4_1 -e "${module}_fragment" --strip-debug \
    -o "$OUT_DIR/${module}_ps.cso" "$HLSL"
done

# Verify every output is a DXBC container (magic 'DXBC').
count=0
for f in "$OUT_DIR"/*.cso; do
  if [ "$(head -c 4 "$f")" != "DXBC" ]; then
    echo "error: $f is not a DXBC shader" >&2
    exit 1
  fi
  count=$((count + 1))
done
echo "==> Wrote $count shader blobs to $OUT_DIR"
ls -lh "$OUT_DIR"
