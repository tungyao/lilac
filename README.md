# Lilac · SSH / SFTP 工作台

> 现代化的 PuTTY + WinSCP 融合客户端：纯 Rust + GPUI（Zed 的 GPU UI 框架），白紫主题，**Windows x64 优先**，单文件体积约 30 MB（Windows 版便携 zip 13 MB）。

![终端与 SFTP](docs/screenshots/sftp.png)

| 欢迎页 / 快速连接 | 真实 SSH 终端 |
|---|---|
| ![welcome](docs/screenshots/welcome.png) | ![terminal](docs/screenshots/terminal.png) |

![同步记录 · 传输备份](docs/screenshots/sync-records.png)

## 功能

**主机与凭据**
- 主机树：分组（可折叠）、搜索、多选/右键菜单、快速连接（`user@host[:port]`）、最近连接。同一主机可**重复打开多个终端 / SFTP 标签**（每次连接都是独立会话，重复标签标题以序号如 `(2)` 区分）；右键菜单还可「创建副本」复制整条主机配置（含密码）。
- 认证：密码 / 共享凭据（私钥或 Agent）/ 无密码；密码登录自动优先 keyboard-interactive（兼容堡垒机），支持 TOTP（RFC 6238）自动应答。
- 凭据：密码、OpenSSH/PEM/PPK(v2/v3) 私钥、SSH Agent（Unix `SSH_AUTH_SOCK`；Windows OpenSSH agent / Pageant）、Ed25519 现场生成、公钥复制。
- 迁移导入：PuTTY（`.reg` 导出、`~/.putty/sessions`、Windows 注册表）、WinSCP（INI、Windows 注册表）、OpenSSH `config`、`known_hosts`、私钥文件（含 `.ppk`）；密码不导入。

**SSH（`russh 0.66.2`，最新算法栈）**
- 现代算法默认启用：`curve25519-sha256`、ML-KEM 后量子混合 KEX、`chacha20-poly1305`、`aes*-gcm`、`aes*-ctr`、ETM MAC、strict-kex、OpenSSH 证书、ML-DSA 主机密钥；可按主机开启旧算法兼容老设备。
- 连接方式：直连 / SSH 跳板链 / SOCKS5 或 HTTP CONNECT 上游代理（带认证，域名交代理解析）/ ProxyCommand，可组合。
- **端口转发引擎（-L/-R/-D）**：侧栏「转发」面板建规则（本地/远程/动态三类、监听地址端口、目标、必选关联主机，存保险库），关联主机的终端会话连接期间生效：`-L` 本机监听经 `direct-tcpip` 桥接到服务器侧目标；`-R` 请求服务器监听、回连经 `forwarded-tcpip` 桥接到本机目标；`-D` 本机 SOCKS5 服务（无认证、仅 CONNECT，域名/IPv4/IPv6 由服务器侧解析）。会话内热启停：新建/编辑/删除/开关规则立即对已连接会话对账生效，卡片显示运行中/待连接/启动失败状态；启动失败（如端口占用）只提示该规则、不影响会话；同主机多终端只由第一个已连接终端承载，承载会话结束自动转移。当前仅终端会话承载（单独打开 SFTP 标签不会启动转发）。\n- 主机密钥校验：Lilac 自有 `known_hosts`（OpenSSH 格式），首次连接弹窗确认 SHA256 指纹，密钥变更强警告。
- 会话：PTY shell、窗口 resize、keepalive；真实终端内嵌 `alacritty_terminal 0.26` + 自绘 GPUI 视图。
- **连接延迟（RTT）显示**：终端与 SFTP 会话连上后每 3 秒发一次 `keepalive@openssh.com` ping（russh `send_ping`，等回包计时，3 秒超时），底部状态栏显示「延迟 N ms」；终端页头同步显示延迟徽标；断开/未连接时清除为「延迟 —」。亚毫秒往返（本机）按 1 ms 显示。
- 终端能力：真彩/256 色、**Kitty 键盘协议**（Shift+Enter 等）、括号粘贴、SGR 鼠标上报、**OSC 52 只写剪贴板**（opencode / nvim / tmux 复制可用）、仅图片剪贴板时替按 Ctrl+V（Claude Code / Codex / opencode 读图）、字符/词/行/块选择、搜索、IME 输入、OSC 9/777 通知、字号缩放、光标闪烁、焦点上报。

