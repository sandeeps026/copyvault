# CopyVault v3 build script (Rust + WebView2)
# Produces a single-file ~1.9 MB native Windows .exe
# Run: .\build.ps1   (from the copyvault folder)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Definition
Set-Location $scriptDir

Write-Host "==> CopyVault v3 builder (Rust + WebView2)" -ForegroundColor Cyan

# 1. Ensure Rust toolchain is installed
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host "ERROR: Rust (cargo) not found. Install from https://rustup.rs" -ForegroundColor Red
    exit 1
}

# 2. Build optimized release binary
Write-Host "==> Building release binary (LTO + size-optimized + stripped)..." -ForegroundColor Cyan
cargo build --release
if ($LASTEXITCODE -ne 0) {
    Write-Host "==> Build FAILED" -ForegroundColor Red
    exit $LASTEXITCODE
}

# 3. Copy to dist\CopyVault.exe
if (-not (Test-Path "dist")) {
    New-Item -ItemType Directory -Path "dist" | Out-Null
}
$srcExe = Join-Path $scriptDir "target\release\CopyVault.exe"
$dstExe = Join-Path $scriptDir "dist\CopyVault.exe"
Copy-Item -Path $srcExe -Destination $dstExe -Force

# 4. Report result
if (Test-Path $dstExe) {
    $size = [math]::Round((Get-Item $dstExe).Length / 1MB, 2)
    Write-Host "==> Build complete!" -ForegroundColor Green
    Write-Host "    EXE:  $dstExe" -ForegroundColor Green
    Write-Host "    Size: $size MB" -ForegroundColor Green
    Write-Host ""
    Write-Host "Next:" -ForegroundColor Cyan
    Write-Host "    1. Run: .\dist\CopyVault.exe"
    Write-Host "    2. Press Ctrl+Shift+V (or click the tray icon) to open CopyVault"
    Write-Host "    3. Press Ctrl+K inside CopyVault for Actions & Transforms"
    Write-Host "    4. Press Ctrl+1..9 for instant quick-paste"
} else {
    Write-Host "==> Build FAILED - exe not found" -ForegroundColor Red
    exit 1
}
