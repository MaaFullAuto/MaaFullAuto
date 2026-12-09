# Extract a frozen archive onto the local Windows volume and run native MSVC checks.
# From WSL, using a repo-relative temporary directory assigned to this task:
# git ls-files -z | tar --null -T - -cf "$task_dir/source.tar"
# powershell.exe -ExecutionPolicy Bypass -File scripts/test-windows.ps1 -SourceArchive "$task_dir/source.tar"
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$SourceArchive,
    [string]$Task='planning',
    [string[]]$Packages=@(),
    [switch]$SkipClippy
)
$ErrorActionPreference='Stop'
if ($Task -notmatch '^[A-Za-z0-9_-]+$') { throw 'Task must be a safe directory name' }
$archive=(Resolve-Path -LiteralPath $SourceArchive).ProviderPath
$root=Join-Path $env:LOCALAPPDATA "Temp\maa-rust-$Task-check"
New-Item -ItemType Directory -Force -Path $root | Out-Null
Set-Location -LiteralPath $root
$env:CARGO_HOME=[Environment]::GetEnvironmentVariable('CARGO_HOME','User')
$env:RUSTUP_HOME=[Environment]::GetEnvironmentVariable('RUSTUP_HOME','User')
if (!$env:CARGO_HOME -or !$env:RUSTUP_HOME) { throw 'User CARGO_HOME and RUSTUP_HOME must be configured' }
$env:PATH="$env:CARGO_HOME\bin;$env:PATH"
$vswhere="${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs=& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw 'Visual Studio x64 build tools were not found' }
Import-Module "$vs\Common7\Tools\Microsoft.VisualStudio.DevShell.dll"
Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64'
$source=Join-Path $root ('source-'+[Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $source | Out-Null
$previousTestMutexScope=$env:MAA_PLANNER_TEST_MUTEX_SCOPE
try {
    & tar -xf $archive -C $source
    if ($LASTEXITCODE -ne 0) { throw 'Source archive extraction failed' }
    Set-Location -LiteralPath $source
    $env:CARGO_TARGET_DIR=Join-Path $root 'target'
    $argsList=@()
    if ($Packages.Count -eq 0) { $argsList += '--workspace' }
    foreach ($package in $Packages) { $argsList += @('-p',$package) }
    $testArgs=@()
    if ($Packages.Count -eq 0 -or $Packages -contains 'planner-daemon') {
        $env:MAA_PLANNER_TEST_MUTEX_SCOPE=[Guid]::NewGuid().ToString('N')
        $testArgs=@('--features','planner-daemon/isolated-test-locks')
    }
    & cargo test --locked @argsList @testArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed ($LASTEXITCODE)" }
    if (!$SkipClippy) {
        & cargo clippy --locked @argsList --all-targets -- -D warnings
        if ($LASTEXITCODE -ne 0) { throw "cargo clippy failed ($LASTEXITCODE)" }
    }
} finally {
    $env:MAA_PLANNER_TEST_MUTEX_SCOPE=$previousTestMutexScope
    Set-Location -LiteralPath $root
    Remove-Item -LiteralPath $source -Recurse -Force
}