**SFTP（`russh-sftp 4.0.0`）**
- WinSCP Commander 风格双栏：本地 / 远程独立路径栏、列表（名称/大小/修改时间/权限）、每面板独立的「隐藏文件」开关（面板头部带文字按钮 + 空白处右键菜单「显示/关闭隐藏文件显示」，两侧分别记忆并随会话恢复；本地面板同时按 Windows 隐藏属性过滤，远端按点开头文件名过滤）、新建/重命名/删除、双击进入目录。**列头可点击排序**（名称/大小/修改时间/类型，再次点击切换升降序，文件夹始终在文件之前，本地与远程面板各自独立、切换排序时选中项保持）；**进入新目录时列表自动回到顶部**（含双击、面包屑、路径输入、上级与同步浏览跟随）。
- **上级目录 `..` 行**：本地与远程面板的目录列表最上方都固定显示一行 `..`（类型列标注「上级目录」），与普通目录行一致须**双击**才返回上一层（单击不动作；复用工具栏「上级」逻辑，含同步浏览跟随）；该行不受列排序与「显示隐藏文件」开关影响，也不可选中/拖拽/校验；位于根目录时无上一层，该行自动隐藏，远端连接中/未连接时亦不显示。\n- **多选 / 全选**：单击单选、Ctrl/Cmd+单击切换、Shift+单击连选；面板顶部「全选」按钮与 `Ctrl+A`，底部显示已选数量与文件总大小；上传 / 下载 / 批量删除均对所选全部项目生效。
- **右键菜单**：文件行右键可选择上传 / 下载、计算 **MD5 / SHA-1 / SHA-256** 校验值、重命名、删除、复制路径；空白处右键可刷新、新建文件夹、全选。校验值优先在**远端服务器直接计算**（`sha256sum` / `sha1sum` / `md5sum`，兼容 macOS `shasum` / `md5` 与 Windows PowerShell `Get-FileHash`），只回传摘要、不传输文件内容；支持**文件夹递归计算**，结果窗口显示每个文件摘要与「目录汇总校验值」，可逐项或全部复制；本地文件后台流式计算。若远端缺少系统校验工具，自动上传内置的跨平台静态助手 `lilac-sum` 到远端 `~/.local/bin/lilac-sum`（按版本复用，仅首次上传；内置 Linux x86_64 / aarch64 静态可执行文件），随后直接调用助手计算；仅当远端平台不支持或上传/执行失败时才回退 SFTP 流式读取，并在结果窗口明确标注。
- **命令面板（Ctrl+K）**：任意界面按 `Ctrl+K`（或点击标题栏「命令面板」）打开顶部命令浮层，模糊搜索（子序列多词匹配，大小写不敏感）**标签页、已保存主机、目录书签与常用命令**（新建主机/凭据/转发、快速连接、同步记录、设置、主题切换、关闭标签、锁定保险库；当前为 SFTP 标签时还有加入/移除当前目录书签）；↑↓ 或 Ctrl+N/P 移动、回车执行、Esc/Ctrl+K/点击遮罩关闭，列表按分组显示并支持鼠标悬停高亮。\n- **SFTP 目录书签**：在目录上右键「加入书签」、空白处右键「将当前目录加入书签」，或点面板头部「书签」按钮在下拉面板中加入当前目录；面板列出该侧书签（远程按归属主机过滤），点击跳转、行尾 × 删除、当前目录带「当前」标记；远程书签按主机 id 归属（快速连接按标题），命令面板在无现成标签时先打开该主机 SFTP 并排队跳转，连接就绪后自动落地。**书签整体加密存放在保险库逐字段加密的秘密槽中**（与密码同等强度，锁定保险库时内存清单清空），不使用明文文件。\n- **右键外部编辑器打开**：所有类型文件行右键可「用系统编辑器打开」（本地直接以系统默认编辑器打开；远端按原始字节读取到临时文件再打开，二进制文件同样可打开且可原样写回，**监听临时文件修改并自动写回远端**——含按开关备份旧文件与同步记录，失败/成功均有提示）；若 PATH 中找到 VS Code，菜单额外提供「用 VS Code 打开」/「下载并用 VS Code 打开」（Windows 自动处理 `code.cmd`）。
- **拖拽传输**：本地文件/文件夹行拖到远端面板或远端目录行即上传，远端文件/文件夹行拖到本地面板或本地目录行即下载（支持多选与目录递归，高亮目标面板并显示拖拽预览）；从系统文件管理器拖入 SFTP 标签页即上传到当前远端目录。
- **内置文本编辑器（独立窗口）**：双击本地/远端文本文件或右键「打开编辑（新窗口）」以独立 OS 窗口打开（可多开互不干扰、不占用 SFTP 标签页）；行号、折叠、缩进线与 **syntect 语法高亮**（约 200 种语言，按扩展名自动识别）；工具栏提供保存（`Ctrl+S`）、查找替换（`Ctrl+F`/`Ctrl+H`，上/下一个、替换、全部替换、大小写敏感开关）、跳转行（`Ctrl+G`，自动钳位）、自动换行开关、字号缩放（A−/A+），状态栏实时显示未保存标记、光标行列、行数/字节数、语言与编码；未保存关闭二次确认（窗口内「关闭」按钮；OS 关闭已注册 `should_close` 拦截，Linux/Xvfb 平台未回调该钩子，将在 Windows 上生效）；远端保存复用当前连接并按「传输备份」开关先备份旧文件。**任意文件都可双击/右键打开**：UTF-8 文本（含无扩展名、未知扩展名）可直接编辑；二进制/非 UTF-8 文件以只读十六进制转储预览（前 256 KiB，带 ASCII 边栏，避免当文本保存毁原文件）；超过 5 MiB 的文本以只读预览打开其开头 5 MiB；扩展名仅用于判定高亮语言（未知回退纯文本）。
- **断线重连**：远端主动关闭连接时后台自动检测（空闲轮询 + 操作失败检查），面板立即显示「未连接」横幅与断开提示；远端面板右上角与错误横幅均有「重新连接」按钮，已连接时点击也会强制重建会话；重连后恢复到离开前的远端目录并保持排序。
- **会话恢复**：标签切换/关闭、目录与排序变化时把当前终端/SFTP 标签与面板状态（本地/远端目录、排序、隐藏文件、同步浏览、传输备份）原子保存到 `<data_dir>/session.json`（**不含任何密码**）；下次启动解锁保险库后按原样恢复：已保存主机自动重连并回到离开前的远端目录与排序，快速连接标签恢复为已关闭/未连接状态，点「重连」重新输入密码即可继续。
- **同步浏览**：顶部开关；在任一侧进入子目录、返回上级、点击面包屑或输入路径时，另一侧自动跟随相同的相对路径（本地不存在的目标会保持原地）。
- **传输备份**：顶部开关（默认开启）；上传 / 下载前自动把**将被覆盖的目标端文件**备份到本地 `<data_dir>/sync-records/records/<id>/`（上传备份远端旧文件、下载备份本地旧文件），并写入同步记录索引；开启备份时覆盖写入，关闭时保持“目标存在则跳过”策略。
- **同步记录窗口**：标题栏「同步记录」图标（带记录数角标）打开独立窗口，查看每次传输的主机/方向/目录/文件清单/备份大小，可单文件或整条记录「恢复」（本地备份直接写回；远端备份通过当前已连接的同主机 SFTP 会话写回原始路径），也可删除记录及备份。
- 传输引擎：32 KiB 分块 × 16 个在途请求流水线、默认 3 文件并行（1–10 可调）、超 100 KiB 文件走 `<name>.filepart` + fsync journal 断点续传、原子改名（`posix-rename`）、失败退避重试、冲突策略（Ask/Overwrite/Skip/Rename/Resume）、进度/速度/ETA 广播。
- **传输后自动校验**：SFTP 工具栏「传输后校验」开关（默认开启、随会话恢复保存）——每个文件完成后，后台以 SHA-256 比对两端内容：本地端流式计算，远端优先在服务器上直接执行系统工具/`lilac-sum` 助手算摘要（不重复传输文件内容，工具缺失才回退 SFTP 流式），结论以队列行徽标呈现（已校验/校验中/校验不一致/无法校验）。不一致会弹错误通知提醒重传；校验事件与 120ms 快照竞态由待定结果表兜底，小文件不会漏报。
- **全局传输中心**：标题栏「传输」按钮（带在途计数徽标）打开汇总面板——所有 SFTP 会话的传输按会话分组，显示进度/速度/剩余时间与校验徽标。支持全局限速（不限速/512KB/s/2MB/s/10MB/s 令牌桶，下发全部会话并对新会话自动套用）、全部暂停/继续（泵在分块边界挂起、不丢进度）、按文件取消、清除已完成。**关闭 SFTP 标签后在途传输转入后台继续运行**（工作器保活，全部完成含校验后自动释放断开），面板标注「标签已关闭 · 后台运行」「已结束」，完成/失败/校验不一致会弹通知。
- **图片/Markdown 预览窗**：双击图片（PNG/JPEG/GIF/WebP/BMP）或 `.md` 文件弹出独立预览窗口（右键菜单「打开预览」为同一入口）：图片等比例适配、缩放步进（适中/百分比）、状态栏显示格式与像素尺寸；Markdown 轻量渲染标题、加粗/斜体/行内代码/链接、代码围栏、列表、引用、表格与分割线。无法识别/损坏的图片或超过 32MB 的文件显示明确失败提示（不误开编辑器改动原文件）；其余文件维持双击进编辑器的既有路径。
- **打包上传**：本地面板右键多选文件/文件夹（或单个文件夹）的「打包上传」——本地打成单个 tar.gz（gzip 快速档，纯 Rust 实现，保留空目录/权限/修改时间/符号链接）→ 走现有断点续传管线上传（队列、全局传输中心、限速、传输后校验全部复用）→ 两端 SHA-256 校验一致后在远端当前目录自动解压并删除压缩包；远端已有同名条目时先弹覆盖确认对话框。非常适合大量小文件/整个目录部署（实测 2000 个小文件：打包点完到远端解压完成约 1 秒、传输量 3.2MB→1015KB；逐文件上传在回环上就要约 4 秒，远端高 RTT 时差距达数量级）。校验不一致或解压失败时不解压/不删除，远端压缩包保留并在通知中给出路径。
- 底部传输队列：逐文件进度条、速度/ETA、取消、清除已完成；每次打开 SFTP 标签使用独立 SSH 连接（不依赖终端）。

