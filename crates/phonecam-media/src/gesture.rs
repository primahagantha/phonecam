//! Real-time OBSBOT-style Hand Gesture Recognition in pure Rust.
//!
//! Recognizes:
//! - Open Palm gesture (✋): Toggles tracking lock/pause.
//! - Peace / V-Sign gesture (✌): Toggles zoom level (1.0x <-> 2.0x).
//! - Single Index Pointing Up (☝): Sets zoom to 1.5x medium zoom.
//! - Shaka / Hang Loose (🤙): Resets framing to center (0.50, 0.50) and zoom to 1.0x.
//! - Pinch / OK Sign (🤏): Sets zoom to 2.2x close-up macro focal target.
//! - Thumbs Up gesture (👍): Toggles zoom (1.0x <-> 2.0x) in `AllSix`; rejected in `CoreThree`.
//!
//! Architecture:
//! - Head & neck exclusion below `face` (plus upper-center portrait guard when `face == None`).
//! - Fast integer 3-4 Chamfer distance transform to locate palm center `(palm_cx, palm_cy)` and
//!   inscribed radius `R_palm`, severing wrist/forearm pixels below `palm_cy + 1.45 * R_palm`.
//! - Rotation- and scale-invariant geometric features: PCA principal-axis alignment, 36-bin radial
//!   contour profile `r(phi)`, Andrew's monotone chain convex-hull solidity, palm-to-bbox ratio,
//!   lateral thumb asymmetry, rotated aspect ratio, and flood-fill interior hole compactness.
//! - Calibrated L2-regularized multinomial logistic classifier with probability + margin rejection
//!   gate (`None` on ambiguous poses and non-hand clutter).
//! - Guarantees zero heap allocations on the 60 FPS hot path.

use crate::face_detect::{is_skin_ycbcr, FaceRect, MAX_GRID_CELLS, MAX_GRID_H, MAX_GRID_W};
use serde::{Deserialize, Serialize};
use std::f32::consts::{FRAC_PI_2, PI};

/// Gesture classification repertoire mode.
///
/// - [`GestureMode::CoreThree`] restricts classification to the 3 most reliable,
///   unambiguous gestures (Open Palm = Lock/Unlock, Peace V = 2.0x Zoom Toggle,
///   Shaka = Framing & Zoom Reset) with stricter confidence gating to
///   minimize false triggers during normal calls. IndexPoint, PinchOk and
///   ThumbsUp are rejected (`None`) in this mode — there is no silent remap.
/// - [`GestureMode::AllSix`] enables the full 6-gesture OBSBOT-style repertoire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GestureMode {
    /// Full 6-gesture repertoire (OpenPalm, PeaceV, IndexPoint, ShakaCall, PinchOk, ThumbsUp).
    #[default]
    AllSix,
    /// High-reliability 3-gesture mode (OpenPalm, PeaceV, ShakaCall).
    CoreThree,
}

/// Supported hand gesture classifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HandGesture {
    #[default]
    None,
    /// Open Palm gesture (✋) - toggles target tracking lock / unlock.
    OpenPalm,
    /// Peace / V-Sign gesture (✌) - toggles zoom level (1.0x <-> 2.0x).
    PeaceV,
    /// Single index finger pointing up (☝) - sets zoom to 1.5x.
    IndexPoint,
    /// Shaka / Hang Loose gesture (🤙) - resets framing to center (0.50, 0.50) and zoom to 1.0x.
    ShakaCall,
    /// Pinch / OK sign (🤏) - sets zoom to 2.2x macro close-up.
    PinchOk,
    /// Thumbs Up gesture (👍) - toggles zoom (1.0x <-> 2.0x) in `AllSix`; rejected in `CoreThree`.
    ThumbsUp,
}

impl HandGesture {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::None => "None",
            Self::OpenPalm => "Open Palm (✋)",
            Self::PeaceV => "Peace / V-Sign (✌)",
            Self::IndexPoint => "Pointing Up (☝)",
            Self::ShakaCall => "Shaka / Call (🤙)",
            Self::PinchOk => "Pinch / OK (🤏)",
            Self::ThumbsUp => "Thumbs Up (👍)",
        }
    }
}

/// Gesture recognition event output.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GestureEvent {
    pub gesture: HandGesture,
    pub confidence: f32,
    pub center_x: f32,
    pub center_y: f32,
    /// True on the exact frame the gesture is confirmed (rising edge trigger),
    /// suitable for triggering toggle actions without rapid repetition.
    pub triggered: bool,
    /// Monotonic event identifier emitted once per confirmed hold (`0` when `triggered == false`).
    #[serde(default)]
    pub event_id: u64,
    /// True when a candidate hand had a small top-1 vs top-2 margin and abstained.
    #[serde(default)]
    pub ambiguous: bool,
}

impl Default for GestureEvent {
    fn default() -> Self {
        Self {
            gesture: HandGesture::None,
            confidence: 0.0,
            center_x: 0.5,
            center_y: 0.5,
            triggered: false,
            event_id: 0,
            ambiguous: false,
        }
    }
}

/// Internal candidate hand region prior to classification.
#[derive(Debug, Clone, Copy, Default)]
struct HandCandidate {
    min_gx: usize,
    max_gx: usize,
    min_gy: usize,
    max_gy: usize,
    pixel_count: usize,
}

/// Default hold duration in milliseconds before a gesture triggers (frame-rate independent).
pub const DEFAULT_DEBOUNCE_MS: u32 = 500;
/// Default refractory cooldown in milliseconds after a trigger.
pub const DEFAULT_COOLDOWN_MS: u32 = 1500;
/// Maximum single-frame gap allowed to contribute to hold accumulation (blocks post-stall triggers).
const MAX_OBSERVATION_GAP_MS: u32 = 300;
/// Brief dropout grace window before resetting an active hold progress bar.
const DROP_GRACE_MS: u32 = 100;
/// Neutral release time required after confirmation before the same pose can trigger again.
const RELEASE_HOLD_MS: u32 = 180;
/// Consecutive frames required for a non-matching candidate to replace the current candidate hold.
const CHALLENGER_SWITCH_FRAMES: u8 = 2;
/// Nominal step duration used by legacy [`GestureDetector::detect`] without explicit `dt_ms`.
const DEFAULT_DETECT_DT_MS: u32 = 84;
/// Fixed upper bound on hand candidates (zero heap growth on noisy frames).
const MAX_HAND_CANDIDATES: usize = 32;
/// Number of angular bins in the 360° radial contour profile around `(palm_cx, palm_cy)`.
const NUM_RADIAL_BINS: usize = 36;
/// Maximum number of personal gesture calibration prototypes retained across gestures.
pub const MAX_GESTURE_PROTOTYPES: usize = 96;
/// Dimension of the rotation- and scale-invariant hand feature vector.
pub const GESTURE_FEATURE_DIM: usize = 22;
/// Minimum cosine similarity required to accept a personal prototype match.
const MIN_PROTOTYPE_COSINE: f32 = 0.88;
/// Minimum top-1 vs top-2 class cosine margin when >=2 calibrated classes exist.
const MIN_PROTOTYPE_MARGIN: f32 = 0.05;

/// Single L2-normalized standardized hand prototype recorded during personal calibration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GesturePrototypeEntry {
    pub gesture: HandGesture,
    pub feature_l2: [f32; N_FEATURES],
}

/// Bounded bank of user-recorded personal gesture prototypes (empty/off by default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GesturePrototypeBank {
    #[serde(default = "default_prototype_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<GesturePrototypeEntry>,
}

fn default_prototype_version() -> u32 {
    1
}

impl Default for GesturePrototypeBank {
    fn default() -> Self {
        Self {
            version: default_prototype_version(),
            entries: Vec::new(),
        }
    }
}

/// Standardizes raw 22-D hand features and returns an L2-normalized unit vector.
pub fn standardize_and_l2_normalize(feats: &[f32; N_FEATURES]) -> Option<[f32; N_FEATURES]> {
    let mut norm_vec = [0.0f32; N_FEATURES];
    let mut norm_sq = 0.0f32;
    for j in 0..N_FEATURES {
        let z = (feats[j] - FEAT_MEAN[j]) / FEAT_STD[j].max(1e-4);
        if !z.is_finite() {
            return None;
        }
        norm_vec[j] = z;
        norm_sq += z * z;
    }
    let norm = norm_sq.sqrt();
    if norm < 1e-4 || !norm.is_finite() {
        return None;
    }
    let inv = 1.0 / norm;
    for v in &mut norm_vec {
        *v *= inv;
    }
    Some(norm_vec)
}

impl GesturePrototypeBank {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn total_count(&self) -> usize {
        self.entries.len()
    }

    pub fn count_for(&self, gesture: HandGesture) -> usize {
        self.entries.iter().filter(|e| e.gesture == gesture).count()
    }

    /// Returns calibrated prototype counts for the 3 CoreThree poses `[OpenPalm, PeaceV, ShakaCall]`.
    pub fn core_three_counts(&self) -> [u16; 3] {
        [
            self.count_for(HandGesture::OpenPalm).min(u16::MAX as usize) as u16,
            self.count_for(HandGesture::PeaceV).min(u16::MAX as usize) as u16,
            self.count_for(HandGesture::ShakaCall)
                .min(u16::MAX as usize) as u16,
        ]
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn clear_gesture(&mut self, gesture: HandGesture) {
        self.entries.retain(|e| e.gesture != gesture);
    }

    /// Records a normalized prototype sample for `gesture`, evicting oldest sample when full.
    pub fn add_sample(&mut self, gesture: HandGesture, raw_feats: &[f32; N_FEATURES]) -> bool {
        if gesture == HandGesture::None {
            return false;
        }
        let Some(feature_l2) = standardize_and_l2_normalize(raw_feats) else {
            return false;
        };
        if self.entries.len() >= MAX_GESTURE_PROTOTYPES {
            if let Some(pos) = self.entries.iter().position(|e| e.gesture == gesture) {
                self.entries.remove(pos);
            } else {
                self.entries.remove(0);
            }
        }
        self.entries.push(GesturePrototypeEntry {
            gesture,
            feature_l2,
        });
        true
    }

    /// Zero-allocation cosine matching over calibrated prototypes permitted by `mode`.
    pub fn classify(
        &self,
        raw_feats: &[f32; N_FEATURES],
        mode: GestureMode,
    ) -> Option<(HandGesture, f32)> {
        if self.entries.is_empty() {
            return None;
        }
        let sample = standardize_and_l2_normalize(raw_feats)?;
        let mut class_best = [-1.0f32; N_CLASSES];
        let mut class_seen = [false; N_CLASSES];

        for entry in &self.entries {
            if entry.gesture == HandGesture::None {
                continue;
            }
            if mode == GestureMode::CoreThree
                && matches!(
                    entry.gesture,
                    HandGesture::IndexPoint | HandGesture::PinchOk | HandGesture::ThumbsUp
                )
            {
                continue;
            }
            let Some(class_idx) = CLASS_LABELS.iter().position(|&g| g == entry.gesture) else {
                continue;
            };
            let mut dot = 0.0f32;
            for j in 0..N_FEATURES {
                dot += sample[j] * entry.feature_l2[j];
            }
            class_seen[class_idx] = true;
            if dot > class_best[class_idx] {
                class_best[class_idx] = dot;
            }
        }

        let mut top1_idx = 0usize;
        let mut top1_sim = -1.0f32;
        let mut top2_sim = -1.0f32;
        let mut calibrated_classes = 0usize;
        for c in 1..N_CLASSES {
            if !class_seen[c] {
                continue;
            }
            calibrated_classes += 1;
            let s = class_best[c];
            if s > top1_sim {
                top2_sim = top1_sim;
                top1_sim = s;
                top1_idx = c;
            } else if s > top2_sim {
                top2_sim = s;
            }
        }

        if top1_idx == 0 || top1_sim < MIN_PROTOTYPE_COSINE {
            return None;
        }
        if calibrated_classes >= 2 && (top1_sim - top2_sim) < MIN_PROTOTYPE_MARGIN {
            return None;
        }
        Some((CLASS_LABELS[top1_idx], top1_sim.clamp(0.0, 1.0)))
    }
}

/// Dimension of the rotation- and scale-invariant hand feature vector.
const N_FEATURES: usize = GESTURE_FEATURE_DIM;
/// Number of classifier classes: 6 gestures + `None` (hard-negative / clutter).
const N_CLASSES: usize = 7;

const CLASS_LABELS: [HandGesture; N_CLASSES] = [
    HandGesture::None,
    HandGesture::OpenPalm,
    HandGesture::PeaceV,
    HandGesture::IndexPoint,
    HandGesture::ShakaCall,
    HandGesture::PinchOk,
    HandGesture::ThumbsUp,
];

/// Feature standardization means (re-calibrated on stratified split with continuous features).
const FEAT_MEAN: [f32; N_FEATURES] = [
    1.3592778,
    0.5358567,
    0.80618405,
    0.32348132,
    0.386842,
    0.83039516,
    0.22953218,
    0.2914042,
    0.23177256,
    0.4102169,
    1.0061569,
    -0.174758,
    1.2419407,
    0.43205613,
    0.09998156,
    0.017122282,
    0.07894737,
    0.27631575,
    0.15619859,
    0.09380141,
    0.23684207,
    0.15789473,
];
/// Feature standardization scales (re-calibrated on stratified split with continuous features).
const FEAT_STD: [f32; N_FEATURES] = [
    0.46303883, 0.10602102, 0.09794718, 0.10678891, 0.26224843, 0.20365687, 0.26172045, 0.31225023,
    0.2880613, 0.20465656, 0.91954005, 1.2001489, 0.638802, 0.18675366, 0.23295972, 0.05,
    0.26965657, 0.44717494, 0.36080092, 0.2887551, 0.42514488, 0.36464226,
];
/// Calibrated L2-regularized multinomial logistic weights `[N_CLASSES][N_FEATURES]` (lambda = 0.025).
const CLF_WEIGHTS: [[f32; N_FEATURES]; N_CLASSES] = [
    [
        -0.20713542,
        0.34332228,
        0.25967646,
        0.3155044,
        -0.06411434,
        -0.29203945,
        -0.07363534,
        -0.08990786,
        -0.06840944,
        -0.06967972,
        -0.15804763,
        0.04784048,
        0.0068931184,
        -0.22798616,
        -0.13953292,
        -0.11372772,
        0.50878,
        -0.08115647,
        -0.06628964,
        -0.0062976535,
        -0.052307036,
        -0.14515825,
    ],
    [
        -0.06203142,
        0.042865247,
        -0.063768655,
        -0.16762951,
        0.46136063,
        -0.09067782,
        0.29037,
        -0.06194631,
        0.11387674,
        0.7466315,
        0.34968284,
        -0.25800747,
        0.015462742,
        -0.3010146,
        -0.06909396,
        -0.055225972,
        -0.03849097,
        -0.123798996,
        -0.18212943,
        -0.06451524,
        0.41463217,
        -0.07184559,
    ],
    [
        0.1758351,
        0.18993995,
        -0.17089906,
        0.01755239,
        -0.035821524,
        0.09266824,
        0.0073764045,
        0.42965713,
        -0.22954977,
        -0.04331869,
        0.25976557,
        0.12398587,
        0.004317576,
        0.068782605,
        -0.07672141,
        -0.061041012,
        -0.060297504,
        -0.28862554,
        0.8777489,
        -0.101215005,
        -0.26588762,
        -0.07980371,
    ],
    [
        0.54070467,
        -0.2488148,
        -0.26203445,
        -0.1520712,
        -0.089703396,
        0.4128589,
        -0.11476892,
        -0.21777524,
        -0.5754053,
        -0.29172456,
        0.2991038,
        -0.34887096,
        -0.38527843,
        0.50752234,
        -0.018452212,
        -0.01337751,
        -0.0029806567,
        0.24308921,
        -0.24637301,
        -0.010122945,
        -0.02134972,
        -0.019219385,
    ],
    [
        -0.28660336,
        -0.35080314,
        -0.30146298,
        -0.18053153,
        -0.0643766,
        0.07275197,
        0.23932146,
        0.21141857,
        -0.26156875,
        -0.29985452,
        -0.53542364,
        0.43792728,
        0.35975543,
        -0.11441588,
        -0.025029555,
        -0.019867567,
        -0.07268394,
        -0.03174272,
        -0.18230009,
        0.27223387,
        0.0715963,
        -0.025996437,
    ],
    [
        0.025666956,
        0.1389941,
        0.045561716,
        0.19889973,
        -0.15879127,
        -0.30844322,
        -0.12063861,
        -0.13616547,
        0.038228333,
        0.11089866,
        -0.11904758,
        0.020662274,
        -0.025377382,
        -0.0870873,
        0.5347327,
        0.4000053,
        -0.18905452,
        -0.15641867,
        -0.08577264,
        -0.022969486,
        -0.08247642,
        0.5308488,
    ],
    [
        -0.18643652,
        -0.11550351,
        0.49292699,
        -0.03172431,
        -0.048553705,
        0.11288144,
        -0.2280251,
        -0.13528094,
        0.98282856,
        -0.15295276,
        -0.09603345,
        -0.023537504,
        0.02422709,
        0.15419888,
        -0.2059027,
        -0.13676533,
        -0.14527239,
        0.43865314,
        -0.11488399,
        -0.06711347,
        -0.0642076,
        -0.18882589,
    ],
];
/// Calibrated L2-regularized multinomial logistic biases `[N_CLASSES]`.
const CLF_BIAS: [f32; N_CLASSES] = [
    -0.8069167,
    0.19423777,
    0.47997218,
    -0.36888936,
    -0.11927573,
    -0.058726285,
    0.6795986,
];

/// Minimum calibrated top-class probability required to emit a non-`None` gesture.
const SCORE_THRESHOLD_ALL_SIX: f32 = 0.42;
const SCORE_THRESHOLD_CORE_THREE: f32 = 0.48;
/// Minimum probability margin `P(top1) - P(top2)` required to reject ambiguous poses.
const MARGIN_THRESHOLD_ALL_SIX: f32 = 0.10;
const MARGIN_THRESHOLD_CORE_THREE: f32 = 0.14;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum GesturePhase {
    #[default]
    Idle,
    Candidate,
    WaitingForRelease,
}

/// Fast, zero-allocation Hand Gesture Detector.
#[derive(Debug, Clone)]
pub struct GestureDetector {
    skin_mask: Vec<u8>,
    filtered_mask: Vec<u8>,
    hole_mask: Vec<u8>,
    dist_map: Vec<u16>,
    visited: Vec<bool>,
    queue: Vec<usize>,
    candidates: Vec<HandCandidate>,
    radial_bins: [f32; NUM_RADIAL_BINS],
    radial_smooth: [f32; NUM_RADIAL_BINS],
    row_hull_pts: [(i32, i32); MAX_GRID_H * 2],
    hull_stack: [(i32, i32); MAX_GRID_H * 4],

