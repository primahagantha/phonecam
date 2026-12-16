# AGENTS.md — PhoneCam System Architecture & Agent Standards

> **Canonical agent guide.** (`CLAUDE.md` is only a stub pointing here.) PhoneCam is an ultra-low-latency open-source webcam system turning Android devices into PC webcams: one native Rust process, GPUI rendering, in-process `openh264` decode, Windows Shared Memory seqlock framebus for the Media Foundation virtual camera, zero cloud dependencies.

Every agent/contributor must adhere to these invariants.

---

## 1. Non-Negotiable Architectural Invariants

### 1.1 Single Native Process Architecture
- Desktop app is **one native binary** (`phonecam.exe`), coordinated by `phonecam-app` (lifetime, Win32 message loop, tray, GPUI runtime).
- Do **not** spawn daemon/helper subprocesses or loopback HTTP/IPC servers (legacy port `48723` retired).

### 1.2 Single Decode Invariant
- Phone bitstreams are decoded **exactly once**, in-process via `openh264` in `phonecam-media`. Never decode twice.
- Planar YUV420P output is transformed simultaneously to: (1) **NV12** interleaved UV → Windows Shared Memory framebus (virtual camera); (2) **premultiplied BGRA** → GPUI `RenderImage` preview. Preview and virtual-camera feed are the same frame and cannot drift.

### 1.3 Shared Memory Framebus Contract
- Backing file `C:\ProgramData\PhoneCam\framebuffer-v2.bin` (grow-only, pre-allocated to 4K NV12 capacity on first open; never truncate — Windows rejects truncation while mapped).
- Header pinned at **68 bytes** packed (`#[repr(C, packed)]`): `magic=0x5043414D` (`PCAM`), `layout_version=2`, `width`, `height`, `stride_y`, `stride_uv`, `capacity`, `pts_us` (`u64`), `frame_index` (monotonic `u64`), `state` (`FrameState`: `0=Waiting`, `1=Live`, `2=Stale`, `3=Disconnected`), `mirror`, `rotation`, `seq` (seqlock: odd=write in progress, even=consistent), `payload_bytes`, `readers` (active reader count).
- Writer keeps `seq` odd during metadata/resolution reopens and never resets `seq = 0`, increments `seq` to odd before copying NV12 payload at offset 68, and increments to even after. Readers read `width`/`height`/`capacity` inside the seqlock retry loop with `Acquire` fencing. `readers` is updated **exclusively** by consumers (virtual camera DLL); the writer must **never** zero/reset it.
- Explicit ACLs on `C:\ProgramData\PhoneCam` (`BUFFER_DIR_SDDL` `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGX;;;AU)(A;;GRGX;;;LS)`) and `BUFFER_SDDL` `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;IU)(A;;GR;;;AU)(A;;GRGW;;;LS)` (aligned in Rust and C++): `IU` (`Interactive`) has `GRGW` so unelevated desktop runs can write even when created by an elevated installer/session (`Owner = BUILTIN\Administrators`); `AU` has read-only (`GR`) access; `LS` (`LocalService`) has `GRGW` to update `readers`.

### 1.4 Virtual Camera Driver Isolation
- `PhoneCamVirtualCamera.dll` (Win11 Media Foundation) runs inside `svchost.exe -k Camera` (`NT AUTHORITY\LocalService`); `PhoneCamDirectShowCam.dll` (Win10 DirectShow COM) runs in-process inside user-mode consumers. Both talk to the app only via the framebus file.
- Fail-safe slate: on link loss the framebus keeps publishing the last frame for 3.0 s, then a solid black NV12 frame with `state=Disconnected` (`3`). Both DirectShow and Media Foundation also enforce a 3.0 s local staleness fallback (`pts_us`/`frame_index` progression) so abrupt app termination switches to the disconnected slate. The device must never unregister/vanish.

### 1.5 Unified Transport Invariant (USB & Wi-Fi over TLS 1.3)
- USB is not a secondary code path. In both modes the phone connects via TCP `48721`; over USB PhoneCam automates `adb reverse tcp:48721 tcp:48721` (phone dials `127.0.0.1:48721`).
- All phone-facing channels (`Control=1`, `Video=2`, `Audio=3`) on TCP `48721` run inside **TLS 1.3** (`TLSv1.3` only; no TLS 1.2 or plaintext fallback). Desktop generates and persists an ECDSA P-256 (`prime256v1`) self-signed X.509 v3 DER cert + PKCS#8 key (`phonecam-core::tls::TlsIdentity`).
- Transport, handshake, auth, control, audio, and video parsing are identical across USB and Wi-Fi. `usb.available` and `usb.adbAvailable` are distinct states; never conflate them.

