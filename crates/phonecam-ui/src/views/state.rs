//! The view model: everything the window draws, in one snapshot.
//!
//! The shipped renderer kept this shape deliberately, and the reason still
//! holds. The loopback socket and the tray both push updates that must land in
//! one coherent snapshot, and video packets must **not** re-render the window —
//! they go straight to the preview surface. Keeping the packet path out of the
//! view model is what keeps preview latency low.

use phonecam_protocol::{
    AntiFlickerMode, CapabilitiesPayload, CoreState, LogLevel, PhoneStats, QualityMode, ScreenMode,
    StreamPhase,
};

// Re-exported so callers can name a log level without depending on the protocol
// crate directly.
use crate::theme::rules::{DeviceFacts, StatusSummary};
pub use phonecam_protocol::LogLevel as LogLevelExport;

/// A failure banner.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub id: u64,
    pub code: FailureCode,
    /// Placeholder values substituted into the copy.
    pub values: Vec<(String, String)>,
    /// Stable key so repeats of the same notice collapse instead of stacking.
    pub dedupe_key: String,
}

/// Every failure the desktop can name (§38 copy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureCode {
    CoreUnreachable,
    CoreReconnecting,
    NoDevice,
    Denied,
    TokenExpired,
    Busy,
    VersionMismatch,
    BadRequest,
    ApprovalPending,
    StreamEnded,
    Generic,
    UsbMissing,
    UsbUnauthorized,
    AdbOffline,
    VcamUnavailable,
    ResolutionDowngraded,
    QualityChanged,
    DecoderFailed,
    DecoderUnsupported,
    PairOk,
    PhoneAppMissing,
}

// Match both registrar outputs, including the elevated status check.
// Keep the full diagnostic in the logs instead of repeating it in the UI.
pub(super) fn vcam_visibility_pending(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("not enumerable") || lower.contains("not yet enumerable")
}

impl FailureCode {
    /// The banner's title. Sentence case, no em-dashes.
    pub fn title(self) -> &'static str {
        match self {
            Self::CoreUnreachable => "Service not reachable",
            Self::CoreReconnecting => "Reconnecting to your phone",
            Self::NoDevice => "No phone connected",
            Self::Denied => "That pairing was declined",
            Self::TokenExpired => "That code expired",
            Self::Busy => "Another phone is using this PC",
            Self::VersionMismatch => "This phone needs a newer CamWisp",
            Self::BadRequest => "The phone sent something unreadable",
            Self::ApprovalPending => "Waiting for your approval",
            Self::StreamEnded => "The stream stopped",
            Self::Generic => "Something went wrong",
            Self::UsbMissing => "Cable tools missing",
            Self::UsbUnauthorized => "Approve USB debugging on your phone",
            Self::AdbOffline => "ADB device is offline",
            Self::VcamUnavailable => "The virtual camera is not working",
            Self::ResolutionDowngraded => "Using a lower resolution",
            Self::QualityChanged => "Quality changed",
            Self::DecoderFailed => "No preview",
            Self::DecoderUnsupported => "This build cannot show the preview",
            Self::PairOk => "Phone paired",
            Self::PhoneAppMissing => "CamWisp app not installed",
        }
    }

    /// The supporting sentence. Says what happened, or what to do next.
    pub fn body(self, values: &[(String, String)]) -> String {
        let get = |key: &str| {
            values
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        match self {
            Self::CoreUnreachable => "CamWisp is retrying automatically.".into(),
            Self::CoreReconnecting => {
                "The last frame stays on the virtual camera while CamWisp retries.".into()
            }
            Self::NoDevice => {
                "Scan the pairing QR code with CamWisp on your phone, or plug in a USB cable.".into()
            }
            Self::Denied => "Approve the next request on this PC to connect.".into(),
            Self::TokenExpired => "Each pairing code works once and expires after 5 minutes. Show a new code to pair.".into(),
            Self::Busy => "Stop the stream on the other phone, then try again.".into(),
            Self::VersionMismatch => {
                "Update the CamWisp app on your phone to match this PC.".into()
            }
            Self::BadRequest => "Could not read the message from your phone. Make sure both apps are up to date and reconnect.".into(),
            Self::ApprovalPending => "Check the pairing prompt on this PC to allow or deny your phone.".into(),
            Self::StreamEnded => "The phone stopped sending. Click Start Streaming to try again.".into(),
            Self::Generic => get("message"),
            Self::UsbMissing => {
                "Android platform tools (adb.exe) are missing from this install. Reinstall CamWisp or download platform-tools.".into()
            }
            Self::UsbUnauthorized => {
                "USB cable detected. Unlock your phone and tap Allow on the USB debugging prompt.".into()
            }
            Self::AdbOffline => {
                "Your phone went offline in ADB. Replug the USB cable, or disconnect stale wireless ADB devices.".into()
            }
            Self::VcamUnavailable => {
                let msg = get("message");
                if vcam_visibility_pending(&msg) {
                    "CamWisp Camera hasn't appeared in the Windows camera list yet. Reopen your video app and check its camera menu.".into()
                } else if msg.is_empty() {
                    "Virtual camera could not start. Click Re-register camera or restart CamWisp as administrator.".into()
                } else if msg.to_ascii_lowercase().contains("access is denied") {
                    format!(
                        "Windows denied write access to the shared camera buffer. Click Re-register camera or restart CamWisp as administrator. ({msg})"
                    )
                } else {
                    msg
                }
            }
            Self::ResolutionDowngraded => format!(
                "{} is not available on this phone. Using {} instead.",
                get("requested"),
                get("actual")
            ),
            Self::QualityChanged => format!("Now streaming at {}.", get("rung")),
            Self::DecoderFailed => {
                "Video decoding hit an error. Both this preview and the Virtual Camera share a single decode stream; waiting for the next keyframe.".into()
            }
            Self::DecoderUnsupported => {
                "Video decoding is unavailable in this build, so preview and Virtual Camera output cannot start.".into()
            }
            Self::PairOk => format!("{} is connected.", get("name")),
            Self::PhoneAppMissing => {
                let msg = get("message");
                if msg.is_empty() {
                    "The CamWisp app is not installed on this Android phone. Install CamWisp on your phone, then reconnect.".into()
                } else {
                    msg
                }
            }
        }
    }

    /// The one action the banner offers, if any.
    pub fn action(self) -> Option<NoticeAction> {
        Some(match self {
            Self::CoreUnreachable => NoticeAction::RefreshState,
            Self::CoreReconnecting => NoticeAction::StopStream,
            Self::Denied | Self::TokenExpired | Self::NoDevice => NoticeAction::ArmPairing,
            Self::StreamEnded => NoticeAction::StartStream,
            Self::UsbMissing | Self::UsbUnauthorized => NoticeAction::ConnectUsb,
            Self::AdbOffline => NoticeAction::ReconnectAdb,
            Self::PhoneAppMissing => NoticeAction::InstallPhoneApp,
            Self::VersionMismatch | Self::BadRequest | Self::Busy => NoticeAction::RefreshState,
            Self::VcamUnavailable => NoticeAction::RestartVcam,
            // The prompt itself is the affordance.
            Self::ApprovalPending => NoticeAction::Dismiss,
            Self::ResolutionDowngraded | Self::QualityChanged => NoticeAction::Dismiss,
            Self::Generic | Self::DecoderFailed | Self::DecoderUnsupported | Self::PairOk => {
                return None
            }
        })
    }

    /// Whether the banner's action is the primary control for its state.
    ///
    /// Only two states may carry a primary button, so the app never offers the
    /// same job three times in two visual languages.
    pub fn action_is_primary(self) -> bool {
        matches!(
            self,
            Self::StreamEnded | Self::NoDevice | Self::PhoneAppMissing
        )
    }

    pub fn tone(self) -> crate::theme::Tone {
        use crate::theme::Tone;
        match self {
            Self::PhoneAppMissing
            | Self::CoreUnreachable
            | Self::Denied
            | Self::VersionMismatch
            | Self::BadRequest
            | Self::Busy
            | Self::VcamUnavailable
            | Self::UsbMissing => Tone::Danger,
            Self::CoreReconnecting
            | Self::TokenExpired
            | Self::UsbUnauthorized
            | Self::AdbOffline
            | Self::ResolutionDowngraded
            | Self::DecoderFailed
            | Self::DecoderUnsupported => Tone::Warn,
            Self::NoDevice | Self::StreamEnded | Self::Generic | Self::ApprovalPending => {
                Tone::Neutral
            }
            Self::QualityChanged | Self::PairOk => Tone::Accent,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeAction {
    RefreshState,
    StopStream,
    ArmPairing,
    StartStream,
    ConnectUsb,
    ReconnectAdb,
    RestartVcam,
    Dismiss,
    InstallPhoneApp,
}

/// One line in the diagnostics log.
#[derive(Debug, Clone, PartialEq)]
pub struct LogLine {
    pub ts_ms: i64,
    pub level: LogLevel,
    pub source: LogSource,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
    Core,
    App,
    Renderer,
    Media,
    Phone,
}

impl LogSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Core => "Service",
            Self::App => "CamWisp",
            Self::Renderer => "App",
            Self::Media => "media",
            Self::Phone => "phone",
        }
    }
}

