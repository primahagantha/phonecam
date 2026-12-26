# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [1.6.7] — Local candidate

- Choose Android, a compatible Windows webcam or NVIDIA Broadcast in one desktop window. Pause output independently, hide the panel with Ctrl+B and toggle full-screen video with F11 or Esc.
- Added accent and font preferences, About, optional startup checks and verified Windows installer downloads. USB monitoring now requires opt-in, including after upgrading. Android platform tools are optional in Setup.
- Studio 10 is the default gesture set for new profiles. Gesture recognition stays off until enabled. Desktop zoom keeps the uncropped input for hand detection. Four new poses require hand landmarks. The Android autofocus gesture requests automatic focus on supported lenses.
- Added five face accessories, opacity control and reduced alternating matte edge noise. The Windows camera path is experimental and requires Media Foundation NV12.
- Validated using fixtures. Physical cameras, NVIDIA Broadcast, Android autofocus convergence, live calls, gesture accuracy across users and installer upgrade behavior still need hardware checks. The UI simulator is excluded from packages.

## [1.6.6]

- Windows recognizes CamWisp Camera when Media Foundation omits the transform ID. Output now distinguishes delayed detection from a missing registration.
- Windows shortcuts and Installed Apps use a dedicated CamWisp icon. Quit the app from the tray before upgrading.
- Conflicting hand commands cancel pending gestures. Short face occlusions hold framing without carrying over focus or decorative landmarks. Background masks respond to consistent edge motion even at similar brightness.
- Vision checks used synthetic frames. Real call quality, physical lens behavior, USB upgrades, cross-session access and accessibility testing remain open.

## [1.6.5] — Live Score

- PhoneCam becomes CamWisp. The desktop executable is `camwisp.exe` and the Windows device is **CamWisp Camera**. Existing Android package identity, data directories and download filenames are retained.
- QR pairing now requires desktop approval. Automatic APK upgrades check the bundled package and never uninstall the app on failure.
- Face focus can operate independently of framing. Hand calibration stages five samples. Finger pointer pauses gesture commands. Halo, Cat ears and Focus frame use local landmarks.
- New profiles cover video when the segmentation mask expires. The desktop distinguishes an active cutout from a visible room.
- Camera output requires a committed frame. Frame sharing restricts file access to the owner, privileged accounts and LocalService. Other processes under the owner account can still access frames.
- Vision remains experimental. Physical-device performance, multi-session use and compatibility across call apps are pending verification.

## [1.6.4] - 2026-12-20 — "Nice Score"

### Security
- **Framebus ACL & Reparse-Point Hardening (`phonecam-framebus`, `native/shared`, `scripts/installer.nsi`)**:
  - Removed `AU` (Authenticated Users) read access from `BUFFER_SDDL` and `BUFFER_DIR_SDDL` across Rust and C++ so other local Windows accounts cannot read live webcam frames.
  - Added `FILE_FLAG_OPEN_REPARSE_POINT`, reparse-point checks, RAII handle guards, and handle-based `SetKernelObjectSecurity` to prevent symlink/junction DACL overwrites during elevated registration.
- **Protocol, Pairing, TLS & Log Redaction Hardening (`phonecam-protocol`, `phonecam-core`, `phonecam-app`, `apps/android`)**:
  - Dropped the unused `"tls12"` feature from `rustls` in workspace `Cargo.toml` (TLS 1.3 only at both compile time and runtime).
  - Removed `pairedDeviceIds` from serialized UDP `DesktopBeacon` payloads, enforced `tlsCertSha256` on `QrPayload::is_well_formed()`, and guarded `PairRequest` against unauthenticated nonce-poisoning DoS.
  - Routed `DynamicConsoleWriter` through `protocol::redact()`, made hex redaction case-insensitive, guarded DPAPI `from_raw_parts` against null/empty buffers, disabled default CWD `adb.exe` and registrar lookups (gated behind `PHONECAM_ALLOW_CWD_ADB=1` / `PHONECAM_ALLOW_CWD_VCAM=1`), disabled `android:usesCleartextTraffic` in release manifest, and added SHA-256 re-verification in `scripts/fetch-ml-models.ps1`.
- **Legal & Privacy Notices (`THIRD-PARTY-NOTICES.md`, `SECURITY.md`, `scripts/gesture_eval/`)**:
  - Added OpenH264 source-build H.264 patent notice clarification, updated `SECURITY.md` SDDL and Android backup rules, and removed hardcoded personal paths from all 7 scripts under `scripts/gesture_eval/`.

### Fixed
- **Virtual Camera Disconnect Busy-Spin & Seqlock Compliance (`native/virtual-camera`, `native/directshow-camera`, `native/shared`)**:
  - Fixed non-live/disconnect pacing busy-spin in both Media Foundation and DirectShow cameras by tracking delivered non-live frame indices and enforcing `frameDur` pacing.
  - Updated C++ `FrameWriter::Open()` to keep `seq` odd on reopen without resetting `seq = 0`, `readers`, `mirror`, `rotation`, or `frameIndex`, added `mutex_` locking in `PHONECAM_SOURCE_ATTR_FWD`, broke the `Source <-> Stream` COM refcount cycle, serialized `VcamLog` writes, made `LastError()` `thread_local`, added `ComInitGuard` in `phonecam-vcam-register.exe`, and used `MFVirtualCameraAccess_AllUsers` when elevated.
- **Desktop Runtime, Audio, UI & Accessibility (`phonecam-app`, `phonecam-ui`)**:
  - Closed the audio socket on incomplete/corrupt `PCMA` frames instead of `continue;` desync, dropped the unused `state.lock()` held across Win32 syscalls and UDP sends in `broadcast_beacon()`, and narrowed `"not found"` error rewriting so local audio/file errors are no longer reported as Android app launch errors.
  - Updated `DecoderFailed`/`DecoderUnsupported` copy to match single-decode reality, fixed the `ThumbsUp` HUD chip label (`Toggle zoom 1.0x / 2.0x`), and added `"prefs-preview-eco"` to the Preferences modal Tab focus trap.
- **Android Lifecycle, Concurrency & JNI (`apps/android`, `phonecam-android-core`)**:
  - Synchronized `DiscoveryClient` maps, bounded `ERROR_CAMERA_IN_USE` retries, serialized `CameraStreamService` teardown, added panic guards across JNI entry points, and tightened `scripts/installer.nsi` (`SetRegView 64`, exit-code checks, `$COMMONPROGRAMDATA`, `.sha256` cleanup) and `scripts/setup-linux.sh` (`0660`).

