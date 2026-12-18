# Lilac Windows 构建指南（Windows x64 为首要平台）

> 技术栈：`gpui-kit 1.0.0` / GPUI `0.3.0`（Windows 后端：DirectX 11 + DirectWrite，不依赖 WebView2）、
> `russh 0.66.2`（`ring` 后端）、`rusqlite 0.44`（bundled SQLite）。
> 目标平台：**Windows 10 1809+ / Windows 11 x64**。Linux 为开发/验证平台，macOS 后续兼容。
> 本文档覆盖：原生 Windows 构建（推荐）、Linux 交叉编译（已验证状态）、打包/CI、GPUI Windows 注意事项、常见错误。

---

## 1. 原生 Windows 构建（推荐，MSVC 工具链）

### 1.1 先决条件

| 组件 | 说明 |
|---|---|
| Windows 10/11 x64 | 需要在真机（含 RDP / 缩放 150% / 中文输入法）做 GPUI 回归 |
| **Visual Studio 2022 Build Tools** | 安装时勾选 **“使用 C++ 的桌面开发”（Desktop development with C++）**：MSVC v143 x64/x86 生成工具 + **Windows 10/11 SDK**（提供 `link.exe`、`d3d11.lib`、`dwrite.lib`、`rc.exe` 等） |
| **Rust stable（MSVC 宿主）** | 从 <https://rustup.rs> 安装，默认 toolchain 为 `stable-x86_64-pc-windows-msvc`；验证：`rustc -vV` |
| Git（可选） | 仅用于拉取源码 |

**不需要**：WebView2 Runtime（GPUI 是原生 GPU 渲染，不依赖 WebView）、DirectX SDK 旧版（Windows SDK 已包含）、OpenSSL/vcpkg（`ring` 自带加密实现，SQLite 已 bundled）、MinGW。

> 仓库根目录有 `rust-toolchain.toml`（`channel = "stable"`），`rustup` 会自动使用 stable 工具链。
> 首次编译会从 crates.io 拉取约 400+ 个 crate，耗时约 5–15 分钟（取决于 CPU/网络）。

### 1.2 构建命令

```powershell
# 在仓库根目录（例如 C:\src\lilac）
.\scripts\build-windows.ps1
# 或 cmd.exe：
scripts\build-windows.cmd

# 等价的手动命令：
cargo build --release
```

`scripts/build-windows.ps1` 会：
1. 先运行非 UI 核心 crate 测试：`cargo test --workspace --exclude lilac --exclude lilac-terminal-view`（可加 `-SkipTests` 跳过）；
2. 执行 `cargo build --release`（可加 `-Locked` / `-DebugBuild`）；
3. 复制 `target\release\lilac.exe` → `dist\lilac.exe`；
4. 生成便携 zip：`dist\lilac-<version>-windows-x64-portable.zip`（可加 `-NoZip` 跳过）；
5. 打印 exe 体积与 SHA-256。

### 1.3 产物位置与预期体积

| 产物 | 路径 | 说明 |
|---|---|---|
| 调试 exe | `target\debug\lilac.exe` | `cargo build`（仅编译检查可用 `cargo check`）；体积大、未 strip |
| 发布 exe | `target\release\lilac.exe` | `cargo build --release`（profile：`lto = "thin"`, `codegen-units = 1`, `strip = true`） |
| 分发副本 | `dist\lilac.exe` | 由脚本复制 |
| 便携包 | `dist\lilac-<version>-windows-x64-portable.zip` | 单 exe 便携版（不写注册表；数据默认在 `%APPDATA%\lilac`） |

体积预期（调研 §5.7）：精简版目标 **15–25 MB**（ShellRS 参考：Windows 便携 zip 26.4 MB / 安装包 20–21 MB；裸 GPUI hello-world strip 后约 4.3 MiB、带 gpui-component 约 12 MB）。
实测数据见本文档 §5“实测记录”。

### 1.4 调试与运行

```powershell
# 直接运行（debug）
cargo run
# 或运行发布版
.\dist\lilac.exe

# 日志（应用使用 tracing-subscriber + RUST_LOG）
$env:RUST_LOG = "info,lilac=debug"; cargo run
```

