//! Page-aligned allocations surrounded by guard pages, locked into RAM and
//! excluded from core dumps where the platform supports it.
//!
//! Each page is allocated at a random-looking address chosen by the OS, with a
//! random number of `PROT_NONE` / `PAGE_NOACCESS` pages before and after the
//! payload. When idle, the payload pages themselves are also set inaccessible
//! and the only key to read them back is kept in another protected page. On
//! drop the payload is made accessible again, wiped with volatile writes
//! (`zeroize`), unlocked and returned to the OS.

use std::io;
use std::sync::OnceLock;

use rand::RngCore as _;
use zeroize::Zeroize;

#[cfg(unix)]
use std::ffi::c_void;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(
        lp_address: *mut core::ffi::c_void,
        dw_size: usize,
        fl_allocation_type: u32,
        fl_protect: u32,
    ) -> *mut core::ffi::c_void;
    fn VirtualFree(lp_address: *mut core::ffi::c_void, dw_size: usize, dw_free_type: u32) -> i32;
    fn VirtualProtect(
        lp_address: *mut core::ffi::c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
    fn VirtualLock(lp_address: *mut core::ffi::c_void, dw_size: usize) -> i32;
    fn VirtualUnlock(lp_address: *mut core::ffi::c_void, dw_size: usize) -> i32;
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_madvise {
    pub const MADV_DONTDUMP: i32 = 16;
    pub const MADV_WIPEONFORK: i32 = 18;
}

pub(crate) fn page_size() -> usize {
    static PAGE_SIZE: OnceLock<usize> = OnceLock::new();
    *PAGE_SIZE.get_or_init(|| {
        #[cfg(unix)]
        {
            let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if size > 0 { size as usize } else { 4096 }
        }
        #[cfg(windows)]
        {
            // Windows x64 uses 4 KiB pages for user allocations.
            4096
        }
        #[cfg(not(any(unix, windows)))]
        {
            4096
        }
    })
}

fn random_guard_pages() -> usize {
    let mut byte = [0u8; 1];
    rand::rng().fill_bytes(&mut byte);
    1 + usize::from(byte[0] % 3)
}

pub(crate) struct GuardedPage {
    base: *mut u8,
    map_len: usize,
    payload: *mut u8,
    payload_region_len: usize,
    payload_len: usize,
    locked: bool,
    accessible: bool,
}

// GuardedPage owns its allocation exclusively and is only shared while held in
// a `Mutex` inside `DynamicSecret`.
unsafe impl Send for GuardedPage {}

impl GuardedPage {
    /// Allocate a guarded page containing `data` and leave it accessible.
    pub(crate) fn new(data: &[u8]) -> io::Result<Self> {
        let mut page = Self::allocate(data.len())?;
        page.write_bytes(data)?;
        Ok(page)
    }

    /// Allocate a guarded page with `len` zeroed bytes.
    pub(crate) fn new_zeroed(len: usize) -> io::Result<Self> {
        Self::allocate(len)
    }

    fn allocate(capacity: usize) -> io::Result<Self> {
        let page_size = page_size();
        let payload_region_len = capacity.max(1).div_ceil(page_size) * page_size;
        let front_guard = random_guard_pages() * page_size;
        let back_guard = random_guard_pages() * page_size;
        let map_len = front_guard
            .checked_add(payload_region_len)
            .and_then(|v| v.checked_add(back_guard))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "secret too large"))?;

        let base = platform_alloc(map_len)?;
        let payload = unsafe { base.add(front_guard) };

        // Protect the leading and trailing guard pages; keep the payload region
        // read/write while we fill it.
        if let Err(err) = platform_protect(base, front_guard, false) {
            platform_free(base, map_len);
            return Err(err);
        }
        if let Err(err) = platform_protect(
            unsafe { payload.add(payload_region_len) },
            back_guard,
            false,
        ) {
            platform_free(base, map_len);
            return Err(err);
        }

        let locked = platform_lock(payload, payload_region_len);
        let _ = platform_exclude_from_dump(payload, payload_region_len);

        Ok(Self {
            base,
            map_len,
            payload,
            payload_region_len,
            payload_len: capacity,
            locked,
            accessible: true,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.payload_len
    }

    #[cfg(test)]
    pub(crate) fn is_accessible(&self) -> bool {
        self.accessible
    }

    #[cfg(test)]
    pub(crate) fn payload_addr(&self) -> usize {
        self.payload as usize
    }

    /// Make the payload pages readable/writable or inaccessible.
    pub(crate) fn set_accessible(&mut self, accessible: bool) -> io::Result<()> {
        if self.accessible == accessible {
            return Ok(());
        }
        platform_protect(self.payload, self.payload_region_len, accessible)?;
        self.accessible = accessible;
        Ok(())
    }

    pub(crate) fn seal_inaccessible(&mut self) -> io::Result<()> {
        self.set_accessible(false)
    }

    fn write_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() != self.payload_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "secret length mismatch",
            ));
        }
        self.require_accessible()?;
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.payload, data.len());
        }
        Ok(())
    }

    fn require_accessible(&self) -> io::Result<()> {
        if self.accessible {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "secret page is sealed",
            ))
        }
    }

    /// View of the logical payload (requires the page to be accessible).
    pub(crate) fn bytes(&self) -> io::Result<&[u8]> {
        self.require_accessible()?;
        Ok(unsafe { std::slice::from_raw_parts(self.payload, self.payload_len) })
    }

    /// Mutable view of the full payload capacity.
    pub(crate) fn bytes_mut(&mut self) -> io::Result<&mut [u8]> {
        self.require_accessible()?;
        Ok(unsafe { std::slice::from_raw_parts_mut(self.payload, self.payload_len) })
    }

    pub(crate) fn set_len(&mut self, len: usize) -> io::Result<()> {
        if len > self.payload_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "length exceeds guarded page capacity",
            ));
        }
        self.payload_len = len;
        Ok(())
    }

    /// Copy the payload into `dst`, then immediately seal the page again.
    pub(crate) fn copy_out(&mut self, dst: &mut [u8]) -> io::Result<()> {
        if dst.len() != self.payload_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "copy_out length mismatch",
            ));
        }
        self.set_accessible(true)?;
        dst.copy_from_slice(unsafe { std::slice::from_raw_parts(self.payload, self.payload_len) });
        self.set_accessible(false)?;
        Ok(())
    }
}

