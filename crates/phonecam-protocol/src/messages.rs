//! Every message type on the wire (docs/protocol.md §3, §6, §9).
//!
//! The phone-facing messages are `#[deny]`-adjacent: a missing field is a
//! protocol break. Serde is configured to serialize `None` as absent rather than
//! `null` where the phone omits it, and to tolerate unknown fields, because a
//! newer phone may send more than this build knows.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/* ------------------------------------------------------------------ */
/* Enums (§5.2, §5.3, §7.1)                                           */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ChannelRole {
    Control = 1,
    Video = 2,
    Audio = 3,
}

impl ChannelRole {
    pub fn from_wire(value: u8) -> Self {
        match value {
            2 => Self::Video,
            3 => Self::Audio,
            _ => Self::Control,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AuthMode {
    /// Accepted only from `127.0.0.1`.
    Loopback = 0,
    /// One-time 32-hex-char token from the QR payload.
    PairingToken = 1,
    /// `deviceId:hexHmac`.
    DeviceSecret = 2,
    /// `deviceId:request:hexHmac` — raises a desktop approval prompt.
    PairRequest = 3,
}

impl AuthMode {
    pub fn from_wire(value: u8) -> Self {
        match value {
            1 => Self::PairingToken,
            2 => Self::DeviceSecret,
            3 => Self::PairRequest,
            _ => Self::Loopback,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HandshakeStatus {
    Ok = 0,
    /// Bad token / bad HMAC / replayed nonce.
    Denied = 1,
    VersionMismatch = 2,
    /// Malformed handshake.
    BadRequest = 3,
    /// Another, already-paired phone holds the session.
    Busy = 4,
    TokenExpired = 5,
    /// `pairRequest` raised; awaiting desktop approval.
    ApprovalPending = 6,
    /// Loopback mode from a non-loopback peer.
    UnauthorizedSource = 7,
}

impl HandshakeStatus {
    pub fn from_wire(value: u8) -> Self {
        match value {
            0 => Self::Ok,
            1 => Self::Denied,
            2 => Self::VersionMismatch,
            4 => Self::Busy,
            5 => Self::TokenExpired,
            6 => Self::ApprovalPending,
            7 => Self::UnauthorizedSource,
            _ => Self::BadRequest,
        }
    }
}

/// Bit flags on a video packet (§7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFlags(pub u8);

impl VideoFlags {
    pub const NONE: Self = Self(0);
    pub const KEYFRAME: Self = Self(1 << 0);
    pub const CODEC_CONFIG: Self = Self(1 << 1);
    pub const END_OF_STREAM: Self = Self(1 << 2);

    pub fn is_keyframe(self) -> bool {
        self.0 & (1 << 0) != 0
    }
    pub fn is_codec_config(self) -> bool {
        self.0 & (1 << 1) != 0
    }
    pub fn is_end_of_stream(self) -> bool {
        self.0 & (1 << 2) != 0
    }
}

/// Bit flags on an audio packet (§7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioFlags(pub u8);

impl AudioFlags {
    pub const NONE: Self = Self(0);
    pub const END_OF_STREAM: Self = Self(1 << 0);
    pub const DISCONTINUITY: Self = Self(1 << 1);

    pub fn is_end_of_stream(self) -> bool {
        self.0 & Self::END_OF_STREAM.0 != 0
    }

    pub fn is_discontinuity(self) -> bool {
        self.0 & Self::DISCONTINUITY.0 != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoCodec {
    H264 = 1,
}

impl VideoCodec {
    pub fn from_wire(value: u8) -> Self {
        // H.264 is the only defined codec; anything else is still treated as
        // H.264 rather than rejected, matching the phone's own tolerance.
        let _ = value;
        Self::H264
    }
}

/* ------------------------------------------------------------------ */
/* Discovery (§3)                                                      */
/* ------------------------------------------------------------------ */

/// Desktop → broadcast (§3.1). Advertises a PC ready to accept a phone.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DesktopBeacon {
    pub t: String,
    pub v: u8,
    pub role: String,
    pub server_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub pairing_open: bool,
    pub pairing_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub paired_device_ids: Vec<String>,
    /// A control channel is up, so the PC is taken. Advisory for auto-connect;
    /// the handshake's `busy` (§5.3) is the strict rule.
    pub busy: bool,
    pub version: String,
    /// SHA-256 of the desktop's X.509 DER certificate (64 lowercase hex chars) for TLS 1.3 pinning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert_sha256: Option<String>,
    /// Additive v1.6.0+ protocol capabilities (e.g. `["tls1.3", "audio-pts-v1"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

impl DesktopBeacon {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        server_id: impl Into<String>,
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        pairing_open: bool,
        pairing_id: Option<String>,
        paired_device_ids: Vec<String>,
        busy: bool,
        version: impl Into<String>,
    ) -> Self {
        Self {
            t: "phonecam.beacon".into(),
            v: 1,
            role: "desktop".into(),
            server_id: server_id.into(),
            name: name.into(),
            host: host.into(),
            port,
            pairing_open,
            pairing_id,
            paired_device_ids,
            busy,
            version: version.into(),
            tls_cert_sha256: None,
            capabilities: Vec::new(),
        }
    }

    pub fn with_tls_cert_sha256(mut self, sha256: Option<String>) -> Self {
        self.tls_cert_sha256 = sha256;
        self
    }

    pub fn with_capabilities(mut self, capabilities: Vec<String>) -> Self {
        self.capabilities = capabilities;
        self
    }
}

/// Phone → broadcast (§3.2). Lets the desktop list nearby phones for UX.
///
/// Discovery is **unauthenticated by design** — any device can claim any name.
/// It is therefore a hint for the UI, never a credential.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PhoneBeacon {
    pub t: String,
    pub v: u8,
    pub role: String,
    pub device_id: String,
    pub name: String,
    pub model: String,
    pub android_version: i32,
    pub app_version: String,
    pub streaming: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiscoveryProbe {
    pub t: String,
    pub v: u8,
    pub role: String,
}

impl DiscoveryProbe {
    pub fn phone() -> Self {
        Self {
            t: "phonecam.probe".into(),
            v: 1,
            role: "phone".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "t")]
pub enum DiscoveryMessage {
    #[serde(rename = "phonecam.beacon")]
    Beacon(serde_json::Value),
    #[serde(rename = "phonecam.probe")]
    Probe(DiscoveryProbe),
}

/* ------------------------------------------------------------------ */
/* Pairing (§4.1)                                                      */
/* ------------------------------------------------------------------ */

/// The QR payload the desktop renders and the phone scans.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct QrPayload {
    pub protocol: String,
    pub version: u8,
    pub host: String,
    pub port: u16,
    /// 32 lowercase hex chars. Single use, TTL 5 minutes, never logged.
    pub token: String,
    pub name: String,
    #[serde(rename = "serverId")]
    pub server_id: String,
    /// SHA-256 of the desktop's X.509 DER certificate (64 lowercase hex chars) for TLS 1.3 pinning.
    #[serde(
        rename = "tlsCertSha256",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tls_cert_sha256: Option<String>,
}

impl QrPayload {
    pub fn with_tls_cert_sha256(mut self, sha256: Option<String>) -> Self {
        self.tls_cert_sha256 = sha256;
        self
    }

    pub fn is_well_formed(&self) -> bool {
        let cert_ok = matches!(&self.tls_cert_sha256, Some(fp) if is_sha256_hex(fp));
        self.protocol == "phonecam"
            && self.version == 1
            && !self.host.is_empty()
            && self.port > 0
            && self.token.len() == 32
            && self
                .token
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            && cert_ok
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/* ------------------------------------------------------------------ */
/* Capabilities (§6.3, PRD §44)                                        */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CameraFacing {
    Back,
    Front,
    External,
    #[default]
    Unknown,
}

impl CameraFacing {
    pub fn from_wire(value: &str) -> Self {
        match value {
            "back" => Self::Back,
            "front" => Self::Front,
            "external" => Self::External,
            _ => Self::Unknown,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Front => "front",
            Self::External => "external",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CameraCapability {
    pub id: String,
    pub facing: CameraFacing,
    /// Encoded output sizes as `WxH`, largest first.
    pub resolutions: Vec<String>,
    /// Frame rates supported at the largest resolution, ascending.
    pub fps: Vec<u32>,
    pub torch: bool,
    pub focus: bool,
    pub zoom: bool,
    pub exposure: bool,
    #[serde(rename = "whiteBalance")]
    pub white_balance: bool,
    #[serde(rename = "minZoom")]
    pub min_zoom: f32,
    #[serde(rename = "maxZoom")]
    pub max_zoom: f32,
    /// Sensor rotation relative to the device's natural orientation.
    #[serde(rename = "orientationDegrees")]
    pub orientation_degrees: u32,
    /// Maximum achievable FPS per `WxH` resolution (normal AE or verified high-speed).
    #[serde(
        rename = "resolutionMaxFps",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub resolution_max_fps: BTreeMap<String, u32>,
    /// `WxH` resolutions that require a constrained high-speed session for 60 fps.
    #[serde(
        rename = "highSpeedSizes",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub high_speed_sizes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceCapabilities {
    pub model: String,
    #[serde(rename = "androidVersion")]
    pub android_version: i32,
    #[serde(rename = "appVersion")]
    pub app_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CapabilitiesPayload {
    pub device: DeviceCapabilities,
    pub cameras: Vec<CameraCapability>,
}

/* ------------------------------------------------------------------ */
/* Shared enums                                                        */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ScreenMode {
    KeepOn,
    Dim,
    Black,
}

impl ScreenMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KeepOn => "keepOn",
            Self::Dim => "dim",
            Self::Black => "black",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum QualityMode {
    /// The core may move the adaptive ladder.
    #[default]
    Auto,
    /// The user's choice is pinned.
    Manual,
}

impl QualityMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
}

/// Anti-flicker / anti-banding mode for camera sensor exposure (§6.2).
/// Eliminates beat flicker caused by 50 Hz or 60 Hz AC electrical grid lighting.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AntiFlickerMode {
    /// Dynamic hal-level frequency detection.
    #[default]
    Auto,
    /// 50 Hz AC grid (Europe, Asia, Australia, UK, Africa).
    #[serde(rename = "50hz")]
    Hz50,
    /// 60 Hz AC grid (Americas, Japan 60Hz areas, Taiwan, Philippines).
    #[serde(rename = "60hz")]
    Hz60,
    /// Antibanding filter disabled.
    Off,
}

impl AntiFlickerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hz50 => "50hz",
            Self::Hz60 => "60hz",
            Self::Off => "off",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "50hz" | "50" => Some(Self::Hz50),
            "60hz" | "60" => Some(Self::Hz60),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThermalState {
    #[default]
    None,
    Light,
    Moderate,
    Severe,
    Critical,
    Emergency,
    Shutdown,
}

impl ThermalState {
    /// At `critical` and above the platform is about to clamp the encoder, so
    /// the ladder skips its dwell period and steps down immediately (§48).
    pub fn is_critical(self) -> bool {
        matches!(self, Self::Critical | Self::Emergency | Self::Shutdown)
    }

    /// `moderate` and above: enough to count as evidence the stream is
    /// struggling, but not enough to skip the dwell. `"none"` and `"light"`
    /// are neither.
    pub fn is_stressed(self) -> bool {
        matches!(
            self,
            Self::Moderate | Self::Severe | Self::Critical | Self::Emergency | Self::Shutdown
        )
    }
}

/* ------------------------------------------------------------------ */
/* Phone → desktop control (§6.1)                                      */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t")]
pub enum PhoneToDesktop {
    #[serde(rename = "hello")]
    Hello {
        protocol: u8,
        #[serde(rename = "deviceId")]
        device_id: String,
        #[serde(rename = "deviceName")]
        device_name: String,
        model: String,
        #[serde(rename = "androidVersion")]
        android_version: i32,
        #[serde(rename = "appVersion")]
        app_version: String,
    },
    #[serde(rename = "capabilities")]
    Capabilities {
        device: DeviceCapabilities,
        cameras: Vec<CameraCapability>,
    },
    #[serde(rename = "state")]
    State(PhoneState),
    #[serde(rename = "stats")]
    Stats(PhoneStats),
    #[serde(rename = "pong")]
    Pong {
        #[serde(rename = "clientNonce")]
        client_nonce: u64,
    },
    /// Sent by the phone when the desktop approved a §4.3 request.
    #[serde(rename = "pair_token")]
    PairToken { token: String },
    /// `message` is already user-facing prose (§6.1).
    #[serde(rename = "error")]
    Error { code: String, message: String },
}

/// The phone's reported stream state (§6.1).
///
/// `actual_resolution` / `actual_fps` are what the encoder really did, which is
/// why every quality announcement is labelled from these and not from the
/// request (§11).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PhoneState {
    pub streaming: bool,
    pub camera: String,
    pub resolution: String,
    pub fps: u32,
    #[serde(rename = "actualResolution")]
    pub actual_resolution: String,
    #[serde(rename = "actualFps")]
    pub actual_fps: u32,
    pub bitrate: u64,
    pub mirror: bool,
    pub rotation: u32,
    pub torch: bool,
    pub zoom: f32,
    pub battery: i32,
    pub charging: bool,
    pub thermal: ThermalState,
    #[serde(default, rename = "antiFlicker")]
    pub anti_flicker: AntiFlickerMode,
    #[serde(default)]
    pub orientation: Option<u32>,
    #[serde(default, rename = "audioSampleRate")]
    pub audio_sample_rate: Option<u32>,
    /// Capture FPS path used on the phone (`"normal_ae"`, `"high_speed"`, or `"fallback"`).
    #[serde(
        default,
        rename = "actualFpsMode",
        skip_serializing_if = "Option::is_none"
    )]
    pub actual_fps_mode: Option<String>,
    /// Physical camera id in use on the phone (e.g. `"0"`, `"1"`).
    #[serde(
        default,
        rename = "physicalCameraId",
        skip_serializing_if = "Option::is_none"
    )]
    pub physical_camera_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PhoneStats {
    pub fps: f64,
    pub bitrate: u64,
    pub dropped: f64,
    #[serde(rename = "encodedFrames")]
    pub encoded_frames: u64,
    #[serde(rename = "rttUs")]
    pub rtt_us: i64,
    pub thermal: ThermalState,
}

/* ------------------------------------------------------------------ */
/* Desktop → phone control (§6.2)                                      */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t")]
#[serde(rename_all = "snake_case")]
pub enum DesktopToPhone {
    #[serde(rename = "welcome")]
    Welcome {
        protocol: u8,
        #[serde(rename = "serverVersion")]
        server_version: String,
        #[serde(rename = "serverName")]
        server_name: String,
    },
    #[serde(rename = "set_camera")]
    SetCamera {
        /// `"back"`, `"front"`, or a camera id string.
        camera: String,
    },
    /// Serializes through `SetVideoWire` because `fps` is `int | "auto"` and
    /// serde cannot flatten a scalar into a struct.
    #[serde(rename = "set_video")]
    SetVideo {
        /// `"auto"` or `WxH`.
        resolution: String,
        /// `"auto"` or an integer.
        fps: FpsValue,
        bitrate: u64,
    },
    #[serde(rename = "set_image")]
    SetImage {
        mirror: bool,
        rotation: u32,
        zoom: f32,
    },
    #[serde(rename = "set_torch")]
    SetTorch { enabled: bool },
    #[serde(rename = "set_exposure")]
    SetExposure { compensation: i32 },
    #[serde(rename = "set_white_balance")]
    SetWhiteBalance { kelvin: Option<u32> },
    #[serde(rename = "set_focus")]
    SetFocus { distance: Option<f32> },
    #[serde(rename = "set_focus_region")]
    SetFocusRegion {
        x: Option<f32>,
        y: Option<f32>,
        w: Option<f32>,
        h: Option<f32>,
        #[serde(default)]
        auto_ae: bool,
    },
    #[serde(rename = "request_keyframe")]
    RequestKeyframe,
    #[serde(rename = "set_audio_stream")]
    SetAudioStream { enabled: bool },
    #[serde(rename = "set_anti_flicker")]
    SetAntiFlicker { mode: AntiFlickerMode },
    #[serde(rename = "set_screen")]
    SetScreen { mode: ScreenMode },
    #[serde(rename = "set_quality_mode")]
    SetQualityMode { mode: QualityMode },
    #[serde(rename = "start_stream")]
    StartStream,
    #[serde(rename = "stop_stream")]
    StopStream,
    #[serde(rename = "ping")]
    Ping {
        #[serde(rename = "serverNonce")]
        server_nonce: u64,
    },
    #[serde(rename = "pair_approved")]
    PairApproved { token: String },
    #[serde(rename = "pair_denied")]
    PairDenied { reason: String },
    #[serde(rename = "error")]
    Error { code: String, message: String },
}

/// `fps` is `int | "auto"` on the wire.
///
/// `#[serde(flatten)]` cannot carry a non-map, so this serializes itself with
/// explicit impls rather than deriving. The phone rejects a JSON number where
/// it expects the string `"auto"`, and vice versa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FpsValue {
    Auto,
    Fixed(u32),
}

impl FpsValue {
    pub fn auto() -> Self {
        Self::Auto
    }
    pub const fn fixed(value: u32) -> Self {
        Self::Fixed(value)
    }

    pub fn from_wire(value: &serde_json::Value) -> Self {
        match value {
            serde_json::Value::Number(n) => n
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .map(Self::Fixed)
                .unwrap_or(Self::Auto),
            _ => Self::Auto,
        }
    }
}

impl Serialize for FpsValue {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Auto => s.serialize_str("auto"),
            Self::Fixed(v) => s.serialize_u32(*v),
        }
    }
}

impl<'de> Deserialize<'de> for FpsValue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(d)?;
        Ok(Self::from_wire(&value))
    }
}

/* ------------------------------------------------------------------ */
/* Core UI state types                                                 */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

/// The core's session phase (§12).
///
/// This is a claim about whether a picture is flowing, so it is set only when
/// that is true. A video socket being accepted is **not** `streaming`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum StreamPhase {
    /// No phone.
    #[default]
    Idle,
    /// A phone is connected and the stream is being set up.
    Connecting,
    /// The phone is connected, the transport is up, no stream is running.
    Connected,
    /// A decoded frame has been published for the current stream.
    Streaming,
    /// The phone is gone and the core is waiting for it.
    Reconnecting,
    /// The last attempt failed; `error` says why.
    Error,
}

impl StreamPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Streaming => "streaming",
            Self::Reconnecting => "reconnecting",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum VcamState {
    #[default]
    Stopped,
    Starting,
    Running,
    Error,
}

impl VcamState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    #[default]
    None,
    Lan,
    Usb,
}

impl TransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Lan => "lan",
            Self::Usb => "usb",
        }
    }
}

