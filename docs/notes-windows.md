# Windows 构建 / 打包交接备注（Agent: windows-build）

> 面向 lead / app-shell / 其他 agent。详细指南见 `docs/build-windows.md`。

## 1. 结论（已验证路径）

**Linux 交叉编译 Windows x64 可行且已链接出真实 exe**：
- 目标：`x86_64-pc-windows-gnu`（mingw-w64 + clang/lld + rustup target），无需要 `cargo-xwin`/MSVC SDK。
- `cargo check --target x86_64-pc-windows-gnu`：通过（含 `gpui 0.3.0`、`gpui_platform_windows`、`gpui_renderer_d3d11`、`windows 0.62`、`ring 0.17`、`russh 0.66.2`、`alacritty_terminal 0.26`、`rusqlite 0.44 bundled`、`keyring 4.2`、`windows-registry 0.6`）。
- 完整 debug 构建 + 链接：通过，产出 PE32+ x86-64 `lilac.exe`（导入表仅系统 DLL，无 libgcc/libwinpthread 依赖）。
- 完整 release 构建（`lto = "thin"`, `codegen-units = 1`, `strip = true`）：通过；exe **13,377,024 bytes (12.76 MiB)**，便携 zip 5.4 MiB。验证产物放在 `/tmp/opencode/dist-win/`（`lilac.exe` + `lilac-0.1.0-windows-x64-portable.zip`），详细数据见 `docs/build-windows.md` §5。
  - 注：构建时 app-shell 正在并行改写 `src/`，真实工作区在最后重跑时 `src/workspace.rs` 有 5 个在写代码的编译错误（E0599/E0382）；因此完整 release 在快照副本（仅依赖集相同、且 sftp Cargo.toml 后来已修复的同一行）中产出。真实工作区 `cargo metadata` 已通过；app-shell 代码收尾后直接重跑 `CARGO_TARGET_DIR=/tmp/opencode/target-win ./scripts/build-windows-cross.sh --release`（增量约 1–2 分钟）即可。
  - 未在真实 Windows/Wine 上启动验证渲染（跨编译 shader 由 vkd3d-compiler 2.2 生成）；正式发布建议走 Windows 真机/CI（MSVC + fxc）。
- 原生 Windows（MSVC + Windows SDK `fxc.exe`）是推荐发布路径，已提供 `scripts/build-windows.ps1` + `.github/workflows/windows.yml`（本机无法运行原生 Windows 构建，仅交叉验证 + 脚本/CI 配置）。

## 2. 关键发现 / 已解决问题

### 2.1 GPUI 0.3.0 D3D11 着色器（交叉 release 最大坑）
`gpui_renderer_d3d11 0.3.0/build.rs`：
- 宿主为 Linux 时，**debug** 构建写入空占位 `.cso` → 编译链接成功但运行时无法创建 D3D11 渲染器（窗口起不来）；
- **release** 构建直接 panic：要求设置 `GPUI_SHADERS_DIR` 指向包含 16 个 `.cso`（`{quad,opaque_quad,shadow,path_tile,underline,monochrome_sprite,subpixel_sprite,polychrome_sprite}_{vs,ps}.cso`）的目录。

解决：
- 在 Linux 上从源码构建 `vkd3d-compiler 2.2`（`https://dl.winehq.org/vkd3d/source/vkd3d-2.2.tar.xz`；Ubuntu 24.04 自带 1.2 不支持 HLSL；1.19 不支持 `SV_ClipDistance`，2.2 才支持）。
- 用 `scripts/generate-win-shaders.sh` 从 `gpui_renderer_d3d11 0.3.0/src/shaders.hlsl` 编译出 16 个 DXBC `.cso` 并提交到 `packaging/windows/shaders/`（约 112 KB）。
- `scripts/build-windows-cross.sh` 自动 `export GPUI_SHADERS_DIR=$ROOT/packaging/windows/shaders`。
- **注意**：交叉编译的 shader 由 vkd3d 编译，未在真实 Windows 上做渲染冒烟；原生 Windows 构建会用 Windows SDK 的 `fxc.exe` 重新编译同一份 HLSL，发布构建优先走原生/CI。如果必须在 Linux 出发布包，建议在 Windows 真机跑一次冒烟并留意是否改用 `GPUI_FXC_PATH` / Wine。

### 2.2 重复 Manifest（gpui 自带 vs 我们的清单）
`gpui_platform` 在 Windows 上强制给 `gpui` 打开 `windows-manifest` feature；`gpui/build.rs` 用 embed-resource 生成仅含默认清单（PerMonitorV2 + ComCtl32 v6，但**没有** UTF-8 active code page / longPathAware）的资源对象 `gpui.lib`，通过 `rustc-link-lib=dylib=gpui` 链接。
如果根 `build.rs` 也嵌入清单，PE `.rsrc` 会出现两个 `RT_MANIFEST/ID 1` 条目（已实测确认），Windows 可能选中 gpui 的那个。

