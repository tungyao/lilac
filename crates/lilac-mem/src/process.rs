//! Process-wide user-mode hardening: disable core dumps, mark the process
//! non-dumpable on Linux, and suppress crash dialogs on Windows.

/// Summary of best-effort process hardening applied by [`harden_process`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardeningReport {
    /// Core dumps were disabled via `setrlimit(RLIMIT_CORE, 0)` (Unix) or the
    /// platform crash reporting path was suppressed on a best-effort basis.
    pub core_dumps_disabled: bool,
    /// `PR_SET_DUMPABLE` was set to 0 so same-user processes cannot ptrace or
    /// read `/proc/<pid>/mem` (Linux).
    pub dump_protection: bool,
    /// System crash / error dialogs were suppressed (Windows `SetErrorMode`).
    pub crash_dialogs_disabled: bool,
}

/// Apply user-mode process hardening. Safe to call more than once.
pub fn harden_process() -> HardeningReport {
    #[cfg(unix)]
    {
        let mut report = HardeningReport::default();

        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let rc = unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) };
        report.core_dumps_disabled = rc == 0;

        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let rc = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
            report.dump_protection = rc == 0;
        }

        report
    }

    #[cfg(windows)]
    {
        const SEM_FAILCRITICALERRORS: u32 = 0x0001;
        const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
        const SEM_NOOPENFILEERRORBOX: u32 = 0x8000;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetErrorMode(u_mode: u32) -> u32;
        }

        let _ = unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX)
        };
        HardeningReport {
            core_dumps_disabled: false,
            dump_protection: false,
            crash_dialogs_disabled: true,
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        HardeningReport::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn hardening_disables_core_dumps() {
        let report = harden_process();
        assert!(report.core_dumps_disabled);
        let mut limit = libc::rlimit {
            rlim_cur: 1,
            rlim_max: 1,
        };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut limit) }, 0);
        assert_eq!(limit.rlim_cur, 0);
        assert_eq!(limit.rlim_max, 0);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            assert!(report.dump_protection);
            let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
            assert_eq!(dumpable, 0);
        }
    }
}