- **控制台窗口**：发布版 GUI 程序应在入口文件（`src/main.rs`，由 app-shell 维护）顶部加
  `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`，否则双击 exe 会附带一个控制台窗口；debug 构建保留控制台便于看 panic/日志。
- **图标与清单**：`build.rs` 在所有 Windows 目标上用 `winresource` 嵌入 `packaging/windows/lilac.ico`、版本资源和 `packaging/windows/lilac.manifest`：
  - `PerMonitorV2` DPI 感知（含 `dpiAware true/pm` 回退）
  - Common Controls v6（主题化系统对话框）
  - `activeCodePage = UTF-8`（进程 ACP 为 UTF-8，路径/控制台输出正确处理中文）
  - `longPathAware = true`（支持 >260 字符长路径）
  - Windows 7/8/8.1/10/11 `supportedOS` 声明、`asInvoker` 权限
- **重新生成图标**：`python3 scripts/generate-icon.py`（纯标准库，无需 Pillow/ImageMagick；输出 16/24/32/48/64/128/256 多尺寸 ICO + `lilac-256.png` 预览）。源矢量图：`packaging/windows/lilac.svg`。
- **跳过资源嵌入**：设置环境变量 `LILAC_SKIP_WINRESOURCE=1`（例如缺少 `rc.exe`/`windres` 时仅做编译检查）。
- **验证嵌入结果**（原生 Windows）：
  ```powershell
  (Get-Item .\dist\lilac.exe).VersionInfo | Format-List FileDescription,ProductName,FileVersion,OriginalFilename
  # 用 Windows SDK 的 mt.exe 导出清单，应包含 PerMonitorV2 / activeCodePage / longPathAware / Common-Controls v6
  mt.exe -inputresource:.\dist\lilac.exe;#1 -out:extracted.manifest
  ```
- **签名**：当前产物未签名，SmartScreen 可能提示。发布时用 `signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /f cert.pfx dist\lilac.exe`（EV/OV 证书或 Azure Trusted Signing）。**不要用 UPX**（杀软误报 + 内存解压风险）。

### 1.5 GPUI Windows 说明

- 渲染后端：**DirectX 11**（`gpui_renderer_d3d11` + `gpui_platform_windows`）；文字：**DirectWrite**；无 Vulkan/WebView2 依赖。
- 系统库通过 `windows` crate 的 `raw-dylib` 导入（`d3d11.dll`、`dxgi.dll`、`dwrite.dll`、`dcomp.dll`、`windowscodecs.dll` 等），MSVC 与 GNU 工具链均无需额外手工链接 `.lib`。
- GPUI 0.3 的 `gpui` crate 默认启用 `windows-manifest` feature（`embed-resource`）；本项目在根 `build.rs` 额外嵌入自己的清单与图标（见 §2.3 关于重复资源的说明）。
- 已知风险（调研 §6）：GPUI Windows 后端在窗口生命周期、字体、IME、缩放方面仍在演进，必须尽早用 Windows 10/11 真机（含 RDP、150% 缩放、微软拼音）验证。
- 无本地终端/ConPTY 依赖；SSH/SFTP 全部走 `russh`（`ring`）+ `russh-sftp`。

---

## 2. 从 Linux 交叉编译 Windows x64（已验证）

本仓库在 Ubuntu 24.04（无显示器）上验证了 **`x86_64-pc-windows-gnu`** 交叉编译路径（mingw-w64 + clang/lld + rustup target）。

### 2.1 安装依赖

```bash
sudo apt-get update
sudo apt-get install -y gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64 clang lld cmake
rustup target add x86_64-pc-windows-gnu
```

工具链要求：`x86_64-w64-mingw32-gcc`、`x86_64-w64-mingw32-ar`、`x86_64-w64-mingw32-windres`（`binutils-mingw-w64-x86-64` 提供 `ar`/`windres`）。

### 2.2 命令

