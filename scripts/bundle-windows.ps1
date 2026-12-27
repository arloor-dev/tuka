param(
    [switch]$Install,
    [switch]$StopRunning,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\Tuka"),
    [string]$Version = ""
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $PSScriptRoot
$DaemonDir = Join-Path $RootDir "daemon"
$DesktopDir = Join-Path $RootDir "desktop"
$ComputerWinDir = Join-Path $RootDir "computer-use\windows"
$DistDir = Join-Path $RootDir "dist\Tuka"
$ToolsDir = Join-Path $DesktopDir "target\bundle-tools"
$ToastIdentity = Select-String -Path (Join-Path $DesktopDir "src\notifications\windows.rs") -Pattern '^const APP_ID: &str = "([^"]+)";$'
if (!$ToastIdentity -or !(Select-String -Path (Join-Path $PSScriptRoot "inno\tuka.iss") -SimpleMatch ('#define ToastAppId "' + $ToastIdentity.Matches.Groups[1].Value + '"'))) {
    throw "Windows toast identity mismatch between desktop and installer"
}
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
$SavedPath = $env:PATH
try {
    $ToolsBinDir = Join-Path $ToolsDir "bin"
    $env:PATH = if ([string]::IsNullOrEmpty($SavedPath)) { $ToolsBinDir } else { "$SavedPath;$ToolsBinDir" }
    cargo install ripgrep --version 15.1.0 --locked --no-default-features --root $ToolsDir
    if ($LASTEXITCODE -ne 0) { throw "Building bundled ripgrep failed (exit $LASTEXITCODE)" }
} finally {
    $env:PATH = $SavedPath
}

$BundledAgentBrowser = Join-Path $ToolsDir "bin\agent-browser.exe"
Write-Host "[bundle] Preparing bundled agent-browser v$AgentBrowserVersion (agent-browser.exe)..." -ForegroundColor Cyan
Ensure-BundledAgentBrowser -DestPath $BundledAgentBrowser

$BundledFontsDir = Join-Path $ToolsDir "fonts"
Write-Host "[bundle] Preparing bundled Windows UI fonts (Inter + HarmonyOS Sans SC + JetBrains Mono)..." -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $BundledFontsDir | Out-Null

$LocalFontDirs = @(
    (Join-Path $env:LOCALAPPDATA "Microsoft\Windows\Fonts"),
    (Join-Path $env:SystemRoot "Fonts")
)

function Find-LocalFontFile([string[]]$CandidateNames) {
    foreach ($dir in $LocalFontDirs) {
        if (-not $dir -or -not (Test-Path $dir)) { continue }
        foreach ($name in $CandidateNames) {
            $p = Join-Path $dir $name
            if ((Test-Path $p) -and ((Get-Item $p).Length -gt 0)) {
                return $p
            }
        }
    }
    return $null
}

function Ensure-FontPack {
    param(
        [string]$PackName,
        [string]$ZipUrl,
        [hashtable]$Targets
    )
    $missing = @()
    foreach ($destName in $Targets.Keys) {
        $destPath = Join-Path $BundledFontsDir $destName
        if ((Test-Path $destPath) -and ((Get-Item $destPath).Length -gt 0)) {
            continue
        }
        $localSrc = Find-LocalFontFile $Targets[$destName]
        if ($localSrc) {
            Copy-Item -Force $localSrc $destPath
            Write-Host "[bundle] Copied local font $destName" -ForegroundColor DarkGray
            continue
        }
        $missing += $destName
    }
    if ($missing.Count -eq 0) { return }

    $tmpZip = Join-Path $env:TEMP "tuka-font-$PackName-$([guid]::NewGuid().ToString('N')).zip"
    $tmpExtract = Join-Path $env:TEMP "tuka-font-$PackName-extract-$([guid]::NewGuid().ToString('N'))"
    try {
        Write-Host "[bundle] Downloading $PackName fonts from $ZipUrl ..." -ForegroundColor Yellow
        $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
        if ($null -ne $curl) {
            & $curl.Source -fsSL --retry 3 --connect-timeout 25 -o $tmpZip $ZipUrl
            if ($LASTEXITCODE -ne 0) { throw "curl download failed (exit $LASTEXITCODE)" }
        } else {
            Invoke-WebRequest -Uri $ZipUrl -OutFile $tmpZip
        }
        Expand-Archive -Path $tmpZip -DestinationPath $tmpExtract -Force
        $allExtracted = Get-ChildItem -Path $tmpExtract -Recurse -File -Filter "*.ttf"
        foreach ($destName in $missing) {
            $candidates = $Targets[$destName]
            $matched = $null
            foreach ($cand in $candidates) {
                $matched = $allExtracted | Where-Object { $_.Name -ieq $cand } | Select-Object -First 1
                if ($matched) { break }
            }
            if (-not $matched) {
                throw "Expected font file ($($candidates -join ' / ')) not found inside $ZipUrl"
            }
            Copy-Item -Force $matched.FullName (Join-Path $BundledFontsDir $destName)
            Write-Host "[bundle] Extracted $destName" -ForegroundColor DarkGray
        }
    } finally {
        Remove-Item -Force $tmpZip -ErrorAction SilentlyContinue
        Remove-Item -Recurse -Force $tmpExtract -ErrorAction SilentlyContinue
    }
}

Ensure-FontPack -PackName "Inter" -ZipUrl "https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip" -Targets @{
    "Inter-Regular.ttf"  = @("Inter-Regular.ttf", "Inter_18pt-Regular.ttf")
    "Inter-Medium.ttf"   = @("Inter-Medium.ttf", "Inter_18pt-Medium.ttf")
    "Inter-SemiBold.ttf" = @("Inter-SemiBold.ttf", "Inter_18pt-SemiBold.ttf")
    "Inter-Bold.ttf"     = @("Inter-Bold.ttf", "Inter_18pt-Bold.ttf")
}
Ensure-FontPack -PackName "HarmonyOS-SansSC" -ZipUrl "https://developer.huawei.com/images/download/general/HarmonyOS-Sans.zip" -Targets @{
    "HarmonyOS_SansSC_Regular.ttf" = @("HarmonyOS_SansSC_Regular.ttf", "HarmonyOS_Sans_SC_Regular.ttf")
    "HarmonyOS_SansSC_Medium.ttf"  = @("HarmonyOS_SansSC_Medium.ttf", "HarmonyOS_Sans_SC_Medium.ttf")
    "HarmonyOS_SansSC_Bold.ttf"    = @("HarmonyOS_SansSC_Bold.ttf", "HarmonyOS_Sans_SC_Bold.ttf")
}
Ensure-FontPack -PackName "JetBrainsMono" -ZipUrl "https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip" -Targets @{
    "JetBrainsMono-Regular.ttf" = @("JetBrainsMono-Regular.ttf")
    "JetBrainsMono-Medium.ttf"  = @("JetBrainsMono-Medium.ttf")
    "JetBrainsMono-Bold.ttf"    = @("JetBrainsMono-Bold.ttf")
}

Write-Host "[bundle] Building Go daemon (tukad.exe)..." -ForegroundColor Cyan
Push-Location $DaemonDir
try {
    python (Join-Path $RootDir "scripts/build-tukad.py") build --target windows-amd64 --output (Join-Path $DaemonDir "tukad.exe")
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
foreach ($file in @("ghostty-vt.dll", "conpty.dll", "OpenConsole.exe")) {
    Copy-Item (Join-Path $DesktopDir "target\release\$file") $DistDir
}
Copy-Item (Join-Path $DesktopDir "src\terminal\LICENSES.txt") (Join-Path $DistDir "terminal-licenses.txt")
# 192px rendition of desktop/assets/tuka.svg from scripts/generate-icons.py.
Copy-Item (Join-Path $RootDir "desktop\assets\notification.png") (Join-Path $DistDir "notification.png")
Copy-Item (Join-Path $DaemonDir "third_party/go-sqlite3/native/windows-amd64/database-licenses.txt") $DistDir
Copy-Item (Join-Path $DaemonDir "tukad.exe") (Join-Path $DistDir "tukad.exe")
Copy-Item (Join-Path $ToolsDir "bin\rg.exe") (Join-Path $DistDir "rg.exe")
Copy-Item $BundledAgentBrowser (Join-Path $DistDir "agent-browser.exe")
Copy-Item (Join-Path $ComputerWinDir "target\release\win-ctl.exe") (Join-Path $DistDir "win-ctl.exe")
python (Join-Path $PSScriptRoot "bundle-msvc-runtime.py") $DistDir
if ($LASTEXITCODE -ne 0) { throw "Bundling MSVC runtime failed (exit $LASTEXITCODE)" }
if (Test-Path (Join-Path $RootDir "builtin-skills")) {
    Copy-Item -Recurse -Force (Join-Path $RootDir "builtin-skills") (Join-Path $DistDir "builtin-skills")
}
if (Test-Path $BundledFontsDir) {
    $DistFontsDir = Join-Path $DistDir "fonts"
    New-Item -ItemType Directory -Force -Path $DistFontsDir | Out-Null
    Get-ChildItem -Path $BundledFontsDir -File -Filter "*.ttf" | ForEach-Object {
        Copy-Item -Force $_.FullName (Join-Path $DistFontsDir $_.Name)
    }
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $inPackage = $false
    foreach ($line in Get-Content -Path (Join-Path $DesktopDir "Cargo.toml")) {
        if ($line -match '^\[package\]') { $inPackage = $true; continue }
        if ($inPackage -and $line -match '^\[') { break }
        if ($inPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') {
            $Version = $Matches[1]
            break
        }
    }
}
if (-not [string]::IsNullOrWhiteSpace($Version)) {
    [System.IO.File]::WriteAllText((Join-Path $DistDir "version.txt"), ($Version.Trim() + "`n"))
    Write-Host "[bundle] Stamped Windows release version $($Version.Trim())" -ForegroundColor DarkGray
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
    python (Join-Path $RootDir "scripts/build-tukad.py") test --target windows-amd64 '--' ./internal/tools -run '^TestFileServiceUsesBundledRipgrepWithoutPATH$' -count=1
    if ($LASTEXITCODE -ne 0) { throw "Bundled ripgrep regression test failed (exit $LASTEXITCODE)" }

    python (Join-Path $RootDir "scripts/build-tukad.py") test --target windows-amd64 '--' ./internal/browseragent -run '^TestManagerUsesBundledAgentBrowserWithoutPATH$' -count=1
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

    if ($StopRunning) {
        Write-Host "[install] Stopping existing Tuka instances (-StopRunning)..." -ForegroundColor Yellow
        Get-Process -Name "tuka","tukad" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
        Get-Process -Name "win-ctl","agent-browser","OpenConsole" -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$InstallDir*" } | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
    }

    if (-not (Test-Path $InstallDir)) {
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    }

    $OldRoot = Join-Path $InstallDir ".old"
    if (Test-Path $OldRoot) {
        Get-ChildItem -Force -Path $OldRoot -ErrorAction SilentlyContinue | ForEach-Object {
            try {
                Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction Stop
            } catch {
                # Previous running process still holds this file; retry on a later install.
            }
        }
        if (-not (Get-ChildItem -Force -Path $OldRoot -ErrorAction SilentlyContinue)) {
            Remove-Item -LiteralPath $OldRoot -Force -ErrorAction SilentlyContinue
        }
    }

    $OldRunDir = $null
    $StagedLockedFiles = [System.Collections.Generic.List[string]]::new()

    function Get-RelativePathCompat {
        param(
            [Parameter(Mandatory)][string]$BaseDir,
            [Parameter(Mandatory)][string]$FullPath
        )
        $base = [System.IO.Path]::GetFullPath($BaseDir).TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
        $target = [System.IO.Path]::GetFullPath($FullPath)
        if ($target.StartsWith($base, [System.StringComparison]::OrdinalIgnoreCase)) {
            return $target.Substring($base.Length)
        }
        throw "Path '$FullPath' is outside base directory '$BaseDir'"
    }

    function Remove-OrStageLockedPath {
        param([Parameter(Mandatory)][string]$TargetPath)

        if (-not (Test-Path -LiteralPath $TargetPath)) {
            return
        }

        $item = Get-Item -LiteralPath $TargetPath -Force
        if ($item.PSIsContainer) {
            try {
                Remove-Item -LiteralPath $TargetPath -Recurse -Force -ErrorAction Stop
                return
            } catch {
                Get-ChildItem -LiteralPath $TargetPath -Force -ErrorAction SilentlyContinue | ForEach-Object {
                    Remove-OrStageLockedPath -TargetPath $_.FullName
                }
                if (-not (Get-ChildItem -LiteralPath $TargetPath -Force -ErrorAction SilentlyContinue)) {
                    Remove-Item -LiteralPath $TargetPath -Force -ErrorAction SilentlyContinue
                }
                return
            }
        }

        try {
            Remove-Item -LiteralPath $TargetPath -Force -ErrorAction Stop
        } catch {
            if ($null -eq $script:OldRunDir) {
                $script:OldRunDir = Join-Path $OldRoot (Get-Date -Format "yyyyMMdd-HHmmss-fff")
                New-Item -ItemType Directory -Force -Path $script:OldRunDir | Out-Null
            }
            $relPath = Get-RelativePathCompat -BaseDir $InstallDir -FullPath $TargetPath
            $stageDest = Join-Path $script:OldRunDir $relPath
            $stageParent = Split-Path -Parent $stageDest
            if (-not (Test-Path -LiteralPath $stageParent)) {
                New-Item -ItemType Directory -Force -Path $stageParent | Out-Null
            }
            try {
                # NTFS allows renaming/moving running executables within the same volume
                # without terminating the running process.
                Move-Item -LiteralPath $TargetPath -Destination $stageDest -Force -ErrorAction Stop
                $script:StagedLockedFiles.Add($relPath)
            } catch {
                throw "Failed to replace locked file '$TargetPath' (re-run with -StopRunning if needed): $($_.Exception.Message)"
            }
        }
    }

    Get-ChildItem -Force -Path $InstallDir | Where-Object { $_.Name -ne ".old" } | ForEach-Object {
        Remove-OrStageLockedPath -TargetPath $_.FullName
    }

    Get-ChildItem -LiteralPath $DistDir -Recurse -Directory | ForEach-Object {
        $rel = Get-RelativePathCompat -BaseDir $DistDir -FullPath $_.FullName
        $destDir = Join-Path $InstallDir $rel
        if (-not (Test-Path -LiteralPath $destDir)) {
            New-Item -ItemType Directory -Force -Path $destDir | Out-Null
        }
    }
    Get-ChildItem -LiteralPath $DistDir -Recurse -File | ForEach-Object {
        $rel = Get-RelativePathCompat -BaseDir $DistDir -FullPath $_.FullName
        $destFile = Join-Path $InstallDir $rel
        $destParent = Split-Path -Parent $destFile
        if (-not (Test-Path -LiteralPath $destParent)) {
            New-Item -ItemType Directory -Force -Path $destParent | Out-Null
        }
        Copy-Item -LiteralPath $_.FullName -Destination $destFile -Force
    }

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
    if ($StagedLockedFiles.Count -gt 0) {
        Write-Host "[install] Tuka is still running; hot-swapped in-use binaries ($($StagedLockedFiles -join ', ')) into $OldRunDir." -ForegroundColor Yellow
        Write-Host "[install] Restart Tuka when convenient to switch to the newly installed version." -ForegroundColor Yellow
    }
}
