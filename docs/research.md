# PuTTY + WinSCP 现代化融合客户端：方案调研

> 调研日期：2026-12-16　状态：调研阶段（尚未写业务代码）
> 目标：小体积、GPUI + Rust、白紫现代界面，接替 WinSCP 大部分功能 + PuTTY 终端能力。

---

## 0. 结论摘要（TL;DR）

1. **路线可行，且 2026 年底生态已经成熟**：GPUI 官方 crate 已发布（`gpui 0.3.0`，2026-12），`gpui-kit 1.0.0` / `gpui-component 1.0.0` 提供 75+ 组件、Dock、虚拟列表、主题系统；`russh 0.66` 已是功能完整的纯 Rust SSH（含后量子混合 KEX、strict-kex、OpenSSH 证书、agent forwarding、PPK、Pageant）；`alacritty_terminal 0.26` 是三家同类产品共用的 VT 内核。
2. **已有“几乎就是需求描述”的参照实现**：
   - **ShellRS**（GPL-3.0，桌面端约 16.3 万行 + 核心库约 6.7 万行）：GPUI + russh + alacritty_terminal，Xshell 式主机树 + WinSCP 式双栏 SFTP + 分段/断点续传 + SOCKS5/HTTP 代理 + 跳板 + 端口转发。发布包体积：Linux AppImage **29.3 MB**、Linux 便携包 31.4 MB、macOS zip 22.7 MB、Windows 便携 zip 26.4 MB、Windows 安装包约 20–21 MB（官网近期版本）。
   - **Oryxis**（AGPL-3.0，iced + wgpu）：**本地加密保险库**（SQLite + Argon2id + ChaCha20-Poly1305 逐字段加密、可选主密码、钥匙串/生物识别解锁、空闲自动锁定）、SOCKS/HTTP/ProxyCommand、SFTP、FIDO2 安全密钥。
   - **tty7**（Apache-2.0，GPUI + alacritty_terminal + russh）：把 GPUI 终端做到产品级，并特意适配了 OpenCode 等编码代理（识别、通知、主题、IME、OSC 52、复制粘贴）。
3. **推荐方案：自建精简 GPUI 应用**，站在成熟 crate 上（`gpui-kit 1.0` + `russh 0.66` + `russh-sftp 4.0` + `alacritty_terminal 0.26` + SQLite + 自研加密保险库），**不要直接 fork ShellRS 桌面端**（GPL 传染 + 24 万行体量 + 功能面太宽）；但可以**复用 ShellRS 以 MIT 许可发布的核心库**（`shellrs-ssh`、`shellrs-hosts` 等，见 §2.1）来大幅缩短 SSH/SFTP 核心开发时间。
4. **体积预期**：精简版单文件 **约 15–25 MB**（不含本地终端 ConPTY 等可选组件），比 Electron 路线（Termius 安装后 559 MB，Tabby 通常 150 MB+）小一个数量级；与 ShellRS（功能多得多）同量级或更小。
5. **主要风险**：
   - GPUI 的 **Windows 后端**（DirectX 11）虽已随 Zed 发布稳定版并被 ShellRS 用于 Windows 构建，但截至 2026-11/12 仍有窗口、字体、IME、缩放类 issue；需要从第一天就在 Windows 上做真机回归。
   - GPUI 仍在 0.x/快速演进，依赖 `gpui-kit` 锁定版本可降低 API 震荡；Linux 需要 Vulkan（可用 Mesa lavapipe 软件渲染兜底），无 GPU 的远程桌面/虚拟机环境要专门验证。
   - 终端渲染/输入层（选择、复制、IME、Kitty 键盘协议、OSC 52）需要自己实现约 3–5k 行，是工作量最大的部分（可参考 ShellRS 与 tty7 的做法，注意许可证）。
   - “本地持久化加密”在 ShellRS 中只做了系统钥匙串；要支持便携/无钥匙串环境，需要自己实现 **信封加密保险库**（Oryxis 的设计可直接借鉴）。

---

## 1. 需求 → 实现映射

| 需求 | 推荐实现 | 备注 |
|---|---|---|
| 保存多个连接、密钥、密码 | SQLite 存主机/分组/凭据元数据；秘密进加密保险库或系统钥匙串（见 §5.5） | 支持密码、私钥（OpenSSH/PEM/PPK v2/v3）、口令、SSH Agent；共享凭据供多主机复用 |
| 打开 SSH 连接窗口，自动传递密码/密钥 | `russh` + 独立 PTY channel + `alacritty_terminal` 渲染；连接时按 `none → publickey(agent/已存密钥) → password/keyboard-interactive(自动填已存密码/TOTP)` 顺序自动认证；可选 agent forwarding | 无保存密码时弹窗询问，可选“记住到此标签（仅内存）”；主机密钥 TOFU + known_hosts 校验 |
| 分段传输文件 | SFTP 分块流水线：32 KiB/块 × 16 个在途请求；多文件并行（默认 3）；`.filepart` 临时文件 + journal 断点续传；进度/速度/ETA；冲突策略 | 实测 `russh-sftp` 16 并发可达 257 MiB/s 上传 / 203 MiB/s 下载（回环）；WinSCP 风格双栏 UI + 传输队列 |
| 配置 SOCKS 连接代理 | ① 上游代理：SOCKS5（RFC 1928/1929，域名交给代理解析防 DNS 泄漏）或 HTTP CONNECT，接入 `russh::client::connect_stream`；② 动态转发 `-D`：本地 SOCKS5 服务，经 SSH `direct-tcpip` 转发 | 可与跳板链组合；另支持 `ProxyCommand`、`ProxyJump` |
| 现代化界面，白紫风格 | `gpui-kit` / `gpui-component` + 自定义主题 JSON / `Theme::update` 覆盖语义色 token；Lucide 图标；Dock 分屏/标签 | 见 §5.6 配色与布局 |
| 本地持久化加密 | 信封加密：随机 256-bit DEK；DEK 由 OS 钥匙串包裹（默认便捷解锁）和/或 Argon2id(主密码) 包裹（回退/便携）；每个秘密用 XChaCha20-Poly1305 单独加密，带 AAD | 忘密码不可恢复；自动锁定 + `zeroize`；不把明文秘密写入 SQLite/日志 |
| SSH 现代特性 | `russh 0.66`：chacha20-poly1305、aes-gcm、aes-ctr、ETM MAC、curve25519、**ML-KEM 后量子混合 KEX**、**ML-DSA 混合主机密钥**、strict-kex、ext-info、OpenSSH 证书、`server-sig-algs`、agent forwarding、PPK、Pageant | FIDO2 `sk-*` 密钥不在 russh 0.66 原生支持范围（Oryxis 自研）；后续可通过 agent 或自行实现 |
| 支持 opencode 复制和现代 TUI | 真彩色、SGR 鼠标、括号粘贴、**OSC 52（OnlyCopy）**、**Kitty 键盘协议**（Esc/Enter/Tab/Backspace/Space/带修饰字符，Shift+Enter 换行）、同步输出（DEC 2026）、OSC 8 链接、OSC 9/777 通知、宽字符/CJK/Emoji、IME | OpenCode TUI（OpenTUI）明确要求 truecolor + SGR mouse + OSC 52，推荐 Kitty 键盘协议；见 §5.2 |
| 体积尽量小 | 仅启用需要的 `gpui-kit` feature；release：`lto="thin"/"fat"`、`codegen-units=1`、`strip=true`、`panic="abort"`、`opt-level="z"/"s"`；crypto 后端用 `ring` 精简；避免内置重型资源 | 预期 15–25 MB；Tauri 更小（3–10 MB）但依赖系统 WebView 且不是纯 GPUI |

