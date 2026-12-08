# One decode, two outputs: the PhoneCam framebus, honestly

> **Draft engineering write-up for later publication by the maintainer**
> (target audiences: r/rust, Show HN). This document was prepared as a
> draft only. It does not announce anything new, and it deliberately
> separates what is measured today from what is still a plan.
> Every measured number below carries its source: a repository
> document, a build/probe report recorded on the project board, or a
> release-asset listing quoted in the README. Anything not measured
> is labelled *"not yet measured automatically"* rather than filled
> in with a plausible-sounding estimate.

PhoneCam turns an Android phone into a Windows webcam. The phone
encodes H.264 with its hardware `MediaCodec`; a single native Rust
process on the desktop decodes that stream **exactly once** with
`openh264`, then publishes the *same* decoded frame to two places:

1. an NV12 shared-memory **framebus** that feeds the Windows virtual
   camera (`PhoneCamVirtualCamera.dll` on Windows 11 via Media
   Foundation, `PhoneCamDirectShowCam.dll` on Windows 10), and
2. premultiplied BGRA for the desktop app's own GPUI preview.

Preview and virtual-camera output therefore cannot drift apart:
there is only one decoder and one decoded frame per picture.

## TL;DR — what works today, and what does not

**Working today (supported platforms):**

- Windows 11 (22H2+) and Windows 10 (1809+) desktop, Android 8.0
  (API 26+) phone client, over one unified transport: the phone
  dials TCP `48721` in both USB (`adb reverse`) and Wi-Fi modes.
- Single in-process `openh264` decode; NV12 → 68-byte seqlock
  framebus → user-mode virtual camera; BGRA → GPUI preview, from
  the same frame.
- Pairing with a 128-bit single-use QR token (5-minute TTL,
  explicit desktop approval), TLS 1.3 (`TLSv1.3` only) with ECDSA P-256
  `tlsCertSha256` certificate pinning, session auth with
  `HMAC-SHA256(secret, serverNonce || clientNonce)`, DPAPI-protected
  256-bit per-device secrets in `%APPDATA%\PhoneCam\devices.json`, and
  strictly monotonic persisted `client_nonce` across both session auth
  and `PairRequest`.
- Adaptive quality ladder across 9 rungs
  (`480p30 -> 480p60 -> 720p30 -> 720p60 -> 1080p30 -> 1080p60 -> 1440p30 -> 1440p60 -> 4K30`)
  with hysteresis and a phone-confirmation lock.
- Persistent ADB `track-devices` connection on the desktop: in
  steady state the USB device watcher spawns **0** `adb`
  subprocesses per minute, versus **30 per minute** before
  (2-second polling). Source: board post #85 (tokio-p1).
- Phone audio (uncompressed 16-bit PCM framed with a 20-byte BE `PCMA`
  `AudioPacketHeader` carrying `pts_us` and `payload_len`) monitored with
  a 16-segment dBFS VU meter, desktop A/V jitter/drift sync, and WinMM
  `waveOut` routing to an existing playback device.

**Not there yet — stated plainly so the rest can be trusted:**

- Hardware video decode (D3D11VA/Media Foundation) is
  **probe-only**. The probe runs and falls back to `openh264`;
  no hardware-decoded frame enters the pipeline today.
- Release-profile benchmarks, glass-to-glass latency, host CPU
  usage and desktop RSS are **not yet measured automatically**.
  The only conversion benchmark quoted here is a dev-profile,
  unoptimized run recorded in the README with machine and method.
- Windows packages staged in `packaging/` are **not yet live in
  the WinGet or Scoop registries**. Install from GitHub Releases.
- Windows binaries are **unsigned**: the SignPath workflow is
  wired, but no SignPath credentials are configured, so the
  release path falls back to unsigned with a warning.
- Linux is **experimental** (CI-compiled, `v4l2loopback` output,
  live hardware verification pending); macOS/iOS are roadmap.
  Neither is officially supported.
