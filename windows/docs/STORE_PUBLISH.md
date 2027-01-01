# STORE_PUBLISH.md — Microsoft Store submission (MSIX)

How to build and submit the MSIX package for SCO Screen Recorder V3.

## Reserved Store identity (Partner Center)

Already reserved in Partner Center — do not change:

| Field | Value |
|---|---|
| Package/Identity/Name | `SCOVN.SCOScreenRecorder` |
| Package/Identity/Publisher | `CN=B6258A94-9AA5-489A-A2E5-F5A10EE7D65B` |
| Package/Properties/PublisherDisplayName | `SCOVN` |
| Package Family Name (PFN) | `SCOVN.SCOScreenRecorder_wf9y04jrv51hr` |
| Store ID | `9NN9B9NK78C3` |
| Store listing URL | https://apps.microsoft.com/detail/9NN9B9NK78C3 |
| MSA app Id | `e8d73b1f-019b-4127-b5ef-6255116dc509` |

These values are hard-coded in `packaging/msix/AppxManifest.xml`.
`Identity Name` + `Publisher` MUST match the reservation exactly —
Partner Center rejects mismatched packages.

## Build the package

```powershell
powershell scripts/package-msix.ps1            # cargo build --release + pack
powershell scripts/package-msix.ps1 -SkipBuild # repack existing binaries
powershell scripts/package-msix.ps1 -SelfSign  # + dev-cert sign (sideload only)
```

Output: `dist\sco-screen-recorder-v3_<ver>.0_x64.msix` (version comes
from `crates/sco-gui/Cargo.toml`; bump it together with
`Identity@Version` in the manifest for each release).

Layout packed by `makeappx.exe` (newest Windows SDK auto-detected):
`recorder-gui.exe` + `recorder-cli.exe` at package root,
`Assets\` = Store tile logos (`packaging/msix/Assets/*`) + bundled
branding banners (`crates/sco-gui/assets/sco-hos-*.png`), plus
`KNOWN_ISSUES.md` / `CHANGELOG.md` and `AppxManifest.xml`.

## Signing — Store vs sideload

**Store submission does NOT need our signature.** Upload the msix as
built (even unsigned); Partner Center signs it with the Microsoft
Store certificate. Never ship a `.pfx`.

Self-signing (`-SelfSign`) exists ONLY for local sideload testing.
The dev cert subject must equal the manifest `Publisher` CN —
the script creates `CN=B6258A94-9AA5-489A-A2E5-F5A10EE7D65B`
automatically and exports `dist\sco-msix-dev.{pfx,cer}`
(both ignored by git via `/dist`).

## Local test paths

**A) Dev-mode register (no cert trust needed, needs Developer Mode):**

```powershell
# registers the staged dir as a packaged app — same PFN, same
# AppX container/virtualization as a real install
Add-AppxPackage -Register dist\sco-screen-recorder-v3-1.0.0-msix\AppxManifest.xml
# launch:
explorer.exe shell:AppsFolder\SCOVN.SCOScreenRecorder_wf9y04jrv51hr!SCOScreenRecorderV3
# remove:
Remove-AppxPackage -Package (Get-AppxPackage -Name SCOVN.SCOScreenRecorder).PackageFullName
```

Caveat: registration points at `dist\` — rebuilding/deleting the
stage dir breaks the registration; re-register after repack.

**B) Signed-msix sideload (tests the real file + trust chain):**

```powershell
Import-Certificate -FilePath dist\sco-msix-dev.cer `
  -CertStoreLocation Cert:\LocalMachine\TrustedPeople   # needs admin
Add-AppxPackage dist\sco-screen-recorder-v3_1.0.0.0_x64.msix
```

Note: `Cert:\CurrentUser\TrustedPeople` alone was NOT sufficient on
the dev box (Add-AppxPackage → 0x800B0109). `Cert:\CurrentUser\Root`
works but triggers the interactive root-cert warning; the silent
fallback is the elevated `LocalMachine` import above.

## Partner Center submission flow

1. Partner Center → Apps → **SCO Screen Recorder** (Store ID
   `9NN9B9NK78C3`) → Start a new submission.
2. **Packages** → upload `dist\sco-screen-recorder-v3_1.0.0.0_x64.msix`.
   Device families: Windows.Desktop x64 (matches manifest).
3. **Properties**: category = Productivity (or Utilities & tools).
   Privacy policy URL is REQUIRED for apps declaring mic/webcam —
   host one under `https://scovietnam.com/` and paste the URL.
4. **Age ratings**: complete the IARC questionnaire (utility app —
   expected Everyone / 3+).
5. **Store listings** (en-us): description, ≥1 screenshot
   (1366×768 or 1920×1080), the tile logos are already in-package.
6. **Submission options → Certification notes** — capability
   justification (paste/adapt):

   > This is a desktop screen recorder (full-trust desktop-bridge
   > app). `runFullTrust` is required for Win32 capture APIs
   > (Windows Graphics Capture, WASAPI loopback, low-level input
   > hooks for annotation/hotkeys). The `microphone` capability is
   > used for voice-over recording mixed into the output video, and
   > `webcam` for the optional picture-in-picture camera overlay —
   > both are core, user-visible features of a screen recorder.

7. Submit → certification typically takes a few hours–3 days.

## Manifest capability checklist (verified vs MS docs)

- `rescap:Capability runFullTrust` — required for every full-trust
  desktop-bridge app; declared correctly.
- `DeviceCapability microphone` + `webcam` — correct element for
  device access (NOT `uap:Capability`); needed so WASAPI/MF device
  access isn't blocked when running packaged.
- `EntryPoint="Windows.FullTrustApplication"` + exe at package root —
  standard desktop-bridge shape; no `uap:Extension` entry points.
- `MinVersion 10.0.19041.0` — required by WDA_EXCLUDEFROMCAPTURE /
  WGC usage; MaxVersionTested 10.0.26100.0.

## Packaged-runtime notes (verified 2026-12-15, dev-mode install)

- App launches packaged (PFN `…_wf9y04jrv51hr`), tray UI + logging
  work; `%LOCALAPPDATA%`/`%USERPROFILE%` paths all env-based, no
  CWD-relative lookups — assets resolve via exe-dir `assets\`
  (`banner_asset_dirs` in `sco-gui/src/main.rs`), which maps to the
  packaged `Assets\` dir case-insensitively.
- Settings/logs/caps-cache land under
  `%LOCALAPPDATA%\sco-screen-recorder-v3\` — observed writes hitting
  the REAL path, not the `Packages\<PFN>\LocalCache` redirect
  (desktop-bridge AppData redirection was not triggered here).
- Recording output still goes to the user-chosen dir
  (`%USERPROFILE%\Videos\SCO` by default) — full-trust write access.

## Version bumps for updates

1. `crates/sco-gui/Cargo.toml` + `crates/recorder-cli/Cargo.toml`
2. `packaging/msix/AppxManifest.xml` `Identity@Version` (must be >
   last submitted, 4-part `a.b.c.d`)
3. Rebuild, upload new msix in a new submission.
