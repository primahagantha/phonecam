# PhoneCam Campaign Creative & Launch Copy Pack

> Grounded 100% in verified repository facts (`README.md`, `CHANGELOG.md`, and `v1.5.2` UI assets). Every ad variation ships with a falsifiable test hypothesis naming the target metric, baseline comparison, and expected direction.

---

## 1. Grounded Fact Sheet & Guardrails

### Verified Facts (Safe to Cite)
- **Product**: PhoneCam (`v1.5.2`), dual-licensed open-source (`MIT OR Apache-2.0`), hosted at `github.com/primahagantha/phonecam`.
- **Video Output**: Up to `1080p@60` and `4K@30` over USB (`adb reverse tcp:48721 tcp:48721`) or Wi-Fi LAN (UDP `48720` beacon + QR pairing), decoupled resolution and frame rate selectors.
- **Desktop Footprint**: Single native Rust + GPUI executable (`phonecam.exe`), `~10.5 MB` release binary (`opt-level = 3`, `lto = "thin"`), `~50 MB` active RAM (RSS), DirectX 11 UI preview, bundled Inter and JetBrains Mono fonts.
- **Single-Decode Pipeline**: In-process `openh264` decodes each frame once, with AVX2/SSE2 SIMD color conversion feeding both the GPUI preview and the virtual camera simultaneously.
- **Open-Source Windows Virtual Cameras (`native/`)**:
  - Windows 11 (`22H2+`): C++17 user-mode Media Foundation (`PhoneCamVirtualCamera.dll`, `MFCreateVirtualCamera`).
  - Windows 10 (`1809+`): C++17 user-mode DirectShow COM filter (`PhoneCamDirectShowCam.dll`, YUY2/NV12/RGB24).
  - Lock-free `68-byte` packed seqlock shared memory (`framebuffer-v2.bin`) with a `3-second` fail-safe disconnect slate so calls do not drop the camera device on brief link loss.
  - Zero kernel drivers.
- **Pro Camera2 & Studio Features**: Physical lens switching (`0.5x`, `1.0x`, `3.0x`, `Front`), manual Exposure EV, White Balance Kelvin, manual focus diopter, `50Hz`/`60Hz`/`Auto` anti-flicker, `#000000` (0-nit) OLED blackout mode, `17x17x17` tetrahedral 3D `.cube` LUTs (5 built-in presets + custom `.cube` files), One-Euro Auto-Framing, optional local Labs effects (off by default).
- **Audio & Privacy**: Uncompressed 16-bit PCM (`48 kHz` / `16 kHz`) to a 16-segment dBFS LED VU meter + WinMM `waveOut` routing to VB-Audio Virtual Cable or playback devices. Offline-first on local LAN or USB, `128-bit` QR pairing token (5-min TTL), `HMAC-SHA256`, monotonic `u64` nonces, zero telemetry.
- **Compatible Apps**: OBS Studio, Zoom, Discord, Microsoft Teams, Google Meet, Chrome, Edge, Firefox.

### Explicit Exclusions (Never Claim)
- Do not cite fabricated download counts, user counts, or customer quotes.
- Do not cite an unverified millisecond glass-to-glass latency number or CPU percentage (`README.md` marks standardized benchmarks as pending).
- Do not claim a built-in Windows kernel virtual microphone driver (audio routing currently uses WinMM `waveOut` + VB-Cable; native virtual mic is on the roadmap).
- Do not claim macOS/iOS support today or production-finished Linux parity (Linux `v4l2loopback` is experimental).

---

## 2. Motion Assets Overview (`ads/`)

| Asset | Dimensions | Specs | Placement |
| :--- | :--- | :--- | :--- |
| `ads/phonecam-ad-launch-16x9.mp4` | `1280x720` | 60 FPS, 10.0s, H.264 `yuv420p` | Product Hunt, YouTube pre-roll, X/LinkedIn widescreen, landing page |
| `ads/phonecam-ad-launch-16x9.gif` | `800x450` | 20 FPS, palettegen GIF | GitHub README, Release notes, social embeds |
| `ads/phonecam-ad-social-1x1.mp4` | `1080x1080` | 30 FPS, 8.0s, H.264 `yuv420p` | X, LinkedIn, Instagram, Reddit feed placements |
| `ads/phonecam-ad-vertical-9x16.mp4` | `720x1280` | 30 FPS, 9.0s, H.264 `yuv420p` | TikTok, Instagram Reels, YouTube Shorts |

