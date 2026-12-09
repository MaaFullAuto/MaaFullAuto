# Fixture-only script checks: no login startup change, process launch or Setup execution.
[CmdletBinding()]
param([string]$SourceRoot)
$ErrorActionPreference='Stop'
if (!$SourceRoot) {$SourceRoot=Split-Path -Parent $PSScriptRoot}
$root=Join-Path $env:LOCALAPPDATA ('Temp\maa-packaging-tests-'+[Guid]::NewGuid().ToString('N'))
$utf8=New-Object Text.UTF8Encoding($false)
function Assert-True($Value,[string]$Message) {if (!$Value) {throw $Message}}
try {
 $builder=Join-Path $SourceRoot 'scripts\build-windows-installer.ps1'
 $errors=$null; $ast=[Management.Automation.Language.Parser]::ParseFile($builder,[ref]$null,[ref]$errors)
 Assert-True ($errors.Count -eq 0) 'Build script parse errors'
 $copy=$ast.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Copy-ProjectDocumentation'},$true)
 Assert-True ($null -ne $copy) 'Documentation copy function missing'
 $payload=Join-Path $root 'payload'
 & ($copy.Body.GetScriptBlock()) -ProjectRoot $SourceRoot -Destination $payload
 foreach($name in @('README.md','example.toml','docs\configuration.md','docs\install.md','examples\auth\example.json','examples\profiles\example.toml','examples\profiles\reference.toml')) {
  Assert-True (Test-Path -LiteralPath (Join-Path $payload $name)) "Missing payload documentation: $name"
  Assert-True ((Get-FileHash -LiteralPath (Join-Path $SourceRoot $name)).Hash -eq (Get-FileHash -LiteralPath (Join-Path $payload $name)).Hash) "Changed documentation: $name"
 }
 Assert-True (!(Test-Path -LiteralPath (Join-Path $payload 'docs\README.md'))) 'README was placed at the wrong depth'
 foreach($name in @('README.md','docs\configuration.md')) {
  $file=Join-Path $payload $name
  $text=[IO.File]::ReadAllText($file)
  foreach($match in [regex]::Matches($text,'\[[^\]]+\]\(([^)]+)\)')) {
   $target=$match.Groups[1].Value.Split('#')[0]
   if (!$target -or $target -match '^[a-z]+:') {continue}
   Assert-True (Test-Path -LiteralPath (Join-Path (Split-Path -Parent $file) $target)) "Broken installed document link: $name -> $target"
  }
 }
 # Verify an offline cached tool is copied with notices; reject changes instead of fetching a replacement.
 . (Join-Path $SourceRoot 'packaging/windows/Get-PinnedTool.ps1')
 $toolCopy=$ast.Find({param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Copy-BundledTool'},$true)
 Assert-True ($null -ne $toolCopy) 'Bundled exporter functions missing'
 $toolLock=Get-Content -LiteralPath (Join-Path $SourceRoot 'packaging/windows/tools.lock.json') -Raw | ConvertFrom-Json
 $tool=$toolLock.arknights_studio
 $toolSource=[IO.File]::ReadAllText((Join-Path $SourceRoot 'crates/planner-assets/src/prepare.rs'))
 Assert-True ($toolSource.Contains($tool.sha256) -and $toolSource.Contains($tool.file)) 'Runtime and package exporter pins differ'
 $cache=Join-Path $root 'tools-cache';New-Item -ItemType Directory -Force $cache | Out-Null
 $fixture=Join-Path $cache $tool.file;[IO.File]::WriteAllText($fixture,'fixture fixed tool')
 $tool.bytes=(Get-Item $fixture).Length;$tool.sha256=(Get-FileHash $fixture -Algorithm SHA256).Hash.ToLowerInvariant()
 $selected=Get-PinnedTool -Item $tool -CacheDirectory $cache
 & ($toolCopy.Body.GetScriptBlock()) -Item $tool -Archive $selected -ProjectRoot $SourceRoot -Destination $payload
 Assert-True ((Get-FileHash (Join-Path $payload ($tool.directory+'/'+$tool.file))).Hash -eq $tool.sha256) 'Tool archive changed while copying'
 foreach($name in @('LICENSE-AssetStudio','ArknightsStudioCLI.deps.json','nuget-notices.json','mono.cecil/LICENSE.txt','sixlabors.imagesharp/LICENSE')) {
  Assert-True (Test-Path -LiteralPath (Join-Path $payload ('licenses/arknights-studio/'+$name))) "Missing exporter notice: $name"
 }
 [IO.File]::AppendAllText($fixture,'corrupt')
 $rejected=$false;try {Get-PinnedTool -Item $tool -CacheDirectory $cache | Out-Null} catch {$rejected=$true}
 Assert-True $rejected 'Corrupt tool cache was accepted'
 $installer=[IO.File]::ReadAllText((Join-Path $SourceRoot 'packaging\windows\installer.iss'))
 foreach($entry in @('Source: "{#PayloadDir}\README.md"; DestDir: "{app}"','Source: "{#PayloadDir}\example.toml"; DestDir: "{app}"','Source: "{#PayloadDir}\examples\profiles\*.toml"; DestDir: "{app}\examples\profiles"; Flags: ignoreversion','Source: "{#PayloadDir}\examples\auth\*"; DestDir: "{app}\examples\auth"')) {
  Assert-True ($installer.Contains($entry)) "Installer omits documentation entry: $entry"
 }
 Assert-True ($installer.Contains('Source: "{#PayloadDir}\example.toml"; DestDir: "{app}"; Flags: ignoreversion')) 'Upgrade must refresh the shipped daemon template'
 foreach($entry in @('AppId={{2E477AED-BD3A-4A0D-B3F6-5BBA795F9932}','AppName=MAA Full Auto','DefaultDirName={autopf}\MAA Full Auto','DefaultGroupName=MAA Full Auto','OutputBaseFilename=maa-fullauto-{#AppVersion}-windows-x64-setup','UninstallDisplayIcon={app}\planner-daemon.exe','PrivilegesRequired=lowest','RegDeleteValue(HKCU','OwnsLogonEntry(Command, ExpandConstant(''{app}\planner-daemon.exe''))')) {
  Assert-True ($installer.Contains($entry)) "Missing daemon installer contract: $entry"
 }
 $builderText=[IO.File]::ReadAllText($builder)
 $binaries=@('planner-daemon')
 $built=@([regex]::Matches($builderText,'--bin ([\w-]+)') | ForEach-Object {$_.Groups[1].Value})
 $packaged=@([regex]::Matches($builderText,"'([\w-]+)\.exe'") | ForEach-Object {$_.Groups[1].Value} | Where-Object {$_ -like 'planner-*'})
 Assert-True ($built.Count -eq $binaries.Count -and !(Compare-Object $built $binaries)) 'Wrong daemon build binaries'
 Assert-True ($packaged.Count -eq $binaries.Count -and !(Compare-Object $packaged $binaries)) 'Wrong daemon payload binaries'
 # Production normal/build closure, retained MPL source, and dev exclusion.
 $sourceRoot=$SourceRoot
 $metadataPackages=@(); $metadataNodes=@()
 foreach($name in @('planner-daemon','normal-dependency','mpl-dependency','build-dependency','dev-only')) {
  $dir=Join-Path $root $name
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  [IO.File]::WriteAllText((Join-Path $dir 'Cargo.toml'),'fixture',$utf8)
  $license=if($name -eq 'mpl-dependency') {'MPL-2.0'} else {'MIT'}
  $origin=if($name -eq 'planner-daemon') {$null} else {'registry+fixture'}
  $metadataPackages += @{id=$name;name=$name;version='0.31.1';manifest_path=(Join-Path $dir 'Cargo.toml');source=$origin;license=$license;license_file=$null;repository=$null;authors=@('Fixture')}
  if($name -ne 'mpl-dependency') {[IO.File]::WriteAllText((Join-Path $dir 'LICENSE'),'fixture license',$utf8)}
  $deps=@()
  if($name -eq 'planner-daemon') {
   foreach($dependency in @('normal-dependency','mpl-dependency','build-dependency','dev-only')) {
    $kind=if($dependency -eq 'dev-only') {'dev'} elseif($dependency -eq 'build-dependency') {'build'} else {$null}
    $deps += @{pkg=$dependency;dep_kinds=@(@{kind=$kind})}
   }
  }
  $metadataNodes += @{id=$name;deps=@($deps)}
 }
 $fixtureMetadata=@{packages=$metadataPackages;resolve=@{nodes=$metadataNodes}} | ConvertTo-Json -Depth 12
 function cargo {$global:LASTEXITCODE=0;return $fixtureMetadata}
 $writeJson=$ast.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Write-JsonFile'},$true)
 $export=$ast.Find({param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Export-CargoLicenses'},$true)
 Invoke-Expression $writeJson.Extent.Text
 Invoke-Expression $export.Extent.Text
 $licenses=Join-Path $root 'licenses'
 $licenseCount=Export-CargoLicenses $licenses
 Assert-True ($licenseCount -eq 4) 'Production backend normal/build closure is incomplete or includes dev dependencies'
 $inventory=Get-Content -LiteralPath (Join-Path $licenses 'cargo-dependencies.json') -Raw | ConvertFrom-Json
 Assert-True (@($inventory | Where-Object {$_.name -eq 'dev-only'}).Count -eq 0) 'Dev-only dependency was distributed'
 Assert-True (Test-Path -LiteralPath (Join-Path $licenses 'mpl-dependency-0.31.1\source\Cargo.toml')) 'MPL source was not retained'
 Write-Output 'Packaging fixture checks passed (document links, daemon payload, cached tool verification, and production license closure).'
} finally {Remove-Item -LiteralPath $root -Recurse -Force}