```bash
# 编译检查（最快，约 2 分钟冷编译；不产出 exe）
CARGO_TARGET_DIR=/tmp/opencode/target-win \
  cargo check --target x86_64-pc-windows-gnu

# 完整构建 + 链接（由脚本自动设置 CC/AR 并复制到 dist/）
CARGO_TARGET_DIR=/tmp/opencode/target-win \
  ./scripts/build-windows-cross.sh --debug
# 发布版（lto=thin，耗时更长）：
CARGO_TARGET_DIR=/tmp/opencode/target-win \
  ./scripts/build-windows-cross.sh --release
```

等价的直接命令（**注意必须设置 `GPUI_SHADERS_DIR`，否则 release 会在 `gpui_renderer_d3d11` 的 build.rs 失败、debug 会嵌入空占位着色器**，见 §2.2）：

```bash
export GPUI_SHADERS_DIR="$PWD/packaging/windows/shaders"
CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc \
AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar \
CARGO_TARGET_DIR=/tmp/opencode/target-win \
  cargo build --release --target x86_64-pc-windows-gnu
# 产物：$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/lilac.exe
```

关键点：
- **GPUI D3D11 着色器（重要）**：`gpui_renderer_d3d11 0.3.0` 在原生 Windows 上用 Windows SDK 的 `fxc.exe` 编译 `src/shaders.hlsl`；在非 Windows 宿主上：
  - debug 构建会写入**空占位 `.cso`**（能链接，但运行时无法创建 D3D11 渲染器）；
  - release 构建直接 panic：`Release builds for Windows compile shaders with fxc.exe... Set GPUI_SHADERS_DIR ...`。
  
  仓库已提交 16 个预编译 DXBC blob 到 `packaging/windows/shaders/`（由 `scripts/generate-win-shaders.sh` 用 `vkd3d-compiler 2.2` 从同一份 `gpui_renderer_d3d11 0.3.0` HLSL 编译，约 112 KB），`scripts/build-windows-cross.sh` 会自动导出 `GPUI_SHADERS_DIR`。直接运行 `cargo build` 时需手动 `export GPUI_SHADERS_DIR=$PWD/packaging/windows/shaders`。
  - 生成工具：Ubuntu 24.04 自带 `vkd3d-compiler` 1.2 不支持 HLSL；1.19 不支持 `SV_ClipDistance`；需从 <https://dl.winehq.org/vkd3d/source/> 下载 `vkd3d-2.2.tar.xz` 源码编译（`autoreconf -fiv && ./configure --disable-tests --disable-demos && make -j`，依赖 `build-essential flex bison libtool autoconf automake libjson-perl spirv-headers`），然后 `VKD3D_COMPILER=/path/to/vkd3d-compiler scripts/generate-win-shaders.sh`。
  - 交叉编译出的 shader 仅由 vkd3d 语法/汇编校验过（DXBC，`vs_4_1`/`ps_4_1`），**未在真实 Windows GPU 上运行验证**；正式发布推荐用原生 Windows（fxc）或 CI 构建。
- **`ring`**：`cc` crate 对 `x86_64-pc-windows-gnu` 自动选用 `x86_64-w64-mingw32-gcc` 编译 C/汇编（脚本也显式导出 `CC_x86_64_pc_windows_gnu` 兜底）。
- **`rusqlite` bundled**：同样经 `x86_64-w64-mingw32-gcc` 编译 `sqlite3.c`。
- **`winresource`**（根 `build.rs`）：宿主为 Linux 时自动识别 `TARGET=x86_64-pc-windows-gnu`，调用 `x86_64-w64-mingw32-windres --target pe-x86-64` 与 `x86_64-w64-mingw32-ar` 生成 `main_res.o` 并通过 `cargo:rustc-link-arg` 链接进 exe；也可用 `WINDRES` / `AR` / `CROSS_COMPILE` 覆盖。
- **`gpui` 的 `embed-resource` 与清单冲突**：`gpui_platform` 强制打开 `gpui/windows-manifest`，gpui 会链接自带的默认清单（缺少 UTF-8 ACP 与 longPathAware）。根 `build.rs` 在 `$OUT_DIR` 放置一个空的 `gpui.lib` COFF 对象屏蔽它（Cargo 将根包 `-L` 排在依赖之前），最终 exe 只含一个 `RT_MANIFEST`，即 `packaging/windows/lilac.manifest`（详见 `build.rs` 注释）。

