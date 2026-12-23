; LunaSeek Windows installer (Inno Setup 6).
;
; Local build (from repo root, after `cargo build --release -p lunaseek`):
;   powershell -File .github\scripts\stage-windows.ps1 -Exe target\release\lunaseek.exe -Destination dist
;   iscc .github\scripts\lunaseek.iss /DMyAppVersion=0.1.0
;
; CI passes absolute MySourceDir, MyAppVersion, and OutputDir.

#ifndef MyAppName
  #define MyAppName "LunaSeek"
#endif
#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef MySourceDir
  #define MySourceDir "..\..\dist"
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "lunaseek-windows-x86_64-setup"
#endif

[Setup]
AppId={{7C4E9A2B-1D8F-4E6A-9B3C-5F0A8D2E1C4B}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher=LunaSeek
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
WizardStyle=modern
UninstallDisplayIcon={app}\lunaseek.exe
; LunaSeek normally runs in the background, so upgrades must close it without asking.
CloseApplications=force

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#MySourceDir}\lunaseek.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Older installers used a Startup shortcut. LunaSeek now registers itself under Run.
Type: files; Name: "{userstartup}\{#MyAppName}.lnk"

[Registry]
; Written by LunaSeek itself; setup only removes it on uninstall.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "LunaSeek"; Flags: uninsdeletevalue dontcreatekey

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\lunaseek.exe"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\lunaseek.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\lunaseek.exe"; Description: "Launch {#MyAppName}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; A running copy would lock its own files.
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM lunaseek.exe"; Flags: runhidden; RunOnceId: "StopLunaSeek"

; Settings, launch history and custom apps under LocalAppData and ProgramData are kept on uninstall.