**本地加密保险库（`lilac-vault`）**
- `vault.db`（SQLite）存主机/分组/凭据/转发规则/known_hosts/设置；秘密逐字段加密。
- 信封加密：随机 256-bit DEK；OS 钥匙串（Windows Credential Manager / macOS Keychain / Linux Secret Service）或主密码（Argon2id m=64MiB t=3 p=1）+ XChaCha20-Poly1305 包裹；每个秘密独立随机 24B nonce + AAD 绑定字段。
- 首次运行在无钥匙串环境（如无头 Linux）进入「设置主密码」页；支持手动锁定（`Vault::lock` 丢弃动态秘密内存并擦除 DEK 全部分片，解锁态每 10 秒完整性扫描失败时也会自动锁定）。若尚未设置主密码，点击锁定会先要求设置主密码并立即锁定，取消则保持解锁；忘记主密码不可恢复（界面已明示）。

**用户态内存安全（`lilac-mem` / `lilac-integrity`）**
- **动态秘密内存**：保险库 DEK 存于 `DynamicSecret`——XChaCha20-Poly1305 加密后拆成 3 个随机独立 guarded page 分片，密钥再以 XOR 拆成 2 个独立 guarded page 份额；页前后随机守卫页、`mlock`/`VirtualLock` 锁页、Linux `MADV_DONTDUMP`/`MADV_WIPEONFORK`，空闲时全部 `PROT_NONE`/`PAGE_NOACCESS`；读取时仅在临时 guarded scratch 页短暂解密并立即擦除；每 16 次访问或 30 秒自动轮换密钥/nonce 到新随机页并擦除旧页；任一分片被改触发 AEAD 校验失败；`Debug` 脱敏、panic 中毒 fail-closed。
- **额外内存完整性校验（门禁）**：启动进程加固（Unix 禁用 core dump / Linux `PR_SET_DUMPABLE=0` / Windows 关闭错误弹窗）；打开保险库、解锁、保存主密码、建立终端连接、打开 SFTP 前强制全新校验，所有秘密读写再经过 2 秒缓存门禁；解锁态每 10 秒后台复检，失败立即锁定保险库、关闭会话并提示。检查项：Linux `TracerPid` / Windows `IsDebuggerPresent`、`CheckRemoteDebuggerPresent`、`NtQueryInformationProcess`（DebugPort/DebugObjectHandle/DebugFlags）；ELF64/PE32+ 可执行节磁盘与进程内存 SHA-256 对比（Windows 期望值按实际 ASLR 基址先应用 PE 基址重定位再比对，发现 inline hook/热补丁）；自身映像 RWX 映射为致命、其它 RWX 仅告警；`LD_PRELOAD` 等预加载环境变量告警。
- 威胁模型、机制细节与实测记录见 [`docs/security.md`](docs/security.md)。当前为**用户态层**；内核句柄剥离驱动、CR3/EPT 隐藏页、Windows Hello/TPM 硬件托管与签名清单为后续阶段。