/// What the **core** measured (§12).
///
/// None of these is a verdict on the phone's encoder; the phone reports its own
/// drops in `PhoneStats::dropped`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ConnectionStats {
    /// Frames the core published per second, over the last second.
    pub fps: f64,
    /// Bytes received per second, over the last second.
    pub bitrate: u64,
    /// The measured round trip (ping → pong). `-1` means none has been measured
    /// yet: a ping with no pong within one interval resets the measurement, so
    /// there is no 0 ms round trip.
    #[serde(rename = "latencyMs")]
    pub latency_ms: f64,
    /// Frames the **decoder** dropped, as a percentage of frames offered.
    #[serde(rename = "droppedPercent")]
    pub dropped_percent: f64,
    #[serde(rename = "decodedFrames")]
    pub decoded_frames: u64,
    #[serde(rename = "decodeQueueDepth")]
    pub decode_queue_depth: i64,
    /// A verdict on the decode path only: `excellent` < 1%, `good` ≤ 3%,
    /// `unstable` > 3%. It does not consult `latency_ms`.
    pub quality: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AdbDevice {
    pub serial: String,
    pub model: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VcamStatus {
    pub state: VcamState,
    pub name: String,
    /// Whether the COM class resolves machine-wide — whether other apps can
    /// select "PhoneCam Camera" at all.
    pub registered: bool,
    /// How many apps currently hold the camera open.
    pub consumers: u32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutputTransform {
    pub mirror: bool,
    pub rotation: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct UsbStatus {
    /// `adb` was found and can be run.
    ///
    /// Deliberately separate from `available`. The UI used to read `available`
    /// as "the platform tools are installed", so a PC with adb present and
    /// nothing plugged in showed "Platform tools not found".
    #[serde(rename = "adbAvailable")]
    pub adb_available: bool,
    /// A phone is present on the cable (`adb devices` listed one).
    pub available: bool,
    pub authorized: bool,
    pub devices: Vec<AdbDevice>,
    pub forwarding: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PairingStatus {
    pub open: bool,
    #[serde(rename = "pairingId")]
    pub pairing_id: Option<String>,
    #[serde(rename = "expiresAt")]
    pub expires_at: Option<i64>,
    pub hosts: Vec<String>,
    #[serde(rename = "qrPayloads")]
    pub qr_payloads: Vec<String>,
    #[serde(
        rename = "tlsCertSha256",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tls_cert_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceIdentity {
    #[serde(rename = "deviceId")]
    pub device_id: String,
    pub name: String,
    pub model: String,
    #[serde(rename = "androidVersion")]
    pub android_version: i32,
}

/// A phone seen on the network via its discovery beacon (§3.2).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NearbyPhone {
    #[serde(rename = "deviceId")]
    pub device_id: String,
    pub name: String,
    pub model: String,
    pub address: String,
    #[serde(rename = "androidVersion")]
    pub android_version: i32,
    pub streaming: bool,
}

/// The full core state, emitted on every `state` event and on attach.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CoreState {
    pub transport: TransportKind,
    pub phase: StreamPhase,
    pub device: Option<DeviceIdentity>,
    pub capabilities: Option<CapabilitiesPayload>,
    pub phone: Option<PhoneState>,
    pub stats: ConnectionStats,
    pub vcam: Option<VcamStatus>,
    pub output: Option<OutputTransform>,
    pub usb: UsbStatus,
    pub pairing: PairingStatus,
    pub error: Option<CoreError>,
    pub log_level: LogLevel,
    /// Whether the adaptive ladder may move (PRD §48).
    #[serde(rename = "qualityMode")]
    pub quality_mode: QualityMode,
    #[serde(rename = "nearbyPhones")]
    pub nearby_phones: Vec<NearbyPhone>,
}

impl Default for OutputTransform {
    fn default() -> Self {
        Self {
            mirror: false,
            rotation: 0,
            width: 1920,
            height: 1080,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CoreError {
    pub code: String,
    /// User-facing prose (§38).
    pub message: String,
}

/// The reply the core sends to a UI command, on the control tag.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandReply {
    pub ok: bool,
    pub error: Option<String>,
}

impl CommandReply {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(message.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_messages_serialize_to_the_wire_shape() {
        let m = DesktopToPhone::SetVideo {
            resolution: "1920x1080".into(),
            fps: FpsValue::fixed(30),
            bitrate: 8_000_000,
        };
        let v: serde_json::Value = serde_json::to_value(&m).unwrap();
        assert_eq!(v["t"], "set_video");
        assert_eq!(v["resolution"], "1920x1080");
        assert_eq!(v["fps"], 30);
        assert_eq!(v["bitrate"], 8_000_000);
    }

    #[test]
    fn fps_auto_serializes_as_a_string() {
        let m = DesktopToPhone::SetVideo {
            resolution: "auto".into(),
            fps: FpsValue::auto(),
            bitrate: 4_000_000,
        };
        let v: serde_json::Value = serde_json::to_value(&m).unwrap();
        assert_eq!(v["fps"], "auto");
    }

    #[test]
    fn phone_state_parses_camel_case_fields() {
        let json = r#"{"t":"state","streaming":true,"camera":"back","resolution":"1920x1080",
            "fps":30,"actualResolution":"1280x720","actualFps":30,"bitrate":4000000,
            "mirror":false,"rotation":0,"torch":false,"zoom":1.0,"battery":88,
            "charging":true,"thermal":"moderate"}"#;
        let m: PhoneToDesktop = serde_json::from_str(json).unwrap();
        match m {
            PhoneToDesktop::State(s) => {
                assert!(s.streaming);
                assert_eq!(s.actual_resolution, "1280x720");
                assert_eq!(s.thermal, ThermalState::Moderate);
                assert_eq!(s.orientation, None);
                assert_eq!(s.audio_sample_rate, None);
            }
            other => panic!("expected state, got {other:?}"),
        }

        let json_with_orientation = r#"{"t":"state","streaming":true,"camera":"back","resolution":"1920x1080",
            "fps":30,"actualResolution":"1920x1080","actualFps":30,"bitrate":8000000,
            "mirror":false,"rotation":0,"torch":false,"zoom":1.0,"battery":90,
            "charging":false,"thermal":"none","orientation":90,"audioSampleRate":48000}"#;
        let m2: PhoneToDesktop = serde_json::from_str(json_with_orientation).unwrap();
        match m2 {
            PhoneToDesktop::State(s) => {
                assert_eq!(s.orientation, Some(90));
                assert_eq!(s.audio_sample_rate, Some(48000));
            }
            other => panic!("expected state, got {other:?}"),
        }
    }

    #[test]
    fn phone_stats_parses_float_and_int_dropped() {
        let float_json = r#"{"t":"stats","fps":30.0,"bitrate":8000000,"dropped":0.0,"encodedFrames":120,"rttUs":15000,"thermal":"none"}"#;
        match serde_json::from_str::<PhoneToDesktop>(float_json).unwrap() {
            PhoneToDesktop::Stats(s) => {
                assert_eq!(s.dropped, 0.0);
                assert_eq!(s.encoded_frames, 120);
            }
            other => panic!("expected stats, got {other:?}"),
        }

        let frac_json = r#"{"t":"stats","fps":29.5,"bitrate":4000000,"dropped":2.5,"encodedFrames":300,"rttUs":20000,"thermal":"light"}"#;
        match serde_json::from_str::<PhoneToDesktop>(frac_json).unwrap() {
            PhoneToDesktop::Stats(s) => {
                assert!((s.dropped - 2.5).abs() < f64::EPSILON);
                assert_eq!(s.thermal, ThermalState::Light);
            }
            other => panic!("expected stats, got {other:?}"),
        }

        let int_json = r#"{"t":"stats","fps":30,"bitrate":8000000,"dropped":3,"encodedFrames":60,"rttUs":10000,"thermal":"none"}"#;
        match serde_json::from_str::<PhoneToDesktop>(int_json).unwrap() {
            PhoneToDesktop::Stats(s) => assert_eq!(s.dropped, 3.0),
            other => panic!("expected stats, got {other:?}"),
        }
    }

    #[test]
    fn thermal_critical_is_detected() {
        assert!(ThermalState::Critical.is_critical());
        assert!(ThermalState::Emergency.is_critical());
        assert!(!ThermalState::Severe.is_critical());
        assert!(!ThermalState::None.is_critical());
    }

    #[test]
    fn phase_strings_match_the_protocol() {
        assert_eq!(StreamPhase::Streaming.as_str(), "streaming");
        assert_eq!(StreamPhase::Reconnecting.as_str(), "reconnecting");
        // The wire value round-trips through serde.
        let v = serde_json::to_value(StreamPhase::Connected).unwrap();
        assert_eq!(v, "connected");
    }

    #[test]
    fn qr_payload_validates() {
        let good = QrPayload {
            protocol: "phonecam".into(),
            version: 1,
            host: "192.168.1.24".into(),
            port: 48721,
            token: "9f2ab4c71de8036f5a1c9e2d4b7f0a63".into(),
            name: "DESKTOP-ABC".into(),
            server_id: "pc-7f3c1a9e".into(),
            tls_cert_sha256: None,
        };
        assert!(!good.is_well_formed(), "tlsCertSha256 is required");
        let good_tls = good.clone().with_tls_cert_sha256(Some("a".repeat(64)));
        assert!(good_tls.is_well_formed());
        let bad_tls = good.clone().with_tls_cert_sha256(Some("NOT_HEX".into()));
        assert!(!bad_tls.is_well_formed());
        let mut bad = good_tls.clone();
        bad.token = "SHORT".into();
        assert!(!bad.is_well_formed());
        let mut bad = good_tls.clone();
        bad.token = "9F2AB4C71DE8036F5A1C9E2D4B7F0A63".into(); // uppercase
        assert!(!bad.is_well_formed());
    }

    #[test]
    fn desktop_beacon_serializes_camel_case() {
        let b = DesktopBeacon::new(
            "pc-1",
            "DESKTOP",
            "192.168.1.5",
            48721,
            true,
            Some("b41c".into()),
            vec!["android-a".into()],
            false,
            "1.0.0",
        )
        .with_tls_cert_sha256(Some("f".repeat(64)))
        .with_capabilities(crate::protocol_capabilities());
        let v = serde_json::to_value(&b).unwrap();
        assert_eq!(v["t"], "phonecam.beacon");
        assert_eq!(v["serverId"], "pc-1");
        assert_eq!(v["pairingOpen"], true);
        assert_eq!(v["pairingId"], "b41c");
        assert!(
            v.get("pairedDeviceIds").is_none(),
            "pairedDeviceIds must not be exposed on UDP beacons"
        );
        assert_eq!(v["tlsCertSha256"], "f".repeat(64));
        assert_eq!(v["capabilities"][0], crate::CAPABILITY_TLS13);
        assert_eq!(v["capabilities"][1], crate::CAPABILITY_AUDIO_PTS_V1);
    }

    #[test]
    fn screen_mode_serializes_as_camel_case() {
        let m = DesktopToPhone::SetScreen {
            mode: ScreenMode::KeepOn,
        };
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["mode"], "keepOn");
    }

    #[test]
    fn channel_role_audio_wire_conversion() {
        assert_eq!(ChannelRole::Audio as u8, 3);
        assert_eq!(ChannelRole::from_wire(3), ChannelRole::Audio);
    }

    #[test]
    fn pro_controls_serialization() {
        let exp = DesktopToPhone::SetExposure { compensation: -2 };
        let v = serde_json::to_value(&exp).unwrap();
        assert_eq!(v["t"], "set_exposure");
        assert_eq!(v["compensation"], -2);

        let wb = DesktopToPhone::SetWhiteBalance { kelvin: Some(5500) };
        let v = serde_json::to_value(&wb).unwrap();
        assert_eq!(v["t"], "set_white_balance");
        assert_eq!(v["kelvin"], 5500);

        let focus = DesktopToPhone::SetFocus {
            distance: Some(2.5),
        };
        let v = serde_json::to_value(&focus).unwrap();
        assert_eq!(v["t"], "set_focus");
        assert_eq!(v["distance"], 2.5);

        let audio = DesktopToPhone::SetAudioStream { enabled: true };
        let v = serde_json::to_value(&audio).unwrap();
        assert_eq!(v["t"], "set_audio_stream");
        assert_eq!(v["enabled"], true);

        let region = DesktopToPhone::SetFocusRegion {
            x: Some(0.5),
            y: Some(0.4),
            w: Some(0.2),
            h: Some(0.2),
            auto_ae: true,
        };
        let v = serde_json::to_value(&region).unwrap();
        assert_eq!(v["t"], "set_focus_region");
        assert_eq!(v["auto_ae"], true);
        let rt: DesktopToPhone = serde_json::from_value(v).unwrap();
        assert_eq!(rt, region);

        let reset_region = DesktopToPhone::SetFocusRegion {
            x: None,
            y: None,
            w: None,
            h: None,
            auto_ae: false,
        };
        let v = serde_json::to_value(&reset_region).unwrap();
        assert_eq!(v["t"], "set_focus_region");
        let rt: DesktopToPhone = serde_json::from_value(v).unwrap();
        assert_eq!(rt, reset_region);

        let kf = DesktopToPhone::RequestKeyframe;
        let v = serde_json::to_value(&kf).unwrap();
        assert_eq!(v["t"], "request_keyframe");
        let rt: DesktopToPhone = serde_json::from_value(v).unwrap();
        assert_eq!(rt, kf);
    }

    #[test]
    fn camera_capability_roundtrip_and_backward_compat() {
        // Legacy phone JSON without resolutionMaxFps or highSpeedSizes must deserialize cleanly.
        let old_json = r#"{
            "id": "0",
            "facing": "back",
            "resolutions": ["3840x2160", "1920x1080", "1280x720"],
            "fps": [24, 30, 60],
            "torch": true,
            "focus": true,
            "zoom": true,
            "exposure": true,
            "whiteBalance": true,
            "minZoom": 1.0,
            "maxZoom": 8.0,
            "orientationDegrees": 90
        }"#;
        let cap: CameraCapability = serde_json::from_str(old_json).unwrap();
        assert_eq!(cap.id, "0");
        assert!(cap.resolution_max_fps.is_empty());
        assert!(cap.high_speed_sizes.is_empty());

        // Serializing empty additive fields must omit them for wire compactness/compat.
        let old_val = serde_json::to_value(&cap).unwrap();
        assert!(old_val.get("resolutionMaxFps").is_none());
        assert!(old_val.get("highSpeedSizes").is_none());

        // New phone JSON with per-resolution FPS caps and high-speed sizes round-trips cleanly.
        let new_json = r#"{
            "id": "0",
            "facing": "back",
            "resolutions": ["3840x2160", "1920x1080", "1280x720"],
            "fps": [24, 30, 60],
            "torch": true,
            "focus": true,
            "zoom": true,
            "exposure": true,
            "whiteBalance": true,
            "minZoom": 1.0,
            "maxZoom": 8.0,
            "orientationDegrees": 90,
            "resolutionMaxFps": {"3840x2160": 30, "1920x1080": 60, "1280x720": 60},
            "highSpeedSizes": ["1920x1080", "1280x720"]
        }"#;
        let cap2: CameraCapability = serde_json::from_str(new_json).unwrap();
        assert_eq!(cap2.resolution_max_fps.get("3840x2160"), Some(&30));
        assert_eq!(cap2.resolution_max_fps.get("1920x1080"), Some(&60));
        assert_eq!(cap2.high_speed_sizes, vec!["1920x1080", "1280x720"]);

        let roundtrip: CameraCapability =
            serde_json::from_str(&serde_json::to_string(&cap2).unwrap()).unwrap();
        assert_eq!(roundtrip, cap2);
    }

    #[test]
    fn phone_state_actual_fps_mode_roundtrip_and_backward_compat() {
        let old_json = r#"{"t":"state","streaming":true,"camera":"0","resolution":"1280x720",
            "fps":60,"actualResolution":"1280x720","actualFps":60,"bitrate":6000000,
            "mirror":false,"rotation":0,"torch":false,"zoom":1.0,"battery":85,
            "charging":false,"thermal":"none"}"#;
        let parsed: PhoneToDesktop = serde_json::from_str(old_json).unwrap();
        let PhoneToDesktop::State(old_state) = parsed else {
            panic!("expected state");
        };
        assert_eq!(old_state.actual_fps_mode, None);
        let old_val = serde_json::to_value(&old_state).unwrap();
        assert!(old_val.get("actualFpsMode").is_none());

        let new_json = r#"{"t":"state","streaming":true,"camera":"0","resolution":"1920x1080",
            "fps":60,"actualResolution":"1920x1080","actualFps":60,"bitrate":12000000,
            "mirror":false,"rotation":0,"torch":false,"zoom":1.0,"battery":85,
            "charging":true,"thermal":"none","actualFpsMode":"high_speed"}"#;
        let parsed2: PhoneToDesktop = serde_json::from_str(new_json).unwrap();
        let PhoneToDesktop::State(new_state) = parsed2 else {
            panic!("expected state");
        };
        assert_eq!(new_state.actual_fps_mode.as_deref(), Some("high_speed"));
        let val = serde_json::to_value(&new_state).unwrap();
        assert_eq!(val["actualFpsMode"], "high_speed");
        let rt: PhoneState = serde_json::from_value(val).unwrap();
        assert_eq!(rt, new_state);
    }

    #[test]
    fn phone_state_physical_camera_id_roundtrip_and_backward_compat() {
        let old_json = r#"{"t":"state","streaming":true,"camera":"back","resolution":"1280x720",
            "fps":60,"actualResolution":"1280x720","actualFps":60,"bitrate":6000000,
            "mirror":false,"rotation":0,"torch":false,"zoom":1.0,"battery":85,
            "charging":false,"thermal":"none"}"#;
        let parsed: PhoneToDesktop = serde_json::from_str(old_json).unwrap();
        let PhoneToDesktop::State(old_state) = parsed else {
            panic!("expected state");
        };
        assert_eq!(old_state.physical_camera_id, None);
        let old_val = serde_json::to_value(&old_state).unwrap();
        assert!(old_val.get("physicalCameraId").is_none());

        let new_json = r#"{"t":"state","streaming":true,"camera":"back","resolution":"1280x720",
            "fps":60,"actualResolution":"1280x720","actualFps":60,"bitrate":6000000,
            "mirror":false,"rotation":0,"torch":false,"zoom":1.0,"battery":85,
            "charging":false,"thermal":"none","physicalCameraId":"0"}"#;
        let parsed2: PhoneToDesktop = serde_json::from_str(new_json).unwrap();
        let PhoneToDesktop::State(new_state) = parsed2 else {
            panic!("expected state");
        };
        assert_eq!(new_state.physical_camera_id.as_deref(), Some("0"));
        let val = serde_json::to_value(&new_state).unwrap();
        assert_eq!(val["physicalCameraId"], "0");
        let rt: PhoneState = serde_json::from_value(val).unwrap();
        assert_eq!(rt, new_state);
    }
}
