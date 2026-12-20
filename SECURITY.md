# Security Policy & Threat Model

## Reporting a Vulnerability

PhoneCam takes local network security, cryptographic authentication, and system privilege boundaries seriously.

**Please do not report security vulnerabilities through public GitHub issues.**

Instead, report vulnerabilities privately via GitHub Security Advisories:
- Open a private advisory at: `https://github.com/primahagantha/phonecam/security/advisories/new`

When submitting a report, please include:
- Affected component(s) (e.g., `phonecam-protocol`, `phonecam-core`, `phonecam-framebus`, `phonecam-app`, `native/`, or `apps/android`) and version/commit.
- Reproduction steps, proof-of-concept, or packet/memory trace.
- Potential impact (e.g., LAN MITM, replay, privilege escalation, DLL hijack, or local DoS).

We aim to acknowledge new private reports within **72 hours**, confirm severity and scope within **7 days**, and coordinate a fix and advisory before public disclosure.

---

## Supported Versions

| Version | Supported | Notes |
| :--- | :--- | :--- |
| `1.6.x` ("Big Score") | **Yes** | Adds TLS 1.3 transport encryption with QR cert pinning, DPAPI secret protection, `PairRequest` monotonic nonce enforcement, seqlock resize hardening, and `onnxruntime.dll` hijack mitigations. |
| `< 1.6.0` | **No** | Pre-1.6.0 builds transmit TCP `48721` traffic without TLS 1.3 and store `deviceSecret` without DPAPI encryption. Upgrade to `1.6.0+`. |

---

## Security Architecture & Threat Model

### 1. Local-Only Operation & Zero Telemetry
- PhoneCam has **no cloud backend**, analytics, or background telemetry.
- All video decoding, 3D LUT grading, Auto-Framing, Portrait Bokeh, and optional ONNX vision execute locally on the user's phone and desktop.
- The GitHub Release update checker is strictly opt-in and only contacts `api.github.com` when explicitly triggered by the user.

### 2. Transport Security (TLS 1.3 + Certificate Fingerprint Pinning)
- All phone-facing traffic on TCP port `48721` (`Control = 1`, `Video = 2`, `Audio = 3`) runs inside **TLS 1.3** (`TLSv1.3` only; no TLS 1.2 or plaintext fallback).
- On first startup, Desktop generates and persists a self-signed ECDSA P-256 (`prime256v1`) X.509 v3 certificate and PKCS#8 private key (`phonecam-core::tls::TlsIdentity`).
- The certificate SHA-256 fingerprint (`tlsCertSha256`, 64 lowercase hex characters of raw DER bytes) is embedded in:
  - QR pairing payloads (`QrPayload`)
  - UDP `48720` discovery beacons (`DesktopBeacon`)
  - `PairingStatus` and `ServerHandshakeResponse`
- Android (`PeerConnection.kt`) pins `SHA-256(cert.encoded)` via a custom `X509TrustManager` and persists `tlsCertSha256` per `serverId` in `IdentityStore` (hostname verification is skipped because LAN IPs vary and USB uses `127.0.0.1`). For first-time USB ADB (`127.0.0.1`) pairing without a prior QR scan, TOFU pinning is permitted only on loopback and locked into `IdentityStore` from `ServerHandshakeResponse`.

### 3. Pairing, Authentication & Replay Protection
- **First-contact pairing**: 128-bit CSPRNG single-use QR token (5-minute TTL) + explicit human approval on the desktop. Returning `busy` peeks without spending the pairing token.
- **Session authentication**: 256-bit per-device secret with constant-time `HMAC-SHA256(secret, serverNonce || clientNonce)`.
- **Monotonic replay guard**: Both `Session` auth and `PairRequest` enforce a strictly increasing persisted `u64` `client_nonce`. Android persists nonces synchronously (`@Synchronized` + `.commit()`).

### 4. Secrets at Rest & Log Redaction
- Desktop persists paired device records in `%APPDATA%\PhoneCam\devices.json` with Windows **DPAPI** protection (`CryptProtectData` / `CryptUnprotectData`) on `deviceSecret` (failing closed rather than writing plaintext on Windows DPAPI errors; Unix writes `0600` files).
- Android stores identity credentials in private app storage with cloud/device backup excluded (`data_extraction_rules.xml`).
- All desktop log sinks (including `DynamicConsoleWriter`) pass through `redact()`, stripping contiguous case-insensitive hexadecimal sequences of 32+ characters so pairing tokens, secrets, and HMAC digests are never written in cleartext.

### 5. Shared Memory Framebus & Windows Privileges
- `PhoneCamVirtualCamera.dll` runs inside Windows Camera Frame Server (`svchost.exe -k Camera`, `NT AUTHORITY\LocalService`) and `PhoneCamDirectShowCam.dll` runs in-process within user-mode video apps. Neither uses a kernel-mode driver.
- The backing file `C:\ProgramData\PhoneCam\framebuffer-v2.bin` uses an explicit SDDL in both Rust and C++ (no `AU` cross-user read grant; reparse points rejected on open and ACLs applied by handle):
  - Directory: `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGX;;;IU)(A;;GRGX;;;LS)`
  - File: `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;IU)(A;;GRGW;;;LS)`
  - `IU` (Interactive Users) has `GRGW` so unelevated desktop runs can write even when initialized by an elevated installer.
  - `LS` (`LocalService`) has `GRGW` so the Frame Server can interlocked-update the 4-byte `readers` counter.
  - `AU` (Authenticated Users) has **no** access grant, blocking non-interactive cross-user frame eavesdropping.
  - **Accepted residual risk**: Because `IU` holds `GRGW` until the `readers` counter is separated into a distinct section, another process running inside the same interactive session can read/write frames. `C:\ProgramData\PhoneCam` is cleaned on uninstall.
- Windows Defender Firewall rules added by `scripts/installer.nsi` (`TCP 48721`, `UDP 48720`) are scoped to `profile=private`.

### 6. Dynamic ML Runtime & Supply Chain
- `discover_ort_dylib` and `discover_model_file` (`crates/phonecam-media/src/ml_vision.rs`) gate current-working-directory lookups behind `PHONECAM_ALLOW_CWD_ORT=1`, reject symlinks, and support SHA-256 verification.
- `scripts/fetch-adb.ps1` pins Android SDK Platform-Tools `r36.0.1` with SHA-256 verification; `scripts/fetch-ml-models.ps1` pins ONNX model and NuGet package URLs with SHA-256 verification (re-verifying cached `onnxruntime.dll`) and fails closed in `release.yml`.
- **Release binary signing**: Android release builds fail closed when persistent keystore secrets are configured. Windows binaries and the NSIS installer currently ship **unsigned** unless SignPath.io or Authenticode secrets are configured in GitHub Actions; always verify downloaded artifacts against `SHA256SUMS.txt` attached to each GitHub Release.