/// What one click on the Forget button should do, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetClick {
    /// First click: change the button into a confirmation, execute nothing.
    Arm,
    /// Second click: execute the forget, and disarm.
    Execute,
}

/// Two-step confirmation for forgetting a paired phone.
///
/// Forgetting deletes the phone's credentials from this PC in one
/// irreversible step, so the first click only arms the button ("Confirm
/// forget?") and a second click executes. The state lives in the view
/// (`AppView`), not in an `AppState` snapshot: snapshots are rebuilt by the
/// host on every core tick, and an arm that a tick silently cleared would
/// make the second click unreachable. Execution disarms immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForgetConfirm {
    armed: bool,
}

impl ForgetConfirm {
    pub fn new() -> Self {
        Self { armed: false }
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    pub fn disarm(&mut self) {
        self.armed = false;
    }

    /// Registers one click. The first arms and returns
    /// [`ForgetClick::Arm`]; the next executes, disarms, and returns
    /// [`ForgetClick::Execute`].
    pub fn click(&mut self) -> ForgetClick {
        if self.armed {
            self.armed = false;
            ForgetClick::Execute
        } else {
            self.armed = true;
            ForgetClick::Arm
        }
    }

    pub fn button_label(&self, name: &str) -> String {
        forget_button_label(self.armed, name)
    }
}

/// The Forget button's label for a given arm state, shared by the state
/// machine above and by panel rendering, which only sees the armed flag.
pub fn forget_button_label(armed: bool, name: &str) -> String {
    if armed {
        "Confirm forget?".to_string()
    } else {
        format!("Forget {name}")
    }
}

/// A phone asking to be let in.
#[derive(Debug, Clone, PartialEq)]
pub struct PairingPrompt {
    pub device_id: String,
    pub name: String,
    pub model: String,
    pub raised_at_ms: i64,
}

/// Persisted desktop settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub accent_hue: u16,
    pub interface_font: String,
    /// On by default: the camera is the product. A false default made a fresh
    /// install hide the camera from OBS and Meet.
    pub vcam_enabled: bool,
    pub output_mirror: bool,
    pub output_rotation: u32,
    pub output_width: u32,
    pub output_height: u32,
    /// Whether the published size follows the stream.
    ///
    /// On by default: matching the stream makes the frame path a straight copy,
    /// while upscaling costs time and adds no detail.
    pub output_follows_stream: bool,
    pub camera: String,
    /// 720p30 rather than "auto": auto resolves to the largest advertised size,
    /// which measured at 31% app CPU and 130% camera-HAL CPU on a Redmi Note 11.
    pub resolution: String,
    pub fps: u32,
    pub bitrate: u64,
    pub quality_mode: QualityMode,
    pub screen_mode: ScreenMode,
    pub anti_flicker: AntiFlickerMode,
    pub log_level: LogLevel,
    pub always_on_top: bool,
    pub window_x: Option<f32>,
    pub window_y: Option<f32>,
    pub window_width: f32,
    pub window_height: f32,
    pub window_maximized: bool,
    /// Whether the window renders the live preview.
    pub preview_enabled: bool,
    /// Whether a phone has been paired here before, **not** whether one is here
    /// now. It decides whether the empty state says "pair one" or "wake yours".
    pub last_device_id: Option<String>,
    pub exposure: i32,
    pub white_balance_kelvin: Option<u32>,
    pub focus_distance: Option<f32>,
    pub lut_preset: phonecam_media::LutPreset,
    /// 3D LUT blend strength (`0.0..=1.0`, default `1.0`).
    pub lut_strength: f32,
    /// Display name of the loaded custom `.cube` 3D LUT, if any.
    pub custom_lut_name: Option<String>,
    /// Subtle optical corner vignette filter (`false` by default).
    pub vignette_enabled: bool,
    pub portrait_blur: bool,
    pub portrait_blur_intensity: f32,
    pub background_mode: phonecam_media::BackgroundMode,
    pub seg_failure_policy: phonecam_media::SegFailurePolicy,
    pub background_image_name: Option<String>,
    pub person_focus: bool,
    pub face_exposure: bool,
    pub auto_framing: bool,
    pub group_framing: bool,
    pub hand_gestures: bool,
    pub gesture_mode: phonecam_media::GestureMode,
    /// Lightweight 2D landmark AR overlay (`Off` by default).
    pub ar_opacity: u8,
    pub ar_overlay_mode: phonecam_media::ArOverlayMode,
    /// Low-end AI compute policy: Pure-Rust (0% GPU), ONNX CPU (0% GPU), or DirectML GPU.
    pub vision_compute_mode: phonecam_media::VisionComputeMode,
    /// Max background vision inference rate (`15` for low-end / Eco, `30` for smooth).
    pub vision_max_fps: u32,
    /// Light-GPU preview mode: caps GPUI preview upload to <=960px @ 30 FPS while keeping VCam native.
    pub preview_eco_mode: bool,
    /// Show rule-of-thirds lines over the preview. Off by default so the
    /// first-run picture is exactly the published frame.
    pub show_thirds_grid: bool,
    /// Show the zebra/clipping indicator over the preview. Off by default;
    /// the indicator reads `zebra_report`, filled by the runtime.
    pub show_zebra_clipping: bool,
    /// Last selected local framing preset (crop/zoom starting point only;
    /// the user can adjust framing manually afterwards). Persisted as
    /// `preferred_framing_preset` in the settings file.
    pub preferred_framing_preset: phonecam_media::effects::FramingPreset,
    pub auto_update_check: bool,
    pub auto_connect_usb: bool,
    pub minimize_to_tray: bool,
    pub stream_audio: bool,
    pub audio_output_device: Option<String>,
    pub auto_start_stream: bool,
    pub auto_rotate: bool,
    /// Show the Windows debug console (`CMD`) window; logs always write to `desktop.log`.
    pub show_debug_console: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            accent_hue: 174,
            interface_font: "Inter".into(),
            vcam_enabled: true,
            output_mirror: false,
            output_rotation: 0,
            output_width: 1920,
            output_height: 1080,
            output_follows_stream: true,
            camera: "back".into(),
            resolution: "1280x720".into(),
            fps: 30,
            bitrate: 4_000_000,
            quality_mode: QualityMode::Auto,
            screen_mode: ScreenMode::KeepOn,
            anti_flicker: AntiFlickerMode::Auto,
            log_level: LogLevel::Info,
            always_on_top: false,
            window_x: None,
            window_y: None,
            window_width: 1280.0,
            window_height: 720.0,
            window_maximized: false,
            preview_enabled: true,
            last_device_id: None,
            exposure: 0,
            white_balance_kelvin: None,
            focus_distance: None,
            lut_preset: phonecam_media::LutPreset::None,
            lut_strength: 1.0,
            custom_lut_name: None,
            vignette_enabled: false,
            portrait_blur: false,
            portrait_blur_intensity: 0.70,
            background_mode: phonecam_media::BackgroundMode::Blur,
            seg_failure_policy: phonecam_media::SegFailurePolicy::PrivacySafe,
            background_image_name: None,
            person_focus: false,
            face_exposure: false,
            auto_framing: false,
            group_framing: false,
            hand_gestures: false,
            gesture_mode: phonecam_media::GestureMode::StudioTen,
            ar_opacity: 100,
            ar_overlay_mode: phonecam_media::ArOverlayMode::Off,
            vision_compute_mode: phonecam_media::VisionComputeMode::CpuOnly,
            vision_max_fps: 30,
            preview_eco_mode: false,
            show_thirds_grid: false,
            show_zebra_clipping: false,
            preferred_framing_preset: phonecam_media::effects::FramingPreset::DeskSetup,
            auto_connect_usb: false,
            auto_update_check: false,
            minimize_to_tray: true,
            stream_audio: false,
            audio_output_device: None,
            auto_start_stream: true,
            auto_rotate: false,
            show_debug_console: false,
        }
    }
}

