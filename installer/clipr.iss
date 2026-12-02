; Installer für Clipr (Inno Setup 6). Installiert pro Benutzer, ohne Adminrechte.
;
; Bauen:
;   cargo build --release
;   iscc /DAppVersion=0.1.0 /DFfmpegDir=<Ordner mit ffmpeg.exe und ffprobe.exe> /DFfmpegLicense=<FFmpeg-Lizenzdatei> installer\clipr.iss
; Ergebnis: dist\clipr-setup.exe. Ein neuer Installer über eine bestehende Installation ist ein Update.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef FfmpegDir
  #error FfmpegDir fehlt: /DFfmpegDir=<Ordner mit ffmpeg.exe und ffprobe.exe>
#endif
#ifndef FfmpegLicense
  #error FfmpegLicense fehlt: /DFfmpegLicense=<Pfad zur FFmpeg-Lizenzdatei>
#endif

[Setup]
; Die AppId nie ändern: an ihr erkennt Windows Updates und die Deinstallation.
AppId={{1FF14BA6-6579-4244-9DAB-074A9A3CC9F7}
AppName=Clipr
AppVersion={#AppVersion}
AppVerName=Clipr {#AppVersion}
AppPublisher=jonez-x
AppPublisherURL=https://github.com/jonez-x/clipr
AppSupportURL=https://github.com/jonez-x/clipr/issues
AppUpdatesURL=https://github.com/jonez-x/clipr/releases
DefaultDirName={localappdata}\Programs\Clipr
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
MinVersion=10.0.19041
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=clipr-setup
SetupIconFile=..\assets\logo\clipr.ico
UninstallDisplayIcon={app}\clipr.exe
UninstallDisplayName=Clipr
; Gleicher Produktname und gleiche Version in jedem signierten Build
VersionInfoProductName=Clipr
VersionInfoDescription=Clipr Setup
VersionInfoVersion={#AppVersion}
VersionInfoProductVersion={#AppVersion}
VersionInfoCompany=jonez-x
VersionInfoCopyright=GPL-3.0
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; Clipr wird unten selbst beendet; der Restart Manager würde es nur in den Tray schicken.
CloseApplications=no

[Languages]
; Datenschutzhinweis vor der Installation (verlangt von der SignPath Foundation, siehe docs/CODE_SIGNING.md)
Name: "de"; MessagesFile: "compiler:Languages\German.isl"; InfoBeforeFile: "privacy-de.txt"
Name: "en"; MessagesFile: "compiler:Default.isl"; InfoBeforeFile: "privacy-en.txt"

[CustomMessages]
de.Autostart=Mit Windows starten (still im Tray, nimmt jedes Spiel auf)
en.Autostart=Start with Windows (quietly in the tray, records every game)

[Tasks]
Name: "autostart"; Description: "{cm:Autostart}"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "..\target\release\clipr.exe"; DestDir: "{app}"; Flags: ignoreversion
; Clipr sucht FFmpeg zuerst neben clipr.exe, eine eigene FFmpeg-Installation ist nicht nötig.
Source: "{#FfmpegDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FfmpegDir}\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"
Source: "{#FfmpegLicense}"; DestDir: "{app}\licenses"; DestName: "FFmpeg-LICENSE.txt"
; Woher der FFmpeg-Quellcode stammt (LGPL), geschrieben von scripts/build-ffmpeg.sh
Source: "{#FfmpegDir}\FFMPEG-SOURCE.txt"; DestDir: "{app}\licenses"; DestName: "FFmpeg-SOURCE.txt"; Flags: skipifsourcedoesntexist
Source: "..\ui\fonts\OFL.txt"; DestDir: "{app}\licenses"; DestName: "IBM-Plex-OFL.txt"
Source: "..\ui\icons\LICENSE"; DestDir: "{app}\licenses"; DestName: "Lucide-LICENSE.txt"

[Icons]
Name: "{userprograms}\Clipr"; Filename: "{app}\clipr.exe"; Comment: "Auto-Clip-Recorder für League of Legends"
Name: "{userdesktop}\Clipr"; Filename: "{app}\clipr.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Clipr"; ValueData: """{app}\clipr.exe"" --tray"; Flags: uninsdeletevalue; Tasks: autostart
; Autostart beim Update abgewählt: alten Eintrag entfernen
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Clipr"; Flags: deletevalue; Tasks: not autostart

[Run]
Filename: "{app}\clipr.exe"; Description: "{cm:LaunchProgram,Clipr}"; Flags: nowait postinstall skipifsilent
; Update aus der App heraus (/SILENT /LAUNCH=1): Clipr danach wieder starten
Filename: "{app}\clipr.exe"; Flags: nowait; Check: LaunchAfterUpdate

[Code]
// Ein laufendes Clipr hält clipr.exe und FFmpeg offen. Hart beenden: die Dateien müssen frei sein,
// und der Job von Clipr nimmt FFmpeg mit. Deine Clips in Videos\Clipr bleiben unberührt.
procedure StopClipr();
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM clipr.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(500);
end;

function LaunchAfterUpdate(): Boolean;
begin
  Result := WizardSilent() and (ExpandConstant('{param:LAUNCH|0}') = '1');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopClipr();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopClipr();
  Result := True;
end;
