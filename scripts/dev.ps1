$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$DaemonDir = Join-Path $RootDir "desktop\target\debug"
New-Item -ItemType Directory -Force -Path $DaemonDir | Out-Null
$DesktopDir = Join-Path $RootDir "desktop"
$ComputerWinDir = Join-Path $RootDir "computer-use\windows"
$DaemonBin = Join-Path $DaemonDir "tukad.exe"
$ComputerBin = Join-Path $ComputerWinDir "target\release\win-ctl.exe"

python (Join-Path $DesktopDir "terminal_libs.py") conpty $DaemonDir
if ($LASTEXITCODE -ne 0) { throw "Cannot prepare ConPTY" }

Write-Host "[tuka] Building Rust daemon (tukad.exe)..." -ForegroundColor Cyan
python (Join-Path $RootDir "scripts/build-tukad.py") build --debug --target windows-amd64 --output $DaemonBin
if ($LASTEXITCODE -ne 0) { throw "Building tukad.exe failed (exit $LASTEXITCODE)" }

if (Test-Path (Join-Path $ComputerWinDir "Cargo.toml")) {
    Write-Host "[tuka] Building native computer-use controller (win-ctl.exe)..." -ForegroundColor Cyan
    Push-Location $ComputerWinDir
    try {
        cargo build --release --bin win-ctl
    } finally {
        Pop-Location
    }
    $env:TUKA_COMPUTER_CTL_BIN = $ComputerBin
}

$env:TUKA_DAEMON_BIN = $DaemonBin
$env:TUKA_BUILTIN_SKILLS_DIR = Join-Path $RootDir "builtin-skills"

Write-Host "[tuka] Launching Rust GPUI desktop app..." -ForegroundColor Cyan
Push-Location $DesktopDir
try {
    cargo run --locked --bin tuka
} finally {
    Pop-Location
}
