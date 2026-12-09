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
CloseApplications=yes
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

[Icons]
Name: "{group}\Tuka"; Filename: "{app}\tuka.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\Tuka"; Filename: "{app}\tuka.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\tuka.exe"; Description: "{cm:LaunchProgram,Tuka}"; Flags: nowait postinstall skipifsilent