### Added
- **Protocol Foundations for Smart Face AF/AE & PLI Recovery (`phonecam-protocol`, `apps/android`)**:
  - Added `DesktopToPhone::SetFocusRegion` (with `auto_ae` flag) and `DesktopToPhone::RequestKeyframe` wire messages on both Rust and Kotlin, wired with Android `CONTROL_AF_REGIONS`/`CONTROL_AE_REGIONS` and new unit tests (`ControlMessagesV164Test`, `DiscoveryRateLimiterTest`).
- **Website & Visual Showcase Refresh (`assets/`, `website/`, `README.md`)**:
  - Replaced legacy demo captures with studio-grade `assets/hero-showcase.png`, `assets/optics-compare.png`, and real measured SVG benchmark charts (`--release` data).

---

## [1.6.3] - 2026-12-18

### Fixed
- **Desktop UI Rail Layout (`phonecam-ui`)**:
  - Prevented rail rows from collapsing to min-content width (`c69a624`).

---

## [1.6.2] - 2026-12-16 — Framebus ACL Fix, Hand Gesture Overhaul & UI Polish

### Fixed
- **Virtual Camera Framebus `Access is denied` & Log Flood (`phonecam-framebus`, `phonecam-app`, `native/windows`, `scripts/installer.nsi`)**:
  - Updated `BUFFER_SDDL` and `open_or_recover_file` / `apply_sddl_acl` so unelevated interactive desktop runs (`IU`) retain read/write access even when `C:\ProgramData\PhoneCam\framebuffer-v2.bin` was created by an elevated installer/registration session, while preserving `AU` read-only and `LS` reader count updates.
  - Added `FramebusOpenState` retry/warning rate-limiting (`2_000 ms` retry interval, `60_000 ms` repeat warning interval) in `crates/phonecam-app/src/runtime.rs` to eliminate ~35 ms warning log floods and surface actionable recovery guidance.
- **Hand Gesture Detection Reliability (`phonecam-media`, `scripts/fetch-ml-models.ps1`)**:
  - Integrated lazy-loaded FP32 MediaPipe Palm Detection (`palm_detection_mediapipe_2023feb.onnx`) and 21-Keypoint Hand Pose (`handpose_estimation_mediapipe_2023feb.onnx`) ONNX models with an embedded 8 KB `34->48->7` Keypoint MLP (`CoreThree` / `AllSix` modes, YuNet mouth-landmark proximity guard, zero-alloc hot-path buffers, CPU-friendly `CpuOnly` execution).
  - Fixed pure-Rust `GestureDetector` fallback `CLF_BIAS` dominance so bare faces, forearms, and walls no longer false-trigger `ThumbsUp`.

### Changed
- **Desktop UI & Website Copy Redesign (`crates/phonecam-ui`, `website/`)**:
  - Rewrote Virtual Camera error/status cards, Labs/Gesture/Calibration descriptions, and Setup/Preferences copy in plain, actionable language without AI-slop phrasing or em-dash clutter.
  - Redesigned `website/` (`index.html`, `styles.css`, `app.js`) with a cleaner 15-word hero, 2 distinct CTAs, and varied section layouts.

---

## [1.6.1] - 2026-12-09 — "Big Score v1" Labs & Low-End Polish

> **Status & Verification Summary:**
> - **Desktop & Rust Workspace**: `cargo clippy --workspace --all-targets --offline -- -D warnings` (0 warnings); `phonecam-media` `99/99` (`1` ignored) + `vision_replay` `4/4`, `phonecam-ui` `160/160`, `phonecam-app` `145 lib + 4 bin + 19 E2E + 3 non-ignored live`, `phonecam-core` `81/81`, `phonecam-framebus` `32/32`, `phonecam-protocol` `42+3`, `phonecam-android-core` `12/12`; `target\release\phonecam.exe` = `13,628,928` B (`13.00 MiB`).
> - **Android Build, Unit Tests, Lint & Release APKs**: `.\gradlew.bat test lint assembleRelease` PASS (`28` suites, `220` unit tests PASS, `0` lint errors); Release APKs: `app-universal-release.apk` (`3,993,658` B), `app-arm64-v8a-release.apk` (`2,676,038` B), `app-armeabi-v7a-release.apk` (`2,460,738` B), `app-x86_64-release.apk` (`2,666,200` B).
> - **Live Hardware QA (`Xiaomi 2201117TG`, Android 13 / API 33, USB ADB TLS 1.3)**: `live_device_test` PASS (`54.38s`, `FrameState::Live`), `29.7 FPS` live parity (`decoded=221`, `quality=excellent`) across `LUT`, `Blur`/`Solid`/`ChromaKey` + `SegFailurePolicy::PrivacySafe` (`"Local AI (ONNX CPU)"`), `Auto-Framing` + `Group Framing`, `Hand Gestures` (`AllSix`/`CoreThree`), `2D-AR`, `Studio Vignette`, `Eco Preview` (`960×540`), `48 kHz` mono PCM audio (`sync_offset_ms = -37..-40 ms`), and UDP `48720` beacon (`tlsCertSha256`, `["tls1.3", "audio-pts-v1"]`).
> - **Headless Testing Boundaries (`[UNABLE TO TEST HEADLESSLY]`)**: Non-loopback Wi-Fi LAN QR pairing/streaming, physical 60 fps AE hardware (test phone normal AE caps at 30 fps), interactive GPUI preview rendering / live Zoom/OBS/Teams VCam calls, and physical camera visual accuracy of hand gestures / 2D AR overlays.

### Added
- **Virtual Background Modes & Failure Policy (`phonecam-media::effects`, `phonecam-ui`, `phonecam-app`)**:
  - Extended background processing (`BackgroundMode`) beyond `Blur` to support **Studio Dark** (`Solid(0x001E293B)`), **Green Key** (`ChromaKey(0x0000B140)` for downstream OBS/Zoom chroma keying), and cached custom **Image** (`BackgroundMode::Image`) backdrops using the `256×144` selfie segmentation matte. All Virtual Camera outputs remain **opaque NV12** (no alpha transparency channel exported).
  - Added `SegFailurePolicy` (`Convenience` default vs `PrivacySafe` solid `#18181B` slate when real segmentation is missing/stale).
- **Personal Hand Gesture Calibration (`GesturePrototypeBank` in `phonecam-media::gesture`, `settings.rs`, `panels.rs`)**:
  - Added bounded (`MAX_GESTURE_PROTOTYPES = 96`, `GESTURE_FEATURE_DIM = 22`) L2-normalized personal prototype calibration persisted locally in `%APPDATA%\PhoneCam\gesture_prototypes.json`, evaluated with zero-allocation cosine matching (`MIN_PROTOTYPE_COSINE = 0.88`, `MIN_PROTOTYPE_MARGIN = 0.05`) via `+Palm`, `+V-Sign`, `+Shaka`, and `Reset` controls.
  - Surfaced **Gesture Mode** (`CoreThree` default vs `AllSix`) directly in the Labs UI (`set_gesture_mode`).
