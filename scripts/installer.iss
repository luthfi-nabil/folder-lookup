; Folder Lookup - Inno Setup 6 script (task B14).
; Built by scripts\package.ps1, which passes these on the ISCC command line:
;   /DAppVersion=0.1.1  /DSourceDir=<folder with folder-lookup.exe, README.txt, THIRD-PARTY-LICENSES.txt>
;   /DOutputDir=<app\dist>  /DOutputBaseName=FolderLookup-0.1.1-x64-setup
; Plan assumption A4: per-user install, no administrator rights, unsigned (SmartScreen may warn).

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\release"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif
#ifndef OutputBaseName
  #define OutputBaseName "FolderLookup-" + AppVersion + "-x64-setup"
#endif

#define AppName "Folder Lookup"
#define AppExe  "folder-lookup.exe"

[Setup]
; Fixed identity: keeps upgrades and the uninstaller entry tied to the same app. Never change it.
AppId={{6F1B7C52-3D0A-4E8B-9A41-5C2E7D9B1F63}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppComments=Read-only folder size lookup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Per user: no administrator rights. {autopf} becomes %LOCALAPPDATA%\Programs\ for a non-admin install.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; The setup program's own icon. The path is relative to this script. Shortcuts and the installed-apps
; list use the icon inside folder-lookup.exe (put there by build.rs).
SetupIconFile=..\design\logo\export\folder-lookup.ico
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExe}
; Not signed: Windows SmartScreen may warn on first run (see README.txt).

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.txt"; DestDir: "{app}"; Flags: ignoreversion isreadme
Source: "{#SourceDir}\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\Read me"; Filename: "{app}\README.txt"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "Start {#AppName}"; Flags: nowait postinstall skipifsilent

; The uninstaller removes only what it installed. Settings and scan history in %APPDATA%\FolderLookup\
; belong to the user and are kept (README.txt says how to delete them).
