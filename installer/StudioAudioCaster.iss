#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

#define MyAppName "Studio Audio Caster"
#define MyAppPublisher "DJansen"
#define MyAppId "{{5C33A95D-E91D-4ECF-A5E7-84F58CF0D67A}"

[Setup]
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL=https://github.com/djansen1987/StudioAudioCaster
AppSupportURL=https://github.com/djansen1987/StudioAudioCaster/issues
AppUpdatesURL=https://github.com/djansen1987/StudioAudioCaster/releases
DefaultDirName={commoncf64}\VST3
DisableDirPage=yes
UsePreviousAppDir=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
OutputDir=..\target\installer
OutputBaseFilename=StudioAudioCaster-Setup-{#MyAppVersion}-x64
Compression=lzma2/max
SolidCompression=yes
LicenseFile=..\LICENSE
InfoBeforeFile=InstallNotice.txt
CloseApplications=yes
RestartApplications=no
SetupLogging=yes
WizardStyle=modern dark includetitlebar hidebevels
WizardBackColor=$1E221C
WizardImageFile=branding\studio-audio-caster-wizard.bmp
WizardImageBackColor=$1E221C
WizardSmallImageFile=branding\studio-audio-caster-small.bmp
WizardSmallImageBackColor=$1E221C
VersionInfoVersion={#MyAppVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Windows VST3 installer
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "firewall"; Description: "Allow the Studio Audio Caster web player through Windows Firewall on Private networks"; GroupDescription: "Windows Firewall:"; Flags: unchecked

[InstallDelete]
Type: filesandordirs; Name: "{commoncf64}\VST3\studio_audio_caster.vst3"

[Files]
Source: "..\target\bundled\studio_audio_caster.vst3\*"; DestDir: "{commoncf64}\VST3\studio_audio_caster.vst3"; Flags: ignoreversion recursesubdirs createallsubdirs

[Code]
const
  FirewallRuleName = 'StudioAudioCaster Web Player (Inno Setup)';
  InstallerFieldColor = $2A2F27;
  InstallerTextColor = $EAEEE8;

var
  FirewallPortPage: TInputQueryWizardPage;
  FirewallPort: Integer;

function CreateRoundRectRgn(
  Left, Top, Right, Bottom, WidthEllipse, HeightEllipse: Integer
): LongWord;
  external 'CreateRoundRectRgn@gdi32.dll stdcall';

function SetWindowRgn(
  WindowHandle, RegionHandle: LongWord;
  Redraw: LongBool
): LongInt;
  external 'SetWindowRgn@user32.dll stdcall';

procedure DeleteFirewallRule;
var
  ExitCode: Integer;
begin
  Exec(
    ExpandConstant('{sys}\netsh.exe'),
    'advfirewall firewall delete rule name="' + FirewallRuleName + '"',
    '',
    SW_HIDE,
    ewWaitUntilTerminated,
    ExitCode
  );
end;

procedure AddFirewallRule;
var
  ExitCode: Integer;
  Parameters: String;
begin
  DeleteFirewallRule;
  Parameters :=
    'advfirewall firewall add rule name="' + FirewallRuleName +
    '" dir=in action=allow protocol=TCP localport=' + IntToStr(FirewallPort) +
    ' profile=private';
  if not Exec(
    ExpandConstant('{sys}\netsh.exe'),
    Parameters,
    '',
    SW_HIDE,
    ewWaitUntilTerminated,
    ExitCode
  ) or (ExitCode <> 0) then
    MsgBox(
      'Studio Audio Caster was installed, but the Private-network firewall rule could not be added. ' +
      'The web player remains unavailable until the configured TCP port is allowed manually.',
      mbInformation,
      MB_OK
    );
end;

procedure InitializeWizard;
begin
    FirewallPort := 8890;
    FirewallPortPage := CreateInputQueryPage(
      wpSelectTasks,
      'Web player firewall port',
      'Enter the TCP port configured for the Studio Audio Caster web server.',
      'The installer creates the rule only on the Windows Private network profile.'
    );
    FirewallPortPage.Add('TCP port:', False);
    FirewallPortPage.Values[0] := '8890';
    FirewallPortPage.Edits[0].StyleElements :=
      FirewallPortPage.Edits[0].StyleElements - [seClient, seFont];
    FirewallPortPage.Edits[0].BorderStyle := bsNone;
    FirewallPortPage.Edits[0].Color := InstallerFieldColor;
    FirewallPortPage.Edits[0].Font.Color := InstallerTextColor;
    FirewallPortPage.Edits[0].Height := ScaleY(25);
    SetWindowRgn(
      FirewallPortPage.Edits[0].Handle,
      CreateRoundRectRgn(
        0,
        0,
        FirewallPortPage.Edits[0].Width,
        FirewallPortPage.Edits[0].Height,
        ScaleX(6),
        ScaleY(6)
      ),
      True
    );
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
    Result :=
      (PageID = FirewallPortPage.ID) and
      (not WizardIsTaskSelected('firewall'));
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
    Result := True;
    if CurPageID = FirewallPortPage.ID then
    begin
      FirewallPort := StrToIntDef(FirewallPortPage.Values[0], 0);
      if (FirewallPort < 1) or (FirewallPort > 65535) then
      begin
        MsgBox('Enter a valid TCP port between 1 and 65535.', mbError, MB_OK);
        Result := False;
      end;
    end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('firewall') then
    AddFirewallRule;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    DeleteFirewallRule;
end;