---

## 3. Google Search Responsive Search Ads (RSAs)

**Display URL Paths** (max 15 chars each):
- Path 1: `android-webcam` (14)
- Path 2: `open-source` (11)

### Headlines (15 total, max 30 chars each)
1. `Android Phone as 1080p60 Cam` (28) [Keyword / Outcome]
2. `Free Open-Source Phone Webcam` (29) [Offer / License]
3. `PhoneCam for Windows 10 & 11` (28) [Compatibility]
4. `1080p60 & 4K30 Over USB/Wi-Fi` (29) [Performance]
5. `Zero Watermarks on Every Call` (29) [Pain Removal]
6. `Skip the 480p Webcam Paywall` (28) [Comparison]
7. `10.5 MB Native Rust Webcam App` (30) [Architecture]
8. `Works in OBS, Zoom & Discord` (28) [Compatibility]
9. `User-Mode Virtual Camera DLL` (28) [Trust / Safety]
10. `3D .cube LUTs & Manual Camera2` (30) [Creator Feature]
11. `Offline Local USB & LAN Video` (29) [Privacy]
12. `DroidCam & Iriun OSS Alt` (24) [Competitor Intent]
13. `USB ADB Bridge for Low Jitter` (29) [Connection]
14. `Download PhoneCam on GitHub` (27) [CTA]
15. `Get Free Windows & APK Build` (28) [CTA]

### Descriptions (4 total, max 90 chars each)
1. `Stream 1080p60 or 4K30 from Android to OBS, Zoom, and Discord over USB or Wi-Fi.` (80)
2. `Single 10.5 MB Rust app with open-source Win10 DirectShow and Win11 MF virtual cameras.` (87)
3. `Adjust EV, white balance, focus, and 3D .cube LUTs locally. Free under MIT/Apache-2.0.` (86)
4. `Runs locally on Windows 10/11 over USB or Wi-Fi with zero telemetry. Download on GitHub.` (88)

**RSA Test Hypothesis**:
- *Metric*: CTR and GitHub release click-through rate on high-intent queries (`"android phone as webcam"`, `"droidcam alternative"`).
- *Comparison*: Pain-led headlines (`"Skip the 480p Webcam Paywall"`, `"Zero Watermarks on Every Call"`) pinned/weighted against feature-led headlines (`"1080p60 & 4K30 Over USB/Wi-Fi"`).
- *Expected direction*: Pain-led headlines increase CTR by 10% to 20% on competitor-alternative keywords, while spec-led headlines achieve higher conversion to installer downloads.

---

## 4. Social Feed Ad Variations (Meta / X / LinkedIn)

### Variation A: Pain Hook (Cold Audience · Streamers & Remote Workers)
- **Creative pairing**: `ads/phonecam-ad-social-1x1.mp4`
- **Meta Primary Text** (304 chars total; 84-char opening sentence fits inside the 125-char mobile fold):
  `Your Android phone already has a better sensor than most desk webcams. Use it at 1080p60 or 4K30 in OBS, Zoom, and Discord over USB or Wi-Fi without a 480p paywall or corner watermark. PhoneCam is a free, open-source Windows 10/11 desktop app (~10.5 MB) with user-mode virtual cameras and zero telemetry.`
- **Meta Headline** (35 chars): `1080p60 Android Webcam, Open Source`
- **Meta Description** (28 chars): `MIT/Apache-2.0 · Win 10 & 11`
- **X Post Copy** (223 chars):
  `Why pay monthly to unlock 1080p on your own phone camera? PhoneCam turns Android 8+ into a 1080p60 or 4K30 webcam for Windows 10/11 over USB or Wi-Fi. Free, MIT/Apache-2.0, zero watermarks: github.com/primahagantha/phonecam`
- **LinkedIn Intro** (145 chars):
  `Use your Android camera for Zoom, Teams, and Google Meet at full 1080p60. Open-source Windows 10/11 app, user-mode virtual camera, offline-first.`
- **LinkedIn Headline** (56 chars): `PhoneCam: Open-Source 1080p60 Android Webcam for Windows`
- **Test Hypothesis**:
  - *Metric*: Thumb-stop rate (3-second video views / impressions) and outbound CTR.
  - *Comparison*: Variation A (480p paywall + watermark pain hook) vs. Variation C (Creator studio controls hook) in cold Windows streamer/remote-work audiences.
  - *Expected direction*: Variation A outperforms Variation C on cold thumb-stop rate because the side-by-side 480p watermark comparison creates immediate recognition within the first 2 seconds.

