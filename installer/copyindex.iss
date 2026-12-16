; Inno Setup 6. Build: iscc /DMyVersion=X.Y.Z installer\copyindex.iss  (after cargo build --release)
#ifndef MyVersion
  #define MyVersion "0.3.0"
#endif
#define AppGuid "8E1B5C2A-4F3D-4C7B-9A61-2D7F0C3E9B14"
#define UninstKey "Software\Microsoft\Windows\CurrentVersion\Uninstall\{" + AppGuid + "}_is1"

[Setup]
AppId={{{#AppGuid}}
AppName=CopyIndex
AppVersion={#MyVersion}
AppVerName=CopyIndex {#MyVersion}
AppPublisher=CopyIndex
AppPublisherURL=https://github.com/OppaiHacker/CopyIndex
; per-user install: no UAC prompt, so the in-app updater can run silently
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\CopyIndex
DisableProgramGroupPage=yes
OutputDir=..\dist
OutputBaseFilename=CopyIndex-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\copyindex-gui.exe
SetupIconFile=..\assets\icon.ico
CloseApplications=yes
ChangesEnvironment=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked
Name: addpath; Description: "Add copyindex to PATH (command line)"

[Files]
Source: "..\target\release\copyindex-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\copyindex.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\CopyIndex"; Filename: "{app}\copyindex-gui.exe"
Name: "{autodesktop}\CopyIndex"; Filename: "{app}\copyindex-gui.exe"; Tasks: desktopicon
Name: "{usersendto}\CopyIndex"; Filename: "{app}\copyindex-gui.exe"

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addpath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
; also runs in /SILENT mode, so an in-app update relaunches the app
Filename: "{app}\copyindex-gui.exe"; Description: "{cm:LaunchProgram,CopyIndex}"; Flags: postinstall nowait

[Code]
var
  Mode: TInputOptionWizardPage;
  Prev: string;
  Quit: Boolean;

function NeedsAddPath(Dir: string): Boolean;
var P: string;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', P) then
    Result := True
  else
    Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(P) + ';') = 0;
end;

// Already installed: offer update / repair / uninstall (maintenance mode).
procedure InitializeWizard;
begin
  if RegQueryStringValue(HKCU, '{#UninstKey}', 'DisplayVersion', Prev) then
  begin
    Mode := CreateInputOptionPage(wpWelcome, 'CopyIndex is already installed',
      'Installed version: ' + Prev + '. This installer: {#MyVersion}.', 'What do you want to do?', True, False);
    Mode.Add('Update to version {#MyVersion}');
    Mode.Add('Repair (reinstall all program files)');
    Mode.Add('Uninstall CopyIndex');
    Mode.SelectedValueIndex := 0;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var Un: string; Code: Integer;
begin
  Result := True;
  if (Mode <> nil) and (CurPageID = Mode.ID) and (Mode.SelectedValueIndex = 2) then
  begin
    if RegQueryStringValue(HKCU, '{#UninstKey}', 'UninstallString', Un) then
      Exec(RemoveQuotes(Un), '', '', SW_SHOW, ewNoWait, Code);
    Quit := True;
    WizardForm.Close;
    Result := False;
  end;
end;

procedure CancelButtonClick(CurPageID: Integer; var Cancel, Confirm: Boolean);
begin
  Confirm := not Quit;
end;
