//! The runtime: the threads that make the app actually work.
//!
//! The crates below this one are complete and tested in isolation; this module is
//! what connects them into a running program. It owns:
//!
//! * the phone-facing TCP listener and the UDP discovery socket,
//! * one control loop and one video loop per session,
//! * the decoder, which publishes to the frame bus and to the window,
//! * the one-second stats tick, including the adaptive ladder,
//! * the shared snapshot the UI draws.
//!
//! Everything here is deliberately boring plumbing. The rules live in
//! `phonecam-core` and `phonecam-ui`, where they are unit tested; this file only
//! moves bytes and state between them.

use std::collections::VecDeque;

use std::sync::atomic::{
    AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use phonecam_core::adaptive_quality::{AdaptiveQuality, QualityRung, QualitySample};
use phonecam_core::pairing::{DeviceRecord, PairingManager};
use phonecam_core::session::{
    control_frame, now_ms, now_us, phase_after_phone_state, Authenticator, SessionState,
    StatsWindow,
};
use phonecam_core::transport::{Connection, DiscoverySocket, Listener, ReadResult};
use phonecam_framebus::{FrameState, FrameWriter};
use phonecam_media::{DecodeError, H264Decoder, YuvPlanes};
use phonecam_protocol::{
    AntiFlickerMode, AudioPacketHeader, CapabilitiesPayload, CoreError, CoreState, DesktopBeacon,
    DesktopToPhone, FpsValue, LogLevel, NearbyPhone, PhoneToDesktop, QualityMode, ScreenMode,
    StreamPhase, TransportKind, VcamState, VcamStatus, VideoFlags, AUDIO_HEADER_SIZE,
    AUDIO_MAGIC_BYTES, BEACON_INTERVAL_MS, DISCOVERY_PORT, MAX_AUDIO_PAYLOAD, MAX_VIDEO_PAYLOAD,
    SERVICE_PORT, VIDEO_HEADER_SIZE,
};
use phonecam_ui::views::state::{AppState, CoreStatus, FailureCode, LogSource};

#[cfg(all(test, windows))]
use crate::adb::is_cgnat;
pub use crate::adb::local_ipv4_addresses;

/// A decoded picture, ready for the window.
pub struct Frame {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The mailbox the decoder writes and the window reads.
pub type FrameMailbox = Arc<Mutex<Option<Frame>>>;

fn lut_to_u8(p: phonecam_media::LutPreset) -> u8 {
    match p {
        phonecam_media::LutPreset::None => 0,
        phonecam_media::LutPreset::Natural => 1,
        phonecam_media::LutPreset::WarmStudio => 2,
        phonecam_media::LutPreset::CoolCorporate => 3,
        phonecam_media::LutPreset::VibrantStreamer => 4,
        phonecam_media::LutPreset::Monochrome => 5,
    }
}

fn ar_overlay_to_u8(m: phonecam_media::ArOverlayMode) -> u8 {
    match m {
        phonecam_media::ArOverlayMode::Off => 0,
        phonecam_media::ArOverlayMode::StudioGlasses => 1,
        phonecam_media::ArOverlayMode::PrivacyVisor => 2,
        phonecam_media::ArOverlayMode::FramingBadge => 3,
        phonecam_media::ArOverlayMode::Halo => 4,
        phonecam_media::ArOverlayMode::CatEars => 5,
        phonecam_media::ArOverlayMode::FocusCorners => 6,
        phonecam_media::ArOverlayMode::Pointer => 7,
        phonecam_media::ArOverlayMode::Crown => 8,
        phonecam_media::ArOverlayMode::BearEars => 9,
        phonecam_media::ArOverlayMode::RoundGlasses => 10,
        phonecam_media::ArOverlayMode::Whiskers => 11,
        phonecam_media::ArOverlayMode::Headband => 12,
    }
}

fn u8_to_ar_overlay(v: u8) -> phonecam_media::ArOverlayMode {
    match v {
        1 => phonecam_media::ArOverlayMode::StudioGlasses,
        2 => phonecam_media::ArOverlayMode::PrivacyVisor,
        3 => phonecam_media::ArOverlayMode::FramingBadge,
        4 => phonecam_media::ArOverlayMode::Halo,
        5 => phonecam_media::ArOverlayMode::CatEars,
        6 => phonecam_media::ArOverlayMode::FocusCorners,
        7 => phonecam_media::ArOverlayMode::Pointer,
        8 => phonecam_media::ArOverlayMode::Crown,
        9 => phonecam_media::ArOverlayMode::BearEars,
        10 => phonecam_media::ArOverlayMode::RoundGlasses,
        11 => phonecam_media::ArOverlayMode::Whiskers,
        12 => phonecam_media::ArOverlayMode::Headband,
        _ => phonecam_media::ArOverlayMode::Off,
    }
}

fn u8_to_lut(v: u8) -> phonecam_media::LutPreset {
    match v {
        0 => phonecam_media::LutPreset::None,
        1 => phonecam_media::LutPreset::Natural,
        2 => phonecam_media::LutPreset::WarmStudio,
        3 => phonecam_media::LutPreset::CoolCorporate,
        4 => phonecam_media::LutPreset::VibrantStreamer,
        5 => phonecam_media::LutPreset::Monochrome,
        _ => phonecam_media::LutPreset::None,
    }
}

/// Pre-allocated video ingest buffer size (1 MiB, handles 4K30/1080p60 IDR frames without realloc).
const VIDEO_INGEST_BUF_CAPACITY: usize = 1_048_576;

/// Minimum interval (ms) between emergency thermal step-downs in manual quality mode.
const MANUAL_THERMAL_COOLDOWN_MS: i64 = 10_000;

/// Reads the remainder of a 20B `PCMA` audio packet whose first 4 magic bytes are
/// already known to match `b"PCMA"`, storing the PCM payload into `payload_buf`
/// without heap allocation. Returns `None` on timeout/EOF/corruption.
fn read_framed_audio_packet_after_magic(
    conn: &Connection,
    first_4: [u8; 4],
    payload_buf: &mut Vec<u8>,
) -> Option<AudioPacketHeader> {
    let mut header = [0u8; AUDIO_HEADER_SIZE];
    header[0..4].copy_from_slice(&first_4);
    match conn.read_exact(&mut header[4..]) {
        ReadResult::Ok(_) => {}
        _ => return None,
    }
    let parsed = AudioPacketHeader::parse_header(&header).ok()?;
    payload_buf.resize(parsed.payload_len as usize, 0);
    if parsed.payload_len > 0 {
        match conn.read_exact(payload_buf) {
            ReadResult::Ok(_) => {}
            _ => return None,
        }
    }
    Some(parsed)
}

/// A framed H.264 video packet queued from TCP ingest to the in-process decoder.
struct IngestPacket {
    flags: VideoFlags,
    pts: i64,
    total_len: usize,
    buf: Vec<u8>,
}

/// Elevates the calling thread's scheduling priority for low-latency video ingest/decode.
#[cfg(windows)]
fn elevate_video_thread_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    // SAFETY: `GetCurrentThread` returns a valid pseudo-handle for the calling thread, and
    // `SetThreadPriority` only adjusts OS thread scheduling without touching Rust memory.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

#[cfg(not(windows))]
fn elevate_video_thread_priority() {}

/// Returns the index of the newest keyframe queued in `pending`, if any.
fn latest_keyframe_index(pending: &VecDeque<IngestPacket>) -> Option<usize> {
    pending.iter().rposition(|pkt| pkt.flags.is_keyframe())
}

/// Applies an H.264 `codecConfig` (SPS/PPS) packet to `decoder` and resets keyframe
/// gating whenever stream dimensions change (e.g., 720p -> 1080p switch) so delta
/// frames from before/during the transition are never fed into stale decoder state.
fn apply_codec_config_packet(
    decoder: &mut H264Decoder,
    payload: &[u8],
    saw_keyframe: &mut bool,
    consecutive_decode_errors: &mut u32,
) {
    let prev_dims = decoder.dimensions();
    if !decoder.set_parameter_sets(payload) {
        tracing::warn!("ignored a codec-config packet with no readable parameter sets");
        return;
    }
    if prev_dims.is_some() && decoder.dimensions() != prev_dims {
        tracing::info!(
            "stream dimensions changed ({:?} -> {:?}); resetting decoder until next keyframe",
            prev_dims,
            decoder.dimensions()
        );
        *saw_keyframe = false;
        *consecutive_decode_errors = 0;
        decoder.reset();
    }
}

/// Maps a [`phonecam_media::HandGesture`] candidate to a clean UI label without emojis.
fn gesture_candidate_label(gesture: phonecam_media::HandGesture) -> Option<&'static str> {
    match gesture {
        phonecam_media::HandGesture::None => None,
        phonecam_media::HandGesture::OpenPalm => Some("Open Palm"),
        phonecam_media::HandGesture::PeaceV => Some("Peace / V-Sign"),
        phonecam_media::HandGesture::IndexPoint => Some("Pointing Up"),
        phonecam_media::HandGesture::ShakaCall => Some("Shaka / Call"),
        phonecam_media::HandGesture::PinchOk => Some("Pinch / OK"),
        phonecam_media::HandGesture::ThumbsUp => Some("Thumbs Up"),
        pose => Some(pose.display_name()),
    }
}

/// Safely decodes a background image outside the 60 FPS hot path, capping dimensions to
/// `<= 1920 px` and size `<= 25 MB` to protect memory on low-end devices.
fn decode_background_image_capped(path: &std::path::Path) -> Result<image::RgbaImage, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot stat image: {e}"))?;
    if meta.len() > 25 * 1024 * 1024 {
        return Err("image file exceeds 25 MB limit".to_string());
    }
    let dyn_img = image::open(path).map_err(|e| format!("invalid image file: {e}"))?;
    let (w, h) = (dyn_img.width(), dyn_img.height());
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err(format!("unsupported image dimensions {w}x{h}"));
    }
    let long = w.max(h);
    let rgba = if long > 1920 {
        let nw = ((w as u64 * 1920) / long as u64).max(1) as u32;
        let nh = ((h as u64 * 1920) / long as u64).max(1) as u32;
        dyn_img
            .resize_exact(nw, nh, image::imageops::FilterType::Triangle)
            .to_rgba8()
    } else {
        dyn_img.to_rgba8()
    };
    Ok(rgba)
}

/// Cover-scales a decoded `RgbaImage` into packed BGRA matching `(dst_w, dst_h)` cleanly.
fn cover_resize_rgba_to_bgra(src: &image::RgbaImage, dst_w: u32, dst_h: u32, dst: &mut Vec<u8>) {
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    dst.resize(dw * dh * 4, 0);
    let scale = (dw as f32 / sw as f32).max(dh as f32 / sh as f32);
    let crop_w = (dw as f32 / scale).min(sw as f32);
    let crop_h = (dh as f32 / scale).min(sh as f32);
    let off_x = (sw as f32 - crop_w) * 0.5;
    let off_y = (sh as f32 - crop_h) * 0.5;
    let raw = src.as_raw();
    for dy in 0..dh {
        let sy = ((off_y + (dy as f32 + 0.5) / dh as f32 * crop_h) as usize).min(sh - 1);
        let s_row = sy * sw * 4;
        let d_row = dy * dw * 4;
        for dx in 0..dw {
            let sx = ((off_x + (dx as f32 + 0.5) / dw as f32 * crop_w) as usize).min(sw - 1);
            let si = s_row + sx * 4;
            let di = d_row + dx * 4;
            dst[di] = raw[si + 2]; // B
            dst[di + 1] = raw[si + 1]; // G
            dst[di + 2] = raw[si]; // R
            dst[di + 3] = 255;
        }
    }
}

/// Downscales a BGRA frame into a reusable destination slice whose long edge is `<= max_edge`.
/// uploads `<= max_edge` long edge while Virtual Camera keeps full native resolution.
fn downscale_bgra_max_edge(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    max_edge: u32,
    dst: &mut Vec<u8>,
) -> (u32, u32) {
    let long = src_w.max(src_h);
    if src_w < 2 || src_h < 2 || long <= max_edge || max_edge < 64 {
        let len = src_w as usize * src_h as usize * 4;
        dst.resize(len, 0);
        if src.len() >= len {
            dst[..len].copy_from_slice(&src[..len]);
        }
        return (src_w, src_h);
    }
    let dst_w = (((src_w as u64 * max_edge as u64) / long as u64).max(2) as u32) & !1;
    let dst_h = (((src_h as u64 * max_edge as u64) / long as u64).max(2) as u32) & !1;
    let dw = dst_w.max(2) as usize;
    let dh = dst_h.max(2) as usize;
    let sw = src_w as usize;
    let sh = src_h as usize;
    let needed = dw * dh * 4;
    dst.resize(needed, 0);
    for dy in 0..dh {
        let sy0 = (dy * sh) / dh;
        let sy1 = (sy0 + 1).min(sh - 1);
        let row0 = sy0 * sw * 4;
        let row1 = sy1 * sw * 4;
        let out_row = dy * dw * 4;
        for dx in 0..dw {
            let sx0 = (dx * sw) / dw;
            let sx1 = (sx0 + 1).min(sw - 1);
            let p00 = row0 + sx0 * 4;
            let p10 = row0 + sx1 * 4;
            let p01 = row1 + sx0 * 4;
            let p11 = row1 + sx1 * 4;
            let o = out_row + dx * 4;
            for c in 0..4 {
                let sum = src[p00 + c] as u16
                    + src[p10 + c] as u16
                    + src[p01 + c] as u16
                    + src[p11 + c] as u16;
                dst[o + c] = ((sum + 2) >> 2) as u8;
            }
        }
    }
    (dw as u32, dh as u32)
}

/// The size the shared buffer should publish at.
///
/// Follows the stream unless the user has pinned a size. Upscaling costs real
/// time and adds no detail, so it is only done when it was asked for.
pub fn output_size_for(
    settings: &phonecam_ui::views::state::Settings,
    stream_width: u32,
    stream_height: u32,
) -> (u32, u32) {
    let (width, height) = if settings.output_follows_stream {
        (stream_width, stream_height)
    } else {
        (settings.output_width, settings.output_height)
    };
    // NV12 cannot represent an odd size.
    (width & !1, height & !1)
}
/// Buffers reused across frames so the publish path allocates nothing.
///
/// Owned by the video thread, because that is the only thread that touches them.
pub struct PublishScratch {
    /// I420/NV12 at the decoded size, for the scale path.
    pub source: Vec<u8>,
    /// The BGRA buffer being filled.
    pub bgra: Vec<u8>,
    /// Reusable BGRA staging buffer when rotation or mirror transforms are active.
    pub transformed: Vec<u8>,
    /// Reusable BGRA scratch buffer for auto-framing crop & rescale.
    pub auto_framing_scratch: Vec<u8>,
    /// Reusable scratch pools for zero-allocation portrait blur and bilinear scaling.
    pub effects_scratch: phonecam_media::EffectsScratch,
    /// Timestamp (us) of the previous FX step for frame-rate independent smoothing.
    pub last_fx_us: i64,
    /// A recycled BGRA buffer, swapped with the mailbox's previous one.
    pub spare: Vec<u8>,
    /// The last size published, so the state lock is not taken per frame.
    pub last_size: Option<(u32, u32)>,
    /// Temporal auto-framing tracker (One-Euro filtered, zoom 1.25, smoothing 0.12).
    pub tracker: phonecam_media::AutoFramingTracker,
    /// Sequence number of the last [`phonecam_media::VisionSnapshot`] consumed on this thread.
    commit: Option<Result<(), phonecam_framebus::PublishRejection>>,
    matte_gate: MatteGate,
    background_output: Option<&'static str>,
    pub last_vision_seq: u64,
    /// Last confirmed [`phonecam_media::GestureEvent::event_id`] executed by this consumer.
    pub last_gesture_event_id: u64,
    /// Generation counter matching `Runtime::auto_framing_reset_gen`.
    local_source: bool,
    pub last_reset_gen: u64,
    /// Previous `auto_framing` toggle state so toggling off/on resets the tracker cleanly.
    pub was_auto_framing: bool,
    /// Pre-allocated scratch buffer for unrotating the 256×144 person matte when rotated.
    pub matte_unrotated: Vec<u8>,
    /// Pre-allocated downscaled preview staging buffer used when `preview_eco_mode` is enabled.
    pub preview_eco_buf: Vec<u8>,
    /// Desktop `now_us()` of the last preview frame pushed into `self.frames`.
    pub last_preview_push_us: i64,
    /// Cached resized virtual-background BGRA buffer synced to `Runtime::bg_image_gen`.
    pub cached_bg_bgra: Vec<u8>,
    pub cached_bg_dims: (u32, u32),
    pub cached_bg_gen: u64,
    /// Timestamp (ms) of the last gesture hold-progress UI sync (throttled ~20 Hz).
    pub last_gesture_hud_sync_ms: i64,
    /// Last published hold progress value so small changes are throttled cleanly.
    pub last_published_hold_progress: f32,
    /// Last published gesture candidate label.
    pub last_published_candidate: Option<&'static str>,
    /// Timestamp (`now_us()`) of the last remote `SetFocusRegion` sent to the phone.
    pub last_af_sent_us: i64,
    af_candidate_at_us: i64,
    af_candidate: Option<phonecam_media::FaceRect>,
    af_exposure: bool,
    /// Timestamp (`now_us()`) when a face was last observed for remote AF/AE metering.
    pub last_af_seen_us: i64,
    /// Last normalized sensor-space `(cx, cy, w, h)` sent via `SetFocusRegion`.
    pub last_af_rect: Option<(f32, f32, f32, f32)>,
}

impl PublishScratch {
    // A held face is valid for composition only. Meter on two distinct observations.
    fn meter_subject(
        &mut self,
        now: i64,
        enabled: bool,
        ae: bool,
        face: Option<phonecam_media::FaceRect>,
        observed: bool,
    ) -> Option<DesktopToPhone> {
        let age = now.saturating_sub(self.last_af_seen_us);
        if !enabled || (self.last_af_rect.is_some() && (age >= 1_500_000 || self.af_exposure != ae))
        {
            self.af_candidate = None;
            if self.last_af_rect.take().is_some() {
                self.last_af_sent_us = now;
                return Some(DesktopToPhone::SetFocusRegion {
                    x: None,
                    y: None,
                    w: None,
                    h: None,
                    auto_ae: false,
                });
            }
        }
        if !enabled || !observed {
            return None;
        }
        let threshold = if self.last_af_rect.is_some() {
            0.52
        } else {
            0.65
        };
        let Some(f) = face.filter(|f| {
            (threshold..=1.).contains(&f.confidence)
                && (0.04..=1.).contains(&f.width)
                && (0.04..=1.).contains(&f.height)
                && (0.0..=1.).contains(&f.center_x)
                && (0.0..=1.).contains(&f.center_y)
        }) else {
            self.af_candidate = None;
            return None;
        };
        let prior = self.af_candidate.replace(f);
        let interval = now.saturating_sub(self.af_candidate_at_us);
        self.af_candidate_at_us = now;
        if !(1..=300_000).contains(&interval)
            || !prior.is_some_and(|p| {
                (p.center_x - f.center_x).hypot(p.center_y - f.center_y) < 0.12
                    && (0.6..=1.67).contains(&(p.width / f.width))
                    && (0.6..=1.67).contains(&(p.height / f.height))
            })
        {
            return None;
        }
        // Unconfirmed candidates must not keep a stale focus region alive.
        self.last_af_seen_us = now;
        if now.saturating_sub(self.last_af_sent_us) < 350_000 {
            return None;
        }
        if let Some((x, y, w, h)) = self.last_af_rect {
            if (x - f.center_x).abs() < 0.04
                && (y - f.center_y).abs() < 0.04
                && (w - f.width).abs() < 0.10 * w.max(0.05)
                && (h - f.height).abs() < 0.10 * h.max(0.05)
                && now.saturating_sub(self.last_af_sent_us) < 4_000_000
            {
                return None;
            }
        }
        self.last_af_rect = Some((f.center_x, f.center_y, f.width, f.height));
        self.last_af_sent_us = now;
        self.af_exposure = ae;
        Some(DesktopToPhone::SetFocusRegion {
            x: Some(f.center_x),
            y: Some(f.center_y),
            w: Some(f.width.clamp(0.05, 1.)),
            h: Some(f.height.clamp(0.05, 1.)),
            auto_ae: ae,
        })
    }
}

#[test]
fn person_metering_expires_during_unstable_observations() {
    let mut s = PublishScratch::default();
    let f = |x| Some(phonecam_media::FaceRect::new(x, 0.3, 0.2, 0.2, 0.9));
    for now in [3_000_000, 3_100_000] {
        s.meter_subject(now, true, true, None, false);
        let cmd = s.meter_subject(now, true, true, f(0.5), true);
        assert_eq!(cmd.is_some(), now == 3_100_000);
    }
    for i in 1..15 {
        assert!(s
            .meter_subject(
                3_100_000 + i * 100_000,
                true,
                true,
                f(if i % 2 == 0 { 0.2 } else { 0.8 }),
                true
            )
            .is_none());
    }
    assert!(matches!(
        s.meter_subject(4_600_000, true, true, None, false),
        Some(DesktopToPhone::SetFocusRegion { x: None, .. })
    ));
    assert!(s
        .meter_subject(4_700_000, true, true, None, false)
        .is_none());
}

#[test]
fn person_metering_is_stable_and_expires_without_inference() {
    let mut s = PublishScratch::default();
    let subject = phonecam_media::FaceRect::new(0.2, 0.3, 0.2, 0.2, 0.9);
    let f = Some(subject);
    assert!(s.meter_subject(1_000_000, true, false, f, true).is_none());
    assert!(matches!(
        s.meter_subject(1_100_000, true, false, f, true),
        Some(DesktopToPhone::SetFocusRegion {
            x: Some(_),
            auto_ae: false,
            ..
        })
    ));
    assert!(s.meter_subject(1_200_000, true, false, f, true).is_none());
    assert!(s.meter_subject(1_450_000, true, false, f, true).is_none());
    assert!(matches!(
        s.meter_subject(2_950_000, true, false, None, false),
        Some(DesktopToPhone::SetFocusRegion { x: None, .. })
    ));
    assert!(s
        .meter_subject(3_000_000, false, false, None, false)
        .is_none());
    for i in 0..6 {
        let mut face = subject;
        face.center_x = if i % 2 == 0 { 0.15 } else { 0.77 };
        assert!(s
            .meter_subject(4_000_000 + i * 100_000, true, true, Some(face), true)
            .is_none());
    }
}

#[test]
fn ar_overlay_settings_roundtrip() {
    for mode in phonecam_media::ArOverlayMode::all() {
        assert_eq!(u8_to_ar_overlay(ar_overlay_to_u8(*mode)), *mode);
    }
}

impl Default for PublishScratch {
    fn default() -> Self {
        Self {
            source: Vec::new(),
            bgra: Vec::new(),
            transformed: Vec::new(),
            auto_framing_scratch: Vec::new(),
            effects_scratch: phonecam_media::EffectsScratch::new(),
            last_fx_us: 0,
            spare: Vec::new(),
            last_size: None,
            tracker: phonecam_media::AutoFramingTracker::new(1.25, 0.12),
            commit: None,
            matte_gate: MatteGate::default(),
            background_output: None,
            last_vision_seq: 0,
            last_gesture_event_id: 0,
            local_source: false,
            last_reset_gen: 0,
            was_auto_framing: false,
            matte_unrotated: Vec::new(),
            preview_eco_buf: Vec::new(),
            last_preview_push_us: 0,
            cached_bg_bgra: Vec::new(),
            cached_bg_dims: (0, 0),
            cached_bg_gen: 0,
            last_gesture_hud_sync_ms: 0,
            last_published_hold_progress: 0.0,
            last_published_candidate: None,
            last_af_sent_us: 0,
            af_candidate: None,
            af_exposure: false,
            last_af_seen_us: 0,
            af_candidate_at_us: 0,
            last_af_rect: None,
        }
    }
}

/// Everything the threads share.
pub struct Runtime {
    /// Number of phone sockets, or usize::MAX while the local input owns the output.
    pub input_slots: Arc<std::sync::atomic::AtomicUsize>,
    pub session: Arc<SessionState>,
    pub pairing: Arc<Mutex<PairingManager>>,
    pub registry: Arc<Mutex<Vec<DeviceRecord>>>,
    pub state: Arc<Mutex<AppState>>,
    pub frames: FrameMailbox,
    /// Set by the UI to request the phone start streaming.
    pub want_stream: Arc<AtomicBool>,
    /// The virtual camera's enabled flag, from settings and the tray.
    pub vcam_enabled: Arc<AtomicBool>,
    /// Whether the desktop preview surface is enabled (kept in sync with settings).
    pub preview_enabled: Arc<AtomicBool>,
    pub quality: Arc<Mutex<AdaptiveQuality>>,
    pub running: Arc<AtomicBool>,
    pub server_id: String,
    pub server_name: String,
    /// Persisted ECDSA P-256 TLS 1.3 identity for phone connections on TCP 48721.
    pub tls_identity: phonecam_core::TlsIdentity,
    /// Shared TLS 1.3-only `rustls::ServerConfig` built from `tls_identity`.
    pub tls_server_config: Arc<rustls::ServerConfig>,
    /// The port the phone dials. Published so the QR and the beacon agree with
    /// the listener instead of assuming the protocol default.
    pub port: Arc<AtomicI64>,
    /// When the last decoded frame arrived, for the placeholder rule.
    pub last_frame_at_ms: Arc<AtomicI64>,
    pub writer: Arc<Mutex<Option<FrameWriter>>>,
    /// Commands waiting for the control channel to send them.
    ///
    /// A real cross-thread queue, not a thread-local: the stats thread and the UI
    /// both queue commands, and the control loop is the only thread that owns the
    /// socket. A thread-local queue meant every command sat in the wrong thread's
    /// list and was never sent, which looks exactly like a phone that ignores
    /// every control.
    pub outbox: Arc<Mutex<Vec<DesktopToPhone>>>,
    /// The tray icon, once installed. Held so its destructor removes the icon.
    pub tray: Arc<Mutex<Option<crate::tray::Tray>>>,
    /// The adb handle, once the platform tools were located.
    pub adb: Arc<Mutex<Option<crate::adb::Adb>>>,
    /// Why adb could not be located, when it could not.
    pub adb_error: Arc<Mutex<Option<String>>>,
    /// Inter-frame intervals as the **producer** saw them, in microseconds.
    ///
    /// Measured here rather than by a consumer polling, because a polling loop
    /// is quantised by the Windows timer (~15.6 ms by default) and every gap then
    /// looks like a multiple of it. That made a smooth stream and a stuttering
    /// one indistinguishable.
    pub frame_intervals_us: Arc<Mutex<Vec<i64>>>,
    /// When the previous frame was published, or 0.
    last_publish_us: Arc<AtomicI64>,
    /// Frames discarded because a newer one was already waiting.
    pub skipped_frames: Arc<AtomicI64>,
    /// Microseconds spent in each stage of the video loop, so a stall can be
    /// attributed instead of guessed at: `[socket read, decode, publish]`.
    pub stage_us: Arc<Mutex<[i64; 3]>>,
    /// The slowest single occurrence of each stage.
    pub stage_max_us: Arc<Mutex<[i64; 3]>>,
    /// Whether the virtual camera is registered with Windows.
    ///
    /// Checked rather than assumed: an interrupted install, a moved DLL or a
    /// developer build beside an installed copy all leave a camera that is not
    /// registered while the UI would otherwise claim it is.
    pub vcam_registered: Arc<AtomicBool>,
    /// Last virtual camera registration/unregistration error, if any.
    pub vcam_error: Mutex<Option<String>>,
    /// Active virtual camera backend label (e.g. `"Media Foundation (Windows 11)"`,
    /// `"DirectShow (Windows 10)"`, or `"v4l2loopback (Linux)"`).
    pub vcam_backend: Mutex<Option<String>>,
    /// True while a background virtual camera registration operation is running.
    pub vcam_starting: AtomicBool,
    /// Last known USB / ADB state so `broadcast_state()` never clobbers `core.usb`.
    pub usb_status: Mutex<phonecam_protocol::UsbStatus>,
    /// Serializes background registrar runs so rapid toggles cannot race.
    vcam_op_lock: Mutex<()>,
    /// Generation counter to discard stale virtual camera operations.
    vcam_op_gen: AtomicU64,
    /// Weak self-handle so `&self` methods can spawn background tasks.
    pub(crate) self_weak: Weak<Self>,
    /// Whether `locate` has run at all.
    ///
    /// Before it has, "adb is unavailable" is not a fact: it is an absence of
    /// evidence, and the UI must be able to say "not checked yet" rather than
    /// sending the user to reinstall something they already have.
    pub adb_checked: Arc<AtomicBool>,
    /// Stepped retry state for camera start attempts.
    pub camera_retry: Arc<Mutex<phonecam_core::CameraRetryTracker>>,
    /// Generation counter used to cancel obsolete pending retry threads.
    pub camera_retry_generation: Arc<AtomicU64>,
    /// Generation counter for the active control channel to prevent stale teardowns.
    pub control_generation: Arc<AtomicU64>,
    /// Generation counter for the active video channel to prevent stale teardowns.
    pub video_generation: Arc<AtomicU64>,
    /// Generation counter for the active audio channel to prevent stale teardowns.
    pub audio_generation: Arc<AtomicU64>,
    /// Reported phone audio sample rate in Hz (48000 primary, 16000 fallback).
    audio_sample_rate: AtomicU32,
    /// Generation counter bumped when audio output device or sample rate changes.
    audio_out_generation: AtomicU64,
    /// Recycled BGRA buffers returned from the UI pump to prevent per-frame allocations.
    pub spare_buffers: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Counter bumped on state mutations so the UI only clones AppState when changed.
    pub state_version: Arc<AtomicU64>,
    /// Total bytes received across authenticated control and video sockets.
    pub bytes_in: Arc<AtomicU64>,
    /// Total authenticated handshakes completed in this runtime lifetime.
    pub connects: Arc<AtomicU32>,
    /// Active or user-selected ADB serial for USB reverse forwarding.
    pub active_usb_serial: Mutex<Option<String>>,
    /// Current digital zoom value stored as `f32::to_bits`.
    zoom_bits: AtomicU32,
    /// Atomic mirror of `settings.output_mirror` for lock-free per-frame reads.
    output_mirror: AtomicBool,
    /// Atomic mirror of `settings.output_rotation % 360` for lock-free per-frame reads.
    output_rotation: AtomicU32,
    /// Atomic mirror of `settings.output_width` for lock-free writer init.
    output_width: AtomicU32,
    /// Atomic mirror of `settings.output_height` for lock-free writer init.
    output_height: AtomicU32,
    /// Atomic mirror of `settings.output_follows_stream` for lock-free writer init.
    output_follows_stream: AtomicBool,
    /// Atomic mirror of `settings.lut_preset` for lock-free per-frame reads in effects pipeline.
    lut_preset: AtomicU8,
    /// Atomic mirror of `settings.lut_strength` (`0.0..=1.0` as `f32::to_bits`).
    lut_strength: AtomicU32,
    /// Loaded custom `.cube` 3D LUT (shared read-only via `Arc` on the video thread).
    custom_lut: Mutex<Option<Arc<phonecam_media::Lut3D>>>,
    /// Lock-free flag indicating whether `custom_lut` is currently loaded.
    has_custom_lut: AtomicBool,
    /// Atomic mirror of `settings.vignette_enabled` for creative vignette toggle.
    vignette_enabled: AtomicBool,
    /// Atomic mirror of `settings.ar_overlay_mode` (2D landmark overlays).
    ar_opacity: AtomicU8,
    ar_overlay_mode: AtomicU8,
    /// Lock-free calibration active latch + last seen prototype generation for disk sync.
    calibrating_active: AtomicBool,
    last_proto_gen: AtomicU64,
    last_profile_write: AtomicU64,
    /// Atomic mirror of `settings.portrait_blur` for lock-free per-frame reads in effects pipeline.
    portrait_blur: AtomicBool,
    /// Atomic mirror of `settings.portrait_blur_intensity` (f32::to_bits) for lock-free reads.
    portrait_blur_intensity: AtomicU32,
    /// Active background replacement mode and matte failure policy.
    background_mode: Mutex<phonecam_media::BackgroundMode>,
    seg_failure_policy: Mutex<phonecam_media::SegFailurePolicy>,
    /// Decoded background image source (`RGBA8`) capped outside the hot path.
    source_bg_image: Mutex<Option<image::RgbaImage>>,
    bg_image_gen: AtomicU64,
    /// Atomic mirror of `settings.auto_framing` for lock-free per-frame reads.
    auto_framing: AtomicBool,
    person_focus: AtomicBool,
    face_exposure: AtomicBool,
    /// Generation counter bumped on `ResetAutoFraming` or toggle so the video thread resets tracker.
    auto_framing_reset_gen: AtomicU64,
    /// Atomic mirror of `settings.show_zebra_clipping` for lock-free per-frame reads.
    show_zebra_clipping: AtomicBool,
    /// Framing preset queued by the UI, consumed by the video thread at its next tracker reset.
    pending_framing_preset: Mutex<Option<phonecam_media::effects::FramingPreset>>,
    /// Atomic mirror of `settings.hand_gestures` for lock-free per-frame reads.
    hand_gestures: AtomicBool,
    /// Atomic mirror of `settings.preview_eco_mode` for lock-free preview throttling/scaling.
    preview_eco_mode: AtomicBool,
    /// Dedicated background async vision pipeline (YuNet + Selfie Segmentation + Gestures).
    vision: std::sync::OnceLock<Arc<phonecam_media::AsyncVisionPipeline>>,
    /// Last ML backend code published into `state.ml_status` (`u8::MAX` = unpublished).
    last_ml_backend: AtomicU8,
    /// Last portrait-bokeh status label forwarded into `state.portrait_bokeh_status`.
    last_bokeh_status: Mutex<Option<&'static str>>,
    /// Monotonic counter for `DesktopToPhone::Ping { server_nonce }`.
    ping_nonce_seq: AtomicU64,
    /// Nonce of the most recently transmitted `Ping` packet, validated on `Pong`.
    last_ping_nonce: AtomicU64,
    /// Desktop-monotonic `now_us()` of the most recent `publish_planes` call.
    last_video_publish_us: AtomicI64,
    /// Phone-clock `pts_us` of the most recently published video frame (0 if unknown).
    last_video_phone_pts_us: AtomicU64,
    /// Timestamp (ms) of the last emergency thermal step-down while in Manual mode.
    last_manual_thermal_step_ms: AtomicI64,
    /// Expiration timestamp (ms) for auto-clearing `state.gesture_action` HUD chip (~2.5s).
    gesture_action_expires_at_ms: AtomicI64,
    /// Whether the desktop window is visible (false when minimized or hidden in tray).
    window_visible: AtomicBool,
    /// Whether `state.toast_expires_at_ms` is currently `Some(_)`.
    has_active_toast: AtomicBool,
    /// Set when `bump_state_version()` could not inspect `state` synchronously.
    toast_check_needed: AtomicBool,
    /// UI wake signal: generation bumped by every producer that publishes new
    /// state or a preview frame, paired with a condvar the UI pump's watcher
    /// thread blocks on (`wait_ui_wake`). Std primitives only, so the media
    /// hot path stays free of any async runtime.
    ui_wake_gen: AtomicU64,
    ui_wake_lock: std::sync::Mutex<()>,
    ui_wake_cv: std::sync::Condvar,
    /// Lock-free per-stage accumulator synced to `stage_us` every second & on exit.
    stage_totals_atomic: [AtomicI64; 3],
    /// Lock-free per-stage max synced to `stage_max_us` every second & on exit.
    stage_max_atomic: [AtomicI64; 3],
    /// Cached count of recorded `frame_intervals_us` samples (caps locking after 4096).
    frame_interval_count: AtomicUsize,
    /// Whether a stepped camera-start retry is currently active.
    camera_retry_active: AtomicBool,
    /// Last `(requested, actual)` pair emitted as `ResolutionDowngraded`.
    last_downgraded: Mutex<Option<(String, String)>>,
    /// Latch ensuring the 3s disconnect placeholder is published once per disconnect.
    placeholder_published: AtomicBool,
    /// True while a background USB auto-connect attempt is in flight.
    pub(crate) usb_connecting: AtomicBool,
    /// Last USB serial auto-connected during the current plug-in session.
    pub(crate) last_auto_usb_serial: Mutex<Option<String>>,
    /// Latest device list pushed by the persistent ADB `track-devices`
    /// connection. `None` until the first push arrives (or while no track
    /// connection has ever been established) — the only state in which
    /// `poll_usb` may fall back to the `adb devices` subprocess.
    pub tracked_devices: Mutex<Option<Vec<crate::adb::AdbDevice>>>,
    /// Whether the track-devices task is currently spawned.
    pub(crate) track_devices_started: AtomicBool,
    /// Handle for the scoped tokio runtime that owns the track-devices
    /// connection (see `adb::TrackDevicesHandle`). Dropping it — with this
    /// `Runtime`, or via `stop_track_devices` on quit — shuts the task down.
    pub(crate) track_devices_handle: Mutex<Option<crate::adb::TrackDevicesHandle>>,
    /// Latched while the subprocess fallback is in use, so the fallback is
    /// logged once per episode instead of on every 2s poll.
    pub(crate) track_fallback_logged: AtomicBool,
    /// Rate-limits and deduplicates `ensure_writer` framebus open failures across 60 FPS frames.
    framebus_open_state: Mutex<FramebusOpenState>,
    /// Last reverse-tunnel check, keyed by (serial, device list): `poll_usb`
    /// reuses it while the list is unchanged instead of spawning
    /// `adb reverse --list` on every poll. Invalidated by connect/disconnect.
    pub(crate) forwarding_cache: Mutex<Option<(String, Vec<crate::adb::AdbDevice>, bool)>>,
}

