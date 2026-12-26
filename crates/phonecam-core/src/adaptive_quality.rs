//! The adaptive quality ladder (PRD Â§48, docs Â§11).
//!
//! The controller lives in the core, not the phone, because the evidence is
//! split across both ends: the phone owns the encoder and the thermal sensor,
//! the desktop owns the round trip and the decode path. A single decision has to
//! be made where both are visible, and putting it here means the phone keeps one
//! job (encode what it is asked to encode) and two controllers cannot fight over
//! the same encoder.
//!
//! The ladder is deliberately asymmetric: quick to drop, slow to climb back.
//! A drop protects a stream the user is watching; a climb is a guess about a
//! link that has only just recovered.

use std::collections::BTreeMap;

use phonecam_protocol::{parse_resolution, ThermalState};

/// One rung of the ladder, ordered worst-first so `+1` is always an improvement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum QualityRung {
    P480_30 = 0,
    P480_60 = 1,
    P720_30 = 2,
    P720_60 = 3,
    #[default]
    P1080_30 = 4,
    P1080_60 = 5,
    P1440_30 = 6,
    P1440_60 = 7,
    P2160_30 = 8,
}

pub const QUALITY_RUNG_COUNT: usize = 9;

impl QualityRung {
    pub const ALL: [QualityRung; QUALITY_RUNG_COUNT] = [
        QualityRung::P480_30,
        QualityRung::P480_60,
        QualityRung::P720_30,
        QualityRung::P720_60,
        QualityRung::P1080_30,
        QualityRung::P1080_60,
        QualityRung::P1440_30,
        QualityRung::P1440_60,
        QualityRung::P2160_30,
    ];