### 1.6 Authentication, Certificate Pinning & Monotonic Replay Protection
- Pairing (first contact): 128-bit CSPRNG QR token, 5-min TTL, single-use, explicit desktop approval. Handshake must **peek** without consuming pairing tokens when returning `busy`.
- Certificate pinning: `tlsCertSha256` (64 lowercase hex chars of `SHA-256(cert_der)`) is carried in `QrPayload`, `DesktopBeacon`, `PairingStatus`, and `ServerHandshakeResponse`. Android pins `SHA-256(cert.encoded)` in `X509TrustManager` and persists it per `serverId` in `IdentityStore` (loopback-only TOFU on `127.0.0.1` ADB first-time pairing).
- Session auth & secrets: 256-bit secret in `%APPDATA%\PhoneCam\devices.json` protected at rest with Windows DPAPI (`CryptProtectData`/`CryptUnprotectData`), `HMAC-SHA256(secret, serverNonce || clientNonce)`. `client_nonce` is a strictly monotonic persisted `u64` enforced on both session auth and `PairRequest`; Android persists nonces synchronously (`@Synchronized` + `.commit()`).

### 1.7 Adaptive Bitrate & Quality Ladder
- **9-rung ladder**: `480p30 -> 480p60 -> 720p30 -> 720p60 -> 1080p30 -> 1080p60 -> 1440p30 -> 1440p60 -> 2160p30` (`4K30`). Down-step: 10 s persistent latency/drops (instant on critical thermal alert). Up-step: 30 s clean stats.
- `AdaptiveQuality::pending` locks transitions until the phone confirms the requested rung. Never step above the configured ceiling.

### 1.8 Session State Machine
- `Idle -> Connecting -> Connected -> Streaming -> Reconnecting`. `Streaming` is entered **only** after ≥1 decoded frame is written to the framebus (live socket / `streaming: true` alone is insufficient).

### 1.9 Strict Zero-Telemetry & Local-Only Media Invariant
- Never transmit user data, audio, video, telemetry, crash reports, or analytics over the internet. Must work fully offline (air-gapped LAN / USB).
- Decoding, LUT grading, bokeh, auto-framing, and optional ONNX vision (see 1.12) run 100% locally in-process; ONNX Runtime is initialised with telemetry disabled.

### 1.10 PhoneCam Pro Processing & Controls Invariant
- Color LUT presets (Natural, Warm Studio, Cool Corporate, Vibrant Streamer, Monochrome) + custom `.cube` LUTs and Portrait Bokeh run on premultiplied BGRA with zero heap allocations on the 60 FPS hot path.
- Auto-framing: `OneEuroFilter` (`min_cutoff=0.6, beta=0.04, d_cutoff=1.0`), aspect-preserving sub-pixel crop (`CropRectF` / `& !1`), clamped to sensor bounds.
- Sensor updates (Exposure EV, White Balance Kelvin, focus diopter, Anti-Flicker) apply live without tearing down the session; physical camera/lens switches (`0.5x`, `1.0x`, `3.0x`, `Front`) cleanly reinitialize Camera2 + `H264Encoder` while keeping the TCP video channel open (`keepVideoChannel = true`).
- OLED pure-black `#000000` mode with per-minute anti-burn-in drift and tap-to-peek.

### 1.11 Privacy, Anonymity & Path Generality Invariant
- **Zero hardcoded personal paths** in source, tests, scripts, docs, config: no user dirs, usernames, machine drive letters, or device serials.
- Dynamic resolution: serial via `ANDROID_SERIAL` → `adb get-serialno` → parse `adb devices` (state `device`); tests skip gracefully when no device (`println!("SKIPPED: No Android device detected")`). ADB via `PHONECAM_ADB_PATH` → `dist/unpacked/adb.exe` → `PATH` → SDK locations (`ANDROID_HOME`/`ANDROID_SDK_ROOT`/`LOCALAPPDATA`). Artifacts via `PHONECAM_ARTIFACT_DIR` → `std::env::temp_dir()/phonecam-artifacts`. NDK via `ANDROID_NDK_HOME`/`ANDROID_NDK_ROOT`/SDK search. Ports via `PHONECAM_PORT` (defaults TCP `48721`, UDP `48720`).
- Only permissible fixed paths: `C:\ProgramData\PhoneCam\framebuffer-v2.bin` and `C:\Program Files\PhoneCam`.