处理（见 `build.rs` 注释）：根 `build.rs` 在 `$OUT_DIR` 写入一个 20 字节空 COFF 对象 `gpui.lib`。Cargo 把根包 build script 的 `-L native=$OUT_DIR` 排在依赖之前，因此链接器解析 `-lgpui` 时命中我们的空对象（已用独立最小工程 + 真实 exe 资源表验证），GPUI 的清单对象被屏蔽，exe 内只保留我们通过 `winresource` 链接的 `main_res.o/.res`（图标 + 版本信息 + 完整清单：PerMonitorV2、Common Controls v6、UTF-8 activeCodePage、longPathAware）。
- 若未来升级 gpui/gpui-kit 或更换链接器行为，请重新检查 exe 资源表只剩 1 个 `RT_MANIFEST`（见 `docs/build-windows.md` 的验证方法）。
- 应急开关：`LILAC_SKIP_WINRESOURCE=1` 跳过我们整个资源嵌入（会回退到 gpui 默认清单、无自定义图标）。

### 2.3 `ring` / `rusqlite` / `winresource` 交叉
- `ring 0.17.14`、`libsqlite3-sys`：`cc` 自动用 `x86_64-w64-mingw32-gcc` 编译；`scripts/build-windows-cross.sh` 额外导出 `CC_x86_64_pc_windows_gnu` / `AR_x86_64_pc_windows_gnu` 兜底。`cargo check` 直接运行也通过（不需要手动导出）。
- `winresource 0.1.34`（根 `[build-dependencies]`）：支持 Linux 宿主 → windows-gnu（`x86_64-w64-mingw32-windres --target pe-x86-64` + `x86_64-w64-mingw32-ar`）与 msvc（`llvm-rc`）。`build.rs` 对非 Windows 目标完全不执行（Linux 构建无影响）。
- `.cargo/config.toml`：无需额外 linker/rustflags；未开启 `+crt-static`（windows-gnu 默认 CRT `msvcrt.dll` 为系统自带，导入表已验证无 MinGW 运行库 DLL）。

### 2.4 工作区状态
验证中途 `crates/lilac-sftp/Cargo.toml` 曾写 `tokio-util = { version = "0.7", features = ["sync"] }`（tokio-util 0.7.20 无 `sync` feature），导致整个 workspace 依赖解析失败；我未改他人 crate，先在临时副本中验证。之后 sftp-core 已将该行改为 `tokio-util = "0.7"`，真实工作区 `cargo metadata` 已恢复通过；但随后真实工作区 release 重跑被 app-shell 在写的 `src/workspace.rs` 5 个编译错误挡住（见 §1/§2.1），属并行开发中间态。

## 3. 给 app-shell / lead 的建议
- 在 `src/main.rs` 顶部加 `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`，否则 release exe 双击会弹出控制台窗口（当前占位 `src/main.rs` 是 console 子系统，PE subsystem=3）。
- 应用图标/清单/版本资源由根 `build.rs` 自动嵌入；不要另外在 `src/` 里再嵌入资源。
- Windows 路径/环境：数据目录用 `dirs`/`%APPDATA%`；不要用 Unix-only API（未 `cfg` 的 `std::os::unix`、`tokio::net::UnixStream` 等）。`cargo check --target x86_64-pc-windows-gnu` 可作为快速 Windows 兼容性检查（约 2 分钟冷编译，之后增量很快）。
- `gpui_renderer_d3d11` 的 D3D 后端要求 Windows 10+ 的 d3d11/dxgi/dwrite/dcomp 系统 DLL；不要引入 WebView2/UPX。
- 发布版构建请在 Windows 真机或 CI（`windows-latest`）用 MSVC 做最终包；Linux 交叉产物定位为快速验证/预发布。
- `.gitignore` 不在我的 ownership 内：建议 lead 追加 `/dist`（构建脚本产物目录），并确认 `Cargo.lock` 纳入版本控制（CI 的 `--locked` 与可复现构建依赖它）。

## 4. 产出文件
- `build.rs`、`Cargo.toml`（仅新增 `[build-dependencies] winresource = "0.1"`）
- `packaging/windows/`: `lilac.ico`、`lilac.manifest`、`lilac.svg`、`lilac-256.png`、`shaders/*.cso` + `shaders/README.md`
- `packaging/linux/lilac.desktop`
- `scripts/`: `build-windows.ps1`、`build-windows.cmd`、`build-windows-cross.sh`、`build-linux.sh`、`generate-icon.py`、`generate-win-shaders.sh`
- `.cargo/config.toml`、`rust-toolchain.toml`
- `.github/workflows/windows.yml`、`.github/workflows/linux.yml`
- `docs/build-windows.md`、`docs/notes-windows.md`
