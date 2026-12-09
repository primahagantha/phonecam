# PhoneCam Pro & Labs Features Reference

This document describes the camera controls, Windows audio routing, and experimental Labs video processing available in PhoneCam, matching the actual implementation across `phonecam-media`, `phonecam-ui`, `phonecam-app`, `native/`, and `apps/android`.

> **Pipeline & Honesty Scope Notes:**
> - **Labs Visual Effects** (`Auto-Framing`, `Virtual Background & Bokeh`, `2D AR Overlays`, `Hand Gestures`, `Color LUTs`, `Studio Vignette`) are **off by default** (`lut_preset = None`, `vignette_enabled = false`, `portrait_blur = false`, `auto_framing = false`, `hand_gestures = false`, `ar_overlay_mode = Off`). When all visual effects are off, `phonecam-app` writes decoded YUV directly to NV12 shared memory with zero extra copies. When **any** visual effect is enabled, `phonecam-app` runs the pre-allocated BGRA CV/effects pass even while minimized to the tray and converts the result back via `bgra_to_nv12` so **Virtual Camera consumers (OBS/Zoom/Discord) see the exact same output as the GPUI preview**.
> - **Opaque NV12 Output & CPU Decode**: H.264 decoding runs on CPU via `openh264` (`D3D11VA` is probe-only). Both Windows Virtual Camera backends (`PhoneCamVirtualCamera.dll` / `PhoneCamDirectShowCam.dll`) publish **opaque NV12** frames—PhoneCam does **not** export an alpha transparency channel.
> - **Audio Monitor & `waveOut` Routing** drives a 16-segment dBFS VU meter and can route 16-bit PCM to **VB-Audio Virtual Cable (`CABLE Input`)** or Windows playback devices via `crates/phonecam-app/src/audio_out.rs`; a native kernel virtual microphone driver remains on the Roadmap.

---

## 1. Pipeline Overview

```mermaid
flowchart LR
    subgraph Android["Android Client (Camera2 + MediaCodec)"]
        Cam["Camera2 + MediaCodec H.264"]
        Mic["AudioRecord PCM (48kHz / 16kHz + 20B PCMA PTS)"]
        OLED["Screen Modes (On / Dim / Pure-Black)"]
    end

    subgraph Transport["Unified TLS 1.3 TCP 48721 (USB ADB or Wi-Fi)"]
        TCP["TLSv1.3 + Length-Prefixed Frames + HMAC-SHA256"]
    end

    subgraph Desktop["PhoneCam Desktop (Single Native Process)"]
        Dec["openh264 Single Decode"]
        NV12["NV12 -> Framebus (framebuffer-v2.bin / v4l2loopback)"]
        Labs["Labs BGRA Pipeline (Auto-Frame / Gestures / Bokeh / LUT)"]
        UI["GPUI D3D11 Preview"]
        Audio["PTS Sync Buffer + 16-Segment dBFS VU Meter + WinMM waveOut"]
    end

    Cam --> TCP
    Mic --> TCP
    TCP --> Dec
    TCP --> Audio
    Dec -->|"Labs Off (Zero-Copy)"| NV12
    Dec -->|"Premultiplied BGRA"| Labs --> UI
    Labs -->|"bgra_to_nv12 (Labs On)"| NV12
```

---

## 2. Camera & Streaming Controls (Production)

### Unlocked Framerate, Dynamic Capabilities & Mobile Constraints
- **Capability Probing**: Android queries `CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP`, `CONTROL_ZOOM_RATIO_RANGE`, and hardware `MediaCodec` `CodecCapabilities` to report supported resolutions, zoom bounds (including `< 1.0x` ultrawide when supported), and framerates dynamically.
- **AE FPS Range & High-Speed Caveat**: Camera2 inspects `CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES` to select 60 FPS ranges when supported. On devices whose HAL restricts 60 FPS to `CameraConstrainedHighSpeedCaptureSession` (verified on Android 13 hardware), manual Pro controls (`EV`, `WB`, `Manual Focus`) are honestly locked and deferred with an explicit UI notice while 60 FPS is active.
- **Anti-Flicker (Antibanding)**: Queries `CONTROL_AE_AVAILABLE_ANTIBANDING_MODES` (`Auto`, `50Hz`, `60Hz`, `Off`) to suppress AC lighting flicker bands across lens switches.
- **Manual Controls**: Exposure compensation (`EV`), White Balance (`Auto` or Kelvin temperature with `COLOR_CORRECTION_TRANSFORM`), Focus (`Continuous` or manual diopter distance), Digital Zoom, Flash/Torch, Horizontal Mirror, 90°/180°/270° Rotation, and Auto-Rotate from physical phone orientation.
- **Foreground Service & Thermal Constraints**: Streaming runs inside an Android Foreground Service (`foregroundServiceType="camera|microphone"`, re-invoked cleanly if `RECORD_AUDIO` is granted mid-stream on Android 14+). Prolonged 1080p60/4K30 streaming generates camera/SoC heat; Android monitors `PowerManager` thermal status and reports `moderate`/`severe`/`critical` warnings to the desktop adaptive ladder (stepping down resolution/FPS immediately on `critical`). Aggressive OEM battery savers (Xiaomi/Oppo/Samsung) may still throttle background tasks if battery optimization is not exempted.

