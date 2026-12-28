param(
    [switch]$InstallSkill = $true,
    [string]$SkillInstallDir = (Join-Path $env:USERPROFILE ".tuka\skills\win-computer-use")
)

$ErrorActionPreference = "Stop"

$RootDir = $PSScriptRoot
$WinSrcDir = Join-Path $RootDir "windows"
$BinDir = Join-Path $RootDir "bin"
$OutExe = Join-Path $BinDir "win-ctl.exe"

Write-Host "[win-ctl] Running Rust unit tests..." -ForegroundColor Cyan
Push-Location $WinSrcDir
try {
    cargo test
    if ($LASTEXITCODE -ne 0) { throw "Rust tests failed" }
    Write-Host "[win-ctl] Building release binary..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "Rust build failed" }
} finally {
    Pop-Location
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
Copy-Item -Force (Join-Path $WinSrcDir "target\release\win-ctl.exe") $OutExe
Write-Host "[win-ctl] Built: $OutExe" -ForegroundColor Green

$DaemonExe = Join-Path $BinDir "tukad.exe"
$DaemonBuilder = Join-Path $RootDir "..\scripts\build-tukad.py"
python $DaemonBuilder build --target windows-amd64 --output $DaemonExe --licenses (Join-Path $BinDir "database-licenses.txt")
if ($LASTEXITCODE -ne 0) { throw "Daemon build failed" }
python $DaemonBuilder verify --output $DaemonExe
if ($LASTEXITCODE -ne 0) { throw "Daemon integration tests failed" }

if ($InstallSkill) {
    $srcHash = (Get-FileHash -Algorithm SHA256 $OutExe).Hash
    Write-Host "[win-ctl] Installing Agent Skill to $SkillInstallDir..." -ForegroundColor Cyan
    $dstBinDir = Join-Path $SkillInstallDir "bin"
    $dstExe = Join-Path $dstBinDir "win-ctl.exe"
    New-Item -ItemType Directory -Force -Path $dstBinDir | Out-Null

    Copy-Item -Force (Join-Path $BinDir "database-licenses.txt") $dstBinDir
    $needCopy = $true
    if (Test-Path $dstExe) {
        $dstHash = (Get-FileHash -Algorithm SHA256 $dstExe).Hash
        if ($dstHash -eq $srcHash) {
            $needCopy = $false
        }
    }
    if ($needCopy) {
        try {
            Copy-Item -Force $OutExe $dstExe
        } catch {
            throw "Stop the old MCP server before updating $dstExe : $_"
        }
    }
    Copy-Item -Force (Join-Path $RootDir "SKILL.md") (Join-Path $SkillInstallDir "SKILL.md")
    Copy-Item -Force (Join-Path $RootDir "README.md") (Join-Path $SkillInstallDir "README.md")
    Copy-Item -Force $DaemonExe (Join-Path $dstBinDir "tukad.exe")
    New-Item -ItemType Directory -Force -Path (Join-Path $SkillInstallDir "references") | Out-Null
    Copy-Item -Force (Join-Path $RootDir "references\native-controller.md") (Join-Path $SkillInstallDir "references\native-controller.md")
    Write-Host "[win-ctl] Skill installed: $SkillInstallDir" -ForegroundColor Green
}

Write-Host "[win-ctl] Running doctor check..." -ForegroundColor Cyan
& $OutExe doctor