    pub debounce_ms: u32,
    pub cooldown_ms: u32,
    pub mode: GestureMode,

    phase: GesturePhase,
    current_candidate: HandGesture,
    held_ms: u32,
    cooldown_remaining_ms: u32,
    dropout_grace_ms: u32,
    release_ms: u32,
    challenger: HandGesture,
    challenger_frames: u8,
    next_event_id: u64,
    prototypes: GesturePrototypeBank,
}

impl Default for GestureDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl GestureDetector {
    /// Creates a new `GestureDetector` with pre-allocated scratch buffers in [`GestureMode::AllSix`].
    ///
    /// The application’s active repertoire is [`GestureMode::CoreThree`] (via
    /// `VisionConfig::default()` in `ml_vision`); this library default is retained
    /// for `AllSix` callers and tests.
    pub fn new() -> Self {
        Self::with_mode(GestureMode::AllSix)
    }

    /// Creates a new `GestureDetector` configured with the requested [`GestureMode`]
    /// (`500 ms` hold debounce, `1500 ms` refractory cooldown).
    pub fn with_mode(mode: GestureMode) -> Self {
        Self {
            skin_mask: vec![0u8; MAX_GRID_CELLS],
            filtered_mask: vec![0u8; MAX_GRID_CELLS],
            hole_mask: vec![0u8; MAX_GRID_CELLS],
            dist_map: vec![0u16; MAX_GRID_CELLS],
            visited: vec![false; MAX_GRID_CELLS],
            queue: Vec::with_capacity(MAX_GRID_CELLS),
            candidates: Vec::with_capacity(MAX_HAND_CANDIDATES),
            radial_bins: [0.0; NUM_RADIAL_BINS],
            radial_smooth: [0.0; NUM_RADIAL_BINS],
            row_hull_pts: [(0, 0); MAX_GRID_H * 2],
            hull_stack: [(0, 0); MAX_GRID_H * 4],

            debounce_ms: DEFAULT_DEBOUNCE_MS,
            cooldown_ms: DEFAULT_COOLDOWN_MS,
            mode,

            phase: GesturePhase::Idle,
            current_candidate: HandGesture::None,
            held_ms: 0,
            cooldown_remaining_ms: 0,
            dropout_grace_ms: 0,
            release_ms: 0,
            challenger: HandGesture::None,
            challenger_frames: 0,
            next_event_id: 0,
            prototypes: GesturePrototypeBank::default(),
        }
    }

    /// Returns the active [`GestureMode`].
    pub fn mode(&self) -> GestureMode {
        self.mode
    }

    /// Updates the active [`GestureMode`] and clears any in-progress gesture hold.
    pub fn set_mode(&mut self, mode: GestureMode) {
        if self.mode != mode {
            self.mode = mode;
            self.reset();
        }
    }

    /// Returns normalized hold progress in `[0.0, 1.0]` toward confirming the current gesture.
    pub fn hold_progress(&self) -> f32 {
        if self.phase != GesturePhase::Candidate
            || self.current_candidate == HandGesture::None
            || self.cooldown_remaining_ms > 0
        {
            return 0.0;
        }
        (self.held_ms as f32 / self.debounce_ms.max(1) as f32).clamp(0.0, 1.0)
    }

    /// Returns the currently held candidate gesture being debounced (`None` if idle or awaiting release).
    pub fn active_candidate(&self) -> Option<HandGesture> {
        if self.phase != GesturePhase::Candidate
            || self.current_candidate == HandGesture::None
            || self.cooldown_remaining_ms > 0
        {
            None
        } else {
            Some(self.current_candidate)
        }
    }

    /// Resets gesture detection state and wall-clock debouncers.
    pub fn reset(&mut self) {
        self.phase = GesturePhase::Idle;
        self.current_candidate = HandGesture::None;
        self.held_ms = 0;
        self.cooldown_remaining_ms = 0;
        self.dropout_grace_ms = 0;
        self.release_ms = 0;
        self.challenger = HandGesture::None;
        self.challenger_frames = 0;
    }

    /// Replaces the active personal gesture prototype bank.
    pub fn set_prototype_bank(&mut self, bank: GesturePrototypeBank) {
        self.prototypes = bank;
    }

    /// Returns a reference to the current personal gesture prototype bank.
    pub fn prototype_bank(&self) -> &GesturePrototypeBank {
        &self.prototypes
    }

    /// Clears all personal gesture prototypes.
    pub fn clear_prototypes(&mut self) {
        self.prototypes.clear();
    }

    /// Clears personal prototypes for a specific gesture.
    pub fn clear_gesture_prototypes(&mut self, gesture: HandGesture) {
        self.prototypes.clear_gesture(gesture);
    }

    /// Captures the highest-confidence valid non-clutter hand candidate from `bgra` into `prototypes`.
    pub fn capture_prototype_from_frame(
        &mut self,
        gesture: HandGesture,
        bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
        chroma_prior: Option<(f32, f32)>,
    ) -> bool {
        if gesture == HandGesture::None {
            return false;
        }
        let Some(feats) = self.extract_best_features(bgra, width, height, face, chroma_prior)
        else {
            return false;
        };
        let probs = compute_linear_probs(&feats);
        // Never enroll obvious non-hand clutter / flat slabs as a personal pose.
        if probs[0] >= 0.65 {
            return false;
        }
        self.prototypes.add_sample(gesture, &feats)
    }

    /// Extracts raw 22-D hand features from the strongest valid non-head skin candidate without mutating timers.
    pub fn extract_best_features(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
        chroma_prior: Option<(f32, f32)>,
    ) -> Option<[f32; N_FEATURES]> {
        let (grid_w, grid_h) =
            self.collect_skin_candidates(bgra, width, height, face, chroma_prior)?;
        let mut best_feats = None;
        let mut best_score = f32::NEG_INFINITY;
        for cand_idx in 0..self.candidates.len() {
            let cand = self.candidates[cand_idx];
            let Some((feats, _, _, portrait_head_likely)) =
                self.extract_hand_features(cand, grid_w, grid_h, face.is_none())
            else {
                continue;
            };
            if portrait_head_likely {
                continue;
            }
            let probs = compute_linear_probs(&feats);
            let non_clutter = 1.0 - probs[0];
            if non_clutter > best_score {
                best_score = non_clutter;
                best_feats = Some(feats);
            }
        }
        best_feats
    }

    /// Detects hand gestures in a premultiplied BGRA frame using nominal step timing.
    ///
    /// Prefer [`Self::detect_with_dt`] on live video streams so debounce (`500 ms`) and
    /// cooldown (`1500 ms`) remain identical across 24/30/60 FPS.
    pub fn detect(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
    ) -> GestureEvent {
        self.detect_with_dt(bgra, width, height, face, DEFAULT_DETECT_DT_MS)
    }

    /// Detects hand gestures in a premultiplied BGRA frame, masking out the detected face & neck
    /// and advancing debounce/cooldown timers by `dt_ms` wall-clock milliseconds.
    ///
    /// Guarantees zero heap allocations when called repeatedly at 60 FPS.
    pub fn detect_with_dt(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
        dt_ms: u32,
    ) -> GestureEvent {
        self.detect_with_chroma_dt(bgra, width, height, face, None, dt_ms)
    }

    /// Detects hand gestures with an optional weak `(cb_mean, cr_mean)` skin chroma prior
    /// shared from [`crate::face_detect::FaceDetector`] so lighting shifts stay consistent.
    pub fn detect_with_chroma_dt(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
        chroma_prior: Option<(f32, f32)>,
        dt_ms: u32,
    ) -> GestureEvent {
        let dt_ms = dt_ms.min(1000);
        if width == 0 || height == 0 || bgra.len() < width * height * 4 {
            self.cooldown_remaining_ms = self.cooldown_remaining_ms.saturating_sub(dt_ms);
            return GestureEvent::default();
        }

        self.cooldown_remaining_ms = self.cooldown_remaining_ms.saturating_sub(dt_ms);

        let Some((grid_w, grid_h)) =
            self.collect_skin_candidates(bgra, width, height, face, chroma_prior)
        else {
            return GestureEvent::default();
        };

        // 4. Evaluate candidates and keep best gesture + ambiguity indicator.
        let mut best_gesture = HandGesture::None;
        let mut best_conf = 0.0f32;
        let mut best_cx = 0.5f32;
        let mut best_cy = 0.5f32;
        let mut any_ambiguous = false;

        for cand_idx in 0..self.candidates.len() {
            let cand = self.candidates[cand_idx];
            let Some((feats, cx_norm, cy_norm, portrait_head_likely)) =
                self.extract_hand_features(cand, grid_w, grid_h, face.is_none())
            else {
                continue;
            };

            if portrait_head_likely {
                continue;
            }

            let probs = compute_linear_probs(&feats);
            let (mut gesture, mut confidence, ambiguous) = classify_from_probs(&probs, self.mode);
            // Opt-in Personal Gesture Calibration: allowed only when global clutter score
            // (`probs[0]`) is below 0.50 so prototypes cannot bypass quality/clutter gates.
            if probs[0] < 0.50 {
                if let Some((proto_g, proto_sim)) = self.prototypes.classify(&feats, self.mode) {
                    let proto_conf = (0.62
                        + ((proto_sim - MIN_PROTOTYPE_COSINE) / (1.0 - MIN_PROTOTYPE_COSINE))
                            .clamp(0.0, 1.0)
                            * 0.34)
                        .clamp(0.0, 0.96);
                    if gesture == HandGesture::None || proto_conf > confidence {
                        gesture = proto_g;
                        confidence = proto_conf;
                    }
                }
            }
            if ambiguous && gesture == HandGesture::None {
                any_ambiguous = true;
            }
            if gesture != HandGesture::None && confidence > best_conf {
                best_conf = confidence;
                best_gesture = gesture;
                best_cx = cx_norm;
                best_cy = cy_norm;
            }
        }

        // 5. Wall-clock temporal stabilizer + Release-to-Rearm state machine (1 pose -> 1 action)
        let min_conf = match self.mode {
            GestureMode::CoreThree => SCORE_THRESHOLD_CORE_THREE,
            GestureMode::AllSix => SCORE_THRESHOLD_ALL_SIX,
        };
        let hold_dt_ms = if dt_ms > MAX_OBSERVATION_GAP_MS {
            0
        } else {
            dt_ms
        };
        let mut triggered = false;
        let mut event_id = 0u64;

        match self.phase {
            GesturePhase::WaitingForRelease => {
                self.held_ms = 0;
                self.dropout_grace_ms = 0;
                if best_gesture == HandGesture::None || best_conf < min_conf {
                    self.release_ms = self
                        .release_ms
                        .saturating_add(dt_ms.min(MAX_OBSERVATION_GAP_MS));
                    if self.release_ms >= RELEASE_HOLD_MS {
                        self.phase = GesturePhase::Idle;
                        self.current_candidate = HandGesture::None;
                        self.release_ms = 0;
                    }
                } else {
                    // User must return to a neutral/released state before re-arming.
                    self.release_ms = 0;
                }
            }
            GesturePhase::Idle | GesturePhase::Candidate => {
                if self.cooldown_remaining_ms > 0 {
                    self.held_ms = 0;
                    self.dropout_grace_ms = 0;
                    self.challenger_frames = 0;
                } else if best_gesture != HandGesture::None && best_conf >= min_conf {
                    self.dropout_grace_ms = 0;
                    if self.current_candidate == HandGesture::None {
                        self.phase = GesturePhase::Candidate;
                        self.current_candidate = best_gesture;
                        self.held_ms = hold_dt_ms;
                        self.challenger = HandGesture::None;
                        self.challenger_frames = 0;
                    } else if best_gesture == self.current_candidate {
                        self.phase = GesturePhase::Candidate;
                        self.held_ms = self.held_ms.saturating_add(hold_dt_ms);
                        self.challenger = HandGesture::None;
                        self.challenger_frames = 0;
                    } else {
                        // Require persistent challenger confirmation to prevent 1-frame class flip
                        // from resetting an almost-confirmed Open Palm hold.
                        if self.challenger == best_gesture {
                            self.challenger_frames = self.challenger_frames.saturating_add(1);
                        } else {
                            self.challenger = best_gesture;
                            self.challenger_frames = 1;
                        }
                        if self.challenger_frames >= CHALLENGER_SWITCH_FRAMES {
                            self.phase = GesturePhase::Candidate;
                            self.current_candidate = best_gesture;
                            self.held_ms = hold_dt_ms;
                            self.challenger = HandGesture::None;
                            self.challenger_frames = 0;
                        }
                    }

                    if self.phase == GesturePhase::Candidate
                        && self.current_candidate != HandGesture::None
                        && self.held_ms >= self.debounce_ms
                    {
                        triggered = true;
                        self.next_event_id = self.next_event_id.wrapping_add(1).max(1);
                        event_id = self.next_event_id;
                        self.cooldown_remaining_ms = self.cooldown_ms;
                        self.held_ms = 0;
                        self.dropout_grace_ms = 0;
                        self.release_ms = 0;
                        self.challenger = HandGesture::None;
                        self.challenger_frames = 0;
                        self.phase = GesturePhase::WaitingForRelease;
                    }
                } else if self.phase == GesturePhase::Candidate
                    && self.dropout_grace_ms.saturating_add(dt_ms) <= DROP_GRACE_MS
                {
                    // Brief dropout grace: hold/decay slightly instead of aborting immediately.
                    self.dropout_grace_ms = self.dropout_grace_ms.saturating_add(dt_ms);
                    self.held_ms = self.held_ms.saturating_sub(dt_ms / 2);
                    self.challenger_frames = 0;
                } else {
                    self.phase = GesturePhase::Idle;
                    self.held_ms = 0;
                    self.dropout_grace_ms = 0;
                    self.challenger = HandGesture::None;
                    self.challenger_frames = 0;
                    self.current_candidate = HandGesture::None;
                }
            }
        }

        GestureEvent {
            gesture: best_gesture,
            confidence: best_conf,
            center_x: best_cx,
            center_y: best_cy,
            triggered,
            event_id,
            ambiguous: any_ambiguous && best_gesture == HandGesture::None,
        }
    }

