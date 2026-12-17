//! Minimal Windows FFI declarations used by the user-mode integrity checks.
//! Declared directly so the checks compile with both MSVC and MinGW targets
//! without pulling in an extra runtime dependency.

use core::ffi::c_void;

pub(crate) const PAGE_EXECUTE_READWRITE: u32 = 0x40;
pub(crate) const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
pub(crate) const MEM_COMMIT: u32 = 0x1000;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct MemoryBasicInformation {
    pub base_address: *mut c_void,
    pub allocation_base: *mut c_void,
    pub allocation_protect: u32,
    pub partition_id: u16,
    pub _padding: u16,
    pub region_size: usize,
    pub state: u32,
    pub protect: u32,
    pub region_type: u32,
}

const _: () = assert!(core::mem::size_of::<MemoryBasicInformation>() == 48);

#[repr(C)]
pub(crate) struct SystemKernelDebuggerInformation {
    pub debugger_enabled: u8,
    pub debugger_not_present: u8,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub(crate) fn IsDebuggerPresent() -> i32;
    pub(crate) fn CheckRemoteDebuggerPresent(
        h_process: *mut c_void,
        pb_debugger_present: *mut i32,
    ) -> i32;
    pub(crate) fn GetCurrentProcess() -> *mut c_void;
    pub(crate) fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    pub(crate) fn VirtualQuery(
        lp_address: *const c_void,
        lp_buffer: *mut MemoryBasicInformation,
        dw_length: usize,
    ) -> usize;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    pub(crate) fn NtQueryInformationProcess(
        process_handle: *mut c_void,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
    pub(crate) fn NtQuerySystemInformation(
        system_information_class: u32,
        system_information: *mut c_void,
        system_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}
