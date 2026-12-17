# 用户态内存安全与完整性校验（已实现）

Lilac 的安全加固分为两层：**当前已实现的用户态层**（`lilac-mem` + `lilac-integrity` + 保险库/应用接入）和后续的内核驱动/虚拟化层（CR3/EPT 隐藏页，尚未实现）。本文档记录已实现部分的威胁模型、机制、验证结果与局限。

## 1. 威胁模型与边界

已缓解的目标：

- 同用户权限的恶意程序 / 内存扫描器 / Cheat Engine / Process Hacker 试图从 Lilac 进程内存中扫描或读取长期保存的保险库 DEK。
- 外部用户态调试器（x64dbg、WinDbg 用户态调试、gdb/strace 等）附加到进程，或进程被跟踪运行。
- 运行时对 Lilac 自身代码段做 inline hook / 热补丁 / 内存改写。
- 外部注入导致的异常可写可执行映射、预加载库环境变量劫持（检测并告警）。
- 崩溃转储 / core dump 泄漏内存秘密；Linux 下同用户进程通过 `ptrace` / `/proc/<pid>/mem` 读取进程。

**用户态层不能防御**：

- 管理员 / SYSTEM 权限攻击者、内核调试器、内核驱动、内核/虚拟化级内存读取、EPT/CR3 级隐藏、DMA/冷启动/物理接触。
- 启动前直接篡改磁盘上的可执行文件：当前代码段校验是“磁盘文件 vs 进程内存映像”，可检测运行时补丁，但尚未引入独立签名的清单/内核校验来发现磁盘二进制被整体替换（后续签名与内核驱动层解决）。
- 秘密在极短的解密窗口内必然以明文存在于进程内存中；用户态无法让同一地址空间完全不可见，真正隔离需要凭据 broker 进程或 TPM/Agent/内核托管。
- 当前没有剪贴板自动清除、截屏排除、Windows Hello/TPM 封装、内核驱动、CR3 漂移或 EPT 隐藏页。

## 2. `lilac-mem`：动态秘密内存与进程加固

### 2.1 `GuardedPage`

- 使用 `mmap`（Unix）/ `VirtualAlloc`（Windows）分配页对齐区域。
- 载荷区域前后各随机放置 1–3 个守卫页，设置为 `PROT_NONE` / `PAGE_NOACCESS`。
- 载荷页 `mlock` / `VirtualLock` 尽量锁定在物理内存；Linux 额外 `madvise(MADV_DONTDUMP | MADV_WIPEONFORK)`，不进入 core dump，fork 子进程自动清零。
- 空闲时载荷页本身也切换为 `PROT_NONE` / `PAGE_NOACCESS`，访问前必须由受控 API 临时打开，访问后立即重新封存。
- `Drop` 时重新开放页面并用 `zeroize` 的 volatile 写擦除整块区域，再解锁并 `munmap` / `VirtualFree`。

### 2.2 `DynamicSecret`

保险库 DEK 等长期秘密不再保存在堆上的明文 `[u8; 32]` / `Zeroizing` 数组中，而是存入 `DynamicSecret`：

- 每个秘密使用新的随机 256-bit 密钥和 192-bit nonce，以 XChaCha20-Poly1305 + 固定 AAD 加密整体明文。
- 密文（明文 + 16B AEAD tag）拆成 3 个分片，分别放入 3 个独立地址的 guarded page；页地址由 OS 随机化且轮转时重新分配。
- 每秘密的加密密钥再拆成两份 XOR 掩码份额，分别保存在另外 2 个 guarded page 中；任何单页被读取都无法还原密钥。
- 所有分片页与密钥份额页空闲时均为不可访问状态。
- 读取通过 `with_bytes(|&[u8]| ...)` / `with_str(|&str| ...)`：在栈上合成密钥，解密到临时 guarded scratch 页，闭包结束后立即擦除并释放 scratch。任何分片或密钥份额被改写都会触发 AEAD 校验失败（`SecretError::Corrupted`）。
- **自动轮转**：默认每 16 次访问或 30 秒（`RotationPolicy` 可配置）重新生成密钥/nonce，写入新的随机 guarded pages，并擦除、解除映射旧页；每次访问后所有页重新封存。`rotate()` 可手动触发。
- `Debug` 只输出长度/代数/轮转次数，不包含秘密内容；Mutex 中毒时返回 `SecretError::Poisoned` 并拒绝继续读取（fail-closed）。
- 秘密长度、代数、轮转次数、访问计数可查询。

