//! Build script for the `lilac` root package.
//!
//! On Windows targets it embeds the application icon, version resource and
//! manifest (PerMonitorV2 DPI awareness, Common Controls v6, UTF-8 active code
//! page, longPathAware) into `lilac.exe` using `winresource`.
//!
//! It runs on the *host* while compiling for `--target *-windows-*`:
//! - `x86_64-pc-windows-gnu` from Linux: uses `x86_64-w64-mingw32-windres` + `ar`
//!   (override with `WINDRES` / `AR` / `CROSS_COMPILE`).
//! - `x86_64-pc-windows-msvc` from Linux (cargo-xwin): uses `llvm-rc`.
//! - Native Windows (MSVC or GNU): uses `rc.exe` / `windres.exe`.
//!
//! For non-Windows targets (native Linux/macOS builds, `cargo check` on the
//! host) this script is a no-op, so host builds are unaffected.
//!
//! Set `LILAC_SKIP_WINRESOURCE=1` to skip resource embedding (e.g. when a
//! minimal cross toolchain without windres/llvm-rc is used for `cargo check`).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/lilac.ico");
    println!("cargo:rerun-if-changed=packaging/windows/lilac.manifest");
    println!("cargo:rerun-if-env-changed=LILAC_SKIP_WINRESOURCE");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    if std::env::var_os("LILAC_SKIP_WINRESOURCE").is_some_and(|v| !v.is_empty() && v != "0") {
        println!("cargo:warning=LILAC_SKIP_WINRESOURCE set: skipping icon/manifest embedding");
        return;
    }

    let manifest_dir = std::path::PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"),
    );
    let icon = manifest_dir
        .join("packaging")
        .join("windows")
        .join("lilac.ico");
    let manifest = manifest_dir
        .join("packaging")
        .join("windows")
        .join("lilac.manifest");

    if !icon.exists() {
        panic!(
            "missing icon {}, regenerate it with: python3 scripts/generate-icon.py",
            icon.display()
        );
    }
    if !manifest.exists() {
        panic!("missing manifest {}", manifest.display());
    }

    let mut res = winresource::WindowsResource::new();
    // Absolute paths: windres/llvm-rc may run with a different working directory.
    res.set_icon(icon.to_str().expect("icon path is UTF-8"));
    res.set_manifest_file(manifest.to_str().expect("manifest path is UTF-8"));
    res.set("ProductName", "Lilac");
    res.set(
        "FileDescription",
        "Lilac — modern GPUI + Rust SSH/SFTP client",
    );
    res.set("OriginalFilename", "lilac.exe");
    res.set("InternalName", "lilac");
    res.set("LegalCopyright", "Copyright (c) 2026 Lilac contributors");

    if let Err(err) = res.compile() {
        panic!(
            "failed to embed Windows resources (icon + manifest) with winresource: {err}\n\
             - windows-gnu cross: ensure x86_64-w64-mingw32-windres and x86_64-w64-mingw32-ar are in PATH \
               (or set WINDRES/AR), or set LILAC_SKIP_WINRESOURCE=1 to skip for check-only builds\n\
             - windows-msvc cross: ensure llvm-rc and clang are in PATH (cargo-xwin provides them), \
               or set LILAC_SKIP_WINRESOURCE=1\n\
             - native Windows: run from a Visual Studio / MinGW developer prompt"
        );
    }

    // GPUI 0.3.0 (via gpui_platform) force-enables `gpui`'s `windows-manifest` feature on
    // Windows. gpui's build script embeds its own default manifest (PerMonitorV2 + ComCtl32
    // v6, but no UTF-8 active code page / longPathAware) by emitting
    // `cargo:rustc-link-search=native=<gpui OUT_DIR>` + `cargo:rustc-link-lib=dylib=gpui`,
    // pointing at a resource-only COFF object named `gpui.lib`.
    // Linking both would put two RT_MANIFEST/ID 1 resources in lilac.exe and Windows may
    // load gpui's instead of ours. Cargo passes the root package's `-L native=<OUT_DIR>`
    // before dependency search paths, so an empty COFF object named `gpui.lib` here
    // shadows gpui's manifest object. The real icon, version resource and manifest are
    // already linked from winresource's `main_res.o` / `main_res.res` link-arg.
    let out_dir = std::path::PathBuf::from(
        std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo for build scripts"),
    );
    let machine = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => 0x8664,
        Ok("aarch64") => 0xaa64,
        Ok("x86") => 0x014c,
        Ok("arm") => 0x01c0,
        _ => 0x8664,
    };
    write_empty_coff_object(&out_dir.join("gpui.lib"), machine)
        .expect("failed to write empty gpui.lib shim in OUT_DIR");
    // Make sure our OUT_DIR is searched first for `-lgpui` (idempotent with winresource).
    println!("cargo:rustc-link-search=native={}", out_dir.display());
}

/// Writes a minimal, valid empty COFF object file (20-byte header, no sections/symbols).
/// Used as a `gpui.lib` shim to neutralize gpui's built-in manifest-only resource object.
fn write_empty_coff_object(path: &std::path::Path, machine: u16) -> std::io::Result<()> {
    let mut header = [0u8; 20];
    header[0..2].copy_from_slice(&machine.to_le_bytes());
    // NumberOfSections=0, TimeDateStamp=0, PointerToSymbolTable=0, NumberOfSymbols=0,
    // SizeOfOptionalHeader=0, Characteristics=0 (all already zero).
    std::fs::write(path, header)
}
