# CamWisp Benchmarks & Measurement Methodology

CamWisp separates **verified measurements** (recorded with exact hardware, build profile, and reproduction commands) from **reproducible measurement protocols** for end-to-end metrics that depend on a physical Windows + Android rig.

> **Honesty Rule:** Never publish estimated latency, CPU%, or memory numbers without an actual recorded run using the methodology below. Unmeasured cells must remain explicitly marked as not yet measured.

---

## Local call lab

Run `python scripts/call_lab.py --init target/call-lab` once. Use non-identifying machine and phone labels. Keep raw records local.

- In `calls.csv`, use `measured` with at least 100 space-separated optical latencies in milliseconds per run, or `skip` with a reason. Record unique FPS, CPU normalized to logical cores (0–100), RSS, startup and signed audio minus video skew. Record at least 60 minutes and ten reconnects. Use `pass` or `fail` for writer crash recovery and new reader checks.
- In `setup.csv`, use the eight assigned IDs, `yes` or `no` for keyboard use and completion, elapsed seconds and the blocking step for unfinished attempts.
- Run `python scripts/call_lab.py target/call-lab --report target/call-lab/report.txt`. Use a new output filename each time. Missing evidence, skipped runs or failed recovery checks return a nonzero status. A recorded setup failure still counts as an observation. Check the completion count and timings before making any product claim.

## 1. Recorded Baselines

### 1.1 Per-Frame Conversion Microbenchmark (`publish_bench`)
Command:
```powershell
cargo run -p phonecam-media --example publish_bench
```
*(Measures YUV420P -> NV12 / premultiplied BGRA conversion and scaling alone on synthetic 720p->1080p and 1080p->1080p frames, 200 iterations after 50 warmup iterations. Does not include H.264 decode, network I/O, or GPUI rendering.)*

| Mode | Dev Profile Baseline (`cargo run`, unoptimized) | Release Profile (`--release`, v1.6.0) |
| :--- | :--- | :--- |
| `allocate-every-frame` (720p->1080p) | `107.07 ms/frame` | **`6.09 ms/frame`** |
| `reuse-buffers` (720p->1080p) | `193.89 ms/frame` | **`4.75 ms/frame`** (`write_nv12` `0.05 ms`, `scale` `4.30 ms`, `write_bgra` `0.30 ms`) |
| `1080p nv12+bgra (preview on)` | `148.09 ms/frame` | **`0.83 ms/frame`** (`write_planes_nv12` `0.11 ms`, `write_planes_bgra` `0.71 ms`) |
| `1080p apply_lut_with_strength (1.0 / 0.5)` | — | **`5.68 ms/frame`** (`1.0`) · **`6.87 ms/frame`** (`0.5`) |
| `1080p bgra_to_nv12` | — | **`0.76 ms/frame`** |

*Baseline environment*: Intel i5-12500H, 23.7 GB RAM, Windows 11 Home (recorded in `README.md` / `docs/ENGINEERING-WRITEUP.md` §3.1).

### 1.2 Steady-State ADB Subprocess Reduction
- **Before (2 s polling)**: 30 `adb.exe` subprocess spawns/minute (+ `reverse --list` polls).
- **After (event-driven `host:track-devices-l` on `127.0.0.1:5037`)**: **0 subprocess spawns/minute** in steady state (`crates/phonecam-app/src/adb.rs`).

### 1.3 Verified v1.6.0 Artifact Sizes & Live Hardware Measurements
Recorded on **v1.6.0 ("Big Score")** release desktop + C++17 VCam DLLs + Android 13 hardware (`USB adb reverse` over TLS 1.3):