### 2.3 `harden_process()`

- Unix：`setrlimit(RLIMIT_CORE, 0)` 禁止 core dump；Linux 额外 `prctl(PR_SET_DUMPABLE, 0)`，阻止同用户进程通过 ptrace / `/proc/<pid>/mem` 读取本进程。
- Windows：`SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX)` 抑制系统错误/崩溃对话框（完整 WER 转储关闭仍需后续注册表/驱动或 `WerSetFlags` 接入）。
- 在 `main` 启动时调用一次。

## 3. `lilac-integrity`：内存完整性检查

`verify_now()` 执行四项检查，`security_gate(max_age)` 在有致命失败时返回错误：

| 检查项 | 内容 | 级别 |
|---|---|---|
| `debugger` | Linux：遍历 `/proc/self/task/*/status` 检查任意线程 `TracerPid != 0`；Windows：`IsDebuggerPresent`、`CheckRemoteDebuggerPresent`、`NtQueryInformationProcess(ProcessDebugPort / ProcessDebugObjectHandle / ProcessDebugFlags)`。内核调试器/虚拟化层不在用户态检查范围（此前 `NtQuerySystemInformation(SystemKernelDebuggerInformation)` 在 VBS/Hyper-V 环境误报，已移除） | 致命 |
| `image-text` | Linux 解析 ELF64、Windows 解析 PE32+：逐个哈希可执行节并与进程内映射页比对，检测 inline hook、运行时补丁。Windows 会按实际 ASLR 加载基址对磁盘文件应用 PE 基址重定位（`DIR64`/`HIGHLOW`）后再计算期望摘要，避免把合法的 `.text` 重定位指针误报为篡改 | 致命 |
| `memory-protections` | Linux 解析 `/proc/self/maps`，Windows `VirtualQuery` 遍历地址空间：扫描可写可执行（RWX）映射；自身映像出现 RWX 为致命，其它匿名/JIT/图形驱动 RWX 仅告警 | 自身致命，其它告警 |
| `loader-environment` | 检测 `LD_PRELOAD`、`LD_AUDIT`、`DYLD_INSERT_LIBRARIES` 非空 | 告警 |

说明：

- `verify_cached(max_age)` 用进程内缓存避免高频秘密读取时重复哈希大段代码；`max_age == 0` 强制全新扫描。
- 错误信息不包含秘密，只包含检查项与摘要/地址范围。
- 损坏文件解析/映射校验失败按致命处理（fail-closed）。

## 4. 应用与保险库接入

### 保险库（`lilac-vault`）

- `Vault.dek` 类型从 `Option<Zeroizing<[u8; 32]>>` 改为 `Option<DynamicSecret>`。
- 解锁/首次初始化/修改主密码生成 DEK 后通过 `install_dek()` 立即封入 `DynamicSecret`。
- 每次加解密通过 `require_dek()` 短暂取出 `Zeroizing<[u8; 32]>` 副本，操作结束即擦除；`lock()` 直接丢弃 `DynamicSecret`，5 个分片/份额页全部擦除并解除映射。
- `VaultError::SecureMemory` 报告安全内存分配/保护失败。

### 后端（`Store`）

- 新增 `Store::check_integrity(fresh)` 门禁。
- `Store::open` 在打开 SQLite 前执行全新完整性校验；失败则不打开保险库，写入中文 `init_error` / `open_warning` 阻止访问。
- `unlock_with_password`、`unlock_with_keychain`、`enable_master_password`、`disable_master_password` 每次执行前强制全新校验。
- `get_secret` / `set_secret` 每次执行前校验（2 秒短缓存，同一操作内避免重复哈希）；`get_secret` 返回 `Option<Zeroizing<String>>`，去掉原先经 `Store` 转换时产生的明文 `String` 副本。
- SSH/SFTP 适配层（`ssh_backend`）所有密码、私钥口令、TOTP 密钥继续使用 `Zeroizing` 包装，避免不必要的 `String` 复制；`prepare_connection` 额外校验完整性。
- `proxy_password` 读取与主密码/首次设置/重复主机复制等路径使用 `Zeroizing` 局部变量。

### 应用（`LilacApp`）

- 建立终端连接、打开 SFTP 前强制 `ensure_integrity`：失败则自动锁定保险库、关闭会话/标签并弹出中文错误 Toast。
- 解锁后每 10 秒后台发送 `UiEvent::SecuritySweep` 做一次全新完整性扫描；若失败，自动锁定保险库、清空终端/标签与内存秘密并提示。
- 主密码/首次设置/代理密码输入值在提交处理时立即包装为 `Zeroizing<String>`。
- 所有门禁错误通过现有 Toast/解锁错误提示显示（不记录秘密）。