- **2D Landmark-Anchored AR Overlays & Studio Vignette (`ArOverlayMode`, `apply_studio_vignette`)**:
  - Added `ArOverlayMode` (`Off` default, `StudioGlasses`, `PrivacyVisor`, `FramingBadge`) rendering zero-allocation 2D SDF overlays anchored to YuNet's 5 facial landmarks (`FaceLandmarks5` — 2D landmark overlays, not a 3D face mesh; hides automatically when landmarks are absent).
  - Added optional **Studio Vignette** (`vignette_enabled = false` default, `apply_studio_vignette`) and **Multi-Face Group Framing** (`group_framing = false` default).
- **Low-End Compute & Eco Preview Controls (`VisionComputeMode`, `preview_eco_mode`)**:
  - Added `VisionComputeMode` (`PureRustOnly` 0% GPU / zero ONNX, `CpuOnly` ONNX CPU default with bounded `intra=2`/`inter=1` threads, `AutoDirectMl` Windows DX12 GPU/NPU) and `vision_max_fps` (`15` Light vs `30` Smooth).
  - Added `preview_eco_mode` (`false` default) to cap GPUI window preview uploads to `<=960px` at `<=30 fps` while keeping Virtual Camera output at full native resolution and frame rate.
- **Documentation & Storyboard**:
  - Added [`docs/motion-ad-script.md`](docs/motion-ad-script.md) storyboard/script and updated `docs/v1.6.1-plan.md`, `docs/pro-features.md`, `docs/platform-support.md`, `docs/benchmarks.md`, `README.md`, and `website/index.html`.

### Fixed
- **ONNX Runtime Optimization Level Crash (`phonecam-media::ml_vision`)**:
  - Replaced unconditional `GraphOptimizationLevel::Level3` (`ORT_ENABLE_LAYOUT = 3`, which failed with `"graph_optimization_level is not valid"` on ONNX Runtime 1.20.x DirectML/CPU) with `commit_with_opt_fallback` (`All`, `Level2`, `Level1`, `Disable`), plus YuNet `int8bq`/`int8` and Selfie Segmentation `int8` discovery and bilinear matte resampling.
- **Pure-Rust Face Detector, Gesture & Bokeh Hardening (`face_detect.rs`, `gesture.rs`, `effects.rs`, `runtime.rs`)**:
  - Fixed zero-contrast featureless wall false positives in `FaceDetector` via a mandatory eye-band Haar gate (`beige_wall_conf = None`), widened YCbCr/YCgCr cool-LED/deep-skin masks, and added neck-constriction cropping.
  - Added 4-direction border-aware Chamfer + wrist-axis forearm severing for side-entering hands (`side_palm_class = OpenPalm`), smooth continuous contour features, temporal hold grace hysteresis, and fixed `ThumbsUp`/`OpenPalm` dispatch in `runtime.rs`.
  - Upgraded `apply_background_effect_with_matte` with Chroma+Luma joint-bilateral edge refinement, rotation/freshness-gated `MatteSmoother::smooth_with_gate` (including `180°` reset), torso-aware oval fallback, responsive `OneEuroFilter` zoom settling, and `zoom_override` reset after `LOST_FACE_RETURN_MS`.

---

## [1.6.0] - 2026-12-08 — "Big Score"

### Security
- **TLS 1.3 Transport Encryption & Certificate Fingerprint Pinning**:
  - Wrapped all phone-facing TCP `48721` channels (`Control = 1`, `Video = 2`, `Audio = 3`) in **TLS 1.3** (`TLSv1.3` only; no TLS 1.2 or plaintext fallback) using a persisted ECDSA P-256 (`prime256v1`) self-signed X.509 v3 DER certificate and PKCS#8 private key (`phonecam-core::tls::TlsIdentity`).
  - Added `tlsCertSha256` (64 lowercase hex chars of `SHA-256(cert_der)`) and capability negotiation (`"tls1.3"`, `"audio-pts-v1"`) across `QrPayload`, `DesktopBeacon`, `PairingStatus`, and `ServerHandshakeResponse`.
  - Android `PeerConnection` enforces `TLSv1.3` with a custom `X509TrustManager` pinning `tlsCertSha256` per `serverId` in `IdentityStore` (with loopback-only TOFU on `127.0.0.1` ADB first-time pairing).
- **Windows DPAPI Secret Protection & Replay Hardening**:
  - Desktop `%APPDATA%\PhoneCam\devices.json` now encrypts `deviceSecret` at rest using Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`), with backward-compatible migration for existing records.
  - Enforced strictly monotonic `client_nonce` validation on `PairRequest` (`AuthMode 3`) in `phonecam-core::session`, and made Android `IdentityStore.nextClientNonce()` `@Synchronized` with synchronous `.commit()` persistence.
- **ML Runtime, Firewall & Security Documentation**:
  - Hardened `discover_ort_dylib` (`phonecam-media::ml_vision`) against untrusted current-working-directory `onnxruntime.dll` hijacking with path/ACL safety and optional SHA-256 verification.
  - Scoped NSIS Windows Defender Firewall rules (`PhoneCam TCP` / `PhoneCam UDP`) to `profile=private`.
  - Added [`SECURITY.md`](SECURITY.md) (vulnerability reporting policy + full threat model) and [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md) (`openh264` BSD-2-Clause, Google ADB SDK Terms, `OFL-1.1` fonts, `MPL-2.0` transitive crates).

### Virtual Camera, Shared Memory & Performance
- **68-Byte Seqlock & C++ Virtual Camera Hardening**:
  - Fixed `phonecam-framebus::FrameReader` to read `width`, `height`, and `capacity` inside the seqlock retry loop with explicit `Acquire` fences before loading `after`, and updated `FrameWriter::Inner::open` to keep `seq` odd during live metadata/resolution reopens without resetting `seq = 0`.
  - Applied restrictive directory ACLs on `C:\ProgramData\PhoneCam`, aligned C++ `native/shared/src/frame_shm.cpp` SDDL so `AU` receives read-only (`GR`) instead of `GRGW`, added `// SAFETY:` / `# Safety` documentation across `framebus` and `phonecam-media`, and added concurrent writer-resize + reader stress tests.
  - Added a 3,000 ms local staleness fallback (`pts_us` / `frame_index` progression) in Windows 11 `PhoneCamVirtualCamera.dll` so abrupt desktop termination cleanly transitions to `GenerateDisconnectedNV12`.
  - Updated `phonecam-vcam-register.exe --unregister` to remove HKLM CLSID registry keys, updated `scripts/installer.nsi` to clean `C:\ProgramData\PhoneCam` (`framebuffer-v2.bin`) on uninstall, and added automated C++ `CTest` unit tests (`native/tests/`).