### 2.3 实测记录（占位应用 + 全部工作区依赖）

见 §5“实测记录”。

### 2.4 备选：`x86_64-pc-windows-msvc` + `cargo-xwin`

若无法使用 mingw（例如企业环境只允许 MSVC ABI），可在 Linux 上用 `cargo-xwin` 交叉构建 MSVC 目标（LLVM clang/lld + 自动下载的 Windows SDK 头/库，**不需要**安装完整 Windows SDK）：

```bash
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
# 首次运行会下载 MSIX/Windows SDK 到 ~/.cache/cargo-xwin（如遇 license 提示加 --accept-license）
CARGO_TARGET_DIR=/tmp/opencode/target-win \
  cargo xwin build --release --target x86_64-pc-windows-msvc
# 或通过脚本：
CARGO_TARGET_DIR=/tmp/opencode/target-win ./scripts/build-windows-cross.sh --msvc --release
```

需要 `clang`、`lld-link`/`llvm-rc`（`apt install clang lld llvm`）。`build.rs` 中的 `winresource` 会调用 `llvm-rc` + `clang`。**状态：本机未运行该备选路径**（`windows-gnu` 已完整通过，无需 cargo-xwin）；脚本中的 `--msvc` 与 workflow 的原生 MSVC 构建未在本 Linux 主机验证，仅作为后备/CI 路径。

### 2.5 `.cargo/config.toml`

见仓库 `.cargo/config.toml`（每个设置均有注释；若文件不存在或设置被注释，说明默认工具链无需额外配置即可通过）。

---

## 3. CI（GitHub Actions）

| Workflow | Runner | 内容 |
|---|---|---|
| `.github/workflows/windows.yml` | `windows-latest` | checkout → `dtolnay/rust-toolchain@stable`（MSVC）→ cargo cache → `cargo test --workspace --exclude lilac --exclude lilac-terminal-view` → `scripts/build-windows.ps1 -SkipTests -Locked` → `file`/签名状态检查 → 上传 `dist/lilac.exe` 与便携 zip |
| `.github/workflows/linux.yml` | `ubuntu-24.04` | 安装 GPUI/X11/Wayland/Vulkan/字体/DBus/OpenSSL 开发包 → Rust stable → 核心测试 → `scripts/build-linux.sh --skip-tests --locked` → 上传 `dist/lilac` 与 tar.gz（AppImage 留待发布流水线：需要 `appimagetool` + `packaging/linux/lilac.desktop` + 图标 PNG） |

> Windows CI 只跑核心 crate 单元测试；`lilac` 与 `lilac-terminal-view` 的 UI 测试需要真实桌面会话（窗口站），在 windows-latest 无交互会话下可能不稳定，放到真机冒烟测试。本地 `scripts/build-windows.ps1` 默认同样排除这两个 UI crate，可用 `-SkipTests` 关闭。

Linux 构建/运行依赖（Ubuntu 24.04）：
`build-essential clang lld cmake pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-dev libx11-xcb-dev libxcb1-dev libxcb-xkb-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libvulkan-dev libfontconfig-dev libfreetype-dev libdbus-1-dev libssl-dev libasound2-dev libgl1-mesa-dev libegl1-mesa-dev libgles2-mesa-dev mesa-vulkan-drivers`。
无显示器环境需要 Xvfb（或 Wayland headless）+ Mesa lavapipe（`mesa-vulkan-drivers`）。

---

## 4. 常见错误与排查

