; Inno Setup script. CI builds it after staging vesper.exe and ui\ in SourceDir:
;   ISCC /DAppVersion=<sha> /DSourceDir=<dir> installer\vesper.iss
; Installs per user (no admin prompt), so Vesper's self-update can rewrite its own files.
#ifndef AppVersion
  #define AppVersion "dev"
#endif
#ifndef SourceDir
  #define SourceDir "..\dist"
#endif

[Setup]
AppId={{B8E4F2A0-6B1D-4C5E-9A33-7D2F0C1E8A44}
AppName=Vesper
AppVersion={#AppVersion}
AppPublisher=CrudusLiv
AppPublisherURL=https://github.com/CrudusLiv/vesper-rust
DefaultDirName={autopf}\Vesper
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\LICENSE
OutputBaseFilename=VesperSetup
OutputDir=Output
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\vesper.exe
; Drop an icon at assets\vesper.ico and it's used for the installer too.
#ifexist "..\assets\vesper.ico"
SetupIconFile=..\assets\vesper.ico
#endif

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "{#SourceDir}\vesper.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\ui\*"; DestDir: "{app}\ui"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Vesper"; Filename: "{app}\vesper.exe"
Name: "{autodesktop}\Vesper"; Filename: "{app}\vesper.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\vesper.exe"; Description: "Start Vesper"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "taskkill.exe"; Parameters: "/f /im vesper.exe"; Flags: runhidden; RunOnceId: "StopVesper"

; Left behind by self-updates, which swap files the installer doesn't know about.
[UninstallDelete]
Type: filesandordirs; Name: "{app}\ui"
Type: filesandordirs; Name: "{app}\vesper-update"
Type: files; Name: "{app}\vesper.old.exe"
Type: files; Name: "{app}\vesper-update.zip"
