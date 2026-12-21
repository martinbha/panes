; Build with scripts/package-windows.ps1 -Installer.
[Setup]
AppId=io.github.martinbha.panes
AppName=Panes
AppVersion={#AppVersion}
AppPublisher=Panes
AppPublisherURL=https://github.com/martinbha/panes
DefaultDirName={userpf}\Panes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
MinVersion=10.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern dynamic
SetupIconFile=Panes.ico
WizardSmallImageFile={#Stage}\Panes.png
UninstallDisplayIcon={app}\panes.exe
OutputBaseFilename=Panes-v{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Stage}\MicrosoftEdgeWebview2Setup.exe"; Flags: dontcopy
Source: "{#Stage}\panes.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Panes"; Filename: "{app}\panes.exe"
Name: "{userdesktop}\Panes"; Filename: "{app}\panes.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\panes.exe"; Description: "Launch Panes"; Flags: nowait postinstall skipifsilent

[Code]
const
  RuntimeKey = 'Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

function HasRuntime(Root: Integer): Boolean;
var
  Version: String;
begin
  Result := RegQueryStringValue(Root, RuntimeKey, 'pv', Version) and
    (Version <> '') and (Version <> '0.0.0.0');
end;

function WebViewInstalled: Boolean;
begin
  Result := HasRuntime(HKLM32) or HasRuntime(HKCU);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ExitCode: Integer;
begin
  Result := '';
  if WebViewInstalled then Exit;

  ExtractTemporaryFile('MicrosoftEdgeWebview2Setup.exe');
  if not Exec(ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe'),
      '/silent /install', '', SW_HIDE, ewWaitUntilTerminated, ExitCode) or
      (ExitCode <> 0) or not WebViewInstalled then
    Result := 'Panes Settings needs Microsoft Edge WebView2. Connect to the internet or install the Evergreen Runtime, then retry.';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Command: String;
begin
  { Preserve settings and any login entry belonging to another copy of Panes. }
  if (CurUninstallStep = usPostUninstall) and
      RegQueryStringValue(HKCU, RunKey, 'Panes', Command) and
      (CompareText(Trim(Command), ExpandConstant('"{app}\panes.exe"')) = 0) then
    RegDeleteValue(HKCU, RunKey, 'Panes');
end;