/// Host virtual camera backend metadata surfaced in the UI (`Output` / `System`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VcamState {
    /// Active virtual camera backend label, e.g. `"Media Foundation (Windows 11)"`,
    /// `"DirectShow (Windows 10)"`, or `"v4l2loopback (Linux)"`.
    pub backend: Option<String>,
}

/// The loopback connection's own state, separate from the core's.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreStatus {
    pub connected: bool,
    pub last_error: Option<String>,
    pub reconnect_attempt: u32,
    pub bytes_in: u64,
    pub connects: u32,
}

impl Default for CoreStatus {
    fn default() -> Self {
        Self {
            connected: false,
            last_error: None,
            reconnect_attempt: 0,
            bytes_in: 0,
            connects: 0,
        }
    }
}

/// Metadata for a newer CamWisp release published on GitHub Releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub url: String,
    pub changelog: String,
    pub published_at: Option<String>,
}

/// State of the user-initiated GitHub Releases update check.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current: String,
    },
    Available(ReleaseInfo),
    Failed(String),
}

/// A detected USB tethering (RNDIS/NCM) adapter on this PC: the zero-ADB
/// signal (F-3). This is the PC-side endpoint of the tethering subnet, not a
/// phone identity, and it never replaces `core.usb.available` (a phone is on
/// the cable, from track-devices) or `core.usb.adb_available` (platform tools
/// were located); it is only an additional hint that the phone may dial this
/// PC directly over TCP, with no ADB involved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbTetheringEndpoint {
    /// Windows adapter description, e.g. "Remote NDIS based Internet Sharing Device".
    pub interface_name: String,
    /// This PC's IPv4 address on the tethering subnet.
    pub ip: String,
    /// Whether a short TCP probe to `ip:<service port>` succeeded.
    pub reachable: bool,
}

