<p align="center">
  <img src="assets/logo.png" alt="PhoneCam Studio Optical Lens Logo" width="112" height="112" />
</p>

<h1 align="center">PhoneCam</h1>

<p align="center">
  <strong>Free, 100% Open-Source Android Webcam for Windows 10/11 &amp; Android (officially supported); Linux experimental — Native Rust + GPUI Alternative to DroidCam, Iriun, Camo &amp; Microsoft Phone Link</strong>
</p>

<p align="center">
  Turn your Android phone into a low-latency PC webcam (up to <strong>1080p@60</strong> &amp; <strong>4K@30</strong>) over USB or Wi-Fi. Built as a <strong>single native Rust + GPUI binary</strong> (v1.6.0 release <code>phonecam.exe</code>: <code>12,861,440</code> bytes / <code>12.27 MB</code> + <code>51,712</code>-byte user-mode VCam DLLs) paired with a <strong>100% open-source C++17 user-mode virtual camera</strong> for both Windows 10 (DirectShow) and Windows 11 (Media Foundation) — encrypted end-to-end with <strong>TLS 1.3</strong>, zero 480p paywalls, zero watermarks, and zero telemetry.
</p>

<p align="center">
  <a href="https://primahagantha.github.io/phonecam/"><img src="https://img.shields.io/badge/Website-primahagantha.github.io-3B82F6.svg" alt="Website" /></a>
  <a href="https://primahagantha.github.io/phonecam/docs.html"><img src="https://img.shields.io/badge/Docs-Complete%20Guide-06B6D4.svg" alt="Documentation" /></a>
  <a href="https://github.com/primahagantha/phonecam/actions/workflows/ci.yml"><img src="https://github.com/primahagantha/phonecam/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/primahagantha/phonecam/releases"><img src="https://img.shields.io/badge/release-v1.6.4-blue.svg" alt="Release v1.6.4" /></a>
  <a href="packaging/obtainium.json"><img src="https://img.shields.io/badge/Android-Obtainium-3DDC84.svg?logo=android&logoColor=white" alt="Get Android APK via Obtainium" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License" /></a>
  <img src="https://img.shields.io/badge/transport-TLS%201.3%20%2B%20DPAPI-0EA5E9.svg" alt="TLS 1.3 + DPAPI" />
  <img src="https://img.shields.io/badge/telemetry-zero-10B981.svg" alt="Zero Telemetry" />
  <img src="https://img.shields.io/badge/platform-Win%2010%20%7C%20Win%2011%20%7C%20Linux%20(exp)%20%7C%20Android%208%2B-lightgrey.svg" alt="Platforms" />
  <img src="https://img.shields.io/badge/rust-1.85%2B-orange.svg" alt="Rust 1.85+" />
</p>

<p align="center">
  <img src="assets/hero-showcase.png" alt="PhoneCam Studio — Android phone connected over USB feeding a clean 16:9 desktop webcam preview" width="900" />
</p>

<p align="center">
  <img src="assets/optics-compare.png" alt="PhoneCam Studio 3D LUT and Portrait Bokeh split comparison (Raw vs Warm Studio + Bokeh)" width="900" />
</p>

---

## Why Developers & Creators Choose PhoneCam

Most Android-to-PC webcam apps lock 1080p/60fps behind subscriptions, stamp watermarks on free streams, bundle heavy Electron runtimes, or install closed-source kernel drivers. PhoneCam is built around two core engineering choices:

1. **Single-Process Native Rust + GPUI (one `12.27 MB` `phonecam.exe` binary; full metrics below)**
   - One native executable (`phonecam.exe`) with `lto = "thin"`, hardware-accelerated DirectX 11 UI powered by Zed's GPUI, bundled **Inter** & **JetBrains Mono** fonts, and zero Electron/Chromium/background-daemon bloat.
   - Single in-process `openh264` decode with AVX2/SSE2 SIMD color conversion feeds both the live GPUI preview and the virtual camera simultaneously — zero double-decoding, zero preview/output drift.
