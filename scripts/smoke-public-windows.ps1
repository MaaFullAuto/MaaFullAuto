# Explicit public read/download smoke. Leaves login startup, accounts, and devices untouched.
[CmdletBinding()]
param(
 [Parameter(Mandatory=$true)][string]$SourceArchive,
 [ValidateSet('assets','runtime','loader')][string]$Mode='assets',
 [string]$CacheRoot
)
$ErrorActionPreference='Stop'
$archive=(Resolve-Path -LiteralPath $SourceArchive).ProviderPath
$task=if ($Mode -eq 'assets') {'assets-public'} else {'maintenance'}
$root=Join-Path $env:LOCALAPPDATA "Temp\maa-rust-$task-check"
New-Item -ItemType Directory -Force -Path $root | Out-Null
Set-Location -LiteralPath $root
$env:CARGO_HOME=[Environment]::GetEnvironmentVariable('CARGO_HOME','User')
$env:RUSTUP_HOME=[Environment]::GetEnvironmentVariable('RUSTUP_HOME','User')
if (!$env:CARGO_HOME -or !$env:RUSTUP_HOME) {throw 'Rust user environment is missing'}
$env:PATH="$env:CARGO_HOME\bin;$env:PATH"
$vswhere="${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs=& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) {throw 'Visual Studio x64 build tools are missing'}
Import-Module "$vs\Common7\Tools\Microsoft.VisualStudio.DevShell.dll"
Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64'
$source=Join-Path $root ('source-'+[Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $source | Out-Null
try {
 & tar -xf $archive -C $source
 if ($LASTEXITCODE -ne 0) {throw 'Source extraction failed'}
 Set-Location -LiteralPath $source
 $env:CARGO_TARGET_DIR=Join-Path $root 'target'
 if ($Mode -ne 'assets') {
  & cargo build --locked -p planner-runtime --bin planner-worker
  if ($LASTEXITCODE -ne 0) {throw 'Worker build failed'}
  $env:MAA_WORKER_EXE=Join-Path $env:CARGO_TARGET_DIR 'debug\planner-worker.exe'
  if ($CacheRoot) {$env:MAA_RUNTIME_SMOKE_ROOT=$CacheRoot}
  $test=if ($Mode -eq 'loader') {'official_dll_loader_diagnostic'} else {'official_runtime_preparation_without_emulator'}
  & cargo test --locked -p planner-daemon --test public_runtime_smoke -- $test --ignored --nocapture --test-threads=1
 } else {
  # NativeExporter resolves the tool relative to the running test executable.
  $artifacts=& cargo test --locked -p planner-assets --test public_smoke --no-run --message-format=json-render-diagnostics
  if ($LASTEXITCODE -ne 0) {throw 'Asset smoke test build failed'}
  $testPrograms=@($artifacts | ForEach-Object {$_ | ConvertFrom-Json} | Where-Object {
   $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'public_smoke' -and $_.executable
  })
  if ($testPrograms.Count -ne 1) {throw 'Cannot locate the asset smoke test executable'}
  . (Join-Path $source 'packaging/windows/Get-PinnedTool.ps1')
  $tool=(Get-Content -LiteralPath 'packaging/windows/tools.lock.json' -Raw | ConvertFrom-Json).arknights_studio
  $toolDirectory=Join-Path (Split-Path -Parent $testPrograms[0].executable) $tool.directory
  Get-PinnedTool -Item $tool -CacheDirectory $toolDirectory | Out-Null
  if ($CacheRoot) {$env:MAA_PUBLIC_SMOKE_ROOT=$CacheRoot}
  & cargo test --locked -p planner-assets --test public_smoke -- --ignored --nocapture --test-threads=1
 }
 if ($LASTEXITCODE -ne 0) {throw 'Public smoke failed; inspect retained diagnostics'}
} finally {
 Set-Location -LiteralPath $root
 Remove-Item -LiteralPath $source -Recurse -Force
}