| 症状 | 原因 / 解决 |
|---|---|
| `error: linker 'link.exe' not found` / `LINK : fatal error LNK1104` | 未安装 VS Build Tools C++ 工作负载或未在 “x64 Native Tools Command Prompt” 之外正确配置；安装 **Desktop development with C++** + Windows SDK 后重开终端。`rustup default stable-x86_64-pc-windows-msvc` |
| `fatal error: 'd3d11.h' file not found` / `cannot open file 'd3d11.lib'` | Windows SDK 未安装（VS Installer 勾选 Windows 10/11 SDK） |
| `cargo build` 找不到 `rc.exe`（winresource） | 在 VS Developer Command Prompt 中运行，或设置 `RC_PATH` 指向 SDK `bin\x64`；应急可 `set LILAC_SKIP_WINRESOURCE=1` 跳过图标/清单嵌入 |
| Linux 交叉时报 `failed to embed Windows resources` | 缺少 `x86_64-w64-mingw32-windres` / `x86_64-w64-mingw32-ar`（`binutils-mingw-w64-x86-64`），或仅做 `cargo check` 时可 `LILAC_SKIP_WINRESOURCE=1` |
| 交叉编译 `ring` / `sqlite3.c` 报找不到 C 编译器 | 缺少 `gcc-mingw-w64-x86-64`；或显式 `CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc`、`AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar` |
| 交叉 release 报 `gpui_renderer_d3d11` build script panic：“Release builds for Windows compile shaders with fxc.exe... Set GPUI_SHADERS_DIR” | 非 Windows 宿主没有 `fxc.exe`。设置 `GPUI_SHADERS_DIR=$PWD/packaging/windows/shaders`（或直接用 `scripts/build-windows-cross.sh`，它会自动设置）；仓库已带 16 个 `.cso` |
| 交叉 debug exe 在 Windows 上能启动但窗口空白 / D3D11 渲染器创建失败 | debug 交叉构建默认嵌入空占位 shader；请用 `scripts/build-windows-cross.sh --debug` 或在 `cargo build` 前 `export GPUI_SHADERS_DIR=$PWD/packaging/windows/shaders` |
| 重新生成 shader 时 vkd3d-compiler 报 `Invalid semantic 'SV_ClipDistance'` 或 `unrecognized option '--profile'` | 需要 vkd3d **2.x**（验证 2.2）；Ubuntu 24.04 自带 1.2 和 vkd3d 1.19 均不支持。按 §2.2 从源码构建 vkd3d 2.2 |
| exe 属性/清单显示的是默认 GPUI 清单（没有 UTF-8 ACP / longPathAware）或出现两个 `RT_MANIFEST` | 根 `build.rs` 的空 `gpui.lib` shim 未生效（例如链接器/依赖顺序变化）。检查 `build.rs` 注释并确认 `-L <root OUT_DIR>` 在 gpui 的 OUT_DIR 之前；用 `mt.exe -inputresource:lilac.exe;#1 -out:m.xml` 核对 |
| 交叉链接报 `undefined reference to ...`（`__mingw_*`、`__chkstk_ms` 等） | 混用了 MSVC 目标与 GNU 库；确认 `--target x86_64-pc-windows-gnu` 与 `CC_x86_64_pc_windows_gnu` 一致。GNU 目标默认静态链接 Rust 自带 mingw 运行库，分发无需 `libgcc_s_seh-1.dll` / `libwinpthread-1.dll`（可用 `x86_64-w64-mingw32-objdump -p lilac.exe | grep 'DLL Name'` 验证） |
| 双击 exe 出现黑框控制台 | 在 `src/main.rs` 顶部加 `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`（app-shell 维护） |
| 窗口空白 / `DXGI_ERROR_*` / 远程桌面卡顿 | 更新显卡驱动；RDP/虚拟机环境确认支持 D3D11（WARP 软件渲染）；GPUI Windows 后端问题需真机复现并记录 issue |
| 中文路径/输出乱码 | 清单已设置 `activeCodePage=UTF-8`（Windows 10 1903+ 生效）；避免混用 ANSI API；Rust 内部统一 UTF-8 |
| 首次编译卡在 `Blocking waiting for file lock on package cache` | 并行运行了多个 cargo（其他 agent/终端）；使用独立 `CARGO_TARGET_DIR` 并等待前一个 cargo 完成 |
| cargo-xwin 首次运行要求接受许可 | 加 `--accept-license`，或设置 `XWIN_ACCEPT_LICENSE=1`；首次会下载 Windows SDK（约数百 MB） |
| Windows CI 上 UI 测试失败/弹窗 | 正常：UI 测试需要桌面会话；CI 只跑 `--exclude lilac --exclude lilac-terminal-view` |
| 杀软报毒 | 不要用 UPX；对 exe 做代码签名（EV/OV 或 Azure Trusted Signing），并提交误报 |

