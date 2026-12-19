param([int]$TestProcess, [switch]$Terminal)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$element = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]::Descendants
$owner = New-Object System.Windows.Automation.PropertyCondition($element::ProcessIdProperty, $TestProcess)
$windows = $element::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $owner)
if ($Terminal) {
    # Inspect only the single isolated S6 process, never an existing user's Tuka window.
    for ($i = 0; $i -lt 32; $i++) {
        $windows = $element::RootElement.FindAll([System.Windows.Automation.TreeScope]::Children, $owner)
        if ($windows.Count -eq 1) {
            $missing = @()
            foreach ($name in @('grid', 'panel', 'paste', 'quote', 'new', 'tab.1', 'close.1')) {
                $byId = New-Object System.Windows.Automation.PropertyCondition($element::AutomationIdProperty, "tuka.terminal.$name")
                $node = $windows[0].FindFirst($scope, $byId)
                if (!$node) { $missing += $name }
                elseif ($name -eq 'grid' -and !$node.Current.HasKeyboardFocus) {
                    $missing += 'grid focus'
                }
            }
            if ($missing.Count -eq 0) {
                Write-Output 'PASS: terminal UIA grid focus, panel and controls'
                exit 0
            }
        }
        Start-Sleep -Milliseconds 125
    }
    throw "Terminal fixture UIA verification failed: $missing"
}
if ($windows.Count -ne 2) { throw "Expected 2 fixture windows; got $($windows.Count)" }
$buttons = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
$radio = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty, [System.Windows.Automation.ControlType]::RadioButton)
foreach ($w in $windows) {
    for ($i = 0; $i -lt 8; $i++) {
        $q = $w.FindAll($scope, $buttons) | Where-Object { $_.Current.Name -eq '提问' } | Select-Object -First 1
        if ($q) { break }
        Start-Sleep -Milliseconds 250
    }
    if (!$q) { continue }
    $q.SetFocus()
    Start-Sleep -Milliseconds 200
    if (!$q.Current.HasKeyboardFocus) { throw 'UIA focus failed' }
    $q.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    for ($i = 0; $i -lt 8; $i++) {
        Start-Sleep -Milliseconds 200
        $choices = @($w.FindAll($scope, $radio) | ForEach-Object { $_.Current.Name })
        if (($choices -join ',') -eq 'Alpha,Beta') {
            Write-Output 'PASS: UIA focus, Invoke, Alpha,Beta'
            exit 0
        }
    }
    throw "Unexpected radio choices: $choices"
}
throw 'Question button missing'
