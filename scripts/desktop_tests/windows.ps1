# SSH runs in Session 0. Launch only the synthetic worker on the logged-in desktop.
$ErrorActionPreference = 'Stop'
$run = (Get-Location).Path
$name = 'TukaDesktopTest-' + (Split-Path $run -Leaf)
$action = New-ScheduledTaskAction -Execute (Get-Command python.exe).Source `
    -WorkingDirectory $run -Argument '-X utf8 -u scripts/desktop_tests/worker.py'
$user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes 350) `
    -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings | Out-Null
try {
    Start-ScheduledTask $name
    $deadline = (Get-Date).AddSeconds(45)
    do {
        Start-Sleep -Seconds 1
        $running = (Get-ScheduledTask $name).State -in 'Running','Queued'
        if (!$running -and (Test-Path 'results/report.json')) { break }
        if (!$running -and (Get-Date) -gt $deadline) { throw 'Interactive task did not start or produce evidence' }
    } while ($true)
    $code = (Get-ScheduledTaskInfo $name).LastTaskResult
} finally {
    if ((Get-ScheduledTask $name).State -in 'Running','Queued') { Stop-ScheduledTask $name }
    Unregister-ScheduledTask $name -Confirm:$false
}
exit $code
