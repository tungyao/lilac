//! Code-section integrity: hash the executable sections of the on-disk image
//! and compare them with the corresponding pages mapped into this process.
//! Detects inline hooks, hot-patching and text modifications in user mode.

use sha2::{Digest, Sha256};

/// Result of a successful image text integrity check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImageDigest {
    pub sha256: String,
    pub sections: usize,
    pub bytes: usize,
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(target_os = "linux")]
fn range_is_readable(maps: &[crate::linux::MapEntry], start: u64, len: u64) -> bool {
    let Some(end) = start.checked_add(len) else {
        return false;
    };
    let mut cursor = start;
    while cursor < end {
        let Some(entry) = maps
            .iter()
            .find(|entry| entry.is_readable() && entry.start <= cursor && cursor < entry.end)
        else {
            return false;
        };
        cursor = entry.end.min(end);
    }
    true
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, String> {
    let bytes = data
        .get(offset..offset + 2)
        .ok_or_else(|| "映像头部越界".to_string())?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, String> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or_else(|| "映像头部越界".to_string())?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64, String> {
    let bytes = data
        .get(offset..offset + 8)
        .ok_or_else(|| "映像头部越界".to_string())?;
    let mut arr = [0u8; 8];
    arr.copy_from_slice(bytes);
    Ok(u64::from_le_bytes(arr))
}

#[cfg(target_os = "linux")]
pub(crate) fn self_image_integrity() -> Result<ImageDigest, String> {
    use std::fs;

    use crate::linux::{find_self_exe_mapping_start, read_self_maps};

    let data = match fs::read("/proc/self/exe") {
        Ok(data) => data,
        Err(_) => {
            let exe = std::env::current_exe().map_err(|e| format!("无法获取自身路径：{e}"))?;
            fs::read(exe).map_err(|e| format!("无法读取自身可执行文件：{e}"))?
        }
    };

    if data.len() < 64 || &data[..4] != b"\x7fELF" {
        return Err("自身映像不是 ELF 文件".into());
    }
    if data[4] != 2 || data[5] != 1 {
        return Err("仅支持 64 位小端 ELF 映像".into());
    }
    let e_phoff = read_u64(&data, 32)? as usize;
    let e_shoff = read_u64(&data, 40)? as usize;
    let e_phentsize = read_u16(&data, 54)? as usize;
    let e_phnum = read_u16(&data, 56)? as usize;
    let e_shentsize = read_u16(&data, 58)? as usize;
    let e_shnum = read_u16(&data, 60)? as usize;
    if e_phentsize < 56 || e_shentsize < 64 || e_phnum == 0 || e_shnum == 0 {
        return Err("ELF 程序头/节表格式无效".into());
    }

    // Find the first PT_LOAD with file offset 0 to compute the load bias.
    let mut first_load_vaddr = None;
    for i in 0..e_phnum {
        let base = e_phoff
            .checked_add(i.checked_mul(e_phentsize).ok_or("ELF 程序头溢出")?)
            .ok_or("ELF 程序头溢出")?;
        let p_type = read_u32(&data, base)?;
        if p_type == 1 {
            let p_offset = read_u64(&data, base + 8)?;
            if p_offset == 0 {
                first_load_vaddr = Some(read_u64(&data, base + 16)?);
                break;
            }
        }
    }
    let first_load_vaddr = first_load_vaddr.ok_or("ELF 中未找到 PT_LOAD(offset=0)")?;

    let maps = read_self_maps()?;
    let map_start = find_self_exe_mapping_start(&maps)
        .ok_or_else(|| "无法在 /proc/self/maps 中定位自身映像基址".to_string())?;
    let mapped_vaddr = first_load_vaddr & !0xfff;
    let bias = map_start as i128 - mapped_vaddr as i128;
    if bias < 0 {
        return Err("自身映像加载基址异常".into());
    }

    let mut disk_hasher = Sha256::new();
    let mut mem_hasher = Sha256::new();
    let mut sections = 0usize;
    let mut bytes_total = 0usize;

    for i in 0..e_shnum {
        let base = e_shoff
            .checked_add(i.checked_mul(e_shentsize).ok_or("ELF 节表溢出")?)
            .ok_or("ELF 节表溢出")?;
        let sh_type = read_u32(&data, base + 4)?;
        let sh_flags = read_u64(&data, base + 8)?;
        let sh_addr = read_u64(&data, base + 16)?;
        let sh_offset = read_u64(&data, base + 24)? as usize;
        let sh_size = read_u64(&data, base + 32)? as usize;

        // SHT_PROGBITS with SHF_EXECINSTR
        if sh_type != 1 || (sh_flags & 0x4) == 0 || sh_size == 0 {
            continue;
        }
        let disk = data
            .get(sh_offset..sh_offset.checked_add(sh_size).ok_or("节大小溢出")?)
            .ok_or_else(|| "ELF 可执行节超出文件范围".to_string())?;

        let runtime_addr_i = bias + sh_addr as i128;
        if runtime_addr_i < 0 {
            return Err("ELF 节运行时地址无效".into());
        }
        let runtime_addr = runtime_addr_i as usize;
        let size_u64 = u64::try_from(sh_size).map_err(|_| "节大小无效".to_string())?;
        if !range_is_readable(&maps, runtime_addr as u64, size_u64) {
            return Err("ELF 可执行节不在可读映射内".into());
        }
        let memory = unsafe { std::slice::from_raw_parts(runtime_addr as *const u8, sh_size) };

        disk_hasher.update(size_u64.to_le_bytes());
        disk_hasher.update(disk);
        mem_hasher.update(size_u64.to_le_bytes());
        mem_hasher.update(memory);

        sections += 1;
        bytes_total += sh_size;
    }

    if sections == 0 {
        return Err("ELF 中未找到可执行节".into());
    }

    let disk_digest = hex_encode(&disk_hasher.finalize());
    let mem_digest = hex_encode(&mem_hasher.finalize());
    if disk_digest != mem_digest {
        return Err(format!(
            "代码段哈希不匹配（期望 {disk_digest}，内存 {mem_digest}）"
        ));
    }
    Ok(ImageDigest {
        sha256: mem_digest,
        sections,
        bytes: bytes_total,
    })
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug)]
struct PeSection {
    virtual_size: usize,
    virtual_address: usize,
    raw_size: usize,
    raw_ptr: usize,
    #[cfg_attr(not(windows), allow(dead_code))]
    characteristics: u32,
}

/// Parse the PE32+ headers and section table into bounds-checked sections.
#[cfg(any(windows, test))]
fn parse_pe32plus(data: &[u8]) -> Result<(usize, Vec<PeSection>), String> {
    if data.len() < 0x40 || &data[..2] != b"MZ" {
        return Err("自身映像不是 PE 文件".into());
    }
    let pe_offset = read_u32(data, 0x3c)? as usize;
    let pe_sig = data
        .get(pe_offset..pe_offset.checked_add(4).ok_or("PE 头偏移溢出")?)
        .ok_or_else(|| "PE 头越界".to_string())?;
    if pe_sig != b"PE\0\0" {
        return Err("PE 签名无效".into());
    }
    let coff = pe_offset.checked_add(4).ok_or("PE 头偏移溢出")?;
    let num_sections = read_u16(data, coff + 2)? as usize;
    let opt_size = read_u16(data, coff + 16)? as usize;
    let opt = coff.checked_add(20).ok_or("PE 可选头偏移溢出")?;
    if read_u16(data, opt)? != 0x20b {
        return Err("仅支持 PE32+ (x64) 映像".into());
    }
    let sections_offset = opt
        .checked_add(opt_size)
        .ok_or_else(|| "PE 可选头大小溢出".to_string())?;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let base_off = sections_offset
            .checked_add(i.checked_mul(40).ok_or("PE 节表溢出")?)
            .ok_or("PE 节表溢出")?;
        if base_off.checked_add(40).is_none_or(|end| end > data.len()) {
            return Err("PE 节表超出文件范围".into());
        }
        sections.push(PeSection {
            virtual_size: read_u32(data, base_off + 8)? as usize,
            virtual_address: read_u32(data, base_off + 12)? as usize,
            raw_size: read_u32(data, base_off + 16)? as usize,
            raw_ptr: read_u32(data, base_off + 20)? as usize,
            characteristics: read_u32(data, base_off + 36)?,
        });
    }
    Ok((opt, sections))
}

