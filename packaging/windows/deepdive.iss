; Inno Setup script for the Windows installer.
; Compile with:  ISCC /DVersion=0.1.0 /DProgram=..\..\target\release\deepdive.exe deepdive.iss
;
; deepdive is installed for the current user only, without administrator rights:
; the built-in updater replaces deepdive.exe and must be allowed to write there.

#ifndef Version
  #error Pass the version: /DVersion=x.y.z
#endif
#ifndef Program
  #define Program "..\..\target\release\deepdive.exe"
#endif

[Setup]
AppId={{89461A8C-A74C-44FF-919A-49521F5D5D01}
AppName=deepdive
AppVersion={#Version}
AppVerName=deepdive {#Version}
AppPublisher=voidNK
AppPublisherURL=https://github.com/voidNK/deepdive
AppSupportURL=https://github.com/voidNK/deepdive/issues
AppUpdatesURL=https://github.com/voidNK/deepdive/releases
DefaultDirName={autopf}\deepdive
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\..\LICENSE
SetupIconFile=..\icon.ico
UninstallDisplayIcon={app}\deepdive.exe
OutputDir=..\..\dist
OutputBaseFilename=deepdive-v{#Version}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "Create a shortcut on the desktop"; Flags: unchecked

[Files]
Source: "{#Program}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\deepdive"; Filename: "{app}\deepdive.exe"
Name: "{autodesktop}\deepdive"; Filename: "{app}\deepdive.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\deepdive.exe"; Description: "Start deepdive"; Flags: nowait postinstall skipifsilent