### 1.12 Computer Vision, Face Tracking & OBSBOT Hand Gestures
- **Pure-Rust vision (`phonecam-media::face_detect`)**: zero heap allocations on premultiplied BGRA; pre-allocated grids (`MAX_GRID_W=160`, `MAX_GRID_H=120`, `MAX_GRID_CELLS=19200`). Pipeline: YCbCr skin chrominance → connected-component `CandidateRegion`s → AR $0.65\le AR\le1.35$ + min-area filter → Haar-like eye-line/cheek contrast verification.
- **Optional ONNX enhancement (`phonecam-media::ml_vision`)**: `phonecam-media` depends on the `ort` crate (`load-dynamic`; DirectML EP on Windows). The ONNX Runtime library (`onnxruntime.dll`/`.so`/`.dylib`) and models (YuNet face, MediaPipe selfie segmentation) are **discovered and loaded dynamically at runtime** with hardened lookup (`discover_ort_dylib`, avoiding untrusted CWD DLL hijacking); when absent it falls back cleanly to `FastCpuFallback` (the pure-Rust detector above). Do not claim "no ONNX dependency" — the crate is always compiled in; only the runtime library/models are optional (also `VisionConfig::disable_onnx`).
- PTZ smoothing: `OneEuroFilter` (`min_cutoff=0.6`, `beta=0.04`, `d_cutoff=1.0`, zoom `1.25..=2.35` auto-zoom / `1.0..=2.5` manual/preset range), target $(X_c,Y_c)\in[0.15,0.85]$, `AUTO_ZOOM_DEADBAND=0.06`, aspect-preserving sub-pixel crop, even-pixel alignment (`& !1`). Tracking lock freezes the crop (UI toggle or ✋ gesture).
- **OBSBOT gestures (`phonecam-media::gesture`)**: zero-allocation classifier using 3-4 Chamfer distance transform forearm severing, PCA alignment, convex hull/radial features, and a calibrated L2 multinomial logistic classifier with `500 ms` hold debounce + `1500 ms` cooldown. Default `CoreThree` mode supports 3 unambiguous gestures: ✋ Open Palm (tracking lock, requires Auto-Framing), ✌ Peace (zoom $1.0\times\leftrightarrow2.0\times$), 🤙 Shaka (reset $1.0\times$ @ 0.5,0.5) while rejecting ☝ Index / 🤏 Pinch / 👍 Thumbs Up; `AllSix` mode adds ☝ Index (1.5×), 🤏 Pinch (2.2×), 👍 Thumbs Up (zoom toggle). Confirmed gestures show non-blocking HUD chips (`StageContent`). Runtime is gated by `settings.hand_gestures` (default **false** — experimental, opt-in).

### 1.13 Multiplexed Low-Latency Audio Streaming & VU Metering
- Audio shares the unified TLS 1.3 TCP socket (port `48721`), tagged `ChannelRole::Audio=3` (Control=1, Video=2).
- Each packet starts with a fixed **20-byte big-endian `AudioPacketHeader`** (`magic="PCMA"` `0x50434D41`, `flags`, `channels=1`, `reserved=0`, `pts_us: u64` BE, `payload_len: u32` BE `0..=65536`), followed by uncompressed 16-bit signed LE mono PCM (48 kHz primary / 16 kHz fallback via Android `AudioRecord`; typically 2,048-byte chunks). Desktop `audio_out.rs` uses `pts_us` for A/V skew estimation and adaptive jitter/drift compensation.
- 16-segment LED VU meter (RMS/dBFS): 10 green ($-60$ to $-12$ dBFS), 4 amber ($-12$ to $-3$), 2 red ($>-3$).

### 1.14 Double-Buffered Frame Ring & Bounded Memory Management
- Decode loop uses ping-pong buffers (`scratch.bgra`/`scratch.spare`) so the GPUI mailbox never reads a buffer being written.
- `AppView::set_preview_in` retains `preview_image` **and** `previous_preview_image` across frames to prevent flicker/GPU-atlas-eviction races, calling `w.drop_image(...)` and dropping older frames via `Arc::try_unwrap`.
- Memory stays bounded/flat during prolonged 60 FPS sessions; never leak across frames or resolution shifts.

### 1.15 Dynamic Capabilities Negotiation & Unlocked 60 FPS AE Range
- Camera2 inspects `CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES` for `upper==60` (`[60,60]`, `[30,60]`); sets `CONTROL_AE_TARGET_FPS_RANGE` and MediaCodec `KEY_FRAME_RATE=60` + `KEY_CAPTURE_RATE=60`.
- Antibanding (`Auto`/`50Hz`/`60Hz`/`Off` from `CONTROL_AE_AVAILABLE_ANTIBANDING_MODES`) is re-asserted across lens handoffs and reconnects.
- Resolution/FPS limits are probed via `SCALER_STREAM_CONFIGURATION_MAP` + `CodecCapabilities` (up to 4K@30, 1080p@60, 720p@60) — no hardcoded tables; results update UI preset cards/resolution chips.