---

### Variation B: OSS / Rust Engineering Hook (Developers & Systems Engineers)
- **Creative pairing**: `ads/phonecam-ad-launch-16x9.mp4` (or `ads/phonecam-ad-social-1x1.mp4` on square placements)
- **Meta Primary Text** (291 chars):
  `We replaced an Electron webcam stack with one ~10.5 MB Rust + GPUI binary using ~50 MB RAM. PhoneCam decodes H.264 once via openh264 and writes NV12 into a 68-byte seqlock shared-memory buffer for open-source C++17 Win10 DirectShow and Win11 Media Foundation virtual cameras.`
- **Meta Headline** (37 chars): `Single 10.5 MB Rust + GPUI Webcam App`
- **Meta Description** (24 chars): `Full C++17 & Rust source`
- **X Post Copy** (278 chars):
  `PhoneCam v1.5.2: single ~10.5 MB native Rust + GPUI desktop app (~50 MB RAM), single in-process openh264 decode, 68B packed seqlock SHM, and 100% open-source C++17 Win10 DirectShow + Win11 MF virtual cameras. Zero Electron, zero kernel drivers: github.com/primahagantha/phonecam`
- **LinkedIn Intro** (187 chars):
  `Built in Rust + GPUI + C++17: PhoneCam turns an Android device into a 1080p60/4K30 Windows virtual camera from a single ~10.5 MB native binary with zero kernel drivers and zero cloud dependencies.`
- **LinkedIn Headline** (60 chars): `Open-Source Rust + GPUI Webcam Stack (Win10/Win11 + Android)`
- **Test Hypothesis**:
  - *Metric*: GitHub star rate / click-to-repo conversion rate and engaged post saves.
  - *Comparison*: Variation B (architecture metrics: `~10.5 MB`, `~50 MB RAM`, `68-byte seqlock`, `C++17 VCam`) vs. Variation A in developer/Rust interest targeting on X and LinkedIn.
  - *Expected direction*: Variation B drives higher repo star conversion and lower cost-per-download among technical audiences than general consumer messaging.

---

### Variation C: Creator Value Hook (OBS Streamers & Video Creators)
- **Creative pairing**: `ads/phonecam-ad-launch-16x9.mp4` (highlights Auto-Framing + 3D `.cube` LUTs)
- **Meta Primary Text** (263 chars):
  `Dial in exposure EV, white balance Kelvin, manual focus, anti-flicker, One-Euro Auto-Framing, and 17x17x17 3D .cube LUTs directly in your webcam feed. PhoneCam runs 100% locally on your PC and Android phone over USB adb reverse or Wi-Fi, ready for OBS Studio and Discord.`
- **Meta Headline** (37 chars): `3D .cube LUTs & Manual Phone Controls`
- **Meta Description** (28 chars): `1080p60 USB · Zero Watermark`
- **X Post Copy** (248 chars):
  `Manual Camera2 controls (EV, Kelvin WB, focus, 50/60Hz anti-flicker), tetrahedral 3D .cube LUTs, One-Euro Auto-Framing, and a 0-nit OLED blackout mode on Android. PhoneCam feeds OBS Studio at up to 1080p60 or 4K30: github.com/primahagantha/phonecam`
- **LinkedIn Intro** (176 chars):
  `Load standard .cube color LUTs and lock manual exposure, focus, and white balance on your Android phone camera for desktop video calls and recording, with zero cloud processing.`
- **LinkedIn Headline** (61 chars): `Studio Color LUTs & Manual Camera2 Controls for Desktop Calls`
- **Test Hypothesis**:
  - *Metric*: 50% video completion rate and click-to-landing conversion on creator/OBS retargeting audiences.
  - *Comparison*: Variation C (LUT + Auto-Framing feature demo) vs. Variation A among users who engaged with video production or OBS content.
  - *Expected direction*: Variation C yields higher 50% video hold rate because the live LUT wipe and auto-framing crop demonstrate tangible studio control mid-stream.

---

## 5. Short-Form 9:16 Video Storyboard & Voiceover (TikTok / Reels / Shorts)

**Asset**: `ads/phonecam-ad-vertical-9x16.mp4` (`720x1280`, 30 FPS, 9.0s)
**Safe-Zone Spec**: All load-bearing titles, screenshots, and pills sit inside the cross-platform safe band (`x: 93..583`, `y: 165..900` on 720x1280, leaving top tabs, bottom caption/CTA stack, and right-hand action rail unobstructed).

