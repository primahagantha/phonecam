# CamWisp Architecture (Rust + GPUI)

This document explains how the pieces fit together and **why** each boundary sits where it does — including the ones that were moved from the legacy Electron build and the ones that were kept.

---

## 1. The one-sentence shape

> A phone captures and encodes; one native Rust process decodes once and publishes to two places: the Windows virtual camera framebus and its own GPUI window.

```mermaid
flowchart TD
    subgraph Android["Android Phone (Client)"]
        Cam["Camera2 API (YUV_420_888)"]
        Mic["AudioRecord (PCM 48kHz / 16kHz)"]
        Enc["Hardware MediaCodec (H.264 Annex-B)"]
        JNI["phonecam-android-core (Rust JNI)"]
        Cam --> Enc --> JNI
        Mic --> JNI
    end

    subgraph Link["Transport Channels (TLS 1.3)"]
        WiFi["Wi-Fi LAN (UDP 48720 Beacon + TLS 1.3 TCP 48721)"]
        USB["USB Cable (ADB Reverse tcp:48721, TLS 1.3)"]
    end

    JNI --> WiFi
    JNI --> USB

    subgraph Desktop["CamWisp Desktop (Single Native Process)"]
        Auth["TLS 1.3 + Auth (HMAC-SHA256, Replay Guard, DPAPI)"]
        Dec["In-Process Single Decode (openh264 CPU)"]
        Audio["Audio PTS Sync Buffer + dBFS VU Meter + WinMM waveOut"]
        Shm["Windows Shared Memory (68-byte Header, Seqlock, Opaque NV12)"]
        Labs["Labs BGRA Pipeline (Auto-Frame / Bg / 2D AR / Gestures / LUT / Vignette)"]
        UI["GPUI GPU Preview (DirectX 11 Surface · Optional Eco <=960p30)"]

        Auth --> Dec
        Auth --> Audio
        Dec -->|"NV12 (Zero-Copy when Labs Off)"| Shm
        Dec -->|"Premultiplied BGRA"| Labs --> UI
        Labs -->|"bgra_to_nv12 (when Labs On)"| Shm
    end

    WiFi --> Auth
    USB --> Auth

    subgraph VCamService["Windows Camera Frame Server (svchost.exe)"]
        DLL["PhoneCamVirtualCamera.dll (Media Foundation)"]
    end

    Shm -->|"framebuffer-v2.bin"| DLL

    subgraph Apps["Target Applications"]
        Consumer["OBS Studio / Discord / Google Meet / Zoom"]
    end

    DLL -->|"Virtual Camera Stream"| Consumer
```

---

## 2. What moved, and what did not

### The decode is single

The legacy Electron build decoded the stream **twice**: a C++ core decoded to NV12 for the virtual camera, and the renderer decoded the phone's original H.264 again with WebCodecs for the preview. That meant two decoders, two failure modes, and an IPC hop carrying the bitstream.

In PhoneCam, `openh264` runs once in `phonecam-media`. Its decoded planar YUV420P output goes to `phonecam-framebus` as NV12 and to the GPUI window as premultiplied BGRA.

### In-process decoding vs temp-file muxing

The legacy C++ core muxed each group of pictures into a fragmented MP4 on disk and read it back through a Media Foundation Source Reader (~24 ms overhead per batch). `phonecam-media` decodes H.264 Annex-B directly in process via `openh264` — no container, no temp file, and independent of machine-installed MFTs.

### The virtual camera DLL is separate, on purpose

Windows instantiates software camera sources **itself** inside the Camera Frame Server process (`svchost.exe -k Camera`, running as `NT AUTHORITY\LocalService`). `PhoneCamVirtualCamera.dll` is loaded there, not inside `camwisp.exe`, so it cannot share `camwisp.exe`'s heap.

> **100% Open-Source C++ Source:** The full C++17 source for `PhoneCamVirtualCamera.dll` (Windows 11 Media Foundation), `PhoneCamDirectShowCam.dll` (Windows 10 DirectShow COM), and `phonecam-vcam-register.exe` (auto-detect registrar) lives in `native/virtual-camera/`, `native/directshow-camera/`, and `native/shared/`. All three binaries are compiled from source via CMake (`scripts/build-vcam.ps1`) in CI and local builds, with zero closed `.dll`/`.exe` blobs tracked in Git.

Because the DLL runs out-of-process, the shared-memory framebus is a **second, independent wire contract**, pinned byte-for-byte in `phonecam-framebus`:

