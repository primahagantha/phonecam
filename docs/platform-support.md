# PhoneCam Platform Support & Roadmap

This document reflects the **verified current status** of each platform and output pipeline in PhoneCam, separating what works today from experimental work and future roadmap targets.

---

## 1. Platform Support Matrix

| Platform | Minimum Version | Architecture | Video Output Pipeline | Transport | Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Windows 11** | Build 22621 (22H2)+ | `x86_64` | Open-source C++17 Media Foundation Virtual Camera (`PhoneCamVirtualCamera.dll`, `MFCreateVirtualCamera`, 3.0s local staleness fail-safe) | USB (ADB) & Wi-Fi (TLS 1.3) | **Supported** |
| **Windows 10** | Build 17763 (1809)+ | `x86_64` | Open-source C++17 DirectShow User-Mode Virtual Camera (`PhoneCamDirectShowCam.dll`, YUY2/NV12/RGB24, 3.0s fail-safe) | USB (ADB) & Wi-Fi (TLS 1.3) | **Supported** |
| **Android** | Android 8.0 (API 26)+ | `arm64-v8a`, `armeabi-v7a`, `x86_64` | Camera2 API + Hardware `MediaCodec` H.264 | USB (ADB) & Wi-Fi (TLS 1.3) | **Supported** |
| **Linux** | Ubuntu 20.04+ / Debian 11+ / Fedora 38+ / Arch | `x86_64` | `v4l2loopback` NV12 `FrameWriter` (`VIDIOC_S_FMT` + software mirror/rotation + `write` to `/dev/video10`) | USB (ADB) & Wi-Fi (TLS 1.3) | **Experimental** (CI-compiled; live Linux hardware verification & audio/tray parity pending) |
| **macOS** | macOS 12.3 (Monterey)+ | `arm64`, `x86_64` | CoreMediaIO camera extension (core crates compile; no vcam/app release) | USB (ADB) & Wi-Fi | **Roadmap** |
| **iOS** | — | `arm64` | Native iOS capture client | — | **Roadmap** |

> **100% Open-Source Virtual Cameras:** Both the Windows 11 Media Foundation DLL (`native/virtual-camera/`) and Windows 10 DirectShow COM DLL (`native/directshow-camera/`) plus the shared 68-byte seqlock reader (`native/shared/`) are 100% open source in this repository. No prebuilt `.dll` or `.exe` binaries are tracked in Git — run `.\scripts\build-vcam.ps1` to compile `PhoneCamVirtualCamera.dll`, `PhoneCamDirectShowCam.dll`, and `phonecam-vcam-register.exe`, and `.\scripts\fetch-adb.ps1` to stage official Google ADB tools into `dist/unpacked/`.

---

## 2. Windows 10 & Windows 11 (`x86_64`) — Supported

### Requirements
- **OS**:
  - **Windows 11 Build `22621` (22H2)+ (`x86_64`)**: Uses `PhoneCamVirtualCamera.dll` (`MFCreateVirtualCamera`, user-mode, up to `4K@30` and `1080p@60` exposed on `KSCAMERAPROFILE_Legacy`).
  - **Windows 10 Build `17763` (1809)+ (`x86_64`)**: Uses `PhoneCamDirectShowCam.dll` (user-mode DirectShow COM filter supporting YUY2, NV12, and RGB24 — zero kernel driver).
- **GPU**: DirectX 11 / Direct3D 11 compatible GPU for GPUI hardware-accelerated preview rendering.
- **USB Mode**: Official Google `adb.exe`, `AdbWinApi.dll`, and `AdbWinUsbApi.dll` (staged via `scripts/fetch-adb.ps1`, pinned to `platform-tools_r36.0.1-win.zip` with SHA-256 verification). USB Debugging must be enabled on the Android device.
- **Firewall**: Inbound TCP `48721` (TLS 1.3) and UDP `48720` are needed for Wi-Fi pairing/streaming (configured automatically on `profile=private` by the NSIS installer).

### Building Native Virtual Cameras & Staging ADB
```powershell
# Compile PhoneCamVirtualCamera.dll, PhoneCamDirectShowCam.dll & phonecam-vcam-register.exe from native/ via CMake
.\scripts\build-vcam.ps1

# Run C++ unit & staleness fallback tests
ctest --test-dir target\vcam-build -C Release --output-on-failure

# Stage adb.exe, AdbWinApi.dll, AdbWinUsbApi.dll from local Android SDK or pinned Google platform-tools (SHA-256 verified)
.\scripts\fetch-adb.ps1
```

### Virtual Camera Registration (Auto-Detect Win11 / Win10)
The NSIS installer (`PhoneCam-Setup-<version>.exe`) registers the appropriate backend automatically. For the portable zip (`PhoneCam-<version>-windows-x64.zip`):
1. Run `phonecam-vcam-register.exe --register` from an **Administrator** terminal (or right-click `install-virtual-camera.bat` -> **Run as administrator**). On Windows 11 it registers Media Foundation (`PhoneCamVirtualCamera.dll`); on Windows 10 it automatically loads and registers DirectShow (`PhoneCamDirectShowCam.dll`). Pass `--directshow` to force DirectShow explicitly.
2. Verify registration at any time with:
   ```cmd
   phonecam-vcam-register.exe --status
   ```
3. Launch via `run-portable.bat` or `phonecam.exe`.
4. To unregister later, run `phonecam-vcam-register.exe --unregister` (or `uninstall-virtual-camera.bat`) as administrator.

---

## 3. Android (`arm64-v8a`, `armeabi-v7a`, `x86_64`) — Supported

