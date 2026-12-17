//! `lilac-integrity` — user-mode memory integrity checks for Lilac.
//!
//! The checks are intentionally usable as a gate before sensitive operations
//! (unlocking the vault, decrypting credentials, connecting to a host):
//!
//! 1. **Debugger / tracer detection**: `TracerPid` on Linux;
//!    `IsDebuggerPresent`, `CheckRemoteDebuggerPresent` and
//!    `NtQueryInformationProcess` (DebugPort / DebugObjectHandle / DebugFlags)
//!    on Windows. Kernel debuggers and hypervisors are outside user-mode scope.
//! 2. **Image text integrity**: hashes every executable section of the on-disk
//!    binary (ELF on Linux, PE on Windows) and compares it to the pages mapped
//!    into the running process, detecting inline hooks, patches and hot-patching.
//!    On Windows the expected bytes are produced by applying PE base
//!    relocations for the actual ASLR load address before hashing.
//! 3. **Writable+executable memory scan**: flags unexpected RWX mappings and
//!    treats an RWX mapping of Lilac's own image as fatal tampering.
//! 4. **Loader environment check**: flags `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`
//!    as a warning.
//!
//! See `docs/security.md` for the full layered plan, including the future
//! kernel guard driver and EPT/CR3 page hiding.

mod image;
#[cfg(target_os = "linux")]
mod linux;
mod platform;
#[cfg(windows)]
mod win;

use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use thiserror::Error;

#[cfg(test)]
pub(crate) static INTEGRITY_TEST_LOCK: Mutex<()> = Mutex::new(());

/// How serious a failed check is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Failure blocks sensitive operations and locks the vault.
    Fatal,
    /// Reported for visibility but does not block normal operation.
    Warning,
}

/// Result of one integrity check.
#[derive(Clone, Debug)]
pub struct CheckResult {
    pub name: &'static str,
    pub passed: bool,
    pub severity: Severity,
    pub detail: String,
}

impl CheckResult {
    fn pass(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            passed: true,
            severity: Severity::Fatal,
            detail: detail.into(),
        }
    }

    fn fatal(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            passed: false,
            severity: Severity::Fatal,
            detail: detail.into(),
        }
    }

    fn warning(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            passed: false,
            severity: Severity::Warning,
            detail: detail.into(),
        }
    }
}

/// Aggregated result of a memory integrity sweep.
#[derive(Clone, Debug)]
pub struct IntegrityReport {
    pub checks: Vec<CheckResult>,
    pub text_sha256: Option<String>,
}

impl IntegrityReport {
    /// True when no fatal check failed (warnings do not block).
    pub fn is_ok(&self) -> bool {
        !self
            .checks
            .iter()
            .any(|check| !check.passed && check.severity == Severity::Fatal)
    }

    /// Fatal failures only.
    pub fn fatal_failures(&self) -> Vec<&CheckResult> {
        self.checks
            .iter()
            .filter(|check| !check.passed && check.severity == Severity::Fatal)
            .collect()
    }

    /// Non-blocking warnings.
    pub fn warnings(&self) -> Vec<&CheckResult> {
        self.checks
            .iter()
            .filter(|check| !check.passed && check.severity == Severity::Warning)
            .collect()
    }

    /// Format fatal failures for logs / UI error messages.
    pub fn failure_summary(&self) -> String {
        self.fatal_failures()
            .into_iter()
            .map(|check| format!("{}：{}", check.name, check.detail))
            .collect::<Vec<_>>()
            .join("；")
    }

    /// Human-readable one-line summary (Chinese, for UI toasts).
    pub fn summary(&self) -> String {
        if self.is_ok() {
            let warnings = self.warnings().len();
            if warnings == 0 {
                "内存完整性校验通过".to_string()
            } else {
                format!("内存完整性校验通过（{warnings} 条非阻塞警告）")
            }
        } else {
            format!("内存完整性校验失败：{}", self.failure_summary())
        }
    }
}

/// Error returned by [`security_gate`] when a fatal integrity check failed.
#[derive(Clone, Debug, Error)]
pub enum IntegrityError {
    #[error("内存完整性校验失败：{0}")]
    Failed(String),
}

impl IntegrityError {
    pub fn message(&self) -> String {
        match self {
            IntegrityError::Failed(detail) => detail.clone(),
        }
    }
}

