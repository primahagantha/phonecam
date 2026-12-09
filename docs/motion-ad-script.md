# PhoneCam Motion Ad — Storyboard & Script ("Big Score")

> **Truthfulness & Compliance Rule:** Every feature, metric, and UI behavior in this storyboard corresponds directly to verified code in the repository (`crates/`, `native/`, `apps/android/`). No unverified latency figures, fake 3D face-mesh claims, alpha-transparency VCam claims, or hardware-decode claims are used.

- **Target Formats:** 16:9 (`1920×1080`, 60 fps) for YouTube / GitHub README / Website; adaptable 9:16 center-safe crop for Shorts/Reels.
- **Total Runtime:** 60 seconds (6 scenes × 10 seconds, or tight 45-second social cut).
- **Visual Language:** Matte obsidian (`#080B10`), optical sapphire-cobalt (`#3B82F6` / `#00F2FE`), emerald tally (`#00F5A0`), crisp **Inter** display headlines + **JetBrains Mono** telemetry badges. Matches [`promos/big-score/index.html`](../promos/big-score/index.html).
- **Audio Bed:** Clean, rhythmic minimal electronic pulse (118 BPM) + tactile mechanical shutter clicks, glass-snap transitions, and subtle low-pass bass sweep on the OLED Blackout scene.

---

## Scene-by-Scene Storyboard (60s Master Cut)

### Scene 1 (`0:00 – 0:08`) — The Hook: Ditch Paywalls & Kernel Bloat
- **Visual:** Rapid kinetic match-cut of common webcam frustrations (480p paywall lock, watermarked corner, spinning Electron loader) shattering into a sharp concentric PhoneCam optical lens aperture. Cut to `phonecam.exe` launching instantly (`12.27–13.00 MiB` native Rust + DirectX 11 GPUI window).
- **On-Screen Kinetic Type:**
  - `NO 480p PAYWALL.`
  - `NO WATERMARK.`
  - `NO ELECTRON BLOAT.`
  - Badge: `100% OPEN SOURCE · MIT / APACHE-2.0`
- **Voiceover (VO):** *"Your phone already has a better sensor than most webcams. Stop locking it behind subscriptions, watermarks, or closed kernel drivers."*

### Scene 2 (`0:08 – 0:18`) — Single-Decode Architecture & User-Mode VCam
- **Visual:** Clean 3D/2D node diagram tracing one Android `Camera2 + MediaCodec` H.264 stream over TCP `48721` into `phonecam.exe`, decoded **once** by `openh264` in-process, splitting simultaneously into:
  1. `framebuffer-v2.bin` (68-byte packed seqlock shared memory) -> `PhoneCamVirtualCamera.dll` (Win11 Media Foundation) & `PhoneCamDirectShowCam.dll` (Win10 DirectShow COM).
  2. Premultiplied BGRA -> GPUI DirectX 11 live preview.
- **On-Screen Kinetic Type:**
  - `SINGLE IN-PROCESS DECODE (openh264)`
  - `ZERO PREVIEW / VCAM DRIFT`
  - `WIN 10 DIRECTSHOW + WIN 11 MEDIA FOUNDATION (USER-MODE C++17)`
- **VO:** *"PhoneCam decodes your H.264 stream once inside a single native Rust process—feeding a 68-byte lock-free virtual camera for both Windows 10 and Windows 11 with zero BSOD-risk kernel drivers."*

### Scene 3 (`0:18 – 0:28`) — Security You Can Audit (Air-Gapped USB & Wi-Fi)
- **Visual:** Split-screen phone scanning desktop QR code + USB-C cable snapping in (`adb reverse tcp:48721`). Animated `TLS 1.3` packet capsules travel between phone and PC with `tlsCertSha256` fingerprint lock, DPAPI vault icon, and monotonic `u64` counter.
- **On-Screen Kinetic Type:**
  - `TLS 1.3 ONLY · NO PLAINTEXT FALLBACK`
  - `ECDSA P-256 PINNING + DPAPI SECRETS`
  - `AIR-GAPPED USB OR LAN WI-FI · ZERO TELEMETRY`
- **VO:** *"Plug in USB or scan a single-use QR over Wi-Fi. Every video, audio, and control packet runs over TLS 1.3 with certificate pinning and zero cloud servers."*

### Scene 4 (`0:28 – 0:40`) — Pro Camera2, 3D `.cube` LUTs & Audio PTS Sync
- **Visual:** Hands-on split of Android phone & Desktop `Camera` + `Output` tabs:
  - Switching lenses (`0.5x` -> `1.0x` -> `Front`) mid-stream (`keepVideoChannel`).
  - Sweeping `Natural` -> `Warm Studio` -> `Cool Corporate` -> custom `.cube` 3D LUT + subtle `Studio Vignette`.
  - Android screen snapping to `#000000` **OLED Blackout** with subtle dim status text while stream stays live.
  - 16-segment LED VU meter pulsing (`10 green / 4 amber / 2 red`) fed by 20-byte `PCMA` timestamped PCM audio (`48 kHz`) routed to VB-Cable (`CABLE Input`).