    pub fn resolution(self) -> &'static str {
        match self {
            Self::P480_30 | Self::P480_60 => "640x480",
            Self::P720_30 | Self::P720_60 => "1280x720",
            Self::P1080_30 | Self::P1080_60 => "1920x1080",
            Self::P1440_30 | Self::P1440_60 => "2560x1440",
            Self::P2160_30 => "3840x2160",
        }
    }

    pub fn pixels(self) -> u64 {
        match self {
            Self::P480_30 | Self::P480_60 => 640 * 480,
            Self::P720_30 | Self::P720_60 => 1280 * 720,
            Self::P1080_30 | Self::P1080_60 => 1920 * 1080,
            Self::P1440_30 | Self::P1440_60 => 2560 * 1440,
            Self::P2160_30 => 3840 * 2160,
        }
    }

    pub fn fps(self) -> u32 {
        match self {
            Self::P480_60 | Self::P720_60 | Self::P1080_60 | Self::P1440_60 => 60,
            Self::P480_30 | Self::P720_30 | Self::P1080_30 | Self::P1440_30 | Self::P2160_30 => 30,
        }
    }

    pub fn bitrate(self) -> u64 {
        match self {
            Self::P480_30 => 1_500_000,
            Self::P480_60 => 2_500_000,
            Self::P720_30 => 4_000_000,
            Self::P720_60 => 6_000_000,
            Self::P1080_30 => 8_000_000,
            Self::P1080_60 => 12_000_000,
            Self::P1440_30 => 12_000_000,
            Self::P1440_60 => 16_000_000,
            Self::P2160_30 => 20_000_000,
        }
    }

    /// The label shown in the UI. A silent quality change reads as a bug, so
    /// every change is announced with this.
    pub fn label(self) -> &'static str {
        match self {
            Self::P480_30 => "480p30",
            Self::P480_60 => "480p60",
            Self::P720_30 => "720p30",
            Self::P720_60 => "720p60",
            Self::P1080_30 => "1080p30",
            Self::P1080_60 => "1080p60",
            Self::P1440_30 => "1440p30",
            Self::P1440_60 => "1440p60",
            Self::P2160_30 => "4K30",
        }
    }

    pub fn step_down(self) -> Option<Self> {
        let idx = self as usize;
        if idx == 0 {
            None
        } else {
            Some(Self::ALL[idx - 1])
        }
    }

    pub fn step_up(self) -> Option<Self> {
        let idx = self as usize;
        Self::ALL.get(idx + 1).copied()
    }

    /// The rung a stream at `resolution` x `fps` corresponds to.
    ///
    /// Handles both landscape (`1280x720`) and portrait (`720x1280`) orientation strings.
    pub fn for_stream(resolution: &str, fps: u32) -> Option<Self> {
        if let Some(exact) = Self::ALL
            .into_iter()
            .find(|r| r.resolution() == resolution && r.fps() == fps)
        {
            return Some(exact);
        }
        let (w, h) = parse_resolution(resolution)?;
        let (long, short) = (w.max(h), w.min(h));
        Self::ALL.into_iter().find(|r| {
            r.fps() == fps
                && parse_resolution(r.resolution())
                    .map(|(rw, rh)| (rw.max(rh), rw.min(rh)) == (long, short))
                    .unwrap_or(false)
        })
    }

    /// Computes the highest ladder rung allowed by a user's `resolution` and `max_fps`
    /// (`max_fps == 0` means auto FPS, permitting up to 60 fps).
    ///
    /// Never silently downgrades `720p60` to `720p30` or caps above-1080p requests.
    pub fn ceiling_for(resolution: &str, max_fps: u32) -> Self {
        let effective_fps = if max_fps == 0 { 60 } else { max_fps };

        if resolution.trim().is_empty() || resolution.trim().eq_ignore_ascii_case("auto") {
            return if effective_fps >= 60 {
                Self::P1080_60
            } else {
                Self::P1080_30
            };
        }

        if let Some((w, h)) = parse_resolution(resolution.trim()) {
            let req_pixels = (w as u64).saturating_mul(h as u64);
            return Self::ALL
                .into_iter()
                .rev()
                .find(|r| r.pixels() <= req_pixels && r.fps() <= effective_fps)
                .unwrap_or(Self::P480_30);
        }

        if effective_fps >= 60 {
            Self::P1080_60
        } else {
            Self::P1080_30
        }
    }

    /// The highest rung a camera can actually serve.
    ///
    /// Used as the ladder's ceiling. Returns `None` when nothing matches, which
    /// the caller treats as "no ceiling" rather than "no support".
    pub fn highest_supported(resolutions: &[String], frame_rates: &[u32]) -> Option<Self> {
        Self::ALL.into_iter().rev().find(|r| {
            resolutions.iter().any(|s| s == r.resolution()) && frame_rates.contains(&r.fps())
        })
    }

    /// Camera capability ceiling that respects per-resolution `resolution_max_fps` caps
    /// when reported by the phone, falling back to flat `frame_rates` for older phones.
    pub fn highest_supported_for_camera(
        resolutions: &[String],
        frame_rates: &[u32],
        resolution_max_fps: &BTreeMap<String, u32>,
    ) -> Option<Self> {
        if resolution_max_fps.is_empty() {
            return Self::highest_supported(resolutions, frame_rates);
        }
        Self::ALL.into_iter().rev().find(|r| {
            let size = r.resolution();
            let has_size = resolutions.iter().any(|s| s == size);
            let max_for_size = resolution_max_fps.get(size).copied().unwrap_or(0);
            has_size && max_for_size >= r.fps()
        })
    }
}

/* ------------------------------------------------------------------ */
/* Thresholds                                                          */
/* ------------------------------------------------------------------ */

/// How long evidence must persist before stepping down.
pub const STEP_DOWN_DWELL_MS: i64 = 10_000;
/// How long a clean stream must run before stepping back up.
pub const STEP_UP_DWELL_MS: i64 = 30_000;
/// Above this drop rate the stream is struggling.
pub const BAD_DROP_PERCENT: f64 = 3.0;
/// Below this drop rate, and under the RTT ceiling, the stream is clean.
pub const CLEAN_DROP_PERCENT: f64 = 0.5;
/// A round trip at or under this is clean.
pub const CLEAN_RTT_US: i64 = 60_000;
/// Twice the clean threshold counts as a struggling link.
pub const SLOW_RTT_US: i64 = CLEAN_RTT_US * 2;

