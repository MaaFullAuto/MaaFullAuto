#ifndef PayloadDir
 #error PayloadDir must identify the verified build payload
#endif
#ifndef PrerequisiteDir
 #error PrerequisiteDir must identify the pinned redistributables
#endif
#ifndef AppVersion
 #error AppVersion is required
#endif
#ifndef DotnetVersion
 #error DotnetVersion is required
#endif
#ifndef DotnetFile
 #error DotnetFile is required
#endif
#ifndef VcVersion
 #error VcVersion is required
#endif
#ifndef DotnetSha256
 #error DotnetSha256 is required
#endif
#ifndef VcSha256
 #error VcSha256 is required
#endif
[Setup]
AppId={{2E477AED-BD3A-4A0D-B3F6-5BBA795F9932}
AppName=MAA Full Auto
AppComments=Installs the native daemon and its command-line tools
AppVersion={#AppVersion}
AppPublisher=MaaFullAuto
DefaultDirName={autopf}\MAA Full Auto
DefaultGroupName=MAA Full Auto
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline
OutputBaseFilename=maa-fullauto-{#AppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=no
RestartApplications=no
UninstallDisplayIcon={app}\planner-daemon.exe
SetupLogging=yes
DisableProgramGroupPage=yes
UsePreviousAppDir=yes
UsePreviousLanguage=yes
[Files]
Source: "{#PayloadDir}\*.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\*.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\example.toml"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#PayloadDir}\docs\*"; DestDir: "{app}\docs"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#PayloadDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#PayloadDir}\tools\*"; DestDir: "{app}\tools"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#PayloadDir}\examples\profiles\*.toml"; DestDir: "{app}\examples\profiles"; Flags: ignoreversion uninsneveruninstall
Source: "{#PayloadDir}\examples\auth\*"; DestDir: "{app}\examples\auth"; Flags: onlyifdoesntexist uninsneveruninstall
Source: "{#PrerequisiteDir}\{#DotnetFile}"; Flags: dontcopy
Source: "{#PrerequisiteDir}\VC_redist.x64.exe"; Flags: dontcopy
[Icons]
Name: "{group}\Uninstall MAA Full Auto"; Filename: "{uninstallexe}"
Name: "{group}\Installation guide"; Filename: "{app}\docs\install.md"
[Code]
var DependencyRestart: Boolean;

function NextVersionPart(var Value: String): Integer;
var Separator: Integer; Part: String;
begin
  Separator := Pos('.', Value);
  if Separator = 0 then begin Part := Value; Value := ''; end
  else begin Part := Copy(Value, 1, Separator-1); Delete(Value, 1, Separator); end;
  Result := StrToIntDef(Part, 0);
end;

function VersionAtLeast(const Current, Minimum: String): Boolean;
var A, B: String; I, Left, Right: Integer;
begin
  A := Current; B := Minimum;
  Result := False;
  for I := 0 to 3 do begin
    Left := NextVersionPart(A); Right := NextVersionPart(B);
    if Left > Right then begin Result := True; Exit; end;
    if Left < Right then Exit;
  end;
  Result := True;
end;

function DotnetReadyInView(Root: Integer): Boolean;
var Names: TArrayOfString; I: Integer;
begin
  Result := False;
  if RegGetValueNames(Root, 'SOFTWARE\dotnet\Setup\InstalledVersions\x64\sharedfx\Microsoft.NETCore.App', Names) then
    for I := 0 to GetArrayLength(Names)-1 do
      if (Pos('8.0.', Names[I]) = 1) and VersionAtLeast(Names[I], '{#DotnetVersion}') then begin Result := True; Exit; end;
end;

function DotnetReady: Boolean;
begin
  { Microsoft registers x64 runtimes under the x64 node in the 32-bit registry view. }
  Result := DotnetReadyInView(HKLM32) or DotnetReadyInView(HKLM64);
end;

function VcReadyInView(Root: Integer): Boolean;
var Version: String; Installed: Cardinal;
begin
  Result := RegQueryDWordValue(Root, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64', 'Installed', Installed) and (Installed = 1);
  if Result then begin
    Result := RegQueryStringValue(Root, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64', 'Version', Version);
    if (Length(Version) > 0) and (Version[1] = 'v') then Delete(Version, 1, 1);
    Result := Result and VersionAtLeast(Version, '{#VcVersion}');
  end;
end;
function VcReady: Boolean;
begin
  Result := VcReadyInView(HKLM64) or VcReadyInView(HKLM32);
end;

function InstallDependency(const FileName, LabelText, ExpectedHash: String): String;
var Code: Integer; Parameters: String;
begin
  Result := '';
  ExtractTemporaryFile(FileName);
  if CompareText(GetSHA256OfFile(ExpandConstant('{tmp}\') + FileName), ExpectedHash) <> 0 then begin
    Result := LabelText + ' integrity verification failed.'; Exit;
  end;
  Parameters := '/install /quiet /norestart /log "' + ExpandConstant('{tmp}\') + FileName + '.log"';
  WizardForm.StatusLabel.Caption := 'Installing ' + LabelText + '...';
  if not Exec(ExpandConstant('{tmp}\') + FileName, Parameters, '', SW_HIDE, ewWaitUntilTerminated, Code) then begin
    Result := 'Could not start ' + LabelText + '. See the setup log.'; Exit;
  end;
  if Code = 3010 then DependencyRestart := True
  else if (Code <> 0) and (Code <> 1638) then Result := LabelText + ' installation failed (exit ' + IntToStr(Code) + '). See the setup log.';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not IsAdminInstallMode then Exit;
  if not VcReady then begin
    Result := InstallDependency('VC_redist.x64.exe', 'Microsoft Visual C++ x64 runtime', '{#VcSha256}');
    if (Result = '') and not VcReady then Result := 'Microsoft Visual C++ x64 runtime is still unavailable.';
    if Result <> '' then begin NeedsRestart := DependencyRestart; Exit; end;
  end;
  if not DotnetReady then begin
    Result := InstallDependency('{#DotnetFile}', 'Microsoft .NET 8 x64 runtime', '{#DotnetSha256}');
    if (Result = '') and not DotnetReady then Result := 'Microsoft .NET 8 x64 runtime is still unavailable.';
  end;
  if Result <> '' then NeedsRestart := DependencyRestart;
end;

function NeedRestart: Boolean;
begin
  Result := DependencyRestart;
end;

function OwnsLogonEntry(const Command, Executable: String): Boolean;
var Prefix: String;
begin
  Prefix := '"' + Executable + '" start --config ';
  Result := CompareText(Copy(Command, 1, Length(Prefix)), Prefix) = 0;
end;

function InitializeUninstall: Boolean;
var Command: String;
begin
  Result := True;
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'MAA Full Auto', Command)
    and OwnsLogonEntry(Command, ExpandConstant('{app}\planner-daemon.exe')) then begin
    Result := RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'MAA Full Auto');
    if not Result then
      MsgBox('Uninstall could not clear the current user login entry.', mbError, MB_OK);
  end;
end;
