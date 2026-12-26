# PhoneCam Distribution, Signing & Launch Guide

This maintainer guide covers releasing signed, trustworthy PhoneCam builds across Windows and Android, publishing to community package managers, and running an effective open-source launch.

---

## 1. Free OSS Windows Authenticode Signing (SignPath.io)

Shipping unsigned Windows installers (`.exe`) and virtual camera `.dll` files triggers Windows Defender SmartScreen warnings ("Unknown publisher"), causing non-technical users to bounce during installation.

[SignPath Foundation](https://signpath.org/) provides **free Authenticode code signing** for qualifying open-source projects via GitHub Actions.

### Applying for SignPath.io OSS Signing
1. Verify repository readiness before applying:
   - Public repository with OSI-approved license (`MIT OR Apache-2.0`, present in `LICENSE`).
   - Transparent CI build from source (`.github/workflows/release.yml`) with zero closed-source `.dll`/`.exe` blobs committed to Git.
   - Public privacy policy / zero-telemetry statement (`README.md`, `SECURITY.md`, `AGENTS.md §1.9`) and third-party license notices (`THIRD-PARTY-NOTICES.md`).
2. Submit an Open Source application at [signpath.org](https://signpath.org/) pointing to `https://github.com/primahagantha/camwisp`.
3. Once approved, create a SignPath project (`phonecam`), a release signing policy (`release-signing`), and two artifact configurations:
   - `windows-binaries-zip`: signs `phonecam.exe`, `PhoneCamVirtualCamera.dll`, `PhoneCamDirectShowCam.dll`, and `phonecam-vcam-register.exe`.
   - `windows-installer-exe`: signs the final `CamWisp-Setup-<version>.exe` NSIS installer.

### Enabling Automatic Signing in `.github/workflows/release.yml`
The release workflow already includes gated SignPath.io steps that remain silent/green until secrets are added, and activate automatically once configured:

```powershell
# Required GitHub Actions Secrets
gh secret set SIGNPATH_API_TOKEN
gh secret set SIGNPATH_ORGANIZATION_ID

# Optional GitHub Actions Variables (defaults shown)
gh variable set SIGNPATH_PROJECT_SLUG --body "phonecam"
gh variable set SIGNPATH_SIGNING_POLICY_SLUG --body "release-signing"
gh variable set SIGNPATH_BINARIES_ARTIFACT_SLUG --body "windows-binaries-zip"
gh variable set SIGNPATH_INSTALLER_ARTIFACT_SLUG --body "windows-installer-exe"
```

> **Alternative (Self-Managed PFX Certificate):** If using your own Authenticode `.pfx` certificate instead of SignPath, set `WINDOWS_SIGNING_CERT_BASE64` and `WINDOWS_SIGNING_CERT_PASSWORD` secrets. `release.yml` automatically falls back to `signtool.exe` with SHA-256 RFC 3161 timestamping (`http://timestamp.digicert.com`).

---

## 2. Persistent Android Release Signing

Android rejects in-place APK upgrades if a new release is signed with a different key (for example, an ephemeral CI debug keystore). Persistent release signing is also required for **Obtainium** seamless updates and **IzzyOnDroid** inclusion.

### One-Time Keystore Generation & Secret Upload
Run the repository helper script from a local machine with JDK 17+ (`keytool`) and authenticated GitHub CLI (`gh auth login`):

```powershell
powershell -ExecutionPolicy Bypass -File scripts/setup-android-signing.ps1 -ApplyGitHubSecrets
```

What this script does:
- Generates (or reuses) a 4096-bit RSA PKCS12 keystore **outside the Git repository** at `%LOCALAPPDATA%\PhoneCam\signing\phonecam-release.jks`.
- Refuses to write keystores inside the workspace so keys can never be accidentally committed.
- Uploads the four GitHub Actions secrets:
  - `ANDROID_KEYSTORE_BASE64`
  - `ANDROID_KEYSTORE_PASSWORD`
  - `ANDROID_KEY_ALIAS`
  - `ANDROID_KEY_PASSWORD`

> **Backup Hygiene:** Store an encrypted backup of `phonecam-release.jks` and both passwords in a password manager. Losing this keystore breaks in-place upgrades for all existing Android users.

### Fail-Closed Release Enforcement
- On **stable (non-prerelease) releases**, `.github/workflows/release.yml` sets `PHONECAM_REQUIRE_RELEASE_SIGNING=true` and fails the `build-android` job if `ANDROID_KEYSTORE_BASE64` (or any companion secret) is missing.
- For **prereleases** (e.g. `v1.6.0-rc.1`) or manual **`workflow_dispatch`** dry-runs with `allow_unsigned=true`, CI permits an unsigned/debug-signed dry-run with a warning.

---

## 3. Package Managers & Android Distribution Channels

All ready-to-submit templates live under [`packaging/`](../packaging/).

### 3.1 WinGet (`microsoft/winget-pkgs`)
Manifest templates live in:
- [`packaging/winget/PhoneCam.PhoneCam.yaml`](../packaging/winget/PhoneCam.PhoneCam.yaml)
- [`packaging/winget/PhoneCam.PhoneCam.installer.yaml`](../packaging/winget/PhoneCam.PhoneCam.installer.yaml)
- [`packaging/winget/PhoneCam.PhoneCam.locale.en-US.yaml`](../packaging/winget/PhoneCam.PhoneCam.locale.en-US.yaml)

**Submission workflow (after publishing a GitHub Release):**
1. Copy the SHA-256 hash of `CamWisp-Setup-<version>.exe` from the release `SHA256SUMS.txt` into `InstallerSha256` and update `PackageVersion` / `InstallerUrl` / `ReleaseNotesUrl`.
2. Validate locally on Windows:
   ```powershell
   winget validate --manifest packaging\winget
   ```
3. Submit to `microsoft/winget-pkgs` via [`wingetcreate`](https://github.com/microsoft/winget-create) or by opening a PR placing the three YAML files under `manifests/p/PhoneCam/PhoneCam/<version>/`.
4. Once merged, users install with a single command: `winget install PhoneCam.PhoneCam`.

### 3.2 Scoop (`ScoopInstaller/Extras` or Personal Bucket)
Manifest template: [`packaging/scoop/phonecam.json`](../packaging/scoop/phonecam.json).

- Targets the portable archive (`CamWisp-v<version>-windows-x64.zip`).
- Includes `checkver` (GitHub Releases) and `autoupdate` pointing directly at `$baseurl/SHA256SUMS.txt` so bucket bots update hashes automatically.
- **Test locally:**
  ```powershell
  scoop install .\packaging\scoop\phonecam.json
  ```
- Submit a PR to `ScoopInstaller/Extras` (once repository meets Extras star/notability criteria) or host a dedicated `scoop-phonecam` bucket immediately (`scoop bucket add phonecam <bucket-url> && scoop install phonecam`).

### 3.3 Obtainium (Android — Works Immediately)
Config template: [`packaging/obtainium.json`](../packaging/obtainium.json).

- Points to `https://github.com/primahagantha/camwisp` with `autoApkFilterByArch: true` so Obtainium automatically selects `CamWisp-arm64-v8a.apk`, `CamWisp-armeabi-v7a.apk`, `CamWisp-x86_64.apk`, or `CamWisp.apk`.
- Users can either:
  1. Open Obtainium -> **Add App** -> paste `https://github.com/primahagantha/camwisp`, or
  2. Download/import `packaging/obtainium.json` via **Import/Export**.

### 3.4 IzzyOnDroid (Android — Fast Turnaround)
[IzzyOnDroid](https://apt.izzysoft.de/fdroid/) mirrors open-source GitHub Release APKs directly into F-Droid clients without waiting for F-Droid's full build server pipeline.

**Prerequisites:**
1. Persistent Android release keystore active in GitHub Actions (Section 2).
2. No proprietary tracking SDKs or non-free blobs (already satisfied — zero telemetry).
3. Fastlane metadata (`fastlane/metadata/android/en-US/short_description.txt`, `full_description.txt`, icon, screenshots) in the repo (recommended).

**Submission:** Open an inclusion issue at `https://gitlab.com/IzzyOnDroid/repo` referencing the GitHub Releases URL and `com.phonecam.camera`.

### 3.5 Official F-Droid (Android — Built From Source)
F-Droid builds every APK from source on its own Debian build servers and rejects prebuilt native binaries tracked in Git.

**Prerequisites before submitting to `https://gitlab.com/fdroid/fdroiddata`:**
1. Prebuilt `.so` binaries under `apps/android/app/src/main/jniLibs/` are already untracked in Git; compile `crates/phonecam-android-core` from source using `rustup` + `cargo-ndk` during the F-Droid build recipe.
2. Ensure Gradle builds cleanly offline after dependency download with no proprietary Maven repositories.
3. Add Fastlane metadata under `fastlane/metadata/android/en-US/`.

---

## 4. Community Launch Checklist

Run through this checklist before public announcement posts to maximize trust and star/contributor conversion:

### Pre-Launch Gates
- [ ] Persistent Android release keystore configured (`setup-android-signing.ps1 -ApplyGitHubSecrets`) and verified on a live release tag.
- [ ] SignPath.io (or Authenticode) Windows signing active, or clear SHA-256 verification instructions in release notes.
- [ ] Capture `assets/camwisp-desktop.png`, `assets/camwisp-android.png` and `assets/camwisp-android-camera.png` in English. Use the GPUI UI-only example and BlueStacks with the published APK. Keep pairing codes, addresses and personal data out of the frame.
- [ ] Short 15-second demo clip showing live 1080p60 USB streaming + Task Manager CPU/RSS sampled per [`docs/benchmarks.md`](benchmarks.md) + OBS Studio receiving `CamWisp Camera`.
- [ ] Populate real measured stopwatch glass-to-glass latency, CPU %, and RSS numbers following [`docs/benchmarks.md`](benchmarks.md).
- [ ] Tag 3–5 approachable issues as `good first issue` / `help wanted` (e.g. Linux `v4l2loopback` live testing, native OBS source plugin, macOS CoreMediaIO, DXVA2/D3D11VA hardware decode).

### Launch Channels (Ordered by Signal-to-Noise)
1. **Show HN (`news.ycombinator.com`)**
   - *Suggested title:* `Show HN: CamWisp – Open-source Android webcam in Rust + GPUI + C++ Win10/11 VCam`
   - *Comment angle:* Lead with the engineering story — single-process Rust + Zed's GPUI (zero Electron/Chromium bloat), TLS 1.3 + certificate pinning, 68-byte seqlock shared memory framebus, and why we wrote 100% open-source user-mode virtual cameras for both Windows 11 (`MFCreateVirtualCamera`) and Windows 10 (DirectShow COM) instead of unsigned kernel drivers.
2. **`r/rust` & *This Week in Rust***
   - Highlight production Windows GPUI usage, zero-allocation AVX2/SSE2 color conversion, tetrahedral 3D `.cube` LUTs, and Rust JNI (`phonecam-android-core`).
3. **`r/obs` & OBS Studio Forums (Resources)**
   - Focus on creator value: watermark-free 1080p60 / 4K@30 over USB or Wi-Fi, manual Camera2 controls (EV, Kelvin WB, Focus, Anti-Flicker), 3D `.cube` LUTs, and OLED blackout for long streams.
4. **`r/opensource`, `r/androidapps`, `r/selfhosted` & AlternativeTo.net**
   - Position transparently as a local-only, zero-telemetry open-source alternative to DroidCam, Iriun, and Camo (including honest notes on WinMM/VB-Cable audio and current Linux experimental status).
