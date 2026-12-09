function Get-PinnedTool {
 param($Item,[string]$CacheDirectory)
 if ($Item.url -ne 'https://github.com/aelurum/AssetStudioMod/releases/download/ak-v1.2.1/ArknightsStudioCLI-net8-Portable.v1.2.1.zip' -or $Item.file -ne 'ArknightsStudioCLI-net8-Portable.v1.2.1.zip' -or $Item.bytes -gt 256MB -or $Item.sha256 -notmatch '^[a-f0-9]{64}$') {throw 'Unexpected exporter origin/budget'}
 New-Item -ItemType Directory -Force -Path $CacheDirectory | Out-Null
 $path=Join-Path $CacheDirectory $Item.file
 if (!(Test-Path -LiteralPath $path)) {
  $partial=Join-Path $CacheDirectory ($Item.file+'.'+[Guid]::NewGuid().ToString('N')+'.part')
  try {
   Invoke-WebRequest -UseBasicParsing -TimeoutSec 180 -Uri $Item.url -OutFile $partial
   if ((Get-Item -LiteralPath $partial).Length -ne $Item.bytes -or (Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash -ine $Item.sha256) {throw 'Pinned exporter download changed'}
   Move-Item -LiteralPath $partial -Destination $path
  } finally {if (Test-Path -LiteralPath $partial) {Remove-Item -LiteralPath $partial -Force}}
 }
 if ((Get-Item -LiteralPath $path).Length -ne $Item.bytes -or (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ine $Item.sha256) {throw 'Pinned exporter cache changed'}
 return $path
}