---

## 2. 现有项目与生态调研

### 2.1 ShellRS（`since2006/shell-rs`）——最接近的完整参照

- **技术栈**：GPUI（`gpui-kit 0.12.0`，底层 `gpui-pre` 快照）、`russh 0.65`、`russh-sftp =3.0.0`、`alacritty_terminal 0.26`、`portable-pty 0.9`、`rusqlite 0.40 (bundled)`、`keyring 4`、`argon2 0.6`、`reqwest 0.13 (socks)`、Tokio。
- **代码规模**：`src/` 约 163k 行；核心库（不含手机端 `shellrs-mobile`）约 67k 行：`shellrs-ssh` 19k、`shellrs-hosts` 21k、`shellrs-sync` 13k、`shellrs-assistant` 8k、`shellrs-monitor` 5k。
- **与需求直接相关的能力**：
  - 主机树（无限分组、搜索、多选、导入 `~/.ssh/config`、Tabby、Xshell、MobaXterm、SecureCRT、electerm；导出 SSH config）。
  - 三种登录：密码 / 凭据 / 无密码（none → agent → `~/.ssh` 默认密钥）；密码登录优先尝试 keyboard-interactive（兼容堡垒机）；TOTP 自动填写；主机密钥自有 `known_hosts`。
  - 连接路线：直连 / 跳板链 / HTTP 或 SOCKS5 代理 / ProxyCommand；终端、SFTP、端口转发、CLI 全跟随。
  - 终端：`alacritty_terminal` 引擎 + 自绘 GPUI 视图；搜索、块选择、右键菜单、OSC 52 `OnlyCopy`、Kitty 键盘协议（部分 flag 1：Esc/Enter/Tab/Backspace/Space/带修饰字符）、括号粘贴、仅图片剪贴板时替按 Ctrl+V（供 Claude Code/Codex 读图）、IME、ZMODEM/XMODEM/YMODEM、录制、关键字高亮、命令片段。
  - SFTP：WinSCP Commander 风格双栏；传输队列；分块流水线（`CHUNK=32 KiB`、`MAX_IN_FLIGHT=16`、`FuturesUnordered`）；多文件并行（默认 3，可调 1–10）；≥100 KiB 的文件写 `<name>.filepart` + 恢复记录（journal，fsync），断线后 1/3/10 秒重试，重启后可续传；内置编辑器/预览；同步浏览；书签/快捷键。
  - 其他：端口转发（-L/-R/-D SOCKS5/SOCKS4）、AI 助手、外部 CLI（给 Agent 用，`shellrs hosts/exec/upload/download/sync`）、云同步、Docker/K8s/监控侧栏、Telnet/串口。
- **体积实测（v0.1.24，2026-12-16）**：
  - Linux x86_64 AppImage 29.3 MB；Linux x86_64 便携 tar.gz 31.4 MB；Linux aarch64 AppImage 28 MB；
  - macOS aarch64 app.zip 22.7 MB；macOS x86_64 app.zip 24.4 MB；
  - Windows x86_64 便携 zip 26.4 MB；官网显示 Windows 安装包约 20–21 MB。
- **许可证**：根包桌面应用 **GPL-3.0-only**；`crates/shellrs-ssh`、`shellrs-hosts`、`shellrs-sync`、`shellrs-assistant`、`shellrs-monitor`、`shellrs-mobile` 为 **MIT**（`Copyright (c) 2026 Xuz`）。
- **相对本需求的不足 / 可改进点**：
  1. 默认界面不是白紫风格；主题可换但没有现成白紫主题。
  2. 密码/口令“只进系统钥匙串”，SQLite 不存秘密；Linux 无 Secret Service 或便携场景没有自包含的主密码保险库。
  3. 不支持导入 PuTTY 会话 / WinSCP 站点（作为替代品这是迁移痛点）。
  4. 体量大（大量超出“PuTTY+WinSCP 替代”范围的功能），启动/编译成本高。
  5. 路线图自述未完成：跳板链与代理组合、HTTPS 代理、凭据/端口转发外部 CLI 等。
  6. Windows 安装包尚未代码签名。

> **可复用性**：`shellrs-ssh`（登录、known_hosts、代理握手、跳板、PTY/exec/SFTP、传输引擎、恢复日志，MIT）和 `shellrs-hosts`（模型 + SQLite + 秘密抽象，MIT）不依赖 GPUI，可直接 vendor 进新项目（保留 MIT 版权声明），把最难的 SSH/SFTP 协议与传输正确性直接继承过来，只重写 GPUI 外壳、主题、保险库与终端视图。注意版本钉死（russh 0.65 / russh-sftp 3.0.0）与升级成本。

### 2.2 Oryxis（`wilsonglasser/oryxis`）——加密保险库与安全特性的最佳参照

- **技术栈**：iced（自维护 fork，wgpu，含软件渲染回退）+ `alacritty_terminal` + `russh` + SQLite（`rusqlite`）+ Tokio；30 个 crate 的 workspace。
- **关键特性**：本地**加密保险库**（SQLite 单文件 `~/.oryxis/vault.db`；Argon2id 派生密钥 + ChaCha20-Poly1305 **逐字段**加密，每字段独立 salt/nonce；主密码可选，开启后支持生物识别/钥匙串解锁、空闲自动锁定并清零密钥）；多保险库；TOTP 自动填写；**FIDO2 安全密钥**（`sk-ssh-ed25519` / `sk-ecdsa-sha2-nistp256`，Windows Hello / Touch ID 等）；多跳跳板、SOCKS/HTTP/命令代理；双栏 GUI + 交互式 SFTP；P2P 端到端同步；MCP 服务器（给 AI Agent 用）。
- **许可证**：AGPL-3.0-or-later。v0.23.0（2026-10-29），515 stars。**适合借鉴设计，不适合直接抄代码进非 AGPL 项目。**

### 2.3 tty7（`l0ng-ai/tty7`）——GPUI 现代终端的最佳参照

