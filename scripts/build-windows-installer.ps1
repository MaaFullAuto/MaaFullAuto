# Native Windows release packaging only. Never runs Setup, changes login startup or launches emulators.
[CmdletBinding()]
param(
 [Parameter(Mandatory=$true)][string]$SourceArchive,
 [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+(?:\.[0-9]+)?$')][string]$Version='0.2.0',
 [ValidatePattern('^(?:[a-f0-9]{40}|unspecified)$')][string]$SourceRevision='unspecified',
 [string]$OutputDirectory,
 [string]$DependencyCache=(Join-Path $env:LOCALAPPDATA 'Temp\maa-installer-prerequisites'),
 [string]$Compiler='ISCC.exe',
 [string]$BuildParent=(Join-Path $env:LOCALAPPDATA 'Temp\maa-installer-build'),
 [switch]$KeepBuildDirectory
)
$ErrorActionPreference='Stop'
if (!$OutputDirectory) {
 $OutputDirectory=Join-Path (Split-Path -Parent $PSScriptRoot) 'dist'
}
$ProgressPreference='SilentlyContinue'
$archive=(Resolve-Path -LiteralPath $SourceArchive).ProviderPath
$output=[IO.Path]::GetFullPath($OutputDirectory)
$sourceArchiveHash=(Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
$originalRustFlags=$env:RUSTFLAGS
$originalEncodedRustFlags=$env:CARGO_ENCODED_RUSTFLAGS
$originalTarget=$env:CARGO_TARGET_DIR
$originalDirectory=(Get-Location).Path
New-Item -ItemType Directory -Force -Path $buildParent | Out-Null
$buildRoot=Join-Path $buildParent ([Guid]::NewGuid().ToString('N'))
$sourceRoot=Join-Path $buildRoot 'source'
$payloadRoot=Join-Path $buildRoot 'payload'
$compiledRoot=Join-Path $buildRoot 'compiled'
$utf8=New-Object Text.UTF8Encoding($false)
function Write-JsonFile([string]$Path,$Value) {
 [IO.File]::WriteAllText($Path,($Value | ConvertTo-Json -Depth 30),$utf8)
}
function Assert-EmptyOutputDirectory([string]$Path) {
 if (!(Test-Path -LiteralPath $Path)) {return}
 if (!(Test-Path -LiteralPath $Path -PathType Container)) {throw "Output path is not a directory: $Path"}
 if (@(Get-ChildItem -LiteralPath $Path -Force | Select-Object -First 1).Count -ne 0) {
  throw "Output directory must be new or empty; refusing to overwrite: $Path. Choose a fresh directory or review and empty it yourself."
 }
}
function Copy-ProjectDocumentation {
 param([string]$ProjectRoot,[string]$Destination)
 foreach($folder in @('docs','examples','examples\auth','examples\profiles')) {
  New-Item -ItemType Directory -Force -Path (Join-Path $Destination $folder) | Out-Null
 }
 foreach($name in @('README.md','example.toml','examples\auth\example.json')) {
  Copy-Item -LiteralPath (Join-Path $ProjectRoot $name) -Destination (Join-Path $Destination $name)
 }
 Copy-Item -Path (Join-Path $ProjectRoot 'examples\profiles\*.toml') -Destination (Join-Path $Destination 'examples\profiles')
 Copy-Item -Path (Join-Path $ProjectRoot 'docs\*.md') -Destination (Join-Path $Destination 'docs')
}
function Copy-BundledTool {
 param($Item,[string]$Archive,[string]$ProjectRoot,[string]$Destination)
 if ($Item.directory -ne 'tools/arknights-studio') {throw 'Unexpected bundled tool directory'}
 if ((Get-Item -LiteralPath $Archive).Length -ne $Item.bytes -or (Get-FileHash -LiteralPath $Archive -Algorithm SHA256).Hash -ine $Item.sha256) {throw 'Bundled exporter archive changed'}
 $directory=Join-Path $Destination $Item.directory
 New-Item -ItemType Directory -Force -Path $directory | Out-Null
 Copy-Item -LiteralPath $Archive -Destination (Join-Path $directory $Item.file)
 $notices=Join-Path $Destination 'licenses/arknights-studio'
 New-Item -ItemType Directory -Force -Path $notices | Out-Null
 Copy-Item -Path (Join-Path $ProjectRoot 'packaging/windows/licenses/arknights-studio/*') -Destination $notices -Recurse
 Copy-Item -LiteralPath (Join-Path $ProjectRoot 'packaging/windows/tools.lock.json') -Destination (Join-Path $directory 'tools.lock.json')
}
function Test-Dependency($Item,[string]$Path) {
 if (!(Test-Path -LiteralPath $Path)) {return $false}
 if ((Get-Item -LiteralPath $Path).Length -ne $Item.bytes) {throw "Pinned dependency length changed: $($Item.file)"}
 foreach($algorithm in @('SHA256','SHA512')) {
  $expected=$Item.($algorithm.ToLowerInvariant())
  if ($expected -and (Get-FileHash -LiteralPath $Path -Algorithm $algorithm).Hash -ine $expected) {throw "Pinned dependency $algorithm changed: $($Item.file)"}
 }
 $signature=Get-AuthenticodeSignature -LiteralPath $Path
 if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {throw "Dependency Microsoft signature is not valid: $($Item.file)"}
 return $true
}
function Get-PinnedDependency($Item) {
 $uri=[Uri]$Item.url
 if ($uri.Scheme -ne 'https' -or $uri.Host -notin @('builds.dotnet.microsoft.com','download.visualstudio.microsoft.com') -or $Item.bytes -gt 256MB) {throw 'Unexpected dependency origin/budget'}
 New-Item -ItemType Directory -Force -Path $DependencyCache | Out-Null
 $path=Join-Path $DependencyCache $Item.file
 if (!(Test-Dependency $Item $path)) {
  $partial=Join-Path $DependencyCache ($Item.file+'.'+[Guid]::NewGuid().ToString('N')+'.part')
  try {
   Invoke-WebRequest -UseBasicParsing -TimeoutSec 180 -MaximumRedirection 0 -Uri $Item.url -OutFile $partial
   [void](Test-Dependency $Item $partial)
   Move-Item -LiteralPath $partial -Destination $path
  } finally {if (Test-Path -LiteralPath $partial) {Remove-Item -LiteralPath $partial -Force}}
 }
 return $path
}
function Export-CargoLicenses([string]$Destination) {
 New-Item -ItemType Directory -Force -Path $Destination | Out-Null
 $raw=& cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
 if ($LASTEXITCODE -ne 0) {throw 'cargo metadata failed'}
 $metadata=($raw -join "`n") | ConvertFrom-Json
 $packages=@{}; foreach($package in $metadata.packages) {$packages[$package.id]=$package}
 $nodes=@{}; foreach($node in $metadata.resolve.nodes) {$nodes[$node.id]=$node}
 $pending=New-Object 'Collections.Generic.Queue[string]'
 foreach($package in $metadata.packages) {if ($package.name -in @('planner-daemon','planner-runtime','planner-execution')) {$pending.Enqueue($package.id)}}
 $seen=New-Object 'Collections.Generic.HashSet[string]'
 while($pending.Count -gt 0) {
  $id=$pending.Dequeue();if (!$seen.Add($id)) {continue}
  foreach($dep in $nodes[$id].deps) {if (@($dep.dep_kinds | Where-Object {$null -eq $_.kind -or $_.kind -eq 'build'}).Count -gt 0) {$pending.Enqueue($dep.pkg)}}
 }
 $inventory=@()
 foreach($id in ($seen | Sort-Object)) {
  $package=$packages[$id]
  $manifestDir=Split-Path -Parent $package.manifest_path
  $folder=Join-Path $Destination ($package.name+'-'+$package.version)
  New-Item -ItemType Directory -Force -Path $folder | Out-Null
  Copy-Item -LiteralPath $package.manifest_path -Destination (Join-Path $folder 'upstream-Cargo.toml')
  $licensePaths=@()
  if ($package.source) {
   $licensePaths=@(Get-ChildItem -LiteralPath $manifestDir -Recurse -File | Where-Object {$_.Name -match '^(LICEN[CS]E|COPYING|NOTICE)([._-].*)?$' -and $_.Length -le 4MB} | ForEach-Object {$_.FullName})
  } else {
   $licensePaths=@(Get-ChildItem -LiteralPath $manifestDir -File | Where-Object {$_.Name -match '(LICEN[CS]E|COPYING|NOTICE)' -and $_.Length -le 4MB} | ForEach-Object {$_.FullName})
  }
  if ($package.license_file) {$licensePaths += $package.license_file}
  $copied=@()
  foreach($path in ($licensePaths | Sort-Object -Unique)) {
   if (![IO.Path]::IsPathRooted($path)) {$path=Join-Path $manifestDir $path}
   $path=[IO.Path]::GetFullPath($path)
   if (!$path.StartsWith($manifestDir+[IO.Path]::DirectorySeparatorChar,[StringComparison]::OrdinalIgnoreCase)) {throw "License path escaped package: $($package.name)"}
   $relative=$path.Substring($manifestDir.Length).TrimStart([char[]]@([char]92,[char]47))
   if ($relative -match '(^|[\\/])\.\.([\\/]|$)') {throw 'License path escaped package'}
   $target=Join-Path $folder $relative
   New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
   Copy-Item -LiteralPath $path -Destination $target
   $copied += ($package.name+'-'+$package.version+'/'+$relative.Replace([char]92,[char]47))
  }
  $distributedLicense=$package.license
  if ($package.source -and !$copied.Count) {
   if ($package.license -eq 'MPL-2.0') {
    Copy-Item -LiteralPath (Join-Path $sourceRoot 'packaging\windows\licenses\MPL-2.0.txt') -Destination (Join-Path $folder 'MPL-2.0.txt')
    $copied += ($package.name+'-'+$package.version+'/MPL-2.0.txt')
   } elseif ($package.license -match 'Apache-2.0' -and $package.license -notmatch 'AND') {
    # Select the explicitly offered Apache alternative when no text was packaged upstream.
    Copy-Item -LiteralPath (Join-Path $sourceRoot 'packaging\windows\licenses\Apache-2.0.txt') -Destination (Join-Path $folder 'Apache-2.0.txt')
    $copied += ($package.name+'-'+$package.version+'/Apache-2.0.txt')
    $distributedLicense='Apache-2.0'
   } else {throw "Upstream license text missing: $($package.name)"}
  }
  $retainedSource=$null
  if ($package.source -and $package.license -eq 'MPL-2.0') {
   $sourceBytes=(Get-ChildItem -LiteralPath $manifestDir -Recurse -File | Measure-Object Length -Sum).Sum
   if ($sourceBytes -gt 64MB) {throw 'MPL source archive budget exceeded'}
   Copy-Item -LiteralPath $manifestDir -Destination (Join-Path $folder 'source') -Recurse
   $retainedSource=$package.name+'-'+$package.version+'/source'
  }
  $inventory += [ordered]@{name=$package.name;version=$package.version;source=$package.source;repository=$package.repository;authors=@($package.authors);spdx=$package.license;distributed_license=$distributedLicense;license_files=@($copied | Sort-Object);retained_source=$retainedSource}
 }
 Write-JsonFile (Join-Path $Destination 'cargo-dependencies.json') @($inventory | Sort-Object name,version)
 return $inventory.Count
}
function Assert-X64StaticCrt([string]$Path) {
 $stream=[IO.File]::OpenRead($Path)
 $reader=New-Object IO.BinaryReader($stream)
 try {
  if ($reader.ReadUInt16() -ne 0x5a4d) {throw 'Missing MZ header'}
  $stream.Position=0x3c;$pe=$reader.ReadUInt32();$stream.Position=$pe
  if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {throw "Not an x64 PE: $Path"}
  $stream.Position=$pe+24
  if ($reader.ReadUInt16() -ne 0x20b) {throw 'PE32+ header missing'}
 } finally {$reader.Dispose();$stream.Dispose()}
 $imports=& dumpbin.exe /nologo /dependents $Path
 if ($LASTEXITCODE -ne 0) {throw 'dumpbin dependency validation failed'}
 if (($imports -join "`n") -match '(?im)^\s*(?:msvcp[0-9_]*|vcruntime[0-9_]*|ucrtbase|api-ms-win-crt-[^\s]+)\.dll\s*$') {throw "Release executable is not statically linked to the CRT: $Path"}
 return @($imports | Where-Object {$_ -match '^\s+[^\s]+\.dll\s*$'} | ForEach-Object {$_.Trim()} | Sort-Object -Unique)
}
try {
 Assert-EmptyOutputDirectory $output
 New-Item -ItemType Directory -Path $sourceRoot,$payloadRoot | Out-Null
 New-Item -ItemType Directory -Path $compiledRoot | Out-Null
 Set-Location -LiteralPath $buildRoot
 $env:CARGO_HOME=[Environment]::GetEnvironmentVariable('CARGO_HOME','User')
 $env:RUSTUP_HOME=[Environment]::GetEnvironmentVariable('RUSTUP_HOME','User')
 if (!$env:CARGO_HOME -or !$env:RUSTUP_HOME) {throw 'Configure native Windows Rust user CARGO_HOME and RUSTUP_HOME'}
 $env:PATH="$env:CARGO_HOME\bin;$env:PATH"
 $vswhere="${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
 $vs=& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
 if (!$vs) {throw 'Visual Studio 2022 x64 BuildTools are required'}
 Import-Module "$vs\Common7\Tools\Microsoft.VisualStudio.DevShell.dll"
 Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64'
 $iscc=(Get-Command $Compiler -ErrorAction Stop).Source
 $compilerVersion=(& $iscc --version | Out-String).Trim()
 if ($LASTEXITCODE -ne 0 -or $compilerVersion -notmatch '7\.[0-9]+\.[0-9]+') {throw 'Inno Setup 7 is required'}
 & tar -xf $archive -C $sourceRoot
 if ($LASTEXITCODE -ne 0) {throw 'Source extraction failed'}
 Set-Location -LiteralPath $sourceRoot
 $rustVersion=(& rustc --version | Out-String).Trim()
 if ($rustVersion -notmatch '^rustc ([0-9]+\.[0-9]+\.[0-9]+)' -or [version]$Matches[1] -lt [version]'1.88.0') {throw 'Rust 1.88+ is required (validated with native Rust 1.100)'}
 $env:CARGO_TARGET_DIR=Join-Path $buildParent 'target'
 $env:RUSTFLAGS=$null
 $env:CARGO_ENCODED_RUSTFLAGS=@("-C","target-feature=+crt-static","-C","link-arg=/Brepro","--remap-path-prefix=$sourceRoot=.") -join [char]31
 & cargo build --locked --release --target x86_64-pc-windows-msvc --bin planner-daemon
 if ($LASTEXITCODE -ne 0) {throw 'Native release build failed'}
 $binaryReports=@()
 foreach($name in @('planner-daemon.exe')) {
  $path=Join-Path $env:CARGO_TARGET_DIR "x86_64-pc-windows-msvc\release\$name"
  $imports=Assert-X64StaticCrt $path
  Copy-Item -LiteralPath $path -Destination (Join-Path $payloadRoot $name)
  $binaryReports += [ordered]@{file=$name;imports=@($imports)}
 }
 foreach($folder in @('docs','licenses','tools','examples')) {New-Item -ItemType Directory -Force -Path (Join-Path $payloadRoot $folder) | Out-Null}
 Copy-ProjectDocumentation -ProjectRoot $sourceRoot -Destination $payloadRoot
 $toolLock=Get-Content -LiteralPath (Join-Path $sourceRoot 'packaging/windows/tools.lock.json') -Raw | ConvertFrom-Json
 if ($toolLock.schema -ne 1) {throw 'Unsupported tool lock schema'}
 . (Join-Path $sourceRoot 'packaging/windows/Get-PinnedTool.ps1')
 $toolArchive=Get-PinnedTool -Item $toolLock.arknights_studio -CacheDirectory $DependencyCache
 Copy-BundledTool -Item $toolLock.arknights_studio -Archive $toolArchive -ProjectRoot $sourceRoot -Destination $payloadRoot
 $licenseCount=Export-CargoLicenses (Join-Path $payloadRoot 'licenses\cargo')
 Copy-Item -LiteralPath (Join-Path $sourceRoot 'Cargo.lock') -Destination (Join-Path $payloadRoot 'licenses\Cargo.lock')
 Copy-Item -LiteralPath (Join-Path $sourceRoot 'packaging\windows\licenses\README.md') -Destination (Join-Path $payloadRoot 'licenses\DEPENDENCY-SOURCE-NOTICE.md')
 [IO.File]::WriteAllText((Join-Path $payloadRoot 'licenses\PROJECT-NOTICE.txt'),'This repository has not declared an open-source license. Third-party code retains its original licenses and sources; see cargo/cargo-dependencies.json and SDK notices.',$utf8)
 Copy-Item -LiteralPath (Join-Path $sourceRoot 'crates\skland-api\THIRD-PARTY-NOTICES') -Destination (Join-Path $payloadRoot 'licenses\SKLAND-THIRD-PARTY-NOTICES.txt')
 $lock=Get-Content -LiteralPath (Join-Path $sourceRoot 'packaging\windows\dependencies.lock.json') -Raw | ConvertFrom-Json
 if ($lock.schema -ne 1) {throw 'Unsupported dependency lock schema'}
 Copy-Item -LiteralPath (Join-Path $sourceRoot 'packaging\windows\dependencies.lock.json') -Destination (Join-Path $payloadRoot 'licenses\microsoft-dependencies.json')
 $dependencyRoot=Join-Path $buildRoot 'prerequisites';New-Item -ItemType Directory -Path $dependencyRoot | Out-Null
 foreach($item in @($lock.vcredist,$lock.dotnet)) {Copy-Item -LiteralPath (Get-PinnedDependency $item) -Destination (Join-Path $dependencyRoot $item.file)}
 $validation=@('locked native release build','PE AMD64 / PE32+','no dynamic CRT imports','pinned Microsoft hashes and Authenticode signatures','pinned bundled ArknightsStudioCLI archive and dependencies')
 $buildInfo=[ordered]@{version=$Version;source_revision=$SourceRevision;distribution_mode='installer';source_archive_sha256=$sourceArchiveHash;cargo_lock_sha256=(Get-FileHash -LiteralPath Cargo.lock -Algorithm SHA256).Hash.ToLowerInvariant();rustc=$rustVersion;inno_setup=$compilerVersion;target='x86_64-pc-windows-msvc';crt='static';binaries=$binaryReports;cargo_license_packages=$licenseCount;validation=$validation}
 Write-JsonFile (Join-Path $payloadRoot 'build-info.json') $buildInfo
 $payloadManifest=@(Get-ChildItem -LiteralPath $payloadRoot -Recurse -File | Sort-Object FullName | ForEach-Object {[ordered]@{path=$_.FullName.Substring($payloadRoot.Length+1).Replace([char]92,[char]47);bytes=$_.Length;sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()}})
 Write-JsonFile (Join-Path $payloadRoot 'payload-manifest.json') $payloadManifest
 Assert-EmptyOutputDirectory $output
 New-Item -ItemType Directory -Force -Path $output | Out-Null
 $arguments=@("--define=PayloadDir=$payloadRoot","--define=PrerequisiteDir=$dependencyRoot","--define=AppVersion=$Version","--define=DotnetVersion=$($lock.dotnet.version)","--define=DotnetFile=$($lock.dotnet.file)","--define=VcVersion=$($lock.vcredist.version)","--define=DotnetSha256=$($lock.dotnet.sha256)","--define=VcSha256=$($lock.vcredist.sha256)","--output-dir=$compiledRoot",'--no-ide-signtools',(Join-Path $sourceRoot 'packaging\windows\installer.iss'))
 & $iscc @arguments | Tee-Object -FilePath (Join-Path $compiledRoot 'compiler.log')
 if ($LASTEXITCODE -ne 0) {throw 'Inno Setup compilation failed'}
 $installer=Join-Path $compiledRoot "maa-fullauto-$Version-windows-x64-setup.exe"
 foreach($file in @($installer,(Join-Path $payloadRoot 'build-info.json'),(Join-Path $payloadRoot 'payload-manifest.json'),(Join-Path $compiledRoot 'compiler.log'))) {Copy-Item -LiteralPath $file -Destination $output}
 $artifactManifest=[ordered]@{version=$Version;source_revision=$SourceRevision;source_archive_sha256=$sourceArchiveHash;files=@(Get-ChildItem -LiteralPath $output -File | Where-Object {$_.Name -in @([IO.Path]::GetFileName($installer),'build-info.json','payload-manifest.json','compiler.log')} | Sort-Object Name | ForEach-Object {[ordered]@{path=$_.Name;bytes=$_.Length;sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()}})}
 Write-JsonFile (Join-Path $output 'SHA256SUMS.json') $artifactManifest
 Write-Output "Installer executable: $(Join-Path $output ([IO.Path]::GetFileName($installer)))"
 Write-Output "Delivered to: $output"
 Write-Output 'Setup was not executed. No login startup change or emulator action was performed.'
} finally {
 $env:RUSTFLAGS=$originalRustFlags
 $env:CARGO_ENCODED_RUSTFLAGS=$originalEncodedRustFlags
 $env:CARGO_TARGET_DIR=$originalTarget
 Set-Location -LiteralPath $originalDirectory
 if (!$KeepBuildDirectory -and (Test-Path -LiteralPath $buildRoot)) {Remove-Item -LiteralPath $buildRoot -Recurse -Force}
}
