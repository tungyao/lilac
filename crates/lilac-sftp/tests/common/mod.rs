#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use russh_sftp::extensions::LimitsExtension;
use russh_sftp::protocol::{
    Attrs, Data, ExtendedReply, File as ProtocolFile, FileAttributes, Handle, Name, OpenFlags,
    Packet, SftpHandle, SftpString, Status, StatusCode, Version,
};
use russh_sftp::server::{Config as ServerConfig, Handler, StatusReply};

use lilac_sftp::{BatchResult, SftpClient, SftpConfig, TransferEvent, TransferId};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitsValues {
    pub max_packet_len: u64,
    pub max_read_len: u64,
    pub max_write_len: u64,
    pub max_open_handles: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ServerStats {
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub open_handles: usize,
    pub max_open_file_handles: usize,
    pub successful_writes: usize,
    pub write_requests: usize,
    pub open_requests: usize,
    pub read_requests: usize,
}

#[derive(Default)]
struct ControlInner {
    limits: Option<LimitsValues>,
    posix_rename: bool,
    fsync: bool,
    short_read_max: Option<usize>,
    read_delay: Option<Duration>,
    write_delay: Option<Duration>,
    fail_once_after_writes: Option<usize>,
    failed_once: bool,
    fail_all_writes: bool,
    bytes_read: u64,
    bytes_written: u64,
    open_file_handles: usize,
    max_open_file_handles: usize,
    successful_writes: usize,
    write_requests: usize,
    open_requests: usize,
    read_requests: usize,
}

#[derive(Clone)]
pub struct ServerControl {
    inner: Arc<Mutex<ControlInner>>,
}

impl Default for ServerControl {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerControl {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ControlInner {
                limits: None,
                posix_rename: true,
                fsync: true,
                ..Default::default()
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControlInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn advertise_limits(&self, limits: LimitsValues) {
        self.lock().limits = Some(limits);
    }

    pub fn set_posix_rename(&self, enabled: bool) {
        self.lock().posix_rename = enabled;
    }

    pub fn set_fsync(&self, enabled: bool) {
        self.lock().fsync = enabled;
    }

    pub fn set_short_read_max(&self, max: Option<usize>) {
        self.lock().short_read_max = max;
    }

    pub fn set_delays(&self, read: Option<Duration>, write: Option<Duration>) {
        let mut c = self.lock();
        c.read_delay = read;
        c.write_delay = write;
    }

    pub fn fail_write_once_after(&self, successful_writes: usize) {
        let mut c = self.lock();
        c.fail_once_after_writes = Some(successful_writes);
        c.failed_once = false;
    }

    pub fn fail_all_writes(&self, fail: bool) {
        self.lock().fail_all_writes = fail;
    }

    pub fn stats(&self) -> ServerStats {
        let c = self.lock();
        ServerStats {
            bytes_read: c.bytes_read,
            bytes_written: c.bytes_written,
            open_handles: c.open_file_handles,
            max_open_file_handles: c.max_open_file_handles,
            successful_writes: c.successful_writes,
            write_requests: c.write_requests,
            open_requests: c.open_requests,
            read_requests: c.read_requests,
        }
    }

    pub fn reset_stats(&self) {
        let mut c = self.lock();
        c.bytes_read = 0;
        c.bytes_written = 0;
        c.max_open_file_handles = c.open_file_handles;
        c.successful_writes = 0;
        c.write_requests = 0;
        c.open_requests = 0;
        c.read_requests = 0;
    }
}

enum HandleEntry {
    File(std::fs::File),
    Dir {
        entries: Vec<ProtocolFile>,
        next: usize,
    },
}

struct FsSftpHandler {
    root: PathBuf,
    control: ServerControl,
    handles: HashMap<Vec<u8>, HandleEntry>,
    next_handle: u64,
}

impl FsSftpHandler {
    fn new(root: PathBuf, control: ServerControl) -> Self {
        Self {
            root,
            control,
            handles: HashMap::new(),
            next_handle: 1,
        }
    }

    fn alloc_handle(&mut self, entry: HandleEntry) -> SftpHandle {
        let id = self.next_handle;
        self.next_handle += 1;
        let key = format!("h{id}").into_bytes();
        self.handles.insert(key.clone(), entry);
        SftpHandle::from(key)
    }

    fn map_path(&self, remote: &str) -> Result<PathBuf, StatusReply> {
        let mut out = self.root.clone();
        for comp in Path::new(remote).components() {
            match comp {
                Component::Normal(part) => out.push(part),
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => return Err(StatusCode::PermissionDenied.into()),
                Component::Prefix(_) => return Err(StatusCode::PermissionDenied.into()),
            }
        }
        Ok(out)
    }

    fn normalize_remote(path: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        for comp in Path::new(path).components() {
            match comp {
                Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
                Component::ParentDir => {
                    parts.pop();
                }
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
            }
        }
        if parts.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", parts.join("/"))
        }
    }

    fn lookup_handle(&mut self, handle: &SftpHandle) -> Result<&mut HandleEntry, StatusReply> {
        self.handles
            .get_mut(handle.as_bytes())
            .ok_or_else(|| StatusCode::Failure.with_message("invalid handle"))
    }

    fn file_handle(&mut self, handle: &SftpHandle) -> Result<&mut std::fs::File, StatusReply> {
        match self.lookup_handle(handle)? {
            HandleEntry::File(file) => Ok(file),
            HandleEntry::Dir { .. } => Err(StatusCode::Failure.with_message("not a file handle")),
        }
    }
}

fn ok_status(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_string(),
        language_tag: "en-US".to_string(),
    }
}

fn map_io_err(err: std::io::Error) -> StatusReply {
    match err.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile.into(),
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied.into(),
        _ => StatusCode::Failure.with_message(err.to_string()),
    }
}