- There is **no native virtual microphone**. Audio goes to an
  existing output device (for example VB-Cable's `CABLE Input`);
  see Limitations.
- Hand gestures are **experimental and off by default**
  (`settings.hand_gestures = false`, opt-in).

The sections below explain the architecture, the engineering
decisions that are actually worth a write-up, the sourced
numbers (and only the sourced numbers), a demo plan that is
labelled as a plan, and an honest limitations list.

---

## 1. Architecture

### 1.1 The shape of the system

```text
 Android phone                                Windows desktop
 ----------------                             ------------------------------
 Camera2 (YUV_420_888)
   -> MediaCodec hardware H.264 encoder        phonecam.exe  (one native
   -> phonecam-android-core (Rust JNI):        Rust + GPUI process)
        framing + HMAC auth                        |
 AudioRecord -> 16-bit PCM                        v
        |                                     transport + auth
        |                                     (HMAC, replay guard)
        +---------------- TCP 48721 ----------------+
          Wi-Fi: phone dials PC on LAN              |
          USB:   adb reverse tcp:48721 tcp:48721    |
                 (phone dials 127.0.0.1:48721)      v
                                              openh264 decode, ONCE
                                              planar YUV420P per frame
                                                     |
                                  +------------------+------------------+
                                  |                                     |
                                  v                                     v
                          NV12 interleaved UV                 premultiplied BGRA
                                  |                                     |
                                  v                                     v
                   shared-memory framebus                   GPUI RenderImage
                   C:\ProgramData\PhoneCam\                 preview (Direct3D 11)
                   framebuffer-v2.bin
                   68-byte packed seqlock header
                   NV12 payload at offset 68
                                  |
                    +-------------+-------------+
                    |                           |
                    v                           v
        Windows 11: Media Foundation   Windows 10: DirectShow
        PhoneCamVirtualCamera.dll      PhoneCamDirectShowCam.dll
        (loaded by Windows inside      (user-mode COM filter:
         svchost.exe -k Camera)         YUY2 / NV12 / RGB24)
                    |                           |
                    +-------------+-------------+
                                  v
                OBS / Zoom / Discord / Teams / Meet / browser

 Audio side channel (same TCP socket, ChannelRole::Audio = 3):
   phone PCM -> desktop VU meter + WinMM waveOut
   -> existing playback endpoint (e.g. VB-Cable CABLE Input)
   (there is no native virtual microphone; see Limitations)
```

Sources: `AGENTS.md` §1.1–§1.5, §1.13; `docs/architecture.md` §§1–3;
`README.md` "Architecture at a Glance".

### 1.2 The one-sentence version

> A phone captures and encodes; one native Rust process decodes
> once and publishes to two places: the Windows virtual camera
> framebus and its own GPUI window.
> (`docs/architecture.md` §1)

The legacy Electron build this replaced decoded twice — a native
core decoded to NV12 for the virtual camera and the renderer
decoded the phone's H.264 again with WebCodecs for preview — and
muxed groups of pictures through a fragmented MP4 on disk plus a
Media Foundation Source Reader just to get frames in-process.
PhoneCam decodes H.264 Annex-B directly in `phonecam-media`, with
no container, no temp file, and no second decoder whose failure
modes could disagree with the first (`docs/architecture.md` §2).

### 1.3 Channels

| Channel | Port / path | Framing |
| --- | --- | --- |
| Discovery | UDP `48720` | one JSON datagram per packet |
| Service | TCP `48721` (**TLS 1.3**) | `u32`-length JSON control (`Role 1`), `u32 totalLen` + 24-byte header video (`Role 2`), 20-byte BE `PCMA` PTS header + PCM audio (`Role 3`) |
| Frame bus | `C:\ProgramData\PhoneCam\framebuffer-v2.bin` | 68-byte seqlock header + NV12 payload |

The old loopback IPC channel (TCP `48723`) is retired because the
UI and the core now live in the same process (`AGENTS.md` §1.1;
`docs/architecture.md` §3). The service port can be overridden
with `PHONECAM_PORT`; the override flows into both the QR pairing
payload and discovery advertisements (`docs/architecture.md` §10).

### 1.4 Why the virtual camera DLL is a separate process

Windows loads software camera sources itself, inside the Camera
Frame Server (`svchost.exe -k Camera`, running as
`NT AUTHORITY\LocalService`). `PhoneCamVirtualCamera.dll`
therefore cannot share `phonecam.exe`'s heap. That process
boundary is what forces the framebus to be a real, pinned wire
contract rather than an in-memory call: a 68-byte packed header
with a compile-time size assertion, NV12 starting at offset 68,
and file `capacity` (not file size) bounding every read
(`docs/architecture.md` §2; `AGENTS.md` §1.3–§1.4). Both Windows
backends are 100% open-source C++17 in `native/` — no kernel
driver, no shipped closed-source binaries
(`docs/platform-support.md` §1; `README.md` "Why Developers &
Creators Choose PhoneCam").

### 1.5 Fail-safe slate

The virtual camera device must never vanish mid-call when a cable
is pulled or Wi-Fi drops. On link loss the framebus keeps
publishing the last valid frame for a 3.0-second grace period,
then publishes a solid black NV12 frame with
`state = Disconnected` (`AGENTS.md` §1.4;
`docs/architecture.md` §8). The phone re-dials with backoff and
streaming resumes when the next frame decodes.

### 1.6 "Streaming" means a frame was published

Session phases are `Idle -> Connecting -> Connected ->
Streaming -> Reconnecting` (`AGENTS.md` §1.8;
`docs/architecture.md` §5). The `Streaming` phase is entered
only after at least one decoded frame has been written to the
framebus. A live socket, or a phone-side `streaming: true` flag,
is necessary but not sufficient — this keeps the status headline
from claiming a picture that does not exist yet.

### 1.7 Workspace map

Seven Rust crates plus the Android app and the native C++
cameras (`AGENTS.md` §2):

| Crate / area | Responsibility |
| --- | --- |
| `phonecam-protocol` | frozen wire contract: framing, HMAC-SHA256, packets |
| `phonecam-framebus` | shared memory: 68-byte seqlock writer/reader, NV12 |
| `phonecam-media` | `openh264` decode, SPS, converters, pacer, face/gesture/vision, effects |
| `phonecam-core` | listeners, UDP discovery, auth, adaptive ladder |
| `phonecam-ui` | GPUI views, theme, stage/rail/status bar |
| `phonecam-app` | Windows binary: tray, ADB supervisor, runtime |
| `phonecam-android-core` | Rust JNI cdylib for Android ABIs |
| `native/` | C++17 MF + DirectShow virtual cameras and registrar |
| `apps/android/` | Kotlin Camera2 + MediaCodec client |

---

## 2. Engineering decisions worth a write-up

### 2.1 The seqlock framebus contract

The framebus header is pinned at 68 bytes, `#[repr(C, packed)]`:
`magic = 0x5043414D` (`PCAM`), `layout_version = 2`,
dimensions (`width`, `height`) and strides (`stride_y`, `stride_uv`),
`capacity`, `pts_us` (`u64`), a monotonic `u64` `frame_index`,
`state` (`FrameState`: 0 = Waiting, 1 = Live, 2 = Stale,
3 = Disconnected), `mirror`, `rotation`, the seqlock word `seq`,
`payload_bytes`, and an active-reader count `readers` (`AGENTS.md` §1.3;
`docs/architecture.md` §§2–3).

**Write protocol.** The writer increments `seq` to odd ("write
in progress"), copies the NV12 payload at offset 68, then
increments `seq` back to even ("consistent"). Readers retry
when they observe an odd sequence or a sequence that changed
mid-copy, so a consumer never has to reason about a torn frame.
Header size and field offsets are pinned by a const size
assertion and offset tests precisely because the reader is a
C++ DLL in another process built from the same numbers
(`docs/architecture.md` §2).

**Why `readers` belongs only to consumers.** `readers` is
updated *exclusively* by consumer DLLs, and the writer must
never zero or reset it (`AGENTS.md` §1.3). There are two
reasons. First, ownership: each camera instance increments the
counter for its own lifetime; a writer-side reset would race
with those interlocked updates and erase counts belonging to
processes the writer cannot see. Second, failure direction:
an under-counted reader number is a harmless diagnostic, while
a writer that "helpfully" zeroes a field it does not own
corrupts the one piece of cross-process state that is not
recomputable from the frame itself (§2.2 shows this trade
being made deliberately).

### 2.2 Grow-only file, 4K preallocation

The backing file is **grow-only and never truncated**: Windows
refuses to truncate a file another process has mapped
(`AGENTS.md` §1.3; `docs/architecture.md` §2). Growth is
instead bought once, up front: on first open the writer
preallocates a full 4K NV12 payload of 12,441,600 + 68 bytes
in a single operation, rather than growing per frame or per
resolution change (board post #43, auditor patrol, citing
`crates/phonecam-framebus/src/writer.rs:321-322, 349-353`).

That trades one startup-time allocation for two avoided
failure modes: no `ERROR_USER_MAPPED_FILE` when the adaptive
ladder steps resolution up mid-session, and no allocation or
file growth anywhere near the 60 FPS hot path
(`AGENTS.md` §4.1).

### 2.3 SDDL least privilege — and an honest counter

The shared-memory object's ACL (`BUFFER_SDDL`,
`crates/phonecam-framebus/src/lib.rs:100`, recorded in board
post #43) is:

```text
D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GR;;;AU)(A;;GRGW;;;LS)
```

The security-relevant change is `AU` (Authenticated Users,
which includes the app's own same-user reader fallback): its
rights dropped from `GRGW` (read/write) to **`GR` only**
(read). Authenticated users can no longer write the frame or
the `readers` counter. The remaining entries are unchanged
legacy practice: `SY`/`BA` keep `GA`, and `LS` (the Local
Service identity the virtual-camera DLL runs as) keeps `GRGW`,
because the `readers` counter is updated by interlocked
operations through the shared mapping (§2.1). The residual
accepted risk, recorded by the auditor as a MINOR (board #43),
is that at ACL granularity `LS` can write the whole buffer,
not just the 4-byte counter. Least privilege here is
directional and documented, not absolute.

The honest consequence: a same-user reader that falls back to
read-only access no longer increments `readers`, so the
counter **under-reports**. When this broke a framebus test
that asserted `reader_count == 1`, the coordinator chose to
update the test expectation (integrator commit `6193f66`,
board posts #9–#11, #26) rather than add a writable
owner-SID ACE just to make a diagnostic counter complete
(board post #10). Under-reporting was accepted as the safe
direction: the counter is telemetry, not flow control, and
widening an ACL to flatter a metric would invert the fix.

### 2.4 Pairing: peek before you consume

First contact uses a 128-bit CSPRNG one-time QR token with a
5-minute TTL, single-use, behind explicit desktop approval.
The load-bearing detail is in the busy path: the handshake
**peeks** at the token without consuming it before returning
`busy`, so a transient retry (the phone re-dialling while the
desktop is mid-handshake with someone else) does not burn the
user's one pairing attempt (`AGENTS.md` §1.6;
`docs/architecture.md` §4). Consume-on-success, peek-on-busy
sounds small; it is the difference between "scan again" and a
pairing flow that fails spuriously under exactly the conditions
pairing happens in.

Two more invariants from `docs/architecture.md` §4 are worth
stating because they are easy to get wrong:

- The `pairRequest` HMAC is **not** authorization. It only
  proves the caller saw the fresh server nonce. Authorization
  comes from the human approval plus the one-time token.
- Session auth is `HMAC-SHA256(secret, serverNonce ||
  clientNonce)` against a 256-bit per-device secret persisted
  in `%APPDATA%\PhoneCam\devices.json`, hardened by a strictly
  monotonic `u64` `client_nonce`: stale or decremented nonces
  are rejected (`AGENTS.md` §1.6).

The replay floor is now durable. `last_nonce` is a
serde-default field on the device record (records written
before the field existed load as 0), is seeded/restored into
the pairing manager at startup, and is persisted back to
`devices.json` on use and on re-pair (core: commit `c3a4239`;
integrator `devices.json` mapping: commit `4e9cb0c`; board
post #87). Previously the floor was effectively a runtime
value; now a desktop restart cannot reopen a replay window
below the last accepted nonce. The Android side's
`IdentityStore` nonce was already persistent and was left
unchanged (board post #87).

### 2.5 Adaptive ladder: hysteresis plus a confirmation lock

The 9-rung ladder is `480p30 -> 480p60 -> 720p30 -> 720p60 -> 1080p30 -> 1080p60 -> 1440p30 -> 1440p60 -> 4K30`. It lives in `phonecam-core` because the signals are split: the
phone owns encoder and thermal telemetry, the desktop owns
round-trip time and decode state (`docs/architecture.md` §6).
Rules (`AGENTS.md` §1.7):

- **Step down** only after 10 seconds of persistent
  latency/drops — instantly on a critical thermal alert.
- **Step up** only after 30 continuous seconds of clean
  measured stats.
- **`AdaptiveQuality::pending` locks transitions** until the
  phone confirms the requested rung, so the desktop cannot
  stack two unacknowledged steps and oscillate around a rung
  the encoder never reached.
- **Ceiling respected**: the ladder never steps above the
  user's configured resolution/FPS cap.

Asymmetric thresholds (fast to protect, slow to return) plus a
pending lock are the whole anti-flap story; there is no
proportional controller to tune.

### 2.6 Persistent ADB tracking: push beats polling

USB mode is the same TCP transport as Wi-Fi (§1.1), but the
desktop still has to notice phones arriving and leaving.
The old design spawned `adb devices` subprocesses from a
2-second statistics poll (`AGENTS.md` §1.5 records the
invariant this code serves: `usb.available` and
`usb.adbAvailable` are distinct states and must never be
conflated).

The measured before/after (board post #85, tokio-p1; commit
`b3e4805`):

| | Before | After |
| --- | --- | --- |
| `adb` spawns per minute | **30** (2 s poll → subprocess; plus `reverse --list` per poll when a device was ready) | **0 in steady state** |
| Mechanism | spawn per poll | one persistent TCP connection to the ADB server at `127.0.0.1:5037` using `host:track-devices-l`, push updates applied as frames arrive |
| Reconnect | new subprocess | TCP connect only, no spawn |
| Exception path | — | subprocess fallback only while the server is unreachable at initial connect / before the first push, logged once per episode |

Detection latency is described only structurally in the board
report — before: quantised by the 2-second poll plus
subprocess lifetime; after: applied in the tracking thread as
soon as a push frame arrives — and *no millisecond figure is
claimed*, because none was measured (board post #85). The
`reverse --list` check is now cached per
(serial, device-list) and invalidated on USB connect/disconnect,
and network-adapter enumeration for the 1-second beacon gained
a cache with a 30-second TTL (previously one
`GetAdaptersAddresses` call per beacon). The GPUI pumps,
decode loop, vision and wire protocol were deliberately left
on their existing threads; the persistent connection is the
only new moving part.

### 2.7 Honesty fallbacks: label what you actually did

Three subsystems share one design rule: when the good path is
absent, run the fallback you have, but **label it as the
fallback** instead of letting the UI imply the good path ran.

**2.7.1 Bokeh without segmentation says so.**
Portrait bokeh has two modes. With a segmentation model
present, the matte is portrait-aware (the segmenter input is
letterboxed and the decode is remapped back). Without one, a
generic oval-blur fallback still runs so the effect does not
simply vanish — but it now carries an explicit label,
`FALLBACK_OVAL_BOKEH_LABEL`, surfaced through
`VisionSnapshot.portrait_bokeh_status`, so nothing upstream
can describe an oval blur as segmented portrait bokeh
(media-p1, commit `169edb1`; board post #89, citing
`crates/phonecam-media/src/ml_vision.rs:49, 193`).

The related engine-presence rule: the `ort` crate is always
compiled in, but the ONNX Runtime library and the YuNet /
selfie-segmentation models are discovered and loaded
dynamically at runtime (DirectML on Windows when present),
lazy per model on first need, and absent assets fall back
cleanly to the pure-Rust detector (`AGENTS.md` §1.12;
`README.md` Key Features; board posts #81, #89). "No neural
network" and "neural network always loaded" are both false;
the true statement is the boring one, so that is the one in
the README.

**2.7.2 Hardware decode: probe-only, blockers named.**
A D3D11VA/Media Foundation probe was added (`8c89731`;
board posts #95, #97, #102, #104). On the probing machine it
reported a created D3D11 device, an H.264 video profile, NV12
output format support, 27 video profiles and feature level
11.0, with no probe error (board post #102). And the code
pins `HARDWARE_DECODE_WIRED = false`: those probe results are
capability answers, not decoded frames. The documented
blockers to wiring it are concrete:

- the live path borrows CPU `YuvPlanes` from `openh264`
  (`decode_and_process` in `crates/phonecam-media/src/lib.rs`,
  board posts #97, #102);
- D3D11VA/MF output arrives as `ID3D11Texture2D` surfaces,
  which need a staging copy/`Map` before the existing
  converters can consume them;
- MF decode needs async plumbing (`IMFAsyncCallback`, COM
  thread/device-manager handling, SPS-derived input types);
- the repo has no real H.264 bitstream fixture to validate
  an end-to-end hardware-decoded frame against.

Until a real frame exits through the same converters the
software path uses, the probe runs once at decoder
construction (logged once, no re-probe on reset) and
`openh264` remains the only decoder in the pipeline
(board post #102). See Limitations.

**2.7.3 Gestures: experimental means off by default.**
OBSBOT-style hand gestures (default `CoreThree`: open palm = tracking lock,
peace = zoom toggle, shaka = reset; `AllSix` adds index, pinch, thumbs-up
zoom toggle) are implemented as a zero-allocation Chamfer + PCA + L2 logistic
classifier (`AGENTS.md` §1.12) gated by `settings.hand_gestures`, which
defaults to **false** (board post #81; `README.md` Key Features). Two honesty
fixes landed with it: the three-gesture "CoreThree" mode now *rejects*
thumbs-up instead of silently remapping it to the shaka gesture (commit
`09caf89`), and the open-palm HUD chip only claims a tracking lock when
auto-framing is actually on (commit `48a2d67`; board post #89). A placebo
confirmation is worse than no gesture at all.

---

## 3. Performance — sourced numbers only

This section contains every performance-adjacent number this
write-up is willing to print, with machine and method. If a
number is not here, it has not been measured yet (§3.3).

### 3.1 `publish_bench` conversion numbers (dev profile)

Measured with `cargo run -p phonecam-media --example publish_bench`
— **dev profile, unoptimized, 200 iterations** — on an
Intel i5-12500H / 23.7 GB RAM / Windows 11 Home machine
(`README.md` "Runtime & Footprint Metrics"; board posts #81,
#83). The example measures per-frame YUV→NV12/BGRA conversion
time only (720p→1080p and 1080p plane cases); it is not an
end-to-end pipeline measurement (`AGENTS.md` §3).

| Mode (as recorded) | ms/frame |
| --- | --- |
| allocate-every-frame | 107.07 |
| reuse-buffers | 193.89 |
| 1080p NV12+BGRA | 148.09 |

Reading these correctly matters more than the values:

- They are **dev-profile** numbers. An unoptimized build's
  timings say nothing quantitative about the release build.
- They are **conversion-loop** numbers, not glass-to-glass
  latency, not decode throughput, and not CPU usage.
- The reuse-buffers row is slower than allocate-every-frame
  in this run. It is reported as recorded, ordering included,
  rather than cherry-picked away. We do not have a measured
  explanation to offer, and inventing one would be exactly
  the failure mode this document exists to avoid.

The release-profile benchmark is **not yet measured
automatically** (`README.md` "Runtime & Footprint Metrics").

### 3.2 Release artefact sizes (v1.5.3)

Verified from the GitHub release asset listing
(`gh release view v1.5.3 --json assets`, quoted in
`README.md` "Runtime & Footprint Metrics"):

| Artefact | Size |
| --- | --- |
| `PhoneCam-Setup-1.5.3.exe` (installer) | 18,198,851 bytes |
| `PhoneCam-v1.5.3-windows-x64.zip` (portable) | 18,396,246 bytes |

These are artefact sizes, not memory footprints. One native
executable plus the two user-mode camera DLLs, with no
Electron/Chromium runtime and no background daemon
(`AGENTS.md` §1.1; `README.md` "Why Developers & Creators
Choose PhoneCam"), is an architecture statement — the byte
counts above are the measured part of it.

### 3.3 Deliberately not claimed

| Metric | Status |
| --- | --- |
| Glass-to-glass latency (1080p60, USB) | **not yet measured automatically** |
| Host CPU usage (1080p60 decode) | **not yet measured automatically** |
| Desktop memory usage (RSS) | **not yet measured automatically** |
| Release-profile `publish_bench` | **not yet measured automatically** |

All four rows are labelled *belum diukur otomatis* ("not yet
measured automatically") in `README.md` "Runtime & Footprint
Metrics", which also gives the manual latency reproduction:
point the phone at a millisecond stopwatch on screen,
photograph the monitor and the phone together, and subtract
the timestamps. The design intent that memory stays bounded
is a double-buffered frame ring with ownership-aware buffer
reclamation (`AGENTS.md` §1.14) — an invariant to test
against, not a measured RSS figure.

The one before/after measurement outside this table is the
ADB spawn reduction (30 → 0 spawns/minute in steady state,
§2.6, board post #85), quoted there with its mechanism
because the number is meaningless without it.

### 3.4 The measurement plan (dogfooding)

Before any latency/CPU/RSS figure is published, the plan is
a fixed, repeatable manual session on the release build:

1. Freeze and record the conditions: build/version, desktop
   machine, phone model, resolution/FPS rung, USB vs Wi-Fi.
2. Latency by the stopwatch-photograph method above,
   repeated captures; report the set, not the best frame.
3. CPU sampled over the same streaming window used for
   latency, so the two numbers describe the same session.
4. RSS sampled over a sustained session (not startup), to
   exercise the frame-ring reclamation path (`AGENTS.md`
   §1.14).
5. Release-profile `publish_bench` recorded beside the
   existing dev-profile row, same machine, same command.

Until that session has actually been run and written down (see the
reproducible protocol in [`docs/benchmarks.md`](benchmarks.md)),
every cell in §3.3 stays exactly as labelled.

---

## 4. Demo plan — a plan, not results

**No demo described here has been recorded yet, and no
result below exists.** This is the shot plan for the
side-by-side video that would produce the first citable
glass-to-glass and CPU numbers, using the same method as
§3.4 so the video and the written numbers can be checked
against each other.

**Rig (planned).** The phone camera films a millisecond
stopwatch. The phone streams to the desktop, where the feed
is shown full-screen in OBS. A second, fixed wide camera
frames *both* the stopwatch source and the desktop monitor
in one shot, so the stopwatch reading as captured directly
and the same reading as seen through PhoneCam are visible in
the same frame; the difference is the glass-to-glass latency
(the README's stopwatch method, §3.3). CPU/RSS overlays are
recorded from the same session (§3.4), not a separate take.

| Shot | Content | What it would evidence |
| --- | --- | --- |
| 1. Wide establish | Whole rig: stopwatch source, phone on tripod, desktop monitor with OBS full-screen | That both clocks are in one frame; no cuts |
| 2. Latency holds | Several stopwatch reads held long enough to photograph both readings | Latency per the §3.3 method, as a set of captures |
| 3. Transport switch | Same framing, unplug USB → Wi-Fi (and back) mid-stream | Unified-transport claim (`AGENTS.md` §1.5) with the ladder reacting on camera |
| 4. Ladder step | Induce drop/thermal pressure; show quality stepping down and back up | §2.5 hysteresis, without narration inventing numbers |
| 5. Link loss | Kill the link; hold through the 3.0 s grace into the black Disconnected slate; reconnect | Fail-safe slate (`AGENTS.md` §1.4) |
| 6. Fallback honesty | Bokeh with segmentation absent (label visible); gesture opt-in off by default, then enabled | §2.7 labelling, shown rather than asserted |
| 7. Session stats | Same take: CPU/RSS overlay and the published settings card (build, rung, transport) | That §3.3 cells, once filled, describe this session |

On-screen cards in every shot (planned): build/version,
resolution/FPS rung, transport, and a running take number.
Any number read out in voiceover would be limited to values
already sourced in §3 — the video's job is to *create* the
missing measurements under a frozen method, not to replace
them with impressions.

---

## 5. Limitations and roadmap, honestly

| Item | Today | What would change the claim |
| --- | --- | --- |
| Hardware video decode | Probe-only; `openh264` CPU decode is the pipeline (board posts #102, #104) | A real D3D11VA/MF frame through the existing converters, past the staging/async/fixture blockers in §2.7.2 |
| WinGet / Scoop packages | Manifests staged in `packaging/` for `1.6.0` (with release SHA-256 placeholders pending tag publish); **not yet live in the registries** — install from GitHub Releases (`README.md` Quick Start; board posts #41–#42, #57–#58) | Accepted registry listings; until then no install commands are published |
| Code signing (SignPath) | Workflow wired but **no SignPath credentials configured**; release sends unsigned with a warning (board posts #41–#42) | SignPath organisation secrets set; binaries + installer signed |
| Linux | **Experimental**: CI-compiled, `v4l2loopback` NV12 output, live hardware verification and audio/tray parity pending (`docs/platform-support.md` §4) | End-to-end validation on a physical Linux desktop |
| macOS / iOS | **Roadmap**: core crates compile in CI; no CoreMediaIO camera extension and no iOS client (`docs/platform-support.md` §§4–5; `README.md` Platform Support) | A packaged app/extension per platform |
| Virtual microphone | **Does not exist.** Audio is monitored in-app and routed via WinMM `waveOut` to an existing playback device (e.g. VB-Cable `CABLE Input`), defaulting to monitor-only to prevent feedback (`README.md` Key Features; `docs/platform-support.md` §5) | A native virtual audio capture driver |
| Conversational/segmented effects without assets | Bokeh falls back to a labelled oval blur; vision falls back to the pure-Rust detector when ONNX runtime/models are absent (§2.7.1) | Shipping/loading the runtime + models, with the DirectML/CPU backend reported in-app |
| Hand gestures | Experimental, **off by default**, opt-in (§2.7.3) | Hardening past experimental status; CoreThree/thumb rejection semantics already in place |
| Latency / CPU / RSS | **not yet measured automatically** (§3.3) | The §3.4/§4 measurement session on a release build |

Nothing above is hidden in footnotes in the source
documents either: the README's platform table marks Linux
"Experimental (belum resmi / not officially supported)" and
macOS/iOS "Roadmap (belum resmi / not supported yet)"
(`README.md` Platform Support), and the audio row says
plainly that a native virtual microphone driver is roadmap
work (`README.md` Key Features).

---

## 6. Source map

Every load-bearing claim above points at its repository
source. Board-post references are the swarm board reports
recorded during the work described; commit hashes are in
`git log` on the branch that landed the change.

| Claim | Source |
| --- | --- |
| One process, one decode, NV12 + BGRA from the same frame | `AGENTS.md` §§1.1–1.2; `docs/architecture.md` §§1–2; `README.md` Architecture at a Glance |
| 68-byte header fields; seqlock odd/even; `readers` consumer-owned | `AGENTS.md` §1.3; `docs/architecture.md` §2 |
| Grow-only file (Windows rejects truncation while mapped) | `AGENTS.md` §1.3; `docs/architecture.md` §2 |
| 4K preallocation 12,441,600 + 68 bytes at first open | board post #43 (`crates/phonecam-framebus/src/writer.rs:321-322, 349-353`) |
| SDDL `AU` read-only; `LS` residual; reader under-report accepted | board posts #9–#11, #26, #43 (`crates/phonecam-framebus/src/lib.rs:100`; integrator commit `6193f66`) |
| MF in `svchost.exe -k Camera`; 3.0 s grace then black Disconnected slate | `AGENTS.md` §1.4; `docs/architecture.md` §§2, 8 |
| Unified USB/Wi-Fi on TCP 48721; `adb reverse` | `AGENTS.md` §1.5; `docs/architecture.md` §§3, 9 |
| Channels/roles on UDP 48720 / TCP 48721 | `docs/architecture.md` §3 |
| Pairing peek-on-busy; HMAC is not authorization; monotonic nonce | `AGENTS.md` §1.6; `docs/architecture.md` §4 |
| `last_nonce` persisted to `devices.json` (serde-default) | commits `c3a4239`, `4e9cb0c`; board post #87 |
| Ladder rungs; 10 s down / 30 s up; `pending` lock; ceiling | `AGENTS.md` §1.7; `docs/architecture.md` §6 |
| Streaming only after ≥1 published frame | `AGENTS.md` §1.8; `docs/architecture.md` §5 |
| ADB spawns 30/min → 0 steady-state; persistent `track-devices-l`; no ms claim | board post #85; commit `b3e4805` |
| `ort` always compiled in; runtime/models dynamic; pure-Rust fallback | `AGENTS.md` §1.12; `README.md` Key Features; board posts #81, #89 |
| Bokeh oval fallback labelled, not claimed as segmented | board post #89; commit `169edb1` (`crates/phonecam-media/src/ml_vision.rs:49, 193`) |
| D3D11VA probe-only; `HARDWARE_DECODE_WIRED=false`; staging/MF-async/fixture blockers | board posts #95, #97, #102, #104; commit `8c89731` |
| Gestures experimental, default off; CoreThree rejects thumbs-up; honest palm-lock chip | `AGENTS.md` §1.12; `README.md` Key Features; commits `09caf89`, `48a2d67`; board posts #81, #89 |
| `publish_bench` dev-profile ms/frame + machine/method | `README.md` Runtime & Footprint Metrics; board post #81 |
| Release artefact byte sizes v1.5.3 | `README.md` Runtime & Footprint Metrics (via `gh release view v1.5.3 --json assets`) |
| Latency/CPU/RSS/release-bench not yet measured; stopwatch method | `README.md` Runtime & Footprint Metrics |
| WinGet/Scoop staged, not live; SignPath unwired credentials | `README.md` Quick Start; board posts #41–#42, #57–#58 |
| Linux experimental; macOS/iOS roadmap; no virtual mic | `docs/platform-support.md` §§4–5; `README.md` Platform Support, Key Features |
| Bounded memory design intent (double buffering) | `AGENTS.md` §1.14 |

Reproduce the sourced checks locally:

```powershell
cargo check --workspace
cargo run -p phonecam-media --example publish_bench   # dev profile by default; record machine + method with any number
```

---

## 7. Closing note

PhoneCam's interesting engineering is not any single trick.
It is the discipline of the boundaries: one decode feeding two
consumers, a 68-byte cross-process contract that both sides
treat as frozen, an ACL change accepted even though it makes
a diagnostic counter less complete, a pairing flow that
refuses to spend a one-time token on a busy response, a
quality ladder that cannot outrun its own confirmation, and
three separate places where the software chooses to label a
fallback instead of implying the good path ran. The numbers
that exist are quoted above with their methods; the numbers
that do not exist are labelled as such, with the session
that would produce them described in §3.4 and §4. That is
the write-up we can defend.