    /// Extracts the 18D rotation- and scale-invariant feature vector for one candidate blob,
    /// returning `(features, norm_cx, norm_cy, portrait_head_likely)`.
    fn collect_skin_candidates(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
        chroma_prior: Option<(f32, f32)>,
    ) -> Option<(usize, usize)> {
        let (grid_w, grid_h) = if width >= height {
            let gw = MAX_GRID_W;
            let gh = ((height * MAX_GRID_W) / width).clamp(45, MAX_GRID_H);
            (gw, gh)
        } else {
            let gh = MAX_GRID_H;
            let gw = ((width * MAX_GRID_H) / height).clamp(45, MAX_GRID_W);
            (gw, gh)
        };
        let grid_w = grid_w.min(MAX_GRID_W);
        let grid_h = grid_h.min(MAX_GRID_H);

        let grid_cells = grid_w * grid_h;
        if grid_cells > MAX_GRID_CELLS {
            return None;
        }

        let (face_gx0, face_gx1, face_gy0, face_gy1, neck_gx0, neck_gx1, neck_gy1) =
            if let Some(f) = face {
                let gx0 = ((f.x - 0.05).max(0.0) * grid_w as f32) as usize;
                let gx1 = (((f.x + f.width + 0.05).min(1.0)) * grid_w as f32) as usize;
                let gy0 = ((f.y - 0.05).max(0.0) * grid_h as f32) as usize;
                let gy1 = (((f.y + f.height + 0.07).min(1.0)) * grid_h as f32) as usize;

                let n_gx0 = ((f.center_x - f.width * 0.45).max(0.0) * grid_w as f32) as usize;
                let n_gx1 = ((f.center_x + f.width * 0.45).min(1.0) * grid_w as f32) as usize;
                let n_gy1 = ((f.y + f.height * 1.95).min(1.0) * grid_h as f32) as usize;
                (gx0, gx1, gy0, gy1, n_gx0, n_gx1, n_gy1)
            } else {
                (
                    usize::MAX,
                    usize::MAX,
                    usize::MAX,
                    usize::MAX,
                    usize::MAX,
                    usize::MAX,
                    usize::MAX,
                )
            };

        let step_x = width as f32 / grid_w as f32;
        let step_y = height as f32 / grid_h as f32;
        let sub_dx = if step_x >= 2.0 { 1usize } else { 0usize };
        let sub_dy = if step_y >= 2.0 { 1usize } else { 0usize };

        for gy in 0..grid_h {
            let in_face_y = gy >= face_gy0 && gy <= face_gy1;
            let in_neck_y = gy > face_gy1 && gy <= neck_gy1;
            let py0 = (((gy as f32 + 0.5) * step_y) as usize).min(height - 1);
            let py1 = (py0 + sub_dy).min(height - 1);
            let row0 = py0 * width * 4;
            let row1 = py1 * width * 4;
            let grid_row = gy * grid_w;

            for gx in 0..grid_w {
                let cell_idx = grid_row + gx;
                if (in_face_y && gx >= face_gx0 && gx <= face_gx1)
                    || (in_neck_y && gx >= neck_gx0 && gx <= neck_gx1)
                {
                    self.skin_mask[cell_idx] = 0;
                    continue;
                }

                let px0 = (((gx as f32 + 0.5) * step_x) as usize).min(width - 1);
                let px1 = (px0 + sub_dx).min(width - 1);
                let i00 = row0 + px0 * 4;
                let (b, g, r) = if sub_dx == 0 && sub_dy == 0 {
                    (bgra[i00], bgra[i00 + 1], bgra[i00 + 2])
                } else {
                    let i10 = row0 + px1 * 4;
                    let i01 = row1 + px0 * 4;
                    let i11 = row1 + px1 * 4;
                    (
                        ((bgra[i00] as u16
                            + bgra[i10] as u16
                            + bgra[i01] as u16
                            + bgra[i11] as u16
                            + 2)
                            >> 2) as u8,
                        ((bgra[i00 + 1] as u16
                            + bgra[i10 + 1] as u16
                            + bgra[i01 + 1] as u16
                            + bgra[i11 + 1] as u16
                            + 2)
                            >> 2) as u8,
                        ((bgra[i00 + 2] as u16
                            + bgra[i10 + 2] as u16
                            + bgra[i01 + 2] as u16
                            + bgra[i11 + 2] as u16
                            + 2)
                            >> 2) as u8,
                    )
                };

                let (base_skin, y, cb, cr) = is_skin_ycbcr(r, g, b);
                let weak_prior_match = !base_skin
                    && chroma_prior.is_some_and(|(pm_cb, pm_cr)| {
                        y >= 18
                            && r >= 22
                            && (r as i16 - g as i16) >= -3
                            && g >= b.saturating_sub(24)
                            && (68..=142).contains(&cb)
                            && (122..=186).contains(&cr)
                            && (cb as f32 - pm_cb).abs() <= 20.0
                            && (cr as f32 - pm_cr).abs() <= 20.0
                    });
                self.skin_mask[cell_idx] = if base_skin || weak_prior_match { 1 } else { 0 };
            }
        }

        for gy in 0..grid_h {
            let row = gy * grid_w;
            for gx in 0..grid_w {
                let idx = row + gx;
                if gx == 0 || gx == grid_w - 1 || gy == 0 || gy == grid_h - 1 {
                    self.filtered_mask[idx] = self.skin_mask[idx];
                    continue;
                }

                let mut neighbors = 0u8;
                for dy in [-1, 0, 1] {
                    let n_row = (gy as isize + dy) as usize * grid_w;
                    for dx in [-1, 0, 1] {
                        let n_idx = n_row + (gx as isize + dx) as usize;
                        neighbors += self.skin_mask[n_idx];
                    }
                }

                if self.skin_mask[idx] == 1 {
                    self.filtered_mask[idx] = if neighbors >= 3 { 1 } else { 0 };
                } else {
                    self.filtered_mask[idx] = if neighbors >= 6 { 1 } else { 0 };
                }
            }
        }

        self.visited[..grid_cells].fill(false);
        self.candidates.clear();

        for start_gy in 0..grid_h {
            for start_gx in 0..grid_w {
                let start_idx = start_gy * grid_w + start_gx;
                if self.filtered_mask[start_idx] == 0 || self.visited[start_idx] {
                    continue;
                }

                self.queue.clear();
                self.queue.push(start_idx);
                self.visited[start_idx] = true;

                let mut head = 0;
                let mut min_gx = start_gx;
                let mut max_gx = start_gx;
                let mut min_gy = start_gy;
                let mut max_gy = start_gy;
                let mut pixel_count = 0usize;

                while head < self.queue.len() {
                    let curr = self.queue[head];
                    head += 1;
                    let cy = curr / grid_w;
                    let cx = curr % grid_w;

                    pixel_count += 1;
                    min_gx = min_gx.min(cx);
                    max_gx = max_gx.max(cx);
                    min_gy = min_gy.min(cy);
                    max_gy = max_gy.max(cy);

                    if cx > 0 {
                        let n = curr - 1;
                        if self.filtered_mask[n] == 1 && !self.visited[n] {
                            self.visited[n] = true;
                            self.queue.push(n);
                        }
                    }
                    if cx + 1 < grid_w {
                        let n = curr + 1;
                        if self.filtered_mask[n] == 1 && !self.visited[n] {
                            self.visited[n] = true;
                            self.queue.push(n);
                        }
                    }
                    if cy > 0 {
                        let n = curr - grid_w;
                        if self.filtered_mask[n] == 1 && !self.visited[n] {
                            self.visited[n] = true;
                            self.queue.push(n);
                        }
                    }
                    if cy + 1 < grid_h {
                        let n = curr + grid_w;
                        if self.filtered_mask[n] == 1 && !self.visited[n] {
                            self.visited[n] = true;
                            self.queue.push(n);
                        }
                    }
                }

                let bw = max_gx - min_gx + 1;
                let bh = max_gy - min_gy + 1;
                let min_dim = (grid_w.min(grid_h) / 30).max(3);
                if bw >= min_dim && bh >= min_dim && pixel_count >= 12 {
                    let aspect = bh as f32 / bw as f32;
                    let fill = pixel_count as f32 / (bw * bh) as f32;

                    let min_aspect = if min_gx == 0 || max_gx + 1 >= grid_w {
                        0.18
                    } else {
                        0.45
                    };
                    if (min_aspect..=5.50).contains(&aspect) && (0.10..=0.95).contains(&fill) {
                        let cand = HandCandidate {
                            min_gx,
                            max_gx,
                            min_gy,
                            max_gy,
                            pixel_count,
                        };
                        if self.candidates.len() < MAX_HAND_CANDIDATES {
                            self.candidates.push(cand);
                        } else if let Some((min_idx, min_cand)) = self
                            .candidates
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, c)| c.pixel_count)
                        {
                            if cand.pixel_count > min_cand.pixel_count {
                                self.candidates[min_idx] = cand;
                            }
                        }
                    }
                }
            }
        }

