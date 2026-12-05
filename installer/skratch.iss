; The Windows installer, built by the release workflow with Inno Setup:
;   iscc /DVersion=0.3.0 /DSource=path\to\folder\with\Skratch.exe installer\skratch.iss
; It installs for the current user only (no admin prompt), into %LOCALAPPDATA%\Programs\Skratch,
; so the self-updater can still swap Skratch.exe in place. The library, settings and the mpv,
; yt-dlp and ffmpeg Skratch downloads live in %APPDATA%\skratch and survive an uninstall.

#ifndef Version
  #error Pass the version: iscc /DVersion=x.y.z
#endif
#ifndef Source
  #define Source "..\target\release"
#endif

[Setup]
; never change the AppId: it is how a new installer finds the old install to upgrade
AppId={{55BF59EA-26CF-49FD-9E85-DF392B70C76D}
AppName=Skratch
AppVersion={#Version}
AppVerName=Skratch {#Version}
AppPublisher=Skuffed
AppPublisherURL=https://github.com/iSkuffed/Skratch
AppSupportURL=https://github.com/iSkuffed/Skratch/issues
DefaultDirName={autopf}\Skratch
DefaultGroupName=Skratch
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
LicenseFile=..\LICENSE
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\Skratch.exe
UninstallDisplayName=Skratch
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
; a running Skratch is asked to close before its files are replaced
CloseApplications=yes
OutputDir=..
OutputBaseFilename=Skratch-{#Version}-windows-x86_64-setup

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#Source}\Skratch.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Skratch"; Filename: "{app}\Skratch.exe"
Name: "{autodesktop}\Skratch"; Filename: "{app}\Skratch.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\Skratch.exe"; Description: "{cm:LaunchProgram,Skratch}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; what the self-updater leaves beside the exe
Type: files; Name: "{app}\Skratch.exe.old"
Type: files; Name: "{app}\Skratch.exe.new"
Type: files; Name: "{app}\.skratch-update.part"