---

## 5. 实测记录

> 环境：Ubuntu 24.04 x64，无显示器；Rust stable 1.100.0；`x86_64-pc-windows-gnu`；mingw-w64 gcc；clang/lld 18。
> 初始占位应用（`src/main.rs` 最小 gpui-kit 窗口）+ 工作区全部 crate 依赖。

### 5.1 交叉编译工具链

- 宿主：Ubuntu 24.04 x64（8 核，无显示器）；Rust stable 1.100.0（`x86_64-pc-windows-gnu` target）；`x86_64-w64-mingw32-gcc`（GCC 13）、`x86_64-w64-mingw32-windres/ar`（binutils 2.41）、clang/lld 18。
- 额外工具（仅用于生成/离线检查 shader，不参与链接）：`vkd3d-compiler` 2.2（从 `https://dl.winehq.org/vkd3d/source/vkd3d-2.2.tar.xz` 源码构建，依赖 `build-essential flex bison libtool autoconf automake libjson-perl spirv-headers`）。
- 初始占位应用（`src/main.rs` 最小 gpui-kit 窗口）+ 工作区全部依赖（gpui-kit 1.0.0 / gpui 0.3.0 / gpui_platform_windows / gpui_renderer_d3d11、russh 0.66.2 + ring 0.17.14、russh-sftp 4.0、alacritty_terminal 0.26、rusqlite 0.44 bundled、keyring 4.2、windows-registry 0.6、winresource 0.1.34）。
- 注：验证期间其他 agent 正在并行改写 `src/`；完整 release 产物由同一依赖集的可编译工作区快照（`/tmp/opencode/lilac-win-verify`，仅额外把当时 sftp crate 中无效的 `tokio-util` feature 行修正为后来 sftp-core 已采用的 `tokio-util = "0.7"`）构建。真实工作区 `cargo metadata` 已恢复通过；在真实工作区重跑 release 时 `src/workspace.rs` 因 app-shell 尚未完成的 5 个编译错误（E0599/E0382，与构建/打包配置无关）中止。

### 5.2 实测结果

| 阶段 | 命令 | 耗时 | 结果 |
|---|---|---|---|
| 编译检查 | `CARGO_TARGET_DIR=/tmp/opencode/target-win cargo check --target x86_64-pc-windows-gnu` | **2m16s**（冷，约 505 个单元） | ✅ 退出 0；`gpui`、`gpui_platform_windows`、`gpui_renderer_d3d11`、`windows 0.62`、`ring`、`russh`、`rusqlite`、`keyring`、全部 `lilac-*` crate 均通过，无错误 |
| Debug 完整构建+链接（占位 shader） | `CARGO_TARGET_DIR=/tmp/opencode/target-win cargo build --target x86_64-pc-windows-gnu` | **3m07s**（冷） | ✅ 退出 0；PE32+ x86-64，415 MiB（链接成功） |
| Debug 完整构建（真实 shader + 清单 shim） | `CARGO_TARGET_DIR=/tmp/opencode/target-win ./scripts/build-windows-cross.sh --debug` | 54s（增量；旧 target 缓存） | ✅ `dist/lilac.exe` 415 MiB（435,118,270 bytes）；`.rsrc`：7×`RT_ICON` + 1×`RT_GROUP_ICON` + 1×`RT_VERSION` + **1×`RT_MANIFEST`**（我们的清单） |
| Release（未设 shader 目录） | `cargo build --release --target x86_64-pc-windows-gnu` | 1m39s 后失败 | ❌ `gpui_renderer_d3d11` build.rs panic（要求 `GPUI_SHADERS_DIR` 或 Windows 上的 `fxc.exe`） |
| **Release 完整构建+链接** | `CARGO_TARGET_DIR=/tmp/opencode/target-win ./scripts/build-windows-cross.sh --release` | **5m03s** 冷编译+链接（改清单后重链接 1m20s） | ✅ 退出 0；产出 `dist/lilac.exe` + 便携 zip |
| 真实工作区 release 重跑 | 同上（`/root/server/putty`） | 39s 后失败 | ⚠️ 仅 `src/workspace.rs` 的 app-shell 在写代码编译错误（5 个），依赖与我们的 build/打包配置均正常；待 app-shell 收尾后重跑即可 |