### Pure-Black OLED Ambient Display Mode
- Renders true `#000000` black across AMOLED/OLED displays to eliminate viewfinder glare and reduce display power draw/heat during long calls while retaining `FLAG_KEEP_SCREEN_ON`.
- Shows a low-opacity status readout (`#33FFFFFF` clock, battery, live badge) with periodic minute-level position drift to mitigate burn-in, plus a non-blocking tap-to-peek bar (`Re-dim` / `Exit Blackout` with 5s auto-dim).
- Selectable screen modes: **Keep Screen On**, **Dim Screen**, and **Pure-Black Ambient**.

### Adaptive Bitrate & Quality Ladder
- Desktop `AdaptiveQuality` monitors round-trip latency (`rttUs > 0`), packet drop rate (`PhoneStats.dropped`), and phone thermal state across **9 rungs**: `480p30 -> 480p60 -> 720p30 -> 720p60 -> 1080p30 -> 1080p60 -> 1440p30 -> 1440p60 -> 4K30`.
- Step-down uses a 10-second dwell (instant on critical thermal alert); step-up requires 30 seconds of clean measured stats and never exceeds the user's configured resolution/FPS ceiling.

---

## 3. Audio Monitor, PTS Sync & Windows `waveOut` Output (`ChannelRole::Audio = 3`)

- **Capture, Framing & Sample Rate Reporting**: Android `AudioRecord` captures uncompressed 16-bit little-endian mono PCM (`48,000 Hz` primary, `16,000 Hz` fallback), wraps each chunk in a 20-byte big-endian `PCMA` `AudioPacketHeader` (`pts_us` aligned to the same monotonic clock base as `VideoPacketHeader.pts_us` + `payload_len`), streams over TLS 1.3 `ChannelRole::Audio = 3` on TCP `48721`, and reports `audioSampleRate` in `PhoneMessage.State`.
- **Desktop VU Meter & Jitter/Drift Sync**: `phonecam-app` computes RMS and dBFS levels to drive a 16-segment logarithmic dBFS VU meter in the UI (10 green nominal segments `-60` to `-12 dBFS`, 4 amber headroom segments `-12` to `-3 dBFS`, 2 red clipping segments `> -3 dBFS`) and uses `pts_us` in `SyncEstimator` with adaptive jitter/drift sample compensation.
- **Windows `waveOut` Playback Routing (`crates/phonecam-app/src/audio_out.rs`)**:
  - Defaults to **Monitor Only** (`None` / `"monitor_only"`) so speakers never cause accidental microphone feedback.
  - Selecting a playback device (prioritizing virtual audio cables such as VB-Audio Virtual Cable `"CABLE Input"`, `"VB-Audio"`, `"VoiceMeeter"`, or `"default"` / named Windows playback devices) routes incoming PCM through an 8-slot pre-allocated WinMM `waveOut` ring buffer (`RING_SLOTS = 8`, `SLOT_CAPACITY_BYTES = 4096`) with zero per-packet heap allocations.
- **Roadmap**: A native OS-level **kernel virtual microphone driver** (avoiding third-party virtual audio cables like VB-Cable) remains on the Roadmap.

---

## 4. Experimental (Labs) — Local CV, Virtual Backgrounds & Low-End Controls

All Labs visual features live in `crates/phonecam-media` (`face_detect.rs`, `gesture.rs`, `ml_vision.rs`, `effects.rs`) and execute 100% locally with pre-allocated scratch buffers (`EffectsScratch`) and zero telemetry. `phonecam-media` always compiles the `ort` crate (`load-dynamic`, telemetry disabled) for optional runtime ONNX Runtime execution when `onnxruntime.dll` and `.onnx` models (`yunet.onnx` / `_int8bq.onnx` / `_int8.onnx` and `selfie_segmenter.onnx` / `_landscape.onnx` / `_int8.onnx`) are staged (via hardened `discover_ort_dylib` with optimization-level fallback avoiding ORT 1.20.x `Level3` rejection), and falls back cleanly to pure-Rust `FastCpuFallback` when absent. No OpenCV or libtorch. Effects are **disabled by default** (with 3D `.cube` LUT presets, Studio Vignette, and Audio controls also surfaced directly on the Camera/Output tabs).