        Some((grid_w, grid_h))
    }

    fn extract_hand_features(
        &mut self,
        cand: HandCandidate,
        grid_w: usize,
        grid_h: usize,
        face_missing: bool,
    ) -> Option<([f32; N_FEATURES], f32, f32, bool)> {
        let bw = cand.max_gx - cand.min_gx + 1;
        let bh = cand.max_gy - cand.min_gy + 1;
        if bw < 3 || bh < 3 {
            return None;
        }

        // A. Topological enclosed-hole flood fill from candidate bounding box borders.
        for gy in cand.min_gy..=cand.max_gy {
            let row = gy * grid_w;
            self.visited[row + cand.min_gx..=row + cand.max_gx].fill(false);
            self.hole_mask[row + cand.min_gx..=row + cand.max_gx].fill(0);
        }
        self.queue.clear();

        if bw >= 4 && bh >= 4 {
            for gx in cand.min_gx..=cand.max_gx {
                let top_idx = cand.min_gy * grid_w + gx;
                if self.filtered_mask[top_idx] == 0 && !self.visited[top_idx] {
                    self.visited[top_idx] = true;
                    self.queue.push(top_idx);
                }
                let bot_idx = cand.max_gy * grid_w + gx;
                if self.filtered_mask[bot_idx] == 0 && !self.visited[bot_idx] {
                    self.visited[bot_idx] = true;
                    self.queue.push(bot_idx);
                }
            }
            for gy in (cand.min_gy + 1)..cand.max_gy {
                let left_idx = gy * grid_w + cand.min_gx;
                if self.filtered_mask[left_idx] == 0 && !self.visited[left_idx] {
                    self.visited[left_idx] = true;
                    self.queue.push(left_idx);
                }
                let right_idx = gy * grid_w + cand.max_gx;
                if self.filtered_mask[right_idx] == 0 && !self.visited[right_idx] {
                    self.visited[right_idx] = true;
                    self.queue.push(right_idx);
                }
            }

            let mut head = 0usize;
            while head < self.queue.len() {
                let curr = self.queue[head];
                head += 1;
                let cy = curr / grid_w;
                let cx = curr % grid_w;

                if cx > cand.min_gx {
                    let n = curr - 1;
                    if self.filtered_mask[n] == 0 && !self.visited[n] {
                        self.visited[n] = true;
                        self.queue.push(n);
                    }
                }
                if cx < cand.max_gx {
                    let n = curr + 1;
                    if self.filtered_mask[n] == 0 && !self.visited[n] {
                        self.visited[n] = true;
                        self.queue.push(n);
                    }
                }
                if cy > cand.min_gy {
                    let n = curr - grid_w;
                    if self.filtered_mask[n] == 0 && !self.visited[n] {
                        self.visited[n] = true;
                        self.queue.push(n);
                    }
                }
                if cy < cand.max_gy {
                    let n = curr + grid_w;
                    if self.filtered_mask[n] == 0 && !self.visited[n] {
                        self.visited[n] = true;
                        self.queue.push(n);
                    }
                }
            }

            for gy in (cand.min_gy + 1)..cand.max_gy {
                let row = gy * grid_w;
                for gx in (cand.min_gx + 1)..cand.max_gx {
                    let idx = row + gx;
                    if self.filtered_mask[idx] == 0 && !self.visited[idx] {
                        self.hole_mask[idx] = 1;
                    }
                }
            }
        }

        // B. 4-border-aware integer 3-4 Chamfer Distance Transform on (skin | enclosed_hole) mask
        const INF_D: u16 = 30_000;
        let touches_left = cand.min_gx == 0;
        let touches_right = cand.max_gx + 1 >= grid_w;
        let touches_top = cand.min_gy == 0;
        let touches_bottom = cand.max_gy + 1 >= grid_h;

        for gy in cand.min_gy..=cand.max_gy {
            let row = gy * grid_w;
            for gx in cand.min_gx..=cand.max_gx {
                let idx = row + gx;
                if self.filtered_mask[idx] == 1 || self.hole_mask[idx] == 1 {
                    let mut d = INF_D;
                    if gx > cand.min_gx {
                        d = d.min(self.dist_map[idx - 1].saturating_add(3));
                    } else if !touches_left {
                        d = d.min(3);
                    }
                    if gy > cand.min_gy {
                        d = d.min(self.dist_map[idx - grid_w].saturating_add(3));
                    } else if !touches_top {
                        d = d.min(3);
                    }
                    if gx > cand.min_gx && gy > cand.min_gy {
                        d = d.min(self.dist_map[idx - grid_w - 1].saturating_add(4));
                    } else if !(touches_left || touches_top) {
                        d = d.min(4);
                    }
                    if gx < cand.max_gx && gy > cand.min_gy {
                        d = d.min(self.dist_map[idx - grid_w + 1].saturating_add(4));
                    } else if !(touches_right || touches_top) {
                        d = d.min(4);
                    }
                    self.dist_map[idx] = d;
                } else {
                    self.dist_map[idx] = 0;
                }
            }
        }

        let mut max_d = 0u16;
        for gy in (cand.min_gy..=cand.max_gy).rev() {
            let row = gy * grid_w;
            for gx in (cand.min_gx..=cand.max_gx).rev() {
                let idx = row + gx;
                let mut d = self.dist_map[idx];
                if d == 0 {
                    continue;
                }
                if gx < cand.max_gx {
                    d = d.min(self.dist_map[idx + 1].saturating_add(3));
                } else if !touches_right {
                    d = d.min(3);
                }
                if gy < cand.max_gy {
                    d = d.min(self.dist_map[idx + grid_w].saturating_add(3));
                } else if !touches_bottom {
                    d = d.min(3);
                }
                if gx < cand.max_gx && gy < cand.max_gy {
                    d = d.min(self.dist_map[idx + grid_w + 1].saturating_add(4));
                } else if !(touches_right || touches_bottom) {
                    d = d.min(4);
                }
                if gx > cand.min_gx && gy < cand.max_gy {
                    d = d.min(self.dist_map[idx + grid_w - 1].saturating_add(4));
                } else if !(touches_left || touches_bottom) {
                    d = d.min(4);
                }
                self.dist_map[idx] = d;
                if d > max_d {
                    max_d = d;
                }
            }
        }

        if max_d == 0 {
            return None;
        }

        // Clamp distance peak so 4-edge touches don't distort r_palm when wrist touches frame border.
        let r_palm_raw = (max_d as f32 / 3.0).max(1.5);
        let plateau_high = ((max_d as u32 * 88) / 100).max(1) as u16;
        let plateau_low = ((max_d as u32 * 82) / 100).max(1) as u16;
        let wrist_cap = (r_palm_raw * 1.1).round().max(4.0) as usize;
        let (p_min_gx, p_max_gx, p_min_gy, p_max_gy) =
            if touches_left && !touches_right && !touches_bottom {
                let mut right_plateau_gx = cand.min_gx;
                'find_right: for gx in (cand.min_gx..=cand.max_gx).rev() {
                    for gy in cand.min_gy..=cand.max_gy {
                        if self.dist_map[gy * grid_w + gx] >= plateau_high {
                            right_plateau_gx = gx;
                            break 'find_right;
                        }
                    }
                }
                let min_p_gx = right_plateau_gx.saturating_sub(wrist_cap).max(cand.min_gx);
                (min_p_gx, right_plateau_gx, cand.min_gy, cand.max_gy)
            } else if touches_right && !touches_left && !touches_bottom {
                let mut left_plateau_gx = cand.max_gx;
                'find_left: for gx in cand.min_gx..=cand.max_gx {
                    for gy in cand.min_gy..=cand.max_gy {
                        if self.dist_map[gy * grid_w + gx] >= plateau_high {
                            left_plateau_gx = gx;
                            break 'find_left;
                        }
                    }
                }
                let max_p_gx = (left_plateau_gx + wrist_cap).min(cand.max_gx);
                (left_plateau_gx, max_p_gx, cand.min_gy, cand.max_gy)
            } else {
                let mut top_plateau_gy = cand.max_gy;
                'find_top: for gy in cand.min_gy..=cand.max_gy {
                    let row = gy * grid_w;
                    for gx in cand.min_gx..=cand.max_gx {
                        if self.dist_map[row + gx] >= plateau_high {
                            top_plateau_gy = gy;
                            break 'find_top;
                        }
                    }
                }
                let max_p_gy =
                    (top_plateau_gy + (max_d as usize / 2).max(4).min(wrist_cap)).min(cand.max_gy);
                (cand.min_gx, cand.max_gx, top_plateau_gy, max_p_gy)
            };

        let mut pcx_sum = 0.0f32;
        let mut pcy_sum = 0.0f32;
        let mut p_cnt = 0.0f32;
        for gy in p_min_gy..=p_max_gy {
            let row = gy * grid_w;
            for gx in p_min_gx..=p_max_gx {
                if self.dist_map[row + gx] >= plateau_low {
                    pcx_sum += gx as f32;
                    pcy_sum += gy as f32;
                    p_cnt += 1.0;
                }
            }
        }
        if p_cnt < 1.0 {
            return None;
        }
        let mut palm_cx = pcx_sum / p_cnt;
        let mut palm_cy = pcy_sum / p_cnt;
        let r_palm = r_palm_raw;

        // C. Orientation-aware forearm severing along detected wrist-entry axis (bottom, left, or right).
        let horiz_from_left = touches_left
            && !touches_right
            && !touches_bottom
            && (cand.max_gx as f32 - palm_cx) > r_palm * 1.1
            && (palm_cx - cand.min_gx as f32) > r_palm * 1.25;
        let horiz_from_right = touches_right
            && !touches_left
            && !touches_bottom
            && (palm_cx - cand.min_gx as f32) > r_palm * 1.1
            && (cand.max_gx as f32 - palm_cx) > r_palm * 1.25;

        // If the widest inscribed plateau was pulled slightly into a side-entering forearm, refine
        // palm center on the hand-side half of the bounding box before severing.
        let (sever_min_gx, sever_max_gx, sever_min_gy, sever_max_gy, base_up_angle) =
            if horiz_from_left {
                let cut_x = ((palm_cx - 1.45 * r_palm).floor().max(cand.min_gx as f32)) as usize;
                (
                    cut_x.min(cand.max_gx),
                    cand.max_gx,
                    cand.min_gy,
                    cand.max_gy,
                    0.0f32,
                )
            } else if horiz_from_right {
                let cut_x = ((palm_cx + 1.45 * r_palm).ceil().min(cand.max_gx as f32)) as usize;
                (
                    cand.min_gx,
                    cut_x.max(cand.min_gx),
                    cand.min_gy,
                    cand.max_gy,
                    -PI,
                )
            } else {
                let sever_gy = ((palm_cy + 1.45 * r_palm).floor() as usize).min(cand.max_gy);
                (cand.min_gx, cand.max_gx, cand.min_gy, sever_gy, -FRAC_PI_2)
            };
        if sever_max_gx < sever_min_gx + 2 || sever_max_gy < sever_min_gy + 2 {
            return None;
        }
        // Keep `palm_cx`/`palm_cy` centered on the severed hand core so radial profiles work uniformly.
        let _ = (&mut palm_cx, &mut palm_cy);

        let mut sev_min_gx = sever_max_gx;
        let mut sev_max_gx = sever_min_gx;
        let mut sev_min_gy = sever_max_gy;
        let mut sev_max_gy = sever_min_gy;
        let mut sev_pixels = 0usize;
        let mut sev_hole_cells = 0usize;
        let mut hole_perim = 0usize;
        let mut sum_x = 0.0f32;
        let mut sum_y = 0.0f32;

        for gy in sever_min_gy..=sever_max_gy {
            let row = gy * grid_w;
            for gx in sever_min_gx..=sever_max_gx {
                let idx = row + gx;
                if self.filtered_mask[idx] == 1 {
                    sev_min_gx = sev_min_gx.min(gx);
                    sev_max_gx = sev_max_gx.max(gx);
                    sev_min_gy = sev_min_gy.min(gy);
                    sev_max_gy = sev_max_gy.max(gy);
                    sev_pixels += 1;
                    sum_x += gx as f32;
                    sum_y += gy as f32;
                } else if self.hole_mask[idx] == 1 {
                    sev_hole_cells += 1;
                    if gx == sever_min_gx || self.hole_mask[idx - 1] == 0 {
                        hole_perim += 1;
                    }
                    if gx == sever_max_gx || self.hole_mask[idx + 1] == 0 {
                        hole_perim += 1;
                    }
                    if gy == sever_min_gy || self.hole_mask[idx - grid_w] == 0 {
                        hole_perim += 1;
                    }
                    if gy == sever_max_gy || self.hole_mask[idx + grid_w] == 0 {
                        hole_perim += 1;
                    }
                }
            }
        }
        if sev_pixels < 10 || sev_max_gx < sev_min_gx || sev_max_gy < sev_min_gy {
            return None;
        }

        let sev_bw = sev_max_gx - sev_min_gx + 1;
        let sev_bh = sev_max_gy - sev_min_gy + 1;
        let n_f = sev_pixels as f32;
        let mean_x = sum_x / n_f;
        let mean_y = sum_y / n_f;
        let base_up_x = base_up_angle.cos();
        let base_up_y = base_up_angle.sin();

        // D. PCA principal-axis & excess-radius orientation alignment (`±35°` tilt invariance).
        let mut cxx = 0.0f32;
        let mut cxy = 0.0f32;
        let mut cyy = 0.0f32;
        let mut exc_vx = 0.0f32;
        let mut exc_vy = 0.0f32;

        for gy in sev_min_gy..=sev_max_gy {
            let row = gy * grid_w;
            for gx in sever_min_gx..=sever_max_gx {
                if self.filtered_mask[row + gx] == 1 {
                    let mx = gx as f32 - mean_x;
                    let my = gy as f32 - mean_y;
                    cxx += mx * mx;
                    cxy += mx * my;
                    cyy += my * my;

                    let dx = gx as f32 - palm_cx;
                    let dy = gy as f32 - palm_cy;
                    let r = (dx * dx + dy * dy).sqrt();
                    let axial = dx * base_up_x + dy * base_up_y;
                    if r > 1.15 * r_palm && axial > -0.35 * r {
                        let w = r - r_palm;
                        exc_vx += dx * w;
                        exc_vy += dy * w;
                    }
                }
            }
        }
        cxx /= n_f;
        cxy /= n_f;
        cyy /= n_f;

        let trace = cxx + cyy;
        let diff = cxx - cyy;
        let disc = (diff * diff + 4.0 * cxy * cxy).sqrt();
        let lambda1 = 0.5 * (trace + disc);
        let lambda2 = (0.5 * (trace - disc)).max(0.0);
        let eig_ratio = lambda1 / lambda2.max(1e-4);
        let pca_elongation = ((lambda1 - lambda2) / (lambda1 + lambda2 + 1e-4)).clamp(0.0, 1.0);

        let mut pca_angle = 0.5 * (2.0 * cxy).atan2(diff);
        if wrap_angle(pca_angle - base_up_angle).abs() > FRAC_PI_2 {
            pca_angle = wrap_angle(pca_angle + PI);
        }
        let pca_tilt = wrap_angle(pca_angle - base_up_angle);

        let exc_len = (exc_vx * exc_vx + exc_vy * exc_vy).sqrt();
        let theta_hand = if eig_ratio > 2.05 && pca_tilt.abs() <= 0.72 {
            pca_angle
        } else if exc_len > 1e-3 && eig_ratio < 1.35 {
            let exc_tilt = wrap_angle(exc_vy.atan2(exc_vx) - base_up_angle);
            base_up_angle + exc_tilt.clamp(-0.62, 0.62)
        } else {
            base_up_angle
        };

        let up_x = theta_hand.cos();
        let up_y = theta_hand.sin();
        let right_x = -up_y;
        let right_y = up_x;

        // E. Rotated bounding box, convex hull (Andrew's monotone chain), and 36-bin radial profile.
        let mut u_min = f32::MAX;
        let mut u_max = f32::MIN;
        let mut v_min = f32::MAX;
        let mut v_max = f32::MIN;
        let mut row_pts_len = 0usize;

        self.radial_bins.fill(0.0);

        for gy in sev_min_gy..=sev_max_gy {
            let row = gy * grid_w;
            let mut row_first: Option<usize> = None;
            let mut row_last = 0usize;

            for gx in sev_min_gx..=sev_max_gx {
                if self.filtered_mask[row + gx] == 1 {
                    if row_first.is_none() {
                        row_first = Some(gx);
                    }
                    row_last = gx;

                    let dx = gx as f32 - palm_cx;
                    let dy = gy as f32 - palm_cy;
                    let u = dx * right_x + dy * right_y;
                    let v = dx * up_x + dy * up_y;
                    u_min = u_min.min(u);
                    u_max = u_max.max(u);
                    v_min = v_min.min(v);
                    v_max = v_max.max(v);

                    let r_norm = (u * u + v * v).sqrt() / r_palm;
                    let phi = u.atan2(v); // 0 = along theta_hand (up), +PI/2 = right, -PI/2 = left
                                          // Center bin 18 squarely on 0 deg ([-5..+5 deg]) so symmetric V-gaps around 0 deg
                                          // fall cleanly into bin 18 rather than straddling a bin boundary.
                    let bin = ((((phi + PI) / (2.0 * PI)) * NUM_RADIAL_BINS as f32 + 0.5).floor()
                        as usize)
                        % NUM_RADIAL_BINS;
                    if r_norm > self.radial_bins[bin] {
                        self.radial_bins[bin] = r_norm;
                    }
                }
            }

            if let Some(lx) = row_first {
                if row_pts_len < self.row_hull_pts.len() {
                    self.row_hull_pts[row_pts_len] = (lx as i32, gy as i32);
                    row_pts_len += 1;
                }
                if row_last > lx && row_pts_len < self.row_hull_pts.len() {
                    self.row_hull_pts[row_pts_len] = (row_last as i32, gy as i32);
                    row_pts_len += 1;
                }
            }
        }

        // Fill isolated 1-bin zero gaps and preserve unblurred radial valleys for peak detection
        // so closely spaced fingers (~15-20 deg apart) keep crisp valleys in the 36-bin profile.
        for b in 0..NUM_RADIAL_BINS {
            if self.radial_bins[b] <= 0.0 {
                let prev = self.radial_bins[(b + NUM_RADIAL_BINS - 1) % NUM_RADIAL_BINS];
                let next = self.radial_bins[(b + 1) % NUM_RADIAL_BINS];
                if prev > 0.0 && next > 0.0 {
                    self.radial_bins[b] = 0.5 * (prev + next);
                }
            }
        }
        self.radial_smooth.copy_from_slice(&self.radial_bins);

        // Convex hull area via Andrew's monotone chain (zero allocations).
        let hull_area = compute_convex_hull_area(
            &mut self.row_hull_pts[..row_pts_len],
            &mut self.hull_stack,
            sev_pixels as f32,
        );
        let hull_solidity = (sev_pixels as f32 / hull_area.max(1.0)).clamp(0.0, 1.0);

        let rot_w = (u_max - u_min + 1.0).max(1.0);
        let rot_h = (v_max - v_min + 1.0).max(1.0);
        let rot_aspect = (rot_h / rot_w).clamp(0.25, 4.5);
        let rot_bbox_area = rot_w * rot_h;
        let rot_fill = (sev_pixels as f32 / rot_bbox_area).clamp(0.0, 1.0);
        let palm_to_bbox_ratio = ((PI * r_palm * r_palm) / rot_bbox_area).clamp(0.0, 1.2);

        // Rotated upper `u`-projection (`v >= 0.42 * v_max`) resolves closely spaced parallel
        // fingers (e.g. parallel PeaceV or vertical OpenPalm fingers <15 deg apart).
        const MAX_U_BINS: usize = 28;
        let mut upper_u_hist = [0u16; MAX_U_BINS];
        let u_span = (u_max - u_min).max(1.0);
        let u_bins_used = ((u_span * 0.90).floor() as usize).clamp(6, MAX_U_BINS);
        let u_split_v = (v_max * 0.42).max(r_palm * 0.55);

        // Upper finger span width relative to palm diameter (`2 * r_palm`) & lateral excess balance.
        let upper_v_thresh = (v_max * 0.35).max(r_palm * 0.45);
        let mut up_u_min = f32::MAX;
        let mut up_u_max = f32::MIN;
        let mut left_exc = 0.0f32;
        let mut right_exc = 0.0f32;
        for gy in sev_min_gy..=sev_max_gy {
            let row = gy * grid_w;
            for gx in sev_min_gx..=sev_max_gx {
                if self.filtered_mask[row + gx] == 1 {
                    let dx = gx as f32 - palm_cx;
                    let dy = gy as f32 - palm_cy;
                    let u = dx * right_x + dy * right_y;
                    let v = dx * up_x + dy * up_y;
                    if v >= upper_v_thresh {
                        up_u_min = up_u_min.min(u);
                        up_u_max = up_u_max.max(u);
                    }
                    if v >= u_split_v {
                        let u_bin = (((u - u_min) / u_span) * (u_bins_used - 1) as f32)
                            .round()
                            .clamp(0.0, (u_bins_used - 1) as f32)
                            as usize;
                        upper_u_hist[u_bin] += 1;
                    }
                    let r = (u * u + v * v).sqrt();
                    if r > 1.20 * r_palm && v > -0.30 * r {
                        let w = r - 1.20 * r_palm;
                        if u < 0.0 {
                            left_exc += w;
                        } else {
                            right_exc += w;
                        }
                    }
                }
            }
        }
        let upper_span_ratio = if up_u_max >= up_u_min {
            ((up_u_max - up_u_min + 1.0) / (2.0 * r_palm)).clamp(0.0, 3.0)
        } else {
            0.0
        };
        let lateral_asym = (left_exc - right_exc).abs() / (left_exc + right_exc + 1e-4);

        // F. Radial contour peak & valley extraction across upper finger arc `[-100° .. +100°]`
        //    (bins 8..=28) so lower wrist/palm corners at ±120° never masquerade as fingers.
        const ARC_START: usize = 8;
        const ARC_END: usize = 28;
        const PEAK_THRESH: f32 = 1.35;

        let mut raw_bins = [0usize; 10];
        let mut raw_vals = [0.0f32; 10];
        let mut raw_cnt = 0usize;

        let mut b = ARC_START;
        while b <= ARC_END {
            if self.radial_smooth[b] >= PEAK_THRESH {
                let mut best_b = b;
                let mut best_v = self.radial_smooth[b];
                let mut k = b + 1;
                while k <= ARC_END && self.radial_smooth[k] >= self.radial_smooth[k - 1] {
                    if self.radial_smooth[k] > best_v {
                        best_v = self.radial_smooth[k];
                        best_b = k;
                    }
                    k += 1;
                }
                while k <= ARC_END
                    && self.radial_smooth[k] >= PEAK_THRESH
                    && self.radial_smooth[k] <= self.radial_smooth[k - 1]
                {
                    k += 1;
                }
                if raw_cnt < 10 && best_v >= PEAK_THRESH {
                    raw_bins[raw_cnt] = best_b;
                    raw_vals[raw_cnt] = best_v;
                    raw_cnt += 1;
                }
                b = k;
            } else {
                b += 1;
            }
        }

        // Valley-aware peak merging.
        let mut peak_bins = [0usize; 8];
        let mut peak_vals = [0.0f32; 8];
        let mut peaks = 0usize;

        for i in 0..raw_cnt {
            let cb = raw_bins[i];
            let cv = raw_vals[i];
            if peaks == 0 {
                peak_bins[0] = cb;
                peak_vals[0] = cv;
                peaks = 1;
            } else {
                let pb = peak_bins[peaks - 1];
                let pv = peak_vals[peaks - 1];
                let mut min_val = f32::MAX;
                for vb in pb..=cb {
                    min_val = min_val.min(self.radial_smooth[vb]);
                }
                let min_p = pv.min(cv);
                // Distinct peak if valley dips >= 12% or >= 0.16 R_palm units below smaller peak.
                if (cb - pb >= 2) && (min_val <= min_p * 0.88 || (min_p - min_val) >= 0.16) {
                    if peaks < 8 {
                        peak_bins[peaks] = cb;
                        peak_vals[peaks] = cv;
                        peaks += 1;
                    }
                } else if cv > pv {
                    peak_bins[peaks - 1] = cb;
                    peak_vals[peaks - 1] = cv;
                }
            }
        }

        // Compute radial summary statistics.
        let mut max_r_ratio = 0.0f32;
        let mut arc_fill_cnt = 0usize;
        for bin in 10..=26 {
            let v = self.radial_smooth[bin];
            max_r_ratio = max_r_ratio.max(v);
            if v >= 1.25 {
                arc_fill_cnt += 1;
            }
        }
        for bin in [6usize, 7, 8, 9, 27, 28, 29, 30] {
            max_r_ratio = max_r_ratio.max(self.radial_smooth[bin]);
        }
        let finger_arc_fill = arc_fill_cnt as f32 / 17.0;

        let mut center_max = 0.0f32;
        for bin in 16..=20 {
            center_max = center_max.max(self.radial_smooth[bin]);
        }
        let mut wing_max = 0.0f32;
        let mut wing_sum = 0.0f32;
        for bin in [7usize, 8, 9, 10, 11, 12, 24, 25, 26, 27, 28, 29] {
            wing_max = wing_max.max(self.radial_smooth[bin]);
            wing_sum += self.radial_smooth[bin];
        }
        let wing_mean = wing_sum / 12.0;

        let central_peak_strength = (center_max - wing_mean).clamp(-2.0, 3.0);
        let lateral_peak_strength = (wing_max - self.radial_smooth[18]).clamp(-2.0, 3.0);

        let (u_peaks_cnt, u_valley_depth) = count_u_proj_peaks(&upper_u_hist[..u_bins_used]);
        if peaks <= 2 && max_r_ratio >= 1.55 && u_peaks_cnt >= 3 && u_valley_depth >= 0.40 {
            let old_peaks = peaks;
            let left_bin = if old_peaks >= 1 {
                peak_bins[0].min(15)
            } else {
                15
            };
            let right_bin = if old_peaks >= 2 {
                peak_bins[old_peaks - 1].max(21)
            } else {
                21
            };
            let right_val =
                peak_vals[old_peaks.saturating_sub(1)].max(self.radial_smooth[right_bin]);
            peaks = u_peaks_cnt.min(5);
            peak_bins[0] = left_bin;
            peak_bins[peaks - 1] = right_bin;
            peak_vals[0] = peak_vals[0].max(self.radial_smooth[left_bin]);
            peak_vals[peaks - 1] = right_val;
        } else if peaks == 1
            && max_r_ratio >= 1.55
            && ((peak_bins[0] as f32 - 18.0) * 10.0).abs() < 15.0
            && u_peaks_cnt == 2
            && u_valley_depth >= 0.45
        {
            peaks = 2;
            peak_bins[0] = 17;
            peak_bins[1] = 19;
            peak_vals[0] = self.radial_smooth[18];
            peak_vals[1] = self.radial_smooth[18];
        }

        let peak_span_deg = if peaks >= 2 {
            (peak_bins[peaks - 1] - peak_bins[0]) as f32 * 10.0
        } else {
            0.0
        };
        let central_valley_depth =
            if u_peaks_cnt == 2 && peaks == 2 && peak_bins[1] - peak_bins[0] <= 3 {
                u_valley_depth
            } else if peaks >= 2 {
                let b0 = peak_bins[0];
                let b1 = peak_bins[peaks - 1];
                let mut min_v = f32::MAX;
                for vb in b0..=b1 {
                    min_v = min_v.min(self.radial_smooth[vb]);
                }
                let min_end = peak_vals[0].min(peak_vals[peaks - 1]);
                ((min_end - min_v) / min_end.max(0.1)).clamp(0.0, 1.0)
            } else {
                0.0
            };

        let single_peak_angle_deg = if peaks == 1 {
            ((peak_bins[0] as f32 - 18.0) * 10.0).abs()
        } else {
            0.0
        };

        // G. Interior hole features for Pinch/OK loop.
        let min_hole_cells = (sev_pixels / 22).max(5);
        let hole_to_bbox = sev_hole_cells as f32 / (sev_bw * sev_bh).max(1) as f32;
        let has_hole = sev_hole_cells >= min_hole_cells && (0.035..=0.55).contains(&hole_to_bbox);
        let hole_compactness = if has_hole && hole_perim > 0 {
            (4.0 * PI * sev_hole_cells as f32 / (hole_perim as f32 * hole_perim as f32))
                .clamp(0.0, 1.0)
        } else {
            0.0
        };

        // H. Portrait head/neck guard when `face == None`.
        let cx_norm = (sev_min_gx as f32 + sev_bw as f32 * 0.5) / grid_w as f32;
        let cy_norm = (sev_min_gy as f32 + sev_bh as f32 * 0.5) / grid_h as f32;
        let min_y_norm = sev_min_gy as f32 / grid_h as f32;

        let in_portrait_head_band =
            face_missing && (0.26..=0.74).contains(&cx_norm) && min_y_norm < 0.48 && cy_norm < 0.62;
        let clear_hand_structure = has_hole
            || peaks >= 2
            || hull_solidity < 0.78
            || (peaks == 1 && (max_r_ratio >= 1.65 || single_peak_angle_deg >= 20.0));
        let portrait_head_likely = in_portrait_head_band && !clear_hand_structure;

        let smooth_ramp = |edge0: f32, edge1: f32, x: f32| -> f32 {
            let t = ((x - edge0) / (edge1 - edge0).max(1e-4)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let hole_smooth = if sev_hole_cells >= min_hole_cells {
            smooth_ramp(0.025, 0.055, hole_to_bbox)
        } else {
            0.0
        };
        let no_hole_smooth = 1.0 - hole_smooth;
        let lat_smooth = smooth_ramp(14.0, 26.0, single_peak_angle_deg);
        let span_wide_smooth = smooth_ramp(56.0, 88.0, peak_span_deg);

        let single_lateral_flag = if peaks == 1 {
            no_hole_smooth * lat_smooth
        } else {
            0.0
        };
        let single_central_flag = if peaks == 1 {
            no_hole_smooth * (1.0 - lat_smooth)
        } else {
            0.0
        };
        let two_narrow_flag = if peaks == 2 {
            no_hole_smooth * (1.0 - span_wide_smooth)
        } else {
            0.0
        };
        let two_wide_flag = if peaks == 2 {
            no_hole_smooth * span_wide_smooth
        } else {
            0.0
        };
        let multi_peaks_flag = no_hole_smooth * smooth_ramp(2.2, 3.0, peaks as f32);
        let has_hole_flag = hole_smooth;

        let feats = [
            rot_aspect,
            rot_fill,
            hull_solidity,
            palm_to_bbox_ratio,
            (peaks as f32 / 5.0).clamp(0.0, 1.4),
            (max_r_ratio / 3.0).clamp(0.0, 1.5),
            (peak_span_deg / 180.0).clamp(0.0, 1.4),
            central_valley_depth,
            lateral_asym,
            finger_arc_fill,
            central_peak_strength,
            lateral_peak_strength,
            upper_span_ratio,
            pca_elongation,
            hole_compactness,
            if has_hole {
                hole_to_bbox.clamp(0.0, 0.6)
            } else {
                0.0
            },
            single_lateral_flag,
            single_central_flag,
            two_narrow_flag,
            two_wide_flag,
            multi_peaks_flag,
            has_hole_flag,
        ];

        Some((feats, cx_norm, cy_norm, portrait_head_likely))
    }
}