- **Audio PTS Framing & Adaptive A/V Sync**:
  - Added fixed 20-byte big-endian `PCMA` `AudioPacketHeader` (`pts_us` + `payload_len`) in `phonecam-protocol` (`AUDIO_MAGIC = 0x50434D41`, `AUDIO_HEADER_SIZE = 20`) and wired Android `AudioStreamer` + Desktop `runtime.rs` / `audio_out.rs` to perform jitter/drift A/V sync compensation (`<= ±25 ms` target).
- **Media & Transport Throughput**:
  - Accelerated `apply_lut_with_strength` (`phonecam-media::effects`) with fixed-point/SIMD optimization, scaled `LOW_LATENCY_VIDEO_RCVBUF_BYTES` and desktop video ingest buffers to 1 MiB for 4K30/1080p60 keyframes, and expanded protocol parser robustness tests and benchmarks (`docs/benchmarks.md`).

### Android & Desktop Lifecycle / UI/UX
- **Android Stability & Lint**:
  - Fixed `AudioStreamer.stop()` to `join()` `workerThread` with a session generation token preventing stale `finally` cleanup races.
  - Fixed `CameraController.setPreviewSurface(null)` during active `CameraConstrainedHighSpeedCaptureSession` to reconfigure without the destroyed surface, and enabled `CameraStreamService.startForegroundNow` to re-invoke `startForeground` when `RECORD_AUDIO` is granted mid-stream (Android 14+ FGS mic type).
  - Localized `PRO_CONTROLS_LOCKED_REASON` (`strings.xml` + `values-in/strings.xml`), corrected `H264Encoder` header docstring, bumped `versionCode = 10600` / `versionName = "1.6.0"`, and enabled fail-closed `./gradlew lint`.
- **Desktop Lifecycle & UI/UX Overhaul**:
  - Purged all leaked Indonesian strings across `phonecam-ui`, `diag.rs`, and `website/` to consistent English, and reconciled `CoreThree` gesture copy across `panels.rs`, `preview.rs`, and `website/`.
  - Surfaced 3D `.cube` LUT preset selection and Audio stream/VU controls out of collapsed `Experimental (Labs)`, and added a post-pair **"Verify in Zoom/OBS"** checklist card in Setup.
  - Added `DestroyWindow(self.hwnd)` in `Tray::Drop`, wrote `FrameState::Disconnected` slate on close when `minimize_to_tray == false`, and isolated `end_to_end.rs` settings path with `TempDir`.

### CI/CD, Packaging, Website & Documentation
- **CI & Release Hardening**:
  - Pinned `scripts/fetch-adb.ps1` to Android Platform-Tools `r36.0.1` (`platform-tools_r36.0.1-win.zip`) with SHA-256 verification.
  - Added `cargo fmt --all -- --check`, C++ `ctest --output-on-failure`, `./gradlew lint`, and push `HEAD` commitlint checks to `.github/workflows/ci.yml`.
  - Updated `.github/workflows/release.yml` to fail fast if `fetch-ml-models.ps1` fails and synchronized `1.6.0` across `release-gate.json` (`release_enabled: false`), `scripts/installer.nsi`, `packaging/winget/*.yaml`, and `packaging/scoop/phonecam.json` (removing unmeasured `10.5 MB / 50 MB RAM` claims).
- **Website & Docs Synchronization**:
  - Updated `website/` to `v1.6.0` ("Big Score") in 100% English with `og:url`/`canonical` metadata, `website/robots.txt`, and `website/sitemap.xml`.
  - Synchronized `AGENTS.md`, `CONTRIBUTING.md`, `docs/architecture.md`, `docs/pro-features.md`, `docs/platform-support.md`, `docs/DISTRIBUTION.md`, and `docs/ENGINEERING-WRITEUP.md` with the verified v1.6.0 implementation and added `docs/benchmarks.md`.

---

## [1.5.4] - 2026-12-06

### Added
- **Event-Driven ADB Tracking & UI Pump** (`b3e4805`, `3caa24d`, `b374395`):
  - Persistent `host:track-devices-l` connection to the ADB server (`127.0.0.1:5037`, plain `track-devices` fallback) replaces spawning `adb.exe` every 2 s: steady-state subprocesses drop to zero, with the subprocess path kept only as a pre-first-frame fallback logged once per episode. The track task runs on a scoped Tokio runtime (`rt`/`net`/`time`/`sync` only — no `full` migration), and adapter enumeration is cached for 30 s.
  - The GPUI pump in `main.rs` is now driven by state-change notifications (Condvar notify from version bumps, broadcasts, frame publish, and visibility changes) instead of polling every 4 ms; the 100 ms timer remains only as a housekeeping fallback.
- **Framing Tools & Portrait-Aware Preview** (`6393fad`, `bdd8cec`, `c916b2a`, `090fa34`):
  - Rule-of-thirds grid and zebra/clipping indicators (pure zero-allocation BGRA analysis with named over/under-exposure thresholds), plus persisted framing presets (Desk Setup / Headshot / Whiteboard) applied as tracker starting points.
  - Portrait sources now preview with a centre-cropped 16:9 main image and a full-frame picture-in-picture inset drawn from the same texture — display-only; the virtual camera feed is unchanged.
- **Android Pro Controls, Completed** (`a5efe38`, `378e326`, `cafa791`, `94bc7e8`, `677dddb`, `94abadb`):
  - Manual ISO/shutter resolved against sensor ranges with the `MANUAL_SENSOR` capability gate actually enforced, persisted AE/AF locks, tap-to-focus metering from the dynamic-ratio preview, and honest deferred-with-log behaviour when a constrained 60 fps session rejects sensor keys.
  - `physicalCameraId` is now reported in session state (additive, backward-compatible field) preferring real physical ids where the camera exposes them.
- **Zero-ADB USB Tethering Detection** (`5510527`):
  - Named adapter enumeration and a pure RNDIS/NCM classifier detect USB-tethering interfaces; a short TCP probe confirms reachability on the existing poll path, and the USB card shows status plus a connect button. `adb reverse` remains the unchanged fallback and `usb.available` vs `adbAvailable` semantics are untouched.