| Metric | Measured Value | Scope & Conditions |
| :--- | :--- | :--- |
| **Release `phonecam.exe`** | **`12,861,440` bytes (`12.27 MB`)** | `target\release\phonecam.exe` (`cargo build --release -p phonecam-app`) |
| **User-Mode VCam DLLs & Registrar** | **`51,712` bytes (`0.05 MB`)** each | `PhoneCamVirtualCamera.dll`, `PhoneCamDirectShowCam.dll`, `phonecam-vcam-register.exe` |
| **Android Rust JNI (`.so`)** | `arm64-v8a`: `743,872` B · `armeabi-v7a`: `528,568` B · `x86_64`: `734,040` B | `libphonecam_android_core.so` |
| **Debug APKs (Fresh v1.6.0)** | `arm64-v8a`: **`18,593,385` B (`17.73 MB`)** · Universal: **`19,911,005` B (`18.99 MB`)** | `assembleDebug`; release APKs not rebuilt in this QA pass |
| **Live Desktop RAM (720p30)** | **WorkingSet `111.31–111.37 MB`** (Private `148.34–148.35 MB`) | `phonecam.exe` streaming live H.264 1280×720 (`29.8 fps`, `3 ms` HUD latency) |
| **Live Desktop RAM (1080p60+FX+Audio)** | **WorkingSet `111.92–112.05 MB`** (Private `146.52–146.61 MB`) | Configured for 1080p60 + Labs FX + PCM audio |
| **Live Desktop CPU (720p30)** | **`~2.48%`** of 16-thread CPU | `1.984s` CPU time over `5s` sample during live 720p30 stream |
| **Live Hardware & Suite Verification** | `live_device_test` **PASS** (`47.54s`, `frame_index: 2173`) · `phonecam-vcam-probe.exe` **PASS** (5 NV12 frames, `3,110,400` B each, `luma=123..124`) · `end_to_end` **19/19 PASS** (`2.92s`) · `phonecam-media` **95/95 PASS** (`22.01s`) · `CTest` **1/1 PASS** (`0.04s`) | Full TLS 1.3, Camera2 Pro controls, OLED blackout, 5 LUTs + 2 Bokeh modes, 100-msg/`73.20ms` control flood, USB pull fail-safe + auto-reconnect |

### 1.4 Unreleased v1.6.1 ("Big Score v1") Build, Synthetic Vision Microbenchmark & Live QA
Command:
```powershell
cargo run --release -p phonecam-media --example vision_bench
```
*(Single-threaded synthetic CPU microbenchmark on `1920×1080` and `320×180` synthetic frames; does not measure multi-core GPU DirectML, H.264 decode, or live network/camera overhead.)*

