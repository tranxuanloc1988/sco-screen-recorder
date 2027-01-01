; installer.iss — SCO Screen Recorder V3 official installer (Inno Setup 6).
;
; NON-admin install: PrivilegesRequired=lowest → per-user install into
; %LOCALAPPDATA%\Programs\SCO Screen Recorder V3 — works everywhere, no
; UAC prompt. Mirrors install.cmd semantics (files + Start Menu
; shortcut) and adds an Add/Remove Programs entry + optional Desktop
; icon. No autostart (install.cmd has none). No code signing.
;
; Build (after scripts/package-alpha.ps1 has staged the package):
;   "C:\Users\locnd\AppData\Local\Programs\Inno Setup 6\ISCC.exe" scripts\installer.iss
; Output: dist\sco-screen-recorder-v3-<AppVersion>-win64-setup.exe

#define AppName "SCO Screen Recorder V3"
#define AppVersion "1.1.0"
#define AppPublisher "SCO / Cognition internal"
; Staged package produced by scripts/package-alpha.ps1 — the setup packs
; byte-identical files to the portable zip (install.cmd excluded; the
; setup itself is the installer).
#define StageDir "..\dist\sco-screen-recorder-v3-" + AppVersion + "-win64-portable"

[Setup]
; Fixed AppId — do not change between releases (uninstall/upgrade key).
AppId={{4A2E8C1B-7D53-4F6A-9E2B-5C03EC03D001}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
AppVerName={#AppName} {#AppVersion}
VersionInfoVersion={#AppVersion}
VersionInfoCompany={#AppPublisher}
VersionInfoDescription={#AppName} Setup
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DefaultDirName={localappdata}\Programs\SCO Screen Recorder V3
DefaultGroupName={#AppName}
OutputDir=..\dist
OutputBaseFilename=sco-screen-recorder-v3-{#AppVersion}-win64-setup
SetupIconFile=..\crates\sco-gui\assets\sco.ico
UninstallDisplayIcon={app}\recorder-gui.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; recorder-gui.exe may be running (tray app) — offer to close it instead
; of failing file copies; do NOT auto-relaunch after install.
CloseApplications=yes
CloseApplicationsFilter=recorder-gui.exe,recorder-cli.exe
RestartApplications=no
; Per-user install — no machine-wide assumptions.
DisableDirPage=auto
DisableProgramGroupPage=auto

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop icon"; GroupDescription: "Additional icons:"; Flags: unchecked

[Files]
Source: "{#StageDir}\recorder-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\recorder-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\README.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\KNOWN_ISSUES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\assets\*"; DestDir: "{app}\assets"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\recorder-gui.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\recorder-gui.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
; Optional "launch now" checkbox on the finish page — mirrors install.cmd
; behavior (no autostart entry is ever written).
Filename: "{app}\recorder-gui.exe"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent unchecked