- **Guided Audio Routing & A/V Sync Readout** (`275736d`):
  - The audio panel detects virtual-audio-cable devices by name, shows a desktop-domain arrival-skew estimate (EMA, honestly labelled as PC arrival skew — audio packets carry no phone timestamps), and gives three-step guidance for routing through an external virtual cable. PhoneCam does not install a kernel microphone driver.
- **One-Click Virtual Camera Diagnostic** (`51e01f3`):
  - FrameReader read-back of the framebus (magic/layout, 68-byte header, Live/Disconnected states, sequence stability, dimensions, reader count) with an honest result for missing/not-yet-published framebuses, surfaced in the UI and log.
- **Documentation** (`19d0409`, `5cb55fc`, `099ec54`):
  - Website gained Usage and Development guides; `AGENTS.md` is now the single canonical agent guide (`CLAUDE.md` is a stub pointer, deduplicated); README is aligned to measured facts (release artifact sizes, platform support, and benchmarks labelled by method — unmeasured items say so explicitly). Added `docs/ENGINEERING-WRITEUP.md` draft.

### Changed
- **Framebus Least Privilege** (`1686b40`):
  - `BUFFER_SDDL` no longer grants write access to Authenticated Users, the framebuffer file is pre-allocated to maximum 4K NV12 capacity on first open (grow-only, never truncated), and open/allocation failures propagate to `vcam_error` instead of silently publishing into a small file. The reader-count test expectation was updated by the integrator for the resulting safe-direction under-report.
- **Honest Experimental Gestures & Bokeh** (`09caf89`, `48a2d67`, `169edb1`):
  - The CoreThree gesture set is now consistent: ThumbsUp is rejected like Index/Pinch instead of being silently remapped to Shaka, and OpenPalm only claims lock state while Auto-Framing is on. Hand gestures remain off by default.
  - Portrait Bokeh fallback oval blur is explicitly labelled when no segmentation model is loaded, the segmenter input is portrait-letterboxed with the matte mapped back, and ONNX sessions load lazily per model (the `ort` crate is always compiled; only the runtime library/models are optional).
- **Desktop UI Structure & Accessibility** (`867f2b4`, `6a711c7`, `f540d5c`, `afec4c9`, `0c26b0c`, `dfc17dd`, `da54848`, `90d0e4c`):
  - Leaf panels extracted to `panels_leaf.rs` and the USB polling block moved to `adb.rs` as `impl Runtime` (public method names unchanged); token contrast audited to WCAG AA with measured ratios pinned by tests, `numeric_font` now bakes weight into the font, primary buttons are standardised at ≥32px, the log viewer is two-layer (metadata header over full message), modals trap Tab focus, Forget-device requires confirmation, and wireless-ADB options live under a collapsed Developer (ADB) section.
- **Hardware Decode Probe** (`8c89731`):
  - D3D11VA capability probing and decoder-backend selection were added with the intact OpenH264 single-decode fallback. Hardware decode itself is **not** wired (probe-only): GPU surfaces would need a staging copy and async Media Foundation plumbing, documented in code; nothing claims hardware decoding is active.

### Fixed
- Virtual camera portrait aspect stretching, the DirectShow 3-second fail-safe not expiring on duplicate frames, and auto-framing headroom coordinates on 90°/270° rotated feeds (`101ca01`, `c976261`, `737e61e`).
- Android runtime correctness: RECORD_AUDIO is requested for the audio flow (QR pairing stays camera-only), odd trailing bytes are carried across audio packets without duplication, and session teardown no longer stops the camera on `Dispatchers.Main` (`d85adac`, `7d06a5b`, `2c05d7b`).
- Replay protection now persists per-device `last_nonce` to `devices.json` (serde-default migration for older files), closing the post-restart replay window (`c3a4239`, `4e9cb0c`).
- Release pipeline integrity (`00f4a5b`): CI fails closed instead of bundling an empty placeholder APK, checked-in JNI `.so` files are untracked and ignored with cargo-ndk as the single source, and the WinGet/Scoop manifests carry real SHA-256 hashes instead of placeholders (registry submission still pending). The website hero no longer shows winget/scoop install commands until those packages are live.

### Removed
- Marketing bloat and duplication: tracked `ads/` content, the website `#ads` theatre section, orphaned `website/assets/ads` copies, and duplicated website assets were removed from git (the Pages workflow now copies root assets at build time); proven-dead `connection_panel` code was deleted (`428b893`, `49aa334`).

---

## [1.5.3] - 2026-11-29

### Added
- **Hidden Default CMD Console + Preferences Debug Toggle** (`8bea49c`, `40b4295`):
  - Configured `windows_subsystem = "windows"` on release builds (with `--console` CLI override) so PhoneCam launches cleanly without a stray CMD window, paired with a dynamic Win32 `AllocConsole`/`ShowWindow` debug console toggle in Preferences, `SC_CLOSE` close-button protection, and `DynamicConsoleWriter` live log routing.
- **Wireless Debugging (ADB Pair/Connect) & Offline Recovery** (`8bea49c`, `40b4295`, `ee673af`):
  - Added USB vs Wireless ADB device classification, `FailureCode::AdbOffline`, full `adb pair` / `adb connect` / `adb disconnect` / `adb reconnect offline` / `adb mdns` workflows, port `5037` version mismatch guarding, and desktop Wireless ADB UI controls while restricting auto-connect strictly to physical USB devices.
- **NVIDIA-Broadcast-Style Auto-Framing Auto-Zoom, Experimental UI Polish & Calibrated Hand Gestures** (`dc948b2`, `8bea49c`, `40b4295`, `cf2ee6e`):
  - Added dynamic face auto-zoom (`1.25x–2.35x`) with headroom framing and a 2.5s lost-face smooth return alongside a more robust `FaceDetector`.
  - Upgraded the hand gesture engine with Chamfer forearm-severed segmentation and a calibrated L2 gesture classifier validated across 158 stratified samples, plus 4 visual pose cards and a live hold-progress HUD bar in the Studio UI.
  - Bundled local AI vision models and ONNX Runtime (`ort`) staging in the Windows release pipeline and NSIS installer.

### Fixed
- **Updates Modal Scroll Fix & Full Markdown Changelogs** (`8bea49c`, `9949d57`):
  - Fixed Desktop `#updates-modal-overlay` clipping, centering, and scroll behavior, and upgraded both Desktop GPUI and Android Compose `UpdateCard` renderers to parse full Markdown (headings, nested bullets, numbered lists, bold text, inline code, and links).
