//! Linux `/proc/self/maps` parsing helpers shared by image and memory checks.

use std::fs;
use std::os::unix::fs::MetadataExt as _;

#[derive(Clone, Debug)]
pub(crate) struct MapEntry {
    pub start: u64,
    pub end: u64,
    pub perms: String,
    pub offset: u64,
    pub inode: u64,
    pub path: String,
}

impl MapEntry {
    pub(crate) fn is_readable(&self) -> bool {
        self.perms.starts_with('r')
    }

    pub(crate) fn is_writable(&self) -> bool {
        self.perms.as_bytes().get(1) == Some(&b'w')
    }

    pub(crate) fn is_executable(&self) -> bool {
        self.perms.as_bytes().get(2) == Some(&b'x')
    }
}

pub(crate) fn read_self_maps() -> Result<Vec<MapEntry>, String> {
    let text = fs::read_to_string("/proc/self/maps")
        .map_err(|e| format!("无法读取 /proc/self/maps：{e}"))?;
    let mut entries = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(range) = fields.next() else { continue };
        let Some(perms) = fields.next() else { continue };
        let Some(offset) = fields.next() else {
            continue;
        };
        let Some(_dev) = fields.next() else { continue };
        let Some(inode) = fields.next() else { continue };
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end), Ok(offset), Ok(inode)) = (
            u64::from_str_radix(start, 16),
            u64::from_str_radix(end, 16),
            u64::from_str_radix(offset, 16),
            inode.parse::<u64>(),
        ) else {
            continue;
        };
        let path = fields.collect::<Vec<_>>().join(" ");
        entries.push(MapEntry {
            start,
            end,
            perms: perms.to_string(),
            offset,
            inode,
            path,
        });
    }
    Ok(entries)
}

pub(crate) fn self_exe_inode() -> Option<u64> {
    fs::metadata("/proc/self/exe").ok().map(|meta| meta.ino())
}

pub(crate) fn find_self_exe_mapping_start(entries: &[MapEntry]) -> Option<u64> {
    let inode = self_exe_inode();
    entries
        .iter()
        .find(|entry| entry.offset == 0 && inode.is_some_and(|inode| entry.inode == inode))
        .map(|entry| entry.start)
}