- 68-byte packed header (`#[repr(C, packed)]`, fields: `magic`, `layout_version`, `width`, `height`, `stride_y`, `stride_uv`, `capacity`, `pts_us`, `frame_index`, `state`, `mirror`, `rotation`, `seq`, `payload_bytes`, `readers`), enforced with a `const` size assertion and field-offset tests;
- `magic = 0x5043414D`, `layout_version = 2`, `FrameState` (`0=Waiting`, `1=Live`, `2=Stale`, `3=Disconnected`), NV12 payload starting at offset 68;
- **grow-only** backing file (`C:\ProgramData\PhoneCam\framebuffer-v2.bin`) pre-allocated to 4K NV12 capacity with restrictive directory ACLs and matching Rust/C++ SDDL (owner, administrators and SYSTEM have full file access, `LS` has `GRGW` for `readers`);
- `capacity`, not file size, bounds every read, and live resolution reopens keep `seq` odd without resetting `seq = 0`;
- `readers` is written **only** by consumer readers and never reset by the writer.

---

## 3. The three channels

| Channel | Port / Path | Between | Framing |
| --- | --- | --- | --- |
| Discovery | UDP `48720` | phone <-> desktop | one JSON datagram per packet (`tlsCertSha256`, `capabilities`) |
| Service | TCP `48721` (**TLS 1.3**) | phone <-> desktop | `u32`-length JSON control (`Role 1`), `u32 totalLen` + 24B header video (`Role 2`), 20B BE `PCMA` PTS header + PCM audio (`Role 3`) |
| Frame bus | `C:\ProgramData\PhoneCam\framebuffer-v2.bin` | `phonecam-app` -> `PhoneCamVirtualCamera.dll` | 68-byte header + seqlock + NV12 |

The legacy loopback IPC channel (`TCP 48723`) is retired because the UI and core live in the same process.

---

## 4. Authentication & Pairing Handshake

`IP + fixed password` is never accepted:

1. **TLS 1.3 & Certificate Pinning**: All TCP `48721` channels run over TLS 1.3 (`TLSv1.3` only) using a persisted ECDSA P-256 self-signed X.509 certificate (`phonecam-core::tls::TlsIdentity`). Its fingerprint (`tlsCertSha256`, 64 lowercase hex chars) is included in `QrPayload`, `DesktopBeacon`, `PairingStatus`, and `ServerHandshakeResponse`, and pinned by Android's `X509TrustManager` (with loopback-only TOFU on `127.0.0.1` ADB first-time pairing).
2. **First contact** uses a 128-bit CSPRNG one-time token from the QR code (5-minute TTL, single-use) plus explicit user approval on the PC.
3. **Subsequent sessions** authenticate via `HMAC-SHA256(secret, serverNonce || clientNonce)` using a 256-bit per-device secret stored in `%APPDATA%\PhoneCam\devices.json` protected at rest via Windows DPAPI (`CryptProtectData`/`CryptUnprotectData`).
4. **Replay protection** enforces a strictly monotonic `u64` `client_nonce` persisted across phone reboots on both session auth and `PairRequest`.

Two invariants are load-bearing:
- **`busy` must not spend the token**: the handshake peeks at the token without consuming it before returning `busy`, so transient retries still succeed.
- **`pairRequest` HMAC is not authorization**: it only proves the caller saw the fresh server nonce; authorization comes from human approval plus the one-time token.

```mermaid
sequenceDiagram
    autonumber
    participant Phone as Android App
    participant Desktop as CamWisp Desktop
    participant VCam as Media Foundation Virtual Camera

    Note over Phone,Desktop: Phase 1: Discovery & Pairing
    Desktop->>Phone: UDP 48720 Beacon broadcast (nonce, port, fingerprint)
    Phone->>Desktop: TCP 48721 Connect (Client Hello)
    Desktop-->>Phone: Challenge Nonce (Server Nonce)
    Phone->>Desktop: Pair Request (HMAC-SHA256 + 128-bit One-Time QR Token)
    Desktop-->>Phone: Pair Response (Session Secret + Confirmation)

    Note over Phone,Desktop: Phase 2: Live Video Streaming
    Phone->>Desktop: Start Stream Request (Codec: H.264)
    Desktop-->>Phone: Stream Ack & Bitrate Parameters
    loop Active Capture & Decode
        Phone->>Desktop: H.264 Annex-B NAL Units (TCP 48721)
        Desktop->>Desktop: Single In-Process Decode (openh264)
        Desktop->>VCam: Atomic Seqlock Write (framebuffer-v2.bin NV12)
        Desktop->>Desktop: Blit Premultiplied BGRA to GPUI Surface
    end

    Note over Phone,Desktop: Phase 3: Adaptive Quality Feedback
    Desktop-->>Phone: Stats Ack (rttUs, packet drops, thermal state)
    opt Congestion or Thermal Pressure
        Desktop->>Phone: Set Video Quality (Step down ladder)
        Phone-->>Desktop: Quality Changed Confirmation
    end
```

---

## 5. Session State Machine

`state.phase` is a claim about whether decoded frames are flowing:

| Phase | Meaning |
| --- | --- |
| `idle` | No phone connected. |
| `connecting` | Handshake/channel setup in progress. |
| `connected` | Transport up, not streaming video yet. |
| `streaming` | At least one decoded frame has been published for the current stream. |
| `reconnecting` | Link dropped; waiting for the phone to reconnect. |
| `error` | Last attempt failed with an actionable error. |

