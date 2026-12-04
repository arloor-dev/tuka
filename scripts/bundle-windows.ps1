param(
    [switch]$Install,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\Tuka")
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$DaemonDir = Join-Path $RootDir "daemon"
$DesktopDir = Join-Path $RootDir "desktop"
$ComputerWinDir = Join-Path $RootDir "computer-use\windows"
$DistDir = Join-Path $RootDir "dist\Tuka"
$ToolsDir = Join-Path $DesktopDir "target\bundle-tools"

Write-Host "[bundle] Building bundled ripgrep (rg.exe)..." -ForegroundColor Cyan
cargo install ripgrep --version 15.1.0 --locked --no-default-features --root $ToolsDir
if ($LASTEXITCODE -ne 0) { throw "Building bundled ripgrep failed (exit $LASTEXITCODE)" }

Write-Host "[bundle] Building Go daemon (tukad.exe)..." -ForegroundColor Cyan
Push-Location $DaemonDir
try {
    go build -trimpath -ldflags="-s -w" -o (Join-Path $DaemonDir "tukad.exe") ./cmd/tukad
    if ($LASTEXITCODE -ne 0) { throw "Building tukad.exe failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}

Write-Host "[bundle] Building native computer-use controller (win-ctl.exe)..." -ForegroundColor Cyan
Push-Location $ComputerWinDir
try {
    cargo build --release --bin win-ctl
    if ($LASTEXITCODE -ne 0) { throw "Building win-ctl.exe failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}

Write-Host "[bundle] Building Rust GPUI desktop app (release)..." -ForegroundColor Cyan
Push-Location $DesktopDir
try {
    cargo build --release --bin tuka
    if ($LASTEXITCODE -ne 0) { throw "Building tuka.exe failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}

Write-Host "[bundle] Assembling portable Windows bundle at $DistDir..." -ForegroundColor Cyan
if (Test-Path $DistDir) {
    Remove-Item -Recurse -Force $DistDir
}
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

Copy-Item (Join-Path $DesktopDir "target\release\tuka.exe") (Join-Path $DistDir "tuka.exe")
Copy-Item (Join-Path $DaemonDir "tukad.exe") (Join-Path $DistDir "tukad.exe")
Copy-Item (Join-Path $ToolsDir "bin\rg.exe") (Join-Path $DistDir "rg.exe")
Copy-Item (Join-Path $ComputerWinDir "target\release\win-ctl.exe") (Join-Path $DistDir "win-ctl.exe")
if (Test-Path (Join-Path $RootDir "builtin-skills")) {
    Copy-Item -Recurse -Force (Join-Path $RootDir "builtin-skills") (Join-Path $DistDir "builtin-skills")
}

Write-Host "[bundle] Verifying bundled ripgrep without developer PATH..." -ForegroundColor Cyan
$OriginalPath = $env:PATH
Push-Location $DaemonDir
try {
    # Exercise file-tool discovery with the packaged rg.exe. The regression test
    # launches a separate process whose PATH has no ripgrep installation.
    $env:PATH = "$DistDir;$OriginalPath"
    go test -gcflags="all=-N -l" ./internal/tools -run '^TestFileServiceUsesBundledRipgrepWithoutPATH$' -count=1
    if ($LASTEXITCODE -ne 0) { throw "Bundled ripgrep regression test failed (exit $LASTEXITCODE)" }

    $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
    & (Join-Path $DistDir "rg.exe") --version
    if ($LASTEXITCODE -ne 0) { throw "Bundled rg.exe cannot run with minimal PATH (exit $LASTEXITCODE)" }
} finally {
    $env:PATH = $OriginalPath
    Pop-Location
}

Write-Host "[bundle] Bundle verified: $DistDir" -ForegroundColor Green

if ($Install) {
    Write-Host "[install] Installing Tuka to $InstallDir..." -ForegroundColor Cyan
    # Stop existing Tuka instances if running
    Get-Process -Name "tuka","tukad" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Process -Name "win-ctl" -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$InstallDir*" } | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500

    if (Test-Path $InstallDir) {
        Get-ChildItem -Force -Path $InstallDir | Remove-Item -Recurse -Force
    } else {
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    }
    Copy-Item -Recurse -Force (Join-Path $DistDir "*") $InstallDir

    # Create Start Menu shortcut
    $StartMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    $ShortcutPath = Join-Path $StartMenuDir "Tuka.lnk"
    $WshShell = New-Object -ComObject WScript.Shell
    $Shortcut = $WshShell.CreateShortcut($ShortcutPath)
    $Shortcut.TargetPath = Join-Path $InstallDir "tuka.exe"
    $Shortcut.WorkingDirectory = $InstallDir
    $Shortcut.Description = "Tuka — Local Coding Agent"
    $Shortcut.Save()

    Write-Host "[install] Installed Tuka to $InstallDir" -ForegroundColor Green
    Write-Host "[install] Created Start Menu shortcut: $ShortcutPath" -ForegroundColor Green
}
