# PhoneCam Pro & Labs Features Reference

This document describes the camera controls, Windows audio routing, and experimental Labs video processing available in PhoneCam, matching the actual implementation across `phonecam-media`, `phonecam-ui`, `phonecam-app`, `native/`, and `apps/android`.

> **Pipeline Scope Note:**
> - **Labs Visual Effects** (`Auto-Framing`, `Hand Gestures`, `Portrait Bokeh`, `Color LUTs`) are **off by default**. When all visual effects are off, `phonecam-app` writes decoded YUV directly to NV12 shared memory with zero extra copies. When **any** visual effect is enabled, `phonecam-app` runs the pre-allocated BGRA CV/effects pass even while minimized to the tray and converts the result back via `bgra_to_nv12` so **Virtual Camera consumers (OBS/Zoom/Discord) see the exact same output as the GPUI preview**.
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

### Unlocked Framerate & Dynamic Capabilities
- **Capability Probing**: Android queries `CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP`, `CONTROL_ZOOM_RATIO_RANGE`, and hardware `MediaCodec` `CodecCapabilities` to report supported resolutions, zoom bounds (including `< 1.0x` ultrawide when supported), and framerates dynamically.
- **AE FPS Range Selection**: Camera2 inspects `CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES` to select 60 FPS ranges when supported by the device sensor and current mode, and 30 FPS ranges otherwise.
- **Anti-Flicker (Antibanding)**: Queries `CONTROL_AE_AVAILABLE_ANTIBANDING_MODES` (`Auto`, `50Hz`, `60Hz`, `Off`) to suppress AC lighting flicker bands across lens switches.
- **Manual Controls**: Exposure compensation (`EV`), White Balance (`Auto` or Kelvin temperature with `COLOR_CORRECTION_TRANSFORM`), Focus (`Continuous` or manual diopter distance), Digital Zoom, Flash/Torch, Horizontal Mirror, 90°/180°/270° Rotation, and Auto-Rotate from physical phone orientation.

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

## 4. Experimental (Labs) — Local CV & Video Effects

All Labs visual features live in `crates/phonecam-media` (`face_detect.rs`, `gesture.rs`, `ml_vision.rs`, `effects.rs`) and execute 100% locally with pre-allocated scratch buffers (`EffectsScratch`) and zero telemetry. `phonecam-media` always compiles the `ort` crate (`load-dynamic`, telemetry disabled) for optional runtime ONNX Runtime DirectML/CPU execution when `onnxruntime.dll` and `.onnx` models are staged (via hardened `discover_ort_dylib`), and falls back cleanly to pure-Rust `FastCpuFallback` when absent. No OpenCV or libtorch. Effects are **disabled by default** (with 3D `.cube` LUT presets and Audio controls also surfaced directly on the Camera/Output tabs).

### 4.1 Face Detection & One-Euro Auto-Framing (`phonecam-media::face_detect`, `ml_vision.rs`, `effects.rs`)
- **How it works**: With optional `yunet.onnx` + ONNX Runtime staged, `AsyncVisionPipeline` runs local YuNet face detection off the decode thread via a triple-buffered `320×180` mailbox; otherwise the pure-Rust `FaceDetector` downsamples BGRA frames into a pre-allocated scratch grid (`MAX_GRID_W = 160`, `MAX_GRID_H = 120`), segments skin-tone regions in normalized YCbCr space, clusters connected components into fixed-capacity `CandidateRegion` storage, filters by aspect ratio, and scores upper-eye vs cheek luma contrast.
- **One-Euro PTZ Smoothing**: Uses a `OneEuroFilter` (`min_cutoff = 0.6`, `beta = 0.04`, `d_cutoff = 1.0`) for rock-steady framing when stationary and fast response on movement, paired with floating-point sub-pixel bilinear crop scaling (`crop_bgra_with_scratch`), reset support, and tracking lock/pause state.
- **Known limitations**: When running in `FastCpuFallback` without YuNet, detection relies on YCbCr skin chrominance + contrast heuristics and depends on lighting and background colors.

### 4.2 Hand Gesture Recognition (`phonecam-media::gesture`)
- **How it works**: Uses head/neck exclusion, integer 3-4 Chamfer distance transform wrist/forearm severing, PCA alignment, convex hull solidity, radial contour features, and a calibrated L2-regularized multinomial logistic classifier, gated by wall-clock millisecond debounce (`500 ms`) and refractory cooldown (`1500 ms`).
- **Default `CoreThree` Mode (High-Reliability)**:
  - **Open Palm (✋)**: Lock / unlock tracking (when Auto-Framing is active)
  - **Peace / V-Sign (✌)**: Toggle zoom (`1.0x <-> 2.0x`)
  - **Shaka / Call (🤙)**: Reset framing and zoom (`1.0x`)
  *(In `CoreThree`, `IndexPoint`, `PinchOk`, and `ThumbsUp` are explicitly rejected to minimize false triggers; `GestureMode::AllSix` additionally enables `IndexPoint` `1.5x`, `PinchOk` `2.2x`, and `ThumbsUp` `1.0x <-> 2.0x` zoom toggle.)*
- **Status**: Off by default; emits translucent HUD chips on the desktop preview stage when enabled.

### 4.3 Continuous Portrait Blur (`phonecam-media::effects`, `ml_vision.rs`)
- **How it works**: Zero-allocation downsampled `1/4x` Dual-Kawase blur honoring continuous `blur_amount` (`0.0..=1.0`). Uses the `256×144` MediaPipe selfie segmentation matte when `selfie_segmenter.onnx` + ONNX Runtime are staged; otherwise falls back to an explicitly labelled oval-blur fallback (`FALLBACK_OVAL_BOKEH_LABEL`) centered on the detected face.

### 4.4 Real 3D `.cube` Color LUTs (`phonecam-media::effects`)
- **How it works**: Zero-allocation-on-hot-path `17×17×17` RGB 3D LUT engine with **tetrahedral interpolation** (`Lut3D`) and continuous strength blending (`0.0..=1.0`). Supports loading standard DaVinci Resolve / OBS `.cube` files (`Lut3D::from_cube_str`).
- **Built-in Presets**: `None / Off`, `Natural` (subtle filmic S-curve + highlight roll-off), `Warm Studio` (warm midtones with neutral blacks/whites), `Cool Corporate` (clean cool shadows with skin-hue protection), `Vibrant Streamer` (perceptual vibrance preserving skin hues), and `Monochrome` (BT.709 primaries + filmic S-curve).
- **SIMD Output Parity**: When any Labs effect or LUT is active, `bgra_to_nv12` converts the graded BGRA output back to NV12 using AVX2/SSE2 SIMD (with scalar fallback) so the virtual camera stays locked at 60 FPS and matches the preview frame-for-frame.

---

## 5. Privacy & Local-Only Operation

- **Zero Telemetry**: No analytics, crash pings, or cloud endpoints.
- **Transport & Local Auth**: TLS 1.3 (`TLSv1.3` only) over TCP `48721` with `tlsCertSha256` QR/beacon certificate pinning, ephemeral 128-bit CSPRNG QR pairing token (5-minute TTL, single-use), DPAPI-protected 256-bit secret in `%APPDATA%\PhoneCam\devices.json`, `HMAC-SHA256` challenge-response, and monotonic `u64` replay protection on both session auth and `PairRequest`.
- **Log Redaction**: `redact()` strips contiguous hexadecimal runs of 32+ characters before writing logs. See [`SECURITY.md`](../SECURITY.md).