/// Everything the window draws.
#[derive(Debug, Clone)]
pub struct AppState {
    pub preview_without_output: bool,
    pub core: Option<CoreState>,
    pub status: CoreStatus,
    pub settings: Settings,
    pub capabilities: Option<CapabilitiesPayload>,
    pub notices: Vec<Notice>,
    pub logs: Vec<LogLine>,
    pub log_filter_level: Option<phonecam_protocol::LogLevel>,
    pub log_filter_source: Option<LogSource>,
    pub pairing_prompt: Option<PairingPrompt>,
    pub toast: Option<String>,
    pub toast_expires_at_ms: Option<i64>,
    /// The size of the picture this window is showing, if any.
    pub frame_size: Option<(u32, u32)>,
    pub phone_stats: Option<PhoneStats>,
    /// A camera the user asked for but the phone has not confirmed yet.
    ///
    /// Kept so the control shows the user's own choice while the switch is in
    /// flight: the phone keeps reporting the old camera until the new one is up,
    /// and reading that back made a working switch look ignored.
    pub pending_camera_id: Option<String>,
    /// The primary local Wi-Fi / LAN IP address for phone connection.
    pub local_ip: Option<String>,
    /// Live microphone volume level normalized between 0.0 and 1.0.
    pub audio_level: f32,
    /// Latest smoothed A/V sync offset in milliseconds (positive = audio
    /// behind video), measured by the runtime's desktop-arrival estimator.
    /// `None` until both streams have been observed.
    pub audio_sync_offset_ms: Option<i32>,
    /// Enumerated Windows audio playback devices (virtual audio cables prioritized first).
    pub available_audio_devices: Vec<String>,
    /// Currently detected hand gesture, if any.
    pub active_gesture: Option<phonecam_media::HandGesture>,
    /// Live hold progress (`0.0..=1.0`) while a candidate gesture is held before confirmation.
    pub gesture_hold_progress: f32,
    /// Human-readable label of the gesture candidate currently being held (e.g. `"Peace / V-Sign"`).
    pub gesture_candidate: Option<String>,
    /// Last triggered gesture action description for toast/chip feedback.
    pub gesture_action: Option<String>,
    /// Whether auto-framing tracking is currently locked via Open Palm gesture.
    pub tracking_locked: bool,
    /// Personal gesture calibration counts `[OpenPalm, PeaceV, ShakaCall]`.
    pub calibration_samples: u8,
    pub prototype_counts: [u16; 3],
    pub keypoint_gestures: Option<bool>,
    /// Currently calibrating gesture pose (`None` when idle).
    pub calibrating_gesture: Option<phonecam_media::HandGesture>,
    /// Serial of the specific ADB device currently holding the `adb reverse` tunnel, if any.
    pub active_forwarding_serial: Option<String>,
    /// Status of user-initiated software update check.
    pub installing_update: bool,
    pub update_status: UpdateStatus,
    /// Running desktop app SemVer string.
    pub current_version: String,
    /// Host virtual camera backend metadata (e.g. Media Foundation vs DirectShow).
    pub vcam: VcamState,
    /// Active local CV/ML backend status shown in Labs (e.g. `"Local AI (ONNX DirectML)"`,
    /// `"Local AI (ONNX)"`, or `"Fast CPU Fallback"`).
    pub ml_status: Option<String>,
    /// Portrait Bokeh status text for the Labs badge. Filled by the runtime
    /// from `VisionSnapshot.portrait_bokeh_status` in phonecam-media; `None`
    /// (the default) hides the badge entirely.
    pub portrait_bokeh_status: Option<String>,
    pub background_output: Option<&'static str>,
    /// Latest zebra/clipping report for the preview indicator. Filled by the
    /// runtime from `phonecam_media::effects::analyze_zebra` on the decoded
    /// BGRA frame; `None` (the default) hides the indicator.
    pub zebra_report: Option<phonecam_media::effects::ZebraReport>,
    /// Plain-language result of the latest one-click virtual camera
    /// diagnostic run (F-6), or `None` before the first run.
    pub vcam_diagnostic_status: Option<String>,
    /// Technical detail line (seq/state/dimensions/readers) of the latest
    /// diagnostic run, shown as a small row under the status text.
    pub vcam_diagnostic_detail: Option<String>,
    /// Wall-clock time (ms since epoch) of the latest diagnostic run.
    pub vcam_diagnostic_at_ms: Option<i64>,
    /// Detected USB tethering endpoint (F-3 zero-ADB signal), or `None` when
    /// no RNDIS/NCM adapter is up. Published by the runtime's existing USB
    /// poll; independent of `core.usb.available` / `core.usb.adb_available`.
    pub usb_tethering: Option<UsbTetheringEndpoint>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            preview_without_output: false,
            core: None,
            status: CoreStatus::default(),
            settings: Settings::default(),
            capabilities: None,
            notices: Vec::new(),
            logs: Vec::new(),
            log_filter_level: None,
            log_filter_source: None,
            pairing_prompt: None,
            toast: None,
            toast_expires_at_ms: None,
            frame_size: None,
            phone_stats: None,
            pending_camera_id: None,
            local_ip: None,
            audio_level: 0.0,
            audio_sync_offset_ms: None,
            available_audio_devices: Vec::new(),
            active_gesture: None,
            gesture_hold_progress: 0.0,
            gesture_candidate: None,
            gesture_action: None,
            tracking_locked: false,
            prototype_counts: [0, 0, 0],
            keypoint_gestures: None,
            calibrating_gesture: None,
            calibration_samples: 0,
            active_forwarding_serial: None,
            installing_update: false,
            update_status: UpdateStatus::Idle,
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            vcam: VcamState::default(),
            ml_status: None,
            portrait_bokeh_status: None,
            background_output: None,
            zebra_report: None,
            vcam_diagnostic_status: None,
            vcam_diagnostic_detail: None,
            vcam_diagnostic_at_ms: None,
            usb_tethering: None,
        }
    }
}

impl AppState {
    pub fn phase(&self) -> &str {
        match &self.core {
            Some(core) => core.phase.as_str(),
            None => "idle",
        }
    }

    /// The phase to *display*, which is not the core's phase when the socket is
    /// down: a core we cannot reach has no phase worth showing.
    pub fn display_phase(&self) -> String {
        if !self.status.connected {
            return "connecting".into();
        }
        self.phase().to_string()
    }