2. **100% Open-Source Windows 10 & 11 User-Mode Virtual Camera (`C++17` + 68-Byte Seqlock)**
   - Full C++17 source in [`native/`](native/) with zero closed-source `.dll` blobs and zero kernel drivers (zero BSOD risk):
     - **Windows 11 (`22H2+`)**: User-mode Media Foundation (`MFCreateVirtualCamera`) in `PhoneCamVirtualCamera.dll` supporting up to `4K@30` and `1080p@60` on the standard Legacy profile (visible directly in OBS, Zoom, Discord, Teams, Google Meet, Chrome/Edge).
     - **Windows 10 (`1809+`)**: User-mode DirectShow COM source filter in `PhoneCamDirectShowCam.dll` (YUY2, NV12, RGB24) — automatically selected by `phonecam-vcam-register.exe` on Windows 10!
   - Lock-free 68-byte packed seqlock shared memory (`C:\ProgramData\PhoneCam\framebuffer-v2.bin`) with a 3-second fail-safe disconnect slate so your camera never vanishes mid-call.

---

## Quick Start (Windows 10 / 11 + Android)

### 1. Install PhoneCam Desktop (Windows 10 1809+ or Windows 11 x64)
Download from [GitHub Releases](https://github.com/primahagantha/phonecam/releases). WinGet/Scoop manifests are staged in [`packaging/`](packaging/) with verified v1.6.1 SHA-256 checksums, but those packages are **not yet live in the WinGet/Scoop registries** — install from GitHub Releases for now (see [`docs/DISTRIBUTION.md`](docs/DISTRIBUTION.md)):
- **Installer (`PhoneCam-Setup-<version>.exe`)**: installs `phonecam.exe`, both user-mode virtual cameras (`PhoneCamVirtualCamera.dll` + `PhoneCamDirectShowCam.dll`), `adb.exe`, and `PhoneCam.apk`, auto-registers the right virtual camera for Windows 10 or Windows 11, and configures local Windows Firewall rules (`TCP 48721`, `UDP 48720`).
- **Portable Zip (`PhoneCam-<version>-windows-x64.zip`)**: extract, run `phonecam-vcam-register.exe --register` (or right-click `install-virtual-camera.bat` -> **Run as administrator**), then launch `phonecam.exe`.

### 2. Install PhoneCam Android (`PhoneCam.apk`, Android 8.0 / API 26+)
- **Obtainium (Recommended for automatic updates)**: import [`packaging/obtainium.json`](packaging/obtainium.json) in [Obtainium](https://github.com/ImranR98/Obtainium) or add `https://github.com/primahagantha/phonecam` directly — Obtainium automatically picks your phone's exact ABI (`arm64-v8a`, `armeabi-v7a`, `x86_64`).
- **GitHub Releases**: sideload `PhoneCam.apk` (universal) or your device's ABI APK from [GitHub Releases](https://github.com/primahagantha/phonecam/releases).
- **One-Click USB Install**: plug in your phone via USB with **USB Debugging** enabled and click **Install app on phone** inside the desktop Setup tab.

### 3. Connect & Go Live
- **USB (lowest jitter, zero Wi-Fi needed)**: plug in a USB data cable — PhoneCam automatically bridges `adb reverse tcp:48721 tcp:48721`.
- **Wi-Fi (zero cables)**: keep PC and phone on the same LAN and scan the desktop QR code from the Android app.
- Select **PhoneCam Camera** in **OBS Studio, Zoom, Discord, Microsoft Teams, Google Meet**, or any WebRTC browser app.

---

## Key Features (Code-Verified)

- **Decoupled Resolution & Frame Rate (Up to 4K@30 & 1080p@60)**: Pick Resolution (`Auto`, `4K`, `1440p`, `1080p`, `720p`, `480p`) and Frame Rate (`Auto`, `24`, `30`, `60 fps`) independently from either Desktop or Android. Camera2 probes per-size maximum FPS (`StreamConfigurationMap` + High-Speed sessions) and reports honest fallback notices if a lens caps a resolution to 30 fps or locks manual Pro controls during constrained 60 fps sessions. *(Caveat: H.264 decoding runs on CPU via `openh264`—`D3D11VA` is capability-probe-only—so 4K@30 and heavy 1080p Labs effects benefit from a multi-core CPU; use Eco Preview or `PureRustOnly` on lower-end laptops.)*
- **Manual Pro Camera2 Controls, OLED Blackout & Mobile Constraints**: Switch physical lenses (`0.5x`, `1.0x`, `3.0x`, `Front`) and adjust Exposure EV, White Balance Kelvin, Manual Focus diopter, `50Hz`/`60Hz`/`Auto` Anti-Flicker, rotation/mirror, and true `#000000` (0-nit) burn-in-safe OLED blackout mode live without dropping the stream. Android streams inside a Foreground Service (`foregroundServiceType="camera|microphone"`) with `PowerManager` thermal monitoring (`moderate`/`severe`/`critical` alerts drive automatic adaptive bitrate step-down; aggressive OEM battery savers may require battery exemption).
- **Real 3D `.cube` Color LUTs & Studio Vignette**: Zero-allocation tetrahedral `17×17×17` 3D LUT engine supporting 5 built-in presets (`Natural`, `Warm Studio`, `Cool Corporate`, `Vibrant Streamer`, `Monochrome`), custom DaVinci Resolve / OBS `.cube` files with continuous strength blending (`0–100%`), and an optional **Studio Vignette** (`vignette_enabled = false` by default).
- **Local Vision, Virtual Backgrounds, 2D AR Overlays & Eco Controls (All Off by Default)**:
  - **One-Euro Auto-Framing & Multi-Face Group Framing**: Smooth PTZ crop (`OneEuroFilter`) with optional `group_framing` (off by default) and `zoom_override` reset when the subject exits.
  - **Virtual Background & Bokeh (`BackgroundMode` + `SegFailurePolicy`)**: Supports `Blur`, `Solid` (*Studio Dark*), `ChromaKey` (*Green Key* `#00B140` for downstream OBS/Zoom chroma keying), and cached custom `Image` backdrops. **Honesty note:** Windows Virtual Camera (`framebuffer-v2.bin`) outputs **opaque NV12**—there is **no** alpha transparency channel exported; `Solid`/`ChromaKey`/`Image` require an active `selfie_segmenter` ONNX matte (`Convenience` passes the raw feed through when unsegmented, while `PrivacySafe` fills a solid dark slate `#18181B`).
  - **Lightweight 2D Landmark AR Overlays (`ArOverlayMode`)**: `StudioGlasses`, `PrivacyVisor`, and `FramingBadge` (`Off` by default) are **2D SDF overlays** anchored to YuNet's 5 facial landmarks (not a 3D face mesh) and hide cleanly when landmarks are absent.
  - **Low-End Compute & Eco Preview (`VisionComputeMode`, `preview_eco_mode`)**: `phonecam-media` compiles the `ort` crate (`load-dynamic`, telemetry disabled) and discovers `onnxruntime.dll` + optional YuNet/SelfieSeg models dynamically (`FastCpuFallback` pure-Rust CV runs when absent). Switch between `PureRustOnly` (0% GPU / zero ONNX), `CpuOnly` (ONNX CPU default), and `AutoDirectMl` (DirectML GPU), cap AI at `15`/`30 fps`, or toggle **Eco Preview** (`<=960p @ 30fps` window preview while keeping Virtual Camera output native).
  - **Experimental Hand Gestures & Personal Calibration**: Opt-in (`settings.hand_gestures = false` default) with `CoreThree` (✋ Lock, ✌ 2.0x Zoom, 🤙 Reset) or `AllSix` mode, plus local 5-sample **Personal Calibration** (`GesturePrototypeBank` in `%APPDATA%\PhoneCam\gesture_prototypes.json`). No OpenCV.
- **Audio Monitor, PTS A/V Sync & WinMM `waveOut` / VB-Cable Routing (Transparent Scope)**: Streams uncompressed 16-bit PCM (`48 kHz` / `16 kHz`) with 20-byte `PCMA` `pts_us` timestamps over `ChannelRole::Audio = 3` to a 16-segment logarithmic dBFS LED VU meter, applies adaptive jitter/drift A/V sync compensation (`SyncEstimator`), and routes via WinMM `waveOut` to **VB-Audio Virtual Cable (`CABLE Input`)** or Windows playback devices (defaults to Monitor Only to prevent feedback). *A native Windows kernel virtual microphone driver remains on the roadmap.*
- **Zero Telemetry & Cryptographic Local Pairing**: Works 100% offline on air-gapped LANs or USB over **TLS 1.3** (`TLSv1.3` only, ECDSA P-256 `tlsCertSha256` pinning). Pairing uses a 128-bit single-use QR token (5-minute TTL), Windows DPAPI-encrypted 256-bit device secrets (`%APPDATA%\PhoneCam\devices.json`), `HMAC-SHA256`, strictly monotonic `u64` replay nonces, hex-secret log redaction, and an opt-in GitHub Release update checker.

---

## Benchmarks & Comparison

<p align="center">
  <img src="assets/benchmarks-v1.6.4.svg" alt="PhoneCam v1.6.4 measured single-threaded CPU benchmarks against the 16.67 ms 60 fps frame budget" width="900" />
</p>

### Architecture & Feature Comparison

| Capability | **PhoneCam** | DroidCam | Iriun | Camo | scrcpy |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **100% Open Source (incl. VCam)** | **Yes (MIT / Apache-2.0)** | Partial (proprietary driver/client) | No | No | Yes (Apache-2.0) |
| **Windows 10 & 11 User-Mode VCam** | **Win10 DirectShow + Win11 MF** | Kernel / OBS plugin | Closed driver | Closed driver | V4L2 Linux only |
| **Watermark-Free & No Resolution Paywall** | **Always (up to 1080p60 / 4K30)** | 480p free; HD/60fps paid | Paid for unwatermarked HD | 720p free; 1080p/4K paid | Always (CLI) |
| **Desktop Footprint** | **`phonecam.exe` 12.27 MB · VCam DLLs 51,712 B · Live RAM: 111.3–112.1 MB WorkingSet** | Native / OBS plugin | Light native | Heavy desktop studio | Minimal CLI |
| **Manual Camera2 & 3D `.cube` LUTs** | **EV, WB, Focus, Anti-Flicker, `.cube` LUTs** | Pro / limited | Limited | Pro tier | CLI flags only |
| **Audio Routing** | **VU Meter + WinMM `waveOut` / VB-Cable** | Built-in virtual mic | Built-in virtual mic | Built-in virtual mic | Audio forwarding |
| **Telemetry / Account Required** | **Zero (offline-first)** | Ads on free tier | Free tier ads | Account / telemetry | Zero |

### PhoneCam vs. Microsoft Phone Link (Windows 11 Built-In)

Windows 11 includes a built-in camera bridge inside **Microsoft Phone Link** (via *Link to Windows* on supported Android devices). Both solve different problems cleanly:

| Dimension | **PhoneCam** | **Microsoft Phone Link** |
| :--- | :--- | :--- |
| **Where it shines** | Dedicated, air-gapped, studio-control webcam with Camera2 manual controls, `.cube` LUTs, local Labs FX, and Win10 + Win11 support | **Native Windows continuity**: SMS, notifications, calls, photo sync, and Android screen mirroring (supported devices), plus a zero-extra-driver Win11 camera bridge distributed via the **Microsoft Store** |
| **Account, Store Trust & Privacy** | **100% FOSS (`MIT / Apache-2.0`), offline-first, zero telemetry** — works over air-gapped USB ADB or LAN with TLS 1.3 + DPAPI (currently unsigned GitHub releases; SHA-256 verified) | **Signed Microsoft Store app**; **requires a Microsoft account** and cloud-linked services (no air-gapped USB-only or strict LAN-only mode) |
| **OS & Device Support** | **Windows 10 (1809+) & Windows 11 (22H2+)** via user-mode DirectShow + Media Foundation DLLs; **any Android 8.0+ (API 26+) device** | Built-in camera bridge requires **Windows 11** + specific *Link to Windows* / Samsung / supported Android builds |
| **Camera2 Pro & Studio FX** | **Manual EV, Kelvin WB, Focus, Anti-Flicker, 60fps unlock, 3D `.cube` LUTs, One-Euro Auto-Framing, Virtual Background (opaque NV12 / ChromaKey), 2D landmark AR, Hand Gestures, OLED Blackout** | Basic auto-exposure webcam stream; no `.cube` LUTs, manual Camera2 controls, auto-framing, backgrounds, or OLED blackout |
| **Continuity, CPU & Audio Trade-offs** | *No SMS/calls/notifications/screen mirroring*; `openh264` CPU decode (4K30/1080p bokeh need CPU headroom); audio routes via WinMM `waveOut` + **VB-Cable** for virtual mic (native kernel mic on roadmap) | Full SMS, call handling, notifications, and system call audio built in |

### Runtime & Footprint Metrics

| Metric | Value | Status / Notes |
| :--- | :--- | :--- |
| **Release `phonecam.exe` Size (v1.6.0)** | **`12,861,440` bytes (`12.27 MB`)** | `target\release\phonecam.exe` (`cargo build --release -p phonecam-app`) |
| **User-Mode VCam DLLs (v1.6.0)** | **`51,712` bytes (`0.05 MB`) each** | `PhoneCamVirtualCamera.dll`, `PhoneCamDirectShowCam.dll`, `phonecam-vcam-register.exe` |
| **GitHub Release Packages (v1.6.0)** | Installer **`18,096,680` B (`17.26 MB`)** · Portable ZIP **`18,286,847` B (`17.44 MB`)** · Android Universal APK **`3,994,054` B (`3.81 MB`)** (`arm64-v8a` **`2,677,794` B**) | `gh release view v1.6.0 --json assets` |
| **Live Desktop Memory (WorkingSet / Private)** | **`111.31–111.37 MB`** WS (`148.34–148.35 MB` Private) at 720p30 · **`111.92–112.05 MB`** WS (`146.52–146.61 MB` Private) at 1080p60+FX+Audio | Measured live on `phonecam.exe` streaming over USB ADB TLS 1.3 (`Get-Process phonecam`) |
| **`publish_bench` (`--release`, 200 iters)** | **1080p NV12+BGRA `0.83 ms/frame`** · **720p→1080p reuse `4.75 ms/frame`** · **LUT (1.0) `5.68 ms/frame`** · **`bgra_to_nv12` `0.76 ms/frame`** | Measured on v1.6.0 (`cargo run --release -p phonecam-media --example publish_bench`); see [docs/benchmarks.md](docs/benchmarks.md) for dev baseline &amp; sub-steps |
| **Shared Memory Framebus Header** | **68 bytes packed** | Verified `#[repr(C, packed)]` lock-free seqlock (`framebuffer-v2.bin`); MF probe delivered 5 NV12 frames (`3,110,400` B each) |
| **Transport Buffer Tuning** | **`TCP_NODELAY` · 1 MiB `SO_RCVBUF`** | Verified in `phonecam-core`; 3-packet bounded ingest queue with drop-to-latest-IDR catch-up |
| **Live Host CPU &amp; HUD Latency (720p30)** | **`~2.48%`** of 16-thread CPU (`1.984s` / `5s`) · **`29.8 fps`** · **`3 ms` HUD latency** | Measured on live USB ADB TLS 1.3 stream; physical dual-clock stopwatch glass-to-glass photo rig not yet run |
| **v1.6.4 Measured `--release` Microbenches** | `publish_bench`: 1080p NV12 `0.20 ms` · NV12+BGRA `1.60 ms` · `bgra_to_nv12` `0.88 ms` · `LUT (1.0)` `8.25 ms` · `720p→1080p reuse` `5.79 ms` · `vision_bench`: `FaceDetector` `0.315 ms` · `Gesture CoreThree` `0.302 ms` · `LUT WarmStudio` `6.440 ms` · `AutoFraming 1.5×` `9.176 ms` · `PortraitBokeh+Matte` `51.906 ms` (`p50`) | Single-threaded CPU release run (200 iters); 4×4 box-filter matte + chroma gate + despill enabled. Physical dual-clock glass-to-glass stopwatch rig not yet run. |

---

## Platform Support

| Platform | Status | Implementation |
| :--- | :--- | :--- |
| **Windows 11 (`22H2 / Build 22621+` x64)** | **Supported** | GPUI (DirectX 11) + `openh264` + open-source C++17 Media Foundation VCam (`PhoneCamVirtualCamera.dll`, `MFCreateVirtualCamera`) + WinMM `waveOut`. |
| **Windows 10 (`1809 / Build 17763+` x64)** | **Supported** | GPUI (DirectX 11) + `openh264` + open-source C++17 DirectShow user-mode VCam (`PhoneCamDirectShowCam.dll`, YUY2/NV12/RGB24) + WinMM `waveOut`. |
| **Android (`8.0 / API 26+`)** | **Supported** | Kotlin + Jetpack Compose + Camera2 + hardware `MediaCodec` H.264 + `phonecam-android-core` Rust JNI (`arm64-v8a`, `armeabi-v7a`, `x86_64`). |
| **Linux (`v4l2loopback`, x64)** | **Experimental (not officially supported)** | CI-compiled; `phonecam-framebus` writes NV12 (with software mirror/rotation) to `/dev/video10` (`PHONECAM_V4L2_DEVICE`). Live hardware validation, audio output, and tray parity are still in progress — PRs welcome! |
| **macOS / iOS** | **Roadmap (not supported yet)** | Core Rust crates compile on macOS CI; CoreMediaIO camera extension and iOS client are planned (per docs/platform-support.md). See [docs/platform-support.md](docs/platform-support.md). |

---

## Architecture at a Glance

```text
Android (Camera2 + MediaCodec H.264 + AudioRecord PCM)
   └──► TCP 48721 (Wi-Fi LAN or USB adb reverse, TLS 1.3, TCP_NODELAY)
           └──► phonecam.exe (Single Native Rust + GPUI Process)
                   ├── openh264 Single In-Process CPU Decode (BT.709 HD / BT.601 SD)
                   ├── Opaque NV12 (direct or SIMD Labs FX) ──► 68B Seqlock SHM ──┬─► PhoneCamVirtualCamera.dll (Win11 MF)
                   │                                                              └─► PhoneCamDirectShowCam.dll (Win10 DirectShow)
                   ├── Premultiplied BGRA ──► GPUI DirectX 11 Preview (Optional Eco <=960p30)
                   └── 16-bit PCM (20B PCMA PTS) ──► 16-Segment dBFS VU Meter + Windows waveOut (VB-Cable / Speakers)
```

All components — Rust workspace (`crates/`), C++17 Windows 10/11 virtual cameras (`native/`), and Android client (`apps/android/`) — are 100% open source with zero prebuilt `.dll`/`.exe` binaries tracked in Git. See [docs/architecture.md](docs/architecture.md) for full details.

---

## Building from Source

### Prerequisites
- **Rust** `1.85+` (stable)
- **Windows 10/11 x64**: MSVC Build Tools (C++17), CMake `3.20+`, Windows 11 SDK `10.0.26100+` (`mfvirtualcamera.h` & DirectShow SDK headers), and [NSIS](https://nsis.sourceforge.io/) (optional, for installer packaging)
- **Android**: JDK 17, Android SDK (API 34), Android NDK + `cargo-ndk` (if rebuilding `.so` JNI libraries)

### Desktop & Open-Source Virtual Cameras (Windows)
```powershell
# 1. Compile Win11 MF + Win10 DirectShow Virtual Camera DLLs & registrar into dist/unpacked/
.\scripts\build-vcam.ps1

# 2. Fetch/stage official Google ADB tools (adb.exe, AdbWinApi.dll, AdbWinUsbApi.dll)
.\scripts\fetch-adb.ps1

# 3. Verify, test, and launch the desktop app
cargo check --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p phonecam-app
```

### Android App & JNI Core
```powershell
# Optional: rebuild Rust JNI .so libraries for arm64-v8a, armeabi-v7a, x86_64
.\scripts\build-android-core.ps1

# Optional: configure a persistent release keystore outside the repo
.\scripts\setup-android-signing.ps1

# Run JVM unit tests and build release APKs
cd apps\android
.\gradlew.bat test
.\gradlew.bat assembleRelease
```

---

## Frequently Asked Questions (FAQ)

<details>
<summary><strong>Does PhoneCam work on Windows 10, or only Windows 11?</strong></summary>
Both! On Windows 11 (22H2+), PhoneCam registers its open-source Media Foundation virtual camera (<code>PhoneCamVirtualCamera.dll</code>). On Windows 10 (1809+), <code>phonecam-vcam-register.exe</code> automatically detects the OS and registers our open-source user-mode DirectShow virtual camera (<code>PhoneCamDirectShowCam.dll</code>) with zero kernel drivers.
</details>

<details>
<summary><strong>How do I use my Android phone as a 1080p60 or 4K webcam without a watermark?</strong></summary>
Install PhoneCam Desktop on Windows 10/11 and PhoneCam APK on Android, connect via USB or Wi-Fi, open the <strong>Camera</strong> tab, and pick your Resolution and Frame Rate independently (such as <code>1080p</code> + <code>60 fps</code> or <code>4K</code> + <code>30 fps</code>). Every mode your phone's Camera2 sensor supports is unlocked with zero watermarks or subscriptions.
</details>

<details>
<summary><strong>Does PhoneCam work with OBS Studio, Zoom, Discord, Microsoft Teams, and Google Meet?</strong></summary>
Yes. Once the virtual camera is registered (automatic in the installer, or via <code>phonecam-vcam-register.exe --register</code> as Administrator), <strong>PhoneCam Camera</strong> appears as a standard camera device in OBS, Zoom, Discord, Teams, Google Meet, Chrome, Edge, and Firefox.
</details>

<details>
<summary><strong>Can I use PhoneCam over USB with no Wi-Fi or internet connection?</strong></summary>
Yes. PhoneCam is offline-first and requires zero internet access. Enable <strong>USB Debugging</strong> on Android and connect a USB data cable; PhoneCam automatically forwards <code>adb reverse tcp:48721 tcp:48721</code> for jitter-free wired video and audio.
</details>

<details>
<summary><strong>How do I use my Android phone's microphone in Zoom, Discord, or OBS?</strong></summary>
PhoneCam streams uncompressed 48 kHz / 16 kHz PCM audio from your phone. Open the <strong>Output</strong> tab, install <a href="https://vb-audio.com/Cable/">VB-Audio Virtual Cable</a>, select <code>CABLE Input</code> as PhoneCam's audio output device, and pick <code>CABLE Output</code> as your microphone in OBS, Zoom, or Discord. (A native virtual mic driver is on the roadmap.)
</details>

<details>
<summary><strong>Does PhoneCam collect analytics or send video to any cloud server?</strong></summary>
Never. All H.264 decoding, 3D LUT color grading, auto-framing, portrait blur, and virtual camera streaming execute 100% locally on your LAN or USB cable. Even the built-in GitHub Release update checker only makes an HTTPS request to <code>api.github.com</code> when you explicitly click <strong>Check for Updates</strong>.
</details>

---

## Documentation & Troubleshooting

- **Docs**: [Architecture](docs/architecture.md) · [Platform Support](docs/platform-support.md) · [Pro & Labs Features](docs/pro-features.md) · [Benchmarks](docs/benchmarks.md) · [Motion Ad Script](docs/motion-ad-script.md) · [v1.6.1 Plan](docs/v1.6.1-plan.md) · [Distribution & Signing](docs/DISTRIBUTION.md) · [Changelog](CHANGELOG.md)
- **Wi-Fi discovery fails**: Ensure PC and phone share the same subnet (guest Wi-Fi / client isolation blocks UDP `48720` and TCP `48721`), allow `phonecam.exe` on Private networks in Windows Firewall, or scan the QR code directly.
- **USB not detected**: Enable **Developer options -> USB debugging** on Android and accept the RSA authorization prompt on the phone screen.
- **Camera missing in Zoom/OBS/Discord**: Run `phonecam-vcam-register.exe --status` from an Administrator terminal (or run `phonecam-vcam-register.exe --register` to auto-register the Windows 11 MF or Windows 10 DirectShow backend).
- **Port conflict (`48721`)**: Override the listening port via `$env:PHONECAM_PORT = "48791"`.

---

## Contributing & License

Contributions, bug reports, and platform PRs are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md), [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md), and [CHANGELOG.md](CHANGELOG.md). Commits follow [Conventional Commits](https://www.conventionalcommits.org/).

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option (see [LICENSE](LICENSE)).
