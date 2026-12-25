; The Windows installer, built by the release workflow with Inno Setup:
;   iscc /DVersion=0.5.0 /DSource=path\to\folder\with\Skratch.exe installer\skratch.iss
; It installs for the current user only (no admin prompt), into %LOCALAPPDATA%\Programs\Skratch,
; so the self-updater can still swap Skratch.exe in place. It offers to download mpv, yt-dlp and
; ffmpeg (ticked by default) through `Skratch.exe --install-tools`. The library, settings and the mpv,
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
; both ticked by default: without mpv Skratch cannot play anything. They download from the
; official releases, check the checksums and skip what is already installed.
Name: "mpv"; Description: "Download mpv, which plays your music (about 35 MB, needed)"; GroupDescription: "Players and tools Skratch uses:"
Name: "downloads"; Description: "Download yt-dlp and ffmpeg, for song links and videos (about 120 MB)"; GroupDescription: "Players and tools Skratch uses:"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#Source}\Skratch.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Skratch"; Filename: "{app}\Skratch.exe"
Name: "{autodesktop}\Skratch"; Filename: "{app}\Skratch.exe"; Tasks: desktopicon

[Registry]
; "Open with" lists Skratch for songs; nothing here makes it anyone's default player
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Skratch"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\shell\open\command"; ValueType: string; ValueData: """{app}\Skratch.exe"" ""%1"""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".mp3"; ValueData: ""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".flac"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".wav"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".ogg"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".opus"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".m4a"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".mp4"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".m4v"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".mov"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".mkv"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".webm"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".aac"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".aiff"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".aif"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".wma"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".ape"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\Applications\Skratch.exe\SupportedTypes"; ValueType: string; ValueName: ".wv"; ValueData: ""

[Run]
Filename: "{app}\Skratch.exe"; Parameters: "--install-tools mpv"; StatusMsg: "Downloading mpv..."; Tasks: mpv; Flags: waituntilterminated
Filename: "{app}\Skratch.exe"; Parameters: "--install-tools downloads"; StatusMsg: "Downloading yt-dlp and ffmpeg..."; Tasks: downloads; Flags: waituntilterminated
Filename: "{app}\Skratch.exe"; Description: "{cm:LaunchProgram,Skratch}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; what the self-updater leaves beside the exe
Type: files; Name: "{app}\Skratch.exe.old"
Type: files; Name: "{app}\Skratch.exe.new"
Type: files; Name: "{app}\.skratch-update.part"

[Code]
// mpv is what plays the music, so leaving it out takes a second "yes"
function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (CurPageID = wpSelectTasks) and not WizardIsTaskSelected('mpv') then
    Result := MsgBox('Skratch cannot play anything without mpv. Only skip this if mpv is already ' +
      'installed. Continue without downloading it?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
end;