fn compute_linear_probs(feats: &[f32; N_FEATURES]) -> [f32; N_CLASSES] {
    let mut x_std = [0.0f32; N_FEATURES];
    for j in 0..N_FEATURES {
        x_std[j] = (feats[j] - FEAT_MEAN[j]) / FEAT_STD[j].max(1e-4);
    }

    let mut logits = [0.0f32; N_CLASSES];
    let mut max_logit = f32::NEG_INFINITY;
    for c in 0..N_CLASSES {
        let mut s = CLF_BIAS[c];
        for j in 0..N_FEATURES {
            s += CLF_WEIGHTS[c][j] * x_std[j];
        }
        logits[c] = s;
        if s > max_logit {
            max_logit = s;
        }
    }

    let mut probs = [0.0f32; N_CLASSES];
    let mut sum_exp = 0.0f32;
    for c in 0..N_CLASSES {
        let e = (logits[c] - max_logit).exp();
        probs[c] = e;
        sum_exp += e;
    }
    let inv_sum = 1.0 / sum_exp.max(1e-6);
    for p in &mut probs {
        *p *= inv_sum;
    }
    probs
}

fn classify_from_probs(probs: &[f32; N_CLASSES], mode: GestureMode) -> (HandGesture, f32, bool) {
    let mut top1_idx = 0usize;
    let mut top1_p = probs[0];
    let mut top2_p = 0.0f32;

    for (c, &p) in probs.iter().enumerate().skip(1) {
        if p > top1_p {
            top2_p = top1_p;
            top1_p = p;
            top1_idx = c;
        } else if p > top2_p {
            top2_p = p;
        }
    }

    let (score_thresh, margin_thresh) = match mode {
        GestureMode::AllSix => (SCORE_THRESHOLD_ALL_SIX, MARGIN_THRESHOLD_ALL_SIX),
        GestureMode::CoreThree => (SCORE_THRESHOLD_CORE_THREE, MARGIN_THRESHOLD_CORE_THREE),
    };

    let raw_gesture = CLASS_LABELS[top1_idx];
    if raw_gesture == HandGesture::None {
        return (HandGesture::None, 0.0, false);
    }
    if top1_p < score_thresh || (top1_p - top2_p) < margin_thresh {
        let ambiguous = top1_p >= 0.30;
        return (HandGesture::None, 0.0, ambiguous);
    }

    let mapped = match (mode, raw_gesture) {
        (
            GestureMode::CoreThree,
            HandGesture::IndexPoint | HandGesture::PinchOk | HandGesture::ThumbsUp,
        ) => {
            return (HandGesture::None, 0.0, false);
        }
        (_, g) => g,
    };

    (mapped, top1_p.clamp(0.0, 1.0), false)
}

#[inline]
fn count_u_proj_peaks(hist: &[u16]) -> (usize, f32) {
    let max_val = hist.iter().copied().max().unwrap_or(0);
    if max_val < 2 {
        return (0, 0.0);
    }
    let thresh = (max_val / 3).max(2);
    let mut raw_pos = [0usize; 6];
    let mut raw_val = [0u16; 6];
    let mut raw_cnt = 0usize;
    let mut i = 0usize;
    while i < hist.len() {
        if hist[i] >= thresh {
            let mut best_p = i;
            let mut best_v = hist[i];
            let mut k = i + 1;
            while k < hist.len() && hist[k] >= thresh {
                if hist[k] > best_v {
                    best_v = hist[k];
                    best_p = k;
                }
                k += 1;
            }
            if raw_cnt < 6 {
                raw_pos[raw_cnt] = best_p;
                raw_val[raw_cnt] = best_v;
                raw_cnt += 1;
            }
            i = k;
        } else {
            i += 1;
        }
    }
    if raw_cnt < 2 {
        return (raw_cnt, 0.0);
    }
    let mut best_depth = 0.0f32;
    for p in 1..raw_cnt {
        let mut min_v = u16::MAX;
        for idx in raw_pos[p - 1]..=raw_pos[p] {
            min_v = min_v.min(hist[idx]);
        }
        let min_p = raw_val[p - 1].min(raw_val[p]).max(1) as f32;
        let depth = ((min_p - min_v as f32) / min_p).clamp(0.0, 1.0);
        best_depth = best_depth.max(depth);
    }
    (raw_cnt, best_depth)
}

#[inline]
fn wrap_angle(mut a: f32) -> f32 {
    while a > PI {
        a -= 2.0 * PI;
    }
    while a < -PI {
        a += 2.0 * PI;
    }
    a
}

#[inline]
fn cross2(o: (i32, i32), a: (i32, i32), b: (i32, i32)) -> i64 {
    (a.0 - o.0) as i64 * (b.1 - o.1) as i64 - (a.1 - o.1) as i64 * (b.0 - o.0) as i64
}

/// Computes integer-grid convex hull area via Andrew's monotone chain with zero heap allocations.
fn compute_convex_hull_area(pts: &mut [(i32, i32)], hull: &mut [(i32, i32)], min_area: f32) -> f32 {
    let n = pts.len();
    if n < 3 {
        return min_area.max(1.0);
    }
    // `pts` are already ordered by non-decreasing `y`, and left-to-right `x` per row.
    let mut k = 0usize;
    for i in 0..n {
        let p = pts[i];
        while k >= 2 && cross2(hull[k - 2], hull[k - 1], p) <= 0 {
            k -= 1;
        }
        hull[k] = p;
        k += 1;
    }
    let t = k + 1;
    for i in (0..n.saturating_sub(1)).rev() {
        let p = pts[i];
        while k >= t && cross2(hull[k - 2], hull[k - 1], p) <= 0 {
            k -= 1;
        }
        hull[k] = p;
        k += 1;
    }
    let hull_len = k.saturating_sub(1);
    if hull_len < 3 {
        return min_area.max(1.0);
    }
    let mut area2: i64 = 0;
    for i in 0..hull_len {
        let a = hull[i];
        let b = hull[(i + 1) % hull_len];
        area2 += a.0 as i64 * b.1 as i64 - b.0 as i64 * a.1 as i64;
    }
    // Add 0.5 * hull_len boundary pixel correction for discrete grid cells.
    (area2.abs() as f32 * 0.5 + hull_len as f32 * 0.5).max(min_area)
}