fn mode_bits(meta: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode()
    }
    #[cfg(not(unix))]
    {
        let ft = meta.file_type();
        let type_bits = if ft.is_dir() {
            0o040000
        } else if ft.is_symlink() {
            0o120000
        } else {
            0o100000
        };
        let perm = if meta.permissions().readonly() {
            0o444
        } else {
            0o644
        };
        type_bits | perm
    }
}

fn attrs_from_metadata(meta: &std::fs::Metadata) -> FileAttributes {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32);
    let atime = meta
        .accessed()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32);
    let mut attrs = FileAttributes::empty();
    attrs.size = Some(meta.len());
    attrs.permissions = Some(mode_bits(meta));
    attrs.mtime = mtime;
    attrs.atime = atime;
    attrs
}

fn protocol_file(name: String, attrs: FileAttributes) -> ProtocolFile {
    let mut file = ProtocolFile::new(name.clone(), attrs.clone());
    let prefix = if attrs.is_dir() {
        "drwxr-xr-x"
    } else if attrs.is_symlink() {
        "lrwxrwxrwx"
    } else {
        "-rw-r--r--"
    };
    file.longname = format!(
        "{} 1 0 0 {} Jan  1 00:00 {}",
        prefix,
        attrs.size.unwrap_or(0),
        name
    );
    file
}

fn parse_two_strings(data: &[u8]) -> Option<(String, String)> {
    let mut pos = 0usize;
    let read_string = |pos: &mut usize| -> Option<String> {
        let len_bytes = data.get(*pos..*pos + 4)?;
        let len = u32::from_be_bytes(len_bytes.try_into().ok()?) as usize;
        *pos += 4;
        let bytes = data.get(*pos..*pos + len)?;
        *pos += len;
        Some(String::from_utf8(bytes.to_vec()).ok()?)
    };
    let a = read_string(&mut pos)?;
    let b = read_string(&mut pos)?;
    Some((a, b))
}

fn parse_handle(data: &[u8]) -> Option<Vec<u8>> {
    let len_bytes = data.get(0..4)?;
    let len = u32::from_be_bytes(len_bytes.try_into().ok()?) as usize;
    data.get(4..4 + len).map(|b| b.to_vec())
}