/// Run all user-mode integrity checks immediately.
pub fn verify_now() -> IntegrityReport {
    let mut checks = Vec::with_capacity(4);
    let mut text_sha256 = None;

    // 1. Debugger / tracer.
    match platform::detect_debugger() {
        Ok(()) => checks.push(CheckResult::pass("debugger", "未检测到调试器或跟踪进程")),
        Err(reasons) => checks.push(CheckResult::fatal(
            "debugger",
            format!("检测到调试器或跟踪：{reasons}"),
        )),
    }

    // 2. On-disk vs in-memory executable sections.
    match image::self_image_integrity() {
        Ok(digest) => {
            text_sha256 = Some(digest.sha256.clone());
            checks.push(CheckResult::pass(
                "image-text",
                format!(
                    "{} 个可执行节 / {} 字节，SHA-256 {}",
                    digest.sections, digest.bytes, digest.sha256
                ),
            ));
        }
        Err(err) => checks.push(CheckResult::fatal(
            "image-text",
            format!("代码段完整性校验失败：{err}"),
        )),
    }

    // 3. Writable + executable mappings.
    match platform::scan_memory_protections() {
        platform::MemoryScan::Clean => checks.push(CheckResult::pass(
            "memory-protections",
            "未发现可写可执行（RWX）映射",
        )),
        platform::MemoryScan::Suspicious(regions) => checks.push(CheckResult::warning(
            "memory-protections",
            format!(
                "发现 {} 个可写可执行映射（可能是 JIT/显卡驱动）：{}",
                regions.len(),
                preview_regions(&regions)
            ),
        )),
        platform::MemoryScan::Tampered(regions) => checks.push(CheckResult::fatal(
            "memory-protections",
            format!("自身映像存在可写可执行映射：{}", preview_regions(&regions)),
        )),
    }

    // 4. Loader environment injection.
    checks.push(check_loader_environment());

    IntegrityReport {
        checks,
        text_sha256,
    }
}

fn preview_regions(regions: &[String]) -> String {
    let mut out = regions
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    if regions.len() > 3 {
        out.push_str(&format!("; … 共 {} 个", regions.len()));
    }
    out
}

fn check_loader_environment() -> CheckResult {
    let mut injected = Vec::new();
    for var in ["LD_PRELOAD", "LD_AUDIT", "DYLD_INSERT_LIBRARIES"] {
        if let Ok(value) = std::env::var(var)
            && !value.trim().is_empty()
        {
            injected.push(format!("{var}={value}"));
        }
    }
    if injected.is_empty() {
        CheckResult::pass("loader-environment", "未发现动态库预加载环境变量")
    } else {
        CheckResult::warning(
            "loader-environment",
            format!("检测到动态库预加载环境变量：{}", injected.join(", ")),
        )
    }
}

/// Cached integrity check. `max_age == Duration::ZERO` forces a fresh sweep.
pub fn verify_cached(max_age: Duration) -> IntegrityReport {
    static CACHE: OnceLock<Mutex<Option<(Instant, IntegrityReport)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    if !max_age.is_zero()
        && let Some((checked_at, report)) = guard.as_ref()
        && checked_at.elapsed() <= max_age
    {
        return report.clone();
    }
    let report = verify_now();
    *guard = Some((Instant::now(), report.clone()));
    report
}

/// Gate a sensitive operation on a successful integrity sweep.
///
/// Use `max_age = Duration::ZERO` before unlock / connection / key release and
/// a short cache (for example 2 seconds) for repeated secret reads within one
/// operation.
pub fn security_gate(max_age: Duration) -> Result<IntegrityReport, IntegrityError> {
    let report = verify_cached(max_age);
    if report.is_ok() {
        Ok(report)
    } else {
        Err(IntegrityError::Failed(report.failure_summary()))
    }
}

impl fmt::Display for IntegrityReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_now_passes_in_normal_test_process() {
        let _guard = INTEGRITY_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let report = verify_now();
        assert!(
            report.is_ok(),
            "unexpected integrity failure: {}",
            report.failure_summary()
        );
        assert_eq!(
            report.checks.iter().map(|c| c.name).collect::<Vec<_>>(),
            vec![
                "debugger",
                "image-text",
                "memory-protections",
                "loader-environment"
            ]
        );
        assert!(report.text_sha256.is_some());
        assert!(report.summary().contains("通过"));
    }

    #[test]
    fn security_gate_returns_ok_and_is_cached() {
        let _guard = INTEGRITY_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let first = security_gate(Duration::ZERO).expect("fresh gate");
        let second = security_gate(Duration::from_secs(60)).expect("cached gate");
        assert_eq!(first.text_sha256, second.text_sha256);
    }

    #[test]
    fn report_failure_summary_only_includes_fatal_checks() {
        let report = IntegrityReport {
            checks: vec![
                CheckResult::warning("warn", "jit"),
                CheckResult::fatal("dbg", "TracerPid=42"),
            ],
            text_sha256: None,
        };
        assert!(!report.is_ok());
        assert_eq!(report.warnings().len(), 1);
        assert_eq!(report.fatal_failures().len(), 1);
        assert!(report.failure_summary().contains("dbg"));
        assert!(!report.failure_summary().contains("warn"));
        assert!(report.summary().starts_with("内存完整性校验失败"));
    }
}
