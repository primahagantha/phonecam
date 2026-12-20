# Third-Party Notices & Licenses

PhoneCam is dual-licensed under the **MIT License** or **Apache License, Version 2.0** (see [`LICENSE`](LICENSE), [`LICENSE-MIT`](LICENSE-MIT), and [`LICENSE-APACHE`](LICENSE-APACHE)).

PhoneCam builds upon or redistributes the third-party software, libraries, tools, and fonts listed below. Each component retains its own license and copyright notices.

---

## 1. Bundled & Redistributed Third-Party Components

### Cisco OpenH264 (`openh264` / `openh264-sys2` v0.9.9)
- **Usage**: In-process software H.264 Annex-B video decoding (`crates/phonecam-media`). Compiled from upstream C++ source at build time (`OpenH264API::from_source()`).
- **License**: **BSD-2-Clause License**
- **Patent Notice**: Cisco's H.264 patent license grant covers only prebuilt OpenH264 binaries distributed directly by Cisco Systems, Inc. Self-compiled builds (`from_source()`) are governed strictly by the BSD-2-Clause license; commercial redistributors should review applicable H.264 patent obligations independently.
- **Upstream**: https://github.com/cisco/openh264

### Android SDK Platform-Tools (`adb.exe`, `AdbWinApi.dll`, `AdbWinUsbApi.dll`)
- **Usage**: Official Google Android Debug Bridge binaries staged by `scripts/fetch-adb.ps1` (pinned to `platform-tools_r36.0.1-win.zip`, SHA-256 verified) and distributed in the Windows installer and portable ZIP for USB `adb reverse` transport.
- **License**: **Android Software Development Kit License Agreement** (Google LLC)
- **Terms**: https://developer.android.com/studio/terms

### Bundled Typography (`Inter` and `JetBrains Mono`)
- **Usage**: TrueType font binaries embedded in `crates/phonecam-ui/assets/fonts/` (`Inter-{Regular,Medium,SemiBold,Bold}.ttf`, `JetBrainsMono-{Regular,Medium,SemiBold,Bold}.ttf`) for crisp GPUI UI and tabular numeric rendering.
- **License**: **SIL Open Font License 1.1 (`OFL-1.1`)**
- **Upstream**:
  - Inter (Rasmus Andersson): https://github.com/rsms/inter
  - JetBrains Mono (JetBrains s.r.o.): https://github.com/JetBrains/JetBrainsMono

### Optional Local AI Vision Models & ONNX Runtime (Staged at Release / Via `scripts/fetch-ml-models.ps1`)
When staged alongside the Windows distribution (`dist/unpacked/models/`):
- **Microsoft ONNX Runtime DirectML (`onnxruntime.dll` v1.20.1)**: **MIT License** — https://github.com/microsoft/onnxruntime
- **OpenCV Zoo YuNet Face Detection (`yunet.onnx`)**: **MIT License** — https://github.com/opencv/opencv_zoo
- **MediaPipe Selfie Segmentation Landscape (`selfie_segmenter.onnx`)**: **Apache License 2.0** — https://github.com/google-ai-edge/mediapipe
- **OpenCV Zoo MediaPipe Palm Detection & Hand Pose (`palm_detection_mediapipe_2023feb.onnx`, `handpose_estimation_mediapipe_2023feb.onnx`)**: **Apache License 2.0** — https://github.com/opencv/opencv_zoo

---

## 2. Notable Rust & Native Library Dependencies

### MPL-2.0 Licensed Crates
The following transitive crates in `Cargo.lock` are licensed under the **Mozilla Public License 2.0 (`MPL-2.0`)**. PhoneCam uses them unmodified from crates.io; source code for each crate is publicly available at its upstream repository / crates.io package page:
- **`dwrote` (`0.11.5`)** — DirectWrite bindings used transitively by `gpui`.
- **`option-ext` (`0.2.0`)** — `Option` extension helpers used transitively by `dirs-sys`.
- **`cbindgen` (`0.28.0`)** — Build-time C header generator used transitively by `openh264-sys2` (not linked into shipped binaries).

### Core Permissive Rust & Android Crates / Libraries
- **`gpui` (`0.2.2`)** — **Apache-2.0** (Zed Industries)
- **`ort` (`2.0.0-rc.15`)** — **MIT OR Apache-2.0** (`load-dynamic` wrapper crate)
- **`rustls` (`0.23.46`)**, **`rustls-pki-types` (`1.15.1`)**, **`ring` (`0.17.14`)** — **Apache-2.0 / MIT / ISC-style** (TLS 1.3 transport and ECDSA P-256 certificate generation)
- **`patches/xattr` (`0.2.3`)** — **MIT OR Apache-2.0** (local patch fixing Linux `ENOATTR` -> `ENODATA` mapping for `zed-async-tar`)
- **AndroidX, Jetpack Compose, Material3, Camera2, ZXing** — **Apache-2.0**

For the complete machine-readable Rust dependency tree and license list, run `cargo metadata --format-version 1` or `cargo tree`.