- **Remaining 60 FPS, 1080p & Virtual Camera Pacing Fixes** (`9949d57`, `cf2ee6e`):
  - Added 59.94 fps HAL tolerance, MediaTek/Samsung minimal high-speed `CaptureRequest` setup with API 28 `SessionConfiguration`, 4-strategy 1080p `H264Encoder` fallback, separated `isKeyframe`/`isCodecConfig` signaling, `QueueCapacity=5` 60 fps video channel buffering, and 2 ms Media Foundation virtual camera grace pacing.
  - Resolved Experimental Labs UI layout overlaps (`8bea49c`).

---

## [1.5.2] - 2026-11-29

### Added
- **Windows 10 User-Mode DirectShow Virtual Camera (`native/directshow-camera/`)** (`00824df`):
  - Added 100% open-source C++17 DirectShow source filter (`PhoneCamDirectShowCam.dll`) supporting YUY2, NV12, and RGB24 (`1080p`/`720p`/`480p` @ 30/60 fps) over the 68-byte seqlock shared-memory framebus (`C:\ProgramData\PhoneCam\framebuffer-v2.bin`) with 3-second fail-safe slate.
  - Updated `phonecam-vcam-register.exe` to load `mfsensorgroup.dll` dynamically (zero static Windows 11-only imports) and auto-select Media Foundation on Windows 11 or DirectShow on Windows 10 (1809+), surfacing the active backend in Desktop `Output` and `System` tabs.
- **Decoupled Resolution & Frame Rate Controls (Desktop & Android)** (`af5e43a`, `631816d`, `66c8020`, `ee348a3`):
  - Separated pure **Resolution** (`Auto`, `4K`, `1440p`, `1080p`, `720p`, `480p`) and **Frame Rate** (`Auto`, `24 fps`, `30 fps`, `60 fps`) selectors across Desktop GPUI and Android Compose, backed by per-size `resolutionMaxFps` and `highSpeedSizes` capability probing, FPS-scaled default bitrates, and an expanded 9-rung `AdaptiveQuality` ladder (`480p60`, `720p60`, `1440p30/60`, `4K30`).
- **Local AI Vision & Studio Labs Upgrades** (`af5e43a`, `74ada46`, `ee348a3`):
  - Added async `AsyncVisionPipeline` (`ort` `load-dynamic` with DirectML GPU / CPU EP / Fast CPU Fallback, telemetry disabled) supporting YuNet face detection and MediaPipe selfie segmentation, plus `scripts/fetch-ml-models.ps1`.
  - Added foreground-excluded Dual-Kawase alpha-matte Portrait Bokeh with luma-guided upsampling, One-Euro filter + sub-pixel Auto-Framing with `Reset / Recenter`, real 17³ tetrahedral 3D `.cube` LUTs (with strength slider and custom `.cube` import), AVX2/SSE2 `bgra_to_nv12`, and scoped `CoreThree` hand gestures (`500 ms` hold, `1500 ms` cooldown).
- **CI Hardening & Distribution Manifests** (`f86e52f`):
  - Added fail-closed Android release signing guard (`PHONECAM_REQUIRE_RELEASE_SIGNING`), C++ Win10+Win11 CI verification, WinGet/Scoop/Obtainium manifests under `packaging/`, and `docs/DISTRIBUTION.md`.

### Fixed
- **End-to-End 60 FPS & Latency Telemetry** (`00824df`, `631816d`, `ee348a3`):
  - Updated `KSCAMERAPROFILE_Legacy` in `PhoneCamVirtualCamera.dll` to `FRT<=60,1` and expanded descriptors to 9 modes (`1440p@60`, `4K@30`, `1080p@60`, `720p@60`, `480p@60`).
  - Fixed Android Camera2 hot-switch restarts on FPS/session transitions, `FAST` ISP modes at `>=60 fps`, single-surface `[60, 60]` high-speed range selection, `H264Encoder` `KEY_LEVEL` + fallback order, and `Ping`/`Pong` control-loop blocking + socket-flush RTT timestamping.
- **Desktop & Android UI / UX / HCI & Linux Parity** (`631816d`, `66c8020`, `ee348a3`):
  - Fixed Android landscape preview 90° rotation double-counting and squishing (`CameraPreview.kt`, `DisplayManager.DisplayListener`).
  - Bundled `JetBrainsMono-SemiBold.ttf` & `JetBrainsMono-Bold.ttf`, fixed WCAG AA contrast on Desktop & Android, fixed Slider scroll-wheel hijacking, lowered default window height to `720px`, wired `FocusContext` keyboard navigation, raised Android touch targets to `>=48dp`, fixed WinMM `WAVEHDR` preparation churn, and fixed Linux `adb` binary lookup & `v4l2loopback` NV12 software transforms.

---

## [1.5.1] - 2026-11-27

### Changed
- **Full Optical Studio Logo Redesign & Cross-Platform Icon Sync**:
  - Redesigned the PhoneCam brand mark as a precision concentric optical studio lens inside a matte obsidian squircle with sapphire-cobalt multi-coated glass and an emerald live tally dot, generated via reproducible `scripts/generate-icons.py` (`assets/logo.svg`, `assets/logo.png` 1024px, `assets/playstore-icon-512.png`, multi-size Windows `assets/icon.ico` & `dist/unpacked/icon.ico` 16–256px).
  - Synced Android launcher icons with dedicated Adaptive Icon VectorDrawables (`ic_launcher_background.xml`, `ic_launcher_foreground.xml` inside the `66/108dp` safe zone, Android 13+ `ic_launcher_monochrome.xml`, `ic_launcher_round.xml`) plus legacy `mipmap-{mdpi,hdpi,xhdpi,xxhdpi,xxxhdpi}` PNGs.
  - Added Windows `.exe` embedded resource icon support (`crates/phonecam-app/app.rc` + `build.rs`) and refreshed `assets/hero-showcase.png` & `README.md`.

---

## [1.5.0] - 2026-11-27

### Added
- **Adaptive Android Studio UI/UX Redesign & Undistorted 16:9 Camera Preview** (`9b28ca8`):
  - Redesigned the Android companion app with a dark obsidian Studio shell: cutout-safe left `NavigationRail`, compact `StudioTopBar`, subtle danger `Stop` action, and independently scrollable `ConnectionCard` in landscape, plus clean portrait ergonomics and `CameraPreviewTransformTest` unit coverage.
  - Fixed camera preview stretching ("gepeng") across portrait and landscape orientations by computing aspect-ratio-preserving `TextureView` transforms (`FitCenter` 16:9) from sensor orientation, display rotation, and stream dimensions.
