# Unmodified upstream license texts

- `Apache-2.0.txt`: https://www.apache.org/licenses/LICENSE-2.0.txt
- `MPL-2.0.txt`: https://www.mozilla.org/media/MPL/2.0/index.txt

Retrieved 2026-11-14. These texts apply only to dependencies declaring the corresponding license. They do not assign a license to this repository.

The packaging script preserves each dependency's shipped notices, upstream Cargo manifest and license metadata. If a crate offers Apache-2.0 as an alternative but omitted a license text from its published archive, the package explicitly selects that alternative and includes the standard Apache text. MPL-only dependencies additionally ship the complete, unchanged published crate source beside their license; recipients can obtain and modify that source under MPL-2.0. `licenses/cargo/cargo-dependencies.json` maps each package to its source and notices; `licenses/Cargo.lock` records exact registry checksums.

The AssetStudio .NET 8 runtime remains in the Microsoft dependency lock. The pinned ArknightsStudioCLI portable archive and its managed/native dependencies ship under tools/arknights-studio; upstream and NuGet notices are preserved under licenses/arknights-studio.