const MAX_PHONE_CONNECTIONS: usize = 16;
fn reserve_phone_slot(slots: &std::sync::atomic::AtomicUsize) -> bool {
    let mut current = slots.load(Ordering::Acquire);
    while current < MAX_PHONE_CONNECTIONS {
        match slots.compare_exchange_weak(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
    false
}
#[test]
fn local_input_and_phone_slots_are_exclusive() {
    let slots = std::sync::atomic::AtomicUsize::new(usize::MAX);
    assert!(!reserve_phone_slot(&slots));
    assert_eq!(slots.load(Ordering::Acquire), usize::MAX);
    slots.store(0, Ordering::Release);
    for _ in 0..MAX_PHONE_CONNECTIONS {
        assert!(reserve_phone_slot(&slots));
        assert!(slots
            .compare_exchange(0, usize::MAX, Ordering::AcqRel, Ordering::Acquire)
            .is_err());
    }
    assert!(!reserve_phone_slot(&slots));
}
impl Runtime {
    pub fn new(settings: &phonecam_ui::views::state::Settings) -> Arc<Self> {
        let mut state = AppState::default();
        state.settings = settings.clone();
        state.push_log(LogLevel::Info, LogSource::App, "CamWisp started");

        // Paired devices come back from disk, so a phone that already holds a
        // secret can reconnect without scanning another code.
        let registry: Vec<DeviceRecord> = crate::settings::load_devices()
            .into_iter()
            .map(|stored| DeviceRecord {
                device_id: stored.device_id,
                name: stored.name,
                secret_hex: stored.secret_hex,
                last_seen_ms: stored.last_seen_ms,
                last_nonce: stored.last_nonce,
                ..DeviceRecord::new("", "", 0)
            })
            .collect();

        let mut quality = AdaptiveQuality::new();
        quality.set_enabled(settings.quality_mode == QualityMode::Auto);

        // Gracefully reload persisted custom `.cube` LUT if its file still exists on disk.
        let loaded_custom_lut = if state.settings.custom_lut_name.is_some() {
            crate::settings::load_custom_lut_path()
                .filter(|p| p.is_file())
                .and_then(|path| phonecam_media::Lut3D::from_cube_file(&path).ok())
                .map(Arc::new)
        } else {
            None
        };
        if loaded_custom_lut.is_none() && state.settings.custom_lut_name.is_some() {
            state.settings.custom_lut_name = None;
        }
        let has_custom_lut = loaded_custom_lut.is_some();
        let lut_strength = settings.lut_strength.clamp(0.0, 1.0);
        let loaded_bg_image = if state.settings.background_image_name.is_some() {
            crate::settings::load_background_image_path()
                .filter(|p| p.is_file())
                .and_then(|path| decode_background_image_capped(&path).ok())
        } else {
            None
        };
        if loaded_bg_image.is_none() && state.settings.background_image_name.is_some() {
            state.settings.background_image_name = None;
            if state.settings.background_mode == phonecam_media::BackgroundMode::Image {
                state.settings.background_mode = phonecam_media::BackgroundMode::Blur;
            }
        }
        let bg_gen = if loaded_bg_image.is_some() { 1 } else { 0 };
        let initial_bg_mode = state.settings.background_mode;
        let initial_seg_policy = state.settings.seg_failure_policy;
        let initial_proto_counts = crate::settings::load_gesture_prototypes().core_three_counts();
        state.prototype_counts = initial_proto_counts;

        let tls_identity = crate::settings::load_or_create_tls_identity();
        let tls_server_config = tls_identity
            .server_config()
            .expect("valid ECDSA P-256 TLS 1.3 server config");

        Arc::new_cyclic(|weak| Self {
            input_slots: Default::default(),
            session: Arc::new(SessionState::default()),
            pairing: Arc::new(Mutex::new(PairingManager::new())),
            registry: Arc::new(Mutex::new(registry)),
            state: Arc::new(Mutex::new(state)),
            frames: Arc::new(Mutex::new(None)),
            want_stream: Arc::new(AtomicBool::new(false)),
            vcam_enabled: Arc::new(AtomicBool::new(settings.vcam_enabled)),
            preview_enabled: Arc::new(AtomicBool::new(settings.preview_enabled)),
            quality: Arc::new(Mutex::new(quality)),
            running: Arc::new(AtomicBool::new(true)),
            server_id: crate::settings::load_or_create_server_id(),
            server_name: hostname(),
            tls_identity,
            tls_server_config,
            port: Arc::new(AtomicI64::new(SERVICE_PORT as i64)),
            last_frame_at_ms: Arc::new(AtomicI64::new(0)),
            writer: Arc::new(Mutex::new(None)),
            outbox: Arc::new(Mutex::new(Vec::new())),
            tray: Arc::new(Mutex::new(None)),
            adb: Arc::new(Mutex::new(None)),
            adb_error: Arc::new(Mutex::new(None)),
            adb_checked: Arc::new(AtomicBool::new(false)),
            frame_intervals_us: Arc::new(Mutex::new(Vec::new())),
            last_publish_us: Arc::new(AtomicI64::new(0)),
            skipped_frames: Arc::new(AtomicI64::new(0)),
            stage_us: Arc::new(Mutex::new([0; 3])),
            stage_max_us: Arc::new(Mutex::new([0; 3])),
            vcam_registered: Arc::new(AtomicBool::new(false)),
            vcam_error: Mutex::new(None),
            vcam_backend: Mutex::new(None),
            vcam_starting: AtomicBool::new(false),
            usb_status: Mutex::new(phonecam_protocol::UsbStatus::default()),
            vcam_op_lock: Mutex::new(()),
            vcam_op_gen: AtomicU64::new(0),
            self_weak: weak.clone(),
            camera_retry: Arc::new(Mutex::new(phonecam_core::CameraRetryTracker::new())),
            camera_retry_generation: Arc::new(AtomicU64::new(0)),
            control_generation: Arc::new(AtomicU64::new(0)),
            video_generation: Arc::new(AtomicU64::new(0)),
            audio_generation: Arc::new(AtomicU64::new(0)),
            audio_sample_rate: AtomicU32::new(48_000),
            audio_out_generation: AtomicU64::new(0),
            spare_buffers: Arc::new(Mutex::new(Vec::new())),
            state_version: Arc::new(AtomicU64::new(1)),
            bytes_in: Arc::new(AtomicU64::new(0)),
            connects: Arc::new(AtomicU32::new(0)),
            active_usb_serial: Mutex::new(None),
            zoom_bits: AtomicU32::new(1.0f32.to_bits()),
            output_mirror: AtomicBool::new(settings.output_mirror),
            output_rotation: AtomicU32::new(settings.output_rotation % 360),
            output_width: AtomicU32::new(settings.output_width),
            output_height: AtomicU32::new(settings.output_height),
            output_follows_stream: AtomicBool::new(settings.output_follows_stream),
            lut_preset: AtomicU8::new(lut_to_u8(settings.lut_preset)),
            lut_strength: AtomicU32::new(lut_strength.to_bits()),
            custom_lut: Mutex::new(loaded_custom_lut),
            has_custom_lut: AtomicBool::new(has_custom_lut),
            vignette_enabled: AtomicBool::new(settings.vignette_enabled),
            ar_opacity: AtomicU8::new(settings.ar_opacity),
            ar_overlay_mode: AtomicU8::new(ar_overlay_to_u8(settings.ar_overlay_mode)),
            calibrating_active: AtomicBool::new(false),
            last_proto_gen: AtomicU64::new(0),
            last_profile_write: AtomicU64::new(0),
            portrait_blur: AtomicBool::new(settings.portrait_blur),
            portrait_blur_intensity: AtomicU32::new(settings.portrait_blur_intensity.to_bits()),
            background_mode: Mutex::new(initial_bg_mode),
            seg_failure_policy: Mutex::new(initial_seg_policy),
            source_bg_image: Mutex::new(loaded_bg_image),
            bg_image_gen: AtomicU64::new(bg_gen),
            auto_framing: AtomicBool::new(settings.auto_framing),
            person_focus: AtomicBool::new(
                settings.person_focus && settings.focus_distance.is_none(),
            ),
            face_exposure: AtomicBool::new(settings.face_exposure),
            auto_framing_reset_gen: AtomicU64::new(0),
            hand_gestures: AtomicBool::new(settings.hand_gestures),
            preview_eco_mode: AtomicBool::new(settings.preview_eco_mode),
            show_zebra_clipping: AtomicBool::new(settings.show_zebra_clipping),
            pending_framing_preset: Mutex::new(Some(settings.preferred_framing_preset)),
            vision: std::sync::OnceLock::new(),
            last_ml_backend: AtomicU8::new(u8::MAX),
            last_bokeh_status: Mutex::new(None),
            ping_nonce_seq: AtomicU64::new(0),
            last_ping_nonce: AtomicU64::new(0),
            last_video_publish_us: AtomicI64::new(0),
            last_video_phone_pts_us: AtomicU64::new(0),
            last_manual_thermal_step_ms: AtomicI64::new(0),
            gesture_action_expires_at_ms: AtomicI64::new(0),
            window_visible: AtomicBool::new(true),
            has_active_toast: AtomicBool::new(false),
            toast_check_needed: AtomicBool::new(false),
            ui_wake_gen: AtomicU64::new(0),
            ui_wake_lock: std::sync::Mutex::new(()),
            ui_wake_cv: std::sync::Condvar::new(),
            stage_totals_atomic: [AtomicI64::new(0), AtomicI64::new(0), AtomicI64::new(0)],
            stage_max_atomic: [AtomicI64::new(0), AtomicI64::new(0), AtomicI64::new(0)],
            frame_interval_count: AtomicUsize::new(0),
            camera_retry_active: AtomicBool::new(false),
            last_downgraded: Mutex::new(None),
            placeholder_published: AtomicBool::new(false),
            usb_connecting: AtomicBool::new(false),
            last_auto_usb_serial: Mutex::new(None),
            tracked_devices: Mutex::new(None),
            track_devices_started: AtomicBool::new(false),
            track_devices_handle: Mutex::new(None),
            track_fallback_logged: AtomicBool::new(false),
            framebus_open_state: Mutex::new(FramebusOpenState::default()),
            forwarding_cache: Mutex::new(None),
        })
    }

    /// 64 lowercase hex chars of `SHA-256(cert_der)` for TLS 1.3 certificate pinning.
    pub fn tls_cert_sha256(&self) -> &str {
        self.tls_identity.cert_sha256()
    }

    /// Publishes `FrameState::Disconnected` placeholder slate to the shared-memory
    /// framebus if a `FrameWriter` is active.
    pub fn publish_disconnected_slate(&self, reason: &str) {
        let mut writer = self.writer.lock();
        if let Some(writer) = writer.as_mut() {
            if writer.publish_placeholder(reason).is_ok() {
                self.placeholder_published.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Updates `window_visible` so preview BGRA conversion & mailbox publishing
    /// are skipped while the desktop window is minimized or hidden in the tray.
    pub fn set_window_visible(&self, visible: bool) {
        let prev = self.window_visible.swap(visible, Ordering::Relaxed);
        if prev != visible {
            if !visible {
                *self.frames.lock() = None;
            }
            self.notify_ui();
        }
    }

    /// Returns whether an active UI toast timer needs expiration polling.
    pub fn has_active_toast(&self) -> bool {
        if self.toast_check_needed.swap(false, Ordering::Relaxed) {
            if let Some(state) = self.state.try_lock() {
                self.sync_cached_settings_from_state(&state);
            } else {
                self.toast_check_needed.store(true, Ordering::Relaxed);
            }
        }
        self.has_active_toast.load(Ordering::Relaxed)
    }

    fn sync_cached_settings_from_state(&self, state: &AppState) {
        self.output_mirror
            .store(state.settings.output_mirror, Ordering::Relaxed);
        self.output_rotation
            .store(state.settings.output_rotation % 360, Ordering::Relaxed);
        self.output_width
            .store(state.settings.output_width, Ordering::Relaxed);
        self.output_height
            .store(state.settings.output_height, Ordering::Relaxed);
        self.output_follows_stream
            .store(state.settings.output_follows_stream, Ordering::Relaxed);
        self.lut_preset
            .store(lut_to_u8(state.settings.lut_preset), Ordering::Relaxed);
        self.lut_strength.store(
            state.settings.lut_strength.clamp(0.0, 1.0).to_bits(),
            Ordering::Relaxed,
        );
        self.portrait_blur
            .store(state.settings.portrait_blur, Ordering::Relaxed);
        self.portrait_blur_intensity.store(
            state.settings.portrait_blur_intensity.to_bits(),
            Ordering::Relaxed,
        );
        self.person_focus.store(
            state.settings.person_focus && state.settings.focus_distance.is_none(),
            Ordering::Relaxed,
        );
        self.face_exposure
            .store(state.settings.face_exposure, Ordering::Relaxed);
        self.auto_framing
            .store(state.settings.auto_framing, Ordering::Relaxed);
        self.hand_gestures
            .store(state.settings.hand_gestures, Ordering::Relaxed);
        self.preview_eco_mode
            .store(state.settings.preview_eco_mode, Ordering::Relaxed);
        self.has_active_toast
            .store(state.toast_expires_at_ms.is_some(), Ordering::Relaxed);
    }

    /// Lazily spawns the dedicated background [`phonecam_media::AsyncVisionPipeline`] once
    /// and returns a shared reference to it. Configured from persisted user settings so
    /// low-end devices start with `CpuOnly` (0% GPU) unless DirectML is explicitly chosen.
    pub fn vision(&self) -> &Arc<phonecam_media::AsyncVisionPipeline> {
        self.vision.get_or_init(|| {
            let (gesture_mode, compute_mode, max_fps, group_framing) = {
                let state = self.state.lock();
                (
                    state.settings.gesture_mode,
                    state.settings.vision_compute_mode,
                    state.settings.vision_max_fps,
                    state.settings.group_framing,
                )
            };
            let cfg = phonecam_media::VisionConfig {
                gesture_mode,
                compute_mode,
                max_fps: max_fps.clamp(5, 60),
                group_framing,
                ..phonecam_media::VisionConfig::default()
            };
            let pipeline = phonecam_media::AsyncVisionPipeline::spawn_with_profile_writer(
                cfg,
                Some(crate::settings::save_gesture_prototypes),
            );
            let saved_bank = crate::settings::load_gesture_prototypes();
            if saved_bank.total_count() > 0 {
                pipeline.set_prototype_bank(saved_bank);
            }
            Arc::new(pipeline)
        })
    }

    /// Publishes the active local ML backend label into `state.ml_status` whenever
    /// it changes (lock-free fast path on the 60 FPS video thread).
    fn sync_ml_status_from_vision(&self, vision: &phonecam_media::AsyncVisionPipeline) {
        let backend = vision.backend_status();
        let code = match backend {
            phonecam_media::MlBackendStatus::OnnxDirectMl => 2,
            phonecam_media::MlBackendStatus::OnnxCpu => 1,
            phonecam_media::MlBackendStatus::FastCpuFallback => 0,
        };
        if self.last_ml_backend.load(Ordering::Relaxed) != code {
            self.last_ml_backend.store(code, Ordering::Relaxed);
            let label = backend.status_label();
            {
                let mut state = self.state.lock();
                state.ml_status = Some(label.to_string());
            }
            self.bump_state_version();
        }
        // Forward the portrait-bokeh honesty label (fallback oval vs segmented)
        // into UI state whenever the vision worker republishes it.
        let snap = vision.latest_results();
        // frame_seq 0 is the pre-first-frame default snapshot (its label is the
        // fallback text); forwarding it would show "segmentation unavailable"
        // before the segmenter was ever attempted.
        if snap.frame_seq == 0 {
            return;
        }
        let bokeh_label = snap.portrait_bokeh_status;
        let mut bokeh_dirty = false;
        {
            let mut last_bokeh = self.last_bokeh_status.lock();
            if *last_bokeh != Some(bokeh_label) {
                *last_bokeh = Some(bokeh_label);
                bokeh_dirty = true;
            }
        }
        let proto_gen_changed = snap.calibrating_gesture.is_none()
            && snap.prototype_generation
                > self
                    .last_proto_gen
                    .fetch_max(snap.prototype_generation, Ordering::AcqRel);
        let backend_changed = {
            let state = self.state.lock();
            state.keypoint_gestures != Some(snap.keypoint_gestures)
                || state.calibration_samples != snap.calibration_samples
        };
        let write_result = snap.profile_write.filter(|&(generation, _)| {
            generation == snap.prototype_generation
                && generation
                    > self
                        .last_profile_write
                        .fetch_max(generation, Ordering::AcqRel)
        });
        let prev_cal = self.calibrating_active.load(Ordering::Relaxed);
        let now_cal = snap.calibrating_gesture.is_some();
        if prev_cal != now_cal {
            self.calibrating_active.store(now_cal, Ordering::Relaxed);
        }
        if bokeh_dirty
            || backend_changed
            || proto_gen_changed
            || prev_cal != now_cal
            || write_result.is_some()
        {
            {
                let mut state = self.state.lock();
                if bokeh_dirty {
                    state.portrait_bokeh_status = Some(bokeh_label.to_string());
                }
                state.prototype_counts = snap.prototype_counts;
                state.keypoint_gestures = Some(snap.keypoint_gestures);
                state.calibration_samples = snap.calibration_samples;
                state.calibrating_gesture = snap.calibrating_gesture;
                if prev_cal && !now_cal && !proto_gen_changed {
                    state.set_toast("Practice incomplete. Previous samples kept.", 2200);
                } else if let Some((_, saved)) = write_result {
                    state.set_toast(
                        if saved {
                            "Gesture profile saved"
                        } else {
                            "Could not save gesture samples. Check disk space."
                        },
                        2_200,
                    );
                }
            }
            self.bump_state_version();
        }
    }

    /// Updates `preview_enabled` atomically and clears any queued preview frame when turned off.
    pub fn set_preview_enabled(&self, enabled: bool) {
        self.preview_enabled.store(enabled, Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.preview_enabled = enabled;
        }
        if !enabled {
            *self.frames.lock() = None;
        }
        self.bump_state_version();
    }

    /// Synchronizes mirror/rotation onto settings, the active `FrameWriter`, and the desktop preview.
    ///
    /// Per protocol §8, mirror and rotation are local desktop display transforms;
    /// they do not affect what the phone captures or encodes, and avoiding network traffic
    /// here allows rapid rotation toggling (0°/90°/180°/270°) without stalling video frames.
    pub fn sync_output_transform(&self, mirror: bool, rotation: u32) {
        let normalized_rot = rotation % 360;
        self.output_mirror.store(mirror, Ordering::Relaxed);
        self.output_rotation
            .store(normalized_rot, Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.output_mirror = mirror;
            state.settings.output_rotation = normalized_rot;
            let _ = crate::settings::save(&state.settings);
        }
        if let Some(writer) = self.writer.lock().as_mut() {
            writer.set_transform(mirror, normalized_rot);
        }
        self.broadcast_state();
    }

    /// Increments the state mutation version counter.
    pub fn bump_state_version(&self) {
        if let Some(state) = self.state.try_lock() {
            self.sync_cached_settings_from_state(&state);
            self.toast_check_needed.store(false, Ordering::Relaxed);
        } else {
            self.toast_check_needed.store(true, Ordering::Relaxed);
        }
        self.state_version.fetch_add(1, Ordering::SeqCst);
        self.notify_ui();
    }

    /// Wakes the UI pump's watcher after a state or frame publish.
    ///
    /// Producers stay lock-free with respect to `state`: the generation bump
    /// is a single atomic, and the condvar lock is held only for the notify
    /// itself, never while holding `state` or `frames`.
    fn notify_ui(&self) {
        self.ui_wake_gen.fetch_add(1, Ordering::SeqCst);
        let _guard = self
            .ui_wake_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.ui_wake_cv.notify_all();
    }

    /// Blocks until a producer calls `notify_ui` or `timeout` elapses.
    ///
    /// Returns `true` when a notification arrived, `false` on timeout.
    /// Spurious condvar wakeups are absorbed, so callers can simply re-check
    /// their own state after a `true` return and retry after `false`.
    pub fn wait_ui_wake(&self, timeout: std::time::Duration) -> bool {
        let observed = self.ui_wake_gen.load(Ordering::SeqCst);
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = self
            .ui_wake_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if self.ui_wake_gen.load(Ordering::SeqCst) != observed {
                return true;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next_guard, result) = self
                .ui_wake_cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next_guard;
            if result.timed_out() && self.ui_wake_gen.load(Ordering::SeqCst) == observed {
                return false;
            }
        }
    }

    /// Returns a consumed preview buffer back to the recycling pool.
    pub fn return_buffer(&self, mut buffer: Vec<u8>) {
        buffer.clear();
        let mut pool = self.spare_buffers.lock();
        if pool.len() < 4 {
            pool.push(buffer);
        }
    }

    /// Takes a recycled buffer from the pool if available.
    pub fn take_spare_buffer(&self, min_capacity: usize) -> Option<Vec<u8>> {
        let mut pool = self.spare_buffers.lock();
        if let Some(pos) = pool.iter().position(|b| b.capacity() >= min_capacity) {
            Some(pool.swap_remove(pos))
        } else {
            pool.pop()
        }
    }

    /// Generates the comprehensive diagnostics report covering desktop, listeners,
    /// device/cameras, video/output settings, framebus metrics, ADB/USB, VCam, and log tail.
    pub fn generate_diagnostics_report(&self) -> String {
        self.sync_stage_stats();
        let state = self.state.lock().clone();
        let port = self.port.load(Ordering::Relaxed);
        let addresses = local_ipv4_addresses();
        let stage_us = *self.stage_us.lock();
        let stage_max_us = *self.stage_max_us.lock();
        let skipped = self.skipped_frames.load(Ordering::Relaxed);
        let bytes_in = self.bytes_in.load(Ordering::Relaxed);
        let connects = self.connects.load(Ordering::Relaxed);
        let usb_active = self.session.transport.lock().as_str() == "usb";
        let active_serial = self.active_usb_serial.lock().clone();
        let adb_path = self
            .adb
            .lock()
            .as_ref()
            .map(|a| a.path().display().to_string());
        let adb_error = self.adb_error.lock().clone();
        let bus_metrics = self.writer.lock().as_ref().map(|w| {
            (
                w.width(),
                w.height(),
                w.reader_count(),
                w.frame_index(),
                w.last_mean_luma(),
                w.is_flicker_reported(),
            )
        });

        let mut report = String::new();
        report.push_str("CamWisp Diagnostics\n\n");

        report.push_str("Desktop:\n");
        report.push_str(&format!(
            "  {} ({})\n",
            windows_os_name(),
            std::env::consts::ARCH
        ));
        report.push_str(&format!("  App Version: {}\n", env!("CARGO_PKG_VERSION")));
        report.push_str(&format!("  Log level: {:?}\n\n", state.settings.log_level));

        report.push_str("Service Listeners:\n");
        report.push_str(&format!("  Control/Video: 0.0.0.0:{port}\n"));
        report.push_str(&format!("  Discovery: UDP 0.0.0.0:{DISCOVERY_PORT}\n"));
        if addresses.is_empty() {
            report.push_str("  Local IPv4: (none)\n\n");
        } else {
            report.push_str(&format!("  Local IPv4: {}\n\n", addresses.join(", ")));
        }

        report.push_str("Device:\n");
        let device = state.core.as_ref().and_then(|c| c.device.as_ref());
        let device_name = device.map(|d| d.name.as_str()).unwrap_or("");
        report.push_str(&format!(
            "  {}\n",
            if device_name.is_empty() {
                "(none)"
            } else {
                device_name
            }
        ));
        if let Some(dev) = device {
            if !dev.model.is_empty() {
                report.push_str(&format!("  Model: {}\n", dev.model));
            }
            if !dev.device_id.is_empty() {
                report.push_str(&format!("  ID: {}\n", dev.device_id));
            }
            if dev.android_version > 0 {
                report.push_str(&format!("  Android API {}\n", dev.android_version));
            }
        }
        if let Some(caps) = &state.capabilities {
            report.push_str(&format!(
                "  Phone app version: {}\n",
                if caps.device.app_version.is_empty() {
                    "unknown"
                } else {
                    &caps.device.app_version
                }
            ));
            report.push_str(&format!("  Cameras ({}):\n", caps.cameras.len()));
            for cam in &caps.cameras {
                let res_preview = if cam.resolutions.is_empty() {
                    "none".to_string()
                } else {
                    cam.resolutions
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let fps_preview = cam
                    .fps
                    .iter()
                    .map(|f| f.to_string())
                    .collect::<Vec<_>>()
                    .join("/");
                report.push_str(&format!(
                    "    - {} ({}) res=[{}] fps=[{}] torch={} focus={} zoom={} ({:.1}..{:.1}x) orient={}deg\n",
                    cam.id,
                    cam.facing.as_str(),
                    res_preview,
                    fps_preview,
                    cam.torch,
                    cam.focus,
                    cam.zoom,
                    cam.min_zoom,
                    cam.max_zoom,
                    cam.orientation_degrees
                ));
            }
        }
        report.push('\n');

        report.push_str("Connection:\n");
        let transport_str = state
            .core
            .as_ref()
            .map(|c| c.transport.as_str())
            .unwrap_or("none");
        let phase_str = state
            .core
            .as_ref()
            .map(|c| c.phase.as_str())
            .unwrap_or("idle");
        report.push_str(&format!("  {} ({})\n", transport_str, phase_str));
        report.push_str(&format!(
            "  USB tunnel: {}\n",
            if usb_active { "active" } else { "inactive" }
        ));
        report.push_str(&format!(
            "  Bytes received: {} | Handshakes: {}\n\n",
            bytes_in, connects
        ));

        report.push_str("Video:\n");
        if let Some(phone) = state.core.as_ref().and_then(|c| c.phone.as_ref()) {
            let res = if phone.actual_resolution.is_empty() {
                "unknown"
            } else {
                &phone.actual_resolution
            };
            report.push_str(&format!("  {}\n", res));
            report.push_str(&format!("  {} FPS\n", phone.actual_fps));
            report.push_str(&format!(
                "  Phone camera={} torch={} zoom={:.2}x battery={}%{}\n",
                phone.camera,
                phone.torch,
                phone.zoom,
                phone.battery,
                if phone.charging { " (charging)" } else { "" }
            ));
        }
        let is_streaming = state
            .core
            .as_ref()
            .map(|c| c.phase == StreamPhase::Streaming)
            .unwrap_or(false);
        let stats_opt = state.core.as_ref().map(|c| &c.stats);
        let bitrate = stats_opt.map(|s| s.bitrate).unwrap_or(0);
        if is_streaming && bitrate > 0 {
            report.push_str(&format!("  {}\n", human_bitrate(bitrate)));
        } else {
            report.push_str("  (none)\n");
        }
        let configured_fps = if state.settings.fps == 0 {
            "Auto".to_string()
        } else {
            format!("{} FPS", state.settings.fps)
        };
        report.push_str(&format!(
            "  Target: camera={} res={} fps={} bitrate={} quality={:?}\n",
            state.settings.camera,
            state.settings.resolution,
            configured_fps,
            human_bitrate(state.settings.bitrate),
            state.settings.quality_mode
        ));
        let out_size = if state.settings.output_follows_stream {
            "follow stream".to_string()
        } else {
            format!(
                "{}x{}",
                state.settings.output_width, state.settings.output_height
            )
        };
        report.push_str(&format!(
            "  Output: {} mirror={} rotation={}deg preview={}\n\n",
            out_size,
            state.settings.output_mirror,
            state.settings.output_rotation,
            state.settings.preview_enabled
        ));

        report.push_str("Decoder:\n");
        report.push_str("  OpenH264\n");
        if let Some((w, h)) = state.frame_size {
            report.push_str(&format!("  Decoded frame size: {}x{}\n", w, h));
        }
        if let Some(s) = stats_opt {
            report.push_str(&format!(
                "  Throughput: {:.1} FPS | decoded={} | quality={} | queue={}\n",
                s.fps, s.decoded_frames, s.quality, s.decode_queue_depth
            ));
        }
        report.push_str(&format!(
            "  Stage totals (us) [read, decode, publish]: {:?} (max: {:?})\n\n",
            stage_us, stage_max_us
        ));

        report.push_str("Frame Bus:\n");
        if let Some((w, h, readers, index, luma, flicker)) = bus_metrics {
            let luma_str = luma
                .map(|v| v.to_string())
                .unwrap_or_else(|| "none".to_string());
            report.push_str(&format!(
                "  {}x{} | consumers={} | frame_index={} | mean_luma={} | flicker={} | skipped={}\n\n",
                w, h, readers, index, luma_str, flicker, skipped
            ));
        } else {
            report.push_str(&format!("  (not open) | skipped={}\n\n", skipped));
        }

        report.push_str("ADB / USB:\n");
        report.push_str(&format!(
            "  ADB path: {}\n",
            adb_path.as_deref().unwrap_or("(not found)")
        ));
        if let Some(err) = adb_error {
            report.push_str(&format!("  ADB error: {}\n", err));
        }
        if let Some(usb) = state.core.as_ref().map(|c| &c.usb) {
            report.push_str(&format!(
                "  Available={} | Authorized={} | Reverse forwarding={} | Selected={}\n",
                usb.adb_available,
                usb.authorized,
                usb.forwarding,
                active_serial.as_deref().unwrap_or("auto")
            ));
            if usb.devices.is_empty() {
                report.push_str("  Attached devices: (none)\n");
            } else {
                for dev in &usb.devices {
                    report.push_str(&format!(
                        "    - {} ({}) [{}]\n",
                        dev.model, dev.serial, dev.state
                    ));
                }
            }
        }
        report.push('\n');

        report.push_str("Virtual Camera:\n");
        let vcam_reg = self.vcam_registered.load(Ordering::Relaxed);
        report.push_str(&format!(
            "  {}\n",
            if vcam_reg {
                "Installed"
            } else {
                "Not installed"
            }
        ));
        let vcam_state = if self.vcam_enabled.load(Ordering::Relaxed) {
            "running"
        } else {
            "stopped"
        };
        let consumers = bus_metrics.map(|m| m.2).unwrap_or(0);
        report.push_str(&format!("  {} (consumers: {})\n\n", vcam_state, consumers));

        report.push_str("Latency:\n");
        let latency = stats_opt.map(|s| s.latency_ms).unwrap_or(-1.0);
        if is_streaming && latency >= 0.0 {
            report.push_str(&format!("  {} ms\n\n", latency as i32));
        } else {
            report.push_str("  (none)\n\n");
        }

        report.push_str("Dropped Frames:\n");
        if is_streaming {
            let dropped_pct = stats_opt.map(|s| s.dropped_percent).unwrap_or(0.0);
            report.push_str(&format!("  {:.1}%\n\n", dropped_pct));
        } else {
            report.push_str("  (none)\n\n");
        }

        if let Some(err) = state.core.as_ref().and_then(|c| c.error.as_ref()) {
            report.push_str(&format!("Last Error:\n  {}: {}\n\n", err.code, err.message));
        }

        let log_start = state.logs.len().saturating_sub(200);
        let tail = &state.logs[log_start..];
        report.push_str(&format!("Logs (last {}):\n", tail.len()));
        for entry in tail {
            report.push_str(&format!(
                "  {} {:?} [{}] {}\n",
                phonecam_ui::views::state::format_log_time(entry.ts_ms),
                entry.level,
                entry.source.label(),
                entry.message
            ));
        }

        report
    }

    /// Exports diagnostics report to `%APPDATA%\\PhoneCam\\diagnostics.txt` or a custom path.
    pub fn export_diagnostics(
        &self,
        custom_path: Option<&std::path::Path>,
    ) -> Result<std::path::PathBuf, std::io::Error> {
        let path = match custom_path {
            Some(p) => p.to_path_buf(),
            None => dirs::data_dir()
                .unwrap_or_else(|| {
                    std::path::PathBuf::from(
                        std::env::var("APPDATA").unwrap_or_else(|_| ".".into()),
                    )
                })
                .join("PhoneCam")
                .join("diagnostics.txt"),
        };

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let report = self.generate_diagnostics_report();
        std::fs::write(&path, report)?;
        Ok(path)
    }

    /// Starts every background thread on the protocol's port.
    ///
    /// `PHONECAM_PORT` overrides it, so this build can run beside an installed
    /// copy. Without that, a developer machine running the original desktop app
    /// holds 48721 through its own `phonecam-core.exe` and every test here fails
    /// with a message about a second copy of *this* app, which is not what
    /// happened.
    pub fn start(self: &Arc<Self>) -> Option<u16> {
        // Seed honest default ML status label without eagerly spawning `phonecam-vision` or
        // allocating its ~770 KB ring buffer while all vision/FX toggles are OFF.
        {
            let mut state = self.state.lock();
            if state.ml_status.is_none() {
                state.ml_status = Some(
                    match state.settings.vision_compute_mode {
                        phonecam_media::VisionComputeMode::PureRustOnly => {
                            phonecam_media::MlBackendStatus::FastCpuFallback.status_label()
                        }
                        phonecam_media::VisionComputeMode::CpuOnly => {
                            "Idle (ONNX CPU ready · 0% GPU)"
                        }
                        phonecam_media::VisionComputeMode::AutoDirectMl => "Idle (DirectML ready)",
                    }
                    .to_string(),
                );
            }
        }
        let port = std::env::var("PHONECAM_PORT")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(SERVICE_PORT);
        self.start_on(port)
    }

    /// Starts on a specific port.
    ///
    /// The port is a parameter because a test suite runs several runtimes at
    /// once: without it, every test after the first finds 48721 taken and fails
    /// with a message about a second copy of the app, which is not what went
    /// wrong. It is also what lets a developer run this build beside an
    /// installed copy.
    pub fn start_on(self: &Arc<Self>, port: u16) -> Option<u16> {
        let listener = match Listener::bind(port) {
            Ok(listener) => listener,
            Err(error) => {
                // Logged once, here: the caller reports the same failure to the
                // UI, and writing it twice made the log look like two problems.
                crate::logging::append_file_line(
                    LogLevel::Error,
                    LogSource::Core,
                    &format!("port_unavailable: {error}"),
                );
                return None;
            }
        };
        let port = listener.port();
        self.port.store(port as i64, Ordering::Relaxed);

        self.spawn_phone_listener(listener);
        self.spawn_discovery();
        self.spawn_stats();
        Some(port)
    }

    /// Isolated handshake tests: no LAN discovery, device polling or frame pump.
    #[doc(hidden)]
    pub fn start_loopback_for_test(self: &Arc<Self>) -> Option<u16> {
        let listener = Listener::loopback().ok()?;
        let port = listener.port();
        self.port.store(port as i64, Ordering::Relaxed);
        self.spawn_phone_listener(listener);
        Some(port)
    }

    fn spawn_phone_listener(self: &Arc<Self>, listener: Listener) {
        let runtime = self.clone();
        let active_conns = self.input_slots.clone();

        std::thread::spawn(move || {
            while runtime.running.load(Ordering::Relaxed) {
                let Some(conn) = listener.accept() else {
                    if !runtime.running.load(Ordering::Relaxed) {
                        break;
                    }
                    continue;
                };
                if !reserve_phone_slot(&active_conns) {
                    tracing::warn!(
                        "connection limit reached ({MAX_PHONE_CONNECTIONS}); rejecting socket"
                    );
                    conn.close();
                    continue;
                }
                let runtime = runtime.clone();
                let active_conns = active_conns.clone();
                std::thread::spawn(move || {
                    struct ConnSlot(Arc<std::sync::atomic::AtomicUsize>);
                    impl Drop for ConnSlot {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    let _slot = ConnSlot(active_conns);
                    let Ok(tls_conn) = conn.into_tls_server(runtime.tls_server_config.clone())
                    else {
                        return;
                    };
                    runtime.handle_connection(tls_conn);
                });
            }
        });
    }

    /// One accepted connection: authenticate, then run its channel.
    fn handle_connection(self: Arc<Self>, conn: Connection) {
        conn.set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .ok();

        let outcome = {
            let auth = Authenticator {
                pairing: &self.pairing,
                registry: &self.registry,
                session: &self.session,
                server_id: &self.server_id,
                server_name: &self.server_name,
                now_ms: now_ms(),
            };
            auth.authenticate_with_tls(&conn, false, Some(self.tls_cert_sha256()))
        };

        if !outcome.ok {
            if outcome.nonce_advanced {
                let registry = self.registry.lock();
                persist_registry(&registry);
            }
            tracing::info!("handshake refused: {}", outcome.error);
            self.log_info(&format!("connection refused: {}", outcome.error));
            conn.close();
            return;
        }

        if outcome.approval_pending {
            if outcome.nonce_advanced {
                let registry = self.registry.lock();
                persist_registry(&registry);
            }
            // The prompt is up; the phone waits on this socket for a decision.
            self.set_pairing_prompt_with_name(&outcome.device_id, Some(&outcome.device_name));
            self.wait_for_approval(&conn, &outcome.device_id);
            conn.close();
            return;
        }

        // A phone that authenticates owns the session.
        *self.session.device_id.lock() = outcome.device_id.clone();
        *self.session.device_name.lock() = outcome.device_name.clone();
        *self.session.transport.lock() = if conn.is_loopback() { "usb" } else { "lan" }.into();
        self.connects.fetch_add(1, Ordering::Relaxed);
        {
            let mut registry = self.registry.lock();
            match registry
                .iter_mut()
                .find(|r| r.device_id == outcome.device_id)
            {
                Some(record) => record.last_seen_ms = now_ms(),
                None => registry.push(DeviceRecord::new(&outcome.device_id, "", now_ms())),
            }
            persist_registry(&registry);
        }
        {
            let mut state = self.state.lock();
            state.settings.last_device_id = Some(outcome.device_id.clone());
            let _ = crate::settings::save(&state.settings);
        }
        self.log_info(&format!("{} connected", outcome.device_name));
        self.disarm_pairing();

        match outcome.role {
            phonecam_protocol::ChannelRole::Video => self.run_video(conn),
            phonecam_protocol::ChannelRole::Control => self.run_control(conn),
            phonecam_protocol::ChannelRole::Audio => self.run_audio(conn),
        }
    }

    /// Holds the pending socket open while a human decides, then delivers.
    fn wait_for_approval(self: &Arc<Self>, conn: &Connection, device_id: &str) {
        conn.set_read_timeout(Some(std::time::Duration::from_millis(1000)))
            .ok();
        let deadline = now_ms() + phonecam_core::session::APPROVAL_WAIT_MS;

        while now_ms() < deadline && self.running.load(Ordering::Relaxed) {
            if let Some(token) = self.pairing.lock().approved_token_for(device_id, now_ms()) {
                if let Some(bytes) = control_frame(&DesktopToPhone::PairApproved { token }) {
                    conn.write_all(&bytes);
                }
                self.log_info("pairing approved");
                self.set_notice(
                    FailureCode::PairOk,
                    vec![("name".into(), "This phone".into())],
                    "pair-ok",
                );
                return;
            }
            if !self.pairing.lock().has_pending_request(device_id) {
                // Denied: the pending request is gone and no token was armed.
                if let Some(bytes) = control_frame(&DesktopToPhone::PairDenied {
                    reason: "declined_on_desktop".into(),
                }) {
                    conn.write_all(&bytes);
                }
                self.log_info("pairing declined on this PC");
                self.clear_pairing_prompt();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }

        // Timed out: the phone stopped waiting.
        self.pairing.lock().take_pending_request(device_id);
        self.clear_pairing_prompt();
        self.log_info("the approval request expired");
    }

    /// The control channel: JSON messages, one per frame.
    fn run_control(self: &Arc<Self>, conn: Connection) {
        let control_gen = self.control_generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Fast polling read timeout: checks flush_pending every 50ms so UI commands dispatch instantly.
        conn.set_read_timeout(Some(std::time::Duration::from_millis(50)))
            .ok();

        // Tell the phone who we are before anything else.
        if let Some(bytes) = control_frame(&DesktopToPhone::Welcome {
            protocol: phonecam_protocol::PROTOCOL_VERSION,
            server_version: env!("CARGO_PKG_VERSION").into(),
            server_name: self.server_name.clone(),
        }) {
            conn.write_all(&bytes);
        }
        *self.session.phase.lock() = StreamPhase::Connected;
        self.disarm_pairing();
        self.broadcast_state();

        // Stream auto-resume on reconnect (upstream commit 220c3af) or auto-start
        // when `settings.auto_start_stream` is enabled on connect:
        let auto_start_env = std::env::var("PHONECAM_AUTO_START")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let (auto_connect_usb, auto_start_stream) = {
            let s = self.state.lock();
            (s.settings.auto_connect_usb, s.settings.auto_start_stream)
        };
        if self.session.stream_wanted.load(Ordering::Relaxed)
            || (conn.is_loopback() && self.active_usb_serial.lock().is_some() && auto_connect_usb)
            || auto_start_stream
            || auto_start_env
        {
            self.log_info(
                "auto-starting stream on connection (reconnect, auto-start, or USB auto-connect active)",
            );
            tracing::info!(
                "auto-starting stream on connection (reconnect, auto-start, or USB auto-connect active)"
            );
            self.start_stream();
        }

        loop {
            if !self.running.load(Ordering::Relaxed) {
                break;
            }
            if self.control_generation.load(Ordering::SeqCst) != control_gen {
                tracing::info!(
                    "newer control connection active; gracefully stopping stale control loop"
                );
                return;
            }

            // Commands queued by the UI and the stats thread go out here, on the
            // thread that owns the socket.
            self.flush_pending(&conn);

            // An idle read is not a closed channel. A phone sends nothing for
            // long stretches, and treating the timeout as a disconnect tore down
            // healthy sessions about once a second.
            let payload = match phonecam_core::session::read_control_frame(&conn) {
                phonecam_core::session::FramedRead::Frame(payload) => payload,
                phonecam_core::session::FramedRead::Idle => continue,
                phonecam_core::session::FramedRead::Closed => break,
            };
            self.bytes_in
                .fetch_add(4 + payload.len() as u64, Ordering::Relaxed);
            let Some(message) = phonecam_core::session::parse_phone_message(&payload) else {
                continue;
            };

            match message {
                PhoneToDesktop::Hello {
                    device_id,
                    device_name,
                    model,
                    android_version,
                    ..
                } => {
                    if !device_id.is_empty() {
                        *self.session.device_id.lock() = device_id;
                    }
                    if !device_name.is_empty() {
                        *self.session.device_name.lock() = device_name;
                    }
                    *self.session.device_model.lock() = model;
                    self.session
                        .android_version
                        .store(android_version as i64, Ordering::Relaxed);
                    self.broadcast_state();
                }
                PhoneToDesktop::Capabilities { device, cameras } => {
                    let capabilities = CapabilitiesPayload { device, cameras };
                    {
                        let mut state = self.state.lock();
                        state.capabilities = Some(capabilities);
                    }
                    self.broadcast_state();
                }
                PhoneToDesktop::State(phone_state) => {
                    let streaming = phone_state.streaming;
                    let phone_orientation = phone_state.orientation;
                    if let Some(rate) = phone_state.audio_sample_rate.filter(|&r| r > 0) {
                        let prev = self.audio_sample_rate.swap(rate, Ordering::Relaxed);
                        if prev != rate {
                            self.audio_out_generation.fetch_add(1, Ordering::Release);
                        }
                    }
                    // The phone naming the rung that was asked for is the
                    // confirmation that lets the ladder act again. Announcing at
                    // the request would name a rung the phone is not using.
                    if let Some(rung) = phonecam_core::adaptive_quality::QualityRung::for_stream(
                        &phone_state.actual_resolution,
                        phone_state.actual_fps,
                    ) {
                        self.quality.lock().confirm(rung);
                    }
                    self.reconcile_video_downgrade(&phone_state);
                    *self.session.phone_thermal.lock() = phone_state.thermal;
                    *self.session.phone_state.lock() = Some(phone_state);
                    // The phase rules live in the core and are unit tested there.
                    let next = phase_after_phone_state(self.session.phase(), streaming);
                    *self.session.phase.lock() = next;

                    let mut applied_auto_rotate = false;
                    if let Some(deg) = phone_orientation {
                        let (should_rotate, mirror, cur_rot) = {
                            let s = self.state.lock();
                            (
                                s.settings.auto_rotate,
                                s.settings.output_mirror,
                                s.settings.output_rotation % 360,
                            )
                        };
                        let target_rot = deg % 360;
                        if should_rotate
                            && matches!(target_rot, 0 | 90 | 180 | 270)
                            && target_rot != cur_rot
                        {
                            self.sync_output_transform(mirror, target_rot);
                            applied_auto_rotate = true;
                        }
                    }
                    if !applied_auto_rotate {
                        self.broadcast_state();
                    }
                }
                PhoneToDesktop::Stats(stats) => {
                    self.session
                        .phone_encoded_frames
                        .store(stats.encoded_frames as i64, Ordering::Relaxed);
                    let permille = (stats.dropped.max(0.0) * 10.0).round() as i64;
                    self.session
                        .phone_dropped_permille
                        .store(permille, Ordering::Relaxed);
                    *self.session.phone_thermal.lock() = stats.thermal;
                    let mut state = self.state.lock();
                    state.phone_stats = Some(stats);
                }
                PhoneToDesktop::Pong { client_nonce } => {
                    let expected = self.last_ping_nonce.load(Ordering::Acquire);
                    if expected != 0 && client_nonce == expected {
                        let sent = self.session.ping_sent_at_us.swap(0, Ordering::AcqRel);
                        if sent != 0 {
                            let sample_us = now_us().saturating_sub(sent).max(1);
                            let prev = self.session.rtt_us.load(Ordering::Relaxed);
                            let smoothed = if prev <= 0 {
                                sample_us
                            } else {
                                ((0.25 * sample_us as f64) + (0.75 * prev as f64)).round() as i64
                            };
                            self.session
                                .rtt_us
                                .store(smoothed.max(1), Ordering::Relaxed);
                        }
                    }
                }
                PhoneToDesktop::PairToken { .. } => {
                    // The phone already has its token; nothing to do here.
                }
                PhoneToDesktop::Error { code, message } => {
                    if self.is_camera_start_failure(&code, &message)
                        && self.session.stream_wanted.load(Ordering::Relaxed)
                    {
                        if self.retry_camera_start(&code, &message) {
                            continue;
                        }
                    }
                    self.log_error(&code, &message);
                }
            }
        }

        // Teardown: only clear session if this was the latest active control connection.
        if self.control_generation.load(Ordering::SeqCst) == control_gen {
            self.session.note_control_closed();
            self.broadcast_state();
            tracing::info!("control channel closed");
        } else {
            tracing::info!("stale control channel closed; keeping newer connection active");
        }
    }

    /// The video channel: H.264 packets in, decoded frames out.
    fn run_video(self: &Arc<Self>, conn: Connection) {
        elevate_video_thread_priority();
        conn.tune_for_low_latency_video();
        let video_gen = self.video_generation.fetch_add(1, Ordering::SeqCst) + 1;
        conn.set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .ok();
        let conn = Arc::new(conn);
        self.session.note_video_channel_opened();
        self.session.live_frame_seen.store(false, Ordering::Relaxed);
        self.broadcast_state();

        let mut decoder = match H264Decoder::new() {
            Ok(decoder) => decoder,
            Err(error) => {
                self.log_error("decoder_failed", &format!("{error}"));
                return;
            }
        };
        let mut stats_window = StatsWindow::new(now_us());
        let mut decoded: u64 = 0;
        let mut dropped: u64 = 0;
        let mut saw_keyframe = false;
        let mut consecutive_decode_errors: u32 = 0;
        let mut scratch = PublishScratch::default();
        if let Some(vision) = self.vision.get() {
            vision.reset();
        }

        // Decoupled ultra-low-latency TCP ingest pipeline:
        // A dedicated reader thread drains the socket into a tight bounded queue (depth 3)
        // using a 4-buffer pool, keeping worst-case ingest buffering minimal while
        // eliminating socket stalls when decode or effects run.
        let (packet_tx, packet_rx) = sync_channel::<IngestPacket>(3);
        let (buf_return_tx, buf_return_rx) = sync_channel::<Vec<u8>>(4);
        for _ in 0..4 {
            let _ = buf_return_tx.send(Vec::with_capacity(VIDEO_INGEST_BUF_CAPACITY));
        }
        let decode_queue_len = Arc::new(AtomicI64::new(0));

        let reader_handle = {
            let this = Arc::clone(self);
            let reader_conn = Arc::clone(&conn);
            let q_len = Arc::clone(&decode_queue_len);
            std::thread::Builder::new()
                .name("phonecam-video-rx".to_string())
                .spawn(move || {
                    elevate_video_thread_priority();
                    while this.running.load(Ordering::Relaxed)
                        && this.video_generation.load(Ordering::SeqCst) == video_gen
                    {
                        let mut packet_buf = buf_return_rx
                            .try_recv()
                            .unwrap_or_else(|_| Vec::with_capacity(VIDEO_INGEST_BUF_CAPACITY));
                        let read_started = now_us();
                        let Some((flags, pts, total_len)) =
                            read_video_packet_into(&reader_conn, &mut packet_buf)
                        else {
                            if reader_conn.is_closed() {
                                break;
                            }
                            continue;
                        };
                        this.bytes_in
                            .fetch_add(4 + total_len as u64, Ordering::Relaxed);

                        let read_us = now_us() - read_started;
                        this.note_stage(0, read_us);

                        q_len.fetch_add(1, Ordering::Relaxed);
                        if packet_tx
                            .send(IngestPacket {
                                flags,
                                pts,
                                total_len,
                                buf: packet_buf,
                            })
                            .is_err()
                        {
                            q_len.fetch_sub(1, Ordering::Relaxed);
                            break;
                        }
                    }
                    reader_conn.close();
                })
        };

        // Pre-allocated lookahead queue (capacity 4) for zero-allocation catch-up when
        // a newer keyframe is already queued behind stale GOP frames.
        let mut pending_packets: VecDeque<IngestPacket> = VecDeque::with_capacity(4);

        loop {
            if !self.running.load(Ordering::Relaxed) {
                break;
            }
            if self.video_generation.load(Ordering::SeqCst) != video_gen {
                tracing::info!(
                    "newer video connection active; gracefully stopping stale video loop"
                );
                break;
            }

            while let Ok(next) = packet_rx.try_recv() {
                pending_packets.push_back(next);
            }

            if pending_packets.is_empty() {
                match packet_rx.recv_timeout(std::time::Duration::from_millis(200)) {
                    Ok(pkt) => {
                        pending_packets.push_back(pkt);
                        while let Ok(next) = packet_rx.try_recv() {
                            pending_packets.push_back(next);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if conn.is_closed() {
                            break;
                        }
                        if stats_window.elapsed_us(now_us()) >= 1_000_000 {
                            let mut stats = stats_window.take(
                                now_us(),
                                self.session.rtt_us.load(Ordering::Relaxed),
                                decoded,
                                dropped,
                            );
                            stats.decode_queue_depth =
                                decode_queue_len.load(Ordering::Relaxed).max(0);
                            *self.session.stats.lock() = stats;
                            self.sync_stage_stats();
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        break;
                    }
                }
            }

            // Zero-latency catch-up: if a newer keyframe is already waiting in the queue,
            // skip stale GOP frames ahead of it while preserving any SPS/PPS codec config.
            if pending_packets.len() > 1 {
                if let Some(latest_kf) = latest_keyframe_index(&pending_packets) {
                    if latest_kf > 0 {
                        for _ in 0..latest_kf {
                            if let Some(stale) = pending_packets.pop_front() {
                                decode_queue_len.fetch_sub(1, Ordering::Relaxed);
                                if stale.flags.is_codec_config() {
                                    let cfg_payload =
                                        &stale.buf[VIDEO_HEADER_SIZE..stale.total_len];
                                    apply_codec_config_packet(
                                        &mut decoder,
                                        cfg_payload,
                                        &mut saw_keyframe,
                                        &mut consecutive_decode_errors,
                                    );
                                } else {
                                    self.skipped_frames.fetch_add(1, Ordering::Relaxed);
                                }
                                let mut buf = stale.buf;
                                buf.clear();
                                let _ = buf_return_tx.try_send(buf);
                            }
                        }
                    }
                }
            }

            let Some(packet) = pending_packets.pop_front() else {
                continue;
            };
            decode_queue_len.fetch_sub(1, Ordering::Relaxed);

            let payload = &packet.buf[VIDEO_HEADER_SIZE..packet.total_len];

            if packet.flags.is_codec_config() {
                apply_codec_config_packet(
                    &mut decoder,
                    payload,
                    &mut saw_keyframe,
                    &mut consecutive_decode_errors,
                );
                let mut buf = packet.buf;
                buf.clear();
                let _ = buf_return_tx.try_send(buf);
                continue;
            }
            if packet.flags.is_keyframe() {
                saw_keyframe = true;
                consecutive_decode_errors = 0;
            }
            if !saw_keyframe {
                // Nothing decodes before a keyframe, and feeding a delta first
                // only makes the decoder log an error.
                let mut buf = packet.buf;
                buf.clear();
                let _ = buf_return_tx.try_send(buf);
                continue;
            }

            stats_window.note_frame(payload.len());

            let decode_started = now_us();
            let pts_us = packet.pts.max(0) as u64;
            let decoded_result = decoder.decode_and_process(payload, pts_us, |planes, p_pts| {
                self.note_stage(1, now_us() - decode_started);
                let publish_started = now_us();
                scratch.commit = None;
                self.publish_planes(planes, p_pts, &mut scratch);
                if self.video_generation.load(Ordering::SeqCst) == video_gen {
                    let ok = matches!(scratch.commit, Some(Ok(())));
                    if ok {
                        self.last_video_publish_us
                            .store(now_us(), Ordering::Relaxed);
                        self.last_video_phone_pts_us.store(p_pts, Ordering::Relaxed);
                    }
                    self.session.note_output(ok);
                    self.state.lock().preview_without_output = !ok;
                }
                self.note_stage(2, now_us() - publish_started);
            });

            // Return buffer to pool for reuse
            let mut buf = packet.buf;
            buf.clear();
            let _ = buf_return_tx.try_send(buf);

            match decoded_result {
                Ok(()) => {
                    consecutive_decode_errors = 0;
                    decoded += 1;
                    self.last_frame_at_ms.store(now_ms(), Ordering::Relaxed);
                    if self.camera_retry_active.swap(false, Ordering::Relaxed) {
                        self.camera_retry.lock().reset();
                        self.camera_retry_generation.fetch_add(1, Ordering::SeqCst);
                    }
                }
                Err(DecodeError::NoPicture) => {
                    self.note_stage(1, now_us() - decode_started);
                }
                Err(error) => {
                    tracing::warn!("decode error: {error}");
                    self.note_stage(1, now_us() - decode_started);
                    dropped += 1;
                    consecutive_decode_errors += 1;
                    if consecutive_decode_errors >= 3 {
                        self.session
                            .decode_struggling
                            .store(true, Ordering::Relaxed);
                        saw_keyframe = false;
                        decoder.reset();
                        self.queue_command(DesktopToPhone::RequestKeyframe);
                        consecutive_decode_errors = 0;
                    }
                }
            }

            if stats_window.elapsed_us(now_us()) >= 1_000_000 {
                let mut stats = stats_window.take(
                    now_us(),
                    self.session.rtt_us.load(Ordering::Relaxed),
                    decoded,
                    dropped,
                );
                stats.decode_queue_depth = decode_queue_len.load(Ordering::Relaxed).max(0);
                *self.session.stats.lock() = stats;
                self.sync_stage_stats();
            }
        }

        conn.close();
        if let Ok(handle) = reader_handle {
            let _ = handle.join();
        }

        self.sync_stage_stats();
        // The picture stops but the camera keeps the last frame until the
        // placeholder grace period elapses in the stats thread. Only clear if this was the latest video channel.
        if self.video_generation.load(Ordering::SeqCst) == video_gen {
            self.session.note_output(false);
            self.state.lock().preview_without_output = false;
            self.broadcast_state();
            tracing::info!("video channel closed");
        } else {
            tracing::info!("stale video channel closed; keeping newer stream active");
        }
    }

    /// The audio channel: reads incoming `PCMA`-framed (or legacy raw) 16-bit
    /// LE mono PCM audio payloads, applies jitter/drift A/V sync (`AvSyncBuffer`),
    /// calculates live VU levels, and optionally plays audio to Windows playback.
    fn run_audio(self: &Arc<Self>, conn: Connection) {
        let audio_gen = self.audio_generation.fetch_add(1, Ordering::SeqCst) + 1;
        conn.set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .ok();
        tracing::info!("audio channel opened");
        self.log_info("audio channel connected");
        let mut buf = vec![0u8; 4096];
        let mut framed_payload = Vec::with_capacity(MAX_AUDIO_PAYLOAD);
        let mut aligned_pcm = Vec::with_capacity(4098);
        let mut leftover: Option<u8> = None;
        // `None` until first bytes arrive; `Some(true)` = 20B `PCMA` packets; `Some(false)` = legacy raw PCM.
        let mut framed_mode: Option<bool> = None;
        let mut last_report_ms = 0i64;
        let mut last_published_level: f32 = 0.0;
        let mut last_published_db: f32 = -60.0;
        let mut smoothed_level: f32 = 0.0;
        // Jitter & drift A/V sync buffer (zero per-packet heap allocation, ±25 ms deadband).
        let initial_rate = self.audio_sample_rate.load(Ordering::Relaxed);
        let mut av_sync = crate::audio_out::AvSyncBuffer::new(initial_rate);
        let mut last_published_sync_ms: Option<i32> = None;
        let mut last_sync_report_ms: i64 = 0;
        let mut sync_over_logged = false;
        let mut player: Option<crate::audio_out::WaveOutPlayer> = None;
        let mut active_out_gen: u64 = u64::MAX;

        while self.running.load(Ordering::Relaxed) {
            if self.audio_generation.load(Ordering::SeqCst) != audio_gen {
                tracing::info!("newer audio channel active; gracefully stopping stale audio loop");
                return;
            }

            let sample_rate = self.audio_sample_rate.load(Ordering::Relaxed);
            av_sync.set_sample_rate(sample_rate);

            let current_out_gen = self.audio_out_generation.load(Ordering::Acquire);
            if current_out_gen != active_out_gen {
                player = None;
                active_out_gen = current_out_gen;
                let target_device = {
                    let state = self.state.lock();
                    crate::audio_out::normalize_output_device(
                        state.settings.audio_output_device.as_deref(),
                    )
                };
                if let Some(dev) = target_device {
                    match crate::audio_out::WaveOutPlayer::open(&dev, sample_rate) {
                        Ok(p) => {
                            tracing::info!(
                                "audio output opened: {} ({} Hz)",
                                p.device_name(),
                                p.sample_rate()
                            );
                            self.log_info(&format!(
                                "audio output opened: {} ({} Hz)",
                                p.device_name(),
                                p.sample_rate()
                            ));
                            player = Some(p);
                        }
                        Err(err) => {
                            tracing::warn!("could not open audio output '{dev}': {err}");
                            self.log_error("audio_out_open_failed", &err);
                        }
                    }
                }
            }

            let mut packet_pts_us: Option<u64> = None;
            let mut packet_discontinuity = false;
            let mut raw_len: usize = 0;

            let got_audio = match framed_mode {
                Some(true) => {
                    let mut magic = [0u8; 4];
                    match conn.read_exact(&mut magic) {
                        ReadResult::Ok(_) => {
                            self.bytes_in.fetch_add(4, Ordering::Relaxed);
                            if magic != AUDIO_MAGIC_BYTES {
                                tracing::warn!("invalid audio packet magic; closing audio channel");
                                break;
                            }
                            let Some(hdr) = read_framed_audio_packet_after_magic(
                                &conn,
                                magic,
                                &mut framed_payload,
                            ) else {
                                tracing::warn!(
                                    "incomplete or invalid PCMA audio frame; closing audio channel"
                                );
                                break;
                            };
                            self.bytes_in.fetch_add(
                                (AUDIO_HEADER_SIZE - 4 + hdr.payload_len as usize) as u64,
                                Ordering::Relaxed,
                            );
                            packet_pts_us = Some(hdr.pts_us);
                            packet_discontinuity = hdr.flags.is_discontinuity();
                            let _ = hdr.channels;
                            true
                        }
                        ReadResult::Timeout => false,
                        ReadResult::Closed => break,
                    }
                }
                None => {
                    // Auto-detect 20B `PCMA` framed stream vs legacy raw PCM on first read.
                    let mut first4 = [0u8; 4];
                    match conn.read_exact(&mut first4) {
                        ReadResult::Ok(_) => {
                            self.bytes_in.fetch_add(4, Ordering::Relaxed);
                            if first4 == AUDIO_MAGIC_BYTES {
                                framed_mode = Some(true);
                                let Some(hdr) = read_framed_audio_packet_after_magic(
                                    &conn,
                                    first4,
                                    &mut framed_payload,
                                ) else {
                                    tracing::warn!("incomplete or invalid initial PCMA audio frame; closing audio channel");
                                    break;
                                };
                                self.bytes_in.fetch_add(
                                    (AUDIO_HEADER_SIZE - 4 + hdr.payload_len as usize) as u64,
                                    Ordering::Relaxed,
                                );
                                packet_pts_us = Some(hdr.pts_us);
                                packet_discontinuity = hdr.flags.is_discontinuity();
                                true
                            } else {
                                framed_mode = Some(false);
                                buf[0..4].copy_from_slice(&first4);
                                raw_len = 4;
                                if let ReadResult::Ok(extra) = conn.read_some(&mut buf[4..]) {
                                    self.bytes_in.fetch_add(extra as u64, Ordering::Relaxed);
                                    raw_len += extra;
                                }
                                true
                            }
                        }
                        ReadResult::Timeout => false,
                        ReadResult::Closed => break,
                    }
                }
                Some(false) => match conn.read_some(&mut buf) {
                    ReadResult::Ok(n) => {
                        self.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                        raw_len = n;
                        true
                    }
                    ReadResult::Timeout => false,
                    ReadResult::Closed => break,
                },
            };

            if !got_audio {
                let decayed = {
                    let mut state = self.state.lock();
                    if state.audio_level > 0.0 {
                        state.audio_level = (state.audio_level * 0.8).max(0.0);
                        if state.audio_level < 1e-3 {
                            state.audio_level = 0.0;
                        }
                        smoothed_level = state.audio_level;
                        last_published_level = state.audio_level;
                        last_published_db = if state.audio_level <= 1e-3 {
                            -60.0
                        } else {
                            (20.0 * state.audio_level.log10()).clamp(-60.0, 0.0)
                        };
                        true
                    } else {
                        false
                    }
                };
                if decayed {
                    self.bump_state_version();
                }
                continue;
            }

            let pcm_slice: &[u8] = if framed_mode == Some(true) {
                &framed_payload
            } else {
                let slice = &buf[..raw_len];
                if slice.is_empty() {
                    continue;
                }
                let fast_aligned = leftover.is_none() && (slice.len() & 1) == 0;
                if fast_aligned {
                    slice
                } else {
                    aligned_pcm.clear();
                    let mut start = 0;
                    if let Some(prev) = leftover.take() {
                        aligned_pcm.push(prev);
                        aligned_pcm.push(slice[0]);
                        start = 1;
                    }
                    let rem = slice.len() - start;
                    let even_rem = rem & !1;
                    if even_rem > 0 {
                        aligned_pcm.extend_from_slice(&slice[start..start + even_rem]);
                    }
                    if start + even_rem < slice.len() {
                        leftover = Some(slice[start + even_rem]);
                    }
                    aligned_pcm.as_slice()
                }
            };

            if pcm_slice.is_empty() {
                continue;
            }

            let last_video_publish_us = self.last_video_publish_us.load(Ordering::Relaxed);
            let last_video_phone_pts = self.last_video_phone_pts_us.load(Ordering::Relaxed);
            let queued_us = player.as_ref().map_or(0, |p| p.queued_duration_us());

            let (video_sync_pts, audio_sync_pts) = match packet_pts_us {
                Some(a_pts)
                    if a_pts > 0 && last_video_phone_pts > 0 && last_video_publish_us > 0 =>
                {
                    let elapsed_since_video = now_us()
                        .saturating_sub(last_video_publish_us)
                        .clamp(0, 200_000);
                    let v_pts_now =
                        (last_video_phone_pts as i64).saturating_add(elapsed_since_video);
                    let a_pts_played = (a_pts as i64).saturating_sub(queued_us);
                    (Some(v_pts_now), Some(a_pts_played))
                }
                _ if last_video_publish_us > 0 => (
                    Some(last_video_publish_us),
                    Some(now_us().saturating_sub(queued_us)),
                ),
                _ => (None, None),
            };

            let (synced_pcm, sync_offset_ms) = av_sync.process(
                pcm_slice,
                video_sync_pts,
                audio_sync_pts,
                packet_discontinuity,
            );

            if let Some(ref mut p) = player {
                if !synced_pcm.is_empty() {
                    if let Err(err) = p.write_pcm(synced_pcm) {
                        tracing::warn!("audio output write failed: {err}");
                        self.log_error("audio_out_write_failed", &err);
                        player = None;
                    }
                }
            }

            let mut sum_sq: f64 = 0.0;
            let mut sample_count = 0usize;
            let mut peak: f32 = 0.0;
            for pair in synced_pcm.as_chunks::<2>().0 {
                let sample = i16::from_le_bytes([pair[0], pair[1]]);
                let norm = (sample as f32).abs() / 32768.0;
                if norm > peak {
                    peak = norm;
                }
                sum_sq += (sample as f64) * (sample as f64);
                sample_count += 1;
            }

            if sample_count > 0 {
                let rms = ((sum_sq / sample_count as f64).sqrt() / 32768.0) as f32;
                let to_dbfs = |amp: f32| -> f32 {
                    if amp <= 1e-3 {
                        -60.0
                    } else {
                        (20.0 * amp.log10()).clamp(-60.0, 0.0)
                    }
                };
                let peak_db = to_dbfs(peak);
                let rms_db = to_dbfs(rms);
                let combined_db = if peak >= 0.95 {
                    peak_db
                } else {
                    (peak_db * 0.65 + rms_db * 0.35).clamp(-60.0, 0.0)
                };
                let raw_level = if combined_db <= -59.5 {
                    0.0
                } else {
                    10.0_f32.powf(combined_db / 20.0).clamp(0.0, 1.0)
                };
                smoothed_level = if raw_level >= smoothed_level {
                    raw_level
                } else {
                    (smoothed_level * 0.80).max(raw_level)
                };
                if smoothed_level < 1e-3 {
                    smoothed_level = 0.0;
                }
                let meter_db = to_dbfs(smoothed_level);
                let now = now_ms();
                if now.saturating_sub(last_report_ms) >= 33
                    && ((meter_db - last_published_db).abs() >= 0.5
                        || (smoothed_level == 0.0 && last_published_level > 0.0))
                {
                    last_report_ms = now;
                    last_published_level = smoothed_level;
                    last_published_db = meter_db;
                    {
                        let mut state = self.state.lock();
                        state.audio_level = smoothed_level;
                    }
                    self.bump_state_version();
                }

                if let Some(offset_ms) = sync_offset_ms {
                    if offset_ms.abs() > 80 {
                        if !sync_over_logged {
                            sync_over_logged = true;
                            tracing::warn!(
                                "audio/video sync offset {offset_ms} ms exceeds \
                                 80 ms (positive = audio behind video)"
                            );
                        }
                    } else {
                        sync_over_logged = false;
                    }
                    let sync_changed =
                        last_published_sync_ms.is_none_or(|prev| (offset_ms - prev).abs() >= 5);
                    if sync_changed || now.saturating_sub(last_sync_report_ms) >= 1_000 {
                        last_sync_report_ms = now;
                        last_published_sync_ms = Some(offset_ms);
                        {
                            let mut state = self.state.lock();
                            state.audio_sync_offset_ms = Some(offset_ms);
                        }
                        self.bump_state_version();
                    }
                }
            }
        }

        {
            let mut state = self.state.lock();
            state.audio_level = 0.0;
            state.audio_sync_offset_ms = None;
        }
        self.bump_state_version();
        tracing::info!("audio channel closed");
        self.log_info("audio channel closed");
    }

    /// Feed an already-decoded local source through the same compositor.
    /// Only the local-only session calls this, without any phone listeners.
    #[cfg(windows)]
    pub fn publish_local(&self, planes: YuvPlanes<'_>, scratch: &mut PublishScratch) -> bool {
        scratch.local_source = true;
        scratch.commit = None;
        self.publish_planes(planes, now_us() as u64, scratch);
        matches!(scratch.commit, Some(Ok(())))
    }

    #[cfg(test)]
    fn publish(&self, frame: phonecam_media::DecodedFrame, scratch: &mut PublishScratch) {
        if let Some(planes) = frame.as_planes() {
            self.publish_planes(planes, frame.pts_us, scratch);
        }
    }

    /// Ensures `writer` is open at the target output dimensions, reopening it
    /// when `output_follows_stream` is enabled and stream dimensions change.
    fn ensure_writer<'a>(
        &self,
        writer: &'a mut Option<FrameWriter>,
        stream_width: u32,
        stream_height: u32,
        mirror: bool,
        rotation: u32,
    ) -> Option<&'a mut FrameWriter> {
        // Recheck under the writer lock so a frame still in FX cannot replace
        // the disconnected slate after Pause output or Stop.
        if !self.vcam_enabled.load(Ordering::Acquire) {
            return None;
        }
        let follows_stream = self.output_follows_stream.load(Ordering::Relaxed);
        let (target_w, target_h) = if follows_stream {
            (stream_width & !1, stream_height & !1)
        } else {
            (
                self.output_width.load(Ordering::Relaxed) & !1,
                self.output_height.load(Ordering::Relaxed) & !1,
            )
        };
        let needs_open = match writer.as_ref() {
            None => true,
            Some(w) => follows_stream && (w.width() != target_w || w.height() != target_h),
        };
        if needs_open {
            *writer = None;
            let now = now_ms();
            let should_try = self
                .framebus_open_state
                .lock()
                .should_attempt(now, target_w, target_h);
            if !should_try {
                return None;
            }
            match FrameWriter::open(target_w, target_h) {
                Ok(mut w) => {
                    w.set_transform(mirror, rotation);
                    let recovered = self.framebus_open_state.lock().record_success();
                    match recovered {
                        Some(suppressed) if suppressed > 0 => tracing::info!(
                            "frame bus opened at {}x{} (recovered after {suppressed} suppressed retries)",
                            w.width(),
                            w.height()
                        ),
                        _ => tracing::info!("frame bus opened at {}x{}", w.width(), w.height()),
                    }
                    *writer = Some(w);
                    // Clear only a framebus-open error mapped here, never a
                    // registration error that happens to share the slot.
                    let changed = {
                        let mut slot = self.vcam_error.lock();
                        if slot
                            .as_deref()
                            .is_some_and(|msg| msg.starts_with(FRAMEBUS_OPEN_ERROR_PREFIX))
                        {
                            *slot = None;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        self.bump_state_version();
                    }
                }
                Err(error) => {
                    let err_str = error.to_string();
                    let decision = self
                        .framebus_open_state
                        .lock()
                        .record_failure(now, target_w, target_h, &err_str);
                    match decision {
                        FramebusLogDecision::LogImmediate => {
                            tracing::warn!("could not open the frame bus: {err_str}");
                        }
                        FramebusLogDecision::LogRepeatedSummary { suppressed } => {
                            tracing::warn!(
                                "could not open the frame bus (repeated; {suppressed} attempts suppressed): {err_str}"
                            );
                        }
                        FramebusLogDecision::Suppress => {}
                    }
                    let msg = format_framebus_open_error(&err_str);
                    let changed = {
                        let mut slot = self.vcam_error.lock();
                        if slot.as_deref() == Some(msg.as_str()) {
                            false
                        } else {
                            *slot = Some(msg);
                            true
                        }
                    };
                    if changed {
                        // broadcast_state() would deadlock here: callers hold the
                        // writer lock across ensure_writer and it re-acquires that
                        // lock. Bumping the version publishes on the next broadcast.
                        self.bump_state_version();
                    }
                }
            }
        }
        writer.as_mut()
    }

    /// Clears `state.gesture_action` (and `active_gesture`) once its ~2.5s HUD timeout elapses.
    fn expire_gesture_chip_if_due(&self, now: i64) {
        let expires = self.gesture_action_expires_at_ms.load(Ordering::Relaxed);
        if expires > 0 && now >= expires {
            if self
                .gesture_action_expires_at_ms
                .compare_exchange(expires, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                let mut changed = false;
                {
                    let mut state = self.state.lock();
                    if state.gesture_action.take().is_some() {
                        changed = true;
                    }
                    if state.active_gesture.take().is_some() {
                        changed = true;
                    }
                }
                if changed {
                    self.bump_state_version();
                }
            }
        }
    }

    fn process_async_gesture(
        &self,
        scratch: &mut PublishScratch,
        gesture_res: phonecam_media::GestureResult,
        is_new_frame: bool,
        auto_framing: bool,
    ) {
        if self.calibrating_active.load(Ordering::Acquire)
            || u8_to_ar_overlay(self.ar_overlay_mode.load(Ordering::Acquire))
                == phonecam_media::ArOverlayMode::Pointer
        {
            return;
        }
        let gesture_event = gesture_res.event;
        let fresh_event_id =
            gesture_event.event_id == 0 || gesture_event.event_id != scratch.last_gesture_event_id;
        if gesture_event.triggered && is_new_frame && fresh_event_id {
            if gesture_event.event_id != 0 {
                scratch.last_gesture_event_id = gesture_event.event_id;
            }
            let studio =
                scratch.local_source || gesture_res.mode == phonecam_media::GestureMode::StudioTen;
            let msg: Option<&'static str> = if scratch.local_source
                && gesture_event.gesture == phonecam_media::HandGesture::Horns
            {
                Some("Use your webcam controls for focus")
            } else if gesture_event.gesture == phonecam_media::HandGesture::Horns {
                self.state.lock().settings.focus_distance = None;
                scratch.last_af_rect = None;
                self.queue_command(DesktopToPhone::SetFocus { distance: None });
                self.person_focus
                    .store(self.state.lock().settings.person_focus, Ordering::Release);
                Some("Autofocus requested")
            } else if studio
                && !auto_framing
                && gesture_event.gesture == phonecam_media::HandGesture::OpenPalm
            {
                Some("Enable Auto-Framing to lock tracking")
            } else if auto_framing || studio {
                scratch
                    .tracker
                    .handle_gesture(&gesture_event)
                    .map(|_| match gesture_event.gesture {
                        phonecam_media::HandGesture::OpenPalm => {
                            if scratch.tracker.is_tracking_locked() {
                                "Open Palm: Tracking Locked"
                            } else {
                                "Open Palm: Tracking Unlocked"
                            }
                        }
                        phonecam_media::HandGesture::PeaceV => {
                            if scratch.tracker.target_zoom > 1.5 {
                                "V-Sign: 2.0x Zoom"
                            } else {
                                "V-Sign: 1.0x Zoom"
                            }
                        }
                        phonecam_media::HandGesture::ThumbsUp => {
                            if scratch.tracker.target_zoom > 1.5 {
                                "Thumbs Up: 2.0x Zoom"
                            } else {
                                "Thumbs Up: 1.0x Zoom"
                            }
                        }
                        phonecam_media::HandGesture::IndexPoint => "Index: 1.5x Zoom",
                        phonecam_media::HandGesture::PinchOk => "Pinch: 2.2x detail",
                        phonecam_media::HandGesture::ShakaCall => "Shaka: Reset 1.0x Framing",
                        phonecam_media::HandGesture::Fist => "Wide · 1×",
                        phonecam_media::HandGesture::Three => "Three · 1.25×",
                        phonecam_media::HandGesture::Love => "Love · 1.75×",
                        phonecam_media::HandGesture::Horns => "Autofocus requested",
                        phonecam_media::HandGesture::None => "",
                    })
                    .filter(|s| !s.is_empty())
            } else {
                // Standalone gesture routing when Auto-Framing is off: route zoom/reset
                // actions directly to optical/digital phone zoom (`SetZoom`).
                // OpenPalm tracking lock requires Auto-Framing and is explicitly ignored/explained.
                match gesture_event.gesture {
                    phonecam_media::HandGesture::PeaceV => {
                        let cur_zoom = f32::from_bits(self.zoom_bits.load(Ordering::Relaxed));
                        let next_zoom = if cur_zoom > 1.5 { 1.0 } else { 2.0 };
                        self.set_zoom(next_zoom);
                        Some("V-Sign · Zoom requested")
                    }
                    phonecam_media::HandGesture::ThumbsUp => {
                        let cur_zoom = f32::from_bits(self.zoom_bits.load(Ordering::Relaxed));
                        let next_zoom = if cur_zoom > 1.5 { 1.0 } else { 2.0 };
                        self.set_zoom(next_zoom);
                        Some("Thumbs Up · Zoom requested")
                    }
                    phonecam_media::HandGesture::IndexPoint => {
                        self.set_zoom(1.5);
                        Some("Index · Zoom requested")
                    }
                    phonecam_media::HandGesture::PinchOk => {
                        self.set_zoom(2.2);
                        Some("Pinch · Zoom requested")
                    }
                    phonecam_media::HandGesture::ShakaCall => {
                        self.set_zoom(1.0);
                        Some("Shaka · Zoom requested")
                    }
                    phonecam_media::HandGesture::OpenPalm => {
                        Some("Enable Auto-Framing for Tracking Lock")
                    }
                    _ => None,
                }
            };

            if let Some(msg) = msg {
                let expires = now_ms().saturating_add(2_500);
                self.gesture_action_expires_at_ms
                    .store(expires, Ordering::Relaxed);
                scratch.last_published_candidate = None;
                scratch.last_published_hold_progress = 0.0;
                {
                    let mut state = self.state.lock();
                    state.set_toast(msg, 2_500);
                    state.active_gesture = Some(gesture_event.gesture);
                    state.gesture_action = Some(msg.to_string());
                    state.gesture_hold_progress = 0.0;
                    state.gesture_candidate = None;
                    state.tracking_locked = scratch.tracker.is_tracking_locked();
                }
                self.bump_state_version();
            }
        } else if gesture_event.gesture != phonecam_media::HandGesture::None {
            let state_needs_update = {
                let mut state = self.state.lock();
                if state.active_gesture != Some(gesture_event.gesture) {
                    state.active_gesture = Some(gesture_event.gesture);
                    true
                } else {
                    false
                }
            };
            if state_needs_update {
                self.bump_state_version();
            }
        } else {
            let state_needs_update = {
                let mut state = self.state.lock();
                if state.active_gesture.is_some() && state.gesture_action.is_none() {
                    state.active_gesture = None;
                    true
                } else {
                    false
                }
            };
            if state_needs_update {
                self.bump_state_version();
            }
        }
    }

    /// Propagates live gesture hold-progress and candidate label into `AppState` for the
    /// stage hold HUD, throttling intermediate progress updates (~45 ms / 5% step) so
    /// 60 FPS video never triggers unnecessary UI state clones.
    fn sync_gesture_hold_hud(
        &self,
        scratch: &mut PublishScratch,
        active_candidate: Option<phonecam_media::HandGesture>,
        hold_progress: f32,
    ) {
        self.sync_hold_label(
            scratch,
            active_candidate.and_then(gesture_candidate_label),
            hold_progress,
        );
    }

    fn sync_hold_label(
        &self,
        scratch: &mut PublishScratch,
        candidate_label: Option<&'static str>,
        hold_progress: f32,
    ) {
        let progress = if candidate_label.is_some() && hold_progress.is_finite() {
            hold_progress.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let candidate_changed = candidate_label != scratch.last_published_candidate;
        let cleared = progress == 0.0 && scratch.last_published_hold_progress > 0.0;
        let now = now_ms();
        let progress_step = (progress - scratch.last_published_hold_progress).abs() >= 0.04
            && now.saturating_sub(scratch.last_gesture_hud_sync_ms) >= 45;

        if !candidate_changed && !cleared && !progress_step {
            return;
        }

        scratch.last_gesture_hud_sync_ms = now;
        scratch.last_published_hold_progress = progress;
        scratch.last_published_candidate = candidate_label;

        {
            let mut state = self.state.lock();
            state.gesture_hold_progress = progress;
            state.gesture_candidate = candidate_label.map(str::to_string);
        }
        self.bump_state_version();
    }

    /// Publishes one decoded planar YUV frame to the camera bus and to the window.
    ///
    /// Keeps the fast zero-copy `YuvPlanes -> NV12` path when all visual FX are
    /// off; when any visual FX (LUT, portrait blur, auto-framing) is active,
    /// processes pre-allocated BGRA buffers once (even when the window is hidden)
    /// and writes the processed output to both the virtual camera (AVX2 `bgra_to_nv12`)
    /// and the desktop preview mailbox so consumers see the exact same picture.
    ///
    /// Local AI face detection, person matting, and hand gesture inference execute
    /// asynchronously on [`phonecam_media::AsyncVisionPipeline`] so the 60 FPS video
    /// thread never stalls.
    fn publish_planes(&self, planes: YuvPlanes<'_>, pts_us: u64, scratch: &mut PublishScratch) {
        self.placeholder_published.store(false, Ordering::Relaxed);

        // Timestamped at the producer, so the interval is the real one.
        let now = now_us();
        let previous = self.last_publish_us.swap(now, Ordering::Relaxed);
        if previous != 0 && self.frame_interval_count.load(Ordering::Relaxed) < 4096 {
            let mut intervals = self.frame_intervals_us.lock();
            // Bounded: a long session must not grow without limit.
            if intervals.len() < 4096 {
                intervals.push(now - previous);
            }
            self.frame_interval_count
                .store(intervals.len(), Ordering::Relaxed);
        }

        let vcam_enabled = self.vcam_enabled.load(Ordering::Relaxed);
        let preview_needed = self.preview_enabled.load(Ordering::Relaxed)
            && self.window_visible.load(Ordering::Relaxed);
        let mirror = self.output_mirror.load(Ordering::Relaxed);
        let rotation = self.output_rotation.load(Ordering::Relaxed) % 360;

        let lut_preset = u8_to_lut(self.lut_preset.load(Ordering::Relaxed));
        let lut_strength =
            f32::from_bits(self.lut_strength.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        let has_custom_lut = self.has_custom_lut.load(Ordering::Relaxed);
        let lut_active = lut_strength > 0.001
            && (has_custom_lut || lut_preset != phonecam_media::LutPreset::None);
        let portrait_blur = self.portrait_blur.load(Ordering::Relaxed);
        let blur_amt =
            f32::from_bits(self.portrait_blur_intensity.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        let auto_framing = self.auto_framing.load(Ordering::Relaxed);
        let hand_gestures = self.hand_gestures.load(Ordering::Relaxed);
        let calibrating = self.calibrating_active.load(Ordering::Relaxed);
        let vignette_enabled = self.vignette_enabled.load(Ordering::Relaxed);
        let ar_mode = u8_to_ar_overlay(self.ar_overlay_mode.load(Ordering::Relaxed));
        let pointer = ar_mode == phonecam_media::ArOverlayMode::Pointer;
        let ar_active = ar_mode != phonecam_media::ArOverlayMode::Off;
        let show_zebra = self.show_zebra_clipping.load(Ordering::Relaxed);
        let failure_policy = *self.seg_failure_policy.lock();
        if !portrait_blur {
            scratch.matte_gate = MatteGate::default();
            if scratch.background_output.take().is_some() {
                self.state.lock().background_output = None;
                self.bump_state_version();
            }
        }
        let person_focus = self.person_focus.load(Ordering::Relaxed);
        let face_ae = self.face_exposure.load(Ordering::Relaxed);
        if let Some(cmd) = scratch.meter_subject(now, person_focus, face_ae, None, false) {
            self.queue_command(cmd);
        }
        let any_visual_fx = lut_active
            || portrait_blur
            || auto_framing
            || vignette_enabled
            || ar_active
            || hand_gestures;
        let any_vision = auto_framing
            || person_focus
            || portrait_blur
            || hand_gestures
            || ar_active
            || calibrating;

        // Auto-clear expired gesture HUD chips (~2.5s) even while streaming continuously.
        if self.gesture_action_expires_at_ms.load(Ordering::Relaxed) > 0 {
            self.expire_gesture_chip_if_due(now_ms());
        }

        // Reset tracker cleanly whenever ResetAutoFraming is pressed or auto_framing toggles.
        let reset_gen = self.auto_framing_reset_gen.load(Ordering::Acquire);
        if reset_gen != scratch.last_reset_gen || auto_framing != scratch.was_auto_framing {
            scratch.last_reset_gen = reset_gen;
            scratch.was_auto_framing = auto_framing;
            scratch.tracker.reset();
            if let Some(preset) = self.pending_framing_preset.lock().take() {
                scratch.tracker.apply_framing_preset(preset);
            }
            scratch.effects_scratch.reset_matte_smoother();
        }

        let needed = planes.width as usize * planes.height as usize * 4;

        if !any_visual_fx {
            // Fast zero-copy NV12 path when all visual FX are off.
            if vcam_enabled {
                let mut writer_guard = self.writer.lock();
                if let Some(writer) = self.ensure_writer(
                    &mut writer_guard,
                    planes.width,
                    planes.height,
                    mirror,
                    rotation,
                ) {
                    let out_width = writer.width();
                    let out_height = writer.height();

                    if planes.width == out_width && planes.height == out_height {
                        scratch.commit =
                            Some(writer.publish_with(pts_us, FrameState::Live, None, |dst| {
                                phonecam_media::write_planes_nv12(&planes, dst)
                            }));
                    } else {
                        let source_len = planes.width as usize * planes.height as usize * 3 / 2;
                        scratch.source.resize(source_len, 0);
                        if phonecam_media::write_planes_nv12(&planes, &mut scratch.source) {
                            scratch.commit =
                                Some(writer.publish_with(pts_us, FrameState::Live, None, |dst| {
                                    phonecam_framebus::nv12::scale(
                                        &scratch.source,
                                        planes.width,
                                        planes.height,
                                        dst,
                                        out_width,
                                        out_height,
                                    );
                                    true
                                }));
                        }
                    }
                }
            }

            if !preview_needed && !hand_gestures && !calibrating && !person_focus {
                return;
            }

            self.prepare_bgra_buffer(scratch, needed);
            if !phonecam_media::write_planes_bgra(&planes, &mut scratch.bgra, planes.width as usize)
            {
                return;
            }

            if hand_gestures || calibrating || person_focus {
                let vision = self.vision();
                self.sync_ml_status_from_vision(vision);
                vision.submit_frame_bgra(
                    &scratch.bgra,
                    planes.width,
                    planes.height,
                    rotation,
                    true,
                    false,
                    hand_gestures || calibrating,
                );
                let snap = vision.latest_results();
                let fresh = snap.usable_for_controls((planes.width, planes.height), rotation)
                    && vision.is_current(&snap);
                let is_new_frame =
                    fresh && snap.frame_seq != 0 && snap.frame_seq != scratch.last_vision_seq;
                if person_focus && is_new_frame {
                    if let Some(cmd) = scratch.meter_subject(
                        now,
                        true,
                        face_ae,
                        snap.focus_face.map(|f| f.unrotate(rotation)),
                        true,
                    ) {
                        self.queue_command(cmd);
                    }
                }
                if hand_gestures && fresh {
                    self.sync_gesture_hold_hud(scratch, snap.active_candidate, snap.hold_progress);
                }
                if let Some(gesture_res) = snap
                    .gesture
                    .filter(|_| fresh && hand_gestures && !calibrating)
                {
                    self.process_async_gesture(scratch, gesture_res, is_new_frame, false);
                }
                if is_new_frame {
                    scratch.last_vision_seq = snap.frame_seq;
                }
            }

            if !preview_needed {
                return;
            }
            if show_zebra {
                let report = phonecam_media::effects::analyze_zebra(
                    &scratch.bgra,
                    planes.width,
                    planes.height,
                );
                self.state.lock().zebra_report = Some(report);
            }
        } else {
            if !vcam_enabled && !preview_needed && !hand_gestures && !calibrating {
                return;
            }

            self.prepare_bgra_buffer(scratch, needed);
            if !phonecam_media::write_planes_bgra(&planes, &mut scratch.bgra, planes.width as usize)
            {
                return;
            }

            let mut snap_face: Option<phonecam_media::FaceRect> = None;
            let mut snap_landmarks: Option<[(f32, f32); 5]> = None;
            let mut upright_face_h: Option<f32> = None;
            let mut snap_matte: Option<phonecam_media::SegmentationMatte> = None;
            let mut snap_pointer = None;
            let mut snap_rot: u32 = 0;
            let mut is_new_vision_frame = false;

            if any_vision {
                let vision = self.vision();
                self.sync_ml_status_from_vision(vision);
                vision.submit_frame_bgra(
                    &scratch.bgra,
                    planes.width,
                    planes.height,
                    rotation,
                    auto_framing
                        || person_focus
                        || portrait_blur
                        || hand_gestures
                        || ar_active
                        || calibrating,
                    portrait_blur,
                    hand_gestures || calibrating || pointer,
                );
                let snap = vision.latest_results();
                let current = vision.is_current(&snap);
                let fresh =
                    current && snap.usable_for_controls((planes.width, planes.height), rotation);
                is_new_vision_frame =
                    fresh && snap.frame_seq != 0 && snap.frame_seq != scratch.last_vision_seq;
                if person_focus && is_new_vision_frame {
                    if let Some(cmd) = scratch.meter_subject(
                        now,
                        true,
                        face_ae,
                        snap.focus_face.map(|f| f.unrotate(rotation)),
                        true,
                    ) {
                        self.queue_command(cmd);
                    }
                }
                upright_face_h = snap.face.filter(|_| fresh).map(|f| f.height);
                snap_pointer = snap.pointer.filter(|_| {
                    pointer
                        && fresh
                        && !calibrating
                        && snap
                            .submitted
                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(150))
                });
                snap_rot = snap.source_rotation_deg;
                snap_face = snap.face.filter(|_| fresh).map(|f| f.unrotate(snap_rot));
                snap_landmarks = snap.landmarks.filter(|_| {
                    fresh
                        && snap.focus_face.is_some()
                        && (!snap.face_occluded
                            || ar_mode == phonecam_media::ArOverlayMode::PrivacyVisor)
                });
                let valid = snap_rot == rotation
                    && snap.source_size == (planes.width, planes.height)
                    && snap.matte.as_ref().is_some_and(|m| {
                        m.width as usize == phonecam_media::MATTE_WIDTH
                            && m.height as usize == phonecam_media::MATTE_HEIGHT
                            && plausible_cutout(m.as_slice())
                    })
                    && current;
                let ready = scratch.matte_gate.accept(
                    std::time::Instant::now(),
                    snap.submitted,
                    (snap.generation, snap.transform_generation),
                    snap.frame_seq,
                    valid,
                );
                if ready
                    || (fresh && failure_policy != phonecam_media::SegFailurePolicy::PrivacySafe)
                {
                    snap_matte = snap.matte;
                }

                if hand_gestures && fresh && !pointer && !calibrating {
                    if auto_framing
                        && !scratch.tracker.is_tracking_locked()
                        && snap.gesture.is_none()
                        && snap.hold_progress > 0.
                    {
                        self.sync_hold_label(scratch, Some("Two Ls · Zoom"), snap.hold_progress);
                        if let Some(delta) = snap
                            .bracket_zoom
                            .filter(|delta| is_new_vision_frame && *delta != 0.)
                        {
                            scratch
                                .tracker
                                .set_zoom(scratch.tracker.target_zoom + delta);
                        }
                    } else {
                        self.sync_gesture_hold_hud(
                            scratch,
                            snap.active_candidate,
                            snap.hold_progress,
                        );
                    }
                    if let Some(gesture_res) = snap.gesture {
                        self.process_async_gesture(
                            scratch,
                            gesture_res,
                            is_new_vision_frame,
                            auto_framing,
                        );
                    }
                }
                if is_new_vision_frame {
                    scratch.last_vision_seq = snap.frame_seq;
                }
            }

            // Skip all heavy pixel FX & VCam encoding when neither VCam nor UI preview wants output.
            if !vcam_enabled && !preview_needed {
                return;
            }

            // Background Blur / Replacement runs before auto-framing crop so the full-frame
            // segmentation matte aligns 1:1 with the person without requiring crop warping.
            let bg_mode = *self.background_mode.lock();
            let bg_active = portrait_blur
                && (!matches!(bg_mode, phonecam_media::BackgroundMode::Blur) || blur_amt > 0.001);
            if bg_active {
                if bg_mode == phonecam_media::BackgroundMode::Image {
                    let cur_gen = self.bg_image_gen.load(Ordering::Acquire);
                    if scratch.cached_bg_gen != cur_gen
                        || scratch.cached_bg_dims != (planes.width, planes.height)
                    {
                        scratch.cached_bg_gen = cur_gen;
                        scratch.cached_bg_dims = (planes.width, planes.height);
                        if let Some(src_img) = self.source_bg_image.lock().as_ref() {
                            cover_resize_rgba_to_bgra(
                                src_img,
                                planes.width,
                                planes.height,
                                &mut scratch.cached_bg_bgra,
                            );
                        } else {
                            scratch.cached_bg_bgra.clear();
                        }
                    }
                }
                let bg_img_slice = if bg_mode == phonecam_media::BackgroundMode::Image
                    && !scratch.cached_bg_bgra.is_empty()
                {
                    Some(scratch.cached_bg_bgra.as_slice())
                } else {
                    None
                };
                // A failed transform must take the same privacy path as a missing mask.
                let aligned = snap_matte.as_ref().and_then(|matte| {
                    if snap_rot % 360 == 0 {
                        return Some((matte.as_slice(), matte.width, matte.height));
                    }
                    let (mw, mh) = unrotate_matte_into(
                        matte.as_slice(),
                        matte.width as usize,
                        matte.height as usize,
                        snap_rot,
                        &mut scratch.matte_unrotated,
                    )?;
                    Some((&scratch.matte_unrotated[..mw * mh], mw as u32, mh as u32))
                });
                if aligned.is_none()
                    && failure_policy == phonecam_media::SegFailurePolicy::PrivacySafe
                {
                    scratch.effects_scratch.reset_matte_smoother();
                }
                let missing = aligned.is_none()
                    || (bg_mode == phonecam_media::BackgroundMode::Image && bg_img_slice.is_none());
                let output = if !missing {
                    "Cutout active"
                } else if failure_policy == phonecam_media::SegFailurePolicy::PrivacySafe {
                    "Video covered"
                } else if bg_mode == phonecam_media::BackgroundMode::Blur {
                    "Oval fallback"
                } else {
                    "Room visible"
                };
                if scratch.background_output != Some(output) {
                    scratch.background_output = Some(output);
                    self.state.lock().background_output = Some(output);
                    self.bump_state_version();
                }
                let (mask, mw, mh) = aligned.unwrap_or((&[], 0, 0));
                phonecam_media::apply_background_effect_with_matte(
                    &mut scratch.bgra,
                    planes.width,
                    planes.height,
                    mask,
                    mw,
                    mh,
                    bg_mode,
                    blur_amt,
                    bg_img_slice,
                    failure_policy,
                    snap_face.or(scratch.tracker.last_face),
                    rotation,
                    is_new_vision_frame,
                    &mut scratch.effects_scratch,
                );
            }

            if let Some(tip) = snap_pointer {
                phonecam_media::effects::draw_pointer(
                    &mut scratch.bgra,
                    planes.width,
                    planes.height,
                    snap_rot,
                    tip,
                );
            } else if ar_active && !pointer {
                phonecam_media::effects::apply_ar_styled(
                    &mut scratch.bgra,
                    planes.width,
                    planes.height,
                    snap_landmarks,
                    snap_rot,
                    ar_mode,
                    self.ar_opacity.load(Ordering::Relaxed),
                );
            }

            // Always detect on the full sensor view above. A gesture crop only affects
            // preview and output, so the user's hand can leave the visible crop.
            if auto_framing
                || (hand_gestures
                    && (scratch.tracker.zoom > 1.001 || scratch.tracker.target_zoom > 1.001))
            {
                let dt_secs = if scratch.last_fx_us == 0 {
                    1.0 / 30.0
                } else {
                    ((now - scratch.last_fx_us).max(1) as f32 / 1_000_000.0).clamp(0.001, 0.25)
                };
                scratch.last_fx_us = now;
                let dt_ms = (dt_secs * 1000.0).round().clamp(1.0, 250.0) as u32;
                if auto_framing && is_new_vision_frame {
                    scratch
                        .tracker
                        .update_face_with_dt(snap_face, upright_face_h, dt_ms);
                }
                if auto_framing {
                    scratch.tracker.step_with_dt(None, dt_secs);
                } else {
                    scratch.tracker.step_manual_zoom(dt_secs);
                }
                let crop = scratch
                    .tracker
                    .compute_crop_f32(planes.width, planes.height);
                if scratch.auto_framing_scratch.capacity() < needed {
                    if let Some(buf) = self.take_spare_buffer(needed) {
                        scratch.auto_framing_scratch = buf;
                    } else {
                        scratch.auto_framing_scratch = Vec::with_capacity(needed);
                    }
                }
                scratch.auto_framing_scratch.resize(needed, 0);
                phonecam_media::AutoFramingTracker::crop_bgra_with_scratch(
                    &scratch.bgra,
                    planes.width as usize,
                    planes.height as usize,
                    crop,
                    &mut scratch.auto_framing_scratch,
                    planes.width as usize,
                    planes.height as usize,
                    &mut scratch.effects_scratch,
                );
                std::mem::swap(&mut scratch.bgra, &mut scratch.auto_framing_scratch);
            } else {
                scratch.last_fx_us = 0;
            }

            if lut_active {
                if has_custom_lut {
                    let custom = self.custom_lut.lock().clone();
                    if let Some(lut) = custom {
                        phonecam_media::apply_lut_with_strength(
                            &mut scratch.bgra,
                            &lut,
                            lut_strength,
                        );
                    } else if lut_preset != phonecam_media::LutPreset::None {
                        phonecam_media::apply_lut_preset_with_strength(
                            &mut scratch.bgra,
                            lut_preset,
                            lut_strength,
                        );
                    }
                } else {
                    phonecam_media::apply_lut_preset_with_strength(
                        &mut scratch.bgra,
                        lut_preset,
                        lut_strength,
                    );
                }
            }

            if vignette_enabled {
                phonecam_media::apply_studio_vignette(
                    &mut scratch.bgra,
                    planes.width,
                    planes.height,
                    0.85,
                );
            }

            if show_zebra {
                // Clipping analysis runs on the final preview BGRA (post-crop/LUT),
                // the same pixels the zebra overlay annotates. Gated by the toggle
                // so the steady-state hot path pays nothing when it is off.
                let report = phonecam_media::effects::analyze_zebra(
                    &scratch.bgra,
                    planes.width,
                    planes.height,
                );
                self.state.lock().zebra_report = Some(report);
            }

            // Virtual camera parity: write the exact post-processed BGRA frame to FrameWriter.
            if vcam_enabled {
                let mut writer_guard = self.writer.lock();
                if let Some(writer) = self.ensure_writer(
                    &mut writer_guard,
                    planes.width,
                    planes.height,
                    mirror,
                    rotation,
                ) {
                    let out_width = writer.width();
                    let out_height = writer.height();

                    if planes.width == out_width && planes.height == out_height {
                        scratch.commit =
                            Some(writer.publish_with(pts_us, FrameState::Live, None, |dst| {
                                phonecam_media::bgra_to_nv12(
                                    &scratch.bgra,
                                    planes.width,
                                    planes.height,
                                    dst,
                                );
                                true
                            }));
                    } else {
                        let source_len = planes.width as usize * planes.height as usize * 3 / 2;
                        scratch.source.resize(source_len, 0);
                        phonecam_media::bgra_to_nv12(
                            &scratch.bgra,
                            planes.width,
                            planes.height,
                            &mut scratch.source,
                        );
                        scratch.commit =
                            Some(writer.publish_with(pts_us, FrameState::Live, None, |dst| {
                                phonecam_framebus::nv12::scale(
                                    &scratch.source,
                                    planes.width,
                                    planes.height,
                                    dst,
                                    out_width,
                                    out_height,
                                );
                                true
                            }));
                    }
                }
            }

            if !preview_needed {
                return;
            }
        }

        let needs_transform = mirror || rotation != 0;
        let (pub_width, pub_height) = if needs_transform {
            if scratch.transformed.capacity() < needed {
                if scratch.spare.capacity() >= needed {
                    std::mem::swap(&mut scratch.transformed, &mut scratch.spare);
                } else if let Some(buf) = self.take_spare_buffer(needed) {
                    scratch.transformed = buf;
                } else {
                    scratch.transformed = Vec::with_capacity(needed);
                }
            }
            let dims = phonecam_media::transform_bgra_bytes(
                &scratch.bgra,
                &mut scratch.transformed,
                planes.width,
                planes.height,
                mirror,
                rotation,
            );
            std::mem::swap(&mut scratch.transformed, &mut scratch.spare);
            dims
        } else {
            // Hand the filled buffer to the mailbox and take the previous one back,
            // so at most two BGRA buffers exist for the whole stream.
            std::mem::swap(&mut scratch.bgra, &mut scratch.spare);
            (planes.width, planes.height)
        };

        let eco_preview = self.preview_eco_mode.load(Ordering::Relaxed);
        let skip_eco_frame = eco_preview
            && scratch.last_size == Some((pub_width, pub_height))
            && now.saturating_sub(scratch.last_preview_push_us) < 33_000;

        if !skip_eco_frame {
            scratch.last_preview_push_us = now;
            let (frame_buf, frame_w, frame_h) = if eco_preview && pub_width.max(pub_height) > 960 {
                let (ew, eh) = downscale_bgra_max_edge(
                    &scratch.spare,
                    pub_width,
                    pub_height,
                    960,
                    &mut scratch.preview_eco_buf,
                );
                (std::mem::take(&mut scratch.preview_eco_buf), ew, eh)
            } else {
                (std::mem::take(&mut scratch.spare), pub_width, pub_height)
            };

            let previous = self.frames.lock().replace(Frame {
                bgra: frame_buf,
                width: frame_w,
                height: frame_h,
            });
            if let Some(previous) = previous {
                if eco_preview && pub_width.max(pub_height) > 960 {
                    if previous.bgra.capacity() > scratch.preview_eco_buf.capacity() {
                        scratch.preview_eco_buf = previous.bgra;
                    }
                } else if scratch.spare.capacity() >= needed {
                    self.return_buffer(previous.bgra);
                } else {
                    scratch.spare = previous.bgra;
                }
            }
            self.notify_ui();
        }

        // Report real full stream resolution (not Eco-scaled preview dims).
        if scratch.last_size != Some((pub_width, pub_height)) {
            scratch.last_size = Some((pub_width, pub_height));
            self.state.lock().frame_size = Some((pub_width, pub_height));
            self.spare_buffers.lock().clear();
            self.bump_state_version();
        }
    }

    fn prepare_bgra_buffer(&self, scratch: &mut PublishScratch, needed: usize) {
        if scratch.bgra.capacity() < needed {
            if scratch.spare.capacity() >= needed {
                std::mem::swap(&mut scratch.bgra, &mut scratch.spare);
            } else if let Some(buf) = self.take_spare_buffer(needed) {
                scratch.bgra = buf;
            } else {
                scratch.bgra = Vec::with_capacity(needed);
            }
        }
        scratch.bgra.resize(needed, 0);
    }

    /// The one-second tick: stats, placeholder, ladder, discovery beacon.
    fn spawn_stats(self: &Arc<Self>) {
        let runtime = self.clone();
        std::thread::spawn(move || {
            let mut last_beacon = 0i64;
            let mut tick_count: u64 = 0;
            while runtime.running.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(1000));
                if runtime.input_slots.load(Ordering::Acquire) == usize::MAX {
                    continue;
                }
                tick_count = tick_count.wrapping_add(1);
                let now = now_ms();

                // --- placeholder after a grace period with no frames (once per disconnect)
                let last_frame = runtime.last_frame_at_ms.load(Ordering::Relaxed);
                if runtime.vcam_enabled.load(Ordering::Relaxed)
                    && last_frame > 0
                    && now - last_frame > 3000
                    && !runtime.placeholder_published.load(Ordering::Relaxed)
                {
                    let mut writer = runtime.writer.lock();
                    if let Some(writer) = writer.as_mut() {
                        if writer.publish_placeholder("no frames for 3s").is_ok() {
                            runtime.placeholder_published.store(true, Ordering::Relaxed);
                        }
                    }
                }

                // --- ping, so the round trip can be measured accurately on socket write
                if runtime.session.phone_is_streaming() {
                    let sent_at = runtime.session.ping_sent_at_us.load(Ordering::Acquire);
                    if sent_at != 0 && now_us().saturating_sub(sent_at) >= 1_500_000 {
                        // A ping with no pong after 1.5 s means the link stalled, not healthy.
                        runtime.session.ping_sent_at_us.store(0, Ordering::Release);
                        runtime.session.rtt_us.store(0, Ordering::Relaxed);
                    }
                    let nonce = runtime.ping_nonce_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    runtime.send_to_phone(DesktopToPhone::Ping {
                        server_nonce: nonce,
                    });

                    runtime.tick_quality();
                }

                if let Some(vision) = runtime.vision.get() {
                    runtime.sync_ml_status_from_vision(vision);
                }
                runtime.expire_gesture_chip_if_due(now);

                // --- the beacon, so a phone on its search screen can find us
                if now - last_beacon >= BEACON_INTERVAL_MS {
                    last_beacon = now;
                    runtime.broadcast_beacon();
                }

                // --- live USB polling every 2 ticks when adb is located.
                // With track-devices connected this only re-reads the pushed
                // cache (the push itself calls `poll_usb` immediately); the
                // subprocess path runs only while no push has ever arrived.
                if tick_count % 2 == 0
                    && runtime.state.lock().settings.auto_connect_usb
                    && runtime.adb.lock().is_some()
                {
                    runtime.poll_usb();
                }

                if runtime.state.lock().expire_toast_if_due(now) {
                    runtime.has_active_toast.store(false, Ordering::Relaxed);
                    runtime.bump_state_version();
                }

                runtime.sync_stage_stats();
                runtime.broadcast_state();
            }
        });
    }

    /// One adaptive-ladder tick (including emergency thermal protection in manual mode).
    fn tick_quality(&self) {
        let mut quality = self.quality.lock();
        let adaptive_enabled = quality.enabled();

        let max_rung = {
            let state = self.state.lock();
            effective_max_rung(&state.settings, state.capabilities.as_ref())
        };

        let current = self
            .session
            .phone_state
            .lock()
            .as_ref()
            .and_then(|s| QualityRung::for_stream(&s.actual_resolution, s.actual_fps))
            .unwrap_or_else(|| quality.current());

        let thermal = self.session.thermal();
        let now = now_ms();

        if !adaptive_enabled {
            drop(quality);
            if thermal.is_critical() {
                let last_step = self.last_manual_thermal_step_ms.load(Ordering::Relaxed);
                if now.saturating_sub(last_step) >= MANUAL_THERMAL_COOLDOWN_MS {
                    if let Some(target) = current.step_down() {
                        self.last_manual_thermal_step_ms
                            .store(now, Ordering::Relaxed);
                        tracing::warn!(
                            "emergency thermal override in manual mode: stepping down to {}",
                            target.label()
                        );
                        self.log_info(&format!(
                            "quality: {} (emergency thermal override in manual mode)",
                            target.label()
                        ));
                        self.send_to_phone(DesktopToPhone::SetVideo {
                            resolution: target.resolution().into(),
                            fps: phonecam_protocol::FpsValue::fixed(target.fps()),
                            bitrate: target.bitrate(),
                        });
                        self.set_notice(
                            FailureCode::QualityChanged,
                            vec![("rung".into(), target.label().into())],
                            "quality-changed",
                        );
                    }
                }
            } else {
                self.last_manual_thermal_step_ms.store(0, Ordering::Relaxed);
            }
            return;
        }

        let sample = QualitySample {
            current,
            max_rung,
            dropped_percent: self.session.phone_dropped_permille.load(Ordering::Relaxed) as f64
                / 10.0,
            rtt_us: self.session.rtt_us.load(Ordering::Relaxed),
            thermal,
            decode_struggling: self
                .session
                .decode_struggling
                .swap(false, Ordering::Relaxed),
        };

        let decision = quality.observe(&sample, now);
        drop(quality);

        if let Some(target) = decision.target() {
            tracing::info!("adaptive quality: {} ({})", target.label(), decision.reason);
            self.log_info(&format!(
                "quality: {} ({})",
                target.label(),
                decision.reason
            ));
            self.send_to_phone(DesktopToPhone::SetVideo {
                resolution: target.resolution().into(),
                fps: phonecam_protocol::FpsValue::fixed(target.fps()),
                bitrate: target.bitrate(),
            });
            self.set_notice(
                FailureCode::QualityChanged,
                vec![("rung".into(), target.label().into())],
                "quality-changed",
            );
        }
    }

    /// Sends a message on the control channel, if one is up.
    /// Asks the phone to start streaming.
    ///
    /// The configuration batch goes first and `start_stream` last, because the
    /// phone resolves `set_video` while it is idle at no cost, while the same
    /// command arriving once the stream is up is treated as a reconfigure that
    /// tears the encoder down and re-dials.
    pub fn start_stream(&self) {
        self.send_start_stream(true);
    }

    /// Internal stream starter. `reset_retries` is true for user/desktop initiated
    /// starts, and false for internal stepped retry attempts.
    pub fn send_start_stream(&self, reset_retries: bool) {
        if reset_retries {
            self.camera_retry.lock().reset();
            self.camera_retry_generation.fetch_add(1, Ordering::SeqCst);
        }

        let settings = self.state.lock().settings.clone();
        self.want_stream.store(true, Ordering::Relaxed);
        self.session.note_start_stream();
        self.last_frame_at_ms.store(0, Ordering::Relaxed);
        self.placeholder_published.store(false, Ordering::Relaxed);

        // Clear any previous error reported for the earlier stream attempt.
        self.session.clear_error();
        self.broadcast_state();

        let fps_value = if settings.fps == 0 {
            FpsValue::auto()
        } else {
            FpsValue::fixed(settings.fps)
        };
        let zoom = f32::from_bits(self.zoom_bits.load(Ordering::Relaxed));

        self.queue_command(DesktopToPhone::SetCamera {
            camera: settings.camera.clone(),
        });
        self.queue_command(DesktopToPhone::SetVideo {
            resolution: settings.resolution.clone(),
            fps: fps_value,
            bitrate: settings.bitrate,
        });
        self.queue_command(DesktopToPhone::SetImage {
            mirror: settings.output_mirror,
            rotation: settings.output_rotation,
            zoom,
        });
        self.queue_command(DesktopToPhone::SetScreen {
            mode: settings.screen_mode,
        });
        self.queue_command(DesktopToPhone::SetAntiFlicker {
            mode: settings.anti_flicker,
        });
        self.queue_command(DesktopToPhone::SetExposure {
            compensation: settings.exposure,
        });
        self.queue_command(DesktopToPhone::SetWhiteBalance {
            kelvin: settings.white_balance_kelvin,
        });
        self.queue_command(DesktopToPhone::SetFocus {
            distance: settings.focus_distance,
        });
        self.queue_command(DesktopToPhone::SetAudioStream {
            enabled: settings.stream_audio,
        });
        self.queue_command(DesktopToPhone::SetQualityMode {
            mode: settings.quality_mode,
        });
        self.queue_command(DesktopToPhone::StartStream);
    }

    /// Selects a phone camera immediately, persisting settings and sending `set_camera`.
    pub fn set_camera(&self, id: String) {
        self.zoom_bits.store(1.0f32.to_bits(), Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.camera = id.clone();
            let _ = crate::settings::save(&state.settings);
        }
        self.send_to_phone(DesktopToPhone::SetCamera { camera: id });
        self.broadcast_state();
    }

    /// Updates stream video parameters (`fps: None` or `Some(0)` maps to `"auto"`),
    /// persists settings, resets adaptive streaks (switching to Manual when an explicit
    /// resolution or FPS is chosen), and immediately queues `set_video`.
    pub fn set_video(&self, resolution: String, fps: Option<u32>, bitrate: u64) {
        let clamped_fps = fps.filter(|&f| f > 0).unwrap_or(0);
        let fps_value = if clamped_fps == 0 {
            FpsValue::auto()
        } else {
            FpsValue::fixed(clamped_fps)
        };
        let explicit_manual = !resolution.trim().eq_ignore_ascii_case("auto") || clamped_fps > 0;
        let switched_to_manual = {
            let mut quality = self.quality.lock();
            quality.reset_pending_and_streaks();
            if explicit_manual && quality.enabled() {
                quality.set_enabled(false);
                true
            } else {
                false
            }
        };
        *self.last_downgraded.lock() = None;
        {
            let mut state = self.state.lock();
            state.settings.resolution = resolution.clone();
            state.settings.fps = clamped_fps;
            state.settings.bitrate = bitrate;
            if explicit_manual {
                state.settings.quality_mode = QualityMode::Manual;
            }
            let _ = crate::settings::save(&state.settings);
        }
        if switched_to_manual {
            self.send_to_phone(DesktopToPhone::SetQualityMode {
                mode: QualityMode::Manual,
            });
        }
        self.send_to_phone(DesktopToPhone::SetVideo {
            resolution,
            fps: fps_value,
            bitrate,
        });
        self.broadcast_state();
    }

    /// Toggles the phone torch immediately.
    pub fn set_torch(&self, enabled: bool) {
        if let Some(phone) = self.session.phone_state.lock().as_mut() {
            phone.torch = enabled;
        }
        self.send_to_phone(DesktopToPhone::SetTorch { enabled });
        self.broadcast_state();
    }

    /// Updates digital zoom immediately via `set_image`.
    pub fn set_zoom(&self, zoom: f32) {
        let (mirror, rotation, min_zoom, max_zoom) = {
            let state = self.state.lock();
            let active_camera = state
                .core
                .as_ref()
                .and_then(|c| c.phone.as_ref())
                .map(|p| p.camera.as_str())
                .unwrap_or(state.settings.camera.as_str());
            let cam_cap = state.capabilities.as_ref().and_then(|caps| {
                caps.cameras
                    .iter()
                    .find(|c| c.id == active_camera || c.facing.as_str() == active_camera)
                    .or_else(|| caps.cameras.first())
            });
            let min_z = cam_cap
                .map(|c| if c.min_zoom > 0.0 { c.min_zoom } else { 1.0 })
                .unwrap_or(0.5);
            let max_z = cam_cap
                .map(|c| {
                    if c.max_zoom > min_z {
                        c.max_zoom
                    } else {
                        (min_z + 1.0).max(8.0)
                    }
                })
                .unwrap_or(10.0);
            (
                state.settings.output_mirror,
                state.settings.output_rotation % 360,
                min_z,
                max_z,
            )
        };
        let safe_zoom = if zoom.is_finite() { zoom } else { 1.0 };
        let clamped = safe_zoom.clamp(min_zoom, max_zoom);
        self.zoom_bits.store(clamped.to_bits(), Ordering::Relaxed);
        if let Some(phone) = self.session.phone_state.lock().as_mut() {
            phone.zoom = clamped;
        }
        self.send_to_phone(DesktopToPhone::SetImage {
            mirror,
            rotation,
            zoom: clamped,
        });
        self.broadcast_state();
    }

    /// Updates the phone's screen mode immediately and persists settings.
    pub fn set_screen_mode(&self, mode: ScreenMode) {
        {
            let mut state = self.state.lock();
            state.settings.screen_mode = mode;
            let _ = crate::settings::save(&state.settings);
        }
        self.send_to_phone(DesktopToPhone::SetScreen { mode });
        self.broadcast_state();
    }

    /// Sets camera antibanding / anti-flicker mode (Auto, 50Hz, 60Hz, Off).
    pub fn set_anti_flicker(&self, mode: AntiFlickerMode) {
        {
            let mut state = self.state.lock();
            state.settings.anti_flicker = mode;
            let _ = crate::settings::save(&state.settings);
            if let Some(phone) = self.session.phone_state.lock().as_mut() {
                phone.anti_flicker = mode;
            }
        }
        self.send_to_phone(DesktopToPhone::SetAntiFlicker { mode });
        self.broadcast_state();
    }

    /// Switches adaptive quality mode (`auto = true` -> `Auto`, `false` -> `Manual`),
    /// persists settings, and notifies the phone immediately.
    pub fn set_quality_mode(&self, auto: bool) {
        let mode = if auto {
            QualityMode::Auto
        } else {
            QualityMode::Manual
        };
        self.quality.lock().set_enabled(auto);
        {
            let mut state = self.state.lock();
            state.settings.quality_mode = mode;
            let _ = crate::settings::save(&state.settings);
        }
        self.send_to_phone(DesktopToPhone::SetQualityMode { mode });
        self.broadcast_state();
    }

    /// Updates runtime log verbosity, reloads the tracing filter, and persists settings.
    pub fn set_log_level(&self, level: LogLevel) {
        {
            let mut state = self.state.lock();
            state.settings.log_level = level;
            let _ = crate::settings::save(&state.settings);
        }
        crate::logging::set_level(level);
        self.broadcast_state();
    }

    /// Sets camera exposure compensation in EV steps.
    pub fn set_exposure(&self, compensation: i32) {
        {
            let mut state = self.state.lock();
            state.settings.exposure = compensation;
            let _ = crate::settings::save(&state.settings);
        }
        self.send_to_phone(DesktopToPhone::SetExposure { compensation });
        self.broadcast_state();
    }

    /// Sets camera white balance color temperature in Kelvin (or None for auto).
    pub fn set_white_balance(&self, kelvin: Option<u32>) {
        {
            let mut state = self.state.lock();
            state.settings.white_balance_kelvin = kelvin;
            let _ = crate::settings::save(&state.settings);
        }
        self.send_to_phone(DesktopToPhone::SetWhiteBalance { kelvin });
        self.broadcast_state();
    }

    /// Sets manual lens focus distance in diopters (or None for continuous autofocus).
    pub fn set_focus(&self, distance: Option<f32>) {
        {
            let mut state = self.state.lock();
            state.settings.focus_distance = distance;
            let _ = crate::settings::save(&state.settings);
        }
        self.send_to_phone(DesktopToPhone::SetFocus { distance });
        self.broadcast_state();
    }

    /// Enables or disables phone audio stream channel.
    pub fn set_audio_stream(&self, enabled: bool) {
        {
            let mut state = self.state.lock();
            state.settings.stream_audio = enabled;
            if !enabled {
                state.audio_level = 0.0;
            }
            let _ = crate::settings::save(&state.settings);
        }
        self.send_to_phone(DesktopToPhone::SetAudioStream { enabled });
        self.broadcast_state();
    }

    /// Sets the target Windows audio playback device (`None` = monitor-only VU meter,
    /// `Some("default")` = Windows default device, or exact device name).
    pub fn set_audio_output_device(&self, device: Option<String>) {
        let normalized = crate::audio_out::normalize_output_device(device.as_deref());
        {
            let mut state = self.state.lock();
            state.settings.audio_output_device = normalized;
            let _ = crate::settings::save(&state.settings);
        }
        self.audio_out_generation.fetch_add(1, Ordering::Release);
        self.broadcast_state();
    }

    /// Refreshes the list of available Windows audio playback devices.
    pub fn refresh_audio_devices(&self) {
        let devices = crate::audio_out::list_output_devices();
        {
            let mut state = self.state.lock();
            state.available_audio_devices = devices;
        }
        self.broadcast_state();
    }

    /// Sets the color grading LUT filter preset.
    pub fn set_lut_filter(&self, preset: phonecam_media::LutPreset) {
        self.lut_preset.store(lut_to_u8(preset), Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.lut_preset = preset;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Sets the 3D LUT blend intensity (`0.0..=1.0`), persisting settings cleanly.
    pub fn set_lut_strength(&self, strength: f32) {
        let clamped = if strength.is_finite() {
            strength.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.lut_strength
            .store(clamped.to_bits(), Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.lut_strength = clamped;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Loads a custom `.cube` 3D LUT file, installs it on the video pipeline, and saves its name.
    pub fn load_custom_lut(&self, path: &std::path::Path) -> Result<String, String> {
        let lut = phonecam_media::Lut3D::from_cube_file(path)?;
        let display_name = lut
            .title()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "Custom LUT".into());

        *self.custom_lut.lock() = Some(Arc::new(lut));
        self.has_custom_lut.store(true, Ordering::Release);
        crate::settings::set_custom_lut_path(Some(path));
        {
            let mut state = self.state.lock();
            state.settings.custom_lut_name = Some(display_name.clone());
            let _ = crate::settings::save(&state.settings);
        }
        self.log_info(&format!("loaded custom 3D LUT '{display_name}'"));
        self.broadcast_state();
        Ok(display_name)
    }

    /// Clears any loaded custom `.cube` 3D LUT and falls back to the selected preset.
    pub fn clear_custom_lut(&self) {
        self.has_custom_lut.store(false, Ordering::Release);
        *self.custom_lut.lock() = None;
        crate::settings::set_custom_lut_path(None);
        {
            let mut state = self.state.lock();
            state.settings.custom_lut_name = None;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures portrait bokeh background blur.
    pub fn set_portrait_blur(&self, enabled: bool, intensity: f32) {
        let clamped = if intensity.is_finite() {
            intensity.clamp(0.0, 1.0)
        } else {
            0.70
        };
        self.portrait_blur.store(enabled, Ordering::Relaxed);
        self.portrait_blur_intensity
            .store(clamped.to_bits(), Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.portrait_blur = enabled;
            state.settings.portrait_blur_intensity = clamped;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Switches virtual background mode (`Blur`, `Solid`, `ChromaKey`, or `Image`).
    pub fn set_background_mode(&self, mode: phonecam_media::BackgroundMode) {
        *self.background_mode.lock() = mode;
        self.portrait_blur.store(true, Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.background_mode = mode;
            state.settings.portrait_blur = true;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures fallback policy (`Convenience` vs `PrivacySafe` slate) when matte fails.
    pub fn set_seg_failure_policy(&self, policy: phonecam_media::SegFailurePolicy) {
        *self.seg_failure_policy.lock() = policy;
        {
            let mut state = self.state.lock();
            state.settings.seg_failure_policy = policy;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Decodes a custom background image safely outside the 60 FPS hot path and activates `Image` mode.
    pub fn load_background_image(&self, path: &std::path::Path) -> Result<String, String> {
        let rgba = decode_background_image_capped(path)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("background")
            .to_string();
        *self.source_bg_image.lock() = Some(rgba);
        self.bg_image_gen.fetch_add(1, Ordering::Release);
        *self.background_mode.lock() = phonecam_media::BackgroundMode::Image;
        self.portrait_blur.store(true, Ordering::Relaxed);
        crate::settings::set_background_image_path(Some(path));
        {
            let mut state = self.state.lock();
            state.settings.background_image_name = Some(name.clone());
            state.settings.background_mode = phonecam_media::BackgroundMode::Image;
            state.settings.portrait_blur = true;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
        Ok(name)
    }

    /// Clears any loaded custom background image and restores Blur mode cleanly.
    pub fn clear_background_image(&self) {
        *self.source_bg_image.lock() = None;
        self.bg_image_gen.fetch_add(1, Ordering::Release);
        *self.background_mode.lock() = phonecam_media::BackgroundMode::Blur;
        crate::settings::set_background_image_path(None);
        {
            let mut state = self.state.lock();
            state.settings.background_image_name = None;
            state.settings.background_mode = phonecam_media::BackgroundMode::Blur;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Controls primary face metering independently of the digital crop.
    pub fn set_person_metering(&self, focus: Option<bool>, exposure: Option<bool>) {
        {
            let mut state = self.state.lock();
            if let Some(on) = focus {
                state.settings.person_focus = on;
            }
            if let Some(on) = exposure {
                state.settings.face_exposure = on;
            }
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    pub fn set_auto_framing(&self, enabled: bool) {
        self.auto_framing.store(enabled, Ordering::Relaxed);
        self.auto_framing_reset_gen.fetch_add(1, Ordering::AcqRel);
        if !enabled {
            if let Some(vision) = self.vision.get() {
                vision.reset();
            }
        }
        {
            let mut state = self.state.lock();
            state.settings.auto_framing = enabled;
            if !enabled {
                state.tracking_locked = false;
            }
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Resets the One-Euro `AutoFramingTracker` and background `AsyncVisionPipeline`.
    pub fn reset_auto_framing(&self) {
        self.auto_framing_reset_gen.fetch_add(1, Ordering::AcqRel);
        if let Some(vision) = self.vision.get() {
            vision.reset();
        }
        {
            let mut state = self.state.lock();
            state.tracking_locked = false;
        }
        self.broadcast_state();
    }

    /// Persists the rule-of-thirds grid overlay toggle.
    pub fn set_show_thirds_grid(&self, enabled: bool) {
        {
            let mut state = self.state.lock();
            state.settings.show_thirds_grid = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Persists the zebra clipping toggle and mirrors it for the video thread.
    pub fn set_show_zebra_clipping(&self, enabled: bool) {
        self.show_zebra_clipping.store(enabled, Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.show_zebra_clipping = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Persists the chosen framing preset, queues it for the video thread's
    /// next tracker reset, and enables auto-framing so the preset takes effect.
    pub fn apply_framing_preset(&self, preset: phonecam_media::effects::FramingPreset) {
        {
            let mut state = self.state.lock();
            state.settings.preferred_framing_preset = preset;
            let _ = crate::settings::save(&state.settings);
        }
        self.set_auto_framing(true);
        *self.pending_framing_preset.lock() = Some(preset);
        self.auto_framing_reset_gen.fetch_add(1, Ordering::AcqRel);
        self.broadcast_state();
    }

    /// Configures OBSBOT hand gesture recognition.
    pub fn set_hand_gestures(&self, enabled: bool) {
        if !enabled {
            self.auto_framing_reset_gen.fetch_add(1, Ordering::AcqRel);
        }
        self.hand_gestures.store(enabled, Ordering::Relaxed);
        if !enabled {
            self.gesture_action_expires_at_ms
                .store(0, Ordering::Relaxed);
            if let Some(vision) = self.vision.get() {
                vision.reset();
            }
        }
        {
            let mut state = self.state.lock();
            state.settings.hand_gestures = enabled;
            if !enabled {
                state.active_gesture = None;
                state.gesture_action = None;
                state.gesture_hold_progress = 0.0;
                state.gesture_candidate = None;
            }
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Mirror just the desktop processing preferences, never the phone transport
    /// or preview/output settings, into the isolated capture session.
    pub fn sync_local_effects(&self, settings: &phonecam_ui::views::Settings) {
        let mut state = self.state.lock();
        let mode_changed = state.settings.gesture_mode != settings.gesture_mode;
        let reset = mode_changed
            || state.settings.auto_framing != settings.auto_framing
            || state.settings.hand_gestures != settings.hand_gestures
            || state.settings.ar_overlay_mode != settings.ar_overlay_mode;
        state.settings.gesture_mode = settings.gesture_mode;
        state.settings.hand_gestures = settings.hand_gestures;
        state.settings.auto_framing = settings.auto_framing;
        state.settings.portrait_blur = settings.portrait_blur;
        state.settings.portrait_blur_intensity = settings.portrait_blur_intensity;
        state.settings.background_mode = settings.background_mode;
        state.settings.ar_overlay_mode = settings.ar_overlay_mode;
        state.settings.ar_opacity = settings.ar_opacity;
        self.sync_cached_settings_from_state(&state);
        drop(state);
        *self.background_mode.lock() = settings.background_mode;
        self.ar_overlay_mode.store(
            ar_overlay_to_u8(settings.ar_overlay_mode),
            Ordering::Release,
        );
        self.ar_opacity
            .store(settings.ar_opacity, Ordering::Release);
        if reset {
            self.auto_framing_reset_gen.fetch_add(1, Ordering::AcqRel);
            if let Some(v) = self.vision.get() {
                v.reset();
                if mode_changed {
                    v.set_gesture_mode(settings.gesture_mode);
                }
            }
        }
    }

    /// Switch between the core and expanded gesture sets.
    pub fn set_gesture_mode(&self, mode: phonecam_media::GestureMode) {
        self.auto_framing_reset_gen.fetch_add(1, Ordering::AcqRel);
        if let Some(vision) = self.vision.get() {
            vision.set_gesture_mode(mode);
        }
        {
            let mut state = self.state.lock();
            state.settings.gesture_mode = mode;
            state.active_gesture = None;
            state.gesture_action = None;
            state.gesture_hold_progress = 0.0;
            state.gesture_candidate = None;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures multi-face union group framing.
    pub fn set_group_framing(&self, enabled: bool) {
        if let Some(vision) = self.vision.get() {
            vision.set_group_framing(enabled);
        }
        {
            let mut state = self.state.lock();
            state.settings.group_framing = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures the optional Studio Vignette filter (`vignette_enabled`).
    pub fn set_vignette(&self, enabled: bool) {
        self.vignette_enabled.store(enabled, Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.vignette_enabled = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures 2D facial-landmark AR overlays (`Off` by default).
    pub fn set_ar_opacity(&self, value: u8) {
        let value = value.clamp(20, 100);
        self.ar_opacity.store(value, Ordering::Release);
        let settings = {
            let mut state = self.state.lock();
            state.settings.ar_opacity = value;
            state.settings.clone()
        };
        let _ = crate::settings::save(&settings);
        self.bump_state_version();
    }
    pub fn set_ar_overlay_mode(&self, mode: phonecam_media::ArOverlayMode) {
        let previous = u8_to_ar_overlay(
            self.ar_overlay_mode
                .swap(ar_overlay_to_u8(mode), Ordering::AcqRel),
        );
        if (mode == phonecam_media::ArOverlayMode::Pointer)
            != (previous == phonecam_media::ArOverlayMode::Pointer)
        {
            if let Some(vision) = self.vision.get() {
                vision.reset();
            }
        }
        {
            let mut state = self.state.lock();
            state.settings.ar_overlay_mode = mode;
            state.active_gesture = None;
            state.gesture_candidate = None;
            state.gesture_hold_progress = 0.0;
            state.gesture_action = None;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Begins capturing personal calibration samples for `gesture` over subsequent frames.
    pub fn start_gesture_calibration(&self, gesture: phonecam_media::HandGesture) {
        if gesture == phonecam_media::HandGesture::None {
            return;
        }
        let vision = self.vision();
        self.calibrating_active.store(true, Ordering::Release);
        vision.start_gesture_calibration(gesture, 5);
        {
            let mut state = self.state.lock();
            state.calibration_samples = 0;
            state.calibrating_gesture = Some(gesture);
        }
        self.broadcast_state();
    }

    pub fn cancel_gesture_practice(&self) {
        if let Some(vision) = self.vision.get() {
            vision.cancel_practice();
        }
        self.calibrating_active.store(false, Ordering::Release);
        {
            let mut state = self.state.lock();
            state.calibrating_gesture = None;
            state.calibration_samples = 0;
            state.set_toast("Practice cancelled. Previous samples kept.", 2200);
        }
        self.bump_state_version();
    }

    /// Clears saved personal gesture prototypes (`None` clears all poses) and updates disk.
    pub fn clear_gesture_calibration(&self, gesture: Option<phonecam_media::HandGesture>) {
        self.calibrating_active.store(false, Ordering::Release);
        if let Some(vision) = self.vision.get() {
            vision.clear_gesture_calibration(gesture);
        } else {
            let mut bank = crate::settings::load_gesture_prototypes();
            match gesture {
                Some(g) => bank.clear_gesture(g),
                None => bank.clear(),
            }
            if crate::settings::save_gesture_prototypes(&bank).is_err() {
                self.state
                    .lock()
                    .set_toast("Could not clear saved gestures. Check disk access.", 2500);
                self.bump_state_version();
                return;
            }
            let counts = bank.core_three_counts();
            {
                let mut state = self.state.lock();
                state.prototype_counts = counts;
                state.calibrating_gesture = None;
            }
            self.broadcast_state();
            return;
        }
        {
            let mut state = self.state.lock();
            state.calibrating_gesture = None;
            if gesture.is_none() {
                state.prototype_counts = [0, 0, 0];
            }
        }
        self.broadcast_state();
    }

    /// Configures low-end AI compute policy (`PureRustOnly`, `CpuOnly`, `AutoDirectMl`).
    pub fn set_vision_compute_mode(&self, mode: phonecam_media::VisionComputeMode) {
        if let Some(vision) = self.vision.get() {
            vision.set_compute_mode(mode);
        }
        {
            let mut state = self.state.lock();
            state.settings.vision_compute_mode = mode;
            if self.vision.get().is_none() {
                state.ml_status = Some(
                    match mode {
                        phonecam_media::VisionComputeMode::PureRustOnly => {
                            phonecam_media::MlBackendStatus::FastCpuFallback.status_label()
                        }
                        phonecam_media::VisionComputeMode::CpuOnly => {
                            "Idle (ONNX CPU ready · 0% GPU)"
                        }
                        phonecam_media::VisionComputeMode::AutoDirectMl => "Idle (DirectML ready)",
                    }
                    .to_string(),
                );
            }
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures background vision inference rate (`15` Light vs `30` Smooth).
    pub fn set_vision_max_fps(&self, max_fps: u32) {
        let clamped = max_fps.clamp(5, 60);
        if let Some(vision) = self.vision.get() {
            vision.set_max_fps(clamped);
        }
        {
            let mut state = self.state.lock();
            state.settings.vision_max_fps = clamped;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures Light GPU / Eco preview mode (<= 960p @ 30fps on GPUI preview only).
    pub fn set_preview_eco_mode(&self, enabled: bool) {
        self.preview_eco_mode.store(enabled, Ordering::Relaxed);
        {
            let mut state = self.state.lock();
            state.settings.preview_eco_mode = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures automatic USB ADB connection upon device plug-in.
    pub fn set_auto_connect_usb(&self, enabled: bool) {
        if !enabled {
            *self.last_auto_usb_serial.lock() = None;
        }
        {
            let mut state = self.state.lock();
            state.settings.auto_connect_usb = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures minimize to system tray behavior on window close.
    pub fn set_minimize_to_tray(&self, enabled: bool) {
        {
            let mut state = self.state.lock();
            state.settings.minimize_to_tray = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures automatically starting the stream when a phone connects.
    pub fn set_auto_start_stream(&self, enabled: bool) {
        {
            let mut state = self.state.lock();
            state.settings.auto_start_stream = enabled;
            let _ = crate::settings::save(&state.settings);
        }
        self.broadcast_state();
    }

    /// Configures automatically matching desktop output rotation to the phone's orientation.
    pub fn set_auto_rotate(&self, enabled: bool) {
        let mut applied_now = false;
        let mirror = {
            let mut state = self.state.lock();
            state.settings.auto_rotate = enabled;
            let _ = crate::settings::save(&state.settings);
            state.settings.output_mirror
        };
        if enabled {
            let orientation = self
                .session
                .phone_state
                .lock()
                .as_ref()
                .and_then(|p| p.orientation);
            if let Some(deg) = orientation {
                let target_rot = deg % 360;
                if matches!(target_rot, 0 | 90 | 180 | 270) {
                    self.sync_output_transform(mirror, target_rot);
                    applied_now = true;
                }
            }
        }
        if !applied_now {
            self.broadcast_state();
        }
    }

    /// Asks the phone to stop, leaving the virtual camera running.
    pub fn stop_stream(&self) {
        self.want_stream.store(false, Ordering::Relaxed);
        self.session.note_stop_stream();
        self.camera_retry_active.store(false, Ordering::Relaxed);
        self.camera_retry.lock().reset();
        self.camera_retry_generation.fetch_add(1, Ordering::SeqCst);
        self.queue_command(DesktopToPhone::StopStream);
        self.broadcast_state();
    }

    /// Checks whether an error is a camera startup failure eligible for stepped retry.
    pub fn is_camera_start_failure(&self, code: &str, message: &str) -> bool {
        if self.session.live_frame_seen.load(Ordering::Relaxed) {
            return false;
        }
        code == "stream_failed"
            || code.contains("camera")
            || message.to_lowercase().contains("camera")
    }

    /// Retries a camera start failure with stepped delays (upstream 8f58170).
    pub fn retry_camera_start(self: &Arc<Self>, code: &str, message: &str) -> bool {
        self.camera_retry_active.store(true, Ordering::Relaxed);
        let delay_opt = {
            let mut retry = self.camera_retry.lock();
            retry.record_failure()
        };

        if let Some(delay) = delay_opt {
            let (attempt, max) = {
                let retry = self.camera_retry.lock();
                (retry.failures(), retry.max_failures())
            };
            let delay_ms = delay.as_millis();
            let log_msg =
                format!("camera start failed ({message}); retry {attempt}/{max} in {delay_ms}ms");
            self.log_info(&log_msg);
            tracing::warn!("{log_msg}");

            self.session.set_error(code, message);
            *self.session.phase.lock() = StreamPhase::Connecting;
            self.broadcast_state();

            let generation = self.camera_retry_generation.fetch_add(1, Ordering::SeqCst) + 1;
            let runtime = self.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                if runtime.running.load(Ordering::Relaxed)
                    && runtime.camera_retry_generation.load(Ordering::SeqCst) == generation
                    && runtime.session.stream_wanted.load(Ordering::Relaxed)
                    && !runtime.session.live_frame_seen.load(Ordering::Relaxed)
                {
                    tracing::info!("retrying camera start now");
                    runtime.send_start_stream(false);
                }
            });
            true
        } else {
            let max = self.camera_retry.lock().max_failures();
            let log_msg =
                format!("camera start failed ({message}); retry limit reached ({max} attempts)");
            self.log_info(&log_msg);
            tracing::error!("{log_msg}");
            false
        }
    }

    /// Queues a command for the control channel, from any thread.
    pub fn queue_command(&self, message: DesktopToPhone) {
        self.send_to_phone(message);
    }

    fn send_to_phone(&self, message: DesktopToPhone) {
        let mut outbox = self.outbox.lock();
        // Coalesce rapid control changes so the phone isn't flooded with obsolete commands
        match &message {
            DesktopToPhone::StartStream => {
                outbox.retain(|m| {
                    !matches!(m, DesktopToPhone::StopStream | DesktopToPhone::StartStream)
                });
            }
            DesktopToPhone::StopStream => {
                outbox.retain(|m| {
                    !matches!(m, DesktopToPhone::StartStream | DesktopToPhone::StopStream)
                });
            }
            DesktopToPhone::SetVideo { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetVideo { .. }));
            }
            DesktopToPhone::SetCamera { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetCamera { .. }));
            }
            DesktopToPhone::SetImage { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetImage { .. }));
            }
            DesktopToPhone::SetExposure { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetExposure { .. }));
            }
            DesktopToPhone::SetWhiteBalance { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetWhiteBalance { .. }));
            }
            DesktopToPhone::SetFocus { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetFocus { .. }));
            }
            DesktopToPhone::SetFocusRegion { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetFocusRegion { .. }));
            }
            DesktopToPhone::RequestKeyframe => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::RequestKeyframe));
            }
            DesktopToPhone::SetAntiFlicker { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetAntiFlicker { .. }));
            }
            DesktopToPhone::SetScreen { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetScreen { .. }));
            }
            DesktopToPhone::SetTorch { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetTorch { .. }));
            }
            DesktopToPhone::SetQualityMode { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetQualityMode { .. }));
            }
            DesktopToPhone::SetAudioStream { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::SetAudioStream { .. }));
            }
            DesktopToPhone::Ping { .. } => {
                outbox.retain(|m| !matches!(m, DesktopToPhone::Ping { .. }));
            }
            _ => {}
        }
        if outbox.len() < 256 {
            outbox.push(message);
        }
    }

    /// Sends everything queued for the phone. Called by the control loop, which
    /// is the only owner of the socket.
    pub fn flush_pending(&self, conn: &Connection) {
        let commands: Vec<DesktopToPhone> = {
            let mut outbox = self.outbox.lock();
            std::mem::take(&mut *outbox)
        };
        let mut iter = commands.into_iter();
        while let Some(command) = iter.next() {
            if let Some(bytes) = control_frame(&command) {
                let ping_nonce = match &command {
                    DesktopToPhone::Ping { server_nonce } => Some(*server_nonce),
                    _ => None,
                };
                if let Some(nonce) = ping_nonce {
                    // Stamp the exact instant Ping hits the TCP socket (not pre-outbox) so
                    // RTT never includes the control read-timeout idle interval.
                    self.last_ping_nonce.store(nonce, Ordering::Release);
                    self.session
                        .ping_sent_at_us
                        .store(now_us(), Ordering::Release);
                }
                if !conn.write_all(&bytes) {
                    if ping_nonce.is_some() {
                        self.session.ping_sent_at_us.store(0, Ordering::Release);
                    }
                    // Preserve the failed command and all remaining commands in order,
                    // ahead of any newer commands queued concurrently.
                    let mut rest = Vec::with_capacity(1 + iter.len());
                    rest.push(command);
                    rest.extend(iter);
                    let newly_queued = {
                        let mut outbox = self.outbox.lock();
                        let newer = std::mem::take(&mut *outbox);
                        *outbox = rest;
                        newer
                    };
                    for newer in newly_queued {
                        self.send_to_phone(newer);
                    }
                    break;
                }
            }
        }
    }

    /// The UDP discovery beacon, one per interface plus the limited broadcast.
    fn broadcast_beacon(&self) {
        let Ok(socket) = DiscoverySocket::bind(0) else {
            return;
        };
        let pairing = self.pairing.lock();
        let open = pairing.is_open(now_ms());
        let pairing_id = pairing.pairing_id().map(|s| s.to_string());
        drop(pairing);

        let hosts = local_ipv4_addresses();
        let paired: Vec<String> = self
            .registry
            .lock()
            .iter()
            .map(|r| r.device_id.clone())
            .collect();

        for host in &hosts {
            let beacon = DesktopBeacon::new(
                &self.server_id,
                &self.server_name,
                host,
                self.port.load(Ordering::Relaxed) as u16,
                open,
                pairing_id.clone(),
                paired.clone(),
                !self.session.device_id.lock().is_empty(),
                env!("CARGO_PKG_VERSION"),
            )
            .with_tls_cert_sha256(Some(self.tls_cert_sha256().to_string()))
            .with_capabilities(phonecam_protocol::protocol_capabilities());
            if let Ok(json) = serde_json::to_vec(&beacon) {
                let directed: Vec<std::net::Ipv4Addr> = host
                    .parse::<std::net::Ipv4Addr>()
                    .ok()
                    .filter(|ip| !ip.is_loopback())
                    .map(|ip| {
                        let oct = ip.octets();
                        vec![std::net::Ipv4Addr::new(oct[0], oct[1], oct[2], 255)]
                    })
                    .unwrap_or_default();
                socket.broadcast(&json, DISCOVERY_PORT, &directed);
            }
        }
    }

    /// Receives phone beacons, so the pairing screen can say whether any phone
    /// is on this network.
    fn spawn_discovery(self: &Arc<Self>) {
        let runtime = self.clone();
        std::thread::spawn(move || {
            let Ok(socket) = DiscoverySocket::bind(DISCOVERY_PORT) else {
                tracing::warn!("discovery unavailable; pair by QR code instead");
                return;
            };
            let mut probe_buckets: std::collections::HashMap<std::net::IpAddr, (i64, u32)> =
                std::collections::HashMap::new();
            while runtime.running.load(Ordering::Relaxed) {
                let Some((data, addr)) = socket.recv() else {
                    continue;
                };
                let Ok(value) = serde_json::from_slice::<serde_json::Value>(&data) else {
                    continue;
                };
                if value.get("t").and_then(|t| t.as_str()) == Some("phonecam.probe") {
                    let t_ms = now_ms();
                    if probe_buckets.len() >= 256 {
                        probe_buckets.retain(|_, (start, _)| t_ms.saturating_sub(*start) < 1_000);
                        if probe_buckets.len() >= 256 {
                            continue;
                        }
                    }
                    let entry = probe_buckets.entry(addr.ip()).or_insert((t_ms, 0));
                    if t_ms.saturating_sub(entry.0) >= 1_000 {
                        *entry = (t_ms, 0);
                    }
                    if entry.1 >= 2 {
                        continue;
                    }
                    entry.1 += 1;

                    let pairing = runtime.pairing.lock();
                    let open = pairing.is_open(now_ms());
                    let pairing_id = pairing.pairing_id().map(|s| s.to_string());
                    drop(pairing);

                    let hosts = local_ipv4_addresses();
                    let paired: Vec<String> = runtime
                        .registry
                        .lock()
                        .iter()
                        .map(|r| r.device_id.clone())
                        .collect();

                    let sender_ip = addr.ip().to_string();
                    let best_host = hosts
                        .iter()
                        .find(|h| {
                            let h_prefix = h.rsplit_once('.').map(|(p, _)| p);
                            let s_prefix = sender_ip.rsplit_once('.').map(|(p, _)| p);
                            h_prefix.is_some() && h_prefix == s_prefix
                        })
                        .cloned()
                        .unwrap_or_else(|| {
                            hosts.first().cloned().unwrap_or_else(|| "127.0.0.1".into())
                        });

                    let beacon = DesktopBeacon::new(
                        &runtime.server_id,
                        &runtime.server_name,
                        best_host,
                        runtime.port.load(Ordering::Relaxed) as u16,
                        open,
                        pairing_id,
                        paired,
                        !runtime.session.device_id.lock().is_empty(),
                        env!("CARGO_PKG_VERSION"),
                    )
                    .with_tls_cert_sha256(Some(runtime.tls_cert_sha256().to_string()))
                    .with_capabilities(phonecam_protocol::protocol_capabilities());
                    if let Ok(json) = serde_json::to_vec(&beacon) {
                        socket.send_to(&json, addr);
                    }
                    continue;
                }
                if value.get("t").and_then(|t| t.as_str()) != Some("phonecam.beacon") {
                    continue;
                }
                if value.get("role").and_then(|r| r.as_str()) != Some("phone") {
                    continue;
                }

                let phone = NearbyPhone {
                    device_id: value
                        .get("deviceId")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .into(),
                    name: value
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .into(),
                    model: value
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .into(),
                    address: addr.ip().to_string(),
                    android_version: value
                        .get("androidVersion")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0) as i32,
                    streaming: value
                        .get("streaming")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                };

                let mut state = runtime.state.lock();
                if let Some(core) = &mut state.core {
                    match core
                        .nearby_phones
                        .iter_mut()
                        .find(|p| p.device_id == phone.device_id)
                    {
                        Some(existing) => *existing = phone,
                        None => core.nearby_phones.push(phone),
                    }
                }
            }
        });
    }

    /// Arms a fresh QR token and returns the payloads to render.
    pub fn arm_pairing(&self) -> Vec<String> {
        let token = self
            .pairing
            .lock()
            .arm(phonecam_protocol::PAIRING_TOKEN_TTL_MS, now_ms());
        let Some(token) = token else {
            self.log_error("pairing_failed", "secure random generation failed");
            return Vec::new();
        };

        let hosts = local_ipv4_addresses();
        let tls_sha256 = self.tls_cert_sha256().to_string();
        let payloads: Vec<String> = hosts
            .iter()
            .filter_map(|host| {
                serde_json::to_string(&phonecam_core::pairing::build_qr_payload(
                    host,
                    self.port.load(Ordering::Relaxed) as u16,
                    &token,
                    &self.server_name,
                    &self.server_id,
                    Some(&tls_sha256),
                ))
                .ok()
            })
            .collect();

        let mut state = self.state.lock();
        if let Some(core) = &mut state.core {
            core.pairing.open = true;
            core.pairing.pairing_id = self.pairing.lock().pairing_id().map(|s| s.to_string());
            core.pairing.expires_at = Some(self.pairing.lock().expires_at_ms());
            core.pairing.hosts = hosts;
            core.pairing.qr_payloads = payloads.clone();
            core.pairing.tls_cert_sha256 = Some(tls_sha256);
        }
        drop(state);
        self.bump_state_version();
        payloads
    }

    pub fn disarm_pairing(&self) {
        self.pairing.lock().disarm();
        let mut state = self.state.lock();
        if let Some(core) = &mut state.core {
            core.pairing.open = false;
            core.pairing.pairing_id = None;
            core.pairing.expires_at = None;
            core.pairing.qr_payloads.clear();
        }
        drop(state);
        self.bump_state_version();
    }

    /// Approves or denies the standing request.
    pub fn resolve_pair_request(&self, approved: bool) {
        let device_id = self
            .state
            .lock()
            .pairing_prompt
            .as_ref()
            .map(|p| p.device_id.clone());
        let Some(device_id) = device_id else {
            return;
        };

        if approved {
            self.pairing.lock().arm_for_device(
                &device_id,
                phonecam_core::session::APPROVAL_TOKEN_TTL_MS,
                now_ms(),
            );
        } else {
            self.pairing.lock().take_pending_request(&device_id);
        }

        let mut state = self.state.lock();
        state.pairing_prompt = None;
        state.dismiss_notice("pair-request");
        drop(state);
        self.bump_state_version();
    }

    pub fn set_pairing_prompt(&self, device_id: &str) {
        self.set_pairing_prompt_with_name(device_id, None);
    }

    fn set_pairing_prompt_with_name(&self, device_id: &str, advertised_name: Option<&str>) {
        let registry_name = self
            .registry
            .lock()
            .iter()
            .find(|r| r.device_id == device_id && !r.name.is_empty())
            .map(|r| r.name.clone());

        let mut state = self.state.lock();
        let nearby = state
            .core
            .as_ref()
            .and_then(|core| core.nearby_phones.iter().find(|p| p.device_id == device_id))
            .cloned();

        let name = advertised_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                nearby
                    .as_ref()
                    .map(|p| p.name.clone())
                    .filter(|s| !s.is_empty())
            })
            .or(registry_name)
            .unwrap_or_else(|| "Android phone".into());
        let model = nearby
            .map(|p| p.model)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Android".into());

        state.pairing_prompt = Some(phonecam_ui::views::state::PairingPrompt {
            device_id: device_id.to_string(),
            name,
            model,
            raised_at_ms: now_ms(),
        });
        drop(state);
        self.set_notice(FailureCode::ApprovalPending, vec![], "pair-request");
    }

    fn reconcile_video_downgrade(&self, phone_state: &phonecam_protocol::PhoneState) {
        let (requested, actual, downgraded) = {
            let state = self.state.lock();
            let req_res = state.settings.resolution.trim().to_string();
            let act_res = phone_state.actual_resolution.trim().to_string();
            let req_fps = state.settings.fps;
            let act_fps = phone_state.actual_fps;

            let is_explicit_res = !req_res.is_empty() && !req_res.eq_ignore_ascii_case("auto");
            // Only flag when streaming at a different target than requested and
            // not intentionally stepped down by adaptive quality (`phone_state.resolution`/`fps`).
            let same_asked_res = phone_state.resolution.is_empty()
                || phone_state.resolution == req_res
                || !is_explicit_res;
            let same_asked_fps = req_fps == 0 || phone_state.fps == 0 || phone_state.fps == req_fps;

            let res_downgraded =
                is_explicit_res && !act_res.is_empty() && act_res != req_res && same_asked_res;
            let fps_downgraded = req_fps > 0
                && act_fps > 0
                && same_asked_fps
                && (act_fps + 2 < req_fps
                    || (phone_state.actual_fps_mode.as_deref() == Some("fallback")
                        && act_fps < req_fps));

            let dow = phone_state.streaming && (res_downgraded || fps_downgraded);
            let (req_label, act_label) = match (res_downgraded, fps_downgraded) {
                (true, true) => (
                    format!("{req_res} @ {req_fps} fps"),
                    format!("{act_res} @ {act_fps} fps"),
                ),
                (true, false) => (req_res, act_res),
                (false, true) => {
                    if is_explicit_res {
                        (
                            format!("{req_res} @ {req_fps} fps"),
                            format!("{act_res} @ {act_fps} fps"),
                        )
                    } else {
                        (format!("{req_fps} fps"), format!("{act_fps} fps"))
                    }
                }
                (false, false) => (req_res, act_res),
            };
            (req_label, act_label, dow)
        };

        let mut last = self.last_downgraded.lock();
        if downgraded {
            let pair = (requested.clone(), actual.clone());
            if last.as_ref() != Some(&pair) {
                *last = Some(pair);
                drop(last);
                self.set_notice(
                    FailureCode::ResolutionDowngraded,
                    vec![("requested".into(), requested), ("actual".into(), actual)],
                    "resolution-downgraded",
                );
            }
        } else if last.take().is_some() {
            drop(last);
            self.state.lock().dismiss_notice("resolution-downgraded");
            self.bump_state_version();
        }
    }

    fn clear_pairing_prompt(&self) {
        let mut state = self.state.lock();
        state.pairing_prompt = None;
        state.dismiss_notice("pair-request");
        drop(state);
        self.bump_state_version();
    }

    /// Forgets a paired device: removes it from credentials and registry, saves settings,
    /// and tears down active session if it matches.
    pub fn forget_device(&self, target_id: Option<&str>) {
        let id = target_id
            .map(|s| s.to_string())
            .or_else(|| {
                let cur = self.session.device_id.lock().clone();
                if !cur.is_empty() {
                    Some(cur)
                } else {
                    None
                }
            })
            .or_else(|| self.state.lock().settings.last_device_id.clone())
            .or_else(|| self.registry.lock().first().map(|r| r.device_id.clone()));

        if let Some(id) = id {
            self.pairing.lock().forget_device(&id);
            {
                let mut registry = self.registry.lock();
                registry.retain(|r| r.device_id != id);
                persist_registry(&registry);
            }

            let is_active = {
                let cur = self.session.device_id.lock();
                !cur.is_empty() && *cur == id
            };

            if is_active {
                self.stop_stream();
                self.control_generation.fetch_add(1, Ordering::SeqCst);
                self.video_generation.fetch_add(1, Ordering::SeqCst);
                self.audio_generation.fetch_add(1, Ordering::SeqCst);
                self.session.device_id.lock().clear();
                self.session.device_name.lock().clear();
                self.session.device_model.lock().clear();
                self.session.android_version.store(0, Ordering::Relaxed);
                *self.session.transport.lock() = "none".into();
                *self.session.phone_state.lock() = None;
                self.session.live_frame_seen.store(false, Ordering::Relaxed);
                *self.session.phase.lock() = StreamPhase::Idle;
            }

            {
                let mut state = self.state.lock();
                if let Some(prompt) = &state.pairing_prompt {
                    if prompt.device_id == id {
                        state.pairing_prompt = None;
                        state.dismiss_notice("pair-request");
                    }
                }
                state.settings.last_device_id = None;
                let _ = crate::settings::save(&state.settings);
            }
        }

        self.broadcast_state();
        self.bump_state_version();
    }

    pub fn set_notice(&self, code: FailureCode, values: Vec<(String, String)>, key: &str) {
        self.state.lock().add_notice(code, values, key.to_string());
        self.bump_state_version();
    }

    pub fn log_info(&self, message: &str) {
        let redacted = phonecam_protocol::redact(message);
        crate::logging::append_file_line(LogLevel::Info, LogSource::Core, &redacted);
        self.state
            .lock()
            .push_log(LogLevel::Info, LogSource::Core, redacted);
        self.bump_state_version();
    }

    pub fn clean_user_error_message(raw: &str) -> String {
        let lower = raw.to_lowercase();
        if lower.contains("no service started")
            || lower.contains("component class") && lower.contains("not found")
            || lower.contains("phonecam app") && lower.contains("not found")
            || lower.contains("service") && lower.contains("not found")
        {
            "Could not start CamWisp on the phone. Please open the CamWisp app on your phone and try again.".to_string()
        } else if lower.contains("couldn't start video encoding")
            || lower.contains("encoder_failed")
        {
            "The phone could not start video encoding. Try switching camera or lowering the resolution.".to_string()
        } else if lower.contains("camera is in use") || lower.contains("error_camera_in_use") {
            "Camera is in use by another app on the phone. Please close other camera apps and retry.".to_string()
        } else if lower.contains("timed out") {
            "Connection timed out. Check that your phone and PC are connected to the same Wi-Fi or via USB cable.".to_string()
        } else if lower.contains("unauthorized") {
            "USB debugging authorization required. Please tap 'Allow' on your phone.".to_string()
        } else {
            raw.trim().to_string()
        }
    }

    pub fn log_error(&self, code: &str, message: &str) {
        let redacted = phonecam_protocol::redact(message);
        crate::logging::append_file_line(
            LogLevel::Error,
            LogSource::Core,
            &format!("{code}: {redacted}"),
        );
        let user_friendly = Self::clean_user_error_message(&redacted);
        {
            let mut state = self.state.lock();
            state.push_log(LogLevel::Error, LogSource::Core, redacted.clone());
            state.add_notice(
                FailureCode::Generic,
                vec![("message".into(), user_friendly.clone())],
                format!("core-error:{code}"),
            );
        }
        self.bump_state_version();
        self.session.set_error(code, &user_friendly);
    }

    /// Refreshes the snapshot the window draws.
    pub fn broadcast_state(&self) {
        let vcam_enabled = self.vcam_enabled.load(Ordering::Relaxed);
        let vcam_starting = self.vcam_starting.load(Ordering::Relaxed);
        let vcam_error = self.vcam_error.lock().clone();
        let usb_status = self.usb_status.lock().clone();
        let consumers = self
            .writer
            .lock()
            .as_ref()
            .map(|w| w.reader_count())
            .unwrap_or(0);

        let vcam_state = if vcam_starting {
            VcamState::Starting
        } else if vcam_error.is_some() && vcam_enabled {
            VcamState::Error
        } else if vcam_enabled {
            VcamState::Running
        } else {
            VcamState::Stopped
        };

        let mut state = self.state.lock();

        let device = {
            let id = self.session.device_id.lock().clone();
            if id.is_empty() {
                None
            } else {
                Some(phonecam_protocol::DeviceIdentity {
                    device_id: id,
                    name: self.session.device_name.lock().clone(),
                    model: self.session.device_model.lock().clone(),
                    android_version: self.session.android_version.load(Ordering::Relaxed) as i32,
                })
            }
        };

        let transport = match self.session.transport.lock().as_str() {
            "lan" => TransportKind::Lan,
            "usb" => TransportKind::Usb,
            _ => TransportKind::None,
        };

        let error = {
            let code = self.session.error_code.lock().clone();
            if code.is_empty() {
                None
            } else {
                Some(CoreError {
                    code,
                    message: self.session.error_message.lock().clone(),
                })
            }
        };

        let mut stats = self.session.stats.lock().clone();
        let rtt_us = self.session.rtt_us.load(Ordering::Relaxed);
        stats.latency_ms = if rtt_us > 0 {
            rtt_us as f64 / 1000.0
        } else {
            -1.0
        };
        let phase = self.session.phase();
        let phone = self.session.phone_state.lock().clone();
        let thermal = self.session.thermal();
        let _ = thermal;

        let previous = state.core.take();
        let mut core = CoreState {
            transport,
            phase,
            device,
            capabilities: state.capabilities.clone(),
            phone,
            stats,
            vcam: Some(VcamStatus {
                state: vcam_state,
                name: "CamWisp Camera".into(),
                registered: self.vcam_registered.load(Ordering::Relaxed),
                consumers,
                error: vcam_error,
            }),
            output: Some(phonecam_protocol::OutputTransform {
                mirror: state.settings.output_mirror,
                rotation: state.settings.output_rotation,
                width: state.settings.output_width,
                height: state.settings.output_height,
            }),
            usb: usb_status,
            pairing: phonecam_protocol::PairingStatus {
                tls_cert_sha256: Some(self.tls_cert_sha256().to_string()),
                ..Default::default()
            },
            error,
            log_level: state.settings.log_level,
            quality_mode: state.settings.quality_mode,
            nearby_phones: previous
                .as_ref()
                .map(|c| c.nearby_phones.clone())
                .unwrap_or_default(),
        };

        // The pairing block is owned by `arm_pairing`/`disarm_pairing`, so keep
        // whatever they set rather than clobbering it every tick.
        if let Some(previous) = &previous {
            core.pairing = previous.pairing.clone();
        }

        state.core = Some(core);
        state.vcam.backend = self.vcam_backend.lock().clone();
        state.local_ip = local_ipv4_addresses()
            .into_iter()
            .find(|ip| ip != "127.0.0.1");
        state.status = CoreStatus {
            connected: true,
            last_error: None,
            reconnect_attempt: 0,
            bytes_in: self.bytes_in.load(Ordering::Relaxed),
            connects: self.connects.load(Ordering::Relaxed),
        };
        state.reconcile_notices();
        self.sync_cached_settings_from_state(&state);
        drop(state);
        self.toast_check_needed.store(false, Ordering::Relaxed);
        self.state_version.fetch_add(1, Ordering::SeqCst);
        self.notify_ui();
    }
}

/// Unrotates an upright `u8` person segmentation matte back into the raw (pre-rotation)
/// frame coordinate space using a pre-allocated scratch buffer (zero hot-path allocations).
fn unrotate_matte_into(
    src: &[u8],
    uw: usize,
    uh: usize,
    rotation_deg: u32,
    dst: &mut Vec<u8>,
) -> Option<(usize, usize)> {
    if uw == 0 || uh == 0 || src.len() < uw * uh {
        return None;
    }
    let rot = rotation_deg % 360;
    let (dw, dh) = match rot {
        90 | 270 => (uh, uw),
        _ => (uw, uh),
    };
    let needed = dw * dh;
    dst.resize(needed, 0);
    match rot {
        90 => {
            // Forward 90 CW maps raw (rx, ry) -> upright (ux = dh - 1 - ry, uy = rx)
            // wait: in ml_vision::sample_upright_bgr, rot 90 reads (sx = uy, sy = src_h - 1 - ux)
            // so upright (ux, uy) came from raw (dx = uy, dy = dh - 1 - ux).
            for uy in 0..uh {
                let row = uy * uw;
                for ux in 0..uw {
                    let dx = uy;
                    let dy = dh - 1 - ux;
                    dst[dy * dw + dx] = src[row + ux];
                }
            }
        }
        180 => {
            for uy in 0..uh {
                let row = uy * uw;
                let dy = dh - 1 - uy;
                let dst_row = dy * dw;
                for ux in 0..uw {
                    dst[dst_row + (dw - 1 - ux)] = src[row + ux];
                }
            }
        }
        270 => {
            // In ml_vision::sample_upright_bgr, rot 270 reads (sx = src_w - 1 - uy, sy = ux)
            // so upright (ux, uy) came from raw (dx = dw - 1 - uy, dy = ux).
            for uy in 0..uh {
                let row = uy * uw;
                for ux in 0..uw {
                    let dx = dw - 1 - uy;
                    let dy = ux;
                    dst[dy * dw + dx] = src[row + ux];
                }
            }
        }
        _ => {
            dst[..needed].copy_from_slice(&src[..needed]);
        }
    }
    Some((dw, dh))
}

#[cfg(windows)]
fn windows_os_name() -> String {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    #[repr(C)]
    struct OSVERSIONINFOEXW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
        w_service_pack_major: u16,
        w_service_pack_minor: u16,
        w_suite_mask: u16,
        w_product_type: u8,
        w_reserved: u8,
    }
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOEXW) -> i32;
    // SAFETY: `ntdll.dll` is always loaded in Win32 processes, `RtlGetVersion` matches the
    // `RtlGetVersionFn` ABI, and `info` is zeroed with `dw_os_version_info_size` initialized.
    unsafe {
        if let Ok(ntdll) = GetModuleHandleA(windows::core::s!("ntdll.dll")) {
            if let Some(proc) = GetProcAddress(ntdll, windows::core::s!("RtlGetVersion")) {
                let rtl_get_version: RtlGetVersionFn = std::mem::transmute(proc);
                let mut info = std::mem::zeroed::<OSVERSIONINFOEXW>();
                info.dw_os_version_info_size = std::mem::size_of::<OSVERSIONINFOEXW>() as u32;
                if rtl_get_version(&mut info) == 0 {
                    let name = if info.dw_build_number >= 22000 {
                        "11"
                    } else {
                        "10"
                    };
                    return format!("Windows {} (build {})", name, info.dw_build_number);
                }
            }
        }
    }
    "Windows".into()
}

#[cfg(not(windows))]
fn windows_os_name() -> String {
    "Windows (emulated)".into()
}

fn human_bitrate(bits_per_second: u64) -> String {
    if bits_per_second >= 1_000_000 {
        format!("{:.1} Mbps", bits_per_second as f64 / 1_000_000.0)
    } else {
        format!("{} kbps", bits_per_second / 1000)
    }
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "CamWisp Desktop".into())
}

impl Runtime {
    /// Asks the host virtual camera backend (Windows registrar or Linux `v4l2loopback`)
    /// whether the camera is registered/available, and records its backend label.
    ///
    /// Checked at startup rather than assumed, because an interrupted install, a
    /// moved DLL or a developer build beside an installed copy all leave a camera
    /// that is not registered while the UI would otherwise claim it is.
    pub fn check_vcam(&self) {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()));

        let report = crate::vcam::check_host_vcam(exe_dir.as_deref());
        let backend_label = report.backend_label().map(str::to_string);
        *self.vcam_backend.lock() = backend_label.clone();
        {
            let mut state = self.state.lock();
            state.vcam.backend = backend_label.clone();
        }

        let registered = report.state.is_registered();
        self.vcam_registered.store(registered, Ordering::Relaxed);

        match report.state {
            crate::vcam::RegistrationState::Registered => {
                *self.vcam_error.lock() = None;
                let suffix = backend_label
                    .as_deref()
                    .map(|b| format!(" ({b})"))
                    .unwrap_or_default();
                crate::logging::append_file_line(
                    LogLevel::Info,
                    LogSource::Core,
                    &format!("virtual camera: registered and enumerable{suffix}"),
                );
            }
            crate::vcam::RegistrationState::NotRegistered { detail } => {
                // Say what the tool/probe said rather than guessing at a cause.
                crate::logging::append_file_line(
                    LogLevel::Warn,
                    LogSource::Core,
                    &format!("virtual camera not registered: {detail}"),
                );
            }
            crate::vcam::RegistrationState::Unavailable { detail } => {
                crate::logging::append_file_line(
                    LogLevel::Warn,
                    LogSource::Core,
                    &format!("virtual camera status unavailable: {detail}"),
                );
            }
        }
        self.bump_state_version();
    }

    /// Enables or disables the virtual camera, running COM registration on a background thread.
    pub fn set_vcam(&self, enabled: bool) {
        self.spawn_vcam_op(enabled, move |rt, registrar, op_gen| {
            let report = registrar.status_report();
            if let Some(label) = report.backend_label() {
                *rt.vcam_backend.lock() = Some(label.to_string());
            }
            let already_desired = if enabled {
                report.state.is_registered()
            } else {
                !report.state.is_registered()
            };
            if already_desired {
                if rt.vcam_op_gen.load(Ordering::SeqCst) == op_gen {
                    rt.vcam_registered.store(enabled, Ordering::Relaxed);
                    *rt.vcam_error.lock() = None;
                    rt.state.lock().dismiss_notice("vcam");
                    rt.vcam_starting.store(false, Ordering::Relaxed);
                    rt.broadcast_state();
                }
                return;
            }

            let action = if enabled { "register" } else { "unregister" };
            let result = if enabled {
                registrar.register()
            } else {
                registrar.unregister()
            };
            if result.is_ok() {
                let refreshed = registrar.status_report();
                if let Some(label) = refreshed.backend_label() {
                    *rt.vcam_backend.lock() = Some(label.to_string());
                }
            }
            if rt.vcam_op_gen.load(Ordering::SeqCst) == op_gen {
                rt.finish_vcam_op(enabled, action, result);
            }
        });
    }

    /// Unregisters and re-registers the virtual camera on a background thread.
    pub fn restart_vcam(&self) {
        self.spawn_vcam_op(true, |rt, registrar, op_gen| {
            let _ = registrar.unregister();
            std::thread::sleep(std::time::Duration::from_millis(250));
            if rt.vcam_op_gen.load(Ordering::SeqCst) != op_gen {
                return;
            }

            let result = registrar.register();
            if result.is_ok() {
                let refreshed = registrar.status_report();
                if let Some(label) = refreshed.backend_label() {
                    *rt.vcam_backend.lock() = Some(label.to_string());
                }
            }
            if rt.vcam_op_gen.load(Ordering::SeqCst) == op_gen {
                rt.finish_vcam_op(true, "restart", result);
            }
        });
    }

    fn spawn_vcam_op<F>(&self, enabled: bool, work: F)
    where
        F: FnOnce(&Arc<Self>, crate::vcam::Registrar, u64) + Send + 'static,
    {
        let op_gen = self.vcam_op_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.vcam_enabled.store(enabled, Ordering::Relaxed);
        let settings_snapshot = {
            let mut state = self.state.lock();
            state.settings.vcam_enabled = enabled;
            state.dismiss_notice("vcam");
            state.settings.clone()
        };
        let _ = crate::settings::save(&settings_snapshot);
        *self.vcam_error.lock() = None;
        self.framebus_open_state.lock().reset_retry();
        self.vcam_starting.store(true, Ordering::Relaxed);
        self.broadcast_state();

        let Some(rt) = self.self_weak.upgrade() else {
            self.vcam_starting.store(false, Ordering::Relaxed);
            self.broadcast_state();
            return;
        };

        std::thread::spawn(move || {
            let _guard = rt.vcam_op_lock.lock();
            if rt.vcam_op_gen.load(Ordering::SeqCst) != op_gen {
                return;
            }

            #[cfg(target_os = "linux")]
            {
                let _ = work;
                let report = crate::vcam::check_host_vcam(None);
                if let Some(label) = report.backend_label() {
                    *rt.vcam_backend.lock() = Some(label.to_string());
                }
                if rt.vcam_op_gen.load(Ordering::SeqCst) == op_gen {
                    let result = if !enabled {
                        *rt.writer.lock() = None;
                        Ok(())
                    } else if report.state.is_registered() {
                        Ok(())
                    } else {
                        match report.state {
                            crate::vcam::RegistrationState::NotRegistered { detail }
                            | crate::vcam::RegistrationState::Unavailable { detail } => Err(detail),
                            crate::vcam::RegistrationState::Registered => Ok(()),
                        }
                    };
                    let action = if enabled { "enable" } else { "disable" };
                    rt.finish_vcam_op(enabled, action, result);
                }
                return;
            }

            #[cfg(not(target_os = "linux"))]
            {
                let exe_dir = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|p| p.to_path_buf()));
                let Some(registrar) = crate::vcam::Registrar::locate(exe_dir.as_deref()) else {
                    if rt.vcam_op_gen.load(Ordering::SeqCst) == op_gen {
                        if enabled {
                            let msg = "Virtual camera registrar (phonecam-vcam-register.exe) was not found. Reinstall CamWisp or run the installer as administrator.".to_string();
                            rt.vcam_registered.store(false, Ordering::Relaxed);
                            *rt.vcam_error.lock() = Some(msg.clone());
                            crate::logging::append_file_line(
                                LogLevel::Error,
                                LogSource::Core,
                                &msg,
                            );
                            rt.set_notice(
                                FailureCode::VcamUnavailable,
                                vec![("message".into(), msg)],
                                "vcam",
                            );
                        }
                        rt.vcam_starting.store(false, Ordering::Relaxed);
                        rt.broadcast_state();
                    }
                    return;
                };

                work(&rt, registrar, op_gen);
            }
        });
    }

    fn finish_vcam_op(&self, enabled: bool, action: &str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.vcam_registered.store(enabled, Ordering::Relaxed);
                *self.vcam_error.lock() = None;
                self.framebus_open_state.lock().reset_retry();
                self.state.lock().dismiss_notice("vcam");
                crate::logging::append_file_line(
                    LogLevel::Info,
                    LogSource::Core,
                    &format!("virtual camera {action} succeeded"),
                );
            }
            Err(err) => {
                let human = format_vcam_error(action, &err);
                if enabled {
                    self.vcam_registered.store(false, Ordering::Relaxed);
                }
                *self.vcam_error.lock() = Some(human.clone());
                crate::logging::append_file_line(LogLevel::Error, LogSource::Core, &human);
                self.set_notice(
                    FailureCode::VcamUnavailable,
                    vec![("message".into(), human)],
                    "vcam",
                );
            }
        }
        self.vcam_starting.store(false, Ordering::Relaxed);
        self.broadcast_state();
    }

    /// Opens the tunnel and asks the phone to connect through it using the first ready device.
    pub fn connect_usb(&self) {
        self.connect_usb_device(None);
    }

    /// Opens the tunnel and asks a specific (or default) USB phone to connect through it.
    pub fn connect_usb_device(&self, serial: Option<String>) {
        let adb = self.adb.lock().clone();
        let Some(adb) = adb else {
            self.log_error(
                "usb_missing",
                "adb wasn't found. USB mode needs Android platform-tools installed.",
            );
            return;
        };

        let target = serial.or_else(|| self.active_usb_serial.lock().clone());
        *self.active_usb_serial.lock() = target.clone();
        let port = self.service_port();

        if let Err(error) = adb.enable_reverse(port, target.as_deref()) {
            self.log_error("usb_forward_failed", &error);
            return;
        }
        self.log_info(&format!("cable tunnel open on {port}"));

        if let Err(error) = adb.start_phone_session(port, target.as_deref()) {
            let not_installed = error.contains("Not found")
                || error.contains("not found")
                || error.contains("no service started")
                || !adb.is_app_installed(target.as_deref());

            if not_installed {
                self.log_info("CamWisp Android app is not installed on the connected device");
                let mut state = self.state.lock();
                state.add_notice(
                    FailureCode::PhoneAppMissing,
                    vec![(
                        "message".into(),
                        "The CamWisp app is not installed on this Android device. Click \"Install app on phone\" to install automatically, then reconnect.".into(),
                    )],
                    "core-error:phone_app_missing".into(),
                );
            } else {
                // The tunnel is up but the phone did not start: say so rather than
                // claiming a connection that is not there.
                self.log_error("usb_session_failed", &error);
            }
        }

        *self.forwarding_cache.lock() = None;
        self.poll_usb();
        self.broadcast_state();
    }

    /// Installs the bundled CamWisp Android APK onto the connected phone via ADB.
    pub fn install_phone_app(&self) {
        let adb = self.adb.lock().clone();
        let Some(adb) = adb else {
            self.log_info("ADB is not available to install app");
            return;
        };
        let serial = self.active_usb_serial.lock().clone();
        let Some(path) = std::env::current_exe()
            .ok()
            .map(|p| p.with_file_name("PhoneCam.apk"))
        else {
            self.log_error("install_apk_failed", "Cannot locate the bundled APK.");
            return;
        };
        let result = verified_upgrade(&path, option_env!("PHONECAM_APK_SHA256"), |apk| {
            adb.install_apk(apk, serial.as_deref())
        });
        match result {
            Ok(()) => {
                self.state
                    .lock()
                    .dismiss_notice("core-error:phone_app_missing");
                self.connect_usb_device(serial);
            }
            Err(err) => self.log_error("install_apk_failed", &err),
        }
    }
    fn ensure_adb(&self) -> Option<crate::adb::Adb> {
        let existing = self.adb.lock().clone();
        if existing.is_some() {
            return existing;
        }
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()));
        self.adb_checked.store(true, Ordering::Relaxed);
        match crate::adb::Adb::locate(exe_dir.as_deref()) {
            Ok(found) => {
                *self.adb_error.lock() = None;
                *self.adb.lock() = Some(found.clone());
                Some(found)
            }
            Err(error) => {
                *self.adb_error.lock() = Some(error);
                None
            }
        }
    }

    /// Restarts the ADB server (or re-locates ADB if missing) and refreshes USB state.
    pub fn restart_adb(&self) {
        if let Some(adb) = self.ensure_adb() {
            match adb.restart_server() {
                Ok(()) => {
                    *self.adb_error.lock() = None;
                    self.log_info("ADB server restarted");
                }
                Err(error) => {
                    *self.adb_error.lock() = Some(error.clone());
                    self.log_error("usb_restart_failed", &error);
                }
            }
        }

        self.poll_usb();
        self.broadcast_state();
    }

    /// Runs `adb reconnect offline` to recover stale USB or Wireless ADB entries without
    /// killing the ADB server daemon.
    pub fn reconnect_adb_offline(&self) {
        let Some(adb) = self.ensure_adb() else {
            self.poll_usb();
            self.broadcast_state();
            return;
        };

        match adb.reconnect_offline() {
            Ok(output) => {
                *self.adb_error.lock() = None;
                let msg = if output.is_empty() {
                    "Reconnected offline ADB devices".to_string()
                } else {
                    format!("ADB reconnect: {output}")
                };
                self.log_info(&msg);
                self.state
                    .lock()
                    .set_toast(msg, phonecam_ui::theme::Timing::TOAST_MS as i64);
            }
            Err(error) => {
                self.log_error("adb_reconnect_failed", &error);
                self.state
                    .lock()
                    .set_toast(error, phonecam_ui::theme::Timing::TOAST_MS as i64);
            }
        }

        self.poll_usb();
        self.broadcast_state();
    }

    /// Disconnects a wireless/network ADB device (`adb disconnect <serial>`).
    pub fn disconnect_adb_device(&self, serial: String) {
        let Some(adb) = self.ensure_adb() else {
            self.poll_usb();
            self.broadcast_state();
            return;
        };

        let clear_active = self.active_usb_serial.lock().as_deref() == Some(serial.as_str());
        if clear_active {
            *self.active_usb_serial.lock() = None;
            let _ = adb.disable_reverse(self.service_port(), Some(&serial));
        }

        match adb.disconnect(&serial) {
            Ok(output) => {
                let msg = if output.is_empty() {
                    format!("Disconnected {serial}")
                } else {
                    output
                };
                self.log_info(&msg);
                self.state
                    .lock()
                    .set_toast(msg, phonecam_ui::theme::Timing::TOAST_MS as i64);
            }
            Err(error) => {
                self.log_error("adb_disconnect_failed", &error);
                self.state
                    .lock()
                    .set_toast(error, phonecam_ui::theme::Timing::TOAST_MS as i64);
            }
        }

        self.poll_usb();
        self.broadcast_state();
    }

    /// Connects to a Wireless Debugging endpoint (`adb connect <addr>`).
    pub fn connect_wireless_adb(&self, addr: String) {
        let Some(adb) = self.ensure_adb() else {
            self.poll_usb();
            self.broadcast_state();
            return;
        };

        match adb.connect(&addr) {
            Ok(output) => {
                self.log_info(&format!("wireless ADB connected: {output}"));
                self.state
                    .lock()
                    .set_toast(output, phonecam_ui::theme::Timing::TOAST_MS as i64);
            }
            Err(error) => {
                self.log_error("wireless_adb_connect_failed", &error);
                self.state
                    .lock()
                    .set_toast(error, phonecam_ui::theme::Timing::TOAST_MS as i64);
            }
        }

        self.poll_usb();
        self.broadcast_state();
    }

    /// Pairs with Android 11+ Wireless Debugging (`adb pair <pair_addr> <pair_code>`) and
    /// connects to `connect_addr` (or an mDNS-discovered `_adb-tls-connect._tcp` endpoint).
    pub fn pair_and_connect_wireless_adb(
        &self,
        pair_addr: String,
        pair_code: String,
        connect_addr: String,
    ) {
        let Some(adb) = self.ensure_adb() else {
            self.poll_usb();
            self.broadcast_state();
            return;
        };

        match adb.pair(&pair_addr, &pair_code) {
            Ok(pair_msg) => {
                self.log_info(&format!("wireless ADB paired with {}", pair_addr.trim()));
                let explicit_connect = connect_addr.trim();
                let resolved_connect = if !explicit_connect.is_empty() {
                    Some(explicit_connect.to_string())
                } else {
                    adb.mdns_services().ok().and_then(|out| {
                        crate::adb::parse_mdns_connect_endpoint(&out, Some(pair_addr.trim()))
                    })
                };

                if let Some(target_addr) = resolved_connect {
                    match adb.connect(&target_addr) {
                        Ok(conn_msg) => {
                            self.log_info(&format!("wireless ADB connected: {conn_msg}"));
                            self.state.lock().set_toast(
                                format!("Paired & connected to {target_addr}"),
                                phonecam_ui::theme::Timing::TOAST_MS as i64,
                            );
                        }
                        Err(err) => {
                            self.log_error("wireless_adb_connect_failed", &err);
                            self.state.lock().set_toast(
                                format!("Paired, but connect failed: {err}"),
                                phonecam_ui::theme::Timing::TOAST_MS as i64,
                            );
                        }
                    }
                } else {
                    let msg = if pair_msg.is_empty() {
                        format!(
                            "Paired with {}. Enter connect IP:port to connect.",
                            pair_addr.trim()
                        )
                    } else {
                        pair_msg
                    };
                    self.state
                        .lock()
                        .set_toast(msg, phonecam_ui::theme::Timing::TOAST_MS as i64);
                }
            }
            Err(error) => {
                self.log_error("wireless_adb_pair_failed", &error);
                self.state
                    .lock()
                    .set_toast(error, phonecam_ui::theme::Timing::TOAST_MS as i64);
            }
        }

        self.poll_usb();
        self.broadcast_state();
    }

    /// Run Windows Setup only after an explicit request and verification.
    #[cfg(windows)]
    pub fn install_update(self: &Arc<Self>) {
        let (current, target) = {
            let mut state = self.state.lock();
            if state.installing_update {
                return;
            }
            let phonecam_ui::UpdateStatus::Available(info) = &state.update_status else {
                return;
            };
            let target = info.version.clone();
            state.installing_update = true;
            (state.current_version.clone(), target)
        };
        self.bump_state_version();
        let rt = self.clone();
        std::thread::spawn(move || {
            let result = crate::updater::install(&current, &target);
            let mut state = rt.state.lock();
            state.installing_update = false;
            match result {
                Ok(()) => state.set_toast(
                    "Setup opened. Quit CamWisp from the tray before installing.",
                    10000,
                ),
                Err(e) => state.update_status = phonecam_ui::UpdateStatus::Failed(e),
            }
            drop(state);
            rt.bump_state_version();
        });
    }
    /// Explicit check or startup after user opt-in.
    pub fn check_for_updates(self: &Arc<Self>) {
        let current_version = {
            let mut state = self.state.lock();
            if state.installing_update
                || matches!(state.update_status, phonecam_ui::UpdateStatus::Checking)
            {
                return;
            }
            state.update_status = phonecam_ui::UpdateStatus::Checking;
            state.current_version.clone()
        };
        self.bump_state_version();

        let this = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("phonecam-update-check".to_string())
            .spawn(move || {
                let status = crate::updater::check_latest_release(&current_version);
                match &status {
                    phonecam_ui::UpdateStatus::Available(info) => {
                        this.log_info(&format!(
                            "update available: {} (current v{current_version})",
                            info.tag
                        ));
                    }
                    phonecam_ui::UpdateStatus::UpToDate { current } => {
                        this.log_info(&format!("CamWisp v{current} is up to date"));
                    }
                    phonecam_ui::UpdateStatus::Failed(err) => {
                        tracing::warn!("update check failed: {err}");
                        this.log_info(&format!("update check failed: {err}"));
                    }
                    phonecam_ui::UpdateStatus::Idle | phonecam_ui::UpdateStatus::Checking => {}
                }
                {
                    let mut state = this.state.lock();
                    state.update_status = status;
                }
                this.bump_state_version();
            });
    }

    /// User-initiated one-click virtual camera diagnostic (F-6).
    ///
    /// Reads the framebus back through `FrameReader` — purely a read, no
    /// publishing, no network, no new process — and publishes the outcome to
    /// the UI state (status sentence, technical detail, run time) plus the
    /// log. Synchronous because the whole check is one local mapping open
    /// and two header reads.
    pub fn run_vcam_diagnostics(&self) {
        let result = crate::diag::run_vcam_diagnostics();
        {
            let mut state = self.state.lock();
            state.vcam_diagnostic_status = Some(result.summary.clone());
            state.vcam_diagnostic_detail = Some(result.detail.clone());
            state.vcam_diagnostic_at_ms = Some(now_ms());
        }
        self.log_info(&format!("virtual camera diagnostic: {}", result.detail));
        self.bump_state_version();
    }

    /// Opens a validated GitHub Releases URL in the system's default browser.
    pub fn open_update_url(&self, url: &str) {
        if let Err(err) = crate::updater::open_update_url(url) {
            self.log_error("open_update_url_failed", &err);
        }
    }

    /// Opens a validated external `https://` or `http://` URL in the system's default browser.
    pub fn open_external_url(&self, url: &str) {
        if let Err(err) = crate::updater::open_external_url(url) {
            self.log_error("open_external_url_failed", &err);
        }
    }

    /// Closes the tunnel.
    pub fn disconnect_usb(&self) {
        *self.last_auto_usb_serial.lock() = None;
        let adb = self.adb.lock().clone();
        let serial = self.active_usb_serial.lock().take();
        let port = self.service_port();
        if let Some(adb) = adb {
            if let Err(error) = adb.disable_reverse(port, serial.as_deref()) {
                self.log_error("usb_forward_failed", &error);
            } else {
                self.log_info("cable tunnel closed");
            }
        }
        *self.forwarding_cache.lock() = None;
        self.poll_usb();
        self.broadcast_state();
    }
}

impl Runtime {
    /// Records how long one stage of the video loop took without locking.
    fn note_stage(&self, index: usize, micros: i64) {
        self.stage_totals_atomic[index].fetch_add(micros, Ordering::Relaxed);
        self.stage_max_atomic[index].fetch_max(micros, Ordering::Relaxed);
    }

    /// Flushes lock-free stage accumulators into `stage_us` and `stage_max_us`.
    pub fn sync_stage_stats(&self) {
        let mut totals = self.stage_us.lock();
        let mut maxima = self.stage_max_us.lock();
        for i in 0..3 {
            totals[i] = self.stage_totals_atomic[i].load(Ordering::Relaxed);
            maxima[i] = self.stage_max_atomic[i].load(Ordering::Relaxed);
        }
    }
}

/// Reads one framed H.264 video packet into a caller-reused buffer without
/// per-frame heap allocations. Returns `(flags, pts_us, total_bytes)`.
fn read_video_packet_into(
    conn: &Connection,
    packet: &mut Vec<u8>,
) -> Option<(VideoFlags, i64, usize)> {
    let mut len_bytes = [0u8; 4];
    match conn.read_exact(&mut len_bytes) {
        ReadResult::Ok(_) => {}
        _ => return None,
    }
    let total = u32::from_be_bytes(len_bytes) as usize;
    if total < VIDEO_HEADER_SIZE || total > VIDEO_HEADER_SIZE + MAX_VIDEO_PAYLOAD {
        tracing::warn!("video packet length {total} is out of range; closing connection");
        conn.close();
        return None;
    }

    packet.resize(total, 0);
    match conn.read_exact(packet) {
        ReadResult::Ok(_) => {}
        _ => {
            tracing::warn!(
                "partial video packet read or timeout; closing connection to avoid stream desync"
            );
            conn.close();
            return None;
        }
    }

    let flags = VideoFlags(packet[12]);
    let codec = packet[13];
    let payload_len = u32::from_be_bytes([packet[16], packet[17], packet[18], packet[19]]) as usize;
    let pts_us = i64::from_be_bytes([
        packet[4], packet[5], packet[6], packet[7], packet[8], packet[9], packet[10], packet[11],
    ]);

    if codec != 1 || payload_len + VIDEO_HEADER_SIZE != total {
        tracing::warn!("corrupted video packet header; closing connection");
        conn.close();
        return None;
    }
    Some((flags, pts_us, total))
}

/// Computes the adaptive quality ladder ceiling from the user's configured
/// resolution/fps and the active camera's advertised capabilities.
fn effective_max_rung(
    settings: &phonecam_ui::views::state::Settings,
    capabilities: Option<&CapabilitiesPayload>,
) -> QualityRung {
    let settings_ceiling = QualityRung::ceiling_for(&settings.resolution, settings.fps);

    let camera_ceiling = capabilities.and_then(|caps| {
        let cam = caps
            .cameras
            .iter()
            .find(|c| {
                c.id == settings.camera || c.facing.as_str().eq_ignore_ascii_case(&settings.camera)
            })
            .or_else(|| caps.cameras.first())?;
        QualityRung::highest_supported_for_camera(
            &cam.resolutions,
            &cam.fps,
            &cam.resolution_max_fps,
        )
    });

    camera_ceiling.map_or(settings_ceiling, |cam| settings_ceiling.min(cam))
}
// Prefix of the vcam_error messages mapped in Runtime::ensure_writer; registrar
// errors (format_vcam_error) never carry it, which identifies framebus errors.
const FRAMEBUS_OPEN_ERROR_PREFIX: &str = "Could not open the virtual camera frame bus: ";
const FRAMEBUS_RETRY_INTERVAL_MS: i64 = 2_000;
const FRAMEBUS_WARN_REPEAT_INTERVAL_MS: i64 = 60_000;

#[derive(Debug, Default)]
struct FramebusOpenState {
    last_attempt_ms: i64,
    last_warn_ms: i64,
    last_dims: Option<(u32, u32)>,
    last_error: Option<String>,
    suppressed_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FramebusLogDecision {
    LogImmediate,
    LogRepeatedSummary { suppressed: u64 },
    Suppress,
}

impl FramebusOpenState {
    fn should_attempt(&self, now_ms: i64, target_w: u32, target_h: u32) -> bool {
        if self.last_error.is_none() || self.last_attempt_ms == 0 {
            return true;
        }
        if self.last_dims != Some((target_w, target_h)) {
            return true;
        }
        now_ms.saturating_sub(self.last_attempt_ms) >= FRAMEBUS_RETRY_INTERVAL_MS
    }

    fn record_failure(
        &mut self,
        now_ms: i64,
        target_w: u32,
        target_h: u32,
        err: &str,
    ) -> FramebusLogDecision {
        self.last_attempt_ms = now_ms;
        self.last_dims = Some((target_w, target_h));
        if self.last_error.as_deref() != Some(err) {
            self.last_error = Some(err.to_string());
            self.last_warn_ms = now_ms;
            self.suppressed_count = 0;
            return FramebusLogDecision::LogImmediate;
        }
        if now_ms.saturating_sub(self.last_warn_ms) >= FRAMEBUS_WARN_REPEAT_INTERVAL_MS {
            let suppressed = self.suppressed_count;
            self.last_warn_ms = now_ms;
            self.suppressed_count = 0;
            return FramebusLogDecision::LogRepeatedSummary { suppressed };
        }
        self.suppressed_count = self.suppressed_count.saturating_add(1);
        FramebusLogDecision::Suppress
    }

    fn record_success(&mut self) -> Option<u64> {
        let recovered_after = self.last_error.take().map(|_| self.suppressed_count);
        self.last_attempt_ms = 0;
        self.last_warn_ms = 0;
        self.last_dims = None;
        self.suppressed_count = 0;
        recovered_after
    }

    fn reset_retry(&mut self) {
        self.last_attempt_ms = 0;
    }
}

fn format_framebus_open_error(err: &str) -> String {
    let trimmed = err.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("access is denied")
        || lower.contains("0x80070005")
        || lower.contains("permission denied")
    {
        format!(
            "{FRAMEBUS_OPEN_ERROR_PREFIX}{trimmed} Click Re-register Virtual Camera below (or run CamWisp as administrator once) to repair frame buffer permissions."
        )
    } else {
        format!("{FRAMEBUS_OPEN_ERROR_PREFIX}{trimmed}")
    }
}

fn format_vcam_error(action: &str, err: &str) -> String {
    let trimmed = err.trim();
    if trimmed.is_empty() {
        return format!(
            "Could not {action} the virtual camera. Try running CamWisp as administrator or reinstalling."
        );
    }
    let lower = trimmed.to_lowercase();
    if lower.contains("elevation")
        || lower.contains("access is denied")
        || lower.contains("administrator")
        || lower.contains("0x80070005")
    {
        format!(
            "Administrator permission is needed to {action} the virtual camera ({trimmed}). Run the CamWisp installer or restart as administrator."
        )
    } else {
        format!("Could not {action} the virtual camera: {trimmed}")
    }
}

/// Writes the registry to disk.
///
/// Secrets never reach a log, but they do have to survive a restart, or every
/// re-dial is answered "unknown device" and the user rescans a QR code for a
/// phone they already paired.
fn persist_registry(registry: &[DeviceRecord]) {
    let stored: Vec<crate::settings::StoredDevice> = registry
        .iter()
        .map(|record| crate::settings::StoredDevice {
            device_id: record.device_id.clone(),
            name: record.name.clone(),
            secret_hex: record.secret_hex.clone(),
            last_seen_ms: record.last_seen_ms,
            preferred_camera: record.preferred_camera.clone(),
            preferred_resolution: record.preferred_resolution.clone(),
            preferred_fps: record.preferred_fps,
            preferred_connection: record.preferred_connection.clone(),
            last_nonce: record.last_nonce,
        })
        .collect();
    if let Err(error) = crate::settings::save_devices(&stored) {
        tracing::warn!("could not save devices.json: {error}");
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses_exclude_loopback_and_link_local() {
        for address in local_ipv4_addresses() {
            assert!(
                !address.starts_with("169.254."),
                "link-local leaked: {address}"
            );
        }
    }

    #[test]
    fn the_cgnat_range_is_excluded() {
        // Only exercised on Windows, where the enumeration lives.
        #[cfg(windows)]
        {
            assert!(is_cgnat("100.64.0.1"));
            assert!(is_cgnat("100.127.255.254"));
            assert!(!is_cgnat("100.63.0.1"));
            assert!(!is_cgnat("100.128.0.1"));
            assert!(!is_cgnat("192.168.1.1"));
        }
    }

    #[test]
    fn usb_state_keeps_the_two_facts_separate() {
        use phonecam_ui::theme::rules::{usb_readiness, UsbReadiness};

        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();

        // Tools present, no cable: the normal Wi-Fi state. This must read
        // `NoDevice`, not `ToolsMissing`.
        runtime.sync_usb_state(Vec::new(), false);
        let state = runtime.state.lock().clone();
        let usb = &state.core.as_ref().unwrap().usb;
        assert!(!usb.available, "no cable, so no device");

        // Before any locate attempt, the honest answer is `Unknown`: absence of
        // evidence is not evidence that the install is broken.
        let unchecked = usb_readiness(None, usb.devices.len());
        assert_eq!(unchecked, UsbReadiness::Unknown);

        // After a successful locate with no cable, it is `NoDevice`.
        let checked = usb_readiness(Some(true), usb.devices.len());
        assert_eq!(checked, UsbReadiness::NoDevice);
    }

    #[test]
    fn an_unauthorised_phone_raises_the_approval_notice() {
        use crate::adb::AdbDevice;

        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();

        runtime.sync_usb_state(
            vec![AdbDevice {
                serial: "abc".into(),
                model: "Pixel".into(),
                state: "unauthorized".into(),
            }],
            false,
        );

        let state = runtime.state.lock().clone();
        assert!(
            state.has_notice(FailureCode::UsbUnauthorized),
            "an unapproved phone needs telling, because the fix is on the phone"
        );
        assert!(!state.core.as_ref().unwrap().usb.authorized);
    }

    #[test]
    fn a_ready_phone_clears_the_usb_notice() {
        use crate::adb::AdbDevice;

        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();

        runtime.sync_usb_state(
            vec![AdbDevice {
                serial: "abc".into(),
                model: "Pixel".into(),
                state: "device".into(),
            }],
            true,
        );

        let state = runtime.state.lock().clone();
        assert!(!state.has_notice(FailureCode::UsbUnauthorized));
        let usb = &state.core.as_ref().unwrap().usb;
        assert!(usb.authorized);
        assert!(usb.forwarding);
    }

    #[test]
    fn a_missing_adb_is_reported_as_missing_tools() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();

        // No adb handle, a recorded reason, and the locate having been attempted:
        // that is a broken install, which is the one case that earns this notice.
        *runtime.adb.lock() = None;
        *runtime.adb_error.lock() = Some("adb wasn't found.".into());
        runtime.adb_checked.store(true, Ordering::Relaxed);
        runtime.sync_usb_state(Vec::new(), false);

        let state = runtime.state.lock().clone();
        assert!(state.has_notice(FailureCode::UsbMissing));
    }

    #[test]
    fn the_tray_menu_tracks_the_state() {
        use phonecam_protocol::{DeviceIdentity, StreamPhase, TransportKind};

        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();

        let idle = crate::tray::build_menu(&runtime.state.lock());
        assert_eq!(idle.device, "No phone connected");

        {
            let mut state = runtime.state.lock();
            if let Some(core) = &mut state.core {
                core.transport = TransportKind::Lan;
                core.phase = StreamPhase::Streaming;
                core.device = Some(DeviceIdentity {
                    device_id: "android-a".into(),
                    name: "Redmi".into(),
                    model: "2201117TG".into(),
                    android_version: 33,
                });
            }
        }

        let live = crate::tray::build_menu(&runtime.state.lock());
        assert_eq!(live.device, "Redmi (Wi-Fi)");
        assert!(live.status.contains("Streaming"));
    }

    #[test]
    fn a_command_queue_is_shared_across_threads() {
        // The regression: a thread-local queue meant every command sat in the
        // wrong thread's list and nothing was ever sent.
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        let producer = runtime.clone();
        std::thread::spawn(move || {
            producer.queue_command(DesktopToPhone::StartStream);
        })
        .join()
        .unwrap();

        let queued = runtime.outbox.lock().len();
        assert_eq!(
            queued, 1,
            "a command queued on another thread must be visible here"
        );
    }
    #[test]
    fn the_output_follows_the_stream_by_default() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.output_follows_stream = true;

        // The phone's own size, so the publish path is a straight copy.
        assert_eq!(output_size_for(&settings, 1280, 720), (1280, 720));
        assert_eq!(output_size_for(&settings, 1920, 1080), (1920, 1080));

        // An odd size cannot reach the buffer, because NV12 has no layout for it.
        assert_eq!(output_size_for(&settings, 1281, 721), (1280, 720));
    }

    #[test]
    fn a_pinned_output_size_is_honoured() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.output_follows_stream = false;
        settings.output_width = 1920;
        settings.output_height = 1080;

        // The user asked for 1080p, so the frame is scaled even though the phone
        // sends 720p. That is a choice, not an accident.
        assert_eq!(output_size_for(&settings, 1280, 720), (1920, 1080));
    }
    #[test]
    fn a_runtime_starts_idle_with_no_phone() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        let state = runtime.state.lock();
        assert!(!state.has_device());
        assert!(state.logs.iter().any(|l| l.message.contains("started")));
    }

    #[test]
    fn arming_a_pairing_token_produces_a_payload_per_address() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();
        let payloads = runtime.arm_pairing();
        assert!(!payloads.is_empty(), "at least one QR payload");
        for payload in &payloads {
            let value: serde_json::Value = serde_json::from_str(payload).unwrap();
            assert_eq!(value["protocol"], "phonecam");
            assert_eq!(value["port"], SERVICE_PORT);
            assert_eq!(
                value["token"].as_str().unwrap().len(),
                32,
                "a token is 32 hex chars"
            );
        }
        // And disarming clears them.
        runtime.disarm_pairing();
        let state = runtime.state.lock();
        assert!(!state.core.as_ref().unwrap().pairing.open);
        assert!(state.core.as_ref().unwrap().pairing.qr_payloads.is_empty());
    }

    #[test]
    fn phone_state_updates_desktop_state_and_battery() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();

        let phone_state = phonecam_protocol::PhoneState {
            streaming: false,
            camera: "back".into(),
            resolution: "1920x1080".into(),
            fps: 30,
            actual_resolution: "1920x1080".into(),
            actual_fps: 30,
            bitrate: 4_000_000,
            battery: 85,
            charging: true,
            ..Default::default()
        };

        *runtime.session.phone_thermal.lock() = phone_state.thermal;
        *runtime.session.phone_state.lock() = Some(phone_state);
        runtime.broadcast_state();

        let state = runtime.state.lock();
        let core = state.core.as_ref().expect("core must be present");
        let phone = core.phone.as_ref().expect("phone state must be present");
        assert_eq!(phone.battery, 85);
        assert!(phone.charging);
        assert_eq!(phone.actual_resolution, "1920x1080");
    }

    #[test]
    fn connection_disarms_pairing_state() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();
        let _payloads = runtime.arm_pairing();
        assert!(runtime.state.lock().core.as_ref().unwrap().pairing.open);

        // When a connection is established, disarm_pairing resets pairing.open to false
        runtime.disarm_pairing();
        runtime.broadcast_state();

        let state = runtime.state.lock();
        assert!(!state.core.as_ref().unwrap().pairing.open);
        assert!(state.core.as_ref().unwrap().pairing.qr_payloads.is_empty());
    }

    #[test]
    fn a_denied_request_clears_the_prompt_and_the_pending_entry() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();
        runtime.set_pairing_prompt("android-a");
        assert!(runtime.state.lock().pairing_prompt.is_some());

        runtime.resolve_pair_request(false);
        assert!(runtime.state.lock().pairing_prompt.is_none());
        assert!(!runtime.pairing.lock().has_pending_request("android-a"));
    }

    #[test]
    fn an_approved_request_arms_a_token_for_that_device() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();
        runtime.set_pairing_prompt("android-b");
        runtime
            .pairing
            .lock()
            .add_pending_request(phonecam_core::pairing::PendingRequest {
                device_id: "android-b".into(),
                name: "Android phone".into(),
                model: "Android".into(),
                requested_at_ms: 0,
            });

        runtime.resolve_pair_request(true);
        let token = runtime
            .pairing
            .lock()
            .approved_token_for("android-b", now_ms());
        assert!(
            token.is_some(),
            "approval must arm a token the retry can redeem"
        );
    }

    #[test]
    fn forget_device_removes_from_registry_resets_session_and_clears_settings() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        let device_id = "test-phone-99";
        runtime
            .registry
            .lock()
            .push(DeviceRecord::new(device_id, "Test Phone", now_ms()));
        runtime.state.lock().settings.last_device_id = Some(device_id.to_string());
        *runtime.session.device_id.lock() = device_id.to_string();
        *runtime.session.device_name.lock() = "Test Phone".to_string();
        *runtime.session.device_model.lock() = "Pixel 8".to_string();
        runtime.session.android_version.store(14, Ordering::Relaxed);
        *runtime.session.transport.lock() = "lan".into();
        *runtime.session.phase.lock() = StreamPhase::Streaming;
        runtime
            .session
            .live_frame_seen
            .store(true, Ordering::Relaxed);
        *runtime.session.phone_state.lock() = Some(phonecam_protocol::PhoneState::default());
        runtime.pairing.lock().accept_nonce(device_id, 100);

        runtime.broadcast_state();
        assert!(runtime.state.lock().core.as_ref().unwrap().device.is_some());

        let prev_ctrl_gen = runtime.control_generation.load(Ordering::SeqCst);
        let prev_vid_gen = runtime.video_generation.load(Ordering::SeqCst);

        runtime.forget_device(Some(device_id));

        // Registry check
        assert!(!runtime
            .registry
            .lock()
            .iter()
            .any(|r| r.device_id == device_id));

        // Session reset check
        assert!(runtime.session.device_id.lock().is_empty());
        assert!(runtime.session.device_name.lock().is_empty());
        assert!(runtime.session.device_model.lock().is_empty());
        assert_eq!(runtime.session.android_version.load(Ordering::Relaxed), 0);
        assert_eq!(*runtime.session.transport.lock(), "none");
        assert!(runtime.session.phone_state.lock().is_none());
        assert!(!runtime.session.live_frame_seen.load(Ordering::Relaxed));
        assert_eq!(*runtime.session.phase.lock(), StreamPhase::Idle);

        // Generations bumped
        assert!(runtime.control_generation.load(Ordering::SeqCst) > prev_ctrl_gen);
        assert!(runtime.video_generation.load(Ordering::SeqCst) > prev_vid_gen);

        // Settings check
        assert_eq!(runtime.state.lock().settings.last_device_id, None);

        // State update check
        let state = runtime.state.lock();
        let core = state.core.as_ref().expect("core present");
        assert!(core.device.is_none());
        assert_eq!(core.phase, StreamPhase::Idle);
    }

    #[test]
    fn forget_device_with_none_resolves_and_forgets() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        let device_id = "test-phone-none-target";
        runtime
            .registry
            .lock()
            .push(DeviceRecord::new(device_id, "Test Phone", now_ms()));
        runtime.state.lock().settings.last_device_id = Some(device_id.to_string());

        runtime.forget_device(None);

        assert!(!runtime
            .registry
            .lock()
            .iter()
            .any(|r| r.device_id == device_id));
        assert_eq!(runtime.state.lock().settings.last_device_id, None);
    }

    #[test]
    fn an_error_is_redacted_before_it_reaches_the_log() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();
        let secret = "a".repeat(64);
        runtime.log_error("boom", &format!("token {secret} leaked"));

        let state = runtime.state.lock();
        let line = state
            .logs
            .iter()
            .find(|l| l.level == LogLevel::Error)
            .expect("an error line");
        assert!(
            !line.message.contains(&secret),
            "the secret must not survive"
        );
        assert!(line.message.contains("[redacted]"));
    }

    #[test]
    fn buffer_recycling_and_spare_pool() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        assert!(runtime.take_spare_buffer(1024).is_none());

        let mut buf = Vec::with_capacity(1024);
        buf.resize(1024, 42);
        runtime.return_buffer(buf);

        let taken = runtime.take_spare_buffer(512);
        assert!(taken.is_some());
        let taken = taken.unwrap();
        assert!(taken.capacity() >= 1024);
        assert_eq!(taken.len(), 0);
    }

    #[test]
    fn state_version_bumps_on_mutations() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        let v1 = runtime.state_version.load(Ordering::SeqCst);
        runtime.bump_state_version();
        let v2 = runtime.state_version.load(Ordering::SeqCst);
        assert!(v2 > v1);

        runtime.broadcast_state();
        let v3 = runtime.state_version.load(Ordering::SeqCst);
        assert!(v3 > v2);

        runtime.set_notice(FailureCode::Generic, vec![], "test-notice");
        let v4 = runtime.state_version.load(Ordering::SeqCst);
        assert!(v4 > v3);
    }

    #[test]
    fn ui_wake_times_out_and_notifies() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        // No producer activity: the wait elapses.
        assert!(!runtime.wait_ui_wake(std::time::Duration::from_millis(20)));

        // A bump from another thread wakes the waiter promptly.
        let producer = runtime.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            producer.bump_state_version();
        });
        assert!(runtime.wait_ui_wake(std::time::Duration::from_secs(2)));
        handle.join().unwrap();
    }

    #[test]
    fn diagnostics_report_generation_and_export() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.broadcast_state();

        let report = runtime.generate_diagnostics_report();
        assert!(report.contains("CamWisp Diagnostics"));
        assert!(report.contains("Desktop:"));
        assert!(report.contains("Device:"));
        assert!(report.contains("Connection:"));
        assert!(report.contains("Video:"));
        assert!(report.contains("Decoder:"));
        assert!(report.contains("OpenH264"));
        assert!(report.contains("Virtual Camera:"));
        assert!(report.contains("Latency:"));
        assert!(report.contains("Dropped Frames:"));

        let temp_dir =
            std::env::temp_dir().join(format!("phonecam-test-diag-{}", std::process::id()));
        let temp_file = temp_dir.join("test_diagnostics.txt");
        let result = runtime.export_diagnostics(Some(&temp_file));
        assert!(result.is_ok());
        let written = std::fs::read_to_string(&temp_file).expect("diagnostics file should exist");
        assert_eq!(written, report);
        let _ = std::fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn diagnostics_report_includes_expanded_sections() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.bytes_in.store(4096, Ordering::Relaxed);
        runtime.connects.store(3, Ordering::Relaxed);
        runtime.broadcast_state();

        let report = runtime.generate_diagnostics_report();
        assert!(report.contains("Service Listeners:"));
        assert!(report.contains("Frame Bus:"));
        assert!(report.contains("ADB / USB:"));
        assert!(report.contains("Bytes received: 4096 | Handshakes: 3"));
        assert!(report.contains("Logs (last"));
    }

    #[test]
    fn broadcast_state_exposes_bytes_connects_and_latency() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.bytes_in.store(12_345, Ordering::Relaxed);
        runtime.connects.store(2, Ordering::Relaxed);
        runtime.session.rtt_us.store(18_500, Ordering::Relaxed);

        runtime.broadcast_state();

        let state = runtime.state.lock();
        assert_eq!(state.status.bytes_in, 12_345);
        assert_eq!(state.status.connects, 2);
        let latency = state.core.as_ref().unwrap().stats.latency_ms;
        assert!((latency - 18.5).abs() < 0.01);
    }

    #[test]
    fn live_controls_queue_commands_and_update_state() {
        let settings_path = crate::settings::settings_path();
        let saved_before = std::fs::read(&settings_path).ok();

        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        runtime.set_camera("front".to_string());
        runtime.set_video("1920x1080".to_string(), None, 8_000_000);
        runtime.set_torch(true);
        runtime.set_zoom(2.0);
        runtime.set_screen_mode(ScreenMode::Black);
        runtime.set_anti_flicker(AntiFlickerMode::Hz50);
        runtime.set_quality_mode(false);
        runtime.sync_output_transform(true, 90);
        runtime.set_log_level(LogLevel::Debug);
        runtime.set_auto_framing(true);
        runtime.set_portrait_blur(true, 0.70);
        runtime.set_audio_stream(true);
        runtime.set_lut_filter(phonecam_media::LutPreset::WarmStudio);
        runtime.set_auto_connect_usb(false);
        runtime.set_minimize_to_tray(false);

        let outbox = runtime.outbox.lock().clone();
        assert!(matches!(outbox[0], DesktopToPhone::SetCamera { ref camera } if camera == "front"));
        assert!(matches!(
            outbox[1],
            DesktopToPhone::SetVideo {
                ref resolution,
                fps: FpsValue::Auto,
                bitrate: 8_000_000
            } if resolution == "1920x1080"
        ));
        assert!(matches!(
            outbox[2],
            DesktopToPhone::SetTorch { enabled: true }
        ));
        assert!(matches!(
            outbox[3],
            DesktopToPhone::SetImage { zoom, .. } if (zoom - 2.0).abs() < 0.01
        ));
        assert!(matches!(
            outbox[4],
            DesktopToPhone::SetScreen {
                mode: ScreenMode::Black
            }
        ));
        assert!(matches!(
            outbox[5],
            DesktopToPhone::SetAntiFlicker {
                mode: AntiFlickerMode::Hz50
            }
        ));
        assert!(matches!(
            outbox[6],
            DesktopToPhone::SetQualityMode {
                mode: QualityMode::Manual
            }
        ));
        assert!(matches!(
            outbox[7],
            DesktopToPhone::SetAudioStream { enabled: true }
        ));
        assert_eq!(
            outbox.len(),
            8,
            "local effects operate without polluting outbox"
        );

        {
            let state = runtime.state.lock();
            assert_eq!(state.settings.camera, "front");
            assert_eq!(state.settings.resolution, "1920x1080");
            assert_eq!(state.settings.fps, 0);
            assert_eq!(state.settings.bitrate, 8_000_000);
            assert_eq!(state.settings.screen_mode, ScreenMode::Black);
            assert_eq!(state.settings.anti_flicker, AntiFlickerMode::Hz50);
            assert_eq!(state.settings.quality_mode, QualityMode::Manual);
            assert!(state.settings.output_mirror);
            assert_eq!(state.settings.output_rotation, 90);
            assert_eq!(state.settings.log_level, LogLevel::Debug);
            assert!(state.settings.auto_framing);
            assert!(state.settings.portrait_blur);
            assert!((state.settings.portrait_blur_intensity - 0.70).abs() < 0.01);
            assert!(state.settings.stream_audio);
            assert_eq!(
                state.settings.lut_preset,
                phonecam_media::LutPreset::WarmStudio
            );
            assert!(!state.settings.auto_connect_usb);
            assert!(!state.settings.minimize_to_tray);
        }

        // Verify disk persistence
        let loaded = crate::settings::load();
        assert_eq!(loaded.camera, "front");
        assert!(loaded.auto_framing);
        assert!(loaded.portrait_blur);
        assert!((loaded.portrait_blur_intensity - 0.70).abs() < 0.01);
        assert!(loaded.stream_audio);
        assert_eq!(loaded.lut_preset, phonecam_media::LutPreset::WarmStudio);
        assert!(!loaded.auto_connect_usb);
        assert!(!loaded.minimize_to_tray);

        match saved_before {
            Some(bytes) => {
                let _ = std::fs::write(&settings_path, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&settings_path);
            }
        }
    }

    #[test]
    fn preview_disabled_skips_frame_mailbox_and_transform_rotates_preview() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.vcam_enabled = false;
        settings.preview_enabled = false;
        let runtime = Runtime::new(&settings);

        let frame = phonecam_media::DecodedFrame::new(4, 2, vec![128; 12], 1_000);
        let mut scratch = PublishScratch::default();
        runtime.publish(frame.clone(), &mut scratch);
        assert!(
            runtime.frames.lock().is_none(),
            "preview_enabled=false must skip populating frames mailbox"
        );

        runtime.set_preview_enabled(true);
        runtime.sync_output_transform(false, 90);
        runtime.publish(frame, &mut scratch);

        let guard = runtime.frames.lock();
        let published = guard.as_ref().expect("preview frame should be published");
        assert_eq!((published.width, published.height), (2, 4));
    }

    #[test]
    fn auto_framing_wires_into_publish_planes_and_zero_allocates() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.vcam_enabled = false;
        settings.preview_enabled = true;
        settings.auto_framing = true;
        let runtime = Runtime::new(&settings);

        let mut scratch = PublishScratch::default();
        assert_eq!(scratch.tracker.zoom, 1.25);
        assert_eq!(scratch.tracker.smoothing, 0.12);

        // Frame with dimensions 16x16 (I420 size: 16*16 + 16*16/2 = 384 bytes)
        let frame = phonecam_media::DecodedFrame::new(16, 16, vec![128; 384], 1_000);
        runtime.publish(frame.clone(), &mut scratch);

        let guard = runtime.frames.lock();
        let published = guard.as_ref().expect("frame should be published");
        assert_eq!((published.width, published.height), (16, 16));
        assert_eq!(published.bgra.len(), 16 * 16 * 4);

        // Verify scratch buffer was allocated to fit frame
        assert!(scratch.auto_framing_scratch.capacity() >= 16 * 16 * 4);
        let cap_before = scratch.auto_framing_scratch.capacity();

        // Publish a second frame: must reuse scratch without reallocation
        drop(guard);
        runtime.publish(frame, &mut scratch);
        assert_eq!(scratch.auto_framing_scratch.capacity(), cap_before);
    }

    #[test]
    fn broadcast_state_preserves_usb_adb_available_after_sync_usb_state() {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "phonecam_runtime_usb_test_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("adb.exe"), b"").unwrap();

        let adb = crate::adb::Adb::locate(Some(&dir)).expect("locate dummy adb.exe");
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        *runtime.adb.lock() = Some(adb);
        runtime.adb_checked.store(true, Ordering::Relaxed);

        runtime.sync_usb_state(Vec::new(), false);
        runtime.broadcast_state();

        let state = runtime.state.lock();
        let usb = &state.core.as_ref().unwrap().usb;
        assert!(
            usb.adb_available,
            "broadcast_state() must preserve core.usb.adb_available == true after sync_usb_state"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broadcast_state_reflects_vcam_states_and_error() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);

        runtime.vcam_enabled.store(true, Ordering::Relaxed);
        runtime.vcam_starting.store(true, Ordering::Relaxed);
        runtime.broadcast_state();
        assert_eq!(
            runtime
                .state
                .lock()
                .core
                .as_ref()
                .unwrap()
                .vcam
                .as_ref()
                .unwrap()
                .state,
            VcamState::Starting
        );

        runtime.vcam_starting.store(false, Ordering::Relaxed);
        *runtime.vcam_error.lock() = Some("Needs elevation".into());
        runtime.broadcast_state();
        {
            let state = runtime.state.lock();
            let vcam = state.core.as_ref().unwrap().vcam.as_ref().unwrap();
            assert_eq!(vcam.state, VcamState::Error);
            assert_eq!(vcam.error.as_deref(), Some("Needs elevation"));
        }

        *runtime.vcam_error.lock() = None;
        runtime.broadcast_state();
        assert_eq!(
            runtime
                .state
                .lock()
                .core
                .as_ref()
                .unwrap()
                .vcam
                .as_ref()
                .unwrap()
                .state,
            VcamState::Running
        );

        runtime.vcam_enabled.store(false, Ordering::Relaxed);
        runtime.broadcast_state();
        assert_eq!(
            runtime
                .state
                .lock()
                .core
                .as_ref()
                .unwrap()
                .vcam
                .as_ref()
                .unwrap()
                .state,
            VcamState::Stopped
        );
    }

    #[test]
    fn publish_skips_frame_bus_when_vcam_disabled() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.vcam_enabled = false;
        settings.preview_enabled = false;
        let runtime = Runtime::new(&settings);

        let frame = phonecam_media::DecodedFrame::new(4, 2, vec![128; 12], 1_000);
        let mut scratch = PublishScratch::default();
        runtime.publish(frame, &mut scratch);

        assert!(
            runtime.writer.lock().is_none(),
            "publish must not open FrameWriter when vcam_enabled is false"
        );
    }

    #[test]
    fn framebus_open_state_throttles_and_deduplicates_without_hiding_transitions() {
        let mut tracker = FramebusOpenState::default();
        assert!(tracker.should_attempt(1_000, 1920, 1080));

        // First failure logs immediately and backs off retries for FRAMEBUS_RETRY_INTERVAL_MS.
        assert_eq!(
            tracker.record_failure(
                1_000,
                1920,
                1080,
                "could not open the frame buffer file: Access is denied."
            ),
            FramebusLogDecision::LogImmediate
        );
        assert!(!tracker.should_attempt(1_035, 1920, 1080));
        assert!(!tracker.should_attempt(2_999, 1920, 1080));
        assert!(tracker.should_attempt(3_000, 1920, 1080));

        // Same error within 60s is suppressed and counted.
        assert_eq!(
            tracker.record_failure(
                3_000,
                1920,
                1080,
                "could not open the frame buffer file: Access is denied."
            ),
            FramebusLogDecision::Suppress
        );
        assert_eq!(
            tracker.record_failure(
                5_000,
                1920,
                1080,
                "could not open the frame buffer file: Access is denied."
            ),
            FramebusLogDecision::Suppress
        );

        // Periodic reminder after 60s reports suppressed count and resets counter.
        assert_eq!(
            tracker.record_failure(
                61_000,
                1920,
                1080,
                "could not open the frame buffer file: Access is denied."
            ),
            FramebusLogDecision::LogRepeatedSummary { suppressed: 2 }
        );

        // Transition to a different error message logs immediately (never hidden).
        assert_eq!(
            tracker.record_failure(
                63_000,
                1920,
                1080,
                "could not map the frame buffer: out of memory"
            ),
            FramebusLogDecision::LogImmediate
        );

        // Changing target resolution or resetting retry allows immediate retry.
        assert!(tracker.should_attempt(63_010, 1280, 720));
        assert!(!tracker.should_attempt(63_010, 1920, 1080));
        tracker.reset_retry();
        assert!(tracker.should_attempt(63_010, 1920, 1080));

        // Recovery clears failure state and reports prior failure transition.
        assert_eq!(
            tracker.record_failure(63_020, 1920, 1080, "other"),
            FramebusLogDecision::LogImmediate
        );
        assert_eq!(
            tracker.record_failure(65_020, 1920, 1080, "other"),
            FramebusLogDecision::Suppress
        );
        assert_eq!(tracker.record_success(), Some(1));
        assert!(tracker.should_attempt(65_030, 1920, 1080));
        assert_eq!(tracker.record_success(), None);
    }

    #[test]
    fn format_framebus_open_error_gives_actionable_hint_on_access_denied() {
        let denied =
            format_framebus_open_error("could not open the frame buffer file: Access is denied.");
        assert!(denied.starts_with(FRAMEBUS_OPEN_ERROR_PREFIX));
        assert!(denied.contains("Access is denied."));
        assert!(denied.contains("Re-register Virtual Camera"));

        let other = format_framebus_open_error("could not map the frame buffer: disk full");
        assert_eq!(
            other,
            "Could not open the virtual camera frame bus: could not map the frame buffer: disk full"
        );
    }

    #[test]
    fn runtime_initializes_quality_from_settings_and_computes_max_rung() {
        let mut manual = phonecam_ui::views::state::Settings::default();
        manual.quality_mode = QualityMode::Manual;
        let rt_manual = Runtime::new(&manual);
        assert!(!rt_manual.quality.lock().enabled());

        let mut auto = phonecam_ui::views::state::Settings::default();
        auto.quality_mode = QualityMode::Auto;
        auto.resolution = "1280x720".into();
        auto.fps = 60;
        let rt_auto = Runtime::new(&auto);
        assert!(rt_auto.quality.lock().enabled());
        assert_eq!(effective_max_rung(&auto, None), QualityRung::P720_60);

        auto.resolution = "1920x1080".into();
        auto.fps = 30;
        assert_eq!(effective_max_rung(&auto, None), QualityRung::P1080_30);

        auto.fps = 60;
        let caps = CapabilitiesPayload {
            device: phonecam_protocol::DeviceCapabilities {
                model: "Pixel".into(),
                android_version: 34,
                app_version: "1.0.0".into(),
            },
            cameras: vec![phonecam_protocol::CameraCapability {
                id: "0".into(),
                facing: phonecam_protocol::CameraFacing::Back,
                resolutions: vec!["1280x720".into(), "640x480".into()],
                fps: vec![30],
                torch: true,
                focus: true,
                zoom: true,
                exposure: false,
                white_balance: false,
                min_zoom: 1.0,
                max_zoom: 4.0,
                orientation_degrees: 90,
                ..Default::default()
            }],
        };
        // Facing match ("back" -> camera id "0") works alongside exact id match.
        auto.camera = "back".into();
        assert_eq!(effective_max_rung(&auto, Some(&caps)), QualityRung::P720_30);
    }

    #[test]
    fn framing_preset_seeds_pending_from_settings_at_startup() {
        use phonecam_media::effects::FramingPreset;
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.preferred_framing_preset = FramingPreset::Headshot;
        let runtime = Runtime::new(&settings);
        assert_eq!(
            *runtime.pending_framing_preset.lock(),
            Some(FramingPreset::Headshot)
        );
        runtime.apply_framing_preset(FramingPreset::Whiteboard);
        assert_eq!(
            runtime.state.lock().settings.preferred_framing_preset,
            FramingPreset::Whiteboard
        );
        assert_eq!(
            runtime.pending_framing_preset.lock().take(),
            Some(FramingPreset::Whiteboard)
        );
    }

    #[test]
    fn zebra_toggle_updates_settings_and_atomic_mirror() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        runtime.set_show_zebra_clipping(true);
        assert!(runtime.state.lock().settings.show_zebra_clipping);
        assert!(runtime.show_zebra_clipping.load(Ordering::Relaxed));
    }

    #[test]
    fn resolution_downgraded_notice_emits_and_retracts() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.resolution = "1920x1080".into();
        settings.fps = 60;
        settings.quality_mode = QualityMode::Manual;
        let runtime = Runtime::new(&settings);

        let downgraded = phonecam_protocol::PhoneState {
            streaming: true,
            camera: "0".into(),
            resolution: "1920x1080".into(),
            fps: 60,
            actual_resolution: "1280x720".into(),
            actual_fps: 60,
            bitrate: 4_000_000,
            mirror: false,
            rotation: 0,
            torch: false,
            zoom: 1.0,
            battery: 80,
            charging: false,
            thermal: phonecam_protocol::ThermalState::None,
            anti_flicker: phonecam_protocol::AntiFlickerMode::Auto,
            orientation: None,
            audio_sample_rate: None,
            actual_fps_mode: Some("high_speed".into()),
            physical_camera_id: None,
        };
        runtime.reconcile_video_downgrade(&downgraded);
        assert!(runtime
            .state
            .lock()
            .notices
            .iter()
            .any(|n| n.code == FailureCode::ResolutionDowngraded));

        // FPS-only fallback (1080p60 requested, 1080p30 active) also emits notice.
        let fps_fallback = phonecam_protocol::PhoneState {
            actual_resolution: "1920x1080".into(),
            actual_fps: 30,
            actual_fps_mode: Some("fallback".into()),
            ..downgraded.clone()
        };
        runtime.reconcile_video_downgrade(&fps_fallback);
        assert!(runtime
            .state
            .lock()
            .notices
            .iter()
            .any(|n| n.code == FailureCode::ResolutionDowngraded));

        let exact = phonecam_protocol::PhoneState {
            actual_resolution: "1920x1080".into(),
            actual_fps: 60,
            actual_fps_mode: Some("high_speed".into()),
            ..downgraded
        };
        runtime.reconcile_video_downgrade(&exact);
        assert!(!runtime
            .state
            .lock()
            .notices
            .iter()
            .any(|n| n.code == FailureCode::ResolutionDowngraded));
    }

    #[test]
    fn set_pairing_prompt_uses_nearby_or_advertised_name() {
        let settings = phonecam_ui::views::state::Settings::default();
        let runtime = Runtime::new(&settings);
        {
            let mut state = runtime.state.lock();
            let mut core = CoreState::default();
            core.nearby_phones.push(NearbyPhone {
                device_id: "dev-1".into(),
                name: "Pixel 8 Pro".into(),
                model: "GC3VE".into(),
                address: "192.168.1.50".into(),
                android_version: 34,
                streaming: false,
            });
            state.core = Some(core);
        }
        runtime.set_pairing_prompt("dev-1");
        let prompt = runtime.state.lock().pairing_prompt.clone().unwrap();
        assert_eq!(prompt.name, "Pixel 8 Pro");
        assert_eq!(prompt.model, "GC3VE");

        runtime.set_pairing_prompt_with_name("dev-2", Some("Galaxy S24"));
        let prompt2 = runtime.state.lock().pairing_prompt.clone().unwrap();
        assert_eq!(prompt2.name, "Galaxy S24");
        assert_eq!(prompt2.model, "Android");
    }

    #[test]
    fn hidden_window_skips_preview_mailbox_while_toast_flag_tracks_state() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.vcam_enabled = false;
        settings.preview_enabled = true;
        let runtime = Runtime::new(&settings);

        assert!(!runtime.has_active_toast());
        runtime.state.lock().set_toast("Saved", 3_000);
        runtime.bump_state_version();
        assert!(runtime.has_active_toast());

        runtime.set_window_visible(false);
        let frame = phonecam_media::DecodedFrame::new(4, 2, vec![128; 12], 1_000);
        let mut scratch = PublishScratch::default();
        runtime.publish(frame, &mut scratch);
        assert!(
            runtime.frames.lock().is_none(),
            "hidden/minimized window must skip preview BGRA mailbox"
        );
    }

    #[test]
    fn audio_stream_toggling_resets_level_and_updates_settings() {
        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());
        runtime.set_audio_stream(true);
        assert!(runtime.state.lock().settings.stream_audio);

        {
            let mut state = runtime.state.lock();
            state.audio_level = 0.85;
        }
        assert_eq!(runtime.state.lock().audio_level, 0.85);

        runtime.set_audio_stream(false);
        assert!(!runtime.state.lock().settings.stream_audio);
        assert_eq!(runtime.state.lock().audio_level, 0.0);
    }

    #[test]
    fn set_zoom_respects_ultrawide_min_zoom_from_capabilities() {
        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());

        // Fallback allows down to 0.5x when capabilities are not yet populated.
        runtime.set_zoom(0.5);
        assert!(matches!(
            runtime.outbox.lock().last(),
            Some(DesktopToPhone::SetImage { zoom, .. }) if (*zoom - 0.5).abs() < 0.001
        ));

        // Explicit ultrawide capability (0.6x..8.0x) clamps to 0.6x.
        runtime.state.lock().capabilities = Some(CapabilitiesPayload {
            device: phonecam_protocol::DeviceCapabilities {
                model: "Pixel".into(),
                android_version: 34,
                app_version: "1.0.0".into(),
            },
            cameras: vec![phonecam_protocol::CameraCapability {
                id: "back".into(),
                facing: phonecam_protocol::CameraFacing::Back,
                resolutions: vec!["1920x1080".into()],
                fps: vec![30],
                torch: true,
                focus: true,
                zoom: true,
                exposure: true,
                white_balance: true,
                min_zoom: 0.6,
                max_zoom: 8.0,
                orientation_degrees: 90,
                ..Default::default()
            }],
        });

        runtime.set_zoom(0.3);
        assert!(matches!(
            runtime.outbox.lock().last(),
            Some(DesktopToPhone::SetImage { zoom, .. }) if (*zoom - 0.6).abs() < 0.001
        ));
    }

    #[test]
    fn send_start_stream_queues_persisted_sensor_controls() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.exposure = -2;
        settings.white_balance_kelvin = Some(4800);
        settings.focus_distance = Some(3.5);
        settings.anti_flicker = AntiFlickerMode::Hz50;
        let runtime = Runtime::new(&settings);

        runtime.send_start_stream(true);

        let outbox = runtime.outbox.lock().clone();
        assert!(outbox
            .iter()
            .any(|m| matches!(m, DesktopToPhone::SetExposure { compensation: -2 })));
        assert!(outbox
            .iter()
            .any(|m| matches!(m, DesktopToPhone::SetWhiteBalance { kelvin: Some(4800) })));
        assert!(outbox.iter().any(|m| matches!(
            m,
            DesktopToPhone::SetFocus { distance: Some(d) } if (*d - 3.5).abs() < 0.001
        )));
        assert!(outbox.iter().any(|m| matches!(
            m,
            DesktopToPhone::SetAntiFlicker {
                mode: AntiFlickerMode::Hz50
            }
        )));
        assert!(outbox.iter().any(|m| matches!(
            m,
            DesktopToPhone::SetQualityMode {
                mode: QualityMode::Auto
            }
        )));
        assert!(matches!(outbox.last(), Some(DesktopToPhone::StartStream)));
    }

    #[test]
    fn flush_pending_requeues_unsent_commands_on_write_failure() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::net::TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        drop(server);

        let conn = Connection::new(client).unwrap();
        conn.close();

        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());
        runtime.queue_command(DesktopToPhone::SetExposure { compensation: 1 });
        runtime.queue_command(DesktopToPhone::StartStream);

        runtime.flush_pending(&conn);

        let outbox = runtime.outbox.lock().clone();
        assert_eq!(outbox.len(), 2);
        assert!(matches!(
            outbox[0],
            DesktopToPhone::SetExposure { compensation: 1 }
        ));
        assert!(matches!(outbox[1], DesktopToPhone::StartStream));
    }

    #[test]
    fn hidden_window_with_visual_fx_runs_fx_pipeline_without_populating_preview() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.vcam_enabled = true;
        settings.preview_enabled = true;
        settings.lut_preset = phonecam_media::LutPreset::WarmStudio;
        settings.portrait_blur = true;
        settings.auto_framing = true;
        let runtime = Runtime::new(&settings);
        runtime.set_window_visible(false);

        let frame = phonecam_media::DecodedFrame::new(16, 16, vec![128; 384], 1_000);
        let mut scratch = PublishScratch::default();
        runtime.publish(frame, &mut scratch);

        assert!(runtime.frames.lock().is_none());
        assert_eq!(
            scratch.bgra.len(),
            16 * 16 * 4,
            "visual FX path must still execute for vcam when window is hidden"
        );
    }

    #[test]
    fn set_audio_output_device_normalizes_and_bumps_generation() {
        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());
        let gen0 = runtime.audio_out_generation.load(Ordering::Acquire);

        runtime.set_audio_output_device(Some("default".into()));
        assert_eq!(
            runtime.state.lock().settings.audio_output_device.as_deref(),
            Some("default")
        );
        let gen1 = runtime.audio_out_generation.load(Ordering::Acquire);
        assert!(gen1 > gen0);

        runtime.set_audio_output_device(Some("monitor_only".into()));
        assert_eq!(runtime.state.lock().settings.audio_output_device, None);
        let gen2 = runtime.audio_out_generation.load(Ordering::Acquire);
        assert!(gen2 > gen1);

        runtime.refresh_audio_devices();
    }

    #[test]
    fn latest_keyframe_index_finds_newest_idr_for_catchup() {
        let pkt = |flags: VideoFlags, pts: i64| IngestPacket {
            flags,
            pts,
            total_len: VIDEO_HEADER_SIZE,
            buf: Vec::new(),
        };

        let mut q = VecDeque::new();
        q.push_back(pkt(VideoFlags::NONE, 1));
        q.push_back(pkt(VideoFlags::NONE, 2));
        assert_eq!(latest_keyframe_index(&q), None);

        q.push_back(pkt(VideoFlags::KEYFRAME, 3));
        assert_eq!(latest_keyframe_index(&q), Some(2));

        q.push_back(pkt(VideoFlags::NONE, 4));
        assert_eq!(latest_keyframe_index(&q), Some(2));

        q.push_back(pkt(VideoFlags::CODEC_CONFIG, 5));
        q.push_back(pkt(VideoFlags::KEYFRAME, 6));
        assert_eq!(latest_keyframe_index(&q), Some(5));
    }

    #[test]
    fn ping_coalesces_in_outbox_and_stamps_on_flush_write() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::net::TcpStream::connect(addr).unwrap();
        let (_server, _) = listener.accept().unwrap();
        let conn = Connection::new(client).unwrap();

        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());
        runtime.queue_command(DesktopToPhone::Ping { server_nonce: 1 });
        runtime.queue_command(DesktopToPhone::Ping { server_nonce: 2 });
        runtime.queue_command(DesktopToPhone::Ping { server_nonce: 3 });

        assert_eq!(
            runtime.outbox.lock().len(),
            1,
            "duplicate pings must coalesce to the latest nonce"
        );
        assert_eq!(
            runtime.session.ping_sent_at_us.load(Ordering::Acquire),
            0,
            "ping_sent_at_us must NOT be stamped before socket write"
        );

        runtime.flush_pending(&conn);
        assert_eq!(runtime.last_ping_nonce.load(Ordering::Acquire), 3);
        assert!(
            runtime.session.ping_sent_at_us.load(Ordering::Acquire) > 0,
            "ping_sent_at_us must be stamped when Ping is written to the socket"
        );
    }

    #[test]
    fn set_video_switches_to_manual_and_resets_adaptive_quality() {
        let mut settings = phonecam_ui::views::state::Settings::default();
        settings.quality_mode = QualityMode::Auto;
        settings.resolution = "1280x720".into();
        settings.fps = 30;
        let runtime = Runtime::new(&settings);
        assert!(runtime.quality.lock().enabled());

        runtime.set_video("1920x1080".into(), Some(60), 12_000_000);
        assert!(!runtime.quality.lock().enabled());
        assert_eq!(
            runtime.state.lock().settings.quality_mode,
            QualityMode::Manual
        );
        assert_eq!(runtime.state.lock().settings.fps, 60);
        assert_eq!(runtime.state.lock().settings.bitrate, 12_000_000);
        assert!(runtime.outbox.lock().iter().any(|m| matches!(
            m,
            DesktopToPhone::SetQualityMode {
                mode: QualityMode::Manual
            }
        )));
    }

    #[test]
    fn custom_lut_strength_load_clear_and_reset_auto_framing() {
        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());

        runtime.set_lut_strength(1.5);
        assert!((runtime.state.lock().settings.lut_strength - 1.0).abs() < 1e-6);
        runtime.set_lut_strength(0.42);
        assert!((runtime.state.lock().settings.lut_strength - 0.42).abs() < 1e-6);

        let dir = std::env::temp_dir().join(format!("phonecam-lut-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cube_path = dir.join("test_film.cube");
        let cube = "\
TITLE \"Test Film\"
LUT_3D_SIZE 2
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
";
        std::fs::write(&cube_path, cube).unwrap();

        let loaded_name = runtime.load_custom_lut(&cube_path).expect("load cube LUT");
        assert_eq!(loaded_name, "Test Film");
        assert!(runtime.has_custom_lut.load(Ordering::Acquire));
        assert_eq!(
            runtime.state.lock().settings.custom_lut_name.as_deref(),
            Some("Test Film")
        );

        runtime.clear_custom_lut();
        assert!(!runtime.has_custom_lut.load(Ordering::Acquire));
        assert_eq!(runtime.state.lock().settings.custom_lut_name, None);

        let gen_before = runtime.auto_framing_reset_gen.load(Ordering::Acquire);
        runtime.state.lock().tracking_locked = true;
        runtime.reset_auto_framing();
        assert!(runtime.auto_framing_reset_gen.load(Ordering::Acquire) > gen_before);
        assert!(!runtime.state.lock().tracking_locked);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn studio_ten_zoom_keeps_wide_source_and_restores_focus() {
        use phonecam_media::{GestureEvent, GestureMode, GestureResult, HandGesture};
        let runtime = Runtime::new(&phonecam_ui::views::Settings::default());
        let mut scratch = PublishScratch::default();
        for (id, gesture) in [HandGesture::PeaceV, HandGesture::Fist, HandGesture::Horns]
            .into_iter()
            .enumerate()
        {
            let action = GestureResult {
                event: GestureEvent {
                    gesture,
                    triggered: true,
                    event_id: id as u64 + 1,
                    ..Default::default()
                },
                hold_progress: 1.,
                mode: GestureMode::StudioTen,
            };
            runtime.process_async_gesture(&mut scratch, action, true, false);
            if id < 2 {
                assert!(runtime.outbox.lock().is_empty());
                assert_eq!(scratch.tracker.target_zoom, if id == 0 { 2. } else { 1. });
                for _ in 0..180 {
                    scratch.tracker.step_manual_zoom(1. / 30.);
                }
                assert!((scratch.tracker.zoom - scratch.tracker.target_zoom).abs() < 0.01);
            } else {
                assert!(matches!(
                    runtime.outbox.lock().last(),
                    Some(DesktopToPhone::SetFocus { distance: None })
                ));
            }
        }
    }
    #[test]
    fn standalone_hand_gesture_routes_zoom_and_expires_hud_chip() {
        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());
        let mut scratch = PublishScratch::default();

        let peace = phonecam_media::GestureResult {
            event: phonecam_media::GestureEvent {
                gesture: phonecam_media::HandGesture::PeaceV,
                confidence: 0.9,
                triggered: true,
                ..Default::default()
            },
            hold_progress: 1.0,
            mode: phonecam_media::GestureMode::CoreThree,
        };
        runtime.ar_overlay_mode.store(
            ar_overlay_to_u8(phonecam_media::ArOverlayMode::Pointer),
            Ordering::Release,
        );
        runtime.process_async_gesture(&mut scratch, peace, true, false);
        assert!(runtime.outbox.lock().is_empty());
        runtime.ar_overlay_mode.store(0, Ordering::Release);
        runtime.process_async_gesture(&mut scratch, peace, true, false);
        assert!(matches!(
            runtime.outbox.lock().last(),
            Some(DesktopToPhone::SetImage { zoom, .. }) if (*zoom - 2.0).abs() < 0.01
        ));
        assert!(runtime.state.lock().gesture_action.is_some());

        // Expiring past the ~2.5s window clears the HUD chip cleanly.
        let future = now_ms() + 3_000;
        runtime.expire_gesture_chip_if_due(future);
        assert_eq!(runtime.state.lock().gesture_action, None);
        assert_eq!(runtime.state.lock().active_gesture, None);
    }

    #[test]
    fn sync_usb_state_separates_offline_from_unauthorized_and_tracks_forwarding_serial() {
        use crate::adb::AdbDevice;

        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());
        runtime.broadcast_state();

        // An offline wireless ADB device must emit AdbOffline, NOT UsbUnauthorized.
        runtime.sync_usb_state(
            vec![AdbDevice {
                serial: "192.168.1.50:41451".into(),
                model: "SM_A346E".into(),
                state: "offline".into(),
            }],
            false,
        );
        {
            let state = runtime.state.lock();
            assert!(state.has_notice(FailureCode::AdbOffline));
            assert!(!state.has_notice(FailureCode::UsbUnauthorized));
            assert_eq!(state.active_forwarding_serial, None);
        }

        // Active forwarding populates active_forwarding_serial from active_usb_serial only when forwarding.
        *runtime.active_usb_serial.lock() = Some("R5CX12345".into());
        runtime.sync_usb_state(
            vec![
                AdbDevice {
                    serial: "R5CX12345".into(),
                    model: "Galaxy".into(),
                    state: "device".into(),
                },
                AdbDevice {
                    serial: "192.168.1.50:41451".into(),
                    model: "SM_A346E".into(),
                    state: "offline".into(),
                },
            ],
            true,
        );
        {
            let state = runtime.state.lock();
            assert!(!state.has_notice(FailureCode::AdbOffline));
            assert!(!state.has_notice(FailureCode::UsbUnauthorized));
            assert_eq!(state.active_forwarding_serial.as_deref(), Some("R5CX12345"));
        }
    }

    #[test]
    fn sync_gesture_hold_hud_propagates_candidate_progress_and_clears() {
        let runtime = Runtime::new(&phonecam_ui::views::state::Settings::default());
        let mut scratch = PublishScratch::default();

        runtime.sync_gesture_hold_hud(
            &mut scratch,
            Some(phonecam_media::HandGesture::PeaceV),
            0.48,
        );
        {
            let state = runtime.state.lock();
            assert_eq!(state.gesture_candidate.as_deref(), Some("Peace / V-Sign"));
            assert!((state.gesture_hold_progress - 0.48).abs() < 1e-6);
        }

        // Clearing active candidate resets HUD progress and label immediately.
        runtime.sync_gesture_hold_hud(&mut scratch, None, 0.0);
        {
            let state = runtime.state.lock();
            assert_eq!(state.gesture_candidate, None);
            assert_eq!(state.gesture_hold_progress, 0.0);
        }
    }

    fn test_sps_annex_b(width_mbs: u32, height_mbs: u32, crop_bottom: u32) -> Vec<u8> {
        let mut bits: Vec<u8> = Vec::new();
        let push_bits = |bits: &mut Vec<u8>, value: u32, count: u32| {
            for i in (0..count).rev() {
                bits.push(((value >> i) & 1) as u8);
            }
        };
        let push_ue = |bits: &mut Vec<u8>, value: u32| {
            let v = value + 1;
            let len = 32 - v.leading_zeros();
            for _ in 0..len - 1 {
                bits.push(0);
            }
            push_bits(bits, v, len);
        };
        push_bits(&mut bits, 66, 8);
        push_bits(&mut bits, 0xC0, 8);
        push_bits(&mut bits, 30, 8);
        push_ue(&mut bits, 0);
        push_ue(&mut bits, 0);
        push_ue(&mut bits, 0);
        push_ue(&mut bits, 4);
        push_ue(&mut bits, 1);
        push_bits(&mut bits, 0, 1);
        push_ue(&mut bits, width_mbs - 1);
        push_ue(&mut bits, height_mbs - 1);
        push_bits(&mut bits, 1, 1);
        push_bits(&mut bits, 1, 1);
        if crop_bottom > 0 {
            push_bits(&mut bits, 1, 1);
            push_ue(&mut bits, 0);
            push_ue(&mut bits, 0);
            push_ue(&mut bits, 0);
            push_ue(&mut bits, crop_bottom);
        } else {
            push_bits(&mut bits, 0, 1);
        }
        push_bits(&mut bits, 0, 1);
        push_bits(&mut bits, 1, 1);
        while bits.len() % 8 != 0 {
            bits.push(0);
        }
        let mut out = vec![0x00, 0x00, 0x00, 0x01, 0x67];
        for chunk in bits.chunks(8) {
            let mut b = 0u8;
            for &bit in chunk {
                b = (b << 1) | bit;
            }
            out.push(b);
        }
        out
    }

    #[test]
    fn codec_config_size_change_resets_saw_keyframe_and_decoder() {
        let mut decoder = H264Decoder::new().expect("create decoder");
        let sps_720 = test_sps_annex_b(80, 45, 0);
        let sps_1080 = test_sps_annex_b(120, 68, 4);

        let mut saw_keyframe = false;
        let mut errors = 0;

        apply_codec_config_packet(&mut decoder, &sps_720, &mut saw_keyframe, &mut errors);
        assert_eq!(
            decoder.dimensions(),
            Some(phonecam_media::Dimensions {
                width: 1280,
                height: 720
            })
        );

        // Simulate active 720p stream where a keyframe was already seen.
        saw_keyframe = true;
        errors = 2;

        // Receiving another 720p SPS keeps saw_keyframe intact.
        apply_codec_config_packet(&mut decoder, &sps_720, &mut saw_keyframe, &mut errors);
        assert!(saw_keyframe);

        // Switching 720p -> 1080p resets saw_keyframe so delta frames wait for IDR.
        apply_codec_config_packet(&mut decoder, &sps_1080, &mut saw_keyframe, &mut errors);
        assert!(!saw_keyframe);
        assert_eq!(errors, 0);
        assert_eq!(
            decoder.dimensions(),
            Some(phonecam_media::Dimensions {
                width: 1920,
                height: 1080
            })
        );
    }

    #[test]
    fn parse_audio_packet_header_validates_pcma_and_bounds() {
        let mut hdr = [0u8; AUDIO_HEADER_SIZE];
        hdr[0..4].copy_from_slice(&AUDIO_MAGIC_BYTES);
        hdr[4] = phonecam_protocol::AudioFlags::DISCONTINUITY.0;
        hdr[5] = 1;
        hdr[8..16].copy_from_slice(&987_654_321_u64.to_be_bytes());
        hdr[16..20].copy_from_slice(&2048_u32.to_be_bytes());

        let parsed = AudioPacketHeader::parse_header(&hdr).expect("valid PCMA header");
        assert_eq!(parsed.flags, phonecam_protocol::AudioFlags::DISCONTINUITY);
        assert!(parsed.flags.is_discontinuity());
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.pts_us, 987_654_321);
        assert_eq!(parsed.payload_len, 2048);

        let mut bad_magic = hdr;
        bad_magic[0] = b'X';
        assert!(AudioPacketHeader::parse_header(&bad_magic).is_err());

        let mut zero_channels = hdr;
        zero_channels[5] = 0;
        assert!(AudioPacketHeader::parse_header(&zero_channels).is_err());

        let mut too_big = hdr;
        too_big[16..20].copy_from_slice(&((MAX_AUDIO_PAYLOAD as u32) + 1).to_be_bytes());
        assert!(AudioPacketHeader::parse_header(&too_big).is_err());
    }

    #[test]
    fn manual_quality_mode_triggers_emergency_thermal_override_on_critical() {
        let dir = std::env::temp_dir().join(format!("phonecam-rt-thermal-{}", std::process::id()));
        crate::settings::set_data_dir_override_for_test(Some(dir.clone()));

        let settings = phonecam_ui::views::state::Settings {
            quality_mode: QualityMode::Manual,
            resolution: "1920x1080".into(),
            fps: 60,
            ..Default::default()
        };
        let runtime = Runtime::new(&settings);
        *runtime.session.phone_state.lock() = Some(phonecam_protocol::PhoneState {
            actual_resolution: "1920x1080".into(),
            actual_fps: 60,
            thermal: phonecam_protocol::ThermalState::Moderate,
            ..Default::default()
        });
        *runtime.session.phone_thermal.lock() = phonecam_protocol::ThermalState::Moderate;

        // Moderate thermal in manual mode must hold (respect user's manual lock).
        runtime.tick_quality();
        assert!(runtime.outbox.lock().is_empty());

        // Critical thermal must override manual mode and step down one rung.
        *runtime.session.phone_thermal.lock() = phonecam_protocol::ThermalState::Critical;
        runtime.tick_quality();
        let outbox = runtime.outbox.lock().clone();
        assert!(
            matches!(outbox.as_slice(), [DesktopToPhone::SetVideo { .. }]),
            "expected emergency SetVideo step-down in manual mode, got {outbox:?}"
        );

        crate::settings::set_data_dir_override_for_test(None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn verified_upgrade(
    path: &std::path::Path,
    expected: Option<&str>,
    install: impl FnOnce(&std::path::Path) -> Result<(), String>,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let mismatch = "Bundled APK could not be verified. Download the matching Android APK from the official release.";
    let expected = expected.ok_or(mismatch)?;
    // Keep the same Windows file open without write/delete sharing through install.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut source = options.open(path).map_err(|_| mismatch)?;
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut source, &mut data).map_err(|_| mismatch)?;
    if data.is_empty()
        || !expected.eq_ignore_ascii_case(
            &Sha256::digest(&data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
    {
        return Err(mismatch.into());
    }
    install(path).map_err(|err| {
        if crate::adb::is_signature_mismatch_error(&err) {
            "Update cancelled on the connected USB phone. Signing keys differ. Keep the installed app and use its original update source. Removing it manually erases local data and pairing.".into()
        } else {
            format!("APK update failed: {err}")
        }
    })
}

#[test]
fn verified_upgrade_never_retries_mismatch() {
    use sha2::{Digest, Sha256};
    let path = std::path::Path::new(file!());
    let path = std::path::Path::new(path.file_name().unwrap());
    let path = std::path::Path::new("src").join(path);
    let hash = Sha256::digest(std::fs::read(&path).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    for pin in [None, Some("wrong")] {
        assert!(verified_upgrade(&path, pin, |_| panic!("unexpected ADB")).is_err());
    }
    let err = verified_upgrade(&path, Some(&hash), |_| {
        Err("INSTALL_FAILED_UPDATE_INCOMPATIBLE".into())
    })
    .unwrap_err();
    assert!(err.contains("cancelled"));
    assert!(verified_upgrade(&path, Some(&hash), |_| Ok(())).is_ok());
}

// Strict mode requires evidence of both foreground and background. A saturated
// mask or a narrow band of noise is not a trustworthy person cutout.
fn plausible_cutout(mask: &[u8]) -> bool {
    const MIN: usize = phonecam_media::MATTE_BYTES / 200;
    if mask.len() != phonecam_media::MATTE_BYTES {
        return false;
    }
    let (mut foreground, mut background) = (0, 0);
    for &alpha in mask {
        foreground += usize::from(alpha >= 192);
        background += usize::from(alpha <= 63);
        if foreground >= MIN && background >= MIN {
            return true;
        }
    }
    false
}

#[test]
fn matte_gate_rejects_uniform_uncertain_or_partial_masks() {
    let mut mask = vec![255; phonecam_media::MATTE_BYTES];
    assert!(!plausible_cutout(&mask));
    mask[..10].fill(0);
    assert!(!plausible_cutout(&mask));
    mask[..1024].fill(0);
    assert!(plausible_cutout(&mask));
    assert!(!plausible_cutout(&mask[1..]));
    mask.fill(128);
    assert!(!plausible_cutout(&mask));
    mask.fill(0);
    assert!(!plausible_cutout(&mask));
}

#[derive(Default)]
struct MatteGate {
    epoch: (u64, u64),
    last: u64,
    healthy: u8,
    since: Option<std::time::Instant>,
}

impl MatteGate {
    fn accept(
        &mut self,
        now: std::time::Instant,
        submitted: Option<std::time::Instant>,
        epoch: (u64, u64),
        seq: u64,
        valid: bool,
    ) -> bool {
        let since = *self.since.get_or_insert(now);
        if !valid
            || seq == 0
            || !submitted.is_some_and(|t| {
                t >= since
                    && t <= now
                    && now.duration_since(t) < std::time::Duration::from_millis(150)
            })
        {
            self.healthy = 0;
            return false;
        }
        if epoch != self.epoch {
            self.healthy = 0;
            self.epoch = epoch;
            self.last = 0;
        }
        if seq < self.last {
            self.healthy = 0;
            return false;
        }
        if self.last != seq {
            self.last = seq;
            self.healthy = (self.healthy + 1).min(2);
        }
        self.healthy == 2
    }
}

#[test]
fn matte_gate_expires_and_requires_distinct_recovery() {
    let mut gate = MatteGate::default();
    let t = std::time::Instant::now();
    let step = |ms| t + std::time::Duration::from_millis(ms);
    for (ms, seq, valid, want) in [
        (0, 1, true, false),
        (20, 1, true, false),
        (149, 2, true, true),
        (150, 2, true, false),
        (151, 2, true, false),
        (160, 3, true, false),
        (170, 4, true, true),
        (180, 5, false, false),
    ] {
        assert_eq!(
            gate.accept(
                step(ms),
                Some(if seq <= 2 { t } else { step(ms) }),
                (1, 1),
                seq,
                valid
            ),
            want
        );
    }
    assert!(!gate.accept(step(190), Some(step(190)), (1, 2), 6, true));
    assert!(!gate.accept(step(200), Some(step(200)), (1, 2), 5, true));
    assert!(!gate.accept(step(210), Some(step(210)), (1, 2), 7, true));
    assert!(gate.accept(step(220), Some(step(220)), (1, 2), 8, true));
}