### Beat-by-Beat Storyboard
| Time | Visual Layer | On-Screen Text (Static / Eased) | Spoken Voiceover (145 wpm, ~22 words) |
| :--- | :--- | :--- | :--- |
| `0.0s - 2.8s` | Optical iris blades open around PhoneCam logo over dark obsidian grid. | `Turn your Android phone into a 1080p60 webcam` / `Built in Native Rust + GPUI` | "Most phone webcam apps cap free video at 480p or stamp a watermark." |
| `2.8s - 6.2s` | Android Companion screen streams via animated `TCP 48721 · H.264` pulse into Desktop Studio screen + feature chips. | `USB or Wi-Fi. One Native App.` / `3D .cube LUTs` / `Auto-Framing` | "PhoneCam is open source, runs locally over USB or Wi-Fi at 1080p60, and supports 3D LUTs." |
| `6.2s - 9.0s` | Three studio guarantee cards stack cleanly above GitHub CTA pill. | `No 480p Paywall` / `No Kernel Drivers` / `MIT / Apache-2.0` / `github.com/primahagantha/phonecam` | "Zero watermarks, zero kernel drivers, free on GitHub." |

### Audio & Distribution Notes
- **Paid placements**: Bake clean voiceover + subtle minimal ambient pulse bed with a `0.8s` fade-out at the end.
- **Organic TikTok / Reels**: Export or upload muted/voice-only and attach trending studio/tech background audio natively in-app.

**Short-Form Test Hypothesis**:
- *Metric*: 3-second hold rate and average watch duration.
- *Comparison*: Spoken voiceover calling out the `480p` paywall in the first 2.5s vs. music-only silent visual render (`ads/phonecam-ad-vertical-9x16.mp4` as shipped).
- *Expected direction*: Adding the 22-word spoken hook raises 3-second hold rate by at least 15% on sound-on TikTok/Reels feeds while silent viewers still grasp the full message from the safe-zone cards.

---

## 6. Community Launch Post Drafts

### A. Show HN (`news.ycombinator.com`)
**Title** (75 chars):
`Show HN: PhoneCam, open-source Android webcam in Rust + GPUI and C++17 VCam`

**Body**:
```text
Hi HN,

I built PhoneCam to turn an Android phone (8.0+) into a 1080p60 or 4K30 webcam for Windows 10/11 over USB or Wi-Fi, without paywalled resolutions, watermarks, or closed-source drivers.

Repo: https://github.com/primahagantha/phonecam (MIT OR Apache-2.0, v1.5.2)

Architecture choices:
1. Single native desktop binary (~10.5 MB, ~50 MB RAM): Replaced an older Electron prototype with Rust + Zed's GPUI (DirectX 11). One binary owns the TCP/UDP listener, ADB reverse supervisor, H.264 decoder, audio monitor, tray icon, and UI.
2. Single-decode media path: In-process openh264 decodes the Annex-B stream once, converts YUV420P to NV12 and premultiplied BGRA via AVX2/SSE2 SIMD, and writes NV12 into a 68-byte packed seqlock shared-memory ring (C:\ProgramData\PhoneCam\framebuffer-v2.bin). If the phone disconnects, the framebus holds the last frame for 3 seconds before switching to a fail-safe slate so OBS or Zoom keeps the device open.
3. 100% open-source Windows 10 & 11 user-mode virtual cameras (native/): Windows 11 (22H2+) uses Media Foundation (MFCreateVirtualCamera). Windows 10 (1809+) uses a C++17 DirectShow COM source filter (YUY2/NV12/RGB24). No kernel drivers.
4. USB as first-class transport: Plugging in a cable triggers `adb reverse tcp:48721 tcp:48721`, so USB and Wi-Fi use the exact same TCP framing, 128-bit single-use QR pairing token, persistent 256-bit HMAC-SHA256 secrets, and monotonic u64 replay nonces.

Honest gaps and roadmap:
- H.264 decoding currently runs on CPU via openh264 (DXVA2/D3D11VA hardware decode is planned).
- Audio currently streams 48 kHz / 16 kHz PCM into a dBFS VU meter and WinMM waveOut (you can route it to VB-Audio Virtual Cable as a mic); a native kernel virtual microphone driver is on the roadmap.
- Linux (v4l2loopback) builds and runs experimentally; macOS/iOS are not implemented yet.

Happy to answer questions on GPUI on Windows, MFCreateVirtualCamera quirks, or the Camera2 60fps pipeline.
```