    pub fn has_device(&self) -> bool {
        self.core
            .as_ref()
            .map(|c| c.device.is_some())
            .unwrap_or(false)
    }

    pub fn device_name(&self) -> Option<String> {
        self.core
            .as_ref()
            .and_then(|c| c.device.as_ref().map(|d| d.name.clone()))
    }

    pub fn is_streaming(&self) -> bool {
        self.phase() == "streaming"
    }

    pub fn status_summary(&self) -> StatusSummary {
        if self.preview_without_output
            && self.status.connected
            && self.has_device()
            && matches!(self.phase(), "connecting" | "connected")
            && self.core.as_ref().is_some_and(|c| c.error.is_none())
        {
            let enabled = self.settings.vcam_enabled;
            return StatusSummary {
                headline: if enabled {
                    "Camera output unavailable"
                } else {
                    "Preview only"
                }
                .into(),
                detail: Some(
                    if enabled {
                        "Check virtual camera setup and retry."
                    } else {
                        "Enable virtual camera for calls."
                    }
                    .into(),
                ),
                tone: crate::theme::rules::StatusTone::Warn,
                attention: enabled,
            };
        }
        crate::theme::rules::summarise_status(
            &crate::theme::rules::StatusInput {
                connected: self.status.connected,
                phase: self.display_phase(),
                has_device: self.has_device(),
                has_remembered_phone: self.settings.last_device_id.is_some(),
                error: self
                    .core
                    .as_ref()
                    .and_then(|c| c.error.as_ref())
                    .map(|e| {
                        let lower = e.message.to_lowercase();
                        let clean = if lower.contains("no service started")
                            || lower.contains("component class") && lower.contains("not found")
                            || (lower.contains("camwisp app") || lower.contains("phonecam app")) && lower.contains("not found")
                            || lower.contains("service") && lower.contains("not found")
                        {
                            "Could not start CamWisp on the phone. Please open the CamWisp app on your phone and try again.".to_string()
                        } else if lower.contains("couldn't start video encoding") || lower.contains("encoder_failed") {
                            "The phone could not start video encoding. Try switching camera or lowering the resolution.".to_string()
                        } else {
                            e.message.clone()
                        };
                        (e.code.clone(), clean)
                    }),
                device_name: self.device_name(),
                resolution: self
                    .core
                    .as_ref()
                    .and_then(|c| c.phone.as_ref())
                    .map(|p| p.actual_resolution.clone())
                    .filter(|s| !s.is_empty()),
            },
        )
    }

    pub fn device_facts(&self) -> DeviceFacts {
        let device = self.core.as_ref().and_then(|c| c.device.as_ref());
        crate::theme::rules::reported_device_facts(
            device.map(|d| d.model.as_str()),
            device.map(|d| d.android_version),
        )
    }

    pub fn vcam_state(&self) -> Option<&str> {
        self.core
            .as_ref()
            .and_then(|c| c.vcam.as_ref())
            .map(|v| v.state.as_str())
    }

    pub fn vcam_registered(&self) -> bool {
        self.core
            .as_ref()
            .and_then(|c| c.vcam.as_ref())
            .map(|v| v.registered)
            .unwrap_or(false)
    }

    pub fn vcam_consumers(&self) -> u32 {
        self.core
            .as_ref()
            .and_then(|c| c.vcam.as_ref())
            .map(|v| v.consumers)
            .unwrap_or(0)
    }

