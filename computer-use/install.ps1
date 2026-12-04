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
    Write-Host "[win-ctl] Building release binary..." -ForegroundColor Cyan
    cargo build --release
} finally {
    Pop-Location
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
Copy-Item -Force (Join-Path $WinSrcDir "target\release\win-ctl.exe") $OutExe
Write-Host "[win-ctl] Built: $OutExe" -ForegroundColor Green

if ($InstallSkill) {
    $srcHash = (Get-FileHash -Algorithm SHA256 $OutExe).Hash
    Write-Host "[win-ctl] Installing Agent Skill to $SkillInstallDir..." -ForegroundColor Cyan
    $dstBinDir = Join-Path $SkillInstallDir "bin"
    $dstExe = Join-Path $dstBinDir "win-ctl.exe"
    New-Item -ItemType Directory -Force -Path $dstBinDir | Out-Null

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
            Write-Warning "[win-ctl] Skipped updating locked binary at $dstExe (in use by running MCP server): $_"
        }
    }
    Copy-Item -Force (Join-Path $RootDir "SKILL.md") (Join-Path $SkillInstallDir "SKILL.md")
    Copy-Item -Force (Join-Path $RootDir "README.md") (Join-Path $SkillInstallDir "README.md")
    Write-Host "[win-ctl] Skill installed: $SkillInstallDir" -ForegroundColor Green
}

Write-Host "[win-ctl] Running doctor check..." -ForegroundColor Cyan
& $OutExe doctor --pretty
