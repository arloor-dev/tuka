param([int]$TestProcess, [switch]$Terminal)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$element = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]::Descendants
$owner = New-Object System.Windows.Automation.PropertyCondition($element::ProcessIdProperty, $TestProcess)
Add-Type -Namespace TukaTest -Name Desktop -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern System.IntPtr GetForegroundWindow();
[System.Runtime.InteropServices.DllImport("user32.dll")]
private static extern bool SetForegroundWindow(System.IntPtr hwnd);
[System.Runtime.InteropServices.DllImport("user32.dll")]
private static extern uint GetWindowThreadProcessId(System.IntPtr hwnd, out uint pid);
public static bool ActivateFixture(int handle, int process) {
    var hwnd = new System.IntPtr(handle);
    uint pid;
    return handle != 0 && GetWindowThreadProcessId(hwnd, out pid) != 0 &&
        pid == process && SetForegroundWindow(hwnd);
}
'@
if ($Terminal) {
    $activation = 'not requested'
    # Inspect only the single isolated S6 process, never an existing user's Tuka window.
    for ($i = 0; $i -lt 32; $i++) {
        $windows = $element::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $owner)
        if ($windows.Count -eq 1) {
            $handle = $windows[0].Current.NativeWindowHandle
            if (!$handle -or [TukaTest.Desktop]::GetForegroundWindow().ToInt64() -ne $handle) {
                if ($handle -and $activation -eq 'not requested') {
                    $activation = [TukaTest.Desktop]::ActivateFixture($handle, $TestProcess).ToString()
                }
                $missing = "foreground (activation: $activation)"
                Start-Sleep -Milliseconds 125
                continue
            }
            $missing = @()
            foreach ($name in @('grid', 'panel', 'paste')) {
                $byId = New-Object System.Windows.Automation.PropertyCondition($element::AutomationIdProperty, "tuka.terminal.$name")
                $node = $windows[0].FindFirst($scope, $byId)
                if (!$node) { $missing += $name }
                elseif ($name -eq 'grid' -and !$node.Current.HasKeyboardFocus) {
                    $missing += 'grid focus'
                }
            }
            if ($missing.Count -eq 0 -and [TukaTest.Desktop]::GetForegroundWindow().ToInt64() -eq $handle) {
                Write-Output 'PASS: terminal UIA grid focus, panel and controls'
                exit 0
            }
        }
        Start-Sleep -Milliseconds 125
    }
    throw "Terminal fixture UIA verification failed: $missing"
}
# Both driver windows contain the same controls. UIA enumeration order does
# not identify the foreground window, and SetFocus on an inactive AccessKit
# tree cannot verify keyboard focus.
$buttons = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
$radio = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty, [System.Windows.Automation.ControlType]::RadioButton)
$activation = 'not requested'
for ($i = 0; $i -lt 32; $i++) {
    $windows = $element::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $owner)
    if ($windows.Count -eq 2) {
        $active = [TukaTest.Desktop]::GetForegroundWindow().ToInt64()
        $w = $windows | Where-Object { $active -ne 0 -and $_.Current.NativeWindowHandle -eq $active } | Select-Object -First 1
        if ($w) {
            $q = $w.FindAll($scope, $buttons) | Where-Object { $_.Current.Name -eq '提问' } | Select-Object -First 1
            if ($q) { break }
        } elseif ($activation -eq 'not requested' -and $windows[0].Current.NativeWindowHandle) {
            # A preceding replay can return focus to the worker console.
            # Request activation once, then still require the OS to confirm it.
            $activation = [TukaTest.Desktop]::ActivateFixture($windows[0].Current.NativeWindowHandle, $TestProcess).ToString()
        }
    }
    Start-Sleep -Milliseconds 125
}
if ($windows.Count -ne 2) { throw "Expected 2 fixture windows; got $($windows.Count)" }
if (!$w) { throw "Neither fixture window is foreground (activation: $activation)" }
if (!$q) { throw 'Question button missing' }
$q.SetFocus()
for ($i = 0; $i -lt 20; $i++) {
    if ($q.Current.HasKeyboardFocus) { break }
    Start-Sleep -Milliseconds 100
}
if ([TukaTest.Desktop]::GetForegroundWindow().ToInt64() -ne $active) { throw 'Fixture lost foreground before Invoke' }
if (!$q.Current.HasKeyboardFocus) { throw 'UIA focus failed' }
$q.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
for ($i = 0; $i -lt 8; $i++) {
    Start-Sleep -Milliseconds 200
    $choices = @($w.FindAll($scope, $radio) | ForEach-Object { $_.Current.Name })
    if (($choices -join ',') -eq 'Alpha,Beta') {
        Write-Output "PASS: UIA focus, Invoke, Alpha,Beta (activation: $activation)"
        exit 0
    }
}
throw "Unexpected radio choices: $choices"
