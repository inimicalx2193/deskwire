; Makes Deskwire-Setup.exe with Inno Setup 6:
;   iscc /DVersion=0.1.0 /DExe=C:\path\to\deskwire-app.exe installer\deskwire.iss
; Installs for the current user only, so no administrator is needed.

#ifndef Version
  #error Pass the version with /DVersion=
#endif
#ifndef Exe
  #error Pass the built program with /DExe=
#endif

[Setup]
AppId={{6B0E5B7C-6B5E-4C39-9D0B-3C1D5C2F7A41}
AppName=Deskwire
AppVersion={#Version}
AppVerName=Deskwire {#Version}
AppPublisher=Deskwire
DefaultDirName={autopf}\Deskwire
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.18362
DisableProgramGroupPage=yes
DisableDirPage=yes
SetupIconFile=..\icon\deskwire.ico
UninstallDisplayIcon={app}\Deskwire.exe
UninstallDisplayName=Deskwire
WizardStyle=modern
OutputDir=..\dist
OutputBaseFilename=Deskwire-Setup
; Closing the window only hides Deskwire, so it is asked to quit below.
CloseApplications=no

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "Deskwire.exe"; Flags: ignoreversion
Source: "..\THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Deskwire"; Filename: "{app}\Deskwire.exe"

[Run]
Filename: "{app}\Deskwire.exe"; Description: "Open Deskwire"; Flags: postinstall nowait skipifsilent

[UninstallRun]
Filename: "{app}\Deskwire.exe"; Parameters: "--quit"; RunOnceId: "Quit"

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

{ The app adds the service when the user turns it on. Changing it needs an
  administrator, so Windows asks. }
procedure ChangeService(Option: String);
var
  Code: Integer;
begin
  if RegKeyExists(HKLM64, 'SYSTEM\CurrentControlSet\Services\Deskwire') then
    ShellExec('runas', ExpandConstant('{app}\Deskwire.exe'), Option, '', SW_SHOWNORMAL, ewWaitUntilTerminated, Code);
end;

procedure CurStepChanged(Step: TSetupStep);
begin
  if Step = ssPostInstall then
    ChangeService('--service-on');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  if FileExists(ExpandConstant('{app}\Deskwire.exe')) then
    Exec(ExpandConstant('{app}\Deskwire.exe'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;

{ The app adds this itself when "Start when I sign in" is ticked. }
procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Value: String;
begin
  if Step = usUninstall then
    ChangeService('--service-off');
  if (Step = usUninstall) and RegQueryStringValue(HKCU, RunKey, 'Deskwire', Value) then
    if Pos(Lowercase(ExpandConstant('{app}\')), Lowercase(Value)) > 0 then
      RegDeleteValue(HKCU, RunKey, 'Deskwire');
end;
