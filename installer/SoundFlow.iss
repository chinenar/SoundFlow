; SoundFlow per-user Windows installer.
#define AppVersion "0.1.6"
[Setup]
AppId={{27E7BD6A-FFB6-4E28-8724-BA4D20D5D789}
AppName=SoundFlow
AppVersion={#AppVersion}
AppPublisher=SoundFlow
AppPublisherURL=https://github.com/chinenar/SoundFlow
AppSupportURL=https://github.com/chinenar/SoundFlow/issues
AppUpdatesURL=https://github.com/chinenar/SoundFlow/releases
DefaultDirName={localappdata}\Programs\SoundFlow
DefaultGroupName=SoundFlow
DisableDirPage=no
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
WizardStyle=modern
LicenseFile=..\LICENSE
SetupIconFile=..\assets\sidetone.ico
UninstallDisplayIcon={app}\SoundFlow.exe
UninstallDisplayName=SoundFlow
AppMutex=Local\SoundFlow.AudioMonitor
CloseApplications=yes
RestartApplications=no
OutputDir=..\dist
OutputBaseFilename=SoundFlow-Setup-v{#AppVersion}-windows-x64
Compression=lzma2
SolidCompression=yes

[Tasks]
Name: "startup"; Description: "Start SoundFlow when I sign in to Windows"; GroupDescription: "Startup:"
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "..\dist\SoundFlow.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\SoundFlow"; Filename: "{app}\SoundFlow.exe"; Comment: "SoundFlow microphone monitor"; WorkingDir: "{app}"
Name: "{userprograms}\SoundFlow Mixer"; Filename: "{app}\SoundFlow.exe"; Parameters: "--monitor-menu"; Comment: "SoundFlow volume mixer"; WorkingDir: "{app}"
Name: "{userprograms}\SoundFlow Settings"; Filename: "{app}\SoundFlow.exe"; Parameters: "--settings"; Comment: "SoundFlow settings"; WorkingDir: "{app}"
Name: "{userdesktop}\SoundFlow"; Filename: "{app}\SoundFlow.exe"; Tasks: desktopicon; WorkingDir: "{app}"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "SoundFlow"; ValueData: """{app}\SoundFlow.exe"" --tray"; Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\SoundFlow.exe"; Parameters: "--tray"; Description: "Launch SoundFlow"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallDelete]
Type: files; Name: "{userdesktop}\SoundFlow.lnk"

[Code]
function PostMessage(hWnd: HWND; Msg: LongWord; wParam, lParam: Longint): BOOL;
  external 'PostMessageW@user32.dll stdcall';

procedure RequestQuit;
var
  H: HWND;
  I: Integer;
begin
  H := FindWindowByClassName('SoundFlow.Popup');
  if H <> 0 then begin
    PostMessage(H, $8019, 0, 0);
    for I := 1 to 20 do begin
      if FindWindowByClassName('SoundFlow.Popup') = 0 then break;
      Sleep(100);
    end;
  end;
end;

function InitializeSetup(): Boolean;
begin
  RequestQuit;
  Result := True;
end;

function InitializeUninstall(): Boolean;
begin
  RequestQuit;
  Result := True;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    if not WizardIsTaskSelected('startup') then
      RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'SoundFlow');
    if not WizardIsTaskSelected('desktopicon') then
      DeleteFile(ExpandConstant('{userdesktop}\SoundFlow.lnk'));
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then begin
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'SoundFlow');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'SoundFlow');
  end;
end;
