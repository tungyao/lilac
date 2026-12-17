//! `lilac-sum`: tiny cross-platform checksum helper embedded in Lilac and
//! uploaded to a remote user's `~/.local/bin` when system hash tools are absent.
//!
//! Output format matches GNU coreutils (`<hex>  <path>`), one line per regular
//! file. Directories are traversed recursively (symlinks are skipped).

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sha2::Digest as _;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Algorithm {
    Md5,
    Sha1,
    Sha256,
}

impl Algorithm {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "md5" => Some(Self::Md5),
            "sha1" | "sha-1" => Some(Self::Sha1),
            "sha256" | "sha-256" => Some(Self::Sha256),
            _ => None,
        }
    }

    #[cfg(test)]
    fn key(self) -> &'static str {
        match self {
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
        }
    }
}

enum Hasher {
    Md5(md5::Md5),
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
}

impl Hasher {
    fn new(algorithm: Algorithm) -> Self {
        match algorithm {
            Algorithm::Md5 => Self::Md5(md5::Md5::new()),
            Algorithm::Sha1 => Self::Sha1(sha1::Sha1::new()),
            Algorithm::Sha256 => Self::Sha256(sha2::Sha256::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Md5(hasher) => hasher.update(data),
            Self::Sha1(hasher) => hasher.update(data),
            Self::Sha256(hasher) => hasher.update(data),
        }
    }

    fn finalize_hex(self) -> String {
        let bytes: Vec<u8> = match self {
            Self::Md5(hasher) => hasher.finalize().to_vec(),
            Self::Sha1(hasher) => hasher.finalize().to_vec(),
            Self::Sha256(hasher) => hasher.finalize().to_vec(),
        };
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }
}

fn hash_file(path: &Path, algorithm: Algorithm) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Hasher::new(algorithm);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize_hex())
}

fn collect_files(path: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let meta = std::fs::metadata(path)?;
    if meta.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let read = std::fs::read_dir(&dir)?;
        let mut entries: Vec<_> = read.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            let child = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                subdirs.push(child);
            } else if ft.is_file() {
                out.push(child);
            }
        }
        subdirs.reverse();
        stack.extend(subdirs);
    }
    Ok(())
}

fn usage() -> &'static str {
    "usage: lilac-sum --version | lilac-sum --algo <md5|sha1|sha256> [--] <path>..."
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("lilac-sum {VERSION}");
        return ExitCode::SUCCESS;
    }

    let mut algorithm: Option<Algorithm> = None;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut parsing_options = true;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if parsing_options && arg == "--" {
            parsing_options = false;
            continue;
        }
        if parsing_options && (arg == "--algo" || arg == "-a") {
            let Some(value) = iter.next() else {
                eprintln!("lilac-sum: missing value for {arg}\n{}", usage());
                return ExitCode::from(2);
            };
            algorithm = Algorithm::parse(&value);
            if algorithm.is_none() {
                eprintln!("lilac-sum: unknown algorithm '{value}'\n{}", usage());
                return ExitCode::from(2);
            }
        } else if parsing_options && arg.starts_with("--algo=") {
            let value = &arg["--algo=".len()..];
            algorithm = Algorithm::parse(value);
            if algorithm.is_none() {
                eprintln!("lilac-sum: unknown algorithm '{value}'\n{}", usage());
                return ExitCode::from(2);
            }
        } else if parsing_options && arg.starts_with('-') && arg != "-" {
            eprintln!("lilac-sum: unknown option '{arg}'\n{}", usage());
            return ExitCode::from(2);
        } else {
            paths.push(PathBuf::from(arg));
        }
    }

    let Some(algorithm) = algorithm else {
        eprintln!("lilac-sum: missing --algo\n{}", usage());
        return ExitCode::from(2);
    };
    if paths.is_empty() {
        eprintln!("lilac-sum: no input files\n{}", usage());
        return ExitCode::from(2);
    }

    let stdout = std::io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    let mut failed = false;
    for root in paths {
        let mut files = Vec::new();
        if let Err(err) = collect_files(&root, &mut files) {
            eprintln!("lilac-sum: {}: {err}", root.display());
            failed = true;
            continue;
        }
        for file in files {
            match hash_file(&file, algorithm) {
                Ok(digest) => {
                    if let Err(err) = writeln!(out, "{digest}  {}", file.display()) {
                        eprintln!("lilac-sum: write error: {err}");
                        return ExitCode::from(1);
                    }
                }
                Err(err) => {
                    eprintln!("lilac-sum: {}: {err}", file.display());
                    failed = true;
                }
            }
        }
    }
    if let Err(err) = out.flush() {
        eprintln!("lilac-sum: write error: {err}");
        return ExitCode::from(1);
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors_and_cli_parsing() {
        let dir = std::env::temp_dir().join(format!("lilac-sum-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let abc = dir.join("abc.txt");
        std::fs::write(&abc, b"abc").unwrap();
        std::fs::write(dir.join("sub").join("x.txt"), b"abc").unwrap();

        assert_eq!(
            hash_file(&abc, Algorithm::Md5).unwrap(),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            hash_file(&abc, Algorithm::Sha1).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hash_file(&abc, Algorithm::Sha256).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Algorithm::parse("SHA-256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse("md5"), Some(Algorithm::Md5));
        assert_eq!(Algorithm::parse("sha1"), Some(Algorithm::Sha1));
        assert_eq!(Algorithm::parse("crc32"), None);
        assert_eq!(Algorithm::Md5.key(), "md5");

        let mut files = Vec::new();
        collect_files(&dir, &mut files).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|p| p.ends_with("abc.txt")));
        assert!(files.iter().any(|p| p.ends_with("sub/x.txt")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
