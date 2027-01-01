<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty Rewind: Browse folder history and recover earlier files"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty Rewind</h1>
<p align="center">
  <a href="https://github.com/rusty-win-tools/Rewind/actions/workflows/windows.yml"><img src="https://github.com/rusty-win-tools/Rewind/actions/workflows/windows.yml/badge.svg?branch=main" alt="Windows CI and release"></a>
  <a href="https://github.com/rusty-win-tools/Rewind/actions/workflows/security.yml"><img src="https://github.com/rusty-win-tools/Rewind/actions/workflows/security.yml/badge.svg?branch=main" alt="Repository security"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>
<p align="center"><a href="#windows-downloads">Install</a> &middot; <a href="#save-a-checkpoint">Save a checkpoint</a> &middot; <a href="#shortcuts">Shortcuts</a> &middot; <a href="#privacy-and-limitations">Privacy</a> &middot; <a href="#build">Build</a> &middot; <a href="https://github.com/rusty-win-tools/Rewind/blob/main/docs/images/icon.ico?raw=true">Windows icon</a></p>

Rewind keeps a searchable, local version history for Windows folders you choose. Capture a checkpoint before an edit, compare two dates and recover a missing file without changing the working copy.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/Rewind/releases/latest/download/Rewind-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/Rewind/releases/latest/download/Rewind-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/Rewind/releases/latest/download/Rewind-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/Rewind/releases/latest/download/Rewind-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty Rewind** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the **entire ZIP** into a new folder and run `Rewind.exe`. Keep `rusty-rewind-engine.exe`, the runtime, resources and subfolders together.