- **技术栈**：GPUI + `alacritty_terminal` + `russh`（native stack，不 shell out 到 ssh）；纯 Rust；**Apache-2.0**（许可证最友好，可参考实现甚至复用代码并保留声明）。
- **关键特性**：持久会话守护进程；GPU 渲染；CJK/IME、连字可选、9 套主题 + YAML 自定义主题（solid/gradient/image）；OSC 52 复制/选择即复制（可选）、智能双击、鼠标选择、块选择（ShellRS 也有）；**明确适配 OpenCode 等编码代理**（识别 28 种 CLI、状态点、通过 OSC 通道的 hook 状态/通知/托盘、会话恢复）；SSH profiles + 系统钥匙串、SFTP 侧栏、端口转发、跳板、SOCKS5/HTTP 代理、`~/.ssh/config` 解析、GUI 认证弹窗、known_hosts 校验。
- **不足**：SFTP 是侧栏面板而非 WinSCP 双栏/队列；以终端工作台为中心，不以文件传输为中心。

### 2.4 其他同类产品（定位/许可/体积）

| 产品 | 技术栈 | 许可 | 备注 |
|---|---|---|---|
| Tabby | Electron + xterm.js | MIT | 插件生态强，体积大（Electron 级） |
| WindTerm | C++/Qt | 部分开源（已发布代码 Apache-2.0） | 功能全（SSH/Telnet/串口/SFTP/ZMODEM），更新慢，非纯开源 |
| Termius | Electron | 商业 | 安装约 559 MB（desktopinsights 实测），云账号导向 |
| Xshell / MobaXterm | 闭源 | 商业/免费增值 | 功能标杆，Windows 为主 |
| FinalShell / Electerm | Java / Electron | 免费 / MIT | 体积或体验不占优 |
| FeroSSH | Rust + russh（UI 框架未核实） | Apache-2.0 | 2026-10 出现；**从 PuTTY/KiTTY/WinSCP/MobaXterm/mRemoteNG/SecureCRT 导入会话**、FIDO2、Pageant、单 exe 免安装——可作为“迁移导入”功能参照 |
| Motty | Go + Viva | Apache-2.0 | SSH/SFTP/SCP 队列 + 端口转发 + 远程桌面，非 GPUI |

### 2.5 关键 crate 现状（2026-12-16 查询 crates.io）

| crate | 最新版 | 更新 | 许可 | 用途/备注 |
|---|---|---|---|---|
| `gpui` | 0.3.0 | 2026-12-09 | Apache-2.0 | Zed 的 GPU UI 框架（官方 crate 重新发布） |
| `gpui-kit` | 1.0.0 | 2026-12-14 | Apache-2.0 | 一站式：重导出 GPUI + `gpui-base` + `gpui-component` + 资源；默认锁定官方 GPUI 0.3.0；可选 `gpui-fast` 后端 |
| `gpui-component` | 1.0.0 | 2026-12-14 | Apache-2.0 | 75+ 组件、Dock、虚拟表格/列表、Tree、代码编辑器、主题系统（`Theme::update`、`ThemeConfig` JSON、语义 token） |
| `gpui-terminal` | 0.1.0 | 2025-12-24 | — | 第三方 GPUI 终端组件，仅 3k 下载，鼠标/回滚等未完成，**不建议依赖** |
| `russh` | 0.66.2 | 2026-12-15 | Apache-2.0 | SSH 客户端/服务端；默认 feature 含 `aws-lc-rs`、后量子 KEX（ML-KEM 混合）、ML-DSA 主机密钥、strict-kex、OpenSSH 证书、agent forwarding、PPK、Pageant；`ring` feature 为精简后端 |
| `russh-sftp` | 4.0.0 | 2026-11-21 | Apache-2.0 | SFTP v3 客户端/服务端；3.0 起读请求流水线优化；4.0 句柄改为 `SftpHandle` 字节类型；扩展 `limits`/`fsync`/`posix-rename`/`statvfs` 等 |
| `alacritty_terminal` | 0.26.0 | 2026-04-06 | Apache-2.0 | 终端核心（VTE 解析、Term、Selection、Search、`Osc52::OnlyCopy`）；三家同类产品都在用 |
| `portable-pty` | 0.9.0 | 2025-02-11 | MIT | 本地 PTY（若做本地终端；SSH-only 可不需要） |
| `keyring` | 4.2.0 | 2026-08-29 | MIT/Apache-2.0 | 系统钥匙串：默认 v1 = Apple Keychain + Windows Credential Manager + zbus Secret Service；可选 keyutils 等 |
| `rusqlite` | 0.44.0 | 2026-12-10 | MIT | SQLite（`bundled`）；可选 `bundled-sqlcipher` 全库加密 |
| `argon2` | 0.6.0 | 2026-08-27 | MIT/Apache-2.0 | Argon2id KDF（ShellRS 0.6 也用它做应用锁） |
| `chacha20poly1305` | 0.11.0 | 2026-08-05 | MIT/Apache-2.0 | XChaCha20-Poly1305 / ChaCha20-Poly1305 AEAD |
| `age` | 0.13.0 | 2026-12-01 | MIT/Apache-2.0 | 文件级加密备选 |
| `tokio-socks` | 0.5.3 | 2026-05-29 | MIT | 上游 SOCKS5 客户端（也可手写约 150 行） |

---

## 3. 候选方案对比

| 维度 | **A. 自建精简 GPUI 应用（推荐）** | B. Fork ShellRS 桌面端 | C. iced 路线（Oryxis 风格） | D. Tauri 2 / Electron |
|---|---|---|---|---|
| 体积 | 15–25 MB（估） | 20–31 MB（现状） | 约 15–30 MB（估） | Tauri 3–10 MB + 系统 WebView；Electron 150 MB+ |
| 开发速度 | 中（2–3 个月；复用 `shellrs-ssh` 可显著加速） | 快（改主题 + 裁剪 + 加保险库约数周） | 中 | 快（Web 前端） |
| 许可 | 自选（MIT/Apache 或 GPL） | **必须 GPL-3.0**（桌面端） | 若 fork Oryxis 则 **AGPL** | 自选 |
| 白紫 UI 定制 | 完全可控 | 需改大量默认样式/组件 | 可控 | 最易 |
| 终端现代特性 | 需自建视图（可参考 ShellRS/tty7） | 已具备（较完整） | Oryxis/tty7 可参考 | xterm.js 成熟 |
| 加密保险库 | 自研（Oryxis 设计参考） | 需新增 | Oryxis 已有 | 自研 |
| 跨平台风险 | GPUI Windows 需早验证；Linux 需 Vulkan | 同上（已发 Windows 版但未签名） | iced/wgpu 有软件渲染回退，Windows 更稳 | 最稳 |
| 功能纯净度 | 只做需要的 | 需删大量无关功能（AI/云同步/Docker/K8s/手机） | 中 | 中 |

**建议**：走 **A**，并采用 **A+ 混合策略**：GPUI 外壳 + 终端视图 + 保险库自研，SSH/SFTP 核心优先评估直接 vendor `shellrs-ssh`（MIT，19k 行，已含分块流水线、续传 journal、代理握手、跳板、known_hosts）；如果团队更看重最快落地且能接受 GPL，则 B 是低风险备选（把 ShellRS 改造成白紫主题 + 加主密码保险库 + 去掉不需要的模块）。

