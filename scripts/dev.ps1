$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$DaemonDir = Join-Path $RootDir "daemon"
$DesktopDir = Join-Path $RootDir "desktop"
$DaemonBin = Join-Path $DaemonDir "tukad.exe"

Write-Host "[tuka] Building Go ADK v2 daemon (tukad.exe)..." -ForegroundColor Cyan
Push-Location $DaemonDir
try {
    go build -o $DaemonBin ./cmd/tukad
} finally {
    Pop-Location
}

$env:TUKA_DAEMON_BIN = $DaemonBin
$env:TUKA_BUILTIN_SKILLS_DIR = Join-Path $RootDir "builtin-skills"

Write-Host "[tuka] Launching Rust GPUI desktop app..." -ForegroundColor Cyan
Push-Location $DesktopDir
try {
    cargo run --bin tuka
} finally {
    Pop-Location
}
