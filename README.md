<img src="assets/camwisp.svg" width="72" height="72" alt="CamWisp" />

# CamWisp · Android webcam for Windows

**Your phone. Your webcam. Effortlessly.**

**CamWisp** turns your Android phone into a free, open-source webcam for Windows 10 and 11. Connect over USB or Wi-Fi and select **CamWisp Camera** in OBS Studio, Zoom, Microsoft Teams or Google Meet. No watermark or cloud account.

Mount your phone once. Change focus, switch lenses and frame your shot from the PC. Your video stays on your devices until you share it through a calling or streaming app.

[Get both apps](https://github.com/primahagantha/camwisp/releases/latest) · [Setup and recovery](https://primahagantha.github.io/camwisp/docs.html) · [Build from source](#building-from-source)

**1.6.6** · Formerly PhoneCam. See the [changes and known limits](CHANGELOG.md).

<p align="center">
  <a href="assets/camwisp-desktop.png"><img src="assets/camwisp-desktop.png" width="66%" alt="CamWisp Windows camera settings and pairing controls"></a>
  <a href="assets/camwisp-android.png"><img src="assets/camwisp-android.png" width="30%" alt="CamWisp Android pairing over Wi-Fi or USB"></a>
</p>

Windows desktop UI in offline mode and Android 16 in BlueStacks. [View Android camera controls](assets/camwisp-android-camera.png).

## First call

1. Install the Windows x64 desktop app and register the virtual camera. Install the companion APK on Android 10 or later. TLS 1.3 is required.
2. On Wi-Fi, scan the desktop QR and approve the matching code on your PC. For USB, use a data cable, enable USB debugging and authorize only your own computer.
3. Select **CamWisp Camera** in the receiving app. Move your hand and verify that the picture changes there.

Start at 720p30. Higher frame rates depend on the encoder, Windows camera backend and receiving app. For phone audio in a call use a separate route such as VB-Cable. Linux support, hand gestures, face tracking and background replacement are experimental.

### Windows webcam input (1.6.7 candidate)

Open the Windows desktop app and choose **Start camera** beside a webcam or a virtual camera such as NVIDIA Broadcast. Select **CamWisp Camera** in the receiving app. **Stop camera** returns to the input list. To use Android, choose **Connect phone**. When switching from Android, disconnect the phone and select **Switch input**. Windows inputs are video-only and require a compatible Media Foundation source.

Use **Ctrl+B** to hide the panel and **F11** for full-screen video. **Esc** returns to the studio. **Appearance** previews an accent color and interface font before saving. These controls are in the source build after 1.6.6.

This experimental mode is absent from the 1.6.6 installer. It needs a Windows Media Foundation source that can deliver NV12. Saved desktop effects apply. Physical webcam and NVIDIA Broadcast compatibility still need live testing. Avoid routing CamWisp Camera back into the selected source.

### Studio 10 gesture guide (1.6.7 candidate)

Turn on **Hand gestures** to use the default Studio 10 set. Hold a pose beside your face for half a second, then lower your hand. The illustrated guide shows each finger position. On Windows webcam input, the source app controls optical zoom and focus.

| Pose | Action |
| --- | --- |
| Open palm | Lock or unlock face tracking when enabled |
| V sign or thumbs up | Toggle 1× and 2× |
| Shaka | Reset framing |
| Index | 1.5× |
| OK | 2.2× detail |
| Fist | Return to 1× and unlock |
| Three fingers | 1.25× |
| Thumb, index and little finger | 1.75× |
| Index and little finger | Request Android autofocus |

The last four poses require the local hand landmark models. Studio 10 reads the full incoming frame before zoom. You can signal outside the visible crop if your hand is still inside the source camera view. Lower the source camera zoom first if necessary. The pointer effect pauses commands. Existing profiles retain their chosen set.

### Setup and updates in development builds

Wi-Fi and Windows cameras work without ADB. For a USB phone, select **Android USB tools** during installation or use your installed platform tools. **Check USB** starts a manual check. Automatic USB monitoring is off by default, including after upgrading from 1.6.6. Re-enable it in Setup if desired.

Open **About** to see the installed version, project repository and release notes. A GitHub check runs on request or once per launch if you opt in. On Windows, stop video before choosing **Download and run setup**. CamWisp checks the release asset size and SHA-256 against GitHub metadata before opening the installer. Approve the Windows prompt, then quit CamWisp from the tray before continuing Setup. This check does not authenticate a publisher signature.

## Local controls

These features are experimental. Availability depends on the camera, models and installed version.

| Task | Desktop control | What to expect |
| --- | --- | --- |
| Keep a tripod shot steady | Turn off Face Tracking and enable Focus on person | Supported lenses meter the primary face. Manual focus takes priority. |
| Present a product | Turn off Meter face exposure | The camera can focus on you without using your face for exposure. |
| Point at a detail | 2D AR Overlays → Finger pointer | Raise one index finger and fold the others. The ring is visible in the call. Gesture commands pause. |
| Replace the room | Virtual Background → Image or Green Key | Enable full cover on mask loss. Check hair and fast movement before going live. |
| Follow a presenter | Face Tracking | Hold an open palm for 0.5 seconds to lock the crop. Lower your hand before repeating. |

Practice a pose with one hand. The existing profile stays active until five samples register. Use **Cancel practice** or hold a fist for half a second with hand landmarks enabled to discard an incomplete session.

Face accessories and the pointer need the corresponding local landmark models. Visors are decorative. Neither the visor nor a virtual background guarantees privacy.


- Switch lenses, adjust exposure and set white balance on supported devices.
- Development builds also support two-hand zoom with All Six and unlocked Face Tracking. With one face in view, point both index fingers up and thumbs inward for half a second. Move your hands apart to zoom in or together to zoom out. Lower both hands before the next command. This needs face and hand models and has only been tested on synthetic landmarks.
- Gestures start off. Use V for zoom and shaka to reset. All Six adds index for 1.5×, pinch for 2.2× and thumbs up for zoom.
- Use a colour LUT or background effect and check the result in the receiving app before joining a meeting. Background masking can miss details.

[Migration checklist](docs/camwisp-migration.md) · [Vision guide](https://primahagantha.github.io/camwisp/docs.html#vision-controls) · [Try the gesture demo](https://primahagantha.github.io/camwisp/#gesture-demo) · [Gesture evaluation](docs/gesture-evaluation.md) · [Measurement methods](docs/benchmarks.md) · [Architecture](docs/architecture.md) · [Compatibility](docs/platform-support.md)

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
<summary><strong>Does CamWisp work on Windows 10, or only Windows 11?</strong></summary>
Both! On Windows 11 (22H2+), CamWisp registers its open-source Media Foundation virtual camera (<code>PhoneCamVirtualCamera.dll</code>). On Windows 10 (1809+), <code>phonecam-vcam-register.exe</code> automatically detects the OS and registers our open-source user-mode DirectShow virtual camera (<code>PhoneCamDirectShowCam.dll</code>) with zero kernel drivers.
</details>

<details>
<summary><strong>How do I use my Android phone as a 1080p60 or 4K webcam without a watermark?</strong></summary>
Install CamWisp Desktop on Windows 10/11 and CamWisp APK on Android, connect via USB or Wi-Fi, open the <strong>Camera</strong> tab, and pick your Resolution and Frame Rate independently (such as <code>1080p</code> + <code>60 fps</code> or <code>4K</code> + <code>30 fps</code>). Available modes depend on the lens, encoder, Windows camera backend and receiving app. CamWisp adds no watermark.
</details>

<details>
<summary><strong>Does CamWisp work with OBS Studio, Zoom, Discord, Microsoft Teams, and Google Meet?</strong></summary>
Choose **CamWisp Camera** in the receiving app. Restart the app after registration if the device is missing. Check camera permissions and try 720p30 first. Compatibility varies by app version and camera backend.
</details>

<details>
<summary><strong>Can I use CamWisp over USB with no Wi-Fi or internet connection?</strong></summary>
Yes. CamWisp is offline-first and requires zero internet access. Enable <strong>USB Debugging</strong> on Android and connect a USB data cable; CamWisp automatically forwards <code>adb reverse tcp:48721 tcp:48721</code> for wired video and audio.
</details>

<details>
<summary><strong>How do I use my Android phone's microphone in Zoom, Discord, or OBS?</strong></summary>
CamWisp streams uncompressed 48 kHz / 16 kHz PCM audio from your phone. Open the <strong>Output</strong> tab, install <a href="https://vb-audio.com/Cable/">VB-Audio Virtual Cable</a>, select <code>CABLE Input</code> as CamWisp's audio output device, and pick <code>CABLE Output</code> as your microphone in OBS, Zoom, or Discord. (A native virtual mic driver is on the roadmap.)
</details>

<details>
<summary><strong>Does CamWisp collect analytics or send video to any cloud server?</strong></summary>
Never. All H.264 decoding, 3D LUT color grading, auto-framing, portrait blur, and virtual camera streaming execute 100% locally on your LAN or USB cable. The optional update check contacts GitHub without sending media.
</details>

---

## Documentation & Troubleshooting

- **Docs**: [Architecture](docs/architecture.md) · [Platform Support](docs/platform-support.md) · [Pro & Labs Features](docs/pro-features.md) · [Benchmarks](docs/benchmarks.md) · [Motion Ad Script](docs/motion-ad-script.md) · [v1.6.1 Plan](docs/v1.6.1-plan.md) · [Distribution & Signing](docs/DISTRIBUTION.md) · [Changelog](CHANGELOG.md)
- **Wi-Fi discovery fails**: Ensure PC and phone share the same subnet (guest Wi-Fi / client isolation blocks UDP `48720` and TCP `48721`), allow `camwisp.exe` on Private networks in Windows Firewall, or scan the QR code directly.
- **USB not detected**: Enable **Developer options -> USB debugging** on Android and accept the RSA authorization prompt on the phone screen.
- **Camera missing in Zoom/OBS/Discord**: Run `phonecam-vcam-register.exe --status` from an Administrator terminal (or run `phonecam-vcam-register.exe --register` to auto-register the Windows 11 MF or Windows 10 DirectShow backend).
- **Port conflict (`48721`)**: Override the listening port via `$env:PHONECAM_PORT = "48791"`.

---

## Contributing & License

Contributions, bug reports, and platform PRs are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md), [docs/DISTRIBUTION.md](docs/DISTRIBUTION.md), and [CHANGELOG.md](CHANGELOG.md). Commits follow [Conventional Commits](https://www.conventionalcommits.org/).

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option (see [LICENSE](LICENSE)).