---

## 4. 推荐架构

### 4.1 技术栈

| 层 | 选型 |
|---|---|
| UI | `gpui-kit 1.0`（GPUI 0.3.0 + gpui-component 1.0）+ Lucide 图标 + 自定义白紫主题 |
| 终端内核 | `alacritty_terminal 0.26` + 自研 GPUI 终端视图/输入编码/快照 |
| SSH | `russh 0.66`（首选 `ring` 后端减体积，或 `aws-lc-rs` 保留完整默认算法；按需裁剪 feature） |
| SFTP | `russh-sftp 4.0`（或复用 `shellrs-ssh` 的 SFTP 引擎 + `russh-sftp 3.0.1`） |
| 异步运行时 | Tokio（专用多线程 runtime；UI 线程绝不阻塞） |
| 持久化 | SQLite（`rusqlite` bundled）+ 加密保险库；`keyring 4`；`argon2 0.6`；`chacha20poly1305`；`zeroize`；`secrecy`（可选） |
| 代理 | 自研 SOCKS5/HTTP CONNECT 握手（或 `tokio-socks`）；`-D` 本地 SOCKS5（`fast-socks5` 或自研） |
| 其他 | `serde`/`serde_json`、`uuid`、`dirs`、`sha2`、`base64`、`zeroize`、`rust-i18n`（中英日）、`tracing`（日志脱敏） |

### 4.2 模块划分（建议 workspace）

```
src/                 # 桌面应用：GPUI 视图、主题、动作、快捷键、i18n
crates/core-ssh/     # 连接、路线（代理/跳板/ProxyCommand）、认证、known_hosts、PTY/exec/SFTP 通道（可 vendor shellrs-ssh）
crates/core-vault/   # SQLite 模型、信封加密、钥匙串、自动锁定、导入导出
crates/core-sftp/    # 传输队列、分块流水线、续传 journal、进度计量（或复用 shellrs-ssh 的 sftp 模块）
crates/terminal/     # alacritty_terminal 包装、解析线程、快照、Kitty/OSC52/鼠标/选择/搜索
crates/forward/      # 可选：-L/-R/-D 端口转发
crates/cli/          # 可选：供 OpenCode/Claude Code 等 Agent 调用的本地 CLI（学 ShellRS，不暴露秘密）
```

### 4.3 线程/数据流

```
┌────────────────────── GPUI 主线程（渲染/输入） ──────────────────────┐
│ 侧栏：主机树 / 凭据 / 代理       标签页：TerminalView / SftpView       │
│ gpui-kit Dock + gpui-component + 白紫主题                              │
└──────────▲───────────────────────────────────┬────────────────────────┘
   快照/事件 (async-channel)                    │ 命令 (Entity update / channel)
┌──────────┴──────────────┐        ┌────────────▼─────────────────────────┐
│ 终端解析线程             │        │ Tokio runtime                        │
│ alacritty_terminal Term  │◄─PTY──►│ russh: 连接/认证/通道/代理/跳板       │
│ 快照、输入编码、OSC52    │        │ SFTP worker: 分块/并行/续传/队列      │
└─────────────────────────┘        │ 端口转发（可选）                      │
                                   └────────────┬─────────────────────────┘
┌───────────────────────── 后台阻塞线程 ─────────▼─────────────────────────┐
│ 保险库：SQLite + AEAD 解密 + keyring 调用（可能弹系统解锁框）             │
└──────────────────────────────────────────────────────────────────────────┘
```

原则：
- UI 线程不做网络、磁盘、钥匙串、KDF 计算；主机登录快照在后台解析好再交给连接任务。
- 终端解析线程独占 `Term`，GPUI 视图只读不可变快照（ShellRS 的做法）；键盘/粘贴/鼠标事件经 channel 送入。
- SFTP 队列状态集中在一个 worker，UI 只订阅进度事件；取消用 `CancellationToken` 贯穿。

---

## 5. 关键子系统设计

### 5.1 SSH 与自动认证（“打开 SSH 自动传递密码密钥”）

1. **连接路线解析**：主机 →（代理 SOCKS5/HTTP CONNECT 或 ProxyCommand）→ TCP 连接首跳 → 依次 `channel_open_direct_tcpip` 穿过跳板链 → `russh::client::connect_stream` 到目标。注意：本机代理只作用于第一跳（后续跳由前一跳服务器去连）。
2. **握手与主机密钥**：`Handler::check_server_key` 对照自有 `known_hosts`（不污染 `~/.ssh/known_hosts`）；未知主机弹指纹确认（显示 SHA256 指纹与密钥类型）；变更的主机密钥强警告并要求确认。
3. **认证顺序**（`russh` 支持 password / publickey / keyboard-interactive / none）：
   - `none` → 尝试 SSH Agent（Unix `SSH_AUTH_SOCK`；Windows OpenSSH agent / Pageant）→ `~/.ssh` 默认密钥（可选）。
   - 保存的凭据：私钥（解密口令后 `publickey` 签名）；密码：优先尝试 `keyboard-interactive`（很多堡垒机只接受它），再 `password`；支持按问题文本匹配自动提交 TOTP（可选）。
   - 无保存秘密时在连接页内联提示（不把密码回显进终端）；可选“仅本标签内存记住”，绝不落盘；支持“记住到保险库”。
4. **会话**：`request_pty("xterm-256color", cols, rows, pixel)` + `request_shell`；窗口 resize 用 `window_change`；keepalive/超时；断线重连（1/3/10 秒退避，可配置）。
5. **SSH 算法**：`russh 0.66` 默认现代算法已足够（含后量子混合 `mlkem768x25519-sha256`、strict-kex）。为兼容老设备，提供按主机的“允许旧算法”（CBC、SHA-1 KEX 放列表末尾，仅该主机生效）。可选项：FIDO2 `sk-*` 若要支持需自己接安全密钥签名（Oryxis 已实现，可参考思路；工作量中等，建议后续再加）。
6. **凭据管理**：密码、带口令私钥、SSH Agent 三类共享凭据（多主机复用）；私钥可导入文件/粘贴/现场生成 Ed25519 或 RSA 4096；**支持读取 PuTTY `.ppk`（v2/v3）**——`russh::keys::PrivateKey::from_ppk` 已支持；`SSH_AUTH_SOCK` 与 Pageant 由 `russh` 支持。
7. **连接日志**：按标签记录路线、服务器版本、协商算法、主机密钥、认证方法与每步结果（类似 `ssh -v` / PuTTY Event Log），永不记录秘密，便于排障。

### 5.2 终端与现代 TUI（opencode 复制/粘贴/界面）