#[cfg(any(windows, test))]
fn pe_rva_to_file_offset(sections: &[PeSection], rva: u32) -> Option<usize> {
    let rva = rva as u64;
    for section in sections {
        let va = section.virtual_address as u64;
        let span = section.virtual_size.max(section.raw_size) as u64;
        if rva >= va && rva < va.saturating_add(span) {
            let delta = (rva - va) as usize;
            if delta < section.raw_size {
                return section.raw_ptr.checked_add(delta);
            }
        }
    }
    None
}

/// Produce the bytes the Windows loader will place in the image's sections by
/// applying PE base relocations for the observed load address delta.
///
/// `x86_64-pc-windows-gnu` binaries place at least one `DIR64` relocation in
/// the tail of `.text` (and other toolchains may place more), so a raw
/// disk-vs-memory hash wrongly flags ASLR-relocated processes. Relocation
/// targets are authenticated as part of the same section hash afterwards.
#[cfg(any(windows, test))]
fn apply_pe_relocations(data: &[u8], delta: i64) -> Result<Vec<u8>, String> {
    if delta == 0 {
        return Ok(data.to_vec());
    }
    let (opt, sections) = parse_pe32plus(data)?;
    // PE32+ data directory index 5: Base Relocation Table.
    let dir_offset = opt.checked_add(112 + 5 * 8).ok_or("PE 数据目录偏移溢出")?;
    let reloc_rva = read_u32(data, dir_offset)?;
    let reloc_size = read_u32(data, dir_offset + 4)? as usize;
    if reloc_rva == 0 || reloc_size < 8 {
        return Err("PE 缺少基址重定位表，无法校验 ASLR 映像".into());
    }
    let reloc_off =
        pe_rva_to_file_offset(&sections, reloc_rva).ok_or("PE 重定位目录无法映射到文件")?;
    let reloc_end = reloc_off
        .checked_add(reloc_size)
        .ok_or("PE 重定位表大小溢出")?;
    if reloc_end > data.len() {
        return Err("PE 重定位表超出文件范围".into());
    }

    let mut patched = data.to_vec();
    let mut pos = reloc_off;
    while pos < reloc_end {
        if pos + 8 > reloc_end {
            return Err("PE 重定位块头截断".into());
        }
        let page_rva = read_u32(data, pos)?;
        let block_size = read_u32(data, pos + 4)? as usize;
        if block_size < 8
            || block_size % 2 != 0
            || pos
                .checked_add(block_size)
                .is_none_or(|end| end > reloc_end)
        {
            return Err("PE 重定位块大小无效".into());
        }
        let entries = (block_size - 8) / 2;
        for i in 0..entries {
            let entry = read_u16(data, pos + 8 + i * 2)?;
            let reloc_type = entry >> 12;
            let offset = u32::from(entry & 0x0fff);
            let Some(target_rva) = page_rva.checked_add(offset) else {
                continue;
            };
            let Some(file_off) = pe_rva_to_file_offset(&sections, target_rva) else {
                continue;
            };
            match reloc_type {
                // IMAGE_REL_BASED_ABSOLUTE: padding, nothing to apply.
                0 => {}
                // IMAGE_REL_BASED_DIR64
                10 => {
                    if file_off
                        .checked_add(8)
                        .is_some_and(|end| end <= patched.len())
                    {
                        let old = read_u64(&patched, file_off)?;
                        let new = old.wrapping_add(delta as u64);
                        patched[file_off..file_off + 8].copy_from_slice(&new.to_le_bytes());
                    }
                }
                // IMAGE_REL_BASED_HIGHLOW (rare on PE32+, handled for completeness)
                3 => {
                    if file_off
                        .checked_add(4)
                        .is_some_and(|end| end <= patched.len())
                    {
                        let old = read_u32(&patched, file_off)?;
                        let new = old.wrapping_add(delta as u32);
                        patched[file_off..file_off + 4].copy_from_slice(&new.to_le_bytes());
                    }
                }
                // Other architectures' relocation types do not occur in x64 images.
                _ => {}
            }
        }
        pos += block_size;
    }
    Ok(patched)
}