- **On-Screen Kinetic Type:**
  - `EV · KELVIN WB · MANUAL FOCUS · 50/60Hz ANTI-FLICKER`
  - `17×17×17 TETRAHEDRAL .cube LUTs`
  - `20B PCMA AUDIO PTS · 16-LED dBFS VU METER`
  - `0-NIT OLED BLACKOUT`
- **VO:** *"Dial in Kelvin white balance, manual focus, and real `.cube` 3D LUTs live. Drop your OLED screen to true black to stay cool on long calls, and monitor 48-kilohertz PCM audio with timestamped A/V sync."*

### Scene 5 (`0:40 – 0:52`) — Experimental Local Labs & Low-End Control
- **Visual:** Desktop `Labs` drawer expanding to show strictly local, opt-in controls:
  - **Auto-Framing** (`OneEuroFilter` PTZ + `Multi-Face Group Framing`).
  - **Virtual Background & Bokeh** toggling `Blur` -> `Studio Dark` -> `Green Key` (for downstream OBS chroma keying over opaque NV12) -> `Custom Image`, with `Privacy-Safe Slate` fallback badge.
  - **2D AR Overlays** (`Studio Glasses` / `Privacy Visor` / `Studio Badge` anchored to 5 YuNet facial landmarks).
  - **Hand Gestures** (`CoreThree` 0.5s hold ring + `Personal Calibration` `+Palm / +V-Sign / +Shaka`).
  - **Low-End & GPU Controls** switching `Pure-Rust (0% GPU)` / `ONNX CPU (0% GPU)` / `DirectML GPU` + `Eco Preview (<=960p @ 30fps)`.
- **On-Screen Kinetic Type:**
  - `LOCAL AI — ONNX OR PURE-RUST FALLBACK`
  - `VIRTUAL BACKGROUNDS (OPAQUE NV12 / CHROMA KEY)`
  - `PERSONAL GESTURE CALIBRATION · ECO PREVIEW`
- **VO:** *"Turn on opt-in Studio Labs—One-Euro auto-framing, portrait backgrounds with privacy-safe fallback, 2D landmark overlays, and calibrated hand gestures—all running locally with Pure-Rust, CPU, or DirectML modes."*

### Scene 6 (`0:52 – 1:00`) — Call to Action & Honest Scope
- **Visual:** Clean side-by-side of `PhoneCam Camera` active in OBS Studio, Zoom, Discord, and Microsoft Teams, resolving into the PhoneCam studio mark + GitHub URL.
- **On-Screen Kinetic Type:**
  - `PHONECAM — FREE. OPEN SOURCE. LOCAL.`
  - `WIN 10 (1809+) · WIN 11 (22H2+) · ANDROID 8.0+ · LINUX (EXP)`
  - `github.com/primahagantha/phonecam`
- **VO:** *"Built in Rust, GPUI, and C++17. No watermarks, no subscriptions, no telemetry. Download PhoneCam on GitHub."*

---

## Social / 30-Second Cutdown Mapping
For X / Reddit / Discord / Release Hero GIFs:
1. `0:00–0:05`: Hook (`No 480p paywall / Single native Rust + GPUI binary`).
2. `0:05–0:13`: Camera2 lenses + `.cube` LUTs + OLED Blackout.
3. `0:13–0:21`: TLS 1.3 USB/Wi-Fi + User-Mode Win10/Win11 VCam in OBS/Zoom/Teams.
4. `0:21–0:26`: Local Labs (`Auto-Framing`, `Virtual Background`, `Eco Preview`, `Pure-Rust / ONNX CPU`).
5. `0:26–0:30`: End card (`MIT / Apache-2.0` · `github.com/primahagantha/phonecam`).

---

## Production Notes (Claim Discipline)
- Never render "hardware H.264 decode" — label decode as `openh264 (CPU single-decode)`.
- Never claim virtual camera alpha transparency — label `Green Key` / `Blur` / `Solid` / `Image` outputs as `Opaque NV12 Virtual Camera`.
- Never label 2D AR overlays as 3D face meshes — label as `2D Landmark-Anchored AR (5 YuNet Points)`.
- When showing audio routing to OBS/Zoom/Discord, explicitly caption `WinMM waveOut -> VB-Audio Virtual Cable (CABLE Input)` rather than implying a built-in kernel mic driver.