    pub fn vcam_backend(&self) -> Option<&str> {
        self.vcam
            .backend
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Adds a notice, replacing one with the same key in place.
    ///
    /// Replacing rather than stacking is what stops a repeated failure from
    /// filling the window with identical banners.
    pub fn add_notice(&mut self, code: FailureCode, values: Vec<(String, String)>, key: String) {
        if let Some(existing) = self.notices.iter_mut().find(|n| n.dedupe_key == key) {
            existing.code = code;
            existing.values = values;
            return;
        }
        let id = self.notices.iter().map(|n| n.id).max().unwrap_or(0) + 1;
        self.notices.push(Notice {
            id,
            code,
            values,
            dedupe_key: key,
        });
    }

    pub fn dismiss_notice(&mut self, key: &str) {
        self.notices.retain(|n| n.dedupe_key != key);
    }

    pub fn dismiss_notice_by_id(&mut self, id: u64) {
        self.notices.retain(|n| n.id != id);
    }

    pub fn has_notice(&self, code: FailureCode) -> bool {
        self.notices.iter().any(|n| n.code == code)
    }

    /// Applies the sweep: notices whose fact is over are removed, including
    /// `PairOk` whenever the phone is absent, idle, or reconnecting.
    pub fn reconcile_notices(&mut self) {
        let keys: Vec<String> = self.notices.iter().map(|n| n.dedupe_key.clone()).collect();
        let has_error = self
            .core
            .as_ref()
            .map(|c| c.error.is_some())
            .unwrap_or(false);
        let phase = self.phase().to_string();
        let has_device = self.has_device();
        for key in
            crate::theme::rules::stale_notice_keys_for_state(&keys, &phase, has_error, has_device)
        {
            self.dismiss_notice(&key);
        }
        if crate::theme::rules::is_pair_ok_stale(&phase, has_device) {
            self.notices.retain(|n| n.code != FailureCode::PairOk);
        }
    }

    pub fn push_log(&mut self, level: LogLevel, source: LogSource, message: impl Into<String>) {
        const MAX_LOGS: usize = 500;
        self.logs.push(LogLine {
            ts_ms: now_ms(),
            level,
            source,
            message: message.into(),
        });
        if self.logs.len() > MAX_LOGS {
            let excess = self.logs.len() - MAX_LOGS;
            self.logs.drain(..excess);
        }
    }

    /// Shows a transient toast message that expires after `ttl_ms` milliseconds.
    pub fn set_toast(&mut self, msg: impl Into<String>, ttl_ms: i64) {
        self.toast = Some(msg.into());
        self.toast_expires_at_ms = Some(now_ms().saturating_add(ttl_ms.max(0)));
    }

    /// Clears the active toast if `now_ms` has reached its expiration timestamp.
    pub fn expire_toast_if_due(&mut self, now_ms: i64) -> bool {
        if let Some(expires_at) = self.toast_expires_at_ms {
            if now_ms >= expires_at {
                self.toast = None;
                self.toast_expires_at_ms = None;
                return true;
            }
        }
        false
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The label for a stream phase, used by the tray and the throughput grid.
pub fn stream_phase_label(phase: StreamPhase) -> &'static str {
    match phase {
        StreamPhase::Idle => "Idle",
        StreamPhase::Connecting => "Connecting",
        StreamPhase::Connected => "Connected",
        StreamPhase::Streaming => "Streaming",
        StreamPhase::Reconnecting => "Reconnecting",
        StreamPhase::Error => "Error",
    }
}

/// The thermal chip's wording. `None` and `Light` are not worth a chip.
pub fn thermal_label(thermal: phonecam_protocol::ThermalState) -> Option<(&'static str, bool)> {
    use phonecam_protocol::ThermalState as T;
    Some(match thermal {
        T::None => return None,
        T::Light => return None,
        T::Moderate => ("Warm", false),
        T::Severe => ("Hot", false),
        T::Critical => ("Very hot", true),
        T::Emergency => ("Overheating", true),
        T::Shutdown => ("Too hot, stopped", true),
    })
}

/// `M:SS`, for the pairing countdown.
pub fn format_duration(ms: i64) -> String {
    let total_seconds = (ms.max(0) as f64 / 1000.0).ceil() as i64;
    format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
}

/// Bytes as a human-readable size, 1-2 decimal places.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// `HH:MM:SS.mmm` for a log line.
pub fn format_log_time(ts_ms: i64) -> String {
    let total_seconds = ts_ms.div_euclid(1000);
    let millis = ts_ms.rem_euclid(1000);
    let seconds = total_seconds.rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60,
        millis
    )
}

/// A resolution's label, e.g. `1920x1080` → `1080p`, `3840x2160` → `4K`.
pub fn resolution_label_of(value: &str) -> String {
    let lbl = phonecam_protocol::resolution_label(value);
    if lbl == "2160p" {
        "4K".to_string()
    } else {
        lbl
    }
}

/// Formats phone battery percentage and charging state when reported (`>= 0`).
pub fn format_battery(battery: i32, charging: bool) -> Option<String> {
    if battery < 0 {
        return None;
    }
    Some(if charging {
        format!("{battery}% (charging)")
    } else {
        format!("{battery}%")
    })
}

/// Picks a sensible default bitrate for a resolution and frame rate.
pub fn bitrate_for(resolution: &str, fps: u32, current: u64) -> u64 {
    if resolution == "auto" {
        return current;
    }
    let Some((w, h)) = phonecam_protocol::parse_resolution(resolution) else {
        return current;
    };
    let short = w.min(h);
    let high_fps = fps >= 50;
    if short >= 2000 {
        if high_fps {
            24_000_000
        } else {
            20_000_000
        }
    } else if short >= 1400 {
        if high_fps {
            16_000_000
        } else {
            12_000_000
        }
    } else if short >= 1000 {
        if high_fps {
            12_000_000
        } else {
            8_000_000
        }
    } else if short >= 700 {
        if high_fps {
            6_000_000
        } else {
            4_000_000
        }
    } else if high_fps {
        2_500_000
    } else {
        1_500_000
    }
}

/// Returns `true` when an ADB serial identifies a Wireless Debugging (`ip:port` or mDNS TLS)
/// endpoint rather than a physical USB cable connection.
pub fn is_wireless_adb_serial(serial: &str) -> bool {
    let trimmed = serial.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("._adb-tls-connect._tcp")
        || trimmed.contains("._adb-tls-pairing._tcp")
        || trimmed.contains("._adb._tcp")
    {
        return true;
    }
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        return !host.is_empty()
            && !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|p| p > 0);
    }
    false
}

/// Human-readable label for a phone camera facing direction.
pub fn camera_facing_label(facing: phonecam_protocol::CameraFacing) -> &'static str {
    match facing {
        phonecam_protocol::CameraFacing::Back => "Back camera",
        phonecam_protocol::CameraFacing::Front => "Front camera",
        phonecam_protocol::CameraFacing::External => "External camera",
        phonecam_protocol::CameraFacing::Unknown => "Camera",
    }
}