**为什么 opencode 特殊**：OpenCode 的 TUI 基于 OpenTUI：要求/使用 24-bit 真彩、SGR 鼠标事件、**OSC 52 复制**（SSH/tmux 下靠它把远端复制内容写进本地剪贴板，并做 tmux passthrough 包装）、**Kitty 键盘协议**（`useKittyKeyboard: {}`；Shift+Enter 换行、带修饰键编码）、默认“选择即复制”（非 Windows）、仅图片剪贴板时通过 Ctrl+V 触发读取图片。已知痛点：本地同时写原生剪贴板 + OSC 52 会造成竞态（Ghostty 缓存问题）；SSH 远端图片粘贴依赖 Kitty clipboard OSC 5522（尚未在 opencode 实现）。

**终端内核选型**：`alacritty_terminal 0.26`（VTE 解析、网格、选择、搜索、模式标志、`Osc52` 策略、事件回调）。GPUI 侧自研：
- **渲染**：从 `Term` 取可见区单元格快照（字符、前景/背景、Flags、选中、超链接）→ GPUI 文本/shaping（cosmic-text 已由 GPUI 带入）绘制；支持 256 色/真彩、粗体、斜体、下划线样式、光标形状与闪烁、宽字符 CJK、Emoji、Dock 分屏。
- **OSC 52**：配置 `Osc52::OnlyCopy`（允许远端写本地剪贴板，**拒绝远端读取剪贴板**，防数据外泄）；处理 `Event::PtyWrite` 回写终端查询应答（DA/DSR 等）；可加大小上限与可选提示。
- **Kitty 键盘协议**：把程序启用的 flag 存在 `TermMode`；按键编码时（参考 ShellRS `encode_kitty_key`）对 Esc/Enter/Tab/Backspace/Space 及带修饰的字符输出 `CSI code ; modifiers u`；至少保证 Shift+Enter、Ctrl/Alt 组合、Esc、Ctrl+C 在 opencode/Claude Code 中正确；未启用的程序保持旧编码。
- **粘贴**：区分剪贴板纯文本与仅图片；多行文本使用括号粘贴（bracketed paste，模式 2004）；文本为空但剪贴板有图片时按终端当前键盘模式发 Ctrl+V（本地运行 Claude Code/Codex/opencode 可读图）；可选行/字符延迟（给串口/设备）；粘贴后显示提示。
- **复制**：鼠标拖选（字符/词/行/块选择）、双击选词、三击选行、Shift+点击扩展、右键菜单复制；快捷键：macOS `⌘C/⌘V`，Windows/Linux `Ctrl+Shift+C/V`（`Ctrl+C` 留给 shell）、`Shift+Insert` 粘贴；自动复制可选（默认关）。
- **鼠标**：SGR 1006 上报（点击/释放/滚轮/拖动）；应用开启鼠标追踪时右键/中键发给应用（Shift+右键弹本应用菜单）；关闭时滚轮回滚、可选中复制。
- **其他现代能力**：alt screen、synchronized output（DEC 2026，防闪烁）、focus reporting、OSC 8 超链接（Ctrl+点击打开，ShellRS 已做）、OSC 9/777 通知 + 托盘/响铃、括号粘贴、IME 预编辑（Linux X11 下 fcitx4/5 需注意，ShellRS 曾给 gpui-pre-linux 打补丁）、搜索（smart case）、回滚、字号快捷键 `⌘=/⌘-/⌘0`、Unicode 宽度（`unicode-width`）。
- **不支持/暂不需要**：Sixel / Kitty 图形协议（`alacritty_terminal` 不支持，opencode/编码代理不需要）；OSC 5522 可列后续增强。
- **验收**：真实 SSH 到 Linux 主机运行 `opencode`、`claude`、`vim`、`htop`、`tmux`，验证复制（OSC 52 到本机剪贴板）、粘贴多行不误执行、Shift+Enter 换行、鼠标滚动/点击、中文输入、窗口 resize 重绘无残影。

### 5.3 SFTP 分段传输与断点续传

- **分块流水线**：`CHUNK = 32 KiB`，`MAX_IN_FLIGHT = 16`（并发 `RawSftpSession::write/read(offset, data)`；`russh-sftp 3.0+` 内部支持请求流水线/流控）；连接 `Config { nodelay: true }`；协商 `limits@openssh.com` 拿服务端最大包长/并发上限，动态调块大小。
- **多文件并行**：同一批内默认同时 3 个文件（1–10 可调），共用一个 SFTP 会话（堡垒机友好，不额外登录）；目录内文件等目录创建完成。
- **断点续传**：≥100 KiB 的文件先写 `<name>.filepart`，配套恢复记录（源/目标路径、大小、mtime、主机密钥指纹、已传偏移，fsync 落盘）；断线按 1/3/10 秒重试并校验记录；重启后询问“继续/重新开始/跳过”；完成后原子改名（`posix-rename@openssh.com` 可用时）；下载同理写本地 `.filepart` 并按远端大小/mtime 校验。
- **UI 队列**：WinSCP 风格底部传输队列（批次排队、每文件进度、总进度、速度、剩余时间、暂停/取消/重试/清空）；小文件并行；冲突询问（覆盖/跳过/全部覆盖/重命名/续传）；保留权限位；符号链接不跟随（除显式操作）。
- **性能优化（可选后续）**：海量小文件可在服务端 `tar` 打包流式传输（需 shell，类似 iFreeSftp），或提高并发；首版不必做。
- **目录操作**：新建/重命名/删除（本地删除进回收站）/递归上传下载/修改权限（3×3 位 + 八进制，可递归）/符号链接/属性；远程与本地双栏、拖放、书签、同步浏览、WinSCP 快捷键（F5 刷新/复制、F2 重命名、F7 新建目录、F8 删除等）。
- **内置编辑器/预览（可选）**：双击文本用内置编辑器（syntect/tree-sitter 高亮）+ 保存回写、外部程序打开并回传、图片/Markdown 预览。首版可先做“外部编辑器打开 + 保存回传”，减体积。

### 5.4 SOCKS 代理与转发

- **上游代理（访问 SSH 服务器）**：
  - SOCKS5：问候（no-auth 0x00 / 用户名密码 0x02）→ RFC 1929 认证 → `CONNECT`（地址类型选 `DOMAINNAME(0x03)`，让代理端解析域名，避免本机 DNS 泄漏；IP 则用 IPv4/IPv6）→ 解析应答码 0x00–0x08 映射为清晰错误（拒绝/不可达/超时/认证失败…）；全程超时与零化临时凭据。
  - HTTP CONNECT：`CONNECT host:port HTTP/1.1` + `Proxy-Authorization: Basic`，逐字节读到 `\r\n\r\n`（避免多读走隧道后的数据）。
  - 实现约 150–250 行（ShellRS `proxy.rs` 575 行含测试），也可用 `tokio-socks`；域名、IPv6、认证、错误文案要覆盖测试。
- **动态转发 `-D`（把本机变成 SOCKS5 代理）**：本地 `TcpListener` 接受 SOCKS5 握手 → 每连接 `channel_open_direct_tcpip(host, port, "127.0.0.1", 0)` → `copy_bidirectional`；支持可选本地认证/仅监听 127.0.0.1；可选 `-L`/`-R` 一并做。
- **组合**：跳板链 + 首跳上游代理/ProxyCommand；ShellRS 路线图里“跳板链 + 代理组合”和 HTTPS 代理还没做，我们应从设计上支持。
- **应用自身网络请求**（更新检查等）的代理可独立设置（系统/直连/手动 HTTP/SOCKS5）。