/// Standalone hand gesture detection function with zero allocations on the hot path.
#[inline]
pub fn detect_gesture(
    detector: &mut GestureDetector,
    bgra: &[u8],
    width: usize,
    height: usize,
    face: Option<FaceRect>,
) -> GestureEvent {
    detector.detect(bgra, width, height, face)
}

/// Standalone wall-clock millisecond hand gesture detection function with zero hot-path allocations.
#[inline]
pub fn detect_gesture_with_dt(
    detector: &mut GestureDetector,
    bgra: &[u8],
    width: usize,
    height: usize,
    face: Option<FaceRect>,
    dt_ms: u32,
) -> GestureEvent {
    detector.detect_with_dt(bgra, width, height, face, dt_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_background(w: usize, h: usize) -> Vec<u8> {
        let mut bgra = vec![0u8; w * h * 4];
        for chunk in bgra.chunks_exact_mut(4) {
            chunk[0] = 50;
            chunk[1] = 50;
            chunk[2] = 50;
            chunk[3] = 255;
        }
        bgra
    }

    fn draw_skin_rect(bgra: &mut [u8], w: usize, x0: usize, x1: usize, y0: usize, y1: usize) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                let idx = (y * w + x) * 4;
                bgra[idx] = 120; // B
                bgra[idx + 1] = 150; // G
                bgra[idx + 2] = 210; // R
                bgra[idx + 3] = 255;
            }
        }
    }

    #[test]
    fn gesture_detector_empty_frame_returns_default() {
        let mut detector = GestureDetector::new();
        let ev = detector.detect(&[], 0, 0, None);
        assert_eq!(ev.gesture, HandGesture::None);
        assert!(!ev.triggered);
    }

    #[test]
    fn gesture_detector_detects_open_palm() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        // Palm rectangle at x: [120..200], y: [130..190]
        draw_skin_rect(&mut bgra, w, 120, 200, 130, 190);
        // Fingers: 4 vertical fingers at y: [70..130]
        draw_skin_rect(&mut bgra, w, 125, 135, 70, 130);
        draw_skin_rect(&mut bgra, w, 145, 155, 70, 130);
        draw_skin_rect(&mut bgra, w, 165, 175, 70, 130);
        draw_skin_rect(&mut bgra, w, 185, 195, 70, 130);

        let mut triggered_any = false;
        let mut last_event = GestureEvent::default();
        for _ in 0..8 {
            last_event = detector.detect(&bgra, w, h, None);
            if last_event.triggered {
                triggered_any = true;
            }
        }

        assert_eq!(last_event.gesture, HandGesture::OpenPalm);
        assert!(last_event.confidence >= 0.30);
        assert!(
            triggered_any,
            "Open Palm should be triggered after debounce"
        );
    }

    #[test]
    fn gesture_detector_detects_peace_v_sign() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 140, 180, 130, 180);
        draw_skin_rect(&mut bgra, w, 142, 154, 60, 130);
        draw_skin_rect(&mut bgra, w, 166, 178, 60, 130);

        let mut triggered_any = false;
        let mut last_event = GestureEvent::default();
        for _ in 0..8 {
            last_event = detector.detect(&bgra, w, h, None);
            if last_event.triggered {
                triggered_any = true;
            }
        }

        assert_eq!(last_event.gesture, HandGesture::PeaceV);
        assert!(last_event.confidence >= 0.30);
        assert!(
            triggered_any,
            "Peace gesture should be triggered after debounce"
        );
    }

    #[test]
    fn gesture_detector_detects_index_pointing_up() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 140, 180, 130, 180);
        draw_skin_rect(&mut bgra, w, 154, 166, 60, 130);

        let mut triggered_any = false;
        let mut last_event = GestureEvent::default();
        for _ in 0..8 {
            last_event = detector.detect(&bgra, w, h, None);
            if last_event.triggered {
                triggered_any = true;
            }
        }

        assert_eq!(last_event.gesture, HandGesture::IndexPoint);
        assert!(last_event.confidence >= 0.30);
        assert!(
            triggered_any,
            "Index point gesture should trigger after debounce"
        );
    }

    #[test]
    fn gesture_detector_detects_shaka_call() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 140, 180, 120, 170);
        draw_skin_rect(&mut bgra, w, 115, 139, 100, 140);
        draw_skin_rect(&mut bgra, w, 181, 205, 100, 140);

        let mut triggered_any = false;
        let mut last_event = GestureEvent::default();
        for _ in 0..8 {
            last_event = detector.detect(&bgra, w, h, None);
            if last_event.triggered {
                triggered_any = true;
            }
        }

        assert_eq!(last_event.gesture, HandGesture::ShakaCall);
        assert!(last_event.confidence >= 0.30);
        assert!(triggered_any, "Shaka gesture should trigger after debounce");
    }

    #[test]
    fn gesture_detector_detects_pinch_ok_sign() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 130, 190, 110, 170);
        for y in 128..=152 {
            for x in 148..=172 {
                let idx = (y * w + x) * 4;
                bgra[idx] = 50;
                bgra[idx + 1] = 50;
                bgra[idx + 2] = 50;
                bgra[idx + 3] = 255;
            }
        }

        let mut triggered_any = false;
        let mut last_event = GestureEvent::default();
        for _ in 0..8 {
            last_event = detector.detect(&bgra, w, h, None);
            if last_event.triggered {
                triggered_any = true;
            }
        }

        assert_eq!(last_event.gesture, HandGesture::PinchOk);
        assert!(last_event.confidence >= 0.30);
        assert!(
            triggered_any,
            "Pinch/OK gesture should trigger after debounce"
        );
    }

    #[test]
    fn gesture_detector_detects_thumbs_up() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 130, 190, 120, 175);
        draw_skin_rect(&mut bgra, w, 130, 145, 90, 120);

        let mut triggered_any = false;
        let mut last_event = GestureEvent::default();
        for _ in 0..8 {
            last_event = detector.detect(&bgra, w, h, None);
            if last_event.triggered {
                triggered_any = true;
            }
        }

        assert_eq!(last_event.gesture, HandGesture::ThumbsUp);
        assert!(last_event.confidence >= 0.30);
        assert!(triggered_any, "Thumbs Up should trigger after debounce");
    }

    #[test]
    fn gesture_detector_cooldown_prevents_rapid_fire() {
        let mut detector = GestureDetector::new();
        detector.debounce_ms = 200;
        detector.cooldown_ms = 1000;

        let (w, h) = (320, 240);
        let blank = make_background(w, h);
        let mut bgra = make_background(w, h);
        draw_skin_rect(&mut bgra, w, 140, 180, 130, 180);
        draw_skin_rect(&mut bgra, w, 154, 166, 60, 130);

        let ev1 = detector.detect_with_dt(&bgra, w, h, None, 100);
        assert!(!ev1.triggered);
        assert_eq!(ev1.event_id, 0);

        let ev2 = detector.detect_with_dt(&bgra, w, h, None, 100);
        assert!(ev2.triggered);
        assert_eq!(ev2.event_id, 1);

        // Holding past cooldown MUST NOT trigger again until user releases pose (1 pose -> 1 action).
        for _ in 0..14 {
            let ev = detector.detect_with_dt(&bgra, w, h, None, 100);
            assert!(
                !ev.triggered,
                "held pose must stay locked in WaitingForRelease"
            );
        }

        // Release pose for >= RELEASE_HOLD_MS (180 ms) to re-arm.
        for _ in 0..3 {
            let ev = detector.detect_with_dt(&blank, w, h, None, 80);
            assert!(!ev.triggered);
        }

        // Next hold triggers cleanly with incremented event_id.
        let _ = detector.detect_with_dt(&bgra, w, h, None, 100);
        let ev_again = detector.detect_with_dt(&bgra, w, h, None, 100);
        assert!(ev_again.triggered);
        assert_eq!(ev_again.event_id, 2);
    }

    #[test]
    fn gesture_detector_zero_allocation_hot_path() {
        let mut detector = GestureDetector::new();
        let (w, h) = (160, 120);
        let bgra = vec![128u8; w * h * 4];

        for _ in 0..60 {
            let _ = detector.detect(&bgra, w, h, None);
        }
        assert!(detector.queue.capacity() <= MAX_GRID_CELLS);
        assert!(detector.candidates.capacity() <= MAX_HAND_CANDIDATES);
    }

    #[test]
    fn gesture_detector_portrait_frame_does_not_overflow_grid() {
        let mut detector = GestureDetector::new();
        let (w, h) = (240, 320);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 70, 170, 225, 290);
        draw_skin_rect(&mut bgra, w, 75, 88, 175, 225);
        draw_skin_rect(&mut bgra, w, 100, 113, 175, 225);
        draw_skin_rect(&mut bgra, w, 125, 138, 175, 225);
        draw_skin_rect(&mut bgra, w, 150, 163, 175, 225);

        let mut last_event = GestureEvent::default();
        for _ in 0..8 {
            last_event = detector.detect(&bgra, w, h, None);
        }
        assert_eq!(last_event.gesture, HandGesture::OpenPalm);
        assert!(last_event.center_y > 0.5);
    }

    #[test]
    fn gesture_detector_ignores_tiny_hole_in_open_palm_for_pinch_ok() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 120, 200, 130, 190);
        draw_skin_rect(&mut bgra, w, 125, 135, 70, 130);
        draw_skin_rect(&mut bgra, w, 145, 155, 70, 130);
        draw_skin_rect(&mut bgra, w, 165, 175, 70, 130);
        draw_skin_rect(&mut bgra, w, 185, 195, 70, 130);

        for y in 158..=159 {
            for x in 158..=159 {
                let idx = (y * w + x) * 4;
                bgra[idx] = 20;
                bgra[idx + 1] = 20;
                bgra[idx + 2] = 20;
            }
        }

        let ev = detector.detect(&bgra, w, h, None);
        assert_ne!(ev.gesture, HandGesture::PinchOk);
        assert_eq!(ev.gesture, HandGesture::OpenPalm);
    }

    #[test]
    fn gesture_detector_open_concavity_does_not_false_trigger_pinch_ok() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 130, 190, 100, 114);
        draw_skin_rect(&mut bgra, w, 130, 144, 100, 175);
        draw_skin_rect(&mut bgra, w, 130, 190, 160, 175);

        let ev = detector.detect(&bgra, w, h, None);
        assert_ne!(
            ev.gesture,
            HandGesture::PinchOk,
            "open concavity connected to border must never trigger PinchOk"
        );
    }

    #[test]
    fn gesture_detector_natural_spread_peace_v_is_not_stolen_by_shaka() {
        let mut detector = GestureDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);

        draw_skin_rect(&mut bgra, w, 130, 190, 130, 175);
        draw_skin_rect(&mut bgra, w, 130, 144, 90, 130);
        draw_skin_rect(&mut bgra, w, 176, 190, 90, 130);

        let ev = detector.detect(&bgra, w, h, None);
        assert_eq!(
            ev.gesture,
            HandGesture::PeaceV,
            "natural spread V-sign (aspect ~1.4) must classify as PeaceV, not ShakaCall"
        );
    }

    #[test]
    fn gesture_detector_wall_clock_debounce_is_framerate_independent() {
        let (w, h) = (320, 240);
        let mut bgra = make_background(w, h);
        draw_skin_rect(&mut bgra, w, 140, 180, 130, 180);
        draw_skin_rect(&mut bgra, w, 154, 166, 60, 130);

        let mut det60 = GestureDetector::new();
        assert_eq!(det60.debounce_ms, 500);
        assert_eq!(det60.cooldown_ms, 1500);
        for _ in 0..30 {
            assert!(
                !det60.detect_with_dt(&bgra, w, h, None, 16).triggered,
                "60 FPS must not trigger before 500 ms"
            );
        }
        let mut triggered_60 = false;
        for _ in 0..4 {
            if det60.detect_with_dt(&bgra, w, h, None, 16).triggered {
                triggered_60 = true;
            }
        }
        assert!(triggered_60, "60 FPS must trigger once >= 500 ms elapses");

        let mut det30 = GestureDetector::new();
        for _ in 0..14 {
            assert!(
                !det30.detect_with_dt(&bgra, w, h, None, 33).triggered,
                "30 FPS must not trigger before 500 ms"
            );
        }
        let mut triggered_30 = false;
        for _ in 0..3 {
            if det30.detect_with_dt(&bgra, w, h, None, 33).triggered {
                triggered_30 = true;
            }
        }
        assert!(triggered_30, "30 FPS must trigger once >= 500 ms elapses");
    }

    #[test]
    fn gesture_detector_core_three_mode_focuses_on_three_reliable_gestures() {
        let (w, h) = (320, 240);

        let mut det = GestureDetector::with_mode(GestureMode::CoreThree);
        assert_eq!(det.mode(), GestureMode::CoreThree);
        assert_eq!(det.debounce_ms, 500);
        assert_eq!(det.cooldown_ms, 1500);

        let mut pinch_bgra = make_background(w, h);
        draw_skin_rect(&mut pinch_bgra, w, 130, 190, 110, 170);
        for y in 128..=152 {
            for x in 148..=172 {
                let idx = (y * w + x) * 4;
                pinch_bgra[idx..idx + 4].copy_from_slice(&[50, 50, 50, 255]);
            }
        }
        let ev_pinch = det.detect_with_dt(&pinch_bgra, w, h, None, 100);
        assert_eq!(ev_pinch.gesture, HandGesture::None);
        assert!(!ev_pinch.triggered);
        assert_eq!(det.active_candidate(), None);

        let mut index_bgra = make_background(w, h);
        draw_skin_rect(&mut index_bgra, w, 140, 180, 130, 180);
        draw_skin_rect(&mut index_bgra, w, 154, 166, 60, 130);
        let ev_index = det.detect_with_dt(&index_bgra, w, h, None, 100);
        assert_eq!(ev_index.gesture, HandGesture::None);

        let mut palm_bgra = make_background(w, h);
        draw_skin_rect(&mut palm_bgra, w, 120, 200, 130, 190);
        draw_skin_rect(&mut palm_bgra, w, 125, 135, 70, 130);
        draw_skin_rect(&mut palm_bgra, w, 145, 155, 70, 130);
        draw_skin_rect(&mut palm_bgra, w, 165, 175, 70, 130);
        draw_skin_rect(&mut palm_bgra, w, 185, 195, 70, 130);

        let ev_half = det.detect_with_dt(&palm_bgra, w, h, None, 250);
        assert_eq!(ev_half.gesture, HandGesture::OpenPalm);
        assert!(!ev_half.triggered);
        assert!((det.hold_progress() - 0.5).abs() < 0.05);
        assert_eq!(det.active_candidate(), Some(HandGesture::OpenPalm));

        let ev_fire = det.detect_with_dt(&palm_bgra, w, h, None, 250);
        assert_eq!(ev_fire.gesture, HandGesture::OpenPalm);
        assert!(ev_fire.triggered);
        assert_eq!(det.hold_progress(), 0.0);
        assert_eq!(det.active_candidate(), None);

        det.reset();
        let mut thumbs_bgra = make_background(w, h);
        draw_skin_rect(&mut thumbs_bgra, w, 130, 190, 120, 175);
        draw_skin_rect(&mut thumbs_bgra, w, 130, 145, 90, 120);
        let ev_thumbs = det.detect_with_dt(&thumbs_bgra, w, h, None, 500);
        assert_eq!(ev_thumbs.gesture, HandGesture::None);
        assert!(!ev_thumbs.triggered);
    }

    #[test]
    fn core_three_rejects_thumbs_up_without_remapping_to_shaka() {
        // CLASS_LABELS indexes: None=0, OpenPalm=1, PeaceV=2, IndexPoint=3,
        // ShakaCall=4, PinchOk=5, ThumbsUp=6.
        for (idx, gesture) in [
            (3usize, HandGesture::IndexPoint),
            (5usize, HandGesture::PinchOk),
            (6usize, HandGesture::ThumbsUp),
        ] {
            let mut probs = [0.01f32; N_CLASSES];
            probs[idx] = 0.9;
            let (g_core, c_core, _) = classify_from_probs(&probs, GestureMode::CoreThree);
            assert_eq!(
                (g_core, c_core),
                (HandGesture::None, 0.0),
                "{gesture:?} must be rejected in CoreThree, not remapped"
            );
            assert_eq!(
                classify_from_probs(&probs, GestureMode::AllSix).0,
                gesture,
                "{gesture:?} stays available in AllSix"
            );
        }
    }

    /* ------------------------------------------------------------------ */
    /* Procedural Realistic Benchmark: Train / Val / Unseen Holdout       */
    /* ------------------------------------------------------------------ */

    #[derive(Clone, Copy)]
    struct SampleSpec {
        label: HandGesture,
        cx: f32,
        cy: f32,
        scale_h: f32,
        rot_deg: f32,
        skin_rgb: (u8, u8, u8),
        bg_rgb: (u8, u8, u8),
        with_forearm: bool,
        with_face: bool,
        mirror_lr: bool,
        neg_kind: u8, // 0 = gesture, 1 = bare face+neck (face=None), 2 = mug/cup, 3 = wood/beige clutter
    }

    fn draw_capsule(
        bgra: &mut [u8],
        (w, h): (usize, usize),
        (x0, y0): (f32, f32),
        (x1, y1): (f32, f32),
        radius: f32,
        rgb: (u8, u8, u8),
    ) {
        let min_x = ((x0.min(x1) - radius - 1.0).floor() as isize).max(0) as usize;
        let max_x = ((x0.max(x1) + radius + 1.0).ceil() as isize).min(w as isize - 1) as usize;
        let min_y = ((y0.min(y1) - radius - 1.0).floor() as isize).max(0) as usize;
        let max_y = ((y0.max(y1) + radius + 1.0).ceil() as isize).min(h as isize - 1) as usize;

        let vx = x1 - x0;
        let vy = y1 - y0;
        let len2 = (vx * vx + vy * vy).max(1e-4);
        let r2 = radius * radius;

        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let px = x as f32 - x0;
                let py = y as f32 - y0;
                let t = ((px * vx + py * vy) / len2).clamp(0.0, 1.0);
                let cx = x0 + t * vx;
                let cy = y0 + t * vy;
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                if dx * dx + dy * dy <= r2 {
                    let idx = (y * w + x) * 4;
                    // Mild natural directional shading
                    let shade = (1.0 - 0.08 * (dx / radius.max(1.0))).clamp(0.85, 1.08);
                    bgra[idx] = (rgb.2 as f32 * shade).clamp(0.0, 255.0) as u8;
                    bgra[idx + 1] = (rgb.1 as f32 * shade).clamp(0.0, 255.0) as u8;
                    bgra[idx + 2] = (rgb.0 as f32 * shade).clamp(0.0, 255.0) as u8;
                    bgra[idx + 3] = 255;
                }
            }
        }
    }

    fn draw_ellipse(
        bgra: &mut [u8],
        (w, h): (usize, usize),
        (cx, cy): (f32, f32),
        (rx, ry): (f32, f32),
        rot_rad: f32,
        rgb: (u8, u8, u8),
    ) {
        let bound = rx.max(ry) + 2.0;
        let min_x = ((cx - bound).floor() as isize).max(0) as usize;
        let max_x = ((cx + bound).ceil() as isize).min(w as isize - 1) as usize;
        let min_y = ((cy - bound).floor() as isize).max(0) as usize;
        let max_y = ((cy + bound).ceil() as isize).min(h as isize - 1) as usize;
        let c = rot_rad.cos();
        let s = rot_rad.sin();

        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let lx = (dx * c + dy * s) / rx.max(1.0);
                let ly = (-dx * s + dy * c) / ry.max(1.0);
                if lx * lx + ly * ly <= 1.0 {
                    let idx = (y * w + x) * 4;
                    let shade = (1.0 - 0.07 * lx).clamp(0.85, 1.06);
                    bgra[idx] = (rgb.2 as f32 * shade).clamp(0.0, 255.0) as u8;
                    bgra[idx + 1] = (rgb.1 as f32 * shade).clamp(0.0, 255.0) as u8;
                    bgra[idx + 2] = (rgb.0 as f32 * shade).clamp(0.0, 255.0) as u8;
                    bgra[idx + 3] = 255;
                }
            }
        }
    }

    fn render_procedural_sample(
        spec: &SampleSpec,
        w: usize,
        h: usize,
    ) -> (Vec<u8>, Option<FaceRect>) {
        let mut bgra = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                let grad = (((x * 3 + y * 5) % 11) as i16 - 5).clamp(-5, 5);
                bgra[idx] = (spec.bg_rgb.2 as i16 + grad).clamp(0, 255) as u8;
                bgra[idx + 1] = (spec.bg_rgb.1 as i16 + grad).clamp(0, 255) as u8;
                bgra[idx + 2] = (spec.bg_rgb.0 as i16 + grad).clamp(0, 255) as u8;
                bgra[idx + 3] = 255;
            }
        }

        let face_opt = if spec.with_face {
            let fx = w as f32 * 0.50;
            let fy = h as f32 * 0.28;
            let frx = w as f32 * 0.10;
            let fry = h as f32 * 0.16;
            draw_ellipse(&mut bgra, (w, h), (fx, fy), (frx, fry), 0.0, spec.skin_rgb);
            // Neck below face
            draw_capsule(
                &mut bgra,
                (w, h),
                (fx, fy + fry * 0.7),
                (fx, fy + fry * 1.9),
                frx * 0.45,
                spec.skin_rgb,
            );
            Some(FaceRect::new(
                (fx - frx) / w as f32,
                (fy - fry) / h as f32,
                (2.0 * frx) / w as f32,
                (2.0 * fry) / h as f32,
                0.90,
            ))
        } else {
            None
        };

        let cx = spec.cx * w as f32;
        let cy = spec.cy * h as f32;
        let s = (spec.scale_h * h as f32).max(20.0);
        let rot = spec.rot_deg.to_radians();
        let mirror = if spec.mirror_lr { -1.0f32 } else { 1.0f32 };

        let xform = |lx: f32, ly: f32| -> (f32, f32) {
            let mx = lx * mirror * s;
            let my = ly * s;
            let rx = mx * rot.cos() - my * rot.sin();
            let ry = mx * rot.sin() + my * rot.cos();
            (cx + rx, cy + ry)
        };

        if spec.label == HandGesture::None {
            match spec.neg_kind {
                1 => {
                    // Hard negative: bare face + neck with face=None
                    let frx = s * 0.38;
                    let fry = s * 0.52;
                    draw_ellipse(
                        &mut bgra,
                        (w, h),
                        (cx, cy - s * 0.10),
                        (frx, fry),
                        rot * 0.4,
                        spec.skin_rgb,
                    );
                    draw_capsule(
                        &mut bgra,
                        (w, h),
                        (cx, cy + s * 0.20),
                        (cx, (cy + s * 0.95).min(h as f32 - 1.0)),
                        frx * 0.48,
                        spec.skin_rgb,
                    );
                    // Eye band shading
                    let eye_rgb = (
                        spec.skin_rgb.0.saturating_sub(45),
                        spec.skin_rgb.1.saturating_sub(38),
                        spec.skin_rgb.2.saturating_sub(32),
                    );
                    draw_ellipse(
                        &mut bgra,
                        (w, h),
                        (cx - frx * 0.35, cy - s * 0.14),
                        (frx * 0.18, fry * 0.09),
                        0.0,
                        eye_rgb,
                    );
                    draw_ellipse(
                        &mut bgra,
                        (w, h),
                        (cx + frx * 0.35, cy - s * 0.14),
                        (frx * 0.18, fry * 0.09),
                        0.0,
                        eye_rgb,
                    );
                }
                2 => {
                    // Hard negative: beige/tan mug held in frame (solid cylinder + slight handle)
                    draw_ellipse(
                        &mut bgra,
                        (w, h),
                        (cx, cy),
                        (s * 0.32, s * 0.42),
                        rot * 0.5,
                        spec.skin_rgb,
                    );
                    draw_capsule(
                        &mut bgra,
                        (w, h),
                        (cx + s * 0.30, cy - s * 0.16),
                        (cx + s * 0.36, cy + s * 0.16),
                        s * 0.08,
                        spec.skin_rgb,
                    );
                }
                _ => {
                    // Hard negative: wood/beige clutter blob / rectangular shelf edge
                    draw_ellipse(
                        &mut bgra,
                        (w, h),
                        (cx, cy),
                        (s * 0.48, s * 0.34),
                        rot,
                        spec.skin_rgb,
                    );
                }
            }
            return (bgra, face_opt);
        }

        // Palm center at (0.0, 0.16) in local coords; fingers go up (-y), forearm goes down (+y).
        let palm_rx = 0.28 * s;
        let palm_ry = 0.25 * s;
        let (px, py) = xform(0.0, 0.16);
        draw_ellipse(
            &mut bgra,
            (w, h),
            (px, py),
            (palm_rx, palm_ry),
            rot,
            spec.skin_rgb,
        );

        if spec.with_forearm {
            let p0 = xform(0.0, 0.28);
            let p1 = xform(0.0, 1.10);
            draw_capsule(&mut bgra, (w, h), p0, p1, 0.16 * s, spec.skin_rgb);
        }

        match spec.label {
            HandGesture::OpenPalm => {
                // 4 splayed fingers + lateral thumb (~20-25 deg angular separation)
                let fingers = [
                    (-0.24, 0.06, -0.50, -0.14, 0.058),
                    (-0.15, 0.00, -0.32, -0.40, 0.052),
                    (-0.04, -0.02, -0.06, -0.52, 0.054),
                    (0.08, -0.01, 0.18, -0.46, 0.052),
                    (0.19, 0.04, 0.42, -0.28, 0.048),
                ];
                for &(x0, y0, x1, y1, r) in &fingers {
                    let p0 = xform(x0, y0);
                    let p1 = xform(x1, y1);
                    draw_capsule(&mut bgra, (w, h), p0, p1, r * s, spec.skin_rgb);
                }
            }
            HandGesture::PeaceV => {
                // Two splayed V-fingers (natural spread range from narrow ~20 deg to wide ~55 deg)
                let spread = 0.16 + ((spec.scale_h * 100.0) as usize % 3) as f32 * 0.07;
                let tip_y = -0.38 - ((spec.rot_deg.abs() as usize) % 3) as f32 * 0.08;
                let p0 = xform(-0.09, 0.00);
                let p1 = xform(-spread, tip_y);
                draw_capsule(&mut bgra, (w, h), p0, p1, 0.070 * s, spec.skin_rgb);

                let q0 = xform(0.09, 0.00);
                let q1 = xform(spread, tip_y);
                draw_capsule(&mut bgra, (w, h), q0, q1, 0.070 * s, spec.skin_rgb);
            }
            HandGesture::IndexPoint => {
                // Single upright index finger
                let p0 = xform(0.0, 0.02);
                let p1 = xform(0.0, -0.58);
                draw_capsule(&mut bgra, (w, h), p0, p1, 0.075 * s, spec.skin_rgb);
            }
            HandGesture::ShakaCall => {
                // Wide thumb (-x) and pinky (+x) on opposite sides
                let p0 = xform(-0.18, 0.08);
                let p1 = xform(-0.52, -0.20);
                draw_capsule(&mut bgra, (w, h), p0, p1, 0.080 * s, spec.skin_rgb);

                let q0 = xform(0.18, 0.08);
                let q1 = xform(0.52, -0.18);
                draw_capsule(&mut bgra, (w, h), q0, q1, 0.075 * s, spec.skin_rgb);
            }
            HandGesture::PinchOk => {
                // Closed ring loop above palm with background hole inside
                let center = xform(0.0, -0.12);
                let ring_r = 0.28 * s;
                let hole_r = 0.14 * s;
                draw_ellipse(
                    &mut bgra,
                    (w, h),
                    center,
                    (ring_r, ring_r),
                    rot,
                    spec.skin_rgb,
                );
                draw_ellipse(
                    &mut bgra,
                    (w, h),
                    center,
                    (hole_r, hole_r),
                    rot,
                    spec.bg_rgb,
                );
            }
            HandGesture::ThumbsUp => {
                // Compact fist + strong lateral thumb upward-sideways
                let p0 = xform(-0.18, 0.08);
                let p1 = xform(-0.34, -0.34);
                draw_capsule(&mut bgra, (w, h), p0, p1, 0.082 * s, spec.skin_rgb);
            }
            HandGesture::None => {}
        }

        (bgra, face_opt)
    }

    fn build_stratified_splits() -> (Vec<SampleSpec>, Vec<SampleSpec>, Vec<SampleSpec>) {
        let skins = [
            (215, 180, 165), // cool fair
            (210, 150, 120), // warm medium
            (185, 135, 100), // olive
            (145, 95, 68),   // brown
            (105, 68, 48),   // deep
        ];
        let bgs = [(45, 55, 70), (70, 95, 130), (35, 42, 48), (90, 100, 110)];
        let gestures = [
            HandGesture::OpenPalm,
            HandGesture::PeaceV,
            HandGesture::IndexPoint,
            HandGesture::ShakaCall,
            HandGesture::PinchOk,
            HandGesture::ThumbsUp,
        ];

        let mut train = Vec::new();
        let mut val = Vec::new();
        let mut holdout = Vec::new();

        // 12 train + 5 val + 5 holdout per gesture class = 132 positive samples
        let train_rots = [
            -28.0, -20.0, -12.0, -5.0, 0.0, 5.0, 12.0, 20.0, 28.0, -16.0, 16.0, 0.0,
        ];
        let train_scales = [
            0.14, 0.18, 0.22, 0.26, 0.30, 0.34, 0.38, 0.40, 0.20, 0.28, 0.32, 0.24,
        ];
        for &g in &gestures {
            for i in 0..12 {
                let with_face = i % 3 != 2;
                let cx = if with_face {
                    if i % 2 == 0 {
                        0.22
                    } else {
                        0.78
                    }
                } else {
                    0.50 + ((i % 3) as f32 - 1.0) * 0.14
                };
                train.push(SampleSpec {
                    label: g,
                    cx,
                    cy: 0.56,
                    scale_h: train_scales[i],
                    rot_deg: train_rots[i],
                    skin_rgb: skins[i % skins.len()],
                    bg_rgb: bgs[i % bgs.len()],
                    with_forearm: i % 2 == 0,
                    with_face,
                    mirror_lr: i % 2 == 1,
                    neg_kind: 0,
                });
            }

            let val_rots = [-25.0, -9.0, 3.0, 14.0, 26.0];
            let val_scales = [0.16, 0.23, 0.29, 0.35, 0.41];
            for i in 0..5 {
                let with_face = i % 2 == 0;
                val.push(SampleSpec {
                    label: g,
                    cx: if with_face { 0.24 } else { 0.54 },
                    cy: 0.54,
                    scale_h: val_scales[i],
                    rot_deg: val_rots[i],
                    skin_rgb: skins[(i + 1) % skins.len()],
                    bg_rgb: bgs[(i + 2) % bgs.len()],
                    with_forearm: i % 2 == 1,
                    with_face,
                    mirror_lr: i % 2 == 0,
                    neg_kind: 0,
                });
            }

            let hold_rots = [-30.0, -15.0, -2.0, 18.0, 30.0];
            let hold_scales = [0.15, 0.21, 0.27, 0.33, 0.42];
            for i in 0..5 {
                let with_face = i % 2 == 1;
                holdout.push(SampleSpec {
                    label: g,
                    cx: if with_face { 0.76 } else { 0.46 },
                    cy: 0.55,
                    scale_h: hold_scales[i],
                    rot_deg: hold_rots[i],
                    skin_rgb: skins[(i + 2) % skins.len()],
                    bg_rgb: bgs[(i + 1) % bgs.len()],
                    with_forearm: i % 2 == 0,
                    with_face,
                    mirror_lr: i % 2 == 1,
                    neg_kind: 0,
                });
            }
        }

        // Hard negatives: 14 train + 6 val + 6 holdout = 26 hard negatives (Total = 158 samples >= 90)
        for i in 0..14 {
            let neg_kind = (i % 3) as u8 + 1;
            train.push(SampleSpec {
                label: HandGesture::None,
                cx: if neg_kind == 1 {
                    0.50
                } else {
                    0.26 + (i % 3) as f32 * 0.22
                },
                cy: if neg_kind == 1 { 0.34 } else { 0.55 },
                scale_h: 0.22 + (i % 4) as f32 * 0.05,
                rot_deg: ((i % 5) as f32 - 2.0) * 10.0,
                skin_rgb: skins[i % skins.len()],
                bg_rgb: bgs[i % bgs.len()],
                with_forearm: false,
                with_face: false,
                mirror_lr: i % 2 == 1,
                neg_kind,
            });
        }
        for i in 0..6 {
            let neg_kind = (i % 3) as u8 + 1;
            val.push(SampleSpec {
                label: HandGesture::None,
                cx: if neg_kind == 1 {
                    0.49
                } else {
                    0.30 + (i % 3) as f32 * 0.20
                },
                cy: if neg_kind == 1 { 0.33 } else { 0.56 },
                scale_h: 0.24 + (i % 3) as f32 * 0.06,
                rot_deg: ((i % 4) as f32 - 1.5) * 12.0,
                skin_rgb: skins[(i + 1) % skins.len()],
                bg_rgb: bgs[(i + 2) % bgs.len()],
                with_forearm: false,
                with_face: false,
                mirror_lr: i % 2 == 0,
                neg_kind,
            });
        }
        for i in 0..6 {
            let neg_kind = (i % 3) as u8 + 1;
            holdout.push(SampleSpec {
                label: HandGesture::None,
                cx: if neg_kind == 1 {
                    0.51
                } else {
                    0.28 + (i % 3) as f32 * 0.22
                },
                cy: if neg_kind == 1 { 0.35 } else { 0.54 },
                scale_h: 0.21 + (i % 3) as f32 * 0.07,
                rot_deg: ((i % 5) as f32 - 2.0) * 11.0,
                skin_rgb: skins[(i + 3) % skins.len()],
                bg_rgb: bgs[(i + 1) % bgs.len()],
                with_forearm: false,
                with_face: false,
                mirror_lr: i % 2 == 1,
                neg_kind,
            });
        }

        (train, val, holdout)
    }

    fn extract_sample_features(
        det: &mut GestureDetector,
        spec: &SampleSpec,
    ) -> Option<([f32; N_FEATURES], bool)> {
        let (w, h) = (320usize, 240usize);
        let (bgra, face) = render_procedural_sample(spec, w, h);
        // Run segmentation + blob extraction via detect_with_dt internals
        let _ = det.detect_with_dt(&bgra, w, h, face, 16);
        let grid_w = MAX_GRID_W;
        let grid_h = (h * MAX_GRID_W) / w;
        let cand = det
            .candidates
            .iter()
            .max_by_key(|c| c.pixel_count)
            .copied()?;
        let (feats, _, _, portrait_head_likely) =
            det.extract_hand_features(cand, grid_w, grid_h, face.is_none())?;
        Some((feats, portrait_head_likely))
    }

    #[test]
    #[ignore = "offline calibration helper: run with --ignored --nocapture to emit L2 weights"]
    fn calibrate_l2_classifier_weights_from_train_split() {
        let (train, val, holdout) = build_stratified_splits();
        let mut det = GestureDetector::new();

        let mut x_train = Vec::new();
        let mut y_train = Vec::new();
        for s in &train {
            if let Some((f, guard)) = extract_sample_features(&mut det, s) {
                if !(guard && s.label == HandGesture::None) {
                    let cls = CLASS_LABELS.iter().position(|&c| c == s.label).unwrap();
                    x_train.push(f);
                    y_train.push(cls);
                }
            }
        }

        let n = x_train.len() as f32;
        let mut mean = [0.0f32; N_FEATURES];
        let mut std = [0.0f32; N_FEATURES];
        for f in &x_train {
            for j in 0..N_FEATURES {
                mean[j] += f[j] / n;
            }
        }
        for f in &x_train {
            for j in 0..N_FEATURES {
                let d = f[j] - mean[j];
                std[j] += d * d / n;
            }
        }
        for j in 0..N_FEATURES {
            std[j] = std[j].sqrt().max(0.05);
        }

        let mut weights = [[0.0f32; N_FEATURES]; N_CLASSES];
        let mut bias = [0.0f32; N_CLASSES];
        let lr = 0.25f32;
        let l2 = 0.025f32;

        for _epoch in 0..1200 {
            let mut gw = [[0.0f32; N_FEATURES]; N_CLASSES];
            let mut gb = [0.0f32; N_CLASSES];

            for (idx, f) in x_train.iter().enumerate() {
                let y = y_train[idx];
                let mut x_s = [0.0f32; N_FEATURES];
                for j in 0..N_FEATURES {
                    x_s[j] = (f[j] - mean[j]) / std[j];
                }
                let mut logits = [0.0f32; N_CLASSES];
                let mut max_l = f32::NEG_INFINITY;
                for c in 0..N_CLASSES {
                    let mut s = bias[c];
                    for j in 0..N_FEATURES {
                        s += weights[c][j] * x_s[j];
                    }
                    logits[c] = s;
                    max_l = max_l.max(s);
                }
                let mut probs = [0.0f32; N_CLASSES];
                let mut sum_e = 0.0f32;
                for c in 0..N_CLASSES {
                    probs[c] = (logits[c] - max_l).exp();
                    sum_e += probs[c];
                }
                for c in 0..N_CLASSES {
                    let target = if c == y { 1.0 } else { 0.0 };
                    let err = probs[c] / sum_e - target;
                    gb[c] += err / n;
                    for j in 0..N_FEATURES {
                        gw[c][j] += err * x_s[j] / n;
                    }
                }
            }

            for c in 0..N_CLASSES {
                bias[c] -= lr * gb[c];
                for j in 0..N_FEATURES {
                    weights[c][j] -= lr * (gw[c][j] + l2 * weights[c][j]);
                }
            }
        }

        println!("const FEAT_MEAN: [f32; N_FEATURES] = {mean:?};");
        println!("const FEAT_STD: [f32; N_FEATURES] = {std:?};");
        println!("const CLF_BIAS: [f32; N_CLASSES] = {bias:?};");
        println!("const CLF_WEIGHTS: [[f32; N_FEATURES]; N_CLASSES] = {weights:?};");
        let _ = (val, holdout);
    }

    fn eval_macro_f1(samples: &[SampleSpec], mode: GestureMode) -> (f32, f32) {
        let active_classes: &[HandGesture] = match mode {
            GestureMode::CoreThree => &[
                HandGesture::OpenPalm,
                HandGesture::PeaceV,
                HandGesture::ShakaCall,
            ],
            GestureMode::AllSix => &[
                HandGesture::OpenPalm,
                HandGesture::PeaceV,
                HandGesture::IndexPoint,
                HandGesture::ShakaCall,
                HandGesture::PinchOk,
                HandGesture::ThumbsUp,
            ],
        };

        let mut tp = [0usize; 6];
        let mut fp = [0usize; 6];
        let mut fn_cnt = [0usize; 6];
        let mut neg_total = 0usize;
        let mut neg_fp = 0usize;

        let (w, h) = (320usize, 240usize);
        let mut det = GestureDetector::with_mode(mode);

        for s in samples {
            let expected = match (mode, s.label) {
                (
                    GestureMode::CoreThree,
                    HandGesture::IndexPoint | HandGesture::PinchOk | HandGesture::ThumbsUp,
                ) => continue,
                (_, g) => g,
            };

            let (bgra, face) = render_procedural_sample(s, w, h);
            det.reset();
            let pred = det.detect_with_dt(&bgra, w, h, face, 16).gesture;

            if expected == HandGesture::None {
                neg_total += 1;
                if pred != HandGesture::None {
                    neg_fp += 1;
                }
            } else {
                let exp_i = active_classes.iter().position(|&c| c == expected).unwrap();
                if pred == expected {
                    tp[exp_i] += 1;
                } else {
                    fn_cnt[exp_i] += 1;
                }
            }

            if pred != HandGesture::None && pred != expected {
                if let Some(pred_i) = active_classes.iter().position(|&c| c == pred) {
                    fp[pred_i] += 1;
                }
            }
        }

        let mut f1_sum = 0.0f32;
        for i in 0..active_classes.len() {
            let denom = 2 * tp[i] + fp[i] + fn_cnt[i];
            let f1 = if denom > 0 {
                (2 * tp[i]) as f32 / denom as f32
            } else {
                0.0
            };
            f1_sum += f1;
        }
        let macro_f1 = f1_sum / active_classes.len() as f32;
        let neg_fpr = if neg_total > 0 {
            neg_fp as f32 / neg_total as f32
        } else {
            0.0
        };
        (macro_f1, neg_fpr)
    }

    #[test]
    fn gesture_classifier_stratified_train_val_holdout_benchmark() {
        let (train, val, holdout) = build_stratified_splits();
        let total_samples = train.len() + val.len() + holdout.len();
        assert!(
            total_samples >= 90,
            "benchmark requires >= 90 samples, got {total_samples}"
        );

        let (f1_train_c3, fpr_train_c3) = eval_macro_f1(&train, GestureMode::CoreThree);
        let (f1_val_c3, fpr_val_c3) = eval_macro_f1(&val, GestureMode::CoreThree);
        let (f1_hold_c3, fpr_hold_c3) = eval_macro_f1(&holdout, GestureMode::CoreThree);

        let (f1_train_a6, fpr_train_a6) = eval_macro_f1(&train, GestureMode::AllSix);
        let (f1_val_a6, fpr_val_a6) = eval_macro_f1(&val, GestureMode::AllSix);
        let (f1_hold_a6, fpr_hold_a6) = eval_macro_f1(&holdout, GestureMode::AllSix);

        eprintln!(
            "CoreThree: F1_train={f1_train_c3:.4}, F1_val={f1_val_c3:.4}, F1_holdout={f1_hold_c3:.4}, neg_FPR=({fpr_train_c3:.3}, {fpr_val_c3:.3}, {fpr_hold_c3:.3})"
        );
        eprintln!(
            "AllSix:    F1_train={f1_train_a6:.4}, F1_val={f1_val_a6:.4}, F1_holdout={f1_hold_a6:.4}, neg_FPR=({fpr_train_a6:.3}, {fpr_val_a6:.3}, {fpr_hold_a6:.3})"
        );

        assert!(
            f1_train_c3 >= 0.90,
            "CoreThree F1_train {f1_train_c3:.4} < 0.90 (underfitting)"
        );
        assert!(
            (f1_val_c3 - f1_train_c3).abs() <= 0.05,
            "CoreThree |F1_val - F1_train| = {:.4} > 0.05 (overfitting)",
            (f1_val_c3 - f1_train_c3).abs()
        );
        assert!(
            f1_hold_c3 >= 0.88,
            "CoreThree F1_holdout {f1_hold_c3:.4} < 0.88"
        );
        assert!(
            fpr_train_c3 < 0.05 && fpr_val_c3 < 0.05 && fpr_hold_c3 < 0.05,
            "CoreThree hard-negative FPR >= 5%: ({fpr_train_c3:.3}, {fpr_val_c3:.3}, {fpr_hold_c3:.3})"
        );

        assert!(
            f1_train_a6 >= 0.90,
            "AllSix F1_train {f1_train_a6:.4} < 0.90 (underfitting)"
        );
        assert!(
            (f1_val_a6 - f1_train_a6).abs() <= 0.05,
            "AllSix |F1_val - F1_train| = {:.4} > 0.05 (overfitting)",
            (f1_val_a6 - f1_train_a6).abs()
        );
        assert!(
            f1_hold_a6 >= 0.88,
            "AllSix F1_holdout {f1_hold_a6:.4} < 0.88"
        );
        assert!(
            fpr_train_a6 < 0.05 && fpr_val_a6 < 0.05 && fpr_hold_a6 < 0.05,
            "AllSix hard-negative FPR >= 5%: ({fpr_train_a6:.3}, {fpr_val_a6:.3}, {fpr_hold_a6:.3})"
        );
    }

    #[test]
    fn gesture_prototype_bank_supports_personal_calibration_negative_rejection_and_reset() {
        let mut bank = GesturePrototypeBank::new();
        assert_eq!(bank.total_count(), 0);
        assert_eq!(bank.core_three_counts(), [0, 0, 0]);

        let shaka_sample = [
            1.28, 0.48, 0.72, 0.34, 0.40, 0.88, 0.45, 0.25, 0.30, 0.35, 0.70, 0.90, 1.50, 0.35,
            0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
        ];
        assert!(bank.add_sample(HandGesture::ShakaCall, &shaka_sample));
        assert!(!bank.add_sample(HandGesture::None, &shaka_sample));
        assert_eq!(bank.core_three_counts(), [0, 0, 1]);

        let (matched, sim) = bank
            .classify(&shaka_sample, GestureMode::CoreThree)
            .expect("calibrated personal Shaka sample must match");
        assert_eq!(matched, HandGesture::ShakaCall);
        assert!(sim > 0.99);

        // Hard-negative clutter vector points away from calibrated gesture.
        let clutter_sample = [
            1.05, 0.92, 0.98, 0.45, 0.0, 0.20, 0.0, 0.0, 0.0, 0.90, -0.5, -0.5, 0.2, 0.1, 0.0, 0.0,
            1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ];
        assert!(
            bank.classify(&clutter_sample, GestureMode::CoreThree)
                .is_none(),
            "unrelated clutter vector must be rejected by cosine gate"
        );

        // CoreThree mode ignores IndexPoint prototypes even if calibrated for AllSix.
        let index_sample = [
            1.95, 0.40, 0.68, 0.24, 0.20, 1.15, 0.05, 0.0, 0.0, 0.20, 1.50, -0.2, 0.65, 0.72, 0.0,
            0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
        ];
        assert!(bank.add_sample(HandGesture::IndexPoint, &index_sample));
        assert!(
            bank.classify(&index_sample, GestureMode::CoreThree)
                .is_none(),
            "CoreThree mode must ignore AllSix-only prototypes"
        );
        assert_eq!(
            bank.classify(&index_sample, GestureMode::AllSix)
                .map(|r| r.0),
            Some(HandGesture::IndexPoint)
        );

        // Enforce MAX_GESTURE_PROTOTYPES bound and reset cleanly.
        for _ in 0..(MAX_GESTURE_PROTOTYPES + 10) {
            bank.add_sample(HandGesture::OpenPalm, &FEAT_MEAN);
        }
        assert!(bank.total_count() <= MAX_GESTURE_PROTOTYPES);
        bank.clear_gesture(HandGesture::OpenPalm);
        assert_eq!(bank.count_for(HandGesture::OpenPalm), 0);
        bank.clear();
        assert_eq!(bank.total_count(), 0);
    }
}