/// Human-readable label for a phone screen mode.
pub fn screen_mode_label(mode: ScreenMode) -> &'static str {
    match mode {
        ScreenMode::KeepOn => "Keep on",
        ScreenMode::Dim => "Dim",
        ScreenMode::Black => "Off",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::effects::Tab;

    #[test]
    fn an_empty_state_says_it_has_no_phone() {
        let state = AppState::default();
        assert!(!state.has_device());
        assert_eq!(
            state.display_phase(),
            "connecting",
            "an unreachable service is not idle"
        );
    }

    #[test]
    fn a_repeated_notice_replaces_in_place() {
        let mut state = AppState::default();
        state.add_notice(FailureCode::Generic, vec![], "core-error:x".into());
        state.add_notice(FailureCode::Generic, vec![], "core-error:x".into());
        assert_eq!(state.notices.len(), 1, "repeats must not stack");
    }

    #[test]
    fn distinct_notices_coexist() {
        let mut state = AppState::default();
        state.add_notice(FailureCode::NoDevice, vec![], "no-device".into());
        state.add_notice(FailureCode::UsbMissing, vec![], "usb".into());
        assert_eq!(state.notices.len(), 2);
        assert!(state.has_notice(FailureCode::NoDevice));
        state.dismiss_notice("no-device");
        assert!(!state.has_notice(FailureCode::NoDevice));
    }

    #[test]
    fn the_log_is_capped_and_keeps_the_tail() {
        let mut state = AppState::default();
        for i in 0..600 {
            state.push_log(LogLevel::Info, LogSource::Core, format!("line {i}"));
        }
        assert_eq!(state.logs.len(), 500);
        assert_eq!(state.logs.last().unwrap().message, "line 599");
        assert_eq!(state.logs.first().unwrap().message, "line 100");
    }

    #[test]
    fn durations_format_as_minutes_and_seconds() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(59_000), "0:59");
        assert_eq!(format_duration(60_000), "1:00");
        assert_eq!(format_duration(300_000), "5:00");
        // Rounds up, so the last partial second is shown rather than hidden.
        assert_eq!(format_duration(1_500), "0:02");
        assert_eq!(format_duration(-5), "0:00");
    }

    #[test]
    fn bytes_use_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
    }

    #[test]
    fn log_times_are_zero_padded_with_millis() {
        assert_eq!(format_log_time(0), "00:00:00.000");
        assert_eq!(format_log_time(3_661_007), "01:01:01.007");
    }

    #[test]
    fn thermal_chips_are_rationed() {
        use phonecam_protocol::ThermalState as T;
        assert_eq!(thermal_label(T::None), None);
        assert_eq!(thermal_label(T::Light), None);
        assert_eq!(thermal_label(T::Moderate), Some(("Warm", false)));
        assert_eq!(thermal_label(T::Critical), Some(("Very hot", true)));
    }

    #[test]
    fn tabs_are_in_job_order_and_cover_ctrl_1_to_4() {
        let indices: Vec<usize> = Tab::ALL.iter().map(|t| t.index()).collect();
        assert_eq!(indices, vec![0, 1, 2, 3]);
        assert_eq!(Tab::Setup.label(), "Setup");
        assert_eq!(Tab::Capture.label(), "Camera");
        assert_eq!(Tab::Publish.label(), "Output");
        assert_eq!(Tab::Diagnostics.label(), "System");
    }

    #[test]
    fn app_state_defaults_update_status_and_current_version() {
        let state = AppState::default();
        assert_eq!(state.update_status, UpdateStatus::Idle);
        assert_eq!(state.current_version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn app_state_defaults_to_no_vcam_diagnostic_result() {
        let state = AppState::default();
        assert!(state.vcam_diagnostic_status.is_none());
        assert!(state.vcam_diagnostic_detail.is_none());
        assert!(state.vcam_diagnostic_at_ms.is_none());
    }

    #[test]
    fn reconcile_notices_dismisses_pair_ok_when_reconnecting_idle_or_no_device() {
        let mut state = AppState::default();
        state.add_notice(
            FailureCode::PairOk,
            vec![("name".into(), "Pixel".into())],
            "pair-ok".into(),
        );
        // No device & idle -> PairOk dismissed.
        state.reconcile_notices();
        assert!(!state.has_notice(FailureCode::PairOk));

        // Connected with device -> PairOk stays.
        state.core = Some(CoreState {
            phase: StreamPhase::Connected,
            device: Some(phonecam_protocol::DeviceIdentity {
                device_id: "d1".into(),
                name: "Pixel".into(),
                model: "Pixel".into(),
                android_version: 34,
            }),
            ..Default::default()
        });
        state.add_notice(
            FailureCode::PairOk,
            vec![("name".into(), "Pixel".into())],
            "pair-ok".into(),
        );
        state.reconcile_notices();
        assert!(state.has_notice(FailureCode::PairOk));

        // Phase transitions to reconnecting -> PairOk dismissed immediately.
        if let Some(core) = state.core.as_mut() {
            core.phase = StreamPhase::Reconnecting;
        }
        state.reconcile_notices();
        assert!(!state.has_notice(FailureCode::PairOk));
    }

    #[test]
    fn every_failure_code_has_a_title_and_body_without_dashes() {
        for code in [
            FailureCode::CoreUnreachable,
            FailureCode::CoreReconnecting,
            FailureCode::NoDevice,
            FailureCode::Denied,
            FailureCode::TokenExpired,
            FailureCode::Busy,
            FailureCode::VersionMismatch,
            FailureCode::BadRequest,
            FailureCode::ApprovalPending,
            FailureCode::StreamEnded,
            FailureCode::Generic,
            FailureCode::UsbMissing,
            FailureCode::UsbUnauthorized,
            FailureCode::AdbOffline,
            FailureCode::VcamUnavailable,
            FailureCode::ResolutionDowngraded,
            FailureCode::QualityChanged,
            FailureCode::DecoderFailed,
            FailureCode::DecoderUnsupported,
            FailureCode::PairOk,
            FailureCode::PhoneAppMissing,
        ] {
            let values = vec![
                ("message".to_string(), "x".to_string()),
                ("requested".to_string(), "1080p".to_string()),
                ("actual".to_string(), "720p".to_string()),
                ("rung".to_string(), "720p".to_string()),
                ("name".to_string(), "Redmi".to_string()),
            ];
            let title = code.title();
            let body = code.body(&values);
            assert!(!title.is_empty());
            assert!(!body.is_empty(), "{} has no body", title);
            for text in [title, body.as_str()] {
                assert!(!text.contains('\u{2014}'), "em-dash in {text:?}");
                assert!(!text.contains('\u{2013}'), "en-dash in {text:?}");
                assert!(!text.contains("undefined"), "undefined in {text:?}");
                assert!(!text.contains("NaN"), "NaN in {text:?}");
            }
        }
    }

    #[test]
    fn a_resolution_downgrade_names_both_sides() {
        let body = FailureCode::ResolutionDowngraded.body(&[
            ("requested".into(), "1080p".into()),
            ("actual".into(), "720p".into()),
        ]);
        assert!(body.contains("1080p"));
        assert!(body.contains("720p"));
    }

    #[test]
    fn toast_expires_when_due() {
        let mut state = AppState::default();
        assert!(state.toast_expires_at_ms.is_none());
        assert!(state.log_filter_level.is_none());
        assert!(state.log_filter_source.is_none());

        state.set_toast("Copied", 3_000);
        assert_eq!(state.toast.as_deref(), Some("Copied"));
        let expires_at = state.toast_expires_at_ms.unwrap();

        assert!(!state.expire_toast_if_due(expires_at - 1));
        assert!(state.toast.is_some());

        assert!(state.expire_toast_if_due(expires_at));
        assert!(state.toast.is_none());
        assert!(state.toast_expires_at_ms.is_none());
    }

    #[test]
    fn log_sources_have_expected_labels() {
        assert_eq!(LogSource::Media.label(), "media");
        assert_eq!(LogSource::Phone.label(), "phone");
    }

    #[test]
    fn preview_is_enabled_by_default() {
        assert!(Settings::default().preview_enabled);
    }

    #[test]
    fn battery_formatting_respects_reported_and_charging_state() {
        assert_eq!(format_battery(-1, false), None);
        assert_eq!(format_battery(-1, true), None);
        assert_eq!(format_battery(84, false).as_deref(), Some("84%"));
        assert_eq!(format_battery(84, true).as_deref(), Some("84% (charging)"));
        assert_eq!(format_battery(0, false).as_deref(), Some("0%"));
    }

    #[test]
    fn bitrate_for_scales_cleanly_by_resolution_and_fps() {
        assert_eq!(bitrate_for("auto", 30, 5_500_000), 5_500_000);
        assert_eq!(bitrate_for("640x480", 30, 4_000_000), 1_500_000);
        assert_eq!(bitrate_for("640x480", 60, 4_000_000), 2_500_000);
        assert_eq!(bitrate_for("1280x720", 30, 8_000_000), 4_000_000);
        assert_eq!(bitrate_for("1280x720", 60, 8_000_000), 6_000_000);
        assert_eq!(bitrate_for("1920x1080", 30, 4_000_000), 8_000_000);
        assert_eq!(bitrate_for("1920x1080", 60, 4_000_000), 12_000_000);
        assert_eq!(bitrate_for("1080x1920", 30, 4_000_000), 8_000_000);
        assert_eq!(bitrate_for("2560x1440", 30, 4_000_000), 12_000_000);
        assert_eq!(bitrate_for("2560x1440", 60, 4_000_000), 16_000_000);
        assert_eq!(bitrate_for("3840x2160", 30, 4_000_000), 20_000_000);
    }

    #[test]
    fn camera_and_screen_labels_cover_all_variants() {
        use phonecam_protocol::CameraFacing;
        assert_eq!(camera_facing_label(CameraFacing::Back), "Back camera");
        assert_eq!(camera_facing_label(CameraFacing::Front), "Front camera");
        assert_eq!(
            camera_facing_label(CameraFacing::External),
            "External camera"
        );
        assert_eq!(camera_facing_label(CameraFacing::Unknown), "Camera");

        assert_eq!(screen_mode_label(ScreenMode::KeepOn), "Keep on");
        assert_eq!(screen_mode_label(ScreenMode::Dim), "Dim");
        assert_eq!(screen_mode_label(ScreenMode::Black), "Off");
    }

    #[test]
    fn experimental_and_opt_in_settings_default_to_off() {
        let s = Settings::default();
        assert!(!s.hand_gestures);
        assert!(!s.auto_framing);
        assert!(!s.portrait_blur);
        assert!(!s.stream_audio);
        assert!(s.auto_start_stream);
        assert!(!s.auto_rotate);
        assert!(!s.show_debug_console);
        assert_eq!(s.window_height, 720.0);
        assert!((s.lut_strength - 1.0).abs() < 1e-6);
        assert!(s.custom_lut_name.is_none());
        assert!(!s.vignette_enabled);
        assert_eq!(s.ar_overlay_mode, phonecam_media::ArOverlayMode::Off);
        assert!(!s.preview_eco_mode);
        assert!(!s.group_framing);

        let app = AppState::default();
        assert_eq!(app.gesture_hold_progress, 0.0);
        assert!(app.gesture_candidate.is_none());
        assert_eq!(app.prototype_counts, [0, 0, 0]);
        assert!(app.calibrating_gesture.is_none());
        assert!(app.active_forwarding_serial.is_none());
    }

    #[test]
    fn framing_guides_default_off_and_runtime_filled_fields_start_empty() {
        let s = Settings::default();
        assert!(!s.show_thirds_grid);
        assert!(!s.show_zebra_clipping);
        assert_eq!(
            s.preferred_framing_preset,
            phonecam_media::effects::FramingPreset::DeskSetup
        );

        let app = AppState::default();
        assert!(app.portrait_bokeh_status.is_none());
        assert!(app.zebra_report.is_none());
    }

    #[test]
    fn forget_confirm_requires_a_second_click_and_disarms_after_executing() {
        let mut confirm = ForgetConfirm::new();
        assert!(!confirm.is_armed());
        assert_eq!(confirm.button_label("Pixel 8"), "Forget Pixel 8");

        // First click only arms; nothing may execute yet.
        assert_eq!(confirm.click(), ForgetClick::Arm);
        assert!(confirm.is_armed());
        assert_eq!(confirm.button_label("Pixel 8"), "Confirm forget?");
        assert_eq!(forget_button_label(true, "Pixel 8"), "Confirm forget?");
        assert_eq!(forget_button_label(false, "Pixel 8"), "Forget Pixel 8");

        // Second click executes and disarms, so a later stray click arms
        // again instead of executing a forget nobody asked for.
        assert_eq!(confirm.click(), ForgetClick::Execute);
        assert!(!confirm.is_armed());
        assert_eq!(confirm.click(), ForgetClick::Arm);

        confirm.disarm();
        assert!(!confirm.is_armed());
        assert_eq!(confirm.click(), ForgetClick::Arm);
    }

    #[test]
    fn wireless_adb_serial_detection_distinguishes_usb_and_tcp_mdns() {
        assert!(is_wireless_adb_serial("192.168.188.12:41451"));
        assert!(is_wireless_adb_serial("[::1]:5555"));
        assert!(is_wireless_adb_serial(
            "adb-TESTSERIAL-abc123._adb-tls-connect._tcp"
        ));
        assert!(is_wireless_adb_serial("adb-phone._adb._tcp"));
        assert!(!is_wireless_adb_serial("USB_TEST_DEVICE_01"));
        assert!(!is_wireless_adb_serial("emulator-5554"));
        assert!(!is_wireless_adb_serial(""));
    }

    #[test]
    fn vcam_registration_and_visibility_are_distinct() {
        for message in [
            "Registering Media Foundation COM server... COM server registered machine-wide (HKLM). Registered 'CamWisp Camera', but the device is still not enumerable.",
            "Elevated registration executed, but camera is not yet enumerable.",
        ] {
            let body = FailureCode::VcamUnavailable.body(&[("message".into(),message.into())]);
            assert!(body.contains("Windows camera list"));
            assert!(!body.contains("HKLM") && !body.contains("not registered"));
        }
        assert!(!vcam_visibility_pending("Driver not registered"));
    }

    #[test]
    fn vcam_unavailable_explains_access_denied_clearly() {
        let body = FailureCode::VcamUnavailable.body(&[(
            "message".into(),
            "Could not open the virtual camera frame bus: Access is denied.".into(),
        )]);
        assert!(body.contains("Re-register camera"));
        assert!(body.contains("Access is denied."));

        let empty_body = FailureCode::VcamUnavailable.body(&[]);
        assert!(empty_body.contains("Re-register camera"));
    }
}
