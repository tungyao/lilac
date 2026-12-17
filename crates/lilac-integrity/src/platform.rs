//! User-mode debugger detection and suspicious memory-protection scanning.

/// Outcome of scanning the process address space for writable+executable pages.
#[derive(Clone, Debug)]
pub(crate) enum MemoryScan {
    Clean,
    Suspicious(Vec<String>),
    Tampered(Vec<String>),
}

/// Detect a user-mode or kernel debugger attached to this process.
///
/// Returns `Ok(())` when no debugger is detected, or `Err(reasons)` with the
/// indicators that fired.
pub(crate) fn detect_debugger() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        use std::fs;
        use std::path::PathBuf;

        let mut status_paths: Vec<PathBuf> = Vec::new();
        if let Ok(tasks) = fs::read_dir("/proc/self/task") {
            for entry in tasks.flatten() {
                status_paths.push(entry.path().join("status"));
            }
        }
        if status_paths.is_empty() {
            status_paths.push(PathBuf::from("/proc/self/status"));
        }

        let mut reasons = Vec::new();
        for path in status_paths {
            let Ok(status) = fs::read_to_string(&path) else {
                continue;
            };
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("TracerPid:") {
                    let tracer = rest.trim();
                    if tracer != "0" && !tracer.is_empty() {
                        reasons.push(format!("TracerPid={tracer}"));
                    }
                }
            }
        }
        reasons.sort();
        reasons.dedup();
        if reasons.is_empty() {
            Ok(())
        } else {
            Err(reasons.join(", "))
        }
    }

    #[cfg(windows)]
    {
        use core::ffi::c_void;

        use crate::win::{
            CheckRemoteDebuggerPresent, GetCurrentProcess, IsDebuggerPresent,
            NtQueryInformationProcess, NtQuerySystemInformation, SystemKernelDebuggerInformation,
        };

        let mut reasons: Vec<String> = Vec::new();
        if unsafe { IsDebuggerPresent() } != 0 {
            reasons.push("IsDebuggerPresent".into());
        }
        let mut remote_present = 0i32;
        let ok = unsafe { CheckRemoteDebuggerPresent(GetCurrentProcess(), &mut remote_present) };
        if ok != 0 && remote_present != 0 {
            reasons.push("CheckRemoteDebuggerPresent".into());
        }

        // ProcessDebugPort (7)
        let mut debug_port: usize = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                7,
                (&mut debug_port as *mut usize).cast::<c_void>(),
                core::mem::size_of::<usize>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status >= 0 && debug_port != 0 {
            reasons.push("ProcessDebugPort".into());
        }

        // ProcessDebugObjectHandle (0x1e); returns STATUS_PORT_NOT_SET when not debugged.
        let mut debug_object: usize = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                0x1e,
                (&mut debug_object as *mut usize).cast::<c_void>(),
                core::mem::size_of::<usize>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status >= 0 && debug_object != 0 {
            reasons.push("ProcessDebugObjectHandle".into());
        }

        // ProcessDebugFlags (0x1f): 0 means a debugger is attached.
        let mut debug_flags: u32 = 1;
        let status = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                0x1f,
                (&mut debug_flags as *mut u32).cast::<c_void>(),
                core::mem::size_of::<u32>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status >= 0 && debug_flags == 0 {
            reasons.push("ProcessDebugFlags".into());
        }

        // SystemKernelDebuggerInformation (0x23)
        let mut kd = SystemKernelDebuggerInformation {
            debugger_enabled: 0,
            debugger_not_present: 1,
        };
        let status = unsafe {
            NtQuerySystemInformation(
                0x23,
                (&mut kd as *mut SystemKernelDebuggerInformation).cast::<c_void>(),
                core::mem::size_of::<SystemKernelDebuggerInformation>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status >= 0 && kd.debugger_enabled != 0 {
            reasons.push("KernelDebugger".into());
        }

        if reasons.is_empty() {
            Ok(())
        } else {
            Err(reasons.join(", "))
        }
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Ok(())
    }
}

/// Scan our own address space for writable+executable mappings.
pub(crate) fn scan_memory_protections() -> MemoryScan {
    #[cfg(target_os = "linux")]
    {
        use crate::linux::{read_self_maps, self_exe_inode};

        let Ok(maps) = read_self_maps() else {
            return MemoryScan::Clean;
        };
        let exe_inode = self_exe_inode();
        let mut warnings = Vec::new();
        let mut tampered = Vec::new();
        for entry in maps {
            if !(entry.is_writable() && entry.is_executable()) {
                continue;
            }
            let label = format!(
                "0x{:x}-0x{:x} {} {}",
                entry.start,
                entry.end,
                entry.perms,
                if entry.path.is_empty() {
                    "<anonymous>"
                } else {
                    entry.path.as_str()
                }
            );
            if exe_inode.is_some_and(|inode| inode != 0 && entry.inode == inode) {
                tampered.push(label);
            } else {
                warnings.push(label);
            }
        }
        if !tampered.is_empty() {
            MemoryScan::Tampered(tampered)
        } else if !warnings.is_empty() {
            MemoryScan::Suspicious(warnings)
        } else {
            MemoryScan::Clean
        }
    }

    #[cfg(windows)]
    {
        use core::ffi::c_void;
        use core::mem::MaybeUninit;

        use crate::win::{
            GetModuleHandleW, MEM_COMMIT, MemoryBasicInformation, PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY, VirtualQuery,
        };

        let module_base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let mut warnings = Vec::new();
        let mut tampered = Vec::new();
        let mut address: usize = 0;
        loop {
            let mut mbi = MaybeUninit::<MemoryBasicInformation>::zeroed();
            let written = unsafe {
                VirtualQuery(
                    address as *const c_void,
                    mbi.as_mut_ptr(),
                    core::mem::size_of::<MemoryBasicInformation>(),
                )
            };
            if written == 0 {
                break;
            }
            let mbi = unsafe { mbi.assume_init() };
            let region_start = mbi.base_address as usize;
            let region_end = region_start.saturating_add(mbi.region_size);
            if mbi.region_size == 0 || region_start < address {
                break;
            }
            if mbi.state == MEM_COMMIT {
                let base_prot = mbi.protect & 0xff;
                if base_prot == PAGE_EXECUTE_READWRITE || base_prot == PAGE_EXECUTE_WRITECOPY {
                    let label = format!(
                        "0x{region_start:x}-0x{region_end:x} protect=0x{:x}",
                        mbi.protect
                    );
                    if module_base != 0 && mbi.allocation_base as usize == module_base {
                        tampered.push(label);
                    } else {
                        warnings.push(label);
                    }
                }
            }
            address = region_end;
            if address == 0 {
                break;
            }
        }
        if !tampered.is_empty() {
            MemoryScan::Tampered(tampered)
        } else if !warnings.is_empty() {
            MemoryScan::Suspicious(warnings)
        } else {
            MemoryScan::Clean
        }
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    {
        MemoryScan::Clean
    }
}