- **Opt-In GitHub Update Checker (Desktop & Android)** (`6073fc4`, `29715d7`, `af2ade9`):
  - Added user-initiated GitHub Releases update checkers (`crates/phonecam-app/src/updater.rs`, `apps/android/.../update/GitHubUpdateChecker.kt`) with SemVer 2.0.0 comparison, inline release changelog preview, EN/ID Android localization, and strict `https://github.com/primahagantha/phonecam` URL validation. Strictly opt-in: never executes on startup or background timers.
- **Bundled Typography & Studio UI Overhaul** (`29715d7`, `af2ade9`):
  - Embedded Inter (`Regular`, `Medium`, `SemiBold`, `Bold`) and JetBrains Mono (`Regular`, `Medium`) fonts under `crates/phonecam-ui/assets/fonts/` and registered them at startup via GPUI `text_system().add_fonts()`, eliminating DirectWrite `No matching font found` errors.
  - Polished both Desktop GPUI and Android Jetpack Compose dark obsidian Studio UI with refined spacing, bordered control wells, legible typography, and improved action ergonomics.
- **Android Release Signing Helper & APK Signature Recovery** (`6073fc4`, `af2ade9`):
  - Added `scripts/setup-android-signing.ps1` to generate a persistent 4096-bit RSA PKCS12 release keystore outside the repository and configure GitHub Actions secrets.
  - Added automatic `INSTALL_FAILED_UPDATE_INCOMPATIBLE` recovery in desktop USB APK installation (`crates/phonecam-app/src/adb.rs`).
- **Live Demo Media & README Refresh**:
  - Added live desktop + Android showcase (`assets/hero-showcase.png`), real streaming motion clip (`assets/demo.gif`), competitor comparison table, and FAQ in `README.md`.

### Fixed & Optimized
- **Desktop UI Layout & Release-APK USB Auto-Connect**:
  - Fixed GPUI/Taffy zero-width `.truncate()` text collapse (`...`) across `Toggle`, `key_value`, pairing dialog, USB device card, gesture, and resolution preset rows (`crates/phonecam-ui/src/views/widgets.rs`, `panels.rs`), and capitalized the disconnected paired-phone panel heading (`Paired phone`).
  - Added non-exported service detection (`is_service_not_exported`) in `crates/phonecam-app/src/adb.rs` so USB auto-connect cleanly falls back to launching exported `MainActivity` on hardened release APKs where `CameraStreamService` sets `android:exported="false"`.
- **60 FPS Constrained High-Speed Camera2 Session** (`6073fc4`):
  - Fixed Android Camera2 60 FPS high-speed capture setup by omitting mismatched preview surfaces, preferring `[60,60]` / `[30,60]` / `[30,120]` AE FPS ranges, and resolving the largest high-speed resolution `<=` the requested preset.
- **End-to-End Video Latency Reduction** (`6073fc4`, `5b45f07`, `af2ade9`):
  - Cut glass-to-glass streaming latency via `TCP_NODELAY`, bounded 128 KB TCP send/receive buffers, Android `H264Encoder` `KEY_OPERATING_RATE` + 2 ms dequeue timeout, 3-frame drop-oldest video channel queue, low-latency desktop decode/frame-drop pacing, and a zero-allocation `PhoneCamVirtualCamera.dll` shared-memory reader.

---

## [1.4.0] - 2026-11-26

### Added
- **Open-Source C++ Virtual Camera & Build Automation** (`ba724b4`):
  - Open-sourced the full C++17 Windows Media Foundation virtual camera and shared memory source under `native/virtual-camera/` and `native/shared/` (matching `phonecam-framebus` 68-byte seqlock layout).
  - Added `scripts/build-vcam.ps1` (CMake x64 Release build for `PhoneCamVirtualCamera.dll` & `phonecam-vcam-register.exe`) and `scripts/fetch-adb.ps1` (stages official Google `adb.exe`, `AdbWinApi.dll`, `AdbWinUsbApi.dll`).
  - Untracked prebuilt `.dll`/`.exe`/`.apk` blobs from Git and wired C++ vcam builds + Linux full-app checks into CI and release workflows.
- **Windows `waveOut` Audio Playback Routing** (`11b0ce7`):
  - Added `crates/phonecam-app/src/audio_out.rs` using WinMM `waveOut` with an 8-slot pre-allocated ring buffer to route 16-bit mono PCM audio to VB-Audio Virtual Cable (`CABLE Input`) or Windows playback devices while keeping `monitor_only` as the feedback-safe default.
  - Added `audioSampleRate` reporting in `PhoneState` / `AudioStreamer.kt` and a playback device selector under Audio Monitor & Output (noting native kernel virtual mic driver remains on the Roadmap).
- **Linux `v4l2loopback` Writer** (`ac3cd42`):
  - Implemented `#[cfg(target_os = "linux")]` NV12 output (`VIDIOC_S_FMT` + `libc::write` to `/dev/video10` or `PHONECAM_V4L2_DEVICE`) in `crates/phonecam-framebus/src/writer.rs`.

### Fixed
- **Protocol, Core & Media Correctness** (`6450e0b`, `ac3cd42`):
  - Fixed `PhoneStats.dropped` wire mismatch (`f64`), cross-thread `now_us()` `OnceLock` clock, `AdaptiveQuality` timeout handling, `StatsWindow::take` bitrate scaling (`* 8.0`), partial TCP frame timeout desync, and bounded `write_all` retries with TCP keepalive.
  - Added zero-alloc separable $O(W \cdot H)$ portrait blur (`EffectsScratch`), BT.709 HD / BT.601 SD color conversion, `bgra_to_nv12` parity so Labs effects render to the Virtual Camera, bilinear scaling, SPS/PPS IDR-only prepending, and `LocalFree` RAII guard in `apply_acl`.
- **Android Security, Camera2 & UI** (`7deb699`):
  - Locked down `CameraStreamService` (`android:exported="false"` in release + internal `SecureRandom` token), acquired `PARTIAL_WAKE_LOCK` + `WIFI_MODE_FULL_LOW_LATENCY`, reported physical device `orientation`, fixed OLED blackout touch-trap & landscape layout, extracted localized strings, and wired release keystore signing.
- **Desktop UI, Runtime, Tray & Installer** (`a100a2a`, `1aa24e1`, `cf31417`):
  - Overhauled IA with single-source controls, collapsible `Experimental (Labs)` card, interactive sliders, segmented selectors, bundled font fallbacks with tabular figures, logarithmic dBFS VU meter, keyboard `FocusHandle` navigation, and removed `unsafe` `RenderImage` reclamation.
  - Wired `minimize_to_tray`, `auto_connect_usb`, `auto_start_stream`, `auto_rotate`, ADB worker thread offloading, tray Start/Stop Stream, `windows_addresses()` overflow resize, `install_phone_app()` exe-relative APK lookup, single-publish 3s fail-safe latch, and NSIS Windows Defender Firewall rules (`TCP 48721`, `UDP 48720`).