| Metric / Kernel | Measured Value (`--release`) | Notes & CPU/RAM Caveats |
| :--- | :--- | :--- |
| **Unreleased `phonecam.exe` (v1.6.1 working tree)** | **`13,629,440` bytes (`13.00 MiB`)** | `+1,570,816` B (`+1.50 MiB`) vs prior `12,058,624` B unpacked baseline |
| **Built Release APKs (v1.6.1 Gradle pass)** | Universal **`3,993,658` B** · `arm64-v8a` **`2,676,038` B** · `armeabi-v7a` **`2,460,738` B** · `x86_64` **`2,666,200` B** | `.\gradlew.bat test lint assembleRelease` (`28 suites / 220 unit tests PASS`, `0` lint errors); JNI `.so` (`arm64-v8a` `743,872` B) unchanged |
| **`FaceDetector` (`320×180`, pure-Rust)** | **`p50 = 0.303 ms` · `p95 = 0.371 ms`** | 200 iterations after 10 warmup |
| **`GestureDetector CoreThree` (`320×180`, pure-Rust)** | **`p50 = 0.283 ms` · `p95 = 0.329 ms`** | 200 iterations after 10 warmup |
| **`PortraitBokeh+Matte` (`1080p`, 1/4 Dual-Kawase + bilateral)** | **`p50 = 46.946 ms` · `p95 = 50.066 ms`** | Single-threaded CPU at 1080p; at 60 fps (`16.6 ms` budget), use `Eco Preview` (`<=960p @ 30fps`) or `PureRustOnly`/`vision_max_fps = 15` on low-end PCs |
| **`LUT WarmStudio` (`1080p`, strength `1.0`)** | **`p50 = 6.457 ms` · `p95 = 9.393 ms`** | Q6 tetrahedral `17×17×17` LUT |
| **`AutoFraming` crop (`1080p`, `1.5x`)** | **`p50 = 8.241 ms` · `p95 = 9.944 ms`** | Bilinear sub-pixel crop (`crop_bgra_with_scratch`) |
| **Workspace & Live Hardware QA (Android 13 / `2201117TG`, USB ADB TLS 1.3)** | `clippy` 0 warnings · `phonecam-media` **99/99** + `vision_replay` **4/4** · `ui` **160/160** · `app` **145+4+19 E2E** · `live_device_test` **PASS (`54.38s`)** · live parity **`29.7 FPS`**, `decoded=221`, `Eco Preview (960×540)`, `Local AI (ONNX CPU)`, `48 kHz` audio (`sync_offset_ms = -37..-40 ms`) | Tested `LUT`, `Blur`/`Solid`/`ChromaKey` + `PrivacySafe`, `Auto-Framing` + `Group Framing`, `Hand Gestures`, `2D-AR`, `Vignette`, UDP `48720` beacon. *Not testable headlessly*: non-loopback LAN QR pair, physical 60fps AE (test phone normal AE caps at 30fps), interactive OBS/Zoom/Teams call, and physical camera visual accuracy of gestures/2D-AR. |