Opening a video socket or receiving a phone-side `streaming: true` flag is necessary but **not sufficient** to enter `streaming` — only a decoded frame advances the phase. Conversely, `streaming: false` from the phone demotes the phase immediately.

---

## 6. Adaptive Quality Ladder

The 9-rung ladder lives in `phonecam-core` (`480p30 -> 480p60 -> 720p30 -> 720p60 -> 1080p30 -> 1080p60 -> 1440p30 -> 1440p60 -> 4K30`) because the phone owns encoder/thermal telemetry while the desktop owns round-trip time and decode state:

- **Hysteresis**: 10 seconds of sustained drops/latency to step down (instant on critical thermal alerts), 30 continuous seconds of clean measured stats (`rtt_us > 0`) to climb back up.
- **Confirmation lock**: `AdaptiveQuality::pending` blocks additional transitions until the phone confirms the requested rung.
- **Ceiling respected**: Never steps above the user's configured resolution/FPS cap.

---

## 7. UI & Windows System Tray

The GPUI window is divided into three regions:
- **Status bar**: single priority-ordered headline (`service_unreachable` > `error` > `no_phone` > `connecting` > `reconnecting` > `streaming` > `ready`).
- **Stage**: live preview (always visible, never hidden in a tab), QR pairing card, or next-step guidance.
- **Right rail**: Setup, Capture, Publish, and Diagnostics tabs.

`RenderImage` expects **premultiplied BGRA** (using RGBA swaps red and blue channels, pinned by `DecodedFrame::write_bgra` unit tests).

Because GPUI 0.2.2 only ships a status bar item on macOS, `phonecam-app` owns a hidden Win32 message-only window (`Shell_NotifyIcon`) for the Windows notification tray. Closing the window hides it (`ShowWindow(SW_HIDE)`) so the virtual camera keeps publishing while consumers hold the device; **Quit** lives in the tray menu.

---

## 8. Recovery & Fail-Safe Slate

The virtual camera device must never disappear when a cable is unplugged or Wi-Fi drops:
1. Link loss keeps the last valid frame visible for a 3.0-second grace period.
2. After 3.0 seconds with no frames, the core publishes a black NV12 slate with `state = Disconnected` (`3`) so consumers see a clean disconnected state instead of a frozen frame; both DirectShow and Media Foundation DLLs also enforce a 3.0-second local staleness check if the desktop process terminates unexpectedly.
3. The phone re-dials with backoff; as soon as a new frame decodes, streaming resumes seamlessly.

---

## 9. Unified USB & Wi-Fi Transport

USB is **not** a separate protocol path. Over USB, `phonecam-app` runs `adb reverse tcp:48721 tcp:48721`, allowing the phone to dial `127.0.0.1:48721` using the exact same handshake, framing, and authentication path as Wi-Fi.

`usb.adb_available` (whether `adb.exe` can run) and `usb.available` (whether a device is physically attached) are tracked independently so missing cables are never misreported as missing tools.

---

## 10. Logging & Parallel Runs

- **Log redaction**: `redact()` scrubs contiguous hex strings of 32+ characters so tokens, secrets, and HMAC digests never appear in logs.
- **Alternate port**: `PHONECAM_PORT` overrides the default TCP `48721` service port and updates both the QR pairing payload and discovery advertisements dynamically.

---

## 11. Platform Status & Roadmap

Only the virtual camera output layer is platform-specific; protocol, core session state, and `openh264` decoding are already cross-platform:

| Platform / Feature | Mechanism | Status |
| --- | --- | --- |
| Windows 11 (`22621+`, `x64`) | Open-source C++17 Media Foundation (`MFCreateVirtualCamera`) | **Supported** |
| Windows 10 (`17763+`, `x64`) | Open-source C++17 DirectShow user-mode COM (`PhoneCamDirectShowCam.dll`) | **Supported** |
| Android (`API 26+`) | Camera2 + `MediaCodec` + Rust JNI | **Supported** |
| Windows Audio Output | WinMM `waveOut` (`crates/phonecam-app/src/audio_out.rs`) -> VB-Cable / playback devices + 16-segment dBFS VU meter | **Supported (Playback / VB-Cable)** |
| Linux (`x64`) | `v4l2loopback` (`/dev/video10` / `PHONECAM_V4L2_DEVICE`) NV12 `ioctl`/`write` + software mirror/rotation | **Experimental** (CI-compiled; live Linux test pending) |
| macOS (`12.3+`) | CoreMediaIO camera extension | **Roadmap** |
| Kernel Virtual Microphone | Native virtual audio capture driver | **Roadmap** (currently `waveOut` / VB-Cable + UI VU monitor) |
| iOS | Native iOS capture client | **Roadmap** |