- **Documentation & Repo Hygiene**:
  - Updated `README.md` (<250 lines), `docs/`, and `dist/unpacked/README-QUICKSTART.txt` to accurately reflect open-source C++ virtual camera builds, Windows `waveOut` audio routing, and current platform/roadmap status.

---

## [1.4.0-nightly.1] - 2026-11-20

### Added
- **Android Instant Preview & OLED Blackout Mode** (`0307fd3`):
  - Added instant preview toggle and pure-black OLED ambient blackout mode on Android, eliminating view borders for full-bleed 0-nit blackout rendering.
- **Release Pipeline**:
  - Bumped workspace and Android app versions to `1.4.0-nightly.1` for prerelease validation (`dd0a04d`, `99aa6e5`).

---

## [1.3.0] - 2026-11-20

### Fixed
- **Media & Encoder Stability** (`cd55d26`, `b181425`):
  - Enforced constant-bitrate (CBR) low-latency encoding, reduced frame flush delay, and stabilized Camera2 auto-exposure framerate selection.
  - Improved camera noise reduction, continuous autofocus behavior, and thermal pipeline resilience.
- **UI & Pairing Reliability** (`53be04c`):
  - Improved Android battery charging detection in status telemetry, hardened QR pairing stage handling, and expanded status strip unit tests.

---

## [1.2.1] - 2026-11-15

### Pro Media Pipeline & Touchless Controls

This release introduces pure Rust computer vision face tracking, OBSBOT-style hand gesture controls, audio monitoring with an LED VU meter, Camera2 60 FPS range probing, dynamic capability negotiation, and modular effect toggles.

### Added
- **Pure Rust Computer Vision Face Detection & Smart Auto-Framing** (Labs):
  - Implemented heuristic face detection on premultiplied BGRA buffers (`phonecam-media::face_detect`) in pure Rust with zero external ML runtimes (no ONNX/TensorFlow).
  - Added YCbCr skin chrominance segmentation, candidate component clustering, geometric aspect ratio validation, and Haar-like facial contrast verification.
  - Added `AutoFramingTracker` with a 1.5% spatial deadband, aspect-ratio preserving dynamic cropping (`& !1`), temporal exponential smoothing ($\alpha = 0.12$), and tracking lock/pause state.
- **Hand Gesture Recognition** (Labs):
  - Implemented hand gesture classifier (`phonecam-media::gesture`) evaluating horizontal projection histograms, finger peak prominence, valley depth thresholds, and palm base solidity ratios with debounce and cooldown filtering.
  - Added 6 gestures (Open Palm, Peace/V-Sign, Index Pointing Up, Shaka/Call, Pinch/OK, Thumbs Up) and translucent HUD gesture chips on the GPUI preview stage.
- **Audio Monitor with 16-Segment LED VU Meter**:
  - Added 16-bit uncompressed PCM microphone capture (48,000 Hz / 16,000 Hz) via Android `AudioRecord` multiplexed over `ChannelRole::Audio = 3`.
  - Added a 16-segment LED VU level meter in the desktop UI (10 Green nominal, 4 Amber headroom, 2 Red clipping segments).
- **Camera2 AE Range & Anti-Flicker**:
  - Added Camera2 `CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES` inspection and mains frequency antibanding / anti-flicker (`Auto`, `50Hz`, `60Hz`, `Off`) preserved across lens transitions.
- **Dynamic Resolution Capabilities**:
  - Added hardware sensor capability discovery via `StreamConfigurationMap` with dynamic resolution cards in the desktop UI.
- **Persistent Settings**:
  - Persisted desktop preferences and toggles in `%APPDATA%\PhoneCam\desktop-settings.json`.

---

## [1.0.0] - 2026-11-13

### Initial Native Rust Rewrite

This milestone represents a ground-up rewrite of PhoneCam, migrating from the legacy Electron desktop application to a single-process native Rust and GPUI architecture.

### Added
- **Native GPUI Desktop Application**:
  - Replaced Chromium and Electron with a unified native Rust binary powered by Zed's GPU-accelerated **GPUI** framework.
  - Packaged standalone Windows NSIS installer (`PhoneCam-Setup-1.0.0.exe`).
- **Single In-Process H.264 Decoding**:
  - Integrated `openh264` directly into the runtime pipeline, eliminating legacy fragmented-MP4 temporary disk-muxing (~24 ms batch delay).
  - Decodes H.264 Annex-B bitstreams once, feeding NV12 to Windows shared memory and premultiplied BGRA to the GPUI preview texture.
- **Windows Shared Memory Virtual Camera (Framebus)**:
  - High-throughput seqlock writer publishing frames to `C:\ProgramData\PhoneCam\framebuffer-v2.bin` with a pinned 68-byte packed header for `PhoneCamVirtualCamera.dll` running inside `svchost.exe -k Camera`.
  - Virtual camera registration utility (`phonecam-vcam-register.exe`).
- **Android Native Rust JNI Core**:
  - Introduced `phonecam-android-core` Rust crate cross-compiled for Android ABIs (`arm64-v8a`, `armeabi-v7a`, `x86_64`) via `cargo-ndk`.
- **Dual Connection Modes**:
  - **USB Cable**: Automated ADB reverse port forwarding (`adb reverse tcp:48721 tcp:48721`).
  - **Wi-Fi LAN**: Automated UDP broadcast beacon discovery on port `48720` and QR-code pairing.
- **Dynamic Adaptive Bitrate (ABR) Ladder**:
  - Quality scaling (`1080p60 -> 1080p30 -> 720p30 -> 480p30`) with hysteresis (10s drop dwell, 30s climb dwell) and instant thermal downgrade.
- **Native Windows Tray Integration**:
  - Message-only Win32 window owning `Shell_NotifyIcon` tray lifecycle with close-to-tray background persistence.

### Changed
- Replaced multi-process Electron architecture with a single native Rust process and crossbeam channels (retiring TCP `48723`).
- Persisted paired device authorizations in `%APPDATA%\PhoneCam\devices.json` with strictly increasing `u64` client nonces.

### Security
- 100% offline and local: zero telemetry, zero analytics, zero cloud dependencies.
- Ephemeral 128-bit CSPRNG pairing tokens with 5-minute TTL, `HMAC-SHA256` session authentication, and automated log hex redaction.