**Release 产物（`x86_64-pc-windows-gnu`，profile：`lto="thin"`, `codegen-units=1`, `strip=true`）**：

| 项目 | 值 |
|---|---|
| 路径（验证产物副本） | `/tmp/opencode/dist-win/lilac.exe`（或 `/tmp/opencode/lilac-win-verify/dist/lilac.exe`） |
| 体积 | **13,377,024 bytes ≈ 12.76 MiB（`ls -lh` 显示 13M）** |
| 便携 zip | `lilac-0.1.0-windows-x64-portable.zip` = **5,592,918 bytes ≈ 5.33 MiB**（5.4M） |
| SHA-256 (exe) | `aaff79bdc435cdc4ad7ecc719a83ac8b2bcc90ffdfb495541779420d05be5c43` |
| `file` | `PE32+ executable (console) x86-64, for MS Windows, 11 sections (stripped to external PDB)` |
| PE 头 | Machine `0x8664` (AMD64)、PE32+ (`0x20b`)、Subsystem `3` (Windows CUI，见注)、ImageBase `0x140000000`、链接器 GNU ld 2.41 |
| 节区 | `.text` ~9.8 MB、`.rdata` ~2.0 MB（含 16 个 `.cso` shader）、`.rsrc` 0x1f1d8 (127 KB)、`.reloc` 等共 11 节 |
| 资源 | 7 个图标（16/24/32/48/64/128/256，256 为 PNG）、1 个图标组、1 个 `VERSIONINFO`（Lilac 0.1.0, `OriginalFilename=lilac.exe`）、**1 个 `RT_MANIFEST`**（2251 bytes：`PerMonitorV2, PerMonitor`、`dpiAware true/pm`、`Common-Controls 6.0.0.0`、`activeCodePage=UTF-8`、`longPathAware=true`，无 GdiPlus 依赖） |
| 导入 DLL | 仅 Windows 系统 DLL：`kernel32/user32/gdi32/shell32/advapi32/ole32/oleaut32/combase/userenv/winmm/ws2_32/msvcrt`、`d3d11/dxgi/dwrite/dcomp/dwmapi/comctl32/imm32/uiautomationcore/bcryptprimitives/gdiplus`（debug 有）、`api-ms-win-*`（WinRT/shcore scaling）、`icuuc`（Win10 自带）；**无** `libgcc_s_seh-1.dll`、`libwinpthread-1.dll` 等 MinGW 运行库依赖 |
| Shader | 16 个 `.cso` 全部 `whole_in_exe`（15 个唯一 blob，`monochrome_sprite_vs` 与 `subpixel_sprite_vs` 字节相同），`DXBC` 魔数 15 处；`vkd3d-dxbc`/`vkd3d-compiler -b d3d-asm` 反汇编确认为 `vs_4_1` / `ps_4_1` |
| 子系统 | `Subsystem = 3 (Windows CUI)`：占位 `src/main.rs` 未加 `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`；app-shell 加上后 release 将变为 GUI 子系统（无控制台窗口） |

### 5.3 未验证 / 注意事项

- 未在真实 Windows 10/11 机器（或 Wine）上启动该 exe：无法验证 D3D11 渲染/字体/IME/系统对话框；尤其是跨编译的 shader 由 `vkd3d-compiler` 2.2 生成而非微软 `fxc.exe`，正式发布应在 Windows 真机冒烟或使用原生 Windows/CI 构建。
- 原生 Windows（MSVC + Windows SDK）构建脚本与 CI workflow 未在本 Linux 主机执行（按配置应为标准 `cargo build --release`，fxc 自动编译 shader）。
- `cargo-xwin` / MSVC 交叉路径未执行（`windows-gnu` 已完整成功，无需 fallback）。
- 未运行 UI/核心 crate 测试（其他 agent 负责）；`scripts/build-windows.ps1` 默认在 Windows 上先跑非 UI crate 测试。
- Release 体积 12.76 MiB 为当前依赖树的基线（符合 15–25 MB 预期区间下限），不含额外字体/图标资源或后续业务代码增长。