/* ------------------------------------------------------------------ */
/* Inputs and outputs                                                  */
/* ------------------------------------------------------------------ */

/// One measurement of the link, from both ends.
#[derive(Debug, Clone)]
pub struct QualitySample {
    /// The rung actually encoding, from the phone's own report.
    pub current: QualityRung,
    /// The highest rung the user's settings and the camera allow.
    pub max_rung: QualityRung,
    /// Phone-reported encoder drops.
    pub dropped_percent: f64,
    /// Measured round trip in microseconds. `0` means unmeasured, which is
    /// treated as "no evidence" rather than "a perfect link".
    pub rtt_us: i64,
    pub thermal: ThermalState,
    /// The decoder could not keep up since the last tick.
    pub decode_struggling: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QualityAction {
    Hold,
    StepDown(QualityRung),
    StepUp(QualityRung),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityDecision {
    pub action: QualityAction,
    /// Shown to the user. Every automatic change is announced, because a silent
    /// quality change reads as a bug.
    pub reason: &'static str,
}

impl QualityDecision {
    fn hold() -> Self {
        Self {
            action: QualityAction::Hold,
            reason: "",
        }
    }
    pub fn target(&self) -> Option<QualityRung> {
        match self.action {
            QualityAction::Hold => None,
            QualityAction::StepDown(r) | QualityAction::StepUp(r) => Some(r),
        }
    }
    pub fn is_automatic(&self) -> bool {
        !matches!(self.action, QualityAction::Hold)
    }
}

/* ------------------------------------------------------------------ */
/* Controller                                                          */
/* ------------------------------------------------------------------ */

/// The ladder controller. Only touched from the stats thread, so it needs no
/// lock; the evidence it consumes is written by other threads and is atomic.
#[derive(Debug)]
pub struct AdaptiveQuality {
    enabled: bool,
    current: QualityRung,
    /// `-1` means "no streak running". Not `0`, because tests drive from t=0.
    bad_since_ms: i64,
    clean_since_ms: i64,
    /// The rung a change was asked for, until the phone confirms it.
    ///
    /// A request is not a fact until the phone reports the new rung, and the
    /// statistics that arrive in between still describe the **old** stream.
    /// Acting on them asked for a second rung before the first was confirmed:
    /// the pending target was overwritten, the announcement for the rung the
    /// phone actually reached was dropped, and the ladder walked two steps for
    /// one period of trouble.
    pending: Option<QualityRung>,
    pending_since_ms: i64,
}

impl Default for AdaptiveQuality {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptiveQuality {
    const PENDING_TIMEOUT_MS: i64 = 10_000;

    pub fn new() -> Self {
        Self {
            enabled: true,
            current: QualityRung::default(),
            bad_since_ms: -1,
            clean_since_ms: -1,
            pending: None,
            pending_since_ms: -1,
        }
    }

    /// The rung a change was asked for and not yet confirmed, if any.
    pub fn pending(&self) -> Option<QualityRung> {
        self.pending
    }

    /// Records the phone's confirmation, clearing the pending target.
    ///
    /// Called when the phone's own `state` reports the rung that was requested.
    pub fn confirm(&mut self, rung: QualityRung) {
        if self.pending == Some(rung) {
            self.pending = None;
            self.pending_since_ms = -1;
        }
    }

    pub fn current(&self) -> QualityRung {
        self.current
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// `"auto"` enables the ladder; `"manual"` pins the user's choice.
    ///
    /// Streaks keep tracking while disabled, so switching back to auto does not
    /// start from a stale clean run.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn reset_streaks(&mut self) {
        self.bad_since_ms = -1;
        self.clean_since_ms = -1;
    }

    /// Clears any unconfirmed pending target and resets bad/clean dwell streaks.
    ///
    /// Should be called whenever the user manually changes resolution, FPS, or camera
    /// so stale dwell timers or unconfirmed adaptive targets do not fight the user.
    pub fn reset_pending_and_streaks(&mut self) {
        self.pending = None;
        self.pending_since_ms = -1;
        self.reset_streaks();
    }

    /// One controller tick. `now_ms` must be monotonic, never wall clock.
    pub fn observe(&mut self, sample: &QualitySample, now_ms: i64) -> QualityDecision {
        self.current = sample.current;

        let thermal_critical = sample.thermal.is_critical();

        let dropped = sample.dropped_percent > BAD_DROP_PERCENT;
        // A round trip of 0 is "not measured", which is no evidence either way.
        // Reading it as a perfect link made an unmeasured stream look clean.
        let slow = sample.rtt_us > SLOW_RTT_US;
        let thermal = sample.thermal.is_stressed();

        let struggling = dropped || slow || thermal || sample.decode_struggling;
        if !struggling {
            self.bad_since_ms = -1;
        } else if self.bad_since_ms < 0 {
            self.bad_since_ms = now_ms;
        }

        let clean = sample.dropped_percent < CLEAN_DROP_PERCENT
            && (sample.rtt_us > 0 && sample.rtt_us < CLEAN_RTT_US)
            && !thermal
            && !sample.decode_struggling;
        if !clean {
            self.clean_since_ms = -1;
        } else if self.clean_since_ms < 0 {
            self.clean_since_ms = now_ms;
        }

        if !self.enabled {
            return QualityDecision::hold();
        }

        // One change at a time: waiting costs at most one dwell and keeps the
        // request and the announcement paired.
        if self.pending.is_some() {
            if self.pending_since_ms >= 0
                && now_ms.saturating_sub(self.pending_since_ms) >= Self::PENDING_TIMEOUT_MS
            {
                self.pending = None;
                self.pending_since_ms = -1;
            } else {
                return QualityDecision::hold();
            }
        }

        let can_step_down = sample.current.step_down().is_some();
        let can_step_up = sample.current.step_up().is_some() && sample.current < sample.max_rung;

        // Critical thermal skips the dwell: the platform is about to clamp the
        // encoder anyway, so a controlled step keeps the stream alive instead of
        // letting it stall.
        if thermal_critical {
            if let Some(target) = sample.current.step_down() {
                self.reset_streaks();
                self.pending = Some(target);
                self.pending_since_ms = now_ms;
                return QualityDecision {
                    action: QualityAction::StepDown(target),
                    reason:
                        "Your phone is running hot. Lowering quality to keep the stream stable.",
                };
            }
        }

        if can_step_down
            && self.bad_since_ms >= 0
            && now_ms - self.bad_since_ms >= STEP_DOWN_DWELL_MS
        {
            if let Some(target) = sample.current.step_down() {
                let reason = if dropped || sample.decode_struggling {
                    "Frames are being dropped. Lowering quality to keep the stream smooth."
                } else {
                    "The link is struggling. Lowering quality to keep the stream smooth."
                };
                self.reset_streaks();
                self.pending = Some(target);
                self.pending_since_ms = now_ms;
                return QualityDecision {
                    action: QualityAction::StepDown(target),
                    reason,
                };
            }
        }

        if can_step_up
            && self.clean_since_ms >= 0
            && now_ms - self.clean_since_ms >= STEP_UP_DWELL_MS
        {
            if let Some(target) = sample.current.step_up() {
                self.reset_streaks();
                self.pending = Some(target);
                self.pending_since_ms = now_ms;
                return QualityDecision {
                    action: QualityAction::StepUp(target),
                    reason: "The stream has been stable. Raising quality.",
                };
            }
        }

        QualityDecision::hold()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(current: QualityRung) -> QualitySample {
        QualitySample {
            current,
            max_rung: QualityRung::P1080_60,
            dropped_percent: 0.0,
            rtt_us: 20_000,
            thermal: ThermalState::None,
            decode_struggling: false,
        }
    }

    #[test]
    fn rung_table_matches_the_spec() {
        assert_eq!(QualityRung::P480_30.resolution(), "640x480");
        assert_eq!(QualityRung::P480_30.fps(), 30);
        assert_eq!(QualityRung::P480_30.bitrate(), 1_500_000);
        assert_eq!(QualityRung::P480_60.resolution(), "640x480");
        assert_eq!(QualityRung::P480_60.fps(), 60);
        assert_eq!(QualityRung::P480_60.bitrate(), 2_500_000);
        assert_eq!(QualityRung::P720_30.resolution(), "1280x720");
        assert_eq!(QualityRung::P720_30.fps(), 30);
        assert_eq!(QualityRung::P720_30.bitrate(), 4_000_000);
        assert_eq!(QualityRung::P720_60.resolution(), "1280x720");
        assert_eq!(QualityRung::P720_60.fps(), 60);
        assert_eq!(QualityRung::P720_60.bitrate(), 6_000_000);
        assert_eq!(QualityRung::P1080_30.resolution(), "1920x1080");
        assert_eq!(QualityRung::P1080_30.fps(), 30);
        assert_eq!(QualityRung::P1080_30.bitrate(), 8_000_000);
        assert_eq!(QualityRung::P1080_60.fps(), 60);
        assert_eq!(QualityRung::P1080_60.bitrate(), 12_000_000);
        assert_eq!(QualityRung::P1440_30.resolution(), "2560x1440");
        assert_eq!(QualityRung::P1440_30.fps(), 30);
        assert_eq!(QualityRung::P1440_60.resolution(), "2560x1440");
        assert_eq!(QualityRung::P1440_60.fps(), 60);
        assert_eq!(QualityRung::P1440_60.bitrate(), 16_000_000);
        assert_eq!(QualityRung::P2160_30.resolution(), "3840x2160");
        assert_eq!(QualityRung::P2160_30.fps(), 30);
        assert_eq!(QualityRung::P2160_30.bitrate(), 20_000_000);
        assert_eq!(QualityRung::P1080_30.label(), "1080p30");
        assert_eq!(QualityRung::P1080_60.label(), "1080p60");
        assert_eq!(QualityRung::P720_60.label(), "720p60");
        assert_eq!(QualityRung::P2160_30.label(), "4K30");
    }

    #[test]
    fn ladder_order_is_worst_first() {
        for pair in QualityRung::ALL.windows(2) {
            assert!(pair[0] < pair[1], "{:?} must be < {:?}", pair[0], pair[1]);
        }
    }

    #[test]
    fn step_down_and_up_are_symmetric_and_bounded() {
        assert_eq!(QualityRung::P480_30.step_down(), None);
        assert_eq!(QualityRung::P2160_30.step_up(), None);
        for rung in QualityRung::ALL {
            if let Some(down) = rung.step_down() {
                assert_eq!(down.step_up(), Some(rung));
            }
            if let Some(up) = rung.step_up() {
                assert_eq!(up.step_down(), Some(rung));
            }
        }
    }

    #[test]
    fn for_stream_maps_all_resolutions_and_60fps_rungs() {
        assert_eq!(
            QualityRung::for_stream("640x480", 30),
            Some(QualityRung::P480_30)
        );
        assert_eq!(
            QualityRung::for_stream("640x480", 60),
            Some(QualityRung::P480_60)
        );
        assert_eq!(
            QualityRung::for_stream("1280x720", 30),
            Some(QualityRung::P720_30)
        );
        assert_eq!(
            QualityRung::for_stream("1280x720", 60),
            Some(QualityRung::P720_60)
        );
        assert_eq!(
            QualityRung::for_stream("720x1280", 60),
            Some(QualityRung::P720_60)
        );
        assert_eq!(
            QualityRung::for_stream("1920x1080", 30),
            Some(QualityRung::P1080_30)
        );
        assert_eq!(
            QualityRung::for_stream("1920x1080", 60),
            Some(QualityRung::P1080_60)
        );
        assert_eq!(
            QualityRung::for_stream("2560x1440", 30),
            Some(QualityRung::P1440_30)
        );
        assert_eq!(
            QualityRung::for_stream("2560x1440", 60),
            Some(QualityRung::P1440_60)
        );
        assert_eq!(
            QualityRung::for_stream("3840x2160", 30),
            Some(QualityRung::P2160_30)
        );
        // Unsupported resolution or FPS is not a rung.
        assert_eq!(QualityRung::for_stream("800x600", 30), None);
        assert_eq!(QualityRung::for_stream("1280x720", 24), None);
        assert_eq!(QualityRung::for_stream("3840x2160", 60), None);
    }

    #[test]
    fn ceiling_for_never_silently_downgrades_720p60() {
        assert_eq!(
            QualityRung::ceiling_for("1280x720", 60),
            QualityRung::P720_60
        );
        assert_eq!(
            QualityRung::ceiling_for("1280x720", 0),
            QualityRung::P720_60
        );
        assert_eq!(
            QualityRung::ceiling_for("1280x720", 30),
            QualityRung::P720_30
        );
        assert_eq!(
            QualityRung::ceiling_for("640x480", 60),
            QualityRung::P480_60
        );
        assert_eq!(
            QualityRung::ceiling_for("1920x1080", 60),
            QualityRung::P1080_60
        );
        assert_eq!(
            QualityRung::ceiling_for("1920x1080", 30),
            QualityRung::P1080_30
        );
        assert_eq!(
            QualityRung::ceiling_for("2560x1440", 60),
            QualityRung::P1440_60
        );
        assert_eq!(
            QualityRung::ceiling_for("3840x2160", 30),
            QualityRung::P2160_30
        );
        assert_eq!(
            QualityRung::ceiling_for("3840x2160", 60),
            QualityRung::P2160_30
        );
        assert_eq!(QualityRung::ceiling_for("auto", 60), QualityRung::P1080_60);
        assert_eq!(QualityRung::ceiling_for("auto", 30), QualityRung::P1080_30);
    }

    #[test]
    fn highest_supported_picks_the_top_matching_rung() {
        let resolutions = vec!["1920x1080".to_string(), "1280x720".to_string()];
        assert_eq!(
            QualityRung::highest_supported(&resolutions, &[30]),
            Some(QualityRung::P1080_30)
        );
        assert_eq!(
            QualityRung::highest_supported(&resolutions, &[30, 60]),
            Some(QualityRung::P1080_60)
        );
        assert_eq!(
            QualityRung::highest_supported(&["640x480".to_string()], &[30]),
            Some(QualityRung::P480_30)
        );
        assert_eq!(QualityRung::highest_supported(&[], &[30]), None);

        // Per-resolution FPS map prevents 4K@60 hallucination while honoring 4K@30 and 1080p@60.
        let mut per_res = BTreeMap::new();
        per_res.insert("3840x2160".to_string(), 30);
        per_res.insert("1920x1080".to_string(), 60);
        per_res.insert("1280x720".to_string(), 60);
        let res_4k = vec![
            "3840x2160".to_string(),
            "1920x1080".to_string(),
            "1280x720".to_string(),
        ];
        assert_eq!(
            QualityRung::highest_supported_for_camera(&res_4k, &[30, 60], &per_res),
            Some(QualityRung::P2160_30)
        );
    }

    #[test]
    fn a_clean_stream_holds() {
        let mut q = AdaptiveQuality::new();
        let d = q.observe(&sample(QualityRung::P1080_30), 0);
        assert_eq!(d.action, QualityAction::Hold);
    }

    #[test]
    fn stepping_down_requires_the_full_dwell() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_30);
        s.dropped_percent = 10.0;

        // The streak starts on the first bad sample but nothing moves yet.
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        // One millisecond before the dwell elapses: still holding.
        assert_eq!(
            q.observe(&s, STEP_DOWN_DWELL_MS - 1).action,
            QualityAction::Hold
        );
        // At the dwell: one step down, never two.
        assert_eq!(
            q.observe(&s, STEP_DOWN_DWELL_MS).action,
            QualityAction::StepDown(QualityRung::P720_60)
        );
    }

    #[test]
    fn one_change_at_a_time() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_60);
        s.dropped_percent = 50.0;

        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        let d = q.observe(&s, STEP_DOWN_DWELL_MS);
        assert_eq!(d.action, QualityAction::StepDown(QualityRung::P1080_30));

        // The request is not a fact yet: further ticks hold until the phone
        // reports the new rung, so one period of trouble cannot walk two rungs.
        assert_eq!(q.pending(), Some(QualityRung::P1080_30));
        assert_eq!(
            q.observe(&s, STEP_DOWN_DWELL_MS + 1).action,
            QualityAction::Hold
        );
        assert_eq!(
            q.observe(&s, STEP_DOWN_DWELL_MS * 2).action,
            QualityAction::Hold
        );

        // Once confirmed, the ladder may act again.
        q.confirm(QualityRung::P1080_30);
        assert_eq!(q.pending(), None);
    }