### 5.5 本地加密持久化（保险库）

**威胁模型**：防设备丢失/被他人读取磁盘文件/云同步泄漏；不防已控制当前用户会话的恶意软件（但用 OS 钥匙串/生物识别可提高门槛）。

**推荐：信封加密 + SQLite 元数据**

```
随机 DEK (32 字节)
  ├─ keychain_wrap  = AEAD(KeychainKey, DEK)                  # 默认便捷解锁（OS 钥匙串保存）
  └─ password_wrap  = AEAD(Argon2id(pw, salt, m,t,p), DEK)    # 可选主密码/便携回退
每条秘密: ciphertext = XChaCha20-Poly1305(DEK, nonce(24B随机), plaintext, AAD = vault_id|owner|field)
```

- **数据库**：`vault.db`（SQLite WAL，文件权限 0600）存非秘密结构：主机、分组、已知主机、设置、凭据元数据（名称、用户名、公钥、算法、密钥来源）、转发规则、传输完成记录；**秘密单独存 `secrets` 表**（`id, owner_kind, owner_id, field, nonce, ciphertext, key_version, updated_at`），即便库被读取也不泄露明文。
- **KDF**：Argon2id（建议 m=64 MiB, t=3, p=1，目标解锁 100–300 ms，参数随记录版本保存以便升级）；失败尝试节流。
- **解锁体验**：
  - 默认：启动用 OS 钥匙串里的包裹密钥自动解锁（Windows Credential Manager / macOS Keychain / Linux Secret Service）；手动“锁定”或空闲超时（如 15 分钟）自动锁定并 `zeroize` 内存中的 DEK/明文。
  - 可选主密码：开启后每次启动/锁定后输入；可用主密码包裹的 DEK 替代钥匙串（便携 U 盘/无钥匙串的 Linux）。修改主密码只需用新 KEK 重新包裹 DEK，无需重加密全部秘密。
  - 生物识别/Windows Hello/Touch ID 可后续通过平台 API 包裹钥匙做“存在性解锁”。
  - 忘记主密码不可恢复（明确提示 + 提供加密备份导出）。
- **私钥**：加密后存 DB blob 或保险库目录；导入的 `.ppk` / OpenSSH 私钥可保留原口令（口令作为秘密单独保存），不修改用户原文件。主密码开启时，无口令私钥也受 DEK 保护。
- **防泄漏**：不派生 `Debug` 打印秘密；日志/错误信息脱敏；内存用 `Zeroizing`/`zeroize`；剪贴板复制密码后定时清空（可选）；锁定/退出清理；导出仅导出密文或要求重新认证，导入导出带版本号与校验。
- **密钥轮换/备份**：`key_version` 支持重新包裹/轮换 DEK；数据库迁移备份；支持加密导出文件（如用主密码导出的 `.vault` 包）。
- **备选方案对比**：

| 方案 | 优点 | 缺点 | 结论 |
|---|---|---|---|
| 仅系统钥匙串（ShellRS） | 最简单；系统级保护；无主密码负担 | Linux 无 Secret Service/无头/便携不可用；每台设备独立；Windows 凭据有大小限制（大私钥需另存文件） | 不够，需回退 |
| **信封加密 + SQLite（推荐）** | 纯 Rust 小依赖；每字段加密；可便携；钥匙串与主密码双通道；可自动锁定/轮换 | 需自己实现并严格测试；忘密码不可恢复 | **采用** |
| `age` 加密整文件 | 极简、格式成熟 | 每次保存全量重写、易冲突；无法按字段/记录解锁；不便增量 | 可作导出格式 |
| SQLCipher（`rusqlite` bundled-sqlcipher） | 整库透明加密，SQL 无需改 | 引入 C/OpenSSL 或额外构建、体积更大；密钥仍以明文存在于进程内存；无法只保护部分数据 | 可选，不作首选 |

### 5.6 白紫主题与界面

`gpui-kit`/`gpui-component` 的主题由 `Theme` 全局状态控制（`Theme::update` / `Theme::change`，支持 JSON `ThemeConfig` 与语义 token：background/foreground/surface/primary/secondary/muted/accent/destructive/border/input/ring/selection，以及 radius/spacing/typography/shadow）。建议做一套内置“Lavender Light”（默认）与“Lavender Dark”。

**Lavender Light 配色草案**：

| Token | 色值 | 用途 |
|---|---|---|
| background | `#FAF8FF` | 窗口底色（微紫白） |
| surface / popover | `#FFFFFF` | 卡片、弹窗、输入框底 |
| muted / secondary | `#F3EFFF` | 侧栏、次级按钮、悬停底 |
| foreground | `#1E1A2E` | 主文字 |
| muted_foreground | `#6B6580` | 次要文字、占位符 |
| primary | `#6D4AFF` | 主按钮、选中指示、焦点 |
| primary (hover/active) | `#5B38EB` / `#4C2CD6` | 悬停/按下 |
| primary_foreground | `#FFFFFF` | 主色上的文字 |
| accent | `#EDE7FF` | 选中行、标签页高亮底 |
| accent_foreground | `#4B2FC8` | 强调文字 |
| border / input | `#E6DFF7` / `#DDD4F2` | 分隔线、输入框边 |
| ring | `#8B6CFF` | 焦点环 |
| selection | `#DCD1FF`（或主色 25% 透明） | 文本选区 |
| success / warning / danger | `#22A06B` / `#E08A1E` / `#DC4C64` | 状态 |

- 圆角 8–10px，间距 4/8/12/16，阴影柔和偏紫；图标用 gpui-kit 内置 Lucide；界面字体 Inter / PingFang SC / Microsoft YaHei UI / Noto Sans CJK，终端字体 JetBrains Mono / Maple Mono / Cascadia Code + CJK 回退。
- 终端配色：浅色终端背景 `#FCFAFF`、前景 `#2A2440`、光标 `#6D4AFF`、选区 `#E2D9FF`；ANSI 红 `#D6455D`、绿 `#2E9E6B`、黄 `#C7831A`、蓝 `#4B6BFB`、品红 `#A24BD8`、青 `#1E9AA8`。可另配深紫终端主题（`#17131F` 底 / `#9B7DFF` 主色）供用户自选，但默认界面浅色白紫。
- **布局**：左侧栏（主机树/凭据/代理分段切换 + 搜索 + 新建）｜顶部标签栏（终端、SFTP、设置；支持拖拽分屏，gpui-kit Dock）｜终端视图（状态栏：连接延迟、编码、终端尺寸、缩放）｜SFTP 视图（WinSCP Commander 双栏 + 底部传输队列）｜命令面板/快速连接（`Ctrl+P` / `⌘P`）。空状态页：最近连接 + 快速连接输入框 + 新建主机。
- **快捷键**（Windows/Linux 避让 shell 的 Ctrl+字母，用 Ctrl+Shift+字母，沿用 ShellRS/Windows Terminal 习惯）：macOS `⌘N/⌘T/⌘W/⌘C/⌘V/⌘F/⌘⇧S(SFTP)/⌘P`；其他平台 `Ctrl+Shift+N/T/W/C/V/F/S/P`；SFTP 用 WinSCP 习惯 F5/F2/F7/F8/Delete。
- 交互细节：主机树支持分组、搜索、多选、右键菜单（连接/打开 SFTP/复制地址/编辑/删除）；连接对话框（地址、端口、用户、认证三选一、连接方式：直连/跳板/代理/ProxyCommand、高级折叠：编码、退格、TOTP、登录后命令、旧算法、保活）；首次连接主机指纹确认页；凭据管理页（密码/密钥/Agent，密钥生成与公钥一键复制）。