---

### B. `r/rust` Post Draft
**Title**:
`PhoneCam v1.5.2: Replacing Electron with a ~10.5 MB Rust + GPUI desktop app and 68B seqlock virtual camera`

**Body**:
```text
I wanted an open-source Android-to-PC webcam without Electron overhead or proprietary kernel drivers, so I built PhoneCam in Rust + GPUI (for Windows 10/11, with experimental Linux v4l2loopback).

Repo (MIT / Apache-2.0): https://github.com/primahagantha/phonecam

Technical highlights across the 7-crate workspace:
- `phonecam-app` + `phonecam-ui`: Single ~10.5 MB Windows executable (`lto = "thin"`, `codegen-units = 1`, ~50 MB RSS) using Zed's GPUI on DirectX 11 with bundled Inter and JetBrains Mono fonts. Double-buffered ping-pong frame buffers keep render memory flat at 60 FPS.
- `phonecam-media`: Single in-process `openh264` decode feeding both BGRA (for GPUI `RenderImage`) and NV12 (for shared memory) via AVX2/SSE2 SIMD, plus optional 17x17x17 tetrahedral 3D `.cube` LUTs and One-Euro auto-framing.
- `phonecam-framebus`: Lock-free 68-byte `#[repr(C, packed)]` seqlock writer over Windows shared memory, paired with open-source C++17 user-mode virtual cameras (`MFCreateVirtualCamera` on Win11, DirectShow COM filter on Win10).
- `phonecam-core` + `phonecam-protocol`: `TCP_NODELAY` + 256 KiB `SO_RCVBUF`, 3-packet bounded ingest queue with drop-to-latest-IDR catch-up, UDP 48720 discovery, and HMAC-SHA256 + monotonic `u64` replay protection.
- `phonecam-android-core`: JNI cdylib compiled via `cargo-ndk` for `arm64-v8a`, `armeabi-v7a`, and `x86_64`, paired with Kotlin Camera2 + MediaCodec on Android 8+.

Note on current limitations: `openh264` decoding runs on CPU today (DXVA2/D3D11VA hardware decode is planned), and audio routes through WinMM `waveOut` (compatible with VB-Cable) while a native virtual mic driver is on the roadmap. Feedback and PRs are welcome.
```

---

### C. `r/obs` Post Draft
**Title**:
`PhoneCam v1.5.2: Free, open-source 1080p60 & 4K30 Android webcam for OBS on Windows 10/11 (no watermarks, 3D .cube LUTs, USB or Wi-Fi)`

**Body**:
```text
If you want to use an Android phone as a clean camera source in OBS Studio without paying to unlock 1080p60 or dealing with watermarks, PhoneCam v1.5.2 is open source (MIT / Apache-2.0) and runs completely offline over USB or local Wi-Fi.

Download / source: https://github.com/primahagantha/phonecam

What works out of the box with OBS:
- Decoupled resolution & frame rate: Pick 4K@30, 1440p@60, or 1080p@60 independently based on what your phone's Camera2 sensor supports.
- Appears directly as "PhoneCam Camera" in OBS Video Capture Device on both Windows 11 (Media Foundation) and Windows 10 (DirectShow user-mode filter, zero kernel drivers).
- 3-second fail-safe slate: If your USB cable wiggles or Wi-Fi blips, the virtual camera holds the last frame for 3 seconds before fading to a slate instead of disappearing from your OBS scene.
- Studio controls without dropping the feed: Switch lenses (0.5x, 1x, 3x, Front), lock exposure EV, white balance Kelvin, manual focus, and 50Hz/60Hz anti-flicker live.
- Built-in 3D .cube LUTs & OLED blackout: Load standard OBS/DaVinci `.cube` files with a 0-100% strength slider, and toggle true 0-nit `#000000` OLED blackout on the phone screen during long streams.
- USB with zero Wi-Fi needed: Enable USB Debugging, plug in a cable, and PhoneCam bridges `adb reverse` automatically.

Caveats to know upfront: video decode currently runs on CPU via openh264 (so 4K30 needs a modern multi-core CPU), and phone mic audio routes via WinMM to VB-Audio Virtual Cable (`CABLE Input`) until a native virtual mic driver ships.
```