## 5. 验证结果

- 单元测试：`lilac-mem` 13 项、`lilac-integrity` 8 项全部通过（全工作区 196 项单元/集成测试 + 2 项文档测试通过）。
  - 覆盖：`DynamicSecret` 空/短/长/Unicode 数据往返；空闲分片与密钥份额不可访问；访问阈值触发代数递增与轮转；手动轮转；分片篡改触发 AEAD 失败；并发访问串行化；panic 后 Mutex 中毒 fail-closed；`GuardedPage` 保护切换与随机非连续地址；`harden_process` 禁用 core dump 与 `PR_GET_DUMPABLE == 0`。
  - `lilac-integrity`：正常进程全部检查通过且代码段摘要存在；运行时用 `mprotect` 篡改自身 `.text` 一个字节后 `image-text` 检出哈希不匹配，恢复后再次通过；合成 PE 测试验证 `DIR64` 正/负加载偏移重定位、原磁盘字节不被修改及异常重定位表拒绝；致命/告警汇总逻辑测试。
- 调试器检测实测：`strace -f cargo test -p lilac-integrity ...` 下，`verify_now()` 明确报告 `debugger：检测到调试器或跟踪：TracerPid=<pid>` 并使测试失败（符合预期）。
- 保险库门禁实测：`strace -f cargo test --lib backend::tests::real_vault_round_trips_hosts_groups_and_secrets` 下，`Store::open` 返回错误 `Some("内存完整性校验失败，已阻止访问保险库：debugger：检测到调试器或跟踪：TracerPid=<pid>")`，保险库未打开。
- Xvfb + lavapipe 真实 GUI 实测：
  - 全新数据目录首次启动 → 设置主密码 → 进入欢迎页（校验通过）；
  - 停留超过 10 秒收到周期扫描，无错误 Toast、保持解锁；
  - 点击标题栏锁定 → 输入主密码解锁成功（全新完整性校验 + DynamicSecret DEK 加载正常）；
  - 未设置主密码的解锁态点击锁定 → 弹出「设置主密码并锁定」→ 启用后立即锁定 → 用新主密码解锁成功；取消对话框保持解锁；无主密码且被强制锁定/重启锁定到无主密码状态时，只显示系统钥匙串解锁入口或明确的无解锁方式提示，不再要求输入不存在的主密码。
- Windows 交叉编译检查：`cargo check --target x86_64-pc-windows-gnu` 全工作区通过（包含新增 `lilac-mem` / `lilac-integrity` 的 Windows FFI 分支；PE 重定位修复后重新构建 release exe；Windows 真机行为仍需后续测试）。

## 6. 后续路线（尚未实现）

1. **内核守卫驱动（Windows x64）**：`ObRegisterCallbacks` 剥离外部进程对 Lilac 的 VM_READ/VM_WRITE/VM_OPERATION/CREATE_THREAD 等句柄权限；`PsSetCreateThreadNotifyRoutineEx` / `PsSetLoadImageNotifyRoutineEx` 阻止远程线程与未签名模块；内核侧按需完整性扫描与 IOCTL 门禁；驱动需 EV 证书 + Microsoft Attestation/WHQL 签名，并适配 HVCI。
2. **CR3 漂移 / EPT 隐藏页**：真正的页表切换需要内核驱动或 VT-x/AMD-V hypervisor；可对秘密物理页做 EPT 按 guest CR3 + RIP 白名单映射，其它访问触发 EPT violation。需处理与 Hyper-V/VBS/WSL2/VMware/杀软冲突、嵌套虚拟化与多核 TLB 失效，建议作为可选最高安全模式并仅在受控环境启用。
3. **硬件托管**：SSH Agent 优先、Windows Hello/TPM 封装主密钥、FIDO2 安全密钥；将高价值密钥移出进程。
4. **签名清单/代码签名**：构建时生成并签名节哈希清单，配合 Authenticode/内核校验发现磁盘二进制替换。
5. **周边防护**：剪贴板排除历史/云同步与定时清除、密码弹窗 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`、空闲自动锁定、Windows Hello 解锁门禁。
6. **反调试扩展**：硬件断点寄存器检测、自身模块完整性白名单、随机化检查点与凭据 broker 进程隔离。
