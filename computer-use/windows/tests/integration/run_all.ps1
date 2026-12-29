[CmdletBinding()]
param(
    [switch]$Demo,
    [switch]$Release,
    [string]$OutputDir
)

$ErrorActionPreference = 'Stop'
$crate = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$repo = (Resolve-Path (Join-Path $crate '../..')).Path
if (-not $OutputDir) {
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
    $OutputDir = Join-Path $crate "target/integration-results/$stamp-$PID"
}
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir)
$null = New-Item -ItemType Directory -Path $output -Force
$profile = if ($Release) { 'release' } else { 'debug' }
$profileArgs = if ($Release) { @('--release') } else { @() }
$results = [ordered]@{}

function Invoke-Suite {
    param(
        [string]$Name,
        [string]$Executable,
        [string[]]$Arguments
    )
    Write-Host ""
    Write-Host "== $Name =="
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    $log = Join-Path $output "$Name.log"
    # The exit code distinguishes RED assertions from successful runs with stderr diagnostics.
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    & $Executable @Arguments 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath $log | Out-Host
    $code = $LASTEXITCODE
    $results[$Name] = [ordered]@{
        status = if ($code -eq 0) { 'PASS' } else { 'FAIL' }
        exit_code = $code
        elapsed_seconds = [Math]::Round($timer.Elapsed.TotalSeconds, 2)
        log = $log
    }
}

Push-Location $crate
try {
    $cargo = (Get-Command cargo -CommandType Application | Select-Object -First 1).Source
    $cargoTarget = Join-Path $crate 'target'
    $build = @('build', '--bin', 'win-ctl', '--example', 'win_ctl_test_app', '--example', 'win_ctl_integration_runner', '--target-dir', $cargoTarget)
    Invoke-Suite -Name 'cargo-build' -Executable $cargo -Arguments ($build + $profileArgs)
    Invoke-Suite -Name 'cargo-test' -Executable $cargo -Arguments (@('test', '--target-dir', $cargoTarget) + $profileArgs)
    if ($results['cargo-build'].status -eq 'PASS') {
        $bin = Join-Path $cargoTarget $profile
        $examples = Join-Path $bin 'examples'
        $runner = Join-Path $examples 'win_ctl_integration_runner.exe'
        $runnerArgs = @(
            '--win-ctl', (Join-Path $bin 'win-ctl.exe'),
            '--test-app', (Join-Path $examples 'win_ctl_test_app.exe'),
            '--output', $output
        )
        if ($Demo) { $runnerArgs += '--demo' }
        Invoke-Suite -Name 'desktop-integration' -Executable $runner -Arguments $runnerArgs
    } else {
        $results['desktop-integration'] = @{ status = 'SKIP'; reason = 'Fixture and runner build failed' }
    }
} finally {
    Pop-Location
}

$builder = Join-Path $repo 'scripts/build-tukad.py'
$daemon = Join-Path $output 'tukad.exe'
$python = (Get-Command python -CommandType Application | Select-Object -First 1).Source
Invoke-Suite -Name 'daemon-build' -Executable $python -Arguments @($builder, 'build', '--debug', '--output', $daemon)
if ($results['daemon-build'].status -eq 'PASS') {
    Invoke-Suite -Name 'computer-client' -Executable $python -Arguments @($builder, 'verify', '--output', $daemon)
}

$results | ConvertTo-Json -Depth 4 | Set-Content -Path (Join-Path $output 'suites.json') -Encoding UTF8
Write-Host ""
Write-Host "Windows integration summary ($profile)"
foreach ($entry in $results.GetEnumerator()) {
    $reason = if ($entry.Value.reason) { " ($($entry.Value.reason))" } else { '' }
    Write-Host ("  {0,-20} {1}{2}" -f $entry.Key, $entry.Value.status, $reason)
}
$report = Join-Path $output 'report.md'
if ($results['desktop-integration'].status -ne 'SKIP' -and (Test-Path -LiteralPath $report)) {
    Write-Host "Report $report"
}
Write-Host "Artifacts $output"
if ($results.Values.status -contains 'FAIL') { exit 1 }
exit 0