impl Drop for GuardedPage {
    fn drop(&mut self) {
        // Re-enable access so we can wipe the payload; if protection toggling
        // fails we skip the wipe rather than faulting on an inaccessible page.
        let _ = self.set_accessible(true);
        if self.accessible {
            let region =
                unsafe { std::slice::from_raw_parts_mut(self.payload, self.payload_region_len) };
            region.zeroize();
        }
        if self.locked {
            platform_unlock(self.payload, self.payload_region_len);
            self.locked = false;
        }
        platform_free(self.base, self.map_len);
        self.base = std::ptr::null_mut();
        self.payload = std::ptr::null_mut();
    }
}

#[cfg(unix)]
fn platform_alloc(len: usize) -> io::Result<*mut u8> {
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(ptr.cast::<u8>())
}

#[cfg(unix)]
fn platform_protect(ptr: *mut u8, len: usize, accessible: bool) -> io::Result<()> {
    let prot = if accessible {
        libc::PROT_READ | libc::PROT_WRITE
    } else {
        libc::PROT_NONE
    };
    let rc = unsafe { libc::mprotect(ptr.cast::<c_void>(), len, prot) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn platform_lock(ptr: *mut u8, len: usize) -> bool {
    unsafe { libc::mlock(ptr.cast::<c_void>(), len) == 0 }
}

#[cfg(unix)]
fn platform_unlock(ptr: *mut u8, len: usize) {
    unsafe {
        libc::munlock(ptr.cast::<c_void>(), len);
    }
}

#[cfg(unix)]
fn platform_exclude_from_dump(ptr: *mut u8, len: usize) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        // Best effort: MADV_DONTDUMP excludes the range from core dumps and
        // MADV_WIPEONFORK zeroes it in forked children.
        let _ = libc::madvise(ptr.cast::<c_void>(), len, linux_madvise::MADV_DONTDUMP);
        let _ = libc::madvise(ptr.cast::<c_void>(), len, linux_madvise::MADV_WIPEONFORK);
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (ptr, len);
    }
    Ok(())
}

