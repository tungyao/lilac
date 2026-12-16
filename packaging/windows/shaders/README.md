# Precompiled GPUI Direct3D 11 shaders (cross-compile support)

GPUI 0.3.0 (`gpui_renderer_d3d11`) compiles `src/shaders.hlsl` with Microsoft's `fxc.exe`
(found in the Windows SDK) on native Windows builds. On Linux/macOS hosts:

- debug builds get empty placeholder `.cso` files → the resulting `.exe` links but **cannot
  create a D3D11 renderer**;
- release builds abort in `gpui_renderer_d3d11/build.rs` unless `GPUI_SHADERS_DIR` points to
  a directory with the 16 precompiled `.cso` files.

This directory contains those 16 blobs (`<module>_{vs,ps}.cso`, 8 modules × vertex/pixel),
compiled from `gpui_renderer_d3d11 0.3.0`'s `src/shaders.hlsl` (Apache-2.0, Zed Industries)
with `vkd3d-compiler` 2.2 (`-p vs_4_1` / `ps_4_1`, `--strip-debug`).

`scripts/build-windows-cross.sh` exports `GPUI_SHADERS_DIR=$REPO/packaging/windows/shaders`
automatically. Native Windows builds do **not** use these files; `build.rs` runs `fxc.exe`
directly and gets fresh bytecode matching the target SDK.

Regenerate with `scripts/generate-win-shaders.sh` (requires `vkd3d-compiler` >= 2.0 built
from source; see the script header for exact commands).