**界面**
- GPUI + `gpui-kit 1.0.0`（GPUI 0.3.0 + gpui-component 1.0）：默认 **Lavender Light** 白紫主题（`#FAF8FF` 底 / `#6D4AFF` 主色 / `#EDE7FF` 强调），另有 Lavender Dark 与跟随系统；Lucide 图标按需内嵌（控制体积）。
- 界面文案：简体中文（集中在 `src/strings.rs`，预留 i18n）。
- 独立多窗口：同步记录使用 GPUI 原生第二窗口（`open_window`），与主窗口共享主题并实时刷新。

## 快速开始

### Windows（首要平台）

原生 Windows 10/11 x64（需 VS Build Tools C++ 工作负载 + Windows SDK + Rust stable）：

```powershell
.\scripts\build-windows.ps1            # 输出 dist\lilac.exe + 便携 zip
.\target\release\lilac.exe
```

从 Linux 交叉编译（本仓库已实测，GNU 工具链）：

```bash
sudo apt-get install -y gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu
scripts/build-windows-cross.sh --release     # 输出 dist/lilac.exe + dist/lilac-<ver>-windows-x64-portable.zip
```

> 交叉构建会嵌入预编译的 D3D11 shader（`packaging/windows/shaders/`）、紫白图标、PerMonitorV2/UTF-8/长路径清单。正式发布建议使用原生 Windows 构建 + 代码签名。详见 [`docs/build-windows.md`](docs/build-windows.md)。

### Linux（开发 / 验证平台）

```bash
sudo apt-get install -y cmake clang pkg-config libfontconfig-dev libfreetype-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libxcb1-dev \
  libvulkan-dev libdbus-1-dev libssl-dev
cargo run            # 或 scripts/build-linux.sh
```

- 数据目录：默认平台应用数据目录下的 `lilac`（Windows `%APPDATA%\lilac`，Linux `~/.local/share/lilac`）；可用 `LILAC_DATA_DIR=/path` 覆盖（便携模式）。
- Linux 需要 Vulkan（无 GPU 可用 Mesa lavapipe）；无显示器开发可用 `Xvfb :99 -screen 0 1440x900x24` + `VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json`。
- `lilac-sum` 助手实测（限制 PATH 的独立 sshd，远端无 `sha256sum` / `sha1sum` / `md5sum` / `shasum` / `md5`）：首次对远端 `testdir` 计算 SHA-256 时自动通过 SFTP 上传静态 x86_64 助手到 `/home/lilac/.local/bin/lilac-sum`（488,224 字节，`lilac-sum 0.1.0`），直接得到与 `sha256sum` 一致的子文件摘要和目录汇总 `588b1066...`，结果窗口标注「已上传并调用 ~/.local/bin/lilac-sum 助手直接计算（仅传回摘要）」；没有 SFTP 读取文件内容。
- 本地联调 sshd 脚本：`dev/local_sshd.sh`（`127.0.0.1:2222`，用户 `lilac`，密码 `lilac-test-pass`，密钥在 `/tmp/opencode/sshd/`）。

## 工作区结构