### 4.1 Face Detection & One-Euro Auto-Framing (`phonecam-media::face_detect`, `ml_vision.rs`, `effects.rs`)
- **How it works**: With optional `yunet.onnx` + ONNX Runtime staged, `AsyncVisionPipeline` runs local YuNet face detection (returning bounding box + 5 facial landmarks `FaceLandmarks5`) off the decode thread via a triple-buffered `320×180` mailbox; otherwise the pure-Rust `FaceDetector` downsamples BGRA frames into a pre-allocated scratch grid (`MAX_GRID_W = 160`, `MAX_GRID_H = 120`), segments skin-tone regions with lighting-robust YCbCr/YCgCr thresholds, clusters connected components into fixed-capacity `CandidateRegion` storage, checks neck constriction for head crops, and enforces a mandatory eye-band Haar luma-contrast gate (preventing featureless warm walls from false-triggering).
- **One-Euro PTZ & Multi-Face Group Framing**: Uses a `OneEuroFilter` (`min_cutoff = 0.6`, `beta = 0.04`, `d_cutoff = 1.0`, responsive zoom settling) paired with floating-point sub-pixel bilinear crop scaling (`crop_bgra_with_scratch`), `zoom_override` reset after `LOST_FACE_RETURN_MS` (`2500 ms`), tracking lock/pause state, and an optional **Multi-Face Group Framing** (`group_framing`, off by default) toggle that expands the target framing box to keep multiple detected faces in shot.
- **Known limitations**: When running in `FastCpuFallback` without YuNet, detection relies on skin chrominance + eye-band contrast heuristics and depends on lighting and clear eye contrast.

### 4.2 Hand Gesture Recognition & Personal Calibration (`phonecam-media::gesture`)
- **How it works**: Uses head/neck exclusion, 4-direction border-aware integer 3-4 Chamfer distance transform + wrist-axis forearm severing (handling side-entering arms as well as bottom-entering arms), PCA alignment, convex hull solidity, smooth continuous radial contour features, a calibrated L2-regularized multinomial logistic classifier, and temporal hold grace/hysteresis (`500 ms` hold debounce + `1500 ms` cooldown).
- **Default `CoreThree` Mode vs `AllSix` (Selectable in Labs UI)**:
  - **Open Palm (✋)**: Lock / unlock tracking (only when Auto-Framing is active)
  - **Peace / V-Sign (✌)**: Toggle zoom (`1.0x <-> 2.0x`)
  - **Shaka / Call (🤙)**: Reset framing and zoom (`1.0x`)
  *(In `CoreThree`, `IndexPoint`, `PinchOk`, and `ThumbsUp` are explicitly rejected to minimize false triggers; switching to `GestureMode::AllSix` additionally enables `IndexPoint` `1.5x`, `PinchOk` `2.2x`, and `ThumbsUp` `1.0x <-> 2.0x` zoom toggle.)*
- **Personal Calibration (`GesturePrototypeBank`)**: Optional 5-sample per-pose recording (`+Palm`, `+V-Sign`, `+Shaka`, `Reset`) stores bounded (`MAX_GESTURE_PROTOTYPES = 96`) 22-D L2-normalized vectors locally in `%APPDATA%\PhoneCam\gesture_prototypes.json` and performs zero-alloc cosine similarity matching (`MIN_PROTOTYPE_COSINE = 0.88`, `MIN_PROTOTYPE_MARGIN = 0.05`) tailored to the user's hand shape and room lighting.
- **Status**: Off by default (`settings.hand_gestures = false`); emits translucent HUD chips on the desktop preview stage when enabled.

### 4.3 Virtual Background, Portrait Blur & Failure Policy (`phonecam-media::effects`, `ml_vision.rs`)
- **Modes (`BackgroundMode`)**: Reuses the `256×144` MediaPipe selfie segmentation matte with rotation/freshness-gated `MatteSmoother::smooth_with_gate` and Chroma+Luma joint-bilateral edge refinement across four modes:
  - **Blur** (`BackgroundMode::Blur`, default): Zero-alloc `1/4x` Dual-Kawase blur honoring continuous `blur_amount` (`0.10..=1.00`).
  - **Studio Dark** (`BackgroundMode::Solid(0x001E293B)`): Solid dark studio backdrop (requires active segmentation matte).
  - **Green Key** (`BackgroundMode::ChromaKey(0x0000B140)`): Studio green backdrop for downstream chroma keying in OBS/Zoom (outputs **opaque NV12**—PhoneCam Virtual Camera does **not** output an alpha transparency channel).
  - **Custom Image** (`BackgroundMode::Image`): Pre-resized static background image cached outside the 60 FPS hot path (requires active segmentation matte).