---

## 6. 相关文件

| 文件 | 作用 |
|---|---|
| `build.rs` | Windows 目标下用 `winresource` 嵌入图标/版本资源/清单；非 Windows 目标为空操作 |
| `packaging/windows/lilac.ico` | 多尺寸应用图标（16/24/32/48/64/128/256） |
| `packaging/windows/lilac.manifest` | PerMonitorV2 DPI、Common Controls v6、UTF-8 ACP、longPathAware |
| `packaging/windows/lilac.svg`、`lilac-256.png` | 图标矢量源 / 256px 预览 |
| `scripts/generate-icon.py` | 纯 Python 重新生成 ICO |
| `scripts/build-windows.ps1` / `.cmd` | 原生 Windows 构建 + 便携 zip |
| `scripts/build-windows-cross.sh` | Linux 交叉编译（GNU 主路径 / `--msvc` cargo-xwin 备选，未验证） |
| `scripts/generate-win-shaders.sh` | 用 vkd3d-compiler 重新生成 `packaging/windows/shaders/*.cso` |
| `packaging/windows/shaders/` | 16 个预编译 GPUI D3D11 `.cso`（交叉编译用；原生 Windows 不用） |
| `scripts/build-linux.sh` | Linux 构建 + tar.gz |
| `.github/workflows/windows.yml` / `linux.yml` | CI |
| `packaging/linux/lilac.desktop` | Linux 桌面入口（AppImage/安装包用） |
| `docs/notes-windows.md` | 给 lead/app-shell 的交接备注 |

---

## 6. 最终应用实测（2026-12-17）

上面 §2.3 的 12.76 MiB 是初始占位窗口的基线；接入全部业务代码（`src/` 约 1.9 万行 + 8 个核心 crate，含用户态安全 crate `lilac-mem` / `lilac-integrity`）后的最终 release 交叉构建结果：

```bash
CARGO_TARGET_DIR=/tmp/opencode/target-win ./scripts/build-windows-cross.sh --release
```

| 项目 | 结果 |
|---|---|
| 构建耗时（增量重编译 root 并链接；含独立窗口内置编辑器（syntect 高亮、查找替换、右键外部打开与监听写回）/会话恢复等改动与内嵌 `lilac-sum` 助手） | 1m29s |
| `dist/lilac.exe` | **34,631,680 bytes（33.03 MiB）** |
| 便携 zip `dist/lilac-0.1.0-windows-x64-portable.zip` | 15,032,760 bytes（14.34 MiB，含 exe + README.md） |
| SHA-256 (`lilac.exe`) | `559ca84e2ae53529066eb0673be5abd460b7c75b6af2d302991f296e80598f48` |
| PE | `PE32+ executable (GUI) x86-64, for MS Windows, 11 sections`（`windows_subsystem = "windows"`，无控制台窗口） |
| 导入 DLL | 全部为 Windows 系统 DLL（kernel32/user32/gdi32/d3d11/dxgi/dwrite/dcomp/dwmapi/comctl32/ole32/crypt32/secur32/ws2_32/msvcrt 等），无 MinGW 运行库 DLL |

Linux 对照：release 单文件 `lilac` 49,390,984 bytes（stripped，含 wgpu/Vulkan/X11/Wayland/字体栈），便携 tar.gz 20 MB。Windows 版因直接使用系统 DirectWrite/Direct3D 且无 Wayland/X11 依赖，体积更小。

> 注：`dist/lilac.exe` 仍未在真实 Windows 主机上运行验证（本机为无显示 Linux），首次在 Windows 运行请按 §4 排错；正式发布请使用原生 Windows MSVC 构建并签名。