---

## 2. Workspace & Crate Organization

7 crates + 1 native Android project:

```
crates/
  phonecam-protocol/    # frozen wire contract: framing, HMAC-SHA256, packets
  phonecam-framebus/    # shared memory: 68B seqlock writer/reader, NV12
  phonecam-media/       # openh264 decode, SPS, converters, pacer, face/gesture/ml_vision, effects
  phonecam-core/        # listeners, UDP discovery, auth, adaptive ladder
  phonecam-ui/          # GPUI views, theme, stage/rail/status bar
  phonecam-app/         # Windows binary: tray, ADB supervisor, runtime
  phonecam-android-core/# Rust JNI cdylib for Android ABIs
apps/android/           # Kotlin Camera2 + MediaCodec H.264 app
dist/ scripts/ .agent/{rules,skills}/
```

Key modules: protocol=`framing.rs,messages.rs,lib.rs`; framebus=`writer.rs,reader.rs,nv12.rs,lib.rs`; media=`lib.rs,sps.rs,face_detect.rs,gesture.rs,ml_vision.rs,effects.rs`; core=`session.rs,pairing.rs,transport.rs,adaptive_quality.rs,tls.rs,lib.rs`; ui=`lib.rs,theme/{mod.rs,rules.rs},views/{mod.rs,actions.rs,effects.rs,panels.rs,panels_leaf.rs,preview.rs,state.rs,widgets.rs}`; app=`main.rs,lib.rs,runtime.rs,tray.rs,adb.rs,audio_out.rs,console.rs,diag.rs,logging.rs,settings.rs,updater.rs,vcam.rs`; android-core=`lib.rs`.

---

## 3. Build, Lint & Test Commands

```powershell
cargo check --workspace
cargo test --workspace            # per-crate: cargo test -p <crate> [-- --nocapture]
cargo test -p phonecam-app --test end_to_end
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

cargo run -p phonecam-app         # dev run; alternate port: $env:PHONECAM_PORT = 48791
cargo build --release -p phonecam-app

.\scripts\build-vcam.ps1        # Win11 MF + Win10 DShow + registrar + CTest suite
ctest --test-dir target\vcam-build -C Release --output-on-failure

.\scripts\build-android-core.ps1  # JNI .so for arm64-v8a, armeabi-v7a, x86_64
cd apps\android; .\gradlew.bat test lint; .\gradlew.bat assembleRelease; cd ..\..

Copy-Item target\release\phonecam.exe dist\unpacked\phonecam.exe -Force
makensis scripts\installer.nsi    # -> dist\installer\PhoneCam-Setup-<version>.exe
```

Live-device tests (skip gracefully with no phone): `$env:ANDROID_SERIAL="<serial>"; cargo test -p phonecam-app --test live_device_test -- --ignored --nocapture`. Env: `PHONECAM_ADB_PATH`, `PHONECAM_ARTIFACT_DIR` (default `%TEMP%\phonecam-artifacts`).

Optional benchmark example: `cargo run -p phonecam-media --example publish_bench` measures per-frame conversion time only (720p→1080p and 1080p planes); always record machine + method with any number taken from it.

---

## 4. Coding Conventions & Quality Guidelines

### 4.1 Zero-Allocation Media Hot Path
- Up to 60 FPS (>124 MB/s pixels): **zero dynamic allocations** (`Vec::new()`, `String::from()`, `format!()`) inside per-frame loops (decoders, converters, `face_detect` grids, `gesture` histograms). Pre-allocate at config/resolution change; transform YUV420P→NV12/BGRA with in-place strided copies.

### 4.2 Safe & Documented `unsafe` Code
- Every `unsafe` block needs a `// SAFETY:` comment: caller invariants, why alignment/data-race safety holds.
- Permitted only in: `phonecam-framebus` (shared-memory pointer arithmetic), `phonecam-media` (AVX2/SSE2 SIMD & D3D11VA probe), `phonecam-app` (Win32 tray/console/DPAPI), `phonecam-android-core` (JNI if needed).

### 4.3 Concurrency & Error Handling
- Use `parking_lot` (`Mutex`/`RwLock`) and `crossbeam_channel`. **Never hold a lock across `.await`, a channel send, or socket I/O.**
- Never `unwrap()`/`expect()` inside network loops, decoders, framebus updates, or render pipelines.
- Libraries: `thiserror` typed domain errors (`ProtocolError`, `FramebusError`, `MediaError`). `phonecam-app`: `anyhow::Result` + `.context("...")`.