```
src/                          GPUI 应用（主题、界面、对话框、SSH/SFTP 适配、终端标签、同步记录窗口）
crates/lilac-ssh/             SSH 核心：路线/代理/跳板、认证、known_hosts、PTY/exec/SFTP 通道（46 测试）
crates/lilac-sftp/            SFTP 引擎：分块流水线、并行、续传 journal、队列、流式校验值（41 测试）
crates/lilac-vault/           加密保险库：SQLite + Argon2id/XChaCha20-Poly1305 + 钥匙串（14 测试）
crates/lilac-term/            终端内核：alacritty_terminal、Kitty 键盘、鼠标、选择、搜索、OSC 52（19 测试）
crates/lilac-terminal-view/   GPUI 终端视图：自绘、输入、剪贴板、IME、搜索条（23 测试）
crates/lilac-import/          PuTTY / WinSCP / OpenSSH / PPK 导入（16 测试）
crates/lilac-mem/             用户态动态秘密内存：guard page、锁页、加密分片与自动轮转（13 测试）
crates/lilac-integrity/       用户态完整性校验：调试器、代码段哈希（PE 重定位感知）、RWX 扫描与门禁（8 测试）
crates/lilac-sum/             内置跨平台校验助手：MD5/SHA-1/SHA-256，文件与目录递归（1 测试）
docs/                         调研、架构契约、安全文档、各模块 notes、Windows 构建文档、截图
packaging/remote/             lilac-sum 静态助手（Linux x86_64 / aarch64）内嵌二进制
packaging/ scripts/ .github/ 图标、Windows 清单与 shader、构建脚本、CI
dev/                          本地 sshd 联调脚本
```

## 已验证