### 1.5 Verified v1.6.4 ("Nice Score") `--release` Microbenchmarks
Commands:
```powershell
cargo run --release --offline -p phonecam-media --example publish_bench
cargo run --release --offline -p phonecam-media --example vision_bench
```
*(200 iterations, single-threaded CPU; `vision_bench` runs with v1.6.4's upgraded 2×2/4×4 box-filter matte extraction, chroma-gated `MatteSmoother`, and edge despill enabled.)*

| Kernel / Path | Measured Value (`--release`) | Notes |
| :--- | :--- | :--- |
| **`720p→1080p allocate-every-frame`** | **`6.69 ms/frame`** | `publish_bench` |
| **`720p→1080p reuse-buffers`** | **`5.79 ms/frame`** | `write_nv12` `0.10 ms`, `scale` `5.47 ms`, `write_bgra` `0.50 ms` |
| **`1080p write_planes_nv12`** | **`0.20 ms/frame`** | Direct I420→NV12 (FX Off) |
| **`1080p write_planes_bgra`** | **`1.12 ms/frame`** | Direct I420→BGRA |
| **`1080p nv12+bgra (preview on)`** | **`1.60 ms/frame`** | Combined FX Off path |
| **`1080p apply_lut_with_strength (1.0 / 0.5)`** | **`8.25 ms` / `8.09 ms`** | `publish_bench` |
| **`1080p bgra_to_nv12`** | **`0.88 ms/frame`** | AVX2 fused 2×2 chroma |
| **`FaceDetector 320×180`** | **`p50 = 0.315 ms` · `p95 = 0.425 ms`** | `vision_bench` pure-Rust fallback |
| **`GestureDetector CoreThree 320×180`** | **`p50 = 0.302 ms` · `p95 = 0.409 ms`** | `vision_bench` pure-Rust fallback |
| **`PortraitBokeh+Matte 1080p`** | **`p50 = 51.906 ms` · `p95 = 59.302 ms`** | 4×4 box-filter + chroma gate + despill (exceeds 16.67 ms 60 fps budget; use Eco Preview / 30 fps) |
| **`LUT WarmStudio 1080p (1.0)`** | **`p50 = 6.440 ms` · `p95 = 8.908 ms`** | Q6 tetrahedral `17×17×17` LUT |
| **`AutoFraming crop 1080p (1.5×)`** | **`p50 = 9.176 ms` · `p95 = 11.406 ms`** | Bilinear sub-pixel crop |

Visual chart: [`assets/benchmarks-v1.6.4.svg`](../assets/benchmarks-v1.6.4.svg).

---

## 2. Reproducible End-to-End Methodology

Before publishing release numbers for v1.6.0+, run all four suites against a **release build** (`cargo build --release -p phonecam-app` + Android `assembleRelease` APK) and record:
- Desktop CPU, RAM, GPU, Windows build, and virtual camera backend (`Media Foundation` vs `DirectShow`)
- Android device model, SoC, Android API level, and active lens
- Transport (`USB adb reverse` vs `Wi-Fi 5 GHz`), Resolution/FPS rung, and Labs state (`Off` vs `LUT`/`Auto-Frame`/`Bokeh`)

### 2.1 Glass-to-Glass Latency (Stopwatch Dual-Clock Rig)
1. Display a high-refresh-rate millisecond stopwatch (e.g., 120 Hz / 240 Hz monitor or hardware LED timer) on a primary screen.
2. Mount the Android phone on a tripod aimed at the stopwatch.
3. Stream to `CamWisp Desktop` (`1080p60` USB, then `1080p60` Wi-Fi, then `4K30` USB) and display `CamWisp Camera` full-screen in OBS Studio / Windows Camera side-by-side with the stopwatch.
4. Capture **at least 20 high-shutter-speed photographs** framing both the physical stopwatch and the virtual camera preview simultaneously.
5. For each capture, compute `delta_ms = T_source - T_vcam_preview`.
6. Report **median, p95, min, and max** across all 20+ frames (never cherry-pick a single best frame).

### 2.2 Host CPU Usage
1. Stream continuously for **60 seconds** at `1080p60` (Labs Off) and `1080p60` (LUT + Auto-Framing On), plus `4K30` (Labs Off), with OBS actively consuming `CamWisp Camera`.
2. Sample normalized process CPU usage at 1 Hz in PowerShell:
   ```powershell
   $cores = (Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors
   Get-Counter '\Process(phonecam)\% Processor Time' -SampleInterval 1 -MaxSamples 60 |
     ForEach-Object { [math]::Round($_.CounterSamples[0].CookedValue / $cores, 2) }
   ```
3. Report **mean and p95 total system CPU %** alongside `svchost.exe` Camera Frame Server overhead.

### 2.3 Desktop Memory (RSS / Working Set) & Leak Check
1. Sample `WorkingSet64` and `PrivateMemorySize64` at `t = 0 min` (idle), `t = 1 min` (streaming started), `t = 5 min`, `t = 30 min`, and `t = 60 min`:
   ```powershell
   Get-Process phonecam | Select-Object Name,
     @{N='WorkingSetMB';E={[math]::Round($_.WorkingSet64/1MB,2)}},
     @{N='PrivateMB';E={[math]::Round($_.PrivateMemorySize64/1MB,2)}}
   ```
2. Verify memory remains bounded across resolution rung transitions (`480p30` <-> `1080p60` <-> `4K30`) and preview enable/disable toggles.

### 2.4 60-Minute Soak & Recovery Test
1. Stream `1080p60` over USB for 30 minutes and Wi-Fi for 30 minutes with audio + VU metering enabled.
2. Mid-session, test:
   - Unplugging USB and verifying the **3.0-second hold** -> black `Disconnected` slate in both Media Foundation (`svchost`) and DirectShow.
   - Reconnecting USB/Wi-Fi and confirming automatic TLS 1.3 handshake + stream resumption without restarting OBS.
   - Switching lenses (`0.5x`, `1.0x`, `3.0x`, `Front`) and toggling OLED pure-black mode.
3. Verify zero crashes, zero stuck `svchost` frame-server handles, and A/V skew remaining within the desktop sync buffer target (`<= ±25 ms` steady state).