Both formats contain the WinUI 3 app, its local Rust engine, .NET and the Windows App SDK.
`Rewind.exe` alone is not a portable copy. To check the download in PowerShell, run
`Get-FileHash .\Rewind-windows-x64.msi -Algorithm SHA256`, replacing the filename with your MSI or ZIP.
Compare the hash with the entry in [SHA256SUMS.txt](https://github.com/rusty-win-tools/Rewind/releases/latest/download/SHA256SUMS.txt) from the same release.

## Save a checkpoint

1. In **Folders**, choose **Add folders** or drop local folders onto Rewind. For drops and handoffs, review the paths and choose **Add folders** to remember them. This does not take a snapshot. Keep Rewind's own data outside the sources. Overlapping tracked folders are rejected.
2. Select a folder, add an optional note and choose **Take snapshot**. A date appears in **Timeline** only after the files and manifest have been checked. Identical files share one SHA-256 content object, including across different folders.
3. For recurring checkpoints, choose an interval and confirm **Arm schedule**. The first run is after one interval. The timer processes every tracked folder, including while the window is minimized. It waits for an active operation to finish. Closing disarms it; there's no service, startup registration or catch-up while the PC is off. Pause before adding or removing sources. **Stop tracking** leaves history intact.

## Compare dates and recover files

- Choose a folder and date in **Timeline**. The comparison starts with the preceding snapshot. Change **Compare to** to use a different date. Status describes the chosen snapshot relative to the comparison: **Removed** entries come from the comparison date. Changes are based on content, not just timestamps. **Verify** checks every file on that date.
- **Find versions** searches a folder's entire history by partial path. A blank query includes every file. Each distinct content version appears once at its newest date. **Removed** here means absent from the most recent snapshot, not necessarily missing from disk today.
- Click a file to verify it and preview UTF-8 text, a thumbnail or a binary sample. Changed text has a line comparison. Hover over the size for its modification time and content hash. Thumbnails support PNG, JPEG, GIF, WebP and BMP within an 8 MiB file and 4,096-pixel-per-side limit. Check entries from one date, or use **Select shown**. Filter to **Removed** to select comparison-date copies. A selected folder includes all its saved descendants, even those hidden by a filter. Clear the selection before switching dates.
- **Recover to** creates a unique folder in a separate local location. Review the selection and destination. Rewind validates paths, verifies content on the way out, then rereads the output before reporting success. Compare recovered files with your current work before moving them yourself.

## Manage storage

**Pin** important dates in the timeline. In **Storage**, set how many recent snapshots per folder to protect and optionally how many days to keep. Both protections apply; zero days uses the count only. **Measure & review** lists affected dates and counts shared content only once. Totals cover content and manifests, not filesystem allocation or the catalog. Cleanup only happens after confirmation. It also reclaims unreferenced content from interrupted captures. Neither the latest snapshot of a folder nor a pinned one is eligible.

## Privacy and limitations

Snapshots and restores run offline. `%LOCALAPPDATA%\Rusty\Rewind.WinUI` contains preferences, source paths, notes, names and **unencrypted copies** of regular file contents. Protect that directory as carefully as the originals. A local history is not a separate disaster-recovery backup. Don't edit individual objects: several dates may rely on one file.

Rewind reads files individually, not through a volume shadow copy. Close apps that are editing related files. It doesn't preserve ACLs, alternate data streams, links or complete filesystem metadata. Locked/unreadable files, junctions, reparse points, cloud placeholders and unsupported names stop that folder's capture. Use fully local folders, not network paths. Each run rereads and verifies the data; only new content is staged. Limits include 128 tracked folders, 150,000 entries per snapshot, 96 path components, 64 MiB manifests and an 8 MiB catalog. Version searches stop at 50,000 hits or a path memory limit. Text previews cover 16 KiB, binary samples 256 bytes.

## Shortcuts

**Ctrl+O** add folders · **Ctrl+S** snapshot selected folder · **Alt+1–5** navigate · **Ctrl+F** focus the visible filter or search · **Enter** run a focused version search · **Esc** clear a filter, dismiss a dialog or cancel active work · **Ctrl+B** toggle the sidebar.

## Troubleshooting

- If capture stops, check the reported path, close writing applications, move online-only files to local storage or track a smaller folder. A failed capture does not replace earlier dates.
- For low space, review retention and unused data. If cleanup is interrupted after the catalog changes, measure again to reclaim the remaining unreferenced data.
- If validation fails, keep the history directory intact, verify another date and recover from another backup if necessary. Recovery requires a separate writable destination outside all source trees.

## App updates

**App updates > Check for updates** compares this copy with the latest stable release on GitHub.
Turn on **Check automatically** for daily checks while the app is open and an in-app notice for each new version.
Checks are optional and off by default. They request only this app's public release address, never upload
your files or install anything. Check preferences and results are saved locally.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

To reuse inputs, drop them into the app first. **Attach last drop** adds up to
64 local paths to a draft. Saving records the paths in plain text, not the files
or unsaved changes. Review the list and use **Open inputs in this view** to send
it through the normal drop handler. Existing format and item limits still apply.
Removing a workset never removes source files.

From Hub or a shortcut, `Rewind.exe --handoff "C:\Example\Project"` uses the same import flow as a drop. Review the folders before adding them. No snapshot or schedule starts automatically.

## WinUI 3 and local builds

The Windows downloads use WinUI 3 and a local Rust engine. Settings and
Worksets live in `%LOCALAPPDATA%\Rusty\Rewind.WinUI`, separate from the classic app.

For a framework-dependent build, use the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustyRewind.csproj -c Release -r win-x64 -p:Platform=x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `Rewind.exe` in the build output. Keep `rusty-rewind-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

For a self-contained build, run `.\release.ps1` from the repository root.
It checks the Rust engine, publishes the WinUI project and verifies the ZIP
under `dist`. The root Cargo project also contains the classic interface.
GitHub Actions builds x64 and ARM64, checks the installers against the ZIPs,
and publishes both formats and checksums only for the PR merge at the tip of `main`.

## Build

Use stable Rust with the MSVC toolchain, Visual Studio C++ build tools and the Windows SDK. From the project directory, run `cargo test --locked` and `.\release.ps1 -Architecture x64` or `.\release.ps1 -Architecture arm64`. Install the matching Rust target and MSVC libraries for cross-builds. Native release artifacts are written to `dist`.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 10 SDK:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks every installed file against the ZIP before writing
the MSI to `dist`.