impl Handler for FsSftpHandler {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported.into()
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        let (has_limits, posix_rename, fsync) = {
            let c = self.control.lock();
            (c.limits.is_some(), c.posix_rename, c.fsync)
        };
        let mut version = Version::new();
        if has_limits {
            version
                .extensions
                .insert("limits@openssh.com".into(), "1".into());
        }
        if posix_rename {
            version
                .extensions
                .insert("posix-rename@openssh.com".into(), "1".into());
        }
        if fsync {
            version
                .extensions
                .insert("fsync@openssh.com".into(), "1".into());
        }
        Ok(version)
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = self.map_path(&filename)?;
        let mut opts = std::fs::OpenOptions::new();
        let read = pflags.contains(OpenFlags::READ);
        let write = pflags.contains(OpenFlags::WRITE) || pflags.contains(OpenFlags::APPEND);
        opts.read(read || !write);
        opts.write(write);
        if pflags.contains(OpenFlags::CREATE) {
            if pflags.contains(OpenFlags::EXCLUDE) {
                opts.create_new(true);
            } else {
                opts.create(true);
            }
        }
        if pflags.contains(OpenFlags::TRUNCATE) {
            opts.truncate(true);
        }
        if pflags.contains(OpenFlags::APPEND) {
            opts.append(true);
        }
        let file = opts.open(&path).map_err(map_io_err)?;
        if let Some(perms) = attrs.permissions {
            set_unix_permissions(&path, perms);
        }
        {
            let mut c = self.control.lock();
            c.open_requests += 1;
            c.open_file_handles += 1;
            if c.open_file_handles > c.max_open_file_handles {
                c.max_open_file_handles = c.open_file_handles;
            }
        }
        Ok(Handle {
            id,
            handle: self.alloc_handle(HandleEntry::File(file)),
        })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        if let Some(entry) = self.handles.remove(handle.as_bytes()) {
            if matches!(entry, HandleEntry::File(_)) {
                let mut c = self.control.lock();
                c.open_file_handles = c.open_file_handles.saturating_sub(1);
            }
        }
        Ok(ok_status(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let delay = self.control.lock().read_delay;
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let short_max = self.control.lock().short_read_max;
        {
            let mut c = self.control.lock();
            c.read_requests += 1;
        }
        let want = match short_max {
            Some(m) => (len as usize).min(m).max(1),
            None => len as usize,
        };
        let file = self.file_handle(&handle)?;
        file.seek(SeekFrom::Start(offset)).map_err(map_io_err)?;
        let mut buf = vec![0u8; want];
        let n = file.read(&mut buf).map_err(map_io_err)?;
        if n == 0 {
            return Err(StatusCode::Eof.into());
        }
        buf.truncate(n);
        self.control.lock().bytes_read += n as u64;
        Ok(Data { id, data: buf })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let delay = self.control.lock().write_delay;
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let fail = {
            let mut c = self.control.lock();
            c.write_requests += 1;
            if c.fail_all_writes {
                true
            } else if let Some(after) = c.fail_once_after_writes {
                if !c.failed_once && c.successful_writes >= after {
                    c.failed_once = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if fail {
            return Err(StatusCode::ConnectionLost.into());
        }
        let len = data.len();
        {
            let file = self.file_handle(&handle)?;
            file.seek(SeekFrom::Start(offset)).map_err(map_io_err)?;
            file.write_all(&data).map_err(map_io_err)?;
        }
        {
            let mut c = self.control.lock();
            c.successful_writes += 1;
            c.bytes_written += len as u64;
        }
        Ok(ok_status(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let local = self.map_path(&path)?;
        let meta = std::fs::symlink_metadata(&local).map_err(map_io_err)?;
        Ok(Attrs {
            id,
            attrs: attrs_from_metadata(&meta),
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let local = self.map_path(&path)?;
        let meta = std::fs::metadata(&local).map_err(map_io_err)?;
        Ok(Attrs {
            id,
            attrs: attrs_from_metadata(&meta),
        })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        let file = self.file_handle(&handle)?;
        let meta = file.metadata().map_err(map_io_err)?;
        Ok(Attrs {
            id,
            attrs: attrs_from_metadata(&meta),
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let local = self.map_path(&path)?;
        apply_attrs(&local, &attrs)?;
        Ok(ok_status(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: SftpHandle,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        // Best-effort: apply path-independent attributes that a file handle supports.
        if let Some(perms) = attrs.permissions {
            let file = self.file_handle(&handle)?;
            let meta = file.metadata().map_err(map_io_err)?;
            if meta.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(perms & 0o7777))
                        .map_err(map_io_err)?;
                }
            }
        }
        Ok(ok_status(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let local = self.map_path(&path)?;
        let rd = std::fs::read_dir(&local).map_err(map_io_err)?;
        let mut entries = Vec::new();
        let dir_attrs = attrs_from_metadata(&std::fs::metadata(&local).map_err(map_io_err)?);
        entries.push(protocol_file(".".into(), dir_attrs.clone()));
        entries.push(protocol_file("..".into(), dir_attrs));
        for entry in rd {
            let entry = entry.map_err(map_io_err)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = std::fs::symlink_metadata(entry.path()).map_err(map_io_err)?;
            let attrs = attrs_from_metadata(&meta);
            entries.push(protocol_file(name, attrs));
        }
        Ok(Handle {
            id,
            handle: self.alloc_handle(HandleEntry::Dir { entries, next: 0 }),
        })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let entry = self.lookup_handle(&handle)?;
        let HandleEntry::Dir { entries, next } = entry else {
            return Err(StatusCode::Failure.with_message("not a dir handle"));
        };
        if *next >= entries.len() {
            return Err(StatusCode::Eof.into());
        }
        let end = (*next + 8).min(entries.len());
        let batch = entries[*next..end].to_vec();
        *next = end;
        Ok(Name { id, files: batch })
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        let local = self.map_path(&filename)?;
        std::fs::remove_file(&local).map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let local = self.map_path(&path)?;
        std::fs::create_dir(&local).map_err(map_io_err)?;
        if let Some(perms) = attrs.permissions {
            set_unix_permissions(&local, perms);
        }
        Ok(ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        let local = self.map_path(&path)?;
        std::fs::remove_dir(&local).map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let abs = Self::normalize_remote(&path);
        Ok(Name {
            id,
            files: vec![ProtocolFile::dummy(abs)],
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: SftpString,
        newpath: SftpString,
    ) -> Result<Status, Self::Error> {
        let old_local = self.map_path(&oldpath)?;
        let new_local = self.map_path(&newpath)?;
        if std::fs::symlink_metadata(&new_local).is_ok() {
            return Err(StatusCode::Failure.with_message("destination exists"));
        }
        std::fs::rename(&old_local, &new_local).map_err(map_io_err)?;
        Ok(ok_status(id))
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let local = self.map_path(&path)?;
        let target = std::fs::read_link(&local).map_err(map_io_err)?;
        Ok(Name {
            id,
            files: vec![ProtocolFile::dummy(target.to_string_lossy().into_owned())],
        })
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> Result<Packet, Self::Error> {
        match request.as_str() {
            "limits@openssh.com" => {
                let limits = { self.control.lock().limits };
                let Some(limits) = limits else {
                    return Err(StatusCode::OpUnsupported.into());
                };
                let ext = LimitsExtension {
                    max_packet_len: limits.max_packet_len,
                    max_read_len: limits.max_read_len,
                    max_write_len: limits.max_write_len,
                    max_open_handles: limits.max_open_handles,
                };
                let bytes = russh_sftp::ser::to_bytes(&ext)
                    .map_err(|e| StatusCode::Failure.with_message(e.to_string()))?;
                Ok(Packet::ExtendedReply(ExtendedReply {
                    id,
                    data: bytes.to_vec(),
                }))
            }
            "posix-rename@openssh.com" => {
                if !self.control.lock().posix_rename {
                    return Err(StatusCode::OpUnsupported.into());
                }
                let (oldpath, newpath) = parse_two_strings(&data)
                    .ok_or_else(|| StatusCode::BadMessage.with_message("bad posix rename"))?;
                let old_local = self.map_path(&oldpath)?;
                let new_local = self.map_path(&newpath)?;
                if std::fs::symlink_metadata(&new_local).is_ok() {
                    // On Unix rename replaces atomically; emulate on platforms where it does not.
                    #[cfg(not(unix))]
                    let _ = std::fs::remove_file(&new_local);
                }
                std::fs::rename(&old_local, &new_local).map_err(map_io_err)?;
                Ok(Packet::Status(ok_status(id)))
            }
            "fsync@openssh.com" => {
                if !self.control.lock().fsync {
                    return Err(StatusCode::OpUnsupported.into());
                }
                let handle_bytes = parse_handle(&data)
                    .ok_or_else(|| StatusCode::BadMessage.with_message("bad fsync handle"))?;
                let handle = SftpHandle::from(handle_bytes);
                let file = self.file_handle(&handle)?;
                file.sync_all().map_err(map_io_err)?;
                Ok(Packet::Status(ok_status(id)))
            }
            _ => Err(StatusCode::OpUnsupported.into()),
        }
    }
}

fn set_unix_permissions(path: &Path, perms: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(perms & 0o7777));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, perms);
    }
}

fn apply_attrs(path: &Path, attrs: &FileAttributes) -> Result<(), StatusReply> {
    #[cfg(unix)]
    if let Some(perms) = attrs.permissions {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(perms & 0o7777))
            .map_err(map_io_err)?;
    }
    #[cfg(not(unix))]
    if let Some(perms) = attrs.permissions {
        let mut p = std::fs::metadata(path).map_err(map_io_err)?.permissions();
        p.set_readonly(perms & 0o200 == 0);
        std::fs::set_permissions(path, p).map_err(map_io_err)?;
    }
    if let Some(size) = attrs.size {
        let meta = std::fs::metadata(path).map_err(map_io_err)?;
        if meta.is_file() {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(map_io_err)?;
            file.set_len(size).map_err(map_io_err)?;
        }
    }
    if attrs.mtime.is_some() || attrs.atime.is_some() {
        let meta = std::fs::metadata(path).map_err(map_io_err)?;
        if meta.is_file() {
            if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
                let mut times = std::fs::FileTimes::new();
                if let Some(m) = attrs.mtime {
                    times = times.set_modified(UNIX_EPOCH + Duration::from_secs(m as u64));
                }
                if let Some(a) = attrs.atime {
                    times = times.set_accessed(UNIX_EPOCH + Duration::from_secs(a as u64));
                }
                let _ = file.set_times(times);
            }
        }
    }
    Ok(())
}

pub async fn connect_client(
    root: &Path,
    control: ServerControl,
    config: SftpConfig,
) -> Result<Arc<SftpClient>, String> {
    let handler = FsSftpHandler::new(root.to_path_buf(), control);
    let (client_stream, server_stream) = tokio::io::duplex(512 * 1024);
    let cfg = ServerConfig {
        max_client_packet_len: 2 * 1024 * 1024,
    };
    russh_sftp::server::run_with_config(server_stream, handler, cfg).await;
    let client = SftpClient::new(client_stream, config)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(client))
}

pub fn default_config(journal_dir: &Path) -> SftpConfig {
    SftpConfig {
        journal_dir: journal_dir.to_path_buf(),
        retries: vec![Duration::from_millis(20), Duration::from_millis(20)],
        ..Default::default()
    }
}

/// Deterministic pseudo-random bytes for binary transfer comparisons.
pub fn test_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push((state >> 24) as u8);
    }
    out
}

/// Write a file to the remote filesystem (under the test server root).
pub fn seed_remote_file(root: &Path, remote: &str, data: &[u8]) -> PathBuf {
    let rel = remote.trim_start_matches('/');
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, data).unwrap();
    path
}

pub fn remote_local_path(root: &Path, remote: &str) -> PathBuf {
    root.join(remote.trim_start_matches('/'))
}

pub fn set_mtime(path: &Path, time: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

pub async fn collect_until_finished(
    rx: &mut broadcast::Receiver<TransferEvent>,
    id: TransferId,
) -> (BatchResult, Vec<TransferEvent>) {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(event)) => event,
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => {
                panic!("event channel closed before batch finished")
            }
            Err(_) => panic!("timed out waiting for batch {id} to finish"),
        };
        let is_finished = match &event {
            TransferEvent::BatchFinished {
                id: event_id,
                result,
            } if *event_id == id => {
                let result = result.clone();
                events.push(event);
                return (result, events);
            }
            _ => false,
        };
        if !is_finished {
            events.push(event);
        }
    }
}
