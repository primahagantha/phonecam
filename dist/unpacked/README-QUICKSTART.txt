========================================================================
                     CamWisp
  100% Open-Source Android-to-PC Webcam in Native Rust + GPUI + C++
========================================================================

CONTENTS OF THIS PACKAGE:
-------------------------
1. camwisp.exe                  - Native Rust desktop app (GPUI + openh264)
2. run-portable.bat              - Portable launcher (checks vcam + sets ADB PATH)
3. PhoneCam.apk                  - Android Camera2 + MediaCodec H.264 client app
4. PhoneCamVirtualCamera.dll     - Windows 11 Media Foundation vcam DLL (built via scripts/build-vcam.ps1)
5. PhoneCamDirectShowCam.dll     - Windows 10 DirectShow vcam DLL (built via scripts/build-vcam.ps1)
6. phonecam-vcam-register.exe    - Virtual camera registration helper (auto-selects Win11 MF / Win10 DirectShow)
7. install-virtual-camera.bat    - Register Virtual Camera (Run as Administrator)
8. uninstall-virtual-camera.bat  - Unregister Virtual Camera (Run as Administrator)
9. adb.exe / AdbWinApi*.dll      - Official Google ADB tools for USB cable mode (staged via scripts/fetch-adb.ps1)

QUICK SETUP GUIDE:
------------------
Step 1: Register the Windows Virtual Camera (One-Time Setup)
  - Right-click `install-virtual-camera.bat` and choose "Run as administrator".
  - This automatically selects Windows 11 Media Foundation (`PhoneCamVirtualCamera.dll`)
    or Windows 10 DirectShow (`PhoneCamDirectShowCam.dll`) and registers
    "CamWisp Camera" so OBS, Zoom, Discord, Teams, and browsers can select it.

Step 2: Install CamWisp on your Android phone
  - Copy `PhoneCam.apk` to your phone and install it (allow "Install unknown apps"),
    OR connect via USB with USB Debugging enabled and click "Install app on phone"
    in the CamWisp desktop Setup tab.
  - Note: If `PhoneCam.apk` is missing or empty in a dev build, download the latest
    APK from https://github.com/primahagantha/phonecam/releases

Step 3: Allow Firewall Ports (Wi-Fi Mode) & Connect
  - USB: Plug in your phone with USB Debugging ON. CamWisp runs
    `adb reverse tcp:48721 tcp:48721` automatically.
  - Wi-Fi: Ensure PC and phone are on the same LAN. If Windows Defender Firewall
    prompts for `camwisp.exe`, allow Private networks (TCP 48721 & UDP 48720).
    Scan the desktop QR code with CamWisp and approve the matching code on your PC.

AUDIO ROUTING:
--------------
  - Phone audio streams as 16-bit PCM (`48kHz`/`16kHz`) to the desktop Audio
    Monitor (16-segment dBFS VU meter) and can be routed via Windows `waveOut`
    to VB-Audio Virtual Cable (`CABLE Input`) or Windows playback devices under
    Capture -> Labs -> Audio Monitor & Output (defaults to Monitor Only).
  - A native kernel virtual microphone driver remains on the Roadmap.

SYSTEM REQUIREMENTS & CURRENT STATUS:
-------------------------------------
* Windows:
  - Windows 11 (Build 22621 / 22H2 or newer, x64): Supported with user-mode
    Windows Media Foundation Virtual Camera (`PhoneCamVirtualCamera.dll`).
  - Windows 10 (Build 17763 / 1809 or newer, x64): Supported with user-mode
    DirectShow Virtual Camera (`PhoneCamDirectShowCam.dll`).
* GPU: DirectX 11 / Direct3D 11 compatible graphics adapter.
* Android: Android 8.0 (Oreo, API 26) or newer.
* Roadmap: Linux v4l2loopback live hardware testing (experimental writer
  implemented), macOS CoreMediaIO, native kernel virtual microphone driver, and iOS.
========================================================================
