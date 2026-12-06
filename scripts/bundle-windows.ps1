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
$AgentBrowserVersion = "0.45.0"
$AgentBrowserAsset = "agent-browser-win32-x64.exe"
$AgentBrowserSha256 = "191a4a04bed6fbecc0260eb0fe73f1ab3779a9595bb74e414606b4f57a0ff120"
$AgentBrowserUrl = "https://github.com/vercel-labs/agent-browser/releases/download/v$AgentBrowserVersion/$AgentBrowserAsset"

function Ensure-BundledAgentBrowser {
    param([string]$DestPath)

    $destDir = Split-Path -Parent $DestPath
    New-Item -ItemType Directory -Force -Path $destDir | Out-Null

    if (-not [string]::IsNullOrWhiteSpace($env:TUKA_AGENT_BROWSER_BIN)) {
        if (-not (Test-Path -PathType Leaf $env:TUKA_AGENT_BROWSER_BIN)) {
            throw "TUKA_AGENT_BROWSER_BIN does not exist: $env:TUKA_AGENT_BROWSER_BIN"
        }
        Copy-Item -Force $env:TUKA_AGENT_BROWSER_BIN $DestPath
        return
    }

    if (Test-Path -PathType Leaf $DestPath) {
        $existingHash = (Get-FileHash -Path $DestPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($existingHash -eq $AgentBrowserSha256) {
            Write-Host "[bundle] Reusing cached agent-browser v$AgentBrowserVersion ($DestPath)" -ForegroundColor DarkGray
            return
        }
    }

    if (-not [string]::IsNullOrWhiteSpace($env:APPDATA)) {
        $localCandidate = Join-Path $env:APPDATA "npm\node_modules\agent-browser\bin\$AgentBrowserAsset"
        if (Test-Path -PathType Leaf $localCandidate) {
            $localHash = (Get-FileHash -Path $localCandidate -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($localHash -eq $AgentBrowserSha256) {
                Write-Host "[bundle] Using verified local agent-browser v$AgentBrowserVersion from npm install" -ForegroundColor DarkGray
                Copy-Item -Force $localCandidate $DestPath
                return
            }
        }
    }

    $tmpPath = "$DestPath.download-$PID"
    if (Test-Path $tmpPath) { Remove-Item -Force $tmpPath }
    try {
        Write-Host "[bundle] Downloading agent-browser v$AgentBrowserVersion ($AgentBrowserAsset)..." -ForegroundColor Cyan
        $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
        if ($null -ne $curl) {
            & $curl.Source -fsSL --retry 3 --output $tmpPath $AgentBrowserUrl
            if ($LASTEXITCODE -ne 0) { throw "curl download failed (exit $LASTEXITCODE)" }
        } else {
            Invoke-WebRequest -Uri $AgentBrowserUrl -OutFile $tmpPath
        }
        $downloadedHash = (Get-FileHash -Path $tmpPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($downloadedHash -ne $AgentBrowserSha256) {
            throw "agent-browser SHA-256 mismatch: expected $AgentBrowserSha256, got $downloadedHash"
        }
        Move-Item -Force $tmpPath $DestPath
    } finally {
        if (Test-Path $tmpPath) { Remove-Item -Force $tmpPath }
    }
}

Write-Host "[bundle] Building bundled ripgrep (rg.exe)..." -ForegroundColor Cyan
cargo install ripgrep --version 15.1.0 --locked --no-default-features --root $ToolsDir
if ($LASTEXITCODE -ne 0) { throw "Building bundled ripgrep failed (exit $LASTEXITCODE)" }

$BundledAgentBrowser = Join-Path $ToolsDir "bin\agent-browser.exe"
Write-Host "[bundle] Preparing bundled agent-browser v$AgentBrowserVersion (agent-browser.exe)..." -ForegroundColor Cyan
Ensure-BundledAgentBrowser -DestPath $BundledAgentBrowser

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
Copy-Item $BundledAgentBrowser (Join-Path $DistDir "agent-browser.exe")
Copy-Item (Join-Path $ComputerWinDir "target\release\win-ctl.exe") (Join-Path $DistDir "win-ctl.exe")
if (Test-Path (Join-Path $RootDir "builtin-skills")) {
    Copy-Item -Recurse -Force (Join-Path $RootDir "builtin-skills") (Join-Path $DistDir "builtin-skills")
}

Write-Host "[bundle] Verifying bundled ripgrep and agent-browser without developer PATH..." -ForegroundColor Cyan
$OriginalPath = $env:PATH
$OriginalRequireAB = $env:TUKA_REQUIRE_BUNDLED_AGENT_BROWSER
Push-Location $DaemonDir
try {
    # Exercise file-tool and browser-agent discovery with the packaged binaries.
    # Each regression test launches a separate process whose PATH has no external installation.
    $env:PATH = "$DistDir;$OriginalPath"
    $env:TUKA_REQUIRE_BUNDLED_AGENT_BROWSER = "1"
    go test -gcflags="all=-N -l" ./internal/tools -run '^TestFileServiceUsesBundledRipgrepWithoutPATH$' -count=1
    if ($LASTEXITCODE -ne 0) { throw "Bundled ripgrep regression test failed (exit $LASTEXITCODE)" }

    go test -gcflags="all=-N -l" ./internal/browseragent -run '^TestManagerUsesBundledAgentBrowserWithoutPATH$' -count=1
    if ($LASTEXITCODE -ne 0) { throw "Bundled agent-browser regression test failed (exit $LASTEXITCODE)" }

    $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
    & (Join-Path $DistDir "rg.exe") --version
    if ($LASTEXITCODE -ne 0) { throw "Bundled rg.exe cannot run with minimal PATH (exit $LASTEXITCODE)" }

    & (Join-Path $DistDir "agent-browser.exe") --version
    if ($LASTEXITCODE -ne 0) { throw "Bundled agent-browser.exe cannot run with minimal PATH (exit $LASTEXITCODE)" }
} finally {
    $env:PATH = $OriginalPath
    if ($null -eq $OriginalRequireAB) {
        Remove-Item Env:TUKA_REQUIRE_BUNDLED_AGENT_BROWSER -ErrorAction SilentlyContinue
    } else {
        $env:TUKA_REQUIRE_BUNDLED_AGENT_BROWSER = $OriginalRequireAB
    }
    Pop-Location
}

Write-Host "[bundle] Bundle verified: $DistDir" -ForegroundColor Green

if ($Install) {
    Write-Host "[install] Installing Tuka to $InstallDir..." -ForegroundColor Cyan
    # Stop existing Tuka instances if running
    Get-Process -Name "tuka","tukad" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Process -Name "win-ctl","agent-browser" -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$InstallDir*" } | Stop-Process -Force -ErrorAction SilentlyContinue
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