The Android client (`apps/android`) uses Camera2 + hardware `MediaCodec` H.264 encoding paired with `phonecam-android-core` (Rust JNI) for framing and HMAC-SHA256 authentication.

### Target ABIs & Outputs (`apps/android/app/build.gradle.kts`)
- `arm64-v8a`: Modern 64-bit ARM devices (recommended).
- `armeabi-v7a`: Older 32-bit ARM devices.
- `x86_64`: Android emulators and ChromeOS.
- Universal APK (`PhoneCam.apk`): Bundles all three ABIs for sideloading.

### Build & Test Commands
```powershell
# Compile Rust JNI libraries (requires ANDROID_NDK_HOME and cargo-ndk)
.\scripts\build-android-core.ps1

# Run JVM unit tests, Android Lint, and build release APKs
cd apps\android
.\gradlew.bat test lint
.\gradlew.bat assembleRelease
```

---

## 4. Linux (`x86_64`) — Experimental

The Rust workspace including `phonecam-app` and `phonecam-ui` compiles on Ubuntu Linux in CI (`cargo check -p phonecam-app -p phonecam-ui`), and `scripts/setup-linux.sh` installs build dependencies (`vulkan`, `x11`/`wayland`, `alsa`, `adb`) and loads `v4l2loopback` at `/dev/video10`.

`crates/phonecam-framebus/src/writer.rs` (`#[cfg(target_os = "linux")]`) implements `v4l2loopback` output using `VIDIOC_S_FMT` (`V4L2_PIX_FMT_NV12`) and `libc::write` targeting `PHONECAM_V4L2_DEVICE` (defaulting to `/dev/video10`). Live end-to-end runtime verification on a physical Linux desktop with `v4l2loopback` loaded is still pending.

---

## 5. Audio Routing, macOS & iOS — Status & Roadmap

- **Windows Audio Routing (`waveOut` — Supported)**: `crates/phonecam-app/src/audio_out.rs` routes incoming 16-bit mono PCM (`48000 Hz` / `16000 Hz`, sample rate reported via `PhoneState.audioSampleRate`) through WinMM `waveOut` to a selected playback device (`"default"` or named devices such as VB-Audio Virtual Cable `"CABLE Input"`), while defaulting to `monitor_only` (VU meter only) to prevent speaker feedback.
- **Native Kernel Virtual Microphone Driver (Roadmap)**: An OS-level kernel virtual microphone capture driver (exposing a standalone Windows mic device without VB-Audio Virtual Cable) remains on the Roadmap.
- **macOS (`CoreMediaIO`)**: `phonecam-protocol`, `phonecam-core`, and `phonecam-media` compile and pass unit tests on macOS in CI, but no `CMIOExtensionProvider` virtual camera or packaged macOS app exists yet.
- **iOS**: Planned for a future release after Windows/Linux desktop stabilization.

---

## 6. PhoneCam vs. Microsoft Phone Link (Fair Scope Comparison)

Microsoft Phone Link provides a native Windows 11 camera bridge alongside deep OS continuity (SMS, calls, notifications, photo sync, and Android screen mirroring on supported devices) distributed through the **Microsoft Store** with zero extra driver installation on supported Windows 11 + *Link to Windows* builds. PhoneCam targets a different set of requirements:

| Dimension | **PhoneCam** | **Microsoft Phone Link** |
| :--- | :--- | :--- |
| **OS Continuity & Trust** | Webcam & audio bridge only (no SMS, calls, notifications, photo sync, or full screen mirroring). Distributed via GitHub Releases (binaries currently unsigned; SHA-256 checksums provided). | **Full Windows continuity** (SMS, notifications, calls, photo sync, screen mirroring on supported phones) + built-in Win11 camera bridge with **Microsoft Store trust** & zero third-party VCam install. |
| **Account & Privacy** | **100% open source (`MIT OR Apache-2.0`), offline-first, zero telemetry** — works over air-gapped USB ADB or local LAN over **TLS 1.3** with DPAPI-encrypted secrets. | **Requires a Microsoft account** and cloud-linked services; no air-gapped USB-only or strict offline LAN-only mode. |
| **OS & Device Support** | **Windows 10 (1809+) & Windows 11 (22H2+)** via open-source user-mode DirectShow & Media Foundation DLLs; **any Android 8.0+ (API 26+) device**. | Built-in camera bridge requires **Windows 11** + specific *Link to Windows* / Samsung / supported Android builds. |
| **Camera2 Pro & Local Studio FX** | **Manual EV, Kelvin WB, Manual Focus, 50/60 Hz Anti-Flicker, 60fps unlock, 3D `.cube` LUTs, One-Euro Auto-Framing, Virtual Background (opaque NV12 / ChromaKey), 2D landmark AR, Hand Gestures, 0-nit OLED Blackout**. | Basic auto-exposure webcam stream; no `.cube` LUTs, manual Camera2 controls, auto-framing, backgrounds, or OLED blackout. |
| **Audio Routing** | Streams 48 kHz / 16 kHz 16-bit PCM with 20-byte `PCMA` PTS sync + 16-LED VU meter via WinMM `waveOut` (requires **VB-Cable** for mic routing; native kernel virtual mic on roadmap). | System call audio integration built into Windows Phone Link. |
| **Mobile & Desktop Constraints** | H.264 decoding runs on CPU (`openh264`; D3D11VA probe-only), so 4K30/heavy Labs FX use noticeable CPU on older PCs (mitigated by `PureRustOnly` + `Eco Preview`). Android uses Foreground Service (`camera|microphone`) and thermal monitoring; 60fps constrained sessions lock Pro controls on some HALs. | Managed by Windows OS + preinstalled *Link to Windows* system services on supported devices. |