#[cfg(unix)]
fn platform_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        unsafe {
            libc::munmap(ptr.cast::<c_void>(), len);
        }
    }
}

#[cfg(windows)]
const MEM_COMMIT_RESERVE: u32 = 0x0000_3000;
#[cfg(windows)]
const MEM_RELEASE: u32 = 0x0000_8000;
#[cfg(windows)]
const PAGE_NOACCESS: u32 = 0x01;
#[cfg(windows)]
const PAGE_READWRITE: u32 = 0x04;

#[cfg(windows)]
fn platform_alloc(len: usize) -> io::Result<*mut u8> {
    let ptr = unsafe {
        VirtualAlloc(
            std::ptr::null_mut(),
            len,
            MEM_COMMIT_RESERVE,
            PAGE_READWRITE,
        )
    };
    if ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(ptr.cast::<u8>())
}

#[cfg(windows)]
fn platform_protect(ptr: *mut u8, len: usize, accessible: bool) -> io::Result<()> {
    let mut old = 0u32;
    let rc = unsafe {
        VirtualProtect(
            ptr.cast::<core::ffi::c_void>(),
            len,
            if accessible {
                PAGE_READWRITE
            } else {
                PAGE_NOACCESS
            },
            &mut old,
        )
    };
    if rc != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn platform_lock(ptr: *mut u8, len: usize) -> bool {
    unsafe { VirtualLock(ptr.cast::<core::ffi::c_void>(), len) != 0 }
}

#[cfg(windows)]
fn platform_unlock(ptr: *mut u8, len: usize) {
    unsafe {
        VirtualUnlock(ptr.cast::<core::ffi::c_void>(), len);
    }
}

#[cfg(windows)]
fn platform_exclude_from_dump(_ptr: *mut u8, _len: usize) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn platform_free(ptr: *mut u8, len: usize) {
    let _ = len;
    if !ptr.is_null() {
        unsafe {
            VirtualFree(ptr.cast::<core::ffi::c_void>(), 0, MEM_RELEASE);
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn platform_alloc(_len: usize) -> io::Result<*mut u8> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "guarded pages are not supported on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn platform_protect(_ptr: *mut u8, _len: usize, _accessible: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "guarded pages are not supported on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn platform_lock(_ptr: *mut u8, _len: usize) -> bool {
    false
}

#[cfg(not(any(unix, windows)))]
fn platform_unlock(_ptr: *mut u8, _len: usize) {}

#[cfg(not(any(unix, windows)))]
fn platform_exclude_from_dump(_ptr: *mut u8, _len: usize) -> io::Result<()> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn platform_free(_ptr: *mut u8, _len: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_page_roundtrips_and_toggles_protection() {
        let mut page = GuardedPage::new(b"secret-bytes").unwrap();
        assert!(page.is_accessible());
        assert_eq!(page.bytes().unwrap(), b"secret-bytes");
        page.seal_inaccessible().unwrap();
        assert!(!page.is_accessible());
        assert!(page.bytes().is_err());
        let mut out = [0u8; 12];
        page.copy_out(&mut out).unwrap();
        assert_eq!(&out, b"secret-bytes");
        assert!(!page.is_accessible());
    }

    #[test]
    fn guarded_page_handles_empty_payload() {
        let mut page = GuardedPage::new(&[]).unwrap();
        assert_eq!(page.len(), 0);
        page.seal_inaccessible().unwrap();
        let mut out: [u8; 0] = [];
        page.copy_out(&mut out).unwrap();
        assert!(!page.is_accessible());
    }

    #[test]
    fn guarded_pages_use_separate_non_contiguous_addresses() {
        let a = GuardedPage::new(&[1u8; 64]).unwrap();
        let b = GuardedPage::new(&[2u8; 64]).unwrap();
        let addr_a = a.payload_addr();
        let addr_b = b.payload_addr();
        let page = page_size();
        assert_ne!(addr_a, addr_b);
        // Guard pages ensure payloads are at least one page apart.
        assert!(addr_a.abs_diff(addr_b) >= page);
    }
}
