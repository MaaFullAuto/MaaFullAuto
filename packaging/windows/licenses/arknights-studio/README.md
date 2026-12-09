# Bundled ArknightsStudioCLI notices

Unmodified ak-v1.2.1 portable release, including its managed/native dependencies.
The exact release URL, source revision, size and SHA256 are in `tools.lock.json`.
Source: https://github.com/aelurum/AssetStudioMod/tree/d07fc6d6f5de633784f38df4095311ee9fdb0a8a
Retrieved 2026-11-20. `LICENSE-AssetStudio` is the upstream MIT text.

`ArknightsStudioCLI.deps.json` records the shipped dependencies. Each package's
original NuGet manifest and license/notice files are retained here; missing
K4os and Mono.Cecil texts were obtained from their upstream repositories:
https://github.com/MiloszKrajewski/K4os.Compression.LZ4/blob/master/LICENSE
https://github.com/jbevain/cecil/blob/0.11.3/LICENSE.txt
`nuget-notices.json` records versioned NuGet URLs and hashes of the notice source
archives. These archives supply notices only; runtime binaries always come from
the separately pinned upstream portable release, never from NuGet downloads.
The runtime's advertised NuGet content hashes are kept separately from downloaded
package hashes because repository signing can change the archive bytes.

Six Labors' original split-license texts and their conditions are included without
modification; this program consumes them transitively through AssetStudio.
These third-party texts do not license unrelated project files.
