; LunaSeek Windows installer (Inno Setup 6).
;
; Local build (from repo root, after `cargo build --release -p lunaseek`):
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
  #define MySourceDir "..\..\target\release"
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

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "startup"; Description: "Start LunaSeek when Windows starts"; GroupDescription: "Other:"; Flags: unchecked

[Files]
Source: "{#MySourceDir}\lunaseek.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\lunaseek.exe"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\lunaseek.exe"; Tasks: desktopicon
Name: "{userstartup}\{#MyAppName}"; Filename: "{app}\lunaseek.exe"; Tasks: startup

[Run]
Filename: "{app}\lunaseek.exe"; Description: "Launch {#MyAppName}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; User config lives under ProgramData and is kept on uninstall.
