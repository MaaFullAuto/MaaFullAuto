# Execute only InitializeSetup in an isolated probe; never installs files or changes the registry.
[CmdletBinding()]
param([string]$SourceRoot, [string]$Compiler = 'ISCC.exe')
$ErrorActionPreference = 'Stop'
if (!$SourceRoot) { $SourceRoot = Split-Path -Parent $PSScriptRoot }
$root = Join-Path $env:TEMP ('maa-dotnet-probe-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $root | Out-Null
try {
    $installer = [IO.File]::ReadAllText((Join-Path $SourceRoot 'packaging\windows\installer.iss'))
    $functions = [regex]::Match($installer, '(?s)function NextVersionPart.*?(?=function VcReadyInView)').Value
    $ownership = [regex]::Match($installer, '(?s)function OwnsLogonEntry.*?(?=function InitializeUninstall)').Value
    if (!$functions -or !$ownership) { throw 'Installer runtime detection or login-entry functions missing' }
    $version = (Get-Content (Join-Path $SourceRoot 'packaging\windows\dependencies.lock.json') -Raw | ConvertFrom-Json).dotnet.version
    $resultPath = (Join-Path $root 'result.txt').Replace("'", "''")
    $probe = @"
#define DotnetVersion "$version"
[Setup]
AppName=MAA runtime detection probe
AppVersion=1.0
DefaultDirName={tmp}\maa-unused-probe
PrivilegesRequired=lowest
Uninstallable=no
CreateAppDir=no
OutputDir=$root
OutputBaseFilename=probe
[Code]
$functions
$ownership
function InitializeSetup: Boolean;
begin
  if not OwnsLogonEntry('"C:\Planner\planner-daemon.exe" start --config "C:\data\config.toml" --state-dir "C:\data\state"', 'c:\planner\planner-daemon.exe')
    or OwnsLogonEntry('"C:\Other\planner-daemon.exe" start --config "C:\data\config.toml"', 'C:\Planner\planner-daemon.exe') then begin
    SaveStringToFile('$resultPath', 'unexpected login-entry ownership', False);
    Result := False;
    Exit;
  end;
  if DotnetReady then SaveStringToFile('$resultPath', 'ready', False)
  else SaveStringToFile('$resultPath', 'unavailable', False);
  Result := False;
end;
"@
    $source = Join-Path $root 'probe.iss'
    [IO.File]::WriteAllText($source, $probe, (New-Object Text.UTF8Encoding($true)))
    & $Compiler $source | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Runtime detection probe compilation failed' }
    $process = Start-Process (Join-Path $root 'probe.exe') -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART' -PassThru
    if (!$process.WaitForExit(15000)) { $process.Kill(); throw 'Runtime detection probe timed out' }
    # The probe intentionally cancels setup in InitializeSetup after recording the result.
    $actual = [IO.File]::ReadAllText((Join-Path $root 'result.txt'))
    $installed = @()
    foreach ($view in @([Microsoft.Win32.RegistryView]::Registry32,[Microsoft.Win32.RegistryView]::Registry64)) {
        $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine,$view)
        try {
            $key = $base.OpenSubKey('SOFTWARE\dotnet\Setup\InstalledVersions\x64\sharedfx\Microsoft.NETCore.App')
            if ($key) { try { $installed += $key.GetValueNames() } finally { $key.Dispose() } }
        } finally { $base.Dispose() }
    }
    $expected = if (@($installed | Where-Object { $_ -match '^8\.0\.\d+$' -and [version]$_ -ge [version]$version }).Count) { 'ready' } else { 'unavailable' }
    if ($actual -ne $expected) { throw "Installer reported $actual; registry inventory expects $expected ($($installed -join ', '))" }
    Write-Output "PASS: login-entry ownership and actual Inno detection=$actual, installed=$($installed -join ', '); no installation performed."
} finally { Remove-Item -LiteralPath $root -Recurse -Force }