#[cfg(windows)]
pub(crate) fn self_image_integrity() -> Result<ImageDigest, String> {
    use std::borrow::Cow;
    use std::fs;

    use crate::win::GetModuleHandleW;

    let path = std::env::current_exe().map_err(|e| format!("无法获取自身路径：{e}"))?;
    let data = fs::read(&path).map_err(|e| format!("无法读取自身可执行文件：{e}"))?;
    let (opt, pe_sections) = parse_pe32plus(&data)?;
    let image_base = read_u64(&data, opt + 24)?;
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    if base == 0 {
        return Err("无法获取自身模块基址".into());
    }
    let delta = base as i128 - image_base as i128;
    if delta < i64::MIN as i128 || delta > i64::MAX as i128 {
        return Err("PE 加载基址偏移超出范围".into());
    }
    // Expected bytes are the on-disk image with PE base relocations applied
    // for the address Windows actually loaded us at.
    let expected: Cow<'_, [u8]> = if delta == 0 {
        Cow::Borrowed(&data)
    } else {
        Cow::Owned(apply_pe_relocations(&data, delta as i64)?)
    };

    let mut disk_hasher = Sha256::new();
    let mut mem_hasher = Sha256::new();
    let mut sections = 0usize;
    let mut bytes_total = 0usize;

    for section in &pe_sections {
        // IMAGE_SCN_MEM_EXECUTE (0x20000000)
        if section.characteristics & 0x2000_0000 == 0 || section.raw_size == 0 {
            continue;
        }
        let compare_len = section.virtual_size.min(section.raw_size);
        if compare_len == 0 {
            continue;
        }
        let raw_end = section
            .raw_ptr
            .checked_add(compare_len)
            .ok_or("PE 节大小溢出")?;
        let disk = expected
            .get(section.raw_ptr..raw_end)
            .ok_or_else(|| "PE 可执行节超出文件范围".to_string())?;
        let runtime_addr = base
            .checked_add(section.virtual_address)
            .ok_or_else(|| "PE 节运行时地址溢出".to_string())?;
        let memory = unsafe { std::slice::from_raw_parts(runtime_addr as *const u8, compare_len) };

        let size_le = (compare_len as u64).to_le_bytes();
        disk_hasher.update(size_le);
        disk_hasher.update(disk);
        mem_hasher.update(size_le);
        mem_hasher.update(memory);

        sections += 1;
        bytes_total += compare_len;
    }

    if sections == 0 {
        return Err("PE 中未找到可执行节".into());
    }
    let expected_digest = hex_encode(&disk_hasher.finalize());
    let mem_digest = hex_encode(&mem_hasher.finalize());
    if expected_digest != mem_digest {
        return Err(format!(
            "代码段哈希不匹配（期望 {expected_digest}，内存 {mem_digest}）"
        ));
    }
    Ok(ImageDigest {
        sha256: mem_digest,
        sections,
        bytes: bytes_total,
    })
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn self_image_integrity() -> Result<ImageDigest, String> {
    Err("当前平台不支持自身代码段完整性校验".into())
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests {
    use super::*;

    #[inline(never)]
    #[unsafe(no_mangle)]
    pub extern "C" fn lilac_integrity_tamper_probe() -> u32 {
        0x1234_5678
    }

    #[test]
    fn hex_encode_is_lowercase() {
        assert_eq!(hex_encode(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
    }

    #[test]
    fn self_image_integrity_succeeds_for_test_binary() {
        let _guard = crate::INTEGRITY_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let digest = self_image_integrity().expect("self image hash");
        assert_eq!(digest.sha256.len(), 64);
        assert!(digest.sections > 0);
        assert!(digest.bytes > 0);
    }

    #[test]
    fn in_memory_text_tampering_is_detected_and_restoring_passes() {
        let _guard = crate::INTEGRITY_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let probe_fn: extern "C" fn() -> u32 = lilac_integrity_tamper_probe;
        let probe = probe_fn as usize;
        let _ = std::hint::black_box(probe);
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let page = (probe & !(page_size - 1)) as *mut libc::c_void;
        let prot_rwx = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
        let prot_rx = libc::PROT_READ | libc::PROT_EXEC;

        assert_eq!(unsafe { libc::mprotect(page, page_size, prot_rwx) }, 0);
        let original = unsafe { *(probe as *const u8) };
        unsafe {
            *(probe as *mut u8) = original ^ 0x90;
        }
        assert_eq!(unsafe { libc::mprotect(page, page_size, prot_rx) }, 0);
        let tampered = self_image_integrity();
        assert!(tampered.is_err(), "runtime text patch was not detected");
        assert!(
            tampered.unwrap_err().contains("哈希不匹配"),
            "unexpected error detail"
        );

        // Restore the original instruction byte so later tests see a clean image.
        assert_eq!(unsafe { libc::mprotect(page, page_size, prot_rwx) }, 0);
        unsafe {
            *(probe as *mut u8) = original;
        }
        assert_eq!(unsafe { libc::mprotect(page, page_size, prot_rx) }, 0);
        self_image_integrity().expect("restored image should verify");
    }
}

#[cfg(test)]
mod pe_tests {
    use super::*;

    fn synthetic_pe_with_text_relocation() -> Vec<u8> {
        let mut data = vec![0u8; 0x600];
        data[..2].copy_from_slice(b"MZ");
        data[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        data[0x80..0x84].copy_from_slice(b"PE\0\0");
        // COFF header at 0x84: 2 sections, optional header size 240.
        data[0x86..0x88].copy_from_slice(&2u16.to_le_bytes());
        data[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        let opt = 0x98usize;
        data[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        // ImageBase = 0x140000000.
        data[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        // Base relocation directory: RVA 0x2000, size 12.
        let reloc_dir = opt + 112 + 5 * 8;
        data[reloc_dir..reloc_dir + 4].copy_from_slice(&0x2000u32.to_le_bytes());
        data[reloc_dir + 4..reloc_dir + 8].copy_from_slice(&12u32.to_le_bytes());
        // Section table at opt + 240 = 0x188.
        let text = opt + 240;
        data[text..text + 5].copy_from_slice(b".text");
        data[text + 8..text + 12].copy_from_slice(&0x100u32.to_le_bytes());
        data[text + 12..text + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        data[text + 16..text + 20].copy_from_slice(&0x100u32.to_le_bytes());
        data[text + 20..text + 24].copy_from_slice(&0x400u32.to_le_bytes());
        data[text + 36..text + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        let reloc = text + 40;
        data[reloc..reloc + 6].copy_from_slice(b".reloc");
        data[reloc + 8..reloc + 12].copy_from_slice(&12u32.to_le_bytes());
        data[reloc + 12..reloc + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        data[reloc + 16..reloc + 20].copy_from_slice(&12u32.to_le_bytes());
        data[reloc + 20..reloc + 24].copy_from_slice(&0x500u32.to_le_bytes());
        data[reloc + 36..reloc + 40].copy_from_slice(&0x4200_0040u32.to_le_bytes());
        // A pointer in .text at RVA 0x1010 (file offset 0x410).
        data[0x410..0x418].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        // Relocation block for page RVA 0x1000: DIR64 @0x10, then ABSOLUTE.
        data[0x500..0x504].copy_from_slice(&0x1000u32.to_le_bytes());
        data[0x504..0x508].copy_from_slice(&12u32.to_le_bytes());
        data[0x508..0x50a].copy_from_slice(&((10u16 << 12) | 0x10).to_le_bytes());
        data[0x50a..0x50c].copy_from_slice(&0u16.to_le_bytes());
        data
    }

    #[test]
    fn pe_relocations_are_applied_for_expected_image_bytes() {
        let data = synthetic_pe_with_text_relocation();
        let untouched = apply_pe_relocations(&data, 0).unwrap();
        assert_eq!(untouched, data);

        let plus = apply_pe_relocations(&data, 0x200_0000).unwrap();
        assert_eq!(
            u64::from_le_bytes(plus[0x410..0x418].try_into().unwrap()),
            0x1_4200_0000
        );
        assert_eq!(
            u64::from_le_bytes(data[0x410..0x418].try_into().unwrap()),
            0x1_4000_0000,
            "original disk bytes must not be modified"
        );

        let minus = apply_pe_relocations(&data, -0x1000).unwrap();
        assert_eq!(
            u64::from_le_bytes(minus[0x410..0x418].try_into().unwrap()),
            0x1_3fff_f000
        );
    }

    #[test]
    fn pe_relocation_errors_are_rejected() {
        let data = synthetic_pe_with_text_relocation();
        let mut bad = data.clone();
        let reloc_dir = 0x98 + 112 + 5 * 8;
        bad[reloc_dir + 4..reloc_dir + 8].copy_from_slice(&4u32.to_le_bytes());
        assert!(apply_pe_relocations(&bad, 0x1000).is_err());

        let mut bad_block = data.clone();
        bad_block[0x504..0x508].copy_from_slice(&0xffffu32.to_le_bytes());
        assert!(apply_pe_relocations(&bad_block, 0x1000).is_err());
    }
}
