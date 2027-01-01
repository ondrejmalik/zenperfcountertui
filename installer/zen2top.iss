; Compile with scripts/build_pgo_installer.py. Keep the AppId stable for upgrades.
#ifndef AppVersion
  #error "Missing AppVersion"
#endif
#ifndef Payload
  #error "Missing PGO payload directory"
#endif

[Setup]
AppId={{BA128C3F-415C-4ABE-9530-12CD82580847}
AppName=zen2top
AppVersion={#AppVersion}
AppPublisher=zen2top contributors
AppPublisherURL=https://github.com/ondrejmalik/zenperfcountertui
AppUpdatesURL=https://github.com/ondrejmalik/zenperfcountertui/releases
DefaultDirName={autopf}\zen2top
DefaultGroupName=zen2top
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.22000
OutputBaseFilename=zen2top-setup-x64-v3
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
UninstallDisplayIcon={app}\zen2top-window.exe

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut for the dashboard"; Flags: unchecked
Name: "autostart"; Description: "Open the dashboard when I sign in to Windows"; Flags: unchecked

[Files]
Source: "{#Payload}\zen2top-windows-x64.exe"; DestDir: "{app}"; DestName: "zen2top.exe"; Flags: ignoreversion
Source: "{#Payload}\zen2top-window.exe"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
Type: files; Name: "{userstartup}\zen2top.lnk"; Tasks: not autostart
Type: files; Name: "{autodesktop}\zen2top.lnk"; Tasks: not desktopicon

[Icons]
Name: "{group}\zen2top"; Filename: "{app}\zen2top-window.exe"; WorkingDir: "{app}"
Name: "{group}\zen2top Terminal"; Filename: "{app}\zen2top.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\zen2top"; Filename: "{app}\zen2top-window.exe"; Tasks: desktopicon
Name: "{userstartup}\zen2top"; Filename: "{app}\zen2top-window.exe"; Tasks: autostart

[Run]
Filename: "{app}\zen2top-window.exe"; Description: "Launch zen2top now"; Flags: nowait postinstall skipifsilent