### 5.7 体积与平台

- **已有实测/第三方基准**：
  - ShellRS（功能远多于本项目）：Linux AppImage 29.3 MB、Windows 便携 zip 26.4 MB / 安装包约 20–21 MB、macOS zip 22.7 MB；release 配置为 `lto="thin"`, `codegen-units=1`, `strip=true`。
  - 第三方 GPUI 基准：hello-world 裸二进制约 5.0 MiB（strip 后 4.3 MiB）；带 gpui-component 的应用约 12 MB（社区数据，供参考）。
  - Electron/Termius：安装后约 559 MB；Tabby 属 Electron 级（150 MB+）。
  - Tauri 2 基准：约 8 MB 裸二进制（strip 6.4 MB），但依赖系统 WebView（Linux WebKitGTK）。
- **压缩体积的手段**：
  1. `gpui-kit` 只开必要 feature：不要 `tree-sitter`/编辑器/浏览器/Markdown/图表/webview/JS shell；不要内置整套 emoji/字体（按需）。
  2. `[profile.release]`：`lto = "fat"`（或 thin 先测）、`codegen-units = 1`、`strip = true`、`panic = "abort"`、`opt-level = "z"`（若性能可接受）或 `"s"`；必要时 nightly `build-std` 进一步减小。
  3. crypto：`russh` 用 `default-features = false` + `ring` + 所需算法（保留 chacha20-poly1305/aes-gcm/aes-ctr、curve25519、ed25519/rsa/ecdsa、key-encryption、strict-kex 等）；后量子 ML-KEM/ML-DSA 可按需开启（默认带入会增加代码体积与编译依赖）。`aws-lc-rs` 需要 cmake/clang 且产物体积更大。
  4. 避免 `reqwest`/`rustls` 进主程序（自动更新可单独 feature 或只做手动检查）；SQLite bundled 约 1–2 MB，可接受。
  5. 不推荐 UPX 压缩 Windows exe（杀软误报、内存解压风险）。
  6. 可选把编辑器/预览/AI 等做成按需下载的签名插件（Oryxis 思路），核心保持精简。
- **平台支持矩阵**：
  - macOS：Metal，最成熟。
  - Windows：DirectX 11 + DirectWrite；Zed 已发稳定版、ShellRS 已发 Windows 版，但 GPUI Windows 在 2026-11/12 仍有窗口/字体/IME/材质类 issue；**必须从 PoC 阶段就在 Windows 10/11 真机测试**（含 RDP/虚拟机）。Windows 便携版不需要本地终端，因此不需要 ConPTY/OpenConsole。
  - Linux：Vulkan（X11 + Wayland），需要 `libx11/xcb`、`wayland`、`xkbcommon`、`vulkan`、`fontconfig`、`freetype`、`dbus`、`openssl` 等开发包；无 GPU 环境用 Mesa lavapipe。当前开发机为无显示器的 Ubuntu 24.04，未安装上述开发包，跑 UI 需要装依赖并配 Xvfb + lavapipe 或换桌面环境。
- **预期体积**：精简 SSH+SFTP+终端 15–25 MB（取决于是否内置字体/编辑器/多语言）；需 PoC 实测后收敛目标。

### 5.8 从 PuTTY / WinSCP 迁移（替代品的关键卖点）

- **PuTTY**：Windows 注册表 `HKCU\Software\SimonTatham\PuTTY\Sessions`（或 `.reg` 导出），Linux/macOS `~/.putty/sessions`；读取 HostName/PortNumber/UserName/PublicKeyFile/Proxy*/PortForwardings 等。`.ppk` 可直接由 `russh::keys::PrivateKey::from_ppk` 导入（v2/v3，带口令）。
- **WinSCP**：`WinSCP.ini` 的 `[Sessions\…]` 段，或注册表 `HKCU\Software\Martin Prikryl\WinSCP 2\Sessions`；可导入主机/端口/用户/密钥路径/代理；已保存密码（旧式可逆加密或主密码保护）是否导入需谨慎设计（建议默认不导入，或导入时强制用户确认并立即重新加密）。
- **OpenSSH**：`~/.ssh/config`（Host/HostName/Port/User/IdentityFile/ProxyJump/ProxyCommand/ForwardAgent）、`known_hosts`（直接信任已有主机指纹，减少重新确认）。
- 也可支持 Tabby（`config.yaml`）、Xshell（`.xsh`）、Electerm 导出 JSON（ShellRS 已实现，可参考其导入映射）。
- 导出：OpenSSH config（不含密码），便于与 CLI/VS Code Remote-SSH 互通。

---

## 6. 风险与缓解

| 风险 | 影响 | 缓解 |
|---|---|---|
| GPUI Windows 后端缺陷（字体渲染、IME、窗口生命周期、RDP/虚拟机） | 高（Windows 是 PuTTY/WinSCP 主战场） | PoC 第一周在 Windows 10/11 真机 + RDP 验证核心路径；锁定 `gpui-kit` 版本；必要时回退 iced（wgpu 有软件渲染）或接受 ShellRS 上游修复节奏 |
| GPUI API 快速变动 / gpui 发布长期停滞后重新发布 | 中 | 只依赖 `gpui-kit` 门面；业务层与 GPUI 解耦（core crates 不依赖 GPUI）；锁定 Cargo.lock 并定期升级 |
| Linux 无 Vulkan/无 GPU 环境不可用 | 中 | 提供 lavapipe 检测与文档；测试 Xvfb+lavapipe；错误提示明确 |
| 自研终端视图缺陷（选择/IME/Kitty/OSC52/性能） | 高 | 以 `alacritty_terminal` 为内核；参考 ShellRS（架构/行为，不抄 GPL 代码）与 tty7（Apache-2.0）；用 opencode/claude/vim/htop/tmux/中文输入做回归清单 |
| 加密保险库设计/实现错误 | 高 | 严格信封加密（随机 nonce、AAD、版本化）；主密码 Argon2id 参数合理；单元/向量测试 + 篡改测试；不造密码学原语；考虑第三方审计；失误锁定不可恢复要明示 |
| 复用 `shellrs-ssh` 的版本钉死（russh 0.65 / russh-sftp 3.0.0） | 中 | 先评估：若接受该版本组合则直接 vendor（MIT），否则以 `russh 0.66` + 自研引擎（参考其设计）起步 |
| 忘记主密码/钥匙串丢失 | 中 | 明示不可恢复；提供加密备份导出；钥匙串包裹与主密码可并存 |
| 代码签名/杀软误报（Windows 未签名安装包） | 中 | 预留签名预算/流程（EV/OV 证书或 Azure Trusted Signing）；不 UPX；CI 做 Defender 检查 |
| 范围膨胀（AI、云同步、Docker、K8s、Telnet/串口） | 高（拖慢交付） | MVP 严格限定 SSH+SFTP+保险库+代理；其余列 Phase 4+ 可选插件 |