- **Failure Policy (`SegFailurePolicy`)**:
  - **Convenience** (default): `Blur` falls back to a torso-aware soft oval blur (`FALLBACK_OVAL_BOKEH_LABEL`); `Solid`/`ChromaKey`/`Image` pass the original camera feed through cleanly rather than pasting an oval cutout.
  - **Privacy-Safe Slate** (`PrivacySafe`): Outputs a solid `#18181B` slate whenever real segmentation is missing or stale.

### 4.4 2D Landmark AR Overlays (`phonecam-media::effects::ArOverlayMode`)
- **How it works**: Draws lightweight, zero-allocation 2D SDF overlays (`Off` default, `StudioGlasses`, `PrivacyVisor`, `FramingBadge`) anchored to YuNet's **5 facial landmarks** (`[right_eye, left_eye, nose_tip, right_mouth, left_mouth]`) via `apply_ar_overlay_with_landmarks`.
- **Honest scope**: These are **2D landmark-anchored overlays**, **not** a 3D deformable face mesh. Overlays hide automatically whenever YuNet 5-point landmarks are absent (so `PureRustOnly` / `FastCpuFallback` without YuNet does not render them).

### 4.5 Real 3D `.cube` Color LUTs & Studio Vignette (`phonecam-media::effects`)
- **How it works**: Zero-allocation-on-hot-path `17×17×17` RGB 3D LUT engine with **tetrahedral interpolation** (`Lut3D`, Q6 fixed-point hot path) and continuous strength blending (`0.0..=1.0`). Supports loading standard DaVinci Resolve / OBS `.cube` files (`Lut3D::from_cube_str`).
- **Built-in Presets**: `None / Off`, `Natural` (subtle filmic S-curve + highlight roll-off), `Warm Studio` (warm midtones with neutral blacks/whites), `Cool Corporate` (clean cool shadows with skin-hue protection), `Vibrant Streamer` (perceptual vibrance preserving skin hues), and `Monochrome` (BT.709 primaries + filmic S-curve).
- **Studio Vignette (`apply_studio_vignette`)**: Optional subtle corner darkening (`vignette_enabled = false` by default; max ~32% corner falloff at strength 1.0, applied at `0.85` when toggled on) that preserves center skin tones.
- **SIMD Output Parity**: When any Labs effect, AR overlay, vignette, or LUT is active, `bgra_to_nv12` converts the graded BGRA output back to NV12 using AVX2/SSE2 SIMD (with scalar fallback) so the virtual camera matches the preview frame-for-frame.

### 4.6 Low-End Compute & Eco Preview Controls (`VisionComputeMode`, `preview_eco_mode`)
- **AI Compute Policy (`VisionComputeMode`)**:
  - `PureRustOnly` (*Light · Pure-Rust · 0% GPU*): Runs pure-Rust heuristic CV only, zero ONNX sessions or GPU load.
  - `CpuOnly` (*Balanced · ONNX CPU · 0% GPU*, **default**): Runs ONNX Runtime CPU EP with bounded threads (`intra=2`, `inter=1`) so DirectML VRAM/GPU stays completely free.
  - `AutoDirectMl` (*GPU · ONNX DirectML*): Uses DirectML DX12 GPU/NPU EP on Windows with automatic CPU fallback.
- **AI Inference Rate (`vision_max_fps`)**: Switchable between `15 fps` (Light) and `30 fps` (Smooth).
- **Light GPU / Eco Preview (`preview_eco_mode`, off by default)**: Caps the desktop GPUI preview upload to `<=960px` max edge at `<=30 fps`, reducing UI GPU upload bandwidth on low-end GPUs while leaving the Virtual Camera feed at full native resolution and frame rate.
- **CPU/RAM Caveat**: Decoding runs on CPU (`openh264`), and heavy 1080p Labs FX (such as `PortraitBokeh+Matte`, ~47–50 ms single-threaded synthetic CPU) increase CPU load. For lower-end laptops or 4K30 streams, keep Labs effects off or select `PureRustOnly` + `15 fps` + `Eco Preview`.

---

## 5. Privacy & Local-Only Operation

- **Zero Telemetry**: No analytics, crash pings, or cloud endpoints.
- **Transport & Local Auth**: TLS 1.3 (`TLSv1.3` only) over TCP `48721` with `tlsCertSha256` QR/beacon certificate pinning, ephemeral 128-bit CSPRNG QR pairing token (5-minute TTL, single-use), DPAPI-protected 256-bit secret in `%APPDATA%\PhoneCam\devices.json`, `HMAC-SHA256` challenge-response, and monotonic `u64` replay protection on both session auth and `PairRequest`.
- **Log Redaction**: `redact()` strips contiguous hexadecimal runs of 32+ characters before writing logs. See [`SECURITY.md`](../SECURITY.md).
