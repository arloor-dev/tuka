param([int]$TestProcess)
$ErrorActionPreference = 'Stop'
$p = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$TestProcess"
if ($null -eq $p.WorkingSetPrivate) { throw 'Private working set unavailable' }
$gpu = Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory `
    -Filter "Name LIKE 'pid_${TestProcess}[_]%'"
@{
    private_ws = $p.WorkingSetPrivate
    gpu_dedicated = ($gpu | Measure-Object DedicatedUsage -Sum).Sum
    gpu_shared = ($gpu | Measure-Object SharedUsage -Sum).Sum
} | ConvertTo-Json -Compress
