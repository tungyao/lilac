#Requires -Version 5.1
<#
.SYNOPSIS
    Build Lilac for Windows x64 natively (run from a Windows 10/11 machine).

.DESCRIPTION
    Produces dist\lilac.exe and a portable zip dist\lilac-<version>-windows-x64-portable.zip.
    Requires the "Desktop development with C++" workload (MSVC linker + Windows SDK) and
    Rust stable (rustup, default host toolchain x86_64-pc-windows-msvc).

    The icon, version resource and application manifest (PerMonitorV2 DPI, Common Controls v6,
    UTF-8 code page, longPathAware) are embedded automatically by build.rs via winresource.

.PARAMETER DebugBuild
    Build the debug profile instead of release (output: target\debug\lilac.exe).

.PARAMETER Locked
    Pass --locked to cargo (fails if Cargo.lock is missing or out of date).

.PARAMETER NoZip
    Only copy dist\lilac.exe, skip the portable zip.

.PARAMETER SkipTests
    Skip the core-crate unit tests before building.

.EXAMPLE
    .\scripts\build-windows.ps1
    .\scripts\build-windows.ps1 -DebugBuild -SkipTests
#>
[CmdletBinding()]
param(
    [switch]$DebugBuild,
    [switch]$Locked,
    [switch]$NoZip,
    [switch]$SkipTests
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "cargo not found in PATH. Install Rust from https://rustup.rs (stable-x86_64-pc-windows-msvc) and reopen the terminal."
}

Write-Host "==> Repository: $RepoRoot"
rustc --version
cargo --version

if (-not $SkipTests) {
    Write-Host "==> Running core crate tests (UI crates excluded: they need a desktop session)..."
    cargo test --workspace --exclude lilac --exclude lilac-terminal-view
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed (exit $LASTEXITCODE)" }
}

$cargoArgs = @("build")
if (-not $DebugBuild) { $cargoArgs += "--release" }
if ($Locked) { $cargoArgs += "--locked" }
Write-Host "==> cargo $($cargoArgs -join ' ')"
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }

$profileDir = if ($DebugBuild) { "debug" } else { "release" }
$exe = Join-Path $RepoRoot "target\$profileDir\lilac.exe"
if (-not (Test-Path $exe)) { throw "Built binary not found: $exe" }

$dist = Join-Path $RepoRoot "dist"
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$outExe = Join-Path $dist "lilac.exe"
Copy-Item -Force $exe $outExe

# Read the workspace version from Cargo.toml ([workspace.package] version = "x.y.z").
$version = "0.0.0"
$cargoToml = Get-Content -Raw (Join-Path $RepoRoot "Cargo.toml")
if ($cargoToml -match '(?ms)^\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"') {
    $version = $Matches[1]
}

if (-not $NoZip) {
    $stage = Join-Path $dist "_stage"
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null
    Copy-Item -Force $outExe (Join-Path $stage "lilac.exe")
    foreach ($extra in @("README.md", "LICENSE", "LICENSE-MIT", "LICENSE-APACHE")) {
        $src = Join-Path $RepoRoot $extra
        if (Test-Path $src) { Copy-Item -Force $src (Join-Path $stage $extra) }
    }
    $suffix = if ($DebugBuild) { "-debug" } else { "" }
    $zip = Join-Path $dist "lilac-$version-windows-x64-portable$suffix.zip"
    if (Test-Path $zip) { Remove-Item -Force $zip }
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -CompressionLevel Optimal
    Remove-Item -Recurse -Force $stage
    $zipLen = (Get-Item $zip).Length
    Write-Host ("==> Portable zip: {0} ({1:N2} MiB)" -f $zip, ($zipLen / 1MB))
}

$len = (Get-Item $outExe).Length
Write-Host ("==> Built: {0} ({1:N2} MiB / {2:N0} bytes)" -f $outExe, ($len / 1MB), $len)
Get-FileHash -Algorithm SHA256 $outExe | Format-List Path, Hash
Write-Host "==> Done. Run it with: .\dist\lilac.exe"