- 单元/集成测试：`lilac-ssh` 50、`lilac-sftp` 41（另 1 文档测试，含真实 OpenSSH `sftp-server`）、`lilac-term` 19、`lilac-vault` 14、`lilac-import` 16、`lilac-terminal-view` 23（另 1 文档测试）、`lilac` 应用模型、同步记录、SFTP 校验命令解析/排序与内置编辑器 16、会话恢复序列化 1、独立编辑器窗口查找替换与任意文件分类与 PATH 查找 4、目录书签模型/去重 4、命令面板模糊过滤 2、延迟毫秒换算 1、面板根目录判定 1、`lilac-sum` 校验助手 1、`lilac-mem` 13、`lilac-integrity` 8、打包上传（tar 打包往返含空目录/符号链接/长路径、空选拒绝、解压命令引用）3，共 **227 项单元/集成测试 + 2 项文档测试通过**。
- 构建产物：Windows `dist/lilac.exe` 35,121,152 字节（33.49 MiB，便携 zip 15,212,335 字节 / 14.51 MiB，SHA-256 `126b02cff8d749fae8b8cb8506e7c69becc71a31ffb706ffe941799dfecd5eec`）；Linux release 49.4 MB（便携 tar.gz 20 MB）。
- 核心 crate 均通过 `cargo check --target x86_64-pc-windows-gnu`；完整应用在 Linux 上交叉编译出 Windows x64 GUI 可执行文件（PE32+，仅依赖系统 DLL，内含 D3D11 shader、图标与清单）。
- 真实 OpenSSH 端到端：密钥/密码登录、SOCKS5 上游代理（`ssh -D`）、跳板链、交互 shell、exec；3 MiB 文件经 SFTP 上传/下载字节一致（协商 `posix-rename`/`fsync`/limits 扩展）。
- 应用界面（Xvfb + lavapipe）：首次主密码设置 → 解锁；快速连接 → 密码对话框 → 主机密钥确认 → 真实终端交互；一键「打开 SFTP」→ 真实双栏列目录 → 选择文件上传成功并出现在远端与队列。
- SFTP 新功能实测（真实 OpenSSH + Xvfb）：全选 / Ctrl 多选并批量上传；开启同步浏览后本地进入 `testdir` 远端自动跟随 `/home/lilac/testdir`；上传覆盖前备份远端旧内容、下载覆盖前备份本地旧内容（备份文件内容与索引核对一致）；点击标题栏「同步记录」打开独立窗口，恢复本地旧文件与远端旧文件均成功写回，记录状态变为「已恢复」。
- SFTP 右键菜单 / 拖拽实测（真实 OpenSSH + Xvfb）：本地 `abc.txt` 右键计算 MD5 为 `900150983cd24fb0d6963f7d28e17f72`、远端 `upload-me.txt` 计算 SHA-1 为 `4574bba3f1df9ba3862a02ff0b2c47a6b0f986fb`；远端文件夹 `testdir` 递归 SHA-256 列出 `drag_upload.txt` / `inside.txt` 摘要（与 `sha256sum` 一致）并生成目录汇总 `588b1066660dd74da6d4084f080537b9f5fd88703cd2e85579a1500fe4a00db9`，结果窗口标注「计算方式：远端服务器直接计算（仅传回摘要，不传输文件内容）」；拖动本地 `drag_upload.txt` 到远端面板显示「上传」预览并成功出现在远端（17 B）；拖动远端 `download-me.txt` 到本地面板成功写入本地且内容正确（21 B）；拖到远端 `testdir` 目录行时上传至 `/home/lilac/testdir/drag_upload.txt`；同步记录计数与传输队列状态正常。
- SFTP 排序/回顶/重连/重复主机实测（真实 OpenSSH + Xvfb）：远端 `sorttest` 点击「大小」列头升序为 3 B→50 B→100 B→500 B→9.8 KB、再次点击降序反转（文件夹 `adir` 始终在最前，箭头指示当前列与方向）；本地含 40 文件目录滚到中部（`file_20` 处）后经路径栏进入另一目录，列表从首项 `zzfile_01.txt` 开始显示；服务端杀掉 SFTP 会话进程后 1 秒内检测到断开并显示「未连接」横幅与「重新连接」按钮，点击后在原目录 `/home/lilac/sorttest` 恢复连接且大小降序排序保持，已连接时点击工具栏「重新连接」同样强制重建会话（sshd 日志可见新会话）；同一保存主机连续双击打开两个终端标签（`duphost`、`duphost (2)`）并经右键菜单打开两个 SFTP 标签（`SFTP · duphost`、`SFTP · duphost (2)`），各自独立连接成功。
- 内置编辑器与会话恢复实测（真实 OpenSSH + Xvfb）：双击远端 `code.rs` 在 SFTP 标签内整页打开，`fn`/字符串/插值均按 Rust 语法着色并显示行号、折叠与缩进线；修改后 `Ctrl+S` 写回远端文件（内容核对一致）且按传输备份生成 1 条同步记录，本地 `code.rs` 同样编辑保存成功（本地列表大小更新为 51 B），未保存关闭弹出「保存并关闭 / 不保存并关闭」确认。重启应用并解锁后恢复 4 个标签（保存主机终端×2 自动重连、SFTP 标签回到 `/home/lilac/edit-test` 且保持远端大小降序、快速连接终端 `lilac@localhost:2222` 恢复为「连接已断开」），点快速标签「重连」弹出密码询问并成功重连；`session.json` 只含标签元数据与面板状态，不含任何密码。
- 独立编辑器窗口与外部打开实测（真实 OpenSSH + Xvfb）：双击本地/远端 `code.rs` 均弹出标题为「code.rs - Lilac 编辑器」的独立窗口（`xdotool` 可见两个顶层窗口），远端内容加载、编辑、`Ctrl+S` 写回均成功（远端文件内容核对一致、同步记录角标递增）；查找面板 `Ctrl+F` 输入 `println` 回车命中并移动光标，`Ctrl+G` 跳转行 13 自动钳到第 4 行，替换按钮实际改写文本且无匹配时提示「未找到可替换的匹配」，窗口内「关闭」对未保存修改弹出「保存并关闭 / 不保存并关闭」确认（弃改后本地文件不变）；本地与远端文件右键菜单均出现「打开编辑（新窗口）」与「用系统编辑器打开」/「下载并用系统编辑器打开」（测试机无 `code` 命令，VS Code 菜单项按 PATH 探测正确隐藏）；远端选「下载并用系统编辑器打开」后临时文件落盘，向其追加一行后 1 秒内监听到修改、自动写回远端并提示「外部编辑已同步」，远端列表大小与同步记录随之更新。注：OS 窗口关闭按钮的 `should_close` 拦截在 Linux/Xvfb 下未被平台回调（已注册，Windows 路径为 GPUI 标准机制），窗口内「关闭」按钮确认不受影响。
- 所有文件经编辑器打开实测（真实 OpenSSH + Xvfb）：本地无扩展名 `Makefile` 双击以纯文本可编辑打开（状态栏「已保存 · 纯文本 · UTF-8」）；本地 `blob.bin`、远端 `img.png` 双击均弹出十六进制转储只读预览（偏移/十六进制/ASCII 边栏齐全，顶部提示条说明当文本编辑会破坏内容，「保存」按钮置灰为「只读预览」，状态栏显示「二进制 · 只读」、本地/远程来源正确）；远端无扩展名文件编辑后 `Ctrl+S` 成功写回（远端内容核对一致）；本地 6.2 MB 的 `big.log` 打开为开头 5.0 MiB 只读预览（提示条「文件过大，仅显示开头 5.0 MB」）；远端 `img.png` 右键菜单现包含「打开编辑（新窗口）」与「下载并用系统编辑器打开」，选后者临时文件与远端原文件逐字节一致（1032 字节）。\n- 命令面板与目录书签实测（真实 OpenSSH + Xvfb）：`Ctrl+K` 打开面板显示 19 项（标签页 5、主机 2、当前目录书签命令 2、常用命令 10），输入 `dup` 过滤到 5 项，按 ↓↓ 回车切换到 `duphost (2)` 终端标签；远端目录 `alpha` 右键「加入书签」命名 `ZZBKTEST` 保存（远程面板加入当前目录命名 `AAAONE`、本地面板加入 `sftp-local` 亦成功，头部按钮随当前目录切换为「✓ 书签」主色态，面板行带「当前」标记）；在远端 `beta` 目录中用面板搜索 `AAAONE` 回车跳回 `/home/lilac/edit-test`；**加密落库核对**：`vault.db` 的 `secrets` 表存在 `app/directory_bookmarks/list` 行（密文 347 字节），书签名与路径明文在 `vault.db`/`-wal` 中均搜不到，数据目录下无 `bookmarks.json`；重启解锁后命令面板仍能搜到 `AAAONE`（从加密槽加载）；面板行尾 × 删除两本测试书签均生效。\n- 连接延迟与侧栏品牌行实测（真实 OpenSSH + Xvfb）：解锁恢复的 `duphost` SFTP 标签状态栏显示「延迟 1 ms」（本机回环，亚毫秒钳制为 1 ms）、切换到终端标签后页头徽标与底部状态栏同为 1 ms，点击「断开」后两者分别消失/回到「延迟 —」并显示「重连」；`lilac-ssh` 集成测试另以 russh 测试服务器连续两次 `ping_rtt` 成功、断开后快速失败验证往返计时。左侧栏顶部的 Lilac 品牌行（含版本徽标）已移除，品牌仅由顶部标题栏显示，侧栏直接从主机/凭据/转发分段控件开始。\n- 文件时间本地时区与上级目录行实测（真实 OpenSSH + Xvfb，进程 `TZ=Asia/Shanghai`）：已知 epoch 1700000000 的探针文件本地/远端两栏均显示 `11-15 06:13`（与 `TZ=Asia/Shanghai date` 一致；此前 UTC 直排显示 `11-14 22:13`，差 8 小时）。修复为按时间戳所在时刻调用 `time` crate 的 `local_offset_at` 取本地偏移（含夏令时规则）后纯函数排版，同步记录、最近连接与演示 `date` 命令走同一本地时间；纯函数单测覆盖零偏移、UTC+8、负偏移跨日。\n- SFTP 上级目录 `..` 行实测（真实 OpenSSH + Xvfb）：`edit-test` 与本地目录列表首行均为 `..`（文件夹图标 +「上级目录」），双击远程 `..` 回到 `/home/lilac`、再双击回到 `/` 后该行消失，本地双击回到上级目录均正常；后改为与目录行一致的双击触发（单击不再上跳）并复测通过；根目录两端均无 `..` 行。注：`FolderUp` 字形在当前渲染器下不显示，已改用普通文件夹图标（`..` 文案本身明确）。\n- 端口转发引擎实测（真实 OpenSSH + Xvfb）：界面新建三类规则并启用——`-L` 127.0.0.1:18080→127.0.0.1:2222 后连本机 18080 拿到 sshd banner、卡片显示「运行中」；`-R` 127.0.0.1:18081→127.0.0.1:2222 后服务器侧 18081 监听、连过去同样拿到 banner；`-D` 127.0.0.1:10880 SOCKS5 以域名与 IPv4 两种形式 CONNECT 到 2222 均拿到 banner。停用 -L 后 18080 关闭而其余保留；断开承载终端后三端口全关、卡片回「待连接」，同主机另一终端自动接管重开；删除规则即时停转发；重启后启用规则随终端自动恢复。`lilac-ssh` 集成测试另以 russh 测试服务器 + 回显服务器覆盖 -L/-D 数据面与 -R 请求/取消，注册表匹配纯函数单测覆盖通配/回环别名。\n- 传输后自动校验实测（真实 OpenSSH + Xvfb）：上传 `code.rs` 与下载 `code.rs` 后队列行均显示绿色「已校验」徽标；关闭「传输后校验」开关后上传 `note.txt`，该行无徽标而此前两行保留「已校验」；首轮实测发现 3 字节小文件校验抢在 120ms 快照节拍前完成、结果事件因条目未生成被丢弃而永久显示「校验中」——已用待定结果表（条目生成时取走先到结果）修复并复测通过。摘要不一致/不可用分支由纯函数单测覆盖（`verify_outcome`），本地摘要与 SHA-256 标准向量比对通过。
- 全局传输中心实测（真实 OpenSSH + Xvfb）：设 512KB/s 后上传 20MB 文件，队列与中心面板均显示约 512KB/s；传输中关闭 SFTP 标签弹出「标签已关闭，传输继续」，远端 `.filepart` 继续增长至完整文件（20971520 字节、内容大小核对），中心行显示「已校验」且会话自动标记「已结束」；对 60MB 文件在中心点「暂停全部」后远端 `.filepart` 大小 4 秒内保持不变（13107200 字节）且状态显示「已暂停」，点「继续全部」后恢复增长，行尾 ✕ 取消后状态变「已取消」、`.filepart` 截断到断点偏移后不再变化；标题栏在途徽标随启停增减。`lilac-sftp` 限速器单测覆盖不限速直通/按配置速率节流/暂停阻塞至恢复/取消感知，镜像合并纯函数单测覆盖校验状态沿用与默认态。
- 图片/Markdown 预览实测（真实 OpenSSH + Xvfb）：本地双击 `test.png`（480×320）弹出独立预览窗显示图片与「PNG · 480×320 · 10.0 KB」，缩放两步进到 156%；本地 `test.jpg`（200×140）同样正常显示；双击 `preview-test.md` 渲染一级/二级标题、加粗、斜体、行内代码、蓝色链接、代码块、无序与有序列表、引用和两行表格；21 字节伪造的 `fake.png` 显示警告图标与「无法预览」失败态；上传 PNG/Markdown 到远端后双击远端 `test.png` 经预览读取通道（32MB 上限前缀）加载成功，状态栏显示远端路径；右键菜单出现「打开预览」项，`.txt` 双击仍打开编辑器。格式识别（PNG/GIF/BMP/JPEG SOF/WebP VP8X 文件头）与 Markdown 块/行内解析由纯函数单测覆盖。注：`hash.svg`/`image.svg`/`badge-check.svg` 不在当前图标资产子集中会刷加载失败日志，已改用实测可渲染的 `Check`/`Eye` 图标。
- 打包上传卡死修复：上传完成等待改用 `TransferManager::wait_for_finish`（watch 通道，完成结果不会因广播事件溢出而丢失），远端校验/解压阶段增加按压缩包大小计算的超时（约 1 秒/MB，60 秒–3600 秒），连接异常时以明确错误结束而非无限等待；新增环境门控端到端复现测试 `pack_upload_end_to_end_repro`（`LILAC_PACK_REPRO=1`），已在 Linux 与 Wine（Windows 目标）下验证完整管线（中文名/深层路径/符号链接循环/300 文件/300KB 断点续传路径/远端目录含空格与中文）均可正常完成。
- 打包上传实测（真实 OpenSSH + Xvfb）：右键本地 `packtest/`（含子目录、空目录、指向 `a.txt` 的符号链接）出现「打包上传」项，点击后横幅显示阶段进度、队列出现 `lilac-pack-*.tar.gz` 单文件传输并带「已校验」徽标，远端当前目录解压出完整 `packtest/`（SSH 核对：文件内容一致、`empty-dir` 保留、`link.txt -> a.txt` 重建、压缩包已删除、本地临时目录已清理）；再次打包同名目录时弹出覆盖确认对话框，「覆盖并打包上传」后正常完成；多选两个普通文件打包后在远端根目录解压落盘；2000 文件目录（约 3.2MB）打包上传全程约 1 秒（3.2MB → 1015.4 KB，远端 `diff -r` 一致）。打包往返（空目录/长路径 >100B/符号链接）与解压命令引用由纯函数单测覆盖。
- 隐藏文件显示实测（真实 OpenSSH + Xvfb）：本地夹具 `.hidden-local-dir/`/`.hidden-local.txt` 与远端 `~/.hidden-remote-dir/`/`~/.hidden-remote.txt` 在默认关闭时均不可见；点远端面板头部「隐藏文件」→ 远端立即显示 `.hidden-remote-dir`、`.ssh`、`.bashrc` 等 12 项而本地保持关闭（独立状态验证）；再开本地 → 仓库根目录的 `.cargo`/`.git`/`.github`/`.gitignore` 出现；空白处（`..` 行）右键菜单的「显示隐藏文件/关闭隐藏文件显示」项随状态动态切换文案且点击生效；关闭标签重启后本地开/远端关的状态分别恢复；旧版全局开关的会话文件（无每面板字段）经回退逻辑正确迁移为两侧同值。
- 用户态内存安全实测：`DynamicSecret` 分片/密钥份额空闲不可访问、访问阈值轮转、分片篡改 AEAD 失败、并发与 panic fail-closed、`GuardedPage` 保护切换测试通过；运行时 `mprotect` 篡改自身 `.text` 一个字节即被 `image-text` 哈希检出，恢复后通过；合成 PE 重定位测试验证 DIR64/负偏移/异常重定位表处理；`strace -f` 跟踪下 `verify_now` 报告 `TracerPid`，`Store::open` 返回错误并阻止打开保险库；Xvfb 下首次主密码设置、解锁、等待超过 10 秒周期复检、锁定再解锁均正常。

