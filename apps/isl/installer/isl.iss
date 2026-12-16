; Builds the Windows installer of ISL with Inno Setup 6.
; CI runs: ISCC /DAppVersion=26.12.16.1 /DSourceDir=<folder with isl.exe> /O<output folder> isl.iss
; ISL updates itself by running this installer silently, see src/update.rs.

#ifndef AppVersion
  #define AppVersion "0.0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\..\target\release"
#endif

[Setup]
; Never change this GUID, Windows uses it to recognise an older install.
AppId={{6C1E2F6B-5D0A-4C55-9B3E-1F6A0D7B8E42}
AppName=ISL
AppVerName=ISL {#AppVersion}
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}
AppPublisher=ISL
DefaultDirName={autopf}\ISL
DefaultGroupName=ISL
DisableProgramGroupPage=yes
; Installs for the current user only, so there is no administrator prompt and
; ISL can update itself without one.
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputBaseFilename=isl-{#AppVersion}-windows-x64-setup
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\isl.exe
UninstallDisplayName=ISL - Insider Minecraft Launcher
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"

[Files]
Source: "{#SourceDir}\isl.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\ISL"; Filename: "{app}\isl.exe"; Comment: "ISL - Insider Minecraft Launcher"
Name: "{autodesktop}\ISL"; Filename: "{app}\isl.exe"; Tasks: desktopicon

[Run]
; After a normal install the last page offers to start ISL.
Filename: "{app}\isl.exe"; Description: "Start ISL"; Flags: nowait postinstall skipifsilent
; After an update ISL started the installer silently, so start it again.
Filename: "{app}\isl.exe"; Flags: nowait; Check: WizardSilent