### 4.4 GPUI & UI Ergonomics
- GPUI `RenderImage` needs **premultiplied BGRA** (plain RGBA swaps red/blue).
- Numeric readouts (FPS, bitrate, RTT, nonce) use `numeric_font()`/`tnum` tabular figures (no text jitter).
- Status bar: exactly one headline, priority `service_unreachable > error > no_phone > connecting > reconnecting > streaming > ready`.
- Gesture/status feedback renders as non-blocking translucent HUD chips (`StageContent`) over the live stage, auto-fading; audio level as the 16-segment LED VU meter (1.13) with tabular dBFS readouts.
- Retain `previous_preview_image` for safe texture replacement (1.14). Window close (`WM_CLOSE`) hides to tray (`ShowWindow(SW_HIDE)`) so the virtual camera stays active.

### 4.5 Android & JNI
- Camera2: release devices/sessions cleanly on stop and on camera switch.
- MediaCodec: hardware encoder input surface or reused direct byte buffers (avoid GC pauses).
- JNI hygiene: `DeleteLocalRef` all local refs in loops; clear pending Java exceptions before returning.

### 4.6 Logging & Privacy Discipline
- All log sinks run `redact()` (strips ≥32-char hex sequences). Never log pairing tokens, QR strings, secrets, or HMAC digests in cleartext — correlate with `sha256(secret)[0:8]` only. Log counts/timestamps/lengths; never dump raw payload/video buffers.

---

## 5. Semantic Commits & Pull Request Standards

Conventional Commits (commitlint-enforced): `<type>(<scope>): <imperative summary>` + optional body.

- Types: `feat` features · `fix` defect fixes · `perf` optimizations/allocation cuts · `refactor` structure-only · `test` tests · `docs` documentation · `style` formatting · `build` Cargo/Gradle/scripts · `ci` workflows · `chore` maintenance.
- Scopes: `(protocol)` wire/framing/HMAC · `(framebus)` shared memory/seqlock/NV12 · `(media)` openh264/SPS/pacer/colour · `(core)` transport/handshake/ladder · `(ui)` GPUI views/tokens/stage/status · `(app)` binary/tray/ADB/runtime · `(android)` Kotlin/Camera2/MediaCodec · `(vcam)` driver/registration/installer · `(deps)` dependency updates.
- Examples: `feat(media): implement zero-copy planar YUV420P to NV12 stride conversion` · `fix(core): preserve pairing token on busy response to allow retry` · `perf(framebus): eliminate atomic overhead in seqlock read validation` · `docs(protocol): document monotonic nonce replay protection rules`.
- Validation before PR: `cargo test --workspace` passes; `cargo clippy --workspace --all-targets -- -D warnings` zero warnings.

---

## 6. Semantic Versioning 2.0.0 & Automated Semantic Release

Version `MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`:

- **MAJOR**: incompatible API/wire changes, 68-byte header changes, breaking JNI signatures.
- **MINOR**: backward-compatible features (e.g. Anti-Flicker, 60 FPS unlock, new telemetry).
- **PATCH**: backward-compatible fixes (e.g. text clipping, Camera2 teardown order).
- **Pre-release**: hyphen + dot identifiers (`1.2.0-alpha.1`); glued (`1.0.0a`) is invalid and ranks below the release.

Commit→bump mapping: `fix`/`perf`→PATCH · `feat`→MINOR · `feat!`/`fix!`/`BREAKING CHANGE:`→MAJOR · `docs`/`refactor`/`test`/`chore`→none (unless paired).

Synchronize every bump across all four targets: (1) `Cargo.toml` `[workspace.package] version` (run `cargo check --workspace` to update `Cargo.lock`); (2) `apps/android/app/build.gradle.kts` `versionName` + `versionCode = MAJOR*10000 + MINOR*100 + PATCH`; (3) `scripts/installer.nsi` `OutFile "..\dist\installer\PhoneCam-Setup-X.Y.Z.exe"` + `DisplayVersion`; (4) `release-gate.json` `version` + `release_enabled`.

---

## 7. Release Gatekeeper & Contributor Transparency

- Routine commits/pushes to `master` never publish. Releases run only when `release-gate.json` has `"release_enabled": true` (with matching `"version"`); GitHub Actions then builds the matrix (Windows NSIS + portable ZIP, Linux tarball, Android universal + per-ABI APKs). Close the gate (`false`) in a follow-up commit after authorizing.
- Release notes: `.github/release.yml` + `scripts/generate-release-notes.py` → categorized changelog with commit/PR links and a contributor table (GitHub avatar `https://github.com/<username>.png`, username, commit count, profile link).