## 已知限制 / 后续路线

- **端口转发承载会话**：规则由关联主机的**终端**会话承载（仅打开 SFTP 标签不会启动）；同主机多终端只由首个已连接终端承载。\n- **SFTP 冲突交互**：引擎支持 Ask/Overwrite/Skip/Rename/Resume；界面暂未提供逐文件冲突选择弹窗——开启「传输备份」时先备份再覆盖（Overwrite），关闭时目标已存在则跳过（Skip）；已支持面板间拖拽与从系统文件管理器拖入上传，暂不支持把远端文件直接拖出到系统文件管理器（需先下载）。
- **远端恢复会话**：上传方向（远端旧文件）的备份恢复需要主窗口仍有已连接同一主机的 SFTP 标签页；若已关闭该标签，请重新打开该主机的 SFTP 后再在同步记录窗口中点击恢复（本地下载备份的恢复不受限制）。
- **打包上传依赖远端解压工具**：解压使用远端系统 `tar`（Windows 远端需自带 `tar.exe`）；远端缺 tar/gzip 时在解压阶段失败，压缩包保留远端并提示路径供手动解压。打包阶段（本地生成 tar.gz 期间）关闭 SFTP 标签会终止该任务；上传阶段关闭标签后由全局传输中心后台续跑并自动完成解压。
- **安全边界（当前仅用户态）**：动态秘密页与完整性校验不能防管理员/SYSTEM、内核调试器、内核驱动、EPT/hypervisor 或物理接触；启动前直接替换磁盘可执行文件尚未由签名清单/内核校验覆盖；内核守卫驱动（句柄剥离/通知回调/内核扫描）、CR3 漂移/EPT 隐藏页、Windows Hello/TPM 硬件托管、剪贴板自动清除/截屏排除尚未实现（见 [`docs/security.md`](docs/security.md)）。
- 暂未包含：本地终端、Telnet/串口、ZMODEM、FIDO2 `sk-*` 安全密钥、Agent 转发开关、自动更新与代码签名。
- **Windows 真机运行**尚未由本机验证（本机为无显示 Linux，仅完成交叉构建与 Linux/Xvfb 实测）；首次在 Windows 上运行时若遇 GPUI 平台问题请优先按 `docs/build-windows.md` 排障。
- macOS 未构建/验证。

## 文档

- [`docs/research.md`](docs/research.md) — 方案调研与选型对比
- [`docs/architecture.md`](docs/architecture.md) — 模块契约与归属
- [`docs/build-windows.md`](docs/build-windows.md) — Windows 原生与交叉构建、排错
- [`docs/security.md`](docs/security.md) — 用户态动态秘密内存与内存完整性校验、威胁模型与后续内核/EPT 路线
- [`docs/notes-*.md`](docs) — 各 crate 的 API 与设计说明

## 许可

MIT OR Apache-2.0。