---

## 7. 建议路线图（1 名有经验 Rust 工程师估算）

| 阶段 | 内容 | 验收标准 | 估算 |
|---|---|---|---|
| **Phase 0 PoC** | 搭 `gpui-kit 1.0` 空壳 + 白紫主题；接 `russh` 密码/密钥登录 + PTY + `alacritty_terminal` 渲染；Linux/macOS/Windows 各跑通一次；测二进制体积 | 能连真实主机运行 `opencode`/`vim`/`htop`；OSC 52 复制可用；三平台窗口可见；release 体积有基线 | 1–1.5 周 |
| **Phase 1 MVP** | 主机/分组/凭据 CRUD + 保险库（信封加密 + 钥匙串 + 可选主密码）；标签页/主机树/连接对话框；known_hosts；keyboard-interactive/TOTP；SFTP 浏览 + 分块上传下载 + 续传 + 队列；SOCKS5/HTTP 上游代理 | 保存多个连接与密钥密码；双击自动登录；大文件断网可续传；代理可连；重开应用数据在 | 3–4 周 |
| **Phase 2 WinSCP 替代** | 双栏 SFTP、拖放、并行文件、冲突策略、权限/重命名/删除/回收站、书签、同步浏览、WinSCP 快捷键、外部编辑器/内置编辑器（可选）、 `-L/-R/-D` 转发（可选） | 覆盖日常 WinSCP 文件管理工作流；1000+ 文件/大文件稳定；错误可读 | 3–4 周 |
| **Phase 3 迁移与打磨** | 导入 PuTTY/WinSCP/OpenSSH/PPK；导出 SSH config；跳板链 + 代理组合；命令面板/快速连接；通知/链接/搜索/主题细化；i18n；Windows/macOS 打包签名、自动更新（可选）、体积优化 | 从 PuTTY/WinSCP 一键迁移；白紫主题完整；安装包签名；目标体积达标 | 2–3 周 |
| **Phase 4 可选增强** | FIDO2 安全密钥、Agent 转发、会话录制、本地终端、ZMODEM、CLI/MCP（给 opencode/Claude Code 用）、插件按需下载 | 按需 | 持续 |

> 总计 MVP+WinSCP 替代约 **8–11 周**（不含长期打磨）。若直接 vendor `shellrs-ssh` 并复用其 SFTP 引擎/测试，Phase 1–2 可再缩短约 2–3 周。

**Phase 0 立即要验证的清单**
1. `gpui-kit 1.0` 在本机/Windows 上编译与启动（注意工具链版本、`[patch.crates-io]` 是否需要 IME 修复）。
2. `alacritty_terminal 0.26` + GPUI 自绘终端跑 `opencode`：真彩、Kitty 键盘（Shift+Enter）、OSC 52 复制、括号粘贴、鼠标。
3. `russh 0.66`（`ring` 精简 feature）连接真实 OpenSSH：密码、keyboard-interactive、ed25519、ProxyJump、SOCKS5 上游。
4. `russh-sftp 4.0` 16 并发分块读写吞吐与断点续传。
5. Argon2id + XChaCha20-Poly1305 保险库原型 + `keyring 4` Windows/Linux 行为。
6. release 构建体积实测（对照 15–25 MB 目标）。
7. Windows 10/11 实机（含 RDP/缩放 150%/中文输入法）与 Linux Wayland/X11 冒烟。

---

## 8. 待确认的产品决策

1. **自建 vs Fork**：接受 2–3 个月自建精简应用，还是优先 2–4 周在 ShellRS 上 fork 改主题/裁剪/加保险库？后者须接受 **GPL-3.0**。
2. **目标平台优先级**：Windows 是否第一优先？是否要求 macOS/Linux（x64/ARM64）同时首发？
3. **许可证**：新项目用 MIT/Apache-2.0 还是 GPL-3.0？（影响能否复用 GPL 代码与是否必须开源衍生作品）
4. **保险库解锁策略**：默认系统钥匙串自动解锁 + 可选主密码？还是强制主密码？是否需要 Windows Hello/Touch ID？
5. **首版范围**：是否要端口转发（-L/-R/-D）、跳板、本地终端、Telnet/串口、内置编辑器、Agent CLI/MCP？建议首版只做 SSH 终端 + 双栏 SFTP + 代理 + 保险库。
6. **是否复用 `shellrs-ssh`（MIT）**：锁定 russh 0.65 / russh-sftp 3.0.0 换开发速度，还是全新 `russh 0.66` / `russh-sftp 4.0` 起步？
7. **导入需求**：PuTTY/WinSCP 迁移导入是否为首版必须？（强烈建议做：它是替代品落地的关键）

---

## 9. 参考链接

- ShellRS：https://github.com/since2006/shell-rs ｜ https://shellrs.com ｜ https://github.com/since2006/shell-rs/releases
- Oryxis：https://github.com/wilsonglasser/oryxis ｜ https://oryxis.app ｜ 架构文档 `docs/ARCHITECTURE.md`
- tty7：https://github.com/l0ng-ai/tty7 ｜ https://tty7.io
- gpui-kit：https://github.com/longbridge/gpui-kit ｜ https://gpui-kit.com ｜ crates.io `gpui-kit 1.0.0`
- GPUI：https://github.com/zed-industries/gpui ｜ crates.io `gpui 0.3.0`
- russh：https://github.com/Eugeny/russh （README 算法/特性、docs.rs feature flags）｜ crates.io `russh 0.66.2`
- russh-sftp：https://github.com/AspectUnk/russh-sftp ｜ crates.io `russh-sftp 4.0.0`
- alacritty_terminal：https://crates.io/crates/alacritty_terminal （0.26.0）
- keyring：https://crates.io/crates/keyring （4.2.0）
- opencode TUI 终端要求/剪贴板：OpenTUI 文档（DeepWiki: CLI and TUI）、opencode issue #59052、#48628、PR #9008
- PuTTY/WinSCP 导入格式：WinSCP 文档 *Importing Sites*、FeroSSH 项目说明
- 体积基准：ShellRS Releases / shellrs.com/download；rust-gui-desktop-ecosystem-state 基准报告；desktopinsights Termius
