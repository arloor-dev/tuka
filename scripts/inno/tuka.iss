; Tuka Windows setup. Compiled by scripts/release-windows.mjs via ISCC.exe.
; Per-user install, same directory as scripts/bundle-windows.ps1 -Install.

#ifndef AppVersion
  #define AppVersion "0.1.8"
#endif
#ifndef VersionInfoVersion
  #define VersionInfoVersion "0.1.8.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\Tuka"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist\release"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef ArchAllowed
  #define ArchAllowed "x64compatible"
#endif
#ifndef ArchMode
  #define ArchMode "x64compatible"
#endif

[Setup]
AppId={{3540EE95-0D7F-4F93-829F-540AFD14C809}
AppName=Tuka
AppVersion={#AppVersion}
AppVerName=Tuka {#AppVersion}
AppPublisher=arloor
AppPublisherURL=https://github.com/arloor/tuka
AppSupportURL=https://github.com/arloor/tuka
AppUpdatesURL=https://github.com/arloor/tuka/releases
DefaultDirName={localappdata}\Programs\Tuka
DefaultGroupName=Tuka
DisableProgramGroupPage=yes
DisableDirPage=auto
OutputDir={#OutputDir}
OutputBaseFilename=Tuka-Setup-{#AppVersion}-windows-{#Arch}
SetupIconFile=..\..\desktop\assets\tuka.ico
UninstallDisplayIcon={app}\tuka.exe
UninstallDisplayName=Tuka
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=lowest
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchMode}
CloseApplications=no
RestartApplications=no
VersionInfoVersion={#VersionInfoVersion}
VersionInfoCompany=arloor
VersionInfoProductName=Tuka
VersionInfoDescription=Tuka desktop setup

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

#define ToastAppId "Arloor.Tuka"

[Registry]
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#ToastAppId}"; ValueType: string; ValueName: "DisplayName"; ValueData: "Tuka"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#ToastAppId}"; ValueType: string; ValueName: "IconUri"; ValueData: "{app}\notification.png"; Flags: uninsdeletevalue uninsdeletekeyifempty

[Icons]
Name: "{group}\Tuka"; Filename: "{app}\tuka.exe"; WorkingDir: "{app}"; AppUserModelID: "{#ToastAppId}"
Name: "{autodesktop}\Tuka"; Filename: "{app}\tuka.exe"; WorkingDir: "{app}"; AppUserModelID: "{#ToastAppId}"; Tasks: desktopicon

[Run]
Filename: "{app}\tuka.exe"; Description: "{cm:LaunchProgram,Tuka}"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopRunningTukaProcesses(const RawAppDir: String);
var
  AppDir: String;
  ScriptPath: String;
  ScriptText: String;
  PowerShellExe: String;
  Params: String;
  ResultCode: Integer;
begin
  AppDir := RemoveBackslashUnlessRoot(Trim(RawAppDir));
  if (AppDir = '') or (not DirExists(AppDir)) then
    Exit;

  ScriptPath := ExpandConstant('{tmp}\tuka-stop-processes.ps1');
  ScriptText :=
    'param([string]$AppDir)' + #13#10 +
    '$ErrorActionPreference = ''SilentlyContinue''' + #13#10 +
    'if ([string]::IsNullOrWhiteSpace($AppDir) -or -not (Test-Path -LiteralPath $AppDir)) { exit 0 }' + #13#10 +
    '$prefix = [System.IO.Path]::GetFullPath($AppDir).TrimEnd(''\'', ''/'') + ''\''' + #13#10 +
    '$allTargets = @(''tuka.exe'', ''tukad.exe'', ''agent-browser.exe'', ''win-ctl.exe'', ''OpenConsole.exe'', ''rg.exe'')' + #13#10 +
    'function Get-AppProcs([string[]]$Names) {' + #13#10 +
    '  $pids = New-Object System.Collections.Generic.HashSet[int]' + #13#10 +
    '  try {' + #13#10 +
    '    foreach ($p in (Get-CimInstance Win32_Process -ErrorAction Stop)) {' + #13#10 +
    '      $exe = $p.ExecutablePath' + #13#10 +
    '      if (-not $exe) { continue }' + #13#10 +
    '      $full = [System.IO.Path]::GetFullPath($exe)' + #13#10 +
    '      if (-not $full.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) { continue }' + #13#10 +
    '      $leaf = [System.IO.Path]::GetFileName($full).ToLowerInvariant()' + #13#10 +
    '      if ($Names -contains $leaf) { [void]$pids.Add([int]$p.ProcessId) }' + #13#10 +
    '    }' + #13#10 +
    '  } catch {' + #13#10 +
    '    $baseNames = $Names | ForEach-Object { [System.IO.Path]::GetFileNameWithoutExtension($_) }' + #13#10 +
    '    foreach ($p in (Get-Process -Name $baseNames -ErrorAction SilentlyContinue)) {' + #13#10 +
    '      $exe = $p.Path' + #13#10 +
    '      if (-not $exe) { continue }' + #13#10 +
    '      $full = [System.IO.Path]::GetFullPath($exe)' + #13#10 +
    '      if ($full.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) { [void]$pids.Add([int]$p.Id) }' + #13#10 +
    '    }' + #13#10 +
    '  }' + #13#10 +
    '  return @($pids)' + #13#10 +
    '}' + #13#10 +
    'function Stop-ProcTree([int]$ProcessId) {' + #13#10 +
    '  if ($ProcessId -le 0 -or $ProcessId -eq $PID) { return }' + #13#10 +
    '  & taskkill.exe /T /F /PID $ProcessId *> $null' + #13#10 +
    '  Stop-Process -Id $ProcessId -Force -ErrorAction SilentlyContinue' + #13#10 +
    '}' + #13#10 +
    '$tukaPids = @(Get-AppProcs @(''tuka.exe''))' + #13#10 +
    'if ($tukaPids.Count -gt 0) {' + #13#10 +
    '  foreach ($id in $tukaPids) { Stop-ProcTree $id }' + #13#10 +
    '  for ($w = 0; $w -lt 8; $w++) {' + #13#10 +
    '    Start-Sleep -Milliseconds 100' + #13#10 +
    '    if (@(Get-AppProcs @(''tukad.exe'')).Count -eq 0) { break }' + #13#10 +
    '  }' + #13#10 +
    '}' + #13#10 +
    'for ($attempt = 0; $attempt -lt 15; $attempt++) {' + #13#10 +
    '  $remaining = @(Get-AppProcs $allTargets)' + #13#10 +
    '  if ($remaining.Count -eq 0) { break }' + #13#10 +
    '  foreach ($id in $remaining) { Stop-ProcTree $id }' + #13#10 +
    '  Start-Sleep -Milliseconds 300' + #13#10 +
    '}' + #13#10 +
    'exit 0' + #13#10;

  if not SaveStringToFile(ScriptPath, ScriptText, False) then
    Exit;

  PowerShellExe := ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe');
  if not FileExists(PowerShellExe) then
    PowerShellExe := 'powershell.exe';

  Params :=
    '-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "' +
    ScriptPath + '" -AppDir "' + AppDir + '"';
  Exec(PowerShellExe, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  DeleteFile(ScriptPath);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningTukaProcesses(ExpandConstant('{app}'));
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    StopRunningTukaProcesses(ExpandConstant('{app}'));
end;