    #[test]
    fn reset_pending_and_streaks_clears_inflight_state() {
        let mut q = AdaptiveQuality::new();
        let mut bad = sample(QualityRung::P1080_60);
        bad.dropped_percent = 40.0;

        q.observe(&bad, 0);
        let d = q.observe(&bad, STEP_DOWN_DWELL_MS);
        assert_eq!(d.action, QualityAction::StepDown(QualityRung::P1080_30));
        assert_eq!(q.pending(), Some(QualityRung::P1080_30));

        // User manually changes resolution/FPS -> clears pending and streaks immediately.
        q.reset_pending_and_streaks();
        assert_eq!(q.pending(), None);

        // A clean stream starts its 30s dwell fresh from this point.
        let clean = sample(QualityRung::P720_60);
        assert_eq!(q.observe(&clean, 20_000).action, QualityAction::Hold);
        assert_eq!(
            q.observe(&clean, 20_000 + STEP_UP_DWELL_MS - 1).action,
            QualityAction::Hold
        );
        assert_eq!(
            q.observe(&clean, 20_000 + STEP_UP_DWELL_MS).action,
            QualityAction::StepUp(QualityRung::P1080_30)
        );
    }

    #[test]
    fn critical_thermal_skips_the_dwell() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_30);
        s.thermal = ThermalState::Critical;
        // No dwell has elapsed at all, yet it steps immediately.
        assert_eq!(
            q.observe(&s, 0).action,
            QualityAction::StepDown(QualityRung::P720_60)
        );
    }

    #[test]
    fn severe_thermal_needs_the_dwell_but_still_counts_as_evidence() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_30);
        s.thermal = ThermalState::Severe;
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        assert_eq!(
            q.observe(&s, STEP_DOWN_DWELL_MS).action,
            QualityAction::StepDown(QualityRung::P720_60)
        );
    }

    #[test]
    fn stepping_up_requires_thirty_clean_seconds() {
        let mut q = AdaptiveQuality::new();
        let s = sample(QualityRung::P720_30);
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        assert_eq!(
            q.observe(&s, STEP_UP_DWELL_MS - 1).action,
            QualityAction::Hold
        );
        assert_eq!(
            q.observe(&s, STEP_UP_DWELL_MS).action,
            QualityAction::StepUp(QualityRung::P720_60)
        );
    }

    #[test]
    fn stepping_up_above_1080p60_works_when_ceiling_allows() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_60);
        s.max_rung = QualityRung::P2160_30;
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        assert_eq!(
            q.observe(&s, STEP_UP_DWELL_MS).action,
            QualityAction::StepUp(QualityRung::P1440_30)
        );
    }

    #[test]
    fn unmeasured_rtt_is_not_a_perfect_link() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_30);
        // A 0 us round trip means "never measured". It must not count as clean,
        // or a stream nobody has measured would climb the ladder.
        s.rtt_us = 0;
        s.dropped_percent = 0.0;
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        // It also must not count as struggling, so it holds rather than drops.
        assert_eq!(q.observe(&s, STEP_UP_DWELL_MS).action, QualityAction::Hold);
    }

    #[test]
    fn a_slow_link_steps_down() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_30);
        s.rtt_us = SLOW_RTT_US + 1;
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        assert_eq!(
            q.observe(&s, STEP_DOWN_DWELL_MS).action,
            QualityAction::StepDown(QualityRung::P720_60)
        );
    }

    #[test]
    fn an_rtt_at_the_clean_threshold_is_not_clean() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P720_30);
        s.rtt_us = CLEAN_RTT_US; // strictly less than is required
        q.observe(&s, 0);
        assert_eq!(q.observe(&s, STEP_UP_DWELL_MS).action, QualityAction::Hold);
    }

    #[test]
    fn decode_struggling_steps_down_with_the_drop_reason() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P1080_30);
        s.decode_struggling = true;
        q.observe(&s, 0);
        let d = q.observe(&s, STEP_DOWN_DWELL_MS);
        assert_eq!(d.action, QualityAction::StepDown(QualityRung::P720_60));
        assert!(d.reason.contains("dropped"), "reason was {:?}", d.reason);
    }

    #[test]
    fn manual_mode_never_moves_the_ladder() {
        let mut q = AdaptiveQuality::new();
        q.set_enabled(false);
        let mut s = sample(QualityRung::P1080_30);
        s.dropped_percent = 90.0;
        s.thermal = ThermalState::Critical;
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        assert_eq!(q.observe(&s, 100_000).action, QualityAction::Hold);
    }

    #[test]
    fn the_ceiling_caps_the_climb_but_never_the_drop() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P720_30);
        s.max_rung = QualityRung::P720_60;

        // Clean stream climbs to ceiling (720p60) and stops there.
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        assert_eq!(
            q.observe(&s, STEP_UP_DWELL_MS).action,
            QualityAction::StepUp(QualityRung::P720_60)
        );

        q.confirm(QualityRung::P720_60);

        // At the ceiling (720p60), a clean stream holds instead of climbing to 1080p30.
        let mut at_ceil = sample(QualityRung::P720_60);
        at_ceil.max_rung = QualityRung::P720_60;
        assert_eq!(
            q.observe(&at_ceil, STEP_UP_DWELL_MS).action,
            QualityAction::Hold
        );
        assert_eq!(
            q.observe(&at_ceil, STEP_UP_DWELL_MS * 3).action,
            QualityAction::Hold
        );

        // A bad stream still steps down from the ceiling.
        let mut bad = sample(QualityRung::P720_60);
        bad.max_rung = QualityRung::P720_60;
        bad.dropped_percent = 20.0;
        q.observe(&bad, 0);
        assert_eq!(
            q.observe(&bad, STEP_DOWN_DWELL_MS).action,
            QualityAction::StepDown(QualityRung::P720_30)
        );
    }

    #[test]
    fn the_bottom_rung_cannot_step_down() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P480_30);
        s.dropped_percent = 99.0;
        s.thermal = ThermalState::Critical;
        assert_eq!(q.observe(&s, 0).action, QualityAction::Hold);
        assert_eq!(q.observe(&s, 999_999).action, QualityAction::Hold);
    }

    #[test]
    fn a_recovering_stream_does_not_climb_from_a_stale_clean_run() {
        let mut q = AdaptiveQuality::new();
        let mut s = sample(QualityRung::P720_30);
        // Clean for long enough to be eligible...
        q.observe(&s, 0);
        // ...then one bad sample resets the clean streak.
        s.dropped_percent = 10.0;
        q.observe(&s, STEP_UP_DWELL_MS - 1);
        // Now clean again: the 30 s must restart from here.
        s.dropped_percent = 0.0;
        q.observe(&s, STEP_UP_DWELL_MS);
        assert_eq!(
            q.observe(&s, STEP_UP_DWELL_MS + STEP_UP_DWELL_MS - 1)
                .action,
            QualityAction::Hold
        );
        assert_eq!(
            q.observe(&s, STEP_UP_DWELL_MS * 2).action,
            QualityAction::StepUp(QualityRung::P720_60)
        );
    }
}
