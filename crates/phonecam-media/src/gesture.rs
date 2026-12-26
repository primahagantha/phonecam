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
    AllSix,
    /// High-reliability 3-gesture mode (OpenPalm, PeaceV, ShakaCall).
    CoreThree,
    /// Six learned poses plus four geometric poses on the landmark backend.
    #[default]
    StudioTen,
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
    Fist,
    Three,
    Horns,
    Love,
}

// Strict extension/curl dead zone. Never infer additional classes from the
// six-class silhouette model or from incomplete hand landmarks.
fn extra_pose(hand: &HandKeypoints, f: &[f32; KP_FEATURES]) -> Option<HandGesture> {
    if !(0.86..=1.).contains(&hand.confidence)
        || !(0.1..=10.).contains(&hand.img_aspect)
        || !hand
            .lm_img_norm
            .iter()
            .flatten()
            .all(|v| (0.0..=1.).contains(v))
        || !f.iter().all(|x| x.is_finite())
    {
        return None;
    }
    let p = hand.lm_img_norm;
    let palm = ((p[9][0] - p[0][0]) * hand.img_aspect).hypot(p[9][1] - p[0][1]);
    if palm < 0.035 {
        return None;
    }
    let mut mask = 0;
    for j in 0..4 {
        let k = j * 4;
        if f[k + 2] > 1.14 && f[k + 1] < 0.25 && f[k] < 0.25 {
            mask |= 1 << j;
        } else if f[k + 2] > 0.92 || f[k + 1] < 0.4 {
            return None;
        }
    }
    let tucked = f[19] < 0.82 && f[18] < 0.56;
    match mask {
        0 if tucked && crate::ml_vision::closed_fist(std::slice::from_ref(hand)) => {
            Some(HandGesture::Fist)
        }
        7 if tucked => Some(HandGesture::Three),
        9 if tucked => Some(HandGesture::Horns),
        9 if f[18] > 0.62 && f[19] > 0.88 && f[16] < 0.3 => Some(HandGesture::Love),
        _ => None,
    }
}

impl HandGesture {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Fist => "Fist",
            Self::Three => "Three",
            Self::Horns => "Horns",
            Self::Love => "Love",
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

/// Single L2-normalized standardized 34-D keypoint prototype for ONNX HandPose calibration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GestureKpPrototypeEntry {
    pub gesture: HandGesture,
    #[serde(with = "kp_array_serde")]
    pub feature_l2: [f32; KP_FEATURES],
}

mod kp_array_serde {
    use super::KP_FEATURES;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(val: &[f32; KP_FEATURES], s: S) -> Result<S::Ok, S::Error> {
        val.as_slice().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[f32; KP_FEATURES], D::Error> {
        let v = Vec::<f32>::deserialize(d)?;
        if v.len() != KP_FEATURES {
            return Err(serde::de::Error::invalid_length(v.len(), &"34 floats"));
        }
        let mut out = [0.0f32; KP_FEATURES];
        out.copy_from_slice(&v);
        Ok(out)
    }
}

/// Bounded bank of user-recorded personal gesture prototypes (empty/off by default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GesturePrototypeBank {
    #[serde(default = "default_prototype_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<GesturePrototypeEntry>,
    /// Optional 34-D keypoint prototypes for the ONNX HandPose path (backward-compatible).
    #[serde(default)]
    pub kp_entries: Vec<GestureKpPrototypeEntry>,
}

fn default_prototype_version() -> u32 {
    1
}

impl Default for GesturePrototypeBank {
    fn default() -> Self {
        Self {
            version: default_prototype_version(),
            entries: Vec::new(),
            kp_entries: Vec::new(),
        }
    }
}

/// Standardizes raw 34-D keypoint features and returns an L2-normalized unit vector.
pub fn standardize_and_l2_normalize_kp(feats: &[f32; KP_FEATURES]) -> Option<[f32; KP_FEATURES]> {
    let mut norm_vec = [0.0f32; KP_FEATURES];
    let mut norm_sq = 0.0f32;
    for j in 0..KP_FEATURES {
        let z = (feats[j] - KP_MEAN[j]) / KP_STD[j].max(1e-4);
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
        self.entries.len() + self.kp_entries.len()
    }

    pub fn count_for(&self, gesture: HandGesture) -> usize {
        self.entries.iter().filter(|e| e.gesture == gesture).count()
            + self
                .kp_entries
                .iter()
                .filter(|e| e.gesture == gesture)
                .count()
    }

    /// Returns calibrated prototype counts for the 3 CoreThree poses `[OpenPalm, PeaceV, ShakaCall]`.
    pub fn active_counts(&self, keypoints: bool) -> [u16; 3] {
        [
            HandGesture::OpenPalm,
            HandGesture::PeaceV,
            HandGesture::ShakaCall,
        ]
        .map(|pose| {
            let count = if keypoints {
                self.kp_entries.iter().filter(|s| s.gesture == pose).count()
            } else {
                self.entries.iter().filter(|s| s.gesture == pose).count()
            };
            count.min(u16::MAX as usize) as u16
        })
    }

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
        self.kp_entries.clear();
    }

    pub fn clear_gesture(&mut self, gesture: HandGesture) {
        self.entries.retain(|e| e.gesture != gesture);
        self.kp_entries.retain(|e| e.gesture != gesture);
    }

    /// Records a normalized 34-D keypoint prototype sample for `gesture`, evicting oldest when full.
    pub fn add_kp_sample(&mut self, gesture: HandGesture, raw_feats: &[f32; KP_FEATURES]) -> bool {
        if gesture == HandGesture::None {
            return false;
        }
        let Some(feature_l2) = standardize_and_l2_normalize_kp(raw_feats) else {
            return false;
        };
        if self.kp_entries.len() >= MAX_GESTURE_PROTOTYPES {
            if let Some(pos) = self.kp_entries.iter().position(|e| e.gesture == gesture) {
                self.kp_entries.remove(pos);
            } else {
                self.kp_entries.remove(0);
            }
        }
        self.kp_entries.push(GestureKpPrototypeEntry {
            gesture,
            feature_l2,
        });
        true
    }

    /// Zero-allocation cosine matching over calibrated 34-D keypoint prototypes permitted by `mode`.
    pub fn classify_kp(
        &self,
        raw_feats: &[f32; KP_FEATURES],
        mode: GestureMode,
    ) -> Option<(HandGesture, f32)> {
        if self.kp_entries.is_empty() {
            return None;
        }
        let sample = standardize_and_l2_normalize_kp(raw_feats)?;
        let mut class_best = [-1.0f32; N_CLASSES];
        let mut class_seen = [false; N_CLASSES];

        for entry in &self.kp_entries {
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
            for j in 0..KP_FEATURES {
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

/// 21-keypoint hand landmark observation produced by MediaPipe HandPose estimation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HandKeypoints {
    /// 21 keypoints `(x, y, z)` in `224x224` upright hand-crop coordinates.
    pub lm_crop: [[f32; 3]; 21],
    /// 21 keypoints `(x, y)` in normalized `[0.0, 1.0]` upright image coordinates.
    pub lm_img_norm: [[f32; 2]; 21],
    /// Aspect ratio `width / height` of the upright image (preserves screen-space angles).
    pub img_aspect: f32,
    /// 21 metric 3D world keypoints `(x, y, z)` relative to hand center.
    pub lm_world: [[f32; 3]; 21],
    /// HandPose confidence `[0.0, 1.0]`.
    pub confidence: f32,
    /// Handedness probability from HandPose `outputs[2]` (`0.0` = left, `1.0` = right, `0.5` = unknown).
    pub handedness: f32,
}

const KP_FEATURES: usize = 34;
const KP_HIDDEN: usize = 48;
const KP_SCORE_THRESHOLD_ALL_SIX: f32 = 0.55;
const KP_SCORE_THRESHOLD_CORE_THREE: f32 = 0.58;
const KP_MARGIN_THRESHOLD_ALL_SIX: f32 = 0.15;
const KP_MARGIN_THRESHOLD_CORE_THREE: f32 = 0.16;

#[allow(clippy::excessive_precision)]
const KP_MEAN: [f32; KP_FEATURES] = [
    0.2101720, 0.3932575, 1.1422998, 0.9393438, 0.2576713, 0.4817483, 1.0771242, 0.8202280,
    0.3027656, 0.5600094, 0.9780970, 0.6686211, 0.2764462, 0.4964812, 1.0437158, 0.6588761,
    0.2512088, 0.3045968, 0.6146260, 0.6883554, 0.9389890, 0.8363728, 0.8742912, 0.5594081,
    0.3906823, 0.4610856, 1.0497752, -0.7031302, 0.5369240, -0.2515025, 0.4280013, 0.9163267,
    1.2323490, 1.1591353,
];
#[allow(clippy::excessive_precision)]
const KP_STD: [f32; KP_FEATURES] = [
    0.1520690, 0.2754658, 0.2480852, 0.2624339, 0.1580163, 0.2976792, 0.3147325, 0.3515752,
    0.1537056, 0.3068193, 0.3233931, 0.3256929, 0.1640343, 0.3231281, 0.3071179, 0.2690118,
    0.1406168, 0.1744543, 0.1822764, 0.2513280, 0.3499577, 0.2878488, 0.3636668, 0.3952734,
    0.3031741, 0.3120042, 0.5232778, 0.3948003, 0.2478980, 0.8067681, 0.3204474, 0.3916891,
    0.3341942, 0.5303065,
];
#[allow(clippy::excessive_precision)]
const KP_W1: [[f32; KP_HIDDEN]; KP_FEATURES] = [
    [
        0.0310279, -0.2082184, 0.1451565, 0.1718369, -0.4757699, -0.2910655, 0.0262514, -0.0731665,
        0.0165781, -0.1465522, 0.1111277, 0.1308441, 0.0301491, 0.1956677, 0.1008033, -0.1698528,
        0.1110916, -0.1712056, 0.1211771, 0.0768415, -0.0809516, -0.1679079, 0.2033791, -0.0203644,
        -0.0930130, -0.0528469, 0.1206195, -0.0234445, 0.0755929, 0.0850883, 0.5037971, -0.0601709,
        -0.0604027, -0.1504513, 0.1131349, 0.2648688, 0.0569150, -0.1899310, -0.1333237, 0.1439246,
        0.2651892, 0.1186064, -0.1368022, 0.0529488, -0.0649593, -0.0274061, 0.2027431, 0.0197085,
    ],
    [
        0.1162431, 0.0065504, 0.0518228, 0.1375296, -0.3632260, -0.1015060, -0.0787021, -0.1452950,
        -0.0176094, 0.3083247, -0.2408282, 0.1650094, -0.3051303, -0.0921016, 0.0399264, 0.1134548,
        0.1847090, 0.1978073, -0.1361614, 0.0167862, 0.1013435, -0.0666445, -0.2990256, -0.2038927,
        -0.1909156, 0.0990940, 0.0395914, 0.0581112, -0.1008615, 0.0116765, 0.1761779, -0.0299795,
        0.1268662, -0.1285772, -0.0633664, -0.0296882, -0.1497567, 0.0745419, -0.0569972,
        0.0305332, 0.2266658, 0.0988023, 0.1065220, -0.0232256, -0.1649491, -0.0905819, -0.2804912,
        -0.3189168,
    ],
    [
        -0.2526596, -0.2100512, 0.0920589, -0.1976848, -0.0058959, 0.2807012, -0.0567602,
        0.1510520, -0.2235685, -0.0527199, -0.1219273, -0.0382688, 0.1459882, -0.3051123,
        0.0806382, 0.0450816, -0.1405141, -0.3288849, 0.0731038, -0.2035081, 0.1211959, 0.0198603,
        0.3577051, -0.0576505, -0.2041937, 0.0369550, 0.0317764, 0.3527729, 0.1763787, 0.0796579,
        0.2400495, -0.2468930, -0.1646463, -0.1851229, -0.0656877, -0.3125576, 0.0538107,
        -0.0313896, -0.3335981, -0.2164909, -0.0467048, 0.1523060, 0.4145828, 0.5806928, 0.1682294,
        -0.1149203, -0.4778419, 0.0659387,
    ],
    [
        -0.1266471, -0.1094630, -0.1043095, -0.0168862, 0.2178736, 0.0448122, -0.0419657,
        -0.1749179, -0.3605003, -0.1158733, 0.0447917, 0.3581162, 0.0055878, 0.2143423, -0.0872292,
        -0.2473271, -0.2185535, -0.1592979, 0.4945718, -0.2606896, 0.2268202, -0.1697097,
        0.2358010, 0.0567246, -0.0268993, -0.0080834, -0.1542336, 0.1216132, -0.0628323,
        -0.2172088, -0.3412946, 0.0232984, 0.2677881, 0.0136594, -0.0496588, -0.0022173, 0.2166774,
        0.0213295, -0.1355059, 0.2185985, 0.0028574, 0.2896805, 0.0804787, -0.2383359, -0.2228359,
        0.3798165, 0.2767569, 0.0082510,
    ],
    [
        -0.1498913, 0.1891727, -0.2692133, -0.2581827, 0.1293210, -0.0739902, -0.0091056,
        -0.0037260, 0.0581679, 0.2367499, 0.0662051, 0.2051226, -0.4134232, -0.0268238, -0.2032795,
        -0.2774023, -0.2001604, -0.1143510, 0.2889935, -0.2307916, -0.0341993, -0.1264353,
        -0.0172262, 0.2521919, 0.1271610, 0.2486325, -0.0289565, -0.1820868, -0.0109776, 0.1628793,
        -0.0050989, -0.2386819, 0.0350561, 0.0961094, 0.4368882, 0.4332651, -0.1552857, -0.0495137,
        -0.2655001, -0.1262699, 0.0616425, 0.1803597, -0.1400943, -0.1563175, -0.4496210,
        -0.0933239, -0.2655849, -0.0544729,
    ],
    [
        -0.2129605, -0.0981519, -0.3946711, -0.3175595, 0.4703353, -0.2786700, -0.2004088,
        0.3620083, 0.6041142, -0.2572653, -0.0673798, 0.1330756, 0.3616984, -0.1823629, -0.0962141,
        0.1213406, 0.0689351, -0.0790959, 0.0130649, -0.1826669, -0.1363141, -0.0802539, 0.0677163,
        -0.0419861, 0.1041525, 0.1626381, 0.0196527, 0.0556015, 0.0133905, 0.0565417, -0.1985566,
        0.0632733, -0.0017479, 0.4517678, 0.3173185, 0.1539149, -0.1534689, -0.2020688, 0.2798235,
        0.0549039, 0.1189214, -0.3920704, 0.1423357, 0.0516407, -0.2120016, -0.1549211, 0.0546362,
        0.0102943,
    ],
    [
        -0.0178243, 0.0363231, 0.0076177, 0.0514279, 0.2110173, -0.4829780, -0.0514701, 0.0320266,
        0.0166523, -0.0487419, -0.3552299, -0.0000028, 0.3144439, -0.3209541, 0.2251669,
        -0.0343210, 0.0163196, -0.2024485, -0.1031196, 0.1678722, 0.2267871, 0.3577588, 0.2048068,
        0.0178339, 0.3258872, 0.1235381, 0.1704365, -0.0486301, 0.0131219, -0.1914926, 0.2461011,
        -0.2284683, 0.1429816, -0.0807206, 0.2195662, 0.0687307, 0.3843536, 0.1136271, -0.3671729,
        -0.0066353, -0.2407186, -0.0560327, 0.3441575, 0.1678190, -0.1497041, -0.1340522,
        -0.0012592, -0.2421846,
    ],
    [
        -0.0597974, 0.1197924, 0.2854486, 0.1797994, -0.5328181, 0.0603176, 0.0001680, 0.0827715,
        0.2984593, -0.3878784, -0.1400841, 0.0422022, -0.3209583, 0.2846584, 0.1281410, 0.1833779,
        -0.0972052, 0.1936759, 0.1725675, -0.0232045, 0.1417220, 0.0664015, -0.1962644, -0.0871757,
        -0.0449930, 0.0885337, 0.1874449, -0.1995340, -0.0275920, 0.2272911, -0.1377974,
        -0.1463362, 0.0348503, 0.1121436, -0.0053078, 0.1782908, 0.1986463, 0.1218347, 0.0474126,
        0.4834099, -0.0535653, -0.3352111, 0.3581346, -0.0603867, 0.0183355, 0.3179736, -0.3122536,
        -0.2453539,
    ],
    [
        -0.3963344, -0.2259193, 0.0641489, 0.0283124, 0.0389013, -0.3561260, -0.4820933, 0.0606930,
        -0.0648253, 0.0702837, 0.1411174, 0.0720282, 0.1746849, 0.0142891, 0.1201043, -0.1218593,
        -0.0960514, -0.0085897, 0.2036348, -0.0034948, 0.0484251, -0.1270018, -0.0071217,
        0.2252630, -0.3695307, -0.2947161, -0.3113398, -0.5093752, -0.0802138, 0.2197184,
        -0.1681281, 0.0026788, 0.2242255, 0.2729893, -0.0506730, 0.2826894, -0.0295541, -0.2147891,
        -0.1143044, -0.2939225, -0.1899220, -0.0368076, 0.2443325, 0.3955121, -0.2980464,
        0.0796731, -0.1977326, 0.1276131,
    ],
    [
        -0.0954270, -0.4235192, 0.1609160, -0.1768474, -0.0767739, -0.3132805, -0.1146481,
        0.1087214, -0.0064990, 0.0496139, 0.0598827, 0.3193941, -0.0273091, -0.2866041, 0.2152553,
        -0.0504868, 0.1906182, 0.0433896, -0.0095974, 0.1608310, 0.2964230, 0.3448356, 0.0257972,
        0.1073530, 0.2301358, -0.2085259, 0.0432223, -0.0400399, 0.0967888, -0.1183460, -0.4204814,
        -0.4237997, -0.2329634, -0.0736711, -0.0514974, 0.4016729, 0.1467865, -0.2290133,
        0.0891690, -0.0877948, -0.0515643, 0.0621038, 0.1806759, -0.0024033, 0.2119047, -0.2271311,
        0.0410677, 0.5129196,
    ],
    [
        0.1168601, 0.3369679, 0.0414545, 0.1659616, -0.0544453, 0.0649486, -0.1642216, 0.0610791,
        -0.2039987, 0.1458032, 0.2239844, 0.0154045, -0.0960158, 0.0786535, -0.0652786, 0.1695084,
        -0.3226120, -0.0346594, -0.4043477, -0.3818296, 0.3573616, 0.2384400, -0.1531379,
        -0.3736584, -0.6022807, -0.0680710, 0.4994845, 0.1133056, -0.1413869, 0.0535859,
        -0.1920242, -0.0450006, 0.0327180, -0.0300663, 0.1427698, 0.0476014, 0.2003593, -0.0950320,
        0.1556253, 0.3248452, -0.1893585, -0.2059209, 0.2058591, -0.0972946, 0.2674765, -0.0869217,
        0.2502722, 0.0275888,
    ],
    [
        0.1547880, 0.3707336, -0.0492930, -0.0814772, -0.1070195, 0.1569490, -0.3149701, 0.0966935,
        -0.1070715, 0.2363963, -0.4831603, -0.2209298, -0.3473710, -0.1505066, 0.0471882,
        -0.0544214, -0.0251875, 0.0365995, 0.0093769, -0.2516229, 0.1870797, 0.1894402, 0.0587805,
        0.0526635, 0.0355962, 0.4111905, -0.0152533, -0.0217773, -0.1909396, -0.2682898,
        -0.1729699, -0.1373578, -0.0041980, 0.0388165, 0.0235963, -0.1739079, 0.2458187, 0.1672032,
        -0.0492793, -0.1028623, 0.1179310, 0.0232080, -0.3525298, -0.0842497, 0.0604853,
        -0.1808010, 0.0219731, -0.3002456,
    ],
    [
        0.4082140, 0.2214542, -0.0870058, 0.1503679, -0.5094973, -0.2741946, -0.0419608,
        -0.1909154, 0.0472862, 0.3318392, -0.1947402, -0.1098752, -0.0389349, 0.4279930,
        -0.2592511, 0.0559093, 0.4078865, -0.2820719, -0.1753774, -0.2191934, -0.1538482,
        0.2053396, 0.1382957, -0.4027864, 0.1347813, -0.0710331, 0.2306900, -0.1663751, -0.0794960,
        0.2060506, 0.1413081, 0.0516392, -0.4404436, 0.1460096, -0.2252924, 0.0168672, -0.3162148,
        0.0783304, -0.1730023, -0.3616233, 0.0817945, -0.0221711, -0.0831712, 0.3154822,
        -0.1012633, -0.0372912, 0.1245740, -0.0756681,
    ],
    [
        0.1648467, -0.1232615, -0.1149941, 0.3029268, -0.2039369, -0.5447943, 0.3543994, 0.5074589,
        -0.1430895, -0.4410045, -0.0331520, 0.0129326, -0.0837205, -0.1280986, 0.1040304,
        0.1224406, -0.2611245, 0.1524897, 0.4645274, -0.0430190, -0.1136512, -0.0044962, 0.1910037,
        -0.3704132, 0.0641350, -0.0443823, 0.3549336, -0.0583416, 0.3683567, -0.1341424, 0.0776612,
        0.0309167, -0.2574929, 0.0774896, 0.2338776, -0.0883269, -0.3957112, -0.0040257,
        -0.1823617, -0.1522125, -0.0740313, -0.3830160, -0.2795460, 0.1419392, -0.0812750,
        -0.5280902, 0.2285925, 0.0839206,
    ],
    [
        -0.2155997, -0.2459806, 0.1986277, 0.0203107, 0.4574190, 0.1442016, 0.0415673, -0.0375120,
        0.2195383, 0.1815003, 0.2210945, -0.1635395, -0.0364774, -0.1930839, 0.1646373, 0.2749552,
        -0.1201106, -0.1048408, 0.0104193, 0.0360162, 0.2378303, -0.4686044, -0.2313630,
        -0.1229138, -0.4874501, -0.2280718, -0.1709276, -0.0198326, 0.1823004, -0.1209825,
        -0.1593461, 0.0168565, 0.2942312, -0.2309009, -0.1836331, 0.1403425, 0.0146768, 0.1319634,
        0.0042935, 0.2233511, -0.1464250, 0.0454395, -0.0764505, -0.2833799, -0.3296067, 0.1589465,
        -0.1432474, -0.2247452,
    ],
    [
        -0.0809983, 0.2412502, -0.4218739, -0.3039157, -0.1411536, 0.3103241, 0.0497126, 0.1344148,
        -0.1297010, -0.1509589, 0.0404372, -0.0503528, 0.1880746, -0.1080123, 0.0599894, 0.0192382,
        0.1410792, 0.1689778, -0.4139523, -0.3089724, 0.1723461, 0.1939379, -0.2810087, -0.3094002,
        -0.0143592, 0.1391554, 0.3564843, 0.1273728, -0.1261374, -0.2835416, 0.0394497, -0.0065248,
        -0.1368163, 0.3600051, 0.3924558, 0.2506697, -0.1434579, 0.1714686, 0.1514773, 0.1834498,
        0.3480378, 0.1745691, 0.0874886, 0.0741908, 0.0516093, -0.3419335, -0.0246513, -0.1688014,
    ],
    [
        -0.2983387, 0.3794444, 0.3052519, 0.1984653, 0.1446876, 0.2668090, -0.0040824, 0.0626623,
        -0.2535264, 0.1025811, 0.0673705, -0.2391398, -0.0498794, -0.0448253, 0.3750233, 0.2120638,
        -0.0055382, -0.0162752, 0.0167973, -0.0808431, -0.3011633, 0.0140244, -0.1053473,
        -0.2397390, 0.1013737, 0.1393540, -0.3169174, -0.0677147, 0.2130810, 0.2390520, 0.2978114,
        -0.0287570, -0.2660667, -0.2076322, 0.0517446, 0.0579235, 0.1513532, 0.2409368, 0.0085983,
        -0.3385713, -0.0336202, 0.0419399, 0.0111594, -0.0664154, -0.0044068, -0.1041108,
        -0.1397187, 0.0760600,
    ],
    [
        -0.1495212, 0.0941291, 0.0224026, -0.3034975, -0.0155940, 0.2888598, -0.2380121,
        -0.3920462, -0.3996301, 0.0299119, 0.0565934, -0.0055400, 0.2018379, -0.5554298, 0.1052488,
        0.3406592, -0.2360104, -0.1462381, -0.1349639, -0.2150413, -0.1419669, 0.3190746,
        0.4056666, -0.0575810, 0.3758384, 0.0716258, 0.3784239, -0.0648219, 0.0468054, 0.1052047,
        0.7124119, 0.1304548, -0.2260888, 0.1966246, -0.0880477, -0.1159837, 0.0827066, 0.0244653,
        0.0827982, -0.0853598, 0.0991440, 0.0880723, -0.3185394, 0.1886330, -0.2455226, -0.2855303,
        -0.0342146, 0.0341452,
    ],
    [
        -0.0406908, 0.1681541, -0.2651391, 0.0042641, -0.1358022, -0.0608676, 0.0591094,
        -0.1992734, 0.1560017, 0.0452225, -0.4217790, -0.4014885, 0.0692009, -0.0049640,
        -0.0584136, -0.0318209, 0.0673701, 0.2585678, -0.2314157, -0.2238213, -0.3114221,
        0.0414524, 0.2225836, -0.0688796, -0.4957582, -0.4022058, -0.2257755, -0.1243963,
        -0.0976323, -0.0260245, -0.0179673, 0.2230610, -0.1471337, -0.1712604, 0.1139318,
        -0.3001786, 0.0753646, -0.0174817, -0.0335211, 0.3321476, -0.1339345, 0.3958901,
        -0.0764881, -0.2703681, 0.0024951, -0.2383562, -0.1130908, 0.0501461,
    ],
    [
        0.1763237, -0.1351080, 0.2100591, 0.2892477, 0.2464686, 0.0730427, 0.3003215, -0.3940478,
        -0.0478238, -0.1506688, -0.0321662, -0.1229613, 0.0327997, 0.4096615, -0.0742184,
        0.0482558, -0.0075285, 0.0754619, -0.0199705, 0.1121296, 0.2093840, 0.2989519, 0.0169222,
        0.1395092, -0.2344930, -0.0723492, 0.1299559, 0.1906617, 0.0121544, 0.1305757, 0.1455393,
        0.2636019, 0.0903490, -0.0676940, 0.0954803, -0.5590056, 0.1208462, -0.7425848, -0.3539051,
        0.1413054, 0.0850612, -0.2360023, -0.1974184, 0.2316298, -0.0786044, 0.4254021, 0.0212621,
        0.0323775,
    ],
    [
        0.3310176, -0.0030394, -0.1699698, 0.0044838, -0.0684064, -0.3056788, -0.0280788,
        -0.1696443, 0.2352869, 0.0229570, -0.1121568, -0.0324689, 0.1149154, 0.1458781, -0.2384081,
        -0.2432584, 0.2439572, -0.0379781, -0.3033061, 0.1710418, 0.1102574, -0.3475419,
        -0.0096230, 0.1784992, 0.0648124, 0.0772303, -0.3221598, 0.0794176, -0.0863828, -0.1334469,
        0.1992514, 0.3190053, 0.4392098, 0.2563133, -0.0044890, 0.1003067, 0.2048759, 0.0069308,
        0.0125173, 0.2463354, 0.0015709, -0.1473532, -0.1397350, 0.0755470, 0.0223339, 0.0538466,
        0.1377026, -0.1177860,
    ],
    [
        0.1532782, 0.1340453, -0.2395350, 0.3043826, -0.0098961, -0.3747690, -0.2461599,
        -0.1954398, 0.0970665, -0.0083381, -0.0991852, 0.0889854, 0.1498484, 0.1289980, 0.0362749,
        0.1030554, -0.4978266, -0.0685051, -0.4513012, 0.0458667, -0.0656464, 0.2099295, 0.2231111,
        0.0976221, -0.1063682, 0.0223031, -0.1653509, 0.0608558, 0.1707534, -0.1642648, 0.1800930,
        0.1355769, -0.1431184, 0.1736992, 0.1929715, 0.0087070, -0.2628610, -0.1764838, -0.1096473,
        0.1105732, -0.2702285, 0.1235977, -0.2521408, -0.0393210, 0.1017699, 0.5265050, -0.2693453,
        0.2431932,
    ],
    [
        0.1142206, 0.1400816, 0.0616321, 0.1654015, -0.1739939, 0.2406541, -0.1578071, 0.2349544,
        -0.0788421, 0.0188829, -0.2691901, 0.0027239, 0.3204532, -0.0132953, -0.0467036,
        -0.2259286, -0.0546813, -0.2435632, -0.2085689, 0.0626735, 0.2871064, 0.5499998,
        -0.1599007, 0.2195981, 0.0397909, -0.0730257, 0.0456597, -0.0570281, 0.0176687, -0.1142282,
        -0.2341597, -0.3010420, 0.1944621, -0.0948868, -0.1728289, -0.0293964, 0.1960789,
        -0.0090867, -0.1646337, 0.2826523, 0.3012597, 0.0949086, 0.1843694, 0.2281915, 0.1864521,
        0.1164288, 0.1406241, 0.1125813,
    ],
    [
        -0.2453014, 0.0364215, -0.3049741, -0.1166253, 0.3324610, 0.2276059, 0.3452210, -0.0602113,
        -0.2896369, -0.0953154, 0.0561378, 0.0422962, 0.1603146, -0.0710811, 0.0958462, -0.2168970,
        0.0887277, 0.0100247, -0.0942106, -0.1820423, -0.0870354, -0.0748553, 0.4016821, 0.0108400,
        -0.0620256, -0.3705055, -0.1821688, -0.0331019, -0.1287468, 0.2874882, -0.1470990,
        0.3009365, -0.0894020, 0.0140193, 0.0110568, -0.0249114, 0.4497782, -0.5290596, -0.4362092,
        -0.1223923, 0.0675831, 0.1184872, 0.1191128, -0.0907989, 0.1598186, 0.1759554, -0.0402341,
        0.1694503,
    ],
    [
        0.0297138, -0.0852039, 0.1923013, 0.0068651, -0.1064189, 0.1974596, -0.4838499, -0.2473594,
        -0.2669352, -0.0496391, -0.0894091, -0.3425092, -0.1942945, -0.1935889, 0.5933120,
        0.4264918, -0.0774962, -0.0883548, -0.2702959, -0.4378278, 0.0108480, -0.2411464,
        -0.0365526, -0.3347310, -0.1520590, 0.0508982, 0.0560612, 0.0211415, -0.2130584, 0.1359025,
        -0.2048601, 0.1104592, -0.0611948, -0.3250712, -0.0828420, -0.0518908, 0.1010596,
        -0.1503207, 0.2277749, 0.1835327, -0.0457026, 0.2617776, 0.5510472, 0.5449667, -0.2962441,
        -0.0912366, 0.3277003, -0.2091396,
    ],
    [
        -0.3987879, -0.0262835, 0.0608147, -0.0995150, -0.0784120, -0.0969955, -0.1712359,
        -0.1915217, 0.5425645, 0.1435358, 0.1328950, -0.1439404, 0.0724635, -0.2654549, -0.5411933,
        -0.2861314, -0.4010559, -0.4751334, -0.3152008, 0.4204752, -0.1258121, 0.2223128,
        0.0276009, 0.2345028, -0.2133426, 0.0442691, 0.1878350, -0.1106312, 0.0529437, 0.0327317,
        0.0102183, -0.1995790, -0.1847989, 0.0173184, 0.0818840, -0.0998161, -0.0332414, 0.1686907,
        0.1976930, 0.3748374, 0.3478225, -0.1385753, 0.2362808, -0.1670759, 0.1605433, -0.0182820,
        -0.1456356, -0.4009279,
    ],
    [
        -0.0403666, -0.3341690, 0.2027129, 0.3249431, -0.2114774, 0.0453426, -0.1642886,
        -0.1279009, 0.2397161, 0.0229830, 0.2862077, -0.1391827, 0.2760357, -0.0163465, 0.1183136,
        -0.1208067, -0.0113807, 0.0283524, -0.2107067, 0.2529697, 0.1113070, 0.0594374, 0.2353513,
        0.3042086, -0.0887943, 0.0115883, -0.1480817, -0.0148206, -0.1475254, 0.2727363, 0.0711690,
        -0.0086344, 0.3286252, -0.4425286, -0.4111030, 0.1968459, 0.0844907, 0.0368267, -0.2507273,
        0.0951050, 0.4530232, 0.1445469, -0.0448239, -0.1656732, -0.1038782, -0.4538587, 0.0354419,
        0.1411304,
    ],
    [
        -0.4266492, -0.1412310, -0.2336786, -0.3538059, 0.0347912, -0.3907585, 0.2584000,
        0.0966565, -0.1844127, -0.4653151, -0.2038791, 0.3304756, -0.5645288, -0.0308336,
        -0.2283936, 0.1533587, -0.0168020, -0.0622729, 0.1374950, 0.2118903, -0.0154389, 0.1479703,
        -0.2862125, 0.2816265, -0.1543107, -0.0837089, 0.0000259, -0.3149628, 0.0449534, 0.2330164,
        0.2799821, -0.3299805, -0.1062080, 0.2057974, -0.3787491, -0.1801964, 0.1487012, 0.0607790,
        0.0976798, 0.2167125, 0.1341594, 0.1040617, 0.5515782, 0.0885678, -0.1734628, 0.0889513,
        0.0872295, -0.1539893,
    ],
    [
        -0.2127642, 0.4285126, 0.0544823, -0.1550028, 0.2482222, 0.0017106, -0.0305995, 0.1114249,
        -0.2872415, 0.0928378, 0.3746568, 0.0916330, -0.0955615, -0.0512308, -0.0579172,
        -0.0261440, -0.0590693, 0.1402381, -0.3654476, 0.0430086, -0.0907131, 0.1153548,
        -0.1991411, 0.2300256, 0.2411209, 0.1964725, -0.2810915, 0.1892101, 0.0817210, -0.3314005,
        -0.0243845, 0.0831724, 0.0241976, 0.0338573, 0.0674079, 0.2561493, 0.1908702, -0.5526021,
        -0.0308219, -0.1305148, -0.3347985, 0.0052772, 0.2843859, -0.1350758, 0.0770699,
        -0.1383874, -0.1182779, 0.2732674,
    ],
    [
        -0.1718460, 0.1027535, -0.3771476, 0.3800223, 0.0807051, -0.1136279, 0.1032984, -0.2901426,
        0.3588484, -0.0181058, -0.1156538, -0.1472897, -0.0104573, 0.0660630, 0.0369532, 0.1328159,
        0.0156281, 0.1470257, -0.1834387, 0.6577254, -0.4528913, 0.1836827, 0.1964421, -0.1259760,
        0.4227829, 0.1806701, 0.2025354, -0.0980701, -0.0722821, -0.0990037, 0.1396700, 0.3230094,
        0.0863705, -0.1925388, 0.1710387, 0.2204214, 0.1434899, 0.1476621, 0.0168602, -0.1068274,
        0.0087074, -0.2941370, 0.0022442, -0.0484802, -0.1810972, -0.6566335, -0.2061697,
        0.1824441,
    ],
    [
        0.0044065, 0.0989956, -0.3028235, 0.3962254, -0.0106660, 0.0825169, 0.5161569, 0.2772154,
        -0.1559701, -0.1129586, -0.0922282, 0.0978086, -0.0736085, -0.0685538, 0.3247242,
        -0.0037088, 0.5826777, 0.0999195, 0.2768235, -0.0161304, 0.0677586, -0.0933246, -0.1732092,
        0.0290584, 0.2033105, 0.0349895, -0.2042801, -0.3213772, -0.2951561, -0.3608565, 0.0845888,
        0.2425471, -0.1485839, -0.4223178, -0.0201335, -0.0181561, 0.4850878, -0.2847375,
        -0.0145831, 0.2428653, 0.2014714, 0.0938969, -0.0103172, 0.0726764, 0.0536665, -0.2441046,
        0.2800210, -0.2877456,
    ],
    [
        0.0713988, 0.0810740, -0.1226644, -0.0397950, -0.0495527, -0.2338008, -0.1179306,
        -0.1863664, 0.1040965, -0.1892239, 0.1423853, -0.2283154, -0.0588777, -0.0417351,
        0.2156827, 0.0437369, -0.1192239, 0.0616503, -0.3909368, -0.0299849, 0.3891869, 0.0671334,
        0.0303520, 0.1343222, 0.1875800, -0.4468623, -0.3678053, 0.0829007, -0.1421789, 0.2506604,
        -0.0641610, -0.4150633, -0.2244472, -0.5517309, -0.0263750, -0.0390465, -0.2234227,
        0.2358553, 0.2533233, -0.0641307, -0.5537131, 0.1228760, 0.1160143, 0.0769244, 0.2858101,
        -0.1745635, 0.3893400, -0.1797454,
    ],
    [
        0.2232495, -0.3434907, -0.1669019, 0.3131386, -0.0956457, 0.1285041, 0.1166562, -0.0393909,
        0.2518494, -0.0674158, -0.4081083, -0.1298357, 0.1428925, 0.1378727, -0.3099489,
        -0.1538355, -0.0550903, -0.0350535, -0.3253131, -0.0888631, -0.0904420, 0.1689912,
        0.1222225, -0.0064695, -0.0672321, -0.0132670, -0.1791552, -0.1785182, -0.2042070,
        -0.1540610, -0.2955942, 0.0398676, 0.1612834, -0.3169762, 0.0483295, -0.0133139, 0.0818207,
        0.0044920, -0.2579812, -0.2191461, -0.0177712, 0.2207602, -0.4887086, 0.0768682, 0.2932888,
        -0.0216021, 0.1975882, -0.1604418,
    ],
    [
        -0.1551971, -0.2880850, -0.4379301, 0.0505239, -0.1673701, -0.0267124, -0.2204937,
        -0.2973688, -0.0097982, -0.0868601, 0.0347925, 0.0738617, 0.1384197, -0.0441529, 0.3354050,
        -0.2261387, 0.0106155, 0.1575197, 0.1714141, -0.1761386, -0.0249368, 0.2776818, 0.0045290,
        0.1277491, -0.0725860, -0.1152036, 0.0844389, -0.0003965, -0.0590962, -0.0765831,
        -0.0946010, 0.1328896, 0.6196898, -0.3855516, 0.0919930, -0.0953645, 0.1417159, 0.0407749,
        0.2109063, 0.3006711, 0.1075797, 0.2842520, -0.5313303, 0.3073280, 0.0720100, 0.2348506,
        -0.2820264, -0.2071280,
    ],
];
#[allow(clippy::excessive_precision)]
const KP_B1: [f32; KP_HIDDEN] = [
    0.0126837, -0.0679475, 0.0284801, 0.0286636, 0.0579162, 0.0638497, 0.0771425, -0.0338452,
    0.0553459, -0.0813437, 0.0632980, 0.0542604, 0.0340085, 0.0466899, 0.0885724, 0.0448106,
    0.0673071, 0.0545888, 0.0053385, 0.1225216, 0.0283106, 0.0406482, 0.0291744, 0.0432644,
    0.0492397, 0.0102129, 0.0463116, 0.0767837, 0.0071492, 0.0315722, 0.0397786, 0.0835303,
    0.0957622, 0.0397610, 0.0240348, -0.0321791, -0.0083342, 0.0618850, 0.0538150, 0.0254641,
    0.0862553, 0.0252763, 0.0494342, 0.0952804, 0.1144781, 0.0642158, 0.0648145, 0.0000032,
];
#[allow(clippy::excessive_precision)]
const KP_W2: [[f32; N_CLASSES]; KP_HIDDEN] = [
    [
        -0.2055280, 0.0551073, -0.0561026, 0.0167615, -0.3347622, -0.0755662, 0.6835492,
    ],
    [
        0.3698723, -0.3072781, -0.0536134, -0.2449193, -0.0333309, -0.1704795, -0.0722413,
    ],
    [
        -0.0174754, 0.1583287, 0.3040512, -0.0896090, -0.1491298, -0.0102813, -0.0227150,
    ],
    [
        -0.2271422, -0.2257893, -0.2666600, -0.0574003, -0.0694718, 0.0207383, 0.5121602,
    ],
    [
        0.6032775, -0.1689676, -0.1019992, 0.2576067, 0.0344192, -0.1074991, -0.0837734,
    ],
    [
        0.1937688, 0.1367519, -0.1753580, -0.1745376, -0.3234114, 0.2948485, -0.1295363,
    ],
    [
        0.3189052, -0.3214962, 0.0179629, -0.0648445, -0.3485171, 0.1086506, -0.0612563,
    ],
    [
        -0.0432223, -0.0799945, 0.0655532, 0.0974229, 0.0032794, -0.1116197, -0.0044767,
    ],
    [
        -0.1688139, -0.1500382, -0.1695034, -0.3026697, 0.5341354, -0.2998411, 0.0257451,
    ],
    [
        0.0711704, -0.0869075, 0.2311082, -0.1563312, 0.0221709, -0.1059299, -0.0731329,
    ],
    [
        0.1738931, -0.3467871, -0.0411121, 0.3013662, 0.0401600, -0.0201880, -0.0152499,
    ],
    [
        0.1669080, -0.0995989, -0.3401247, 0.2505137, -0.0799221, -0.1411386, -0.1519503,
    ],
    [
        -0.0457799, -0.0914949, 0.0284560, -0.2046741, 0.3113604, -0.2273486, -0.1048028,
    ],
    [
        0.1113462, 0.1628458, -0.0932884, -0.1880482, -0.0930804, -0.0982112, 0.4077269,
    ],
    [
        -0.0579847, -0.1618130, 0.3993591, -0.2750861, -0.1105758, 0.1036804, -0.2191122,
    ],
    [
        0.1278453, -0.1981169, 0.2837763, -0.1203124, 0.1160214, -0.0783019, -0.2027958,
    ],
    [
        0.3054504, -0.2444588, -0.1714401, -0.0784720, -0.2711534, 0.1854059, 0.1880922,
    ],
    [
        0.1009572, -0.1498503, -0.1173321, 0.0079176, 0.0931599, 0.1842151, 0.3330697,
    ],
    [
        -0.1978986, 0.0161767, -0.1927918, 0.3999156, -0.2604146, -0.1264991, -0.2998824,
    ],
    [
        0.1162044, -0.2653483, 0.0359493, -0.2441754, 0.6135996, -0.1176921, -0.0222955,
    ],
    [
        -0.2668458, 0.5731801, 0.0605270, -0.0111507, -0.2040508, -0.0715312, -0.1304824,
    ],
    [
        0.3334033, 0.0615894, -0.1189173, -0.3063920, 0.0081009, -0.0653507, 0.1867594,
    ],
    [
        0.1354170, -0.2656817, 0.0082582, 0.3019948, -0.1901433, -0.0607012, 0.0055532,
    ],
    [
        0.2015809, -0.0633030, -0.1331638, -0.1362983, 0.1308357, -0.1779265, -0.2850786,
    ],
    [
        0.0073381, -0.0187506, 0.0322800, 0.0997867, -0.0557844, -0.3464856, 0.0870715,
    ],
    [
        0.1359559, 0.0273311, -0.0017107, -0.3216610, -0.1866555, 0.1586173, -0.1230929,
    ],
    [
        0.2057544, -0.0096343, -0.0444930, 0.0140526, -0.0133183, 0.1376913, -0.3578501,
    ],
    [
        0.2797316, 0.3633823, -0.0125492, -0.2286597, 0.0832666, -0.0137821, 0.0959171,
    ],
    [
        0.0009838, -0.0755889, 0.0918131, 0.1503337, -0.2061371, -0.0043023, -0.0064659,
    ],
    [
        0.0123093, -0.0047726, 0.0240765, 0.3819965, -0.1916014, -0.1073639, -0.1087835,
    ],
    [
        0.5861778, -0.2279780, -0.1690569, -0.3224566, -0.1392401, -0.1887989, -0.1746975,
    ],
    [
        0.0468184, -0.2216109, -0.0383944, -0.1726433, 0.0678702, 0.2028786, 0.1627085,
    ],
    [
        -0.2338839, 0.4509900, -0.1347528, -0.2297392, 0.3545054, 0.1259896, -0.2330763,
    ],
    [
        0.1812352, 0.0112358, -0.0449958, 0.3087125, -0.0542662, -0.0902464, -0.1004424,
    ],
    [
        0.1931809, -0.1056230, -0.1182182, -0.1998600, 0.0022953, -0.2501659, 0.0497865,
    ],
    [
        0.1264098, 0.1205815, -0.1929403, 0.1400399, 0.3323249, -0.1033784, -0.0252857,
    ],
    [
        -0.2270485, 0.0163049, -0.1462440, -0.0403138, -0.3259918, 0.4439885, -0.0247528,
    ],
    [
        0.1712819, 0.0810982, -0.3650871, -0.1392772, -0.0291996, -0.3198359, -0.1035340,
    ],
    [
        0.2982030, -0.1504794, -0.0649311, -0.0414360, 0.1871820, -0.1320631, -0.0867600,
    ],
    [
        -0.3157868, 0.1711199, -0.2384096, -0.1004871, 0.2729144, 0.1510148, -0.0908441,
    ],
    [
        0.0639175, -0.5708147, 0.0434905, -0.4494534, 0.1342162, 0.4015542, -0.1061681,
    ],
    [
        0.0840104, -0.0789394, 0.1737621, -0.3136891, 0.0304397, -0.0953238, -0.2182831,
    ],
    [
        -0.1690245, -0.1521373, 0.4916083, 0.0544674, -0.3154108, -0.0312397, -0.2277976,
    ],
    [
        0.0696817, -0.2039854, 0.5021675, 0.0098414, -0.2333418, -0.1555174, -0.1206378,
    ],
    [
        0.0547952, 0.1551936, -0.3214468, -0.3609057, -0.0913294, -0.2797731, -0.0366535,
    ],
    [
        0.1294075, 0.2899327, 0.2220385, -0.2246730, -0.1504515, -0.3413874, -0.1480836,
    ],
    [
        0.1019456, -0.1272438, 0.1645885, -0.1790148, -0.2353229, -0.1697289, 0.2327879,
    ],
    [
        -0.1266496, -0.0964344, -0.0354747, 0.2415851, -0.0457898, -0.0644897, -0.0186423,
    ],
];
#[allow(clippy::excessive_precision)]
const KP_B2: [f32; N_CLASSES] = [
    0.1725268, 0.0337758, -0.0304086, -0.0662584, 0.0088643, -0.0908822, -0.0276179,
];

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
    hand_owner: Option<usize>,
    next_event_id: u64,
    prototypes: GesturePrototypeBank,
}

impl Default for GestureDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl GestureDetector {
    /// Creates a new `GestureDetector` with pre-allocated scratch buffers in [`GestureMode::CoreThree`],
    /// matching `VisionConfig::default()`.
    pub fn new() -> Self {
        Self::with_mode(GestureMode::CoreThree)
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
            hand_owner: None,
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
        self.hand_owner = None;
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

    pub(crate) fn swap_bank(&mut self, other: &mut GesturePrototypeBank) {
        std::mem::swap(&mut self.prototypes, other);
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
    pub fn capture_hand(&mut self, pose: HandGesture, hands: &[HandKeypoints]) -> bool {
        let [hand] = hands else { return false };
        if !(0.75..=1.).contains(&hand.confidence)
            || !hand
                .lm_img_norm
                .iter()
                .flatten()
                .all(|x| (0.0..=1.).contains(x))
        {
            return false;
        }
        extract_keypoint_features(hand).is_some_and(|f| self.prototypes.add_kp_sample(pose, &f))
    }

    pub(crate) fn interrupt_hold(&mut self) {
        if self.phase == GesturePhase::Candidate {
            let cooldown = self.cooldown_remaining_ms;
            self.reset();
            self.cooldown_remaining_ms = cooldown;
        }
    }

    pub fn require_release(&mut self) {
        self.reset();
        self.phase = GesturePhase::WaitingForRelease;
    }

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

    /// Evaluates 21-keypoint MediaPipe hand observations with the embedded 8 KB MLP and
    /// advances the wall-clock stabilizer (`500 ms` hold, `1500 ms` cooldown, release-to-rearm).
    ///
    /// Also applies a YuNet mouth-landmark proximity guard so "shhh" (`mute`) or chin-touch poses
    /// near the lips do not false-trigger [`HandGesture::IndexPoint`].
    pub fn detect_from_keypoints_dt(
        &mut self,
        hands: &[HandKeypoints],
        face: Option<FaceRect>,
        face_landmarks: Option<&[(f32, f32); 5]>,
        dt_ms: u32,
    ) -> GestureEvent {
        let dt_ms = dt_ms.min(1000);
        self.cooldown_remaining_ms = self.cooldown_remaining_ms.saturating_sub(dt_ms);

        let mut best_gesture = HandGesture::None;
        let mut best_conf = 0.0f32;
        let mut best_cx = 0.5f32;
        let mut best_cy = 0.5f32;
        let mut any_ambiguous = false;

        let mut owner = None;
        for (index, hand) in hands.iter().enumerate() {
            // Guard all gestures when the hand overlaps the face/mouth/chin exclusion zone
            // (prevents chin-rest, glasses-adjust, and drinking false triggers).
            if is_near_face_or_mouth(hand, face, face_landmarks) {
                continue;
            }
            let Some(feats) = extract_keypoint_features(hand) else {
                continue;
            };
            let probs = compute_keypoint_mlp_probs(&feats);
            let (mut gesture, mut confidence, ambiguous) =
                classify_keypoint_probs(&probs, self.mode);
            if self.mode == GestureMode::StudioTen && hands.len() == 1 {
                if let Some(pose) = extra_pose(hand, &feats) {
                    gesture = pose;
                    confidence = hand.confidence;
                }
            }
            if gesture == HandGesture::None && probs[0] < 0.50 {
                if let Some((proto_g, proto_sim)) = self.prototypes.classify_kp(&feats, self.mode) {
                    if proto_sim >= confidence || gesture == HandGesture::None {
                        gesture = proto_g;
                        confidence = proto_sim;
                    }
                }
            }
            if ambiguous && gesture == HandGesture::None {
                any_ambiguous = true;
            }
            // Never resolve conflicting commands by detector order or tiny score differences.
            if gesture != HandGesture::None
                && best_gesture != HandGesture::None
                && gesture != best_gesture
            {
                self.interrupt_hold();
                return GestureEvent {
                    ambiguous: true,
                    ..Default::default()
                };
            }
            if gesture != HandGesture::None && confidence > best_conf {
                best_conf = confidence;
                best_gesture = gesture;
                owner = Some(index);
                best_cx = hand.lm_img_norm[9][0].clamp(0.0, 1.0);
                best_cy = hand.lm_img_norm[9][1].clamp(0.0, 1.0);
            }
        }

        if let Some(index) = owner {
            if self.hand_owner != owner {
                self.interrupt_hold();
            }
            self.hand_owner = Some(index);
        }
        let min_conf = match self.mode {
            GestureMode::CoreThree => KP_SCORE_THRESHOLD_CORE_THREE,
            GestureMode::AllSix | GestureMode::StudioTen => KP_SCORE_THRESHOLD_ALL_SIX,
        };
        self.advance_temporal_state(
            best_gesture,
            best_conf,
            best_cx,
            best_cy,
            any_ambiguous,
            min_conf,
            dt_ms,
        )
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
        let grid_cells = grid_w * grid_h;

        // 4. Evaluate candidates and keep best gesture + ambiguity indicator.
        let mut best_gesture = HandGesture::None;
        let mut best_conf = 0.0f32;
        let mut best_cx = 0.5f32;
        let mut best_cy = 0.5f32;
        let mut any_ambiguous = false;

        for cand_idx in 0..self.candidates.len() {
            let cand = self.candidates[cand_idx];
            // Reject massive skin-colored walls/backgrounds (>38% of grid) in fallback path.
            if cand.pixel_count > (grid_cells * 38) / 100 {
                continue;
            }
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
            // Fallback geometric guard: block `CLF_BIAS[ThumbsUp]` false triggers on near-symmetric
            // face-edge/forearm blobs that lack any lateral thumb protrusion.
            if gesture == HandGesture::ThumbsUp {
                let rot_fill = feats[1];
                let lateral_asym = feats[8];
                let single_lateral_flag = feats[16];
                if rot_fill > 0.86 || (lateral_asym < 0.06 && single_lateral_flag < 0.10) {
                    gesture = HandGesture::None;
                    confidence = 0.0;
                }
            }
            // Opt-in Personal Gesture Calibration: allowed only when global clutter score
            // (`probs[0]`) is below 0.50 so prototypes cannot bypass quality/clutter gates.
            if gesture == HandGesture::None && probs[0] < 0.50 {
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

        let min_conf = match self.mode {
            GestureMode::CoreThree => SCORE_THRESHOLD_CORE_THREE,
            GestureMode::AllSix | GestureMode::StudioTen => SCORE_THRESHOLD_ALL_SIX,
        };
        self.advance_temporal_state(
            best_gesture,
            best_conf,
            best_cx,
            best_cy,
            any_ambiguous,
            min_conf,
            dt_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_temporal_state(
        &mut self,
        best_gesture: HandGesture,
        best_conf: f32,
        best_cx: f32,
        best_cy: f32,
        any_ambiguous: bool,
        min_conf: f32,
        dt_ms: u32,
    ) -> GestureEvent {
        // 5. Wall-clock temporal stabilizer + Release-to-Rearm state machine (1 pose -> 1 action)
        let hold_dt_ms = if dt_ms > MAX_OBSERVATION_GAP_MS {
            // A missing interval proves neither a sustained pose nor a neutral hand.
            self.interrupt_hold();
            self.release_ms = 0;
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
                    self.release_ms = self.release_ms.saturating_add(hold_dt_ms);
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

fn classify_from_probs_with_thresholds(
    probs: &[f32; N_CLASSES],
    mode: GestureMode,
    all_six_score: f32,
    all_six_margin: f32,
    core_three_score: f32,
    core_three_margin: f32,
) -> (HandGesture, f32, bool) {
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
        GestureMode::AllSix | GestureMode::StudioTen => (all_six_score, all_six_margin),
        GestureMode::CoreThree => (core_three_score, core_three_margin),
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

fn classify_from_probs(probs: &[f32; N_CLASSES], mode: GestureMode) -> (HandGesture, f32, bool) {
    classify_from_probs_with_thresholds(
        probs,
        mode,
        SCORE_THRESHOLD_ALL_SIX,
        MARGIN_THRESHOLD_ALL_SIX,
        SCORE_THRESHOLD_CORE_THREE,
        MARGIN_THRESHOLD_CORE_THREE,
    )
}

fn classify_keypoint_probs(
    probs: &[f32; N_CLASSES],
    mode: GestureMode,
) -> (HandGesture, f32, bool) {
    classify_from_probs_with_thresholds(
        probs,
        mode,
        KP_SCORE_THRESHOLD_ALL_SIX,
        KP_MARGIN_THRESHOLD_ALL_SIX,
        KP_SCORE_THRESHOLD_CORE_THREE,
        KP_MARGIN_THRESHOLD_CORE_THREE,
    )
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn norm3(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

#[inline]
fn angle_deg3(v1: [f32; 3], v2: [f32; 3]) -> f32 {
    let n1 = norm3(v1);
    let n2 = norm3(v2);
    if n1 < 1e-6 || n2 < 1e-6 {
        return 180.0;
    }
    let dot = v1[0] * v2[0] + v1[1] * v2[1] + v1[2] * v2[2];
    (dot / (n1 * n2)).clamp(-1.0, 1.0).acos().to_degrees()
}

#[inline]
fn norm2_xy(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    (dx * dx + dy * dy).sqrt()
}

/// Extracts 34 scale-, rotation-, skin-, and background-invariant features from 21 3D landmarks.
pub fn extract_keypoint_features(kp: &HandKeypoints) -> Option<[f32; KP_FEATURES]> {
    let w = &kp.lm_world;
    let wrist = w[0];
    let palm_scale = norm3(sub3(w[9], wrist));
    if !palm_scale.is_finite() || palm_scale < 1e-5 {
        return None;
    }

    let palm_center = [
        (w[0][0] + w[5][0] + w[9][0] + w[13][0] + w[17][0]) * 0.2,
        (w[0][1] + w[5][1] + w[9][1] + w[13][1] + w[17][1]) * 0.2,
        (w[0][2] + w[5][2] + w[9][2] + w[13][2] + w[17][2]) * 0.2,
    ];

    let mut feats = [0.0f32; KP_FEATURES];
    let mut k = 0usize;

    // 1. Per-finger curl & extension ratios (16 dims)
    for (mcp, pip, dip, tip) in [
        (5, 6, 7, 8),
        (9, 10, 11, 12),
        (13, 14, 15, 16),
        (17, 18, 19, 20),
    ] {
        let ang1 = angle_deg3(sub3(w[pip], w[mcp]), sub3(w[dip], w[pip])) / 180.0;
        let ang_w = angle_deg3(sub3(w[pip], wrist), sub3(w[tip], w[pip])) / 180.0;
        let d_tip_w = norm3(sub3(w[tip], wrist)) / palm_scale;
        let d_pip_w = norm3(sub3(w[pip], wrist)) / palm_scale;
        let tip_over_pip = d_tip_w / d_pip_w.max(0.2);
        let d_tip_pc = norm3(sub3(w[tip], palm_center)) / palm_scale;
        feats[k] = ang1;
        feats[k + 1] = ang_w;
        feats[k + 2] = tip_over_pip;
        feats[k + 3] = d_tip_pc;
        k += 4;
    }

    // 2. Thumb features (5 dims)
    feats[k] = angle_deg3(sub3(w[2], w[1]), sub3(w[4], w[3])) / 180.0;
    feats[k + 1] = angle_deg3(sub3(w[2], wrist), sub3(w[4], w[3])) / 180.0;
    feats[k + 2] = norm3(sub3(w[4], w[5])) / palm_scale;
    feats[k + 3] = norm3(sub3(w[4], w[9])) / palm_scale;
    feats[k + 4] = norm3(sub3(w[4], w[17])) / palm_scale;
    k += 5;

    // 3. Pairwise fingertip distances normalized by palm_scale (6 dims)
    for (a, b) in [(4, 8), (4, 12), (8, 12), (12, 16), (16, 20), (4, 20)] {
        feats[k] = norm3(sub3(w[a], w[b])) / palm_scale;
        k += 1;
    }

    // 4. Aspect-preserving upright screen-space thumb & index vectors (4 dims)
    let asp = kp.img_aspect.max(0.1);
    let tv_x = (kp.lm_img_norm[4][0] - kp.lm_img_norm[2][0]) * asp;
    let tv_y = kp.lm_img_norm[4][1] - kp.lm_img_norm[2][1];
    let tn = (tv_x * tv_x + tv_y * tv_y).sqrt().max(1e-4);
    let iv_x = (kp.lm_img_norm[8][0] - kp.lm_img_norm[5][0]) * asp;
    let iv_y = kp.lm_img_norm[8][1] - kp.lm_img_norm[5][1];
    let in_ = (iv_x * iv_x + iv_y * iv_y).sqrt().max(1e-4);
    feats[k] = tv_y / tn;
    feats[k + 1] = tv_x.abs() / tn;
    feats[k + 2] = iv_y / in_;
    feats[k + 3] = iv_x.abs() / in_;
    k += 4;

    // 5. 2D crop-space ratios (3 dims)
    let p2d = norm2_xy(kp.lm_crop[9], kp.lm_crop[0]).max(1e-4);
    feats[k] = norm2_xy(kp.lm_crop[4], kp.lm_crop[8]) / p2d;
    feats[k + 1] = norm2_xy(kp.lm_crop[4], kp.lm_crop[0]) / p2d;
    feats[k + 2] = norm2_xy(kp.lm_crop[20], kp.lm_crop[0]) / p2d;

    if feats.iter().all(|v| v.is_finite()) {
        Some(feats)
    } else {
        None
    }
}

/// Evaluates the embedded 8 KB 2-layer ReLU MLP (`34 -> 48 -> 7`) with zero heap allocations.
pub fn compute_keypoint_mlp_probs(feats: &[f32; KP_FEATURES]) -> [f32; N_CLASSES] {
    let mut x = [0.0f32; KP_FEATURES];
    for j in 0..KP_FEATURES {
        x[j] = (feats[j] - KP_MEAN[j]) / KP_STD[j].max(1e-3);
    }

    let mut hidden = [0.0f32; KP_HIDDEN];
    for h in 0..KP_HIDDEN {
        let mut s = KP_B1[h];
        for j in 0..KP_FEATURES {
            s += x[j] * KP_W1[j][h];
        }
        hidden[h] = if s > 0.0 { s } else { 0.0 };
    }

    let mut logits = [0.0f32; N_CLASSES];
    let mut max_logit = f32::NEG_INFINITY;
    for c in 0..N_CLASSES {
        let mut s = KP_B2[c];
        for h in 0..KP_HIDDEN {
            s += hidden[h] * KP_W2[h][c];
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
    let inv = 1.0 / sum_exp.max(1e-6);
    for p in &mut probs {
        *p *= inv;
    }
    probs
}

/// Suppresses **all** gestures when the hand centroid or index fingertip overlaps the
/// face/mouth/chin exclusion zone (prevents chin-rest, glasses-adjust, "shhh", and drinking false triggers).
fn is_near_face_or_mouth(
    hand: &HandKeypoints,
    face: Option<FaceRect>,
    face_landmarks: Option<&[(f32, f32); 5]>,
) -> bool {
    let tip = hand.lm_img_norm[8];
    let pip = hand.lm_img_norm[6];
    let mid_x = 0.5 * (tip[0] + pip[0]);
    let mid_y = 0.5 * (tip[1] + pip[1]);
    let palm = hand.lm_img_norm[9];

    if let Some(lm) = face_landmarks {
        // Landmarks: [right_eye, left_eye, nose_tip, right_mouth, left_mouth]
        let mx = 0.5 * (lm[3].0 + lm[4].0);
        let my = 0.5 * (lm[3].1 + lm[4].1);
        let eye_dx = lm[1].0 - lm[0].0;
        let eye_dy = lm[1].1 - lm[0].1;
        let face_span = (eye_dx * eye_dx + eye_dy * eye_dy).sqrt().max(0.04);
        let near_x =
            (tip[0] - mx).abs() <= face_span * 0.70 || (mid_x - mx).abs() <= face_span * 0.70;
        let near_y = tip[1] >= lm[2].1 - face_span * 0.25 && tip[1] <= my + face_span * 0.75;
        let near_mid_y = mid_y >= lm[2].1 - face_span * 0.15 && mid_y <= my + face_span * 0.90;
        if near_x && (near_y || near_mid_y) {
            return true;
        }
        // Also suppress when palm center sits squarely over the mouth/chin region.
        if (palm[0] - mx).abs() <= face_span * 0.65
            && palm[1] >= lm[2].1 - face_span * 0.20
            && palm[1] <= my + face_span * 0.85
        {
            return true;
        }
    }

    if let Some(f) = face {
        let mouth_x = f.center_x;
        let mouth_y_min = f.y + f.height * 0.45;
        let mouth_y_max = f.y + f.height * 1.10;
        if (tip[0] - mouth_x).abs() <= f.width * 0.30
            && tip[1] >= mouth_y_min
            && tip[1] <= mouth_y_max
        {
            return true;
        }
        if (palm[0] - f.center_x).abs() <= f.width * 0.42
            && palm[1] >= f.y + f.height * 0.15
            && palm[1] <= f.y + f.height * 1.05
        {
            return true;
        }
    }

    false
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
        let mut detector = GestureDetector::with_mode(GestureMode::AllSix);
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
        let mut detector = GestureDetector::with_mode(GestureMode::AllSix);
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
        let mut detector = GestureDetector::with_mode(GestureMode::AllSix);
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
        let mut detector = GestureDetector::with_mode(GestureMode::AllSix);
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

        let mut det60 = GestureDetector::with_mode(GestureMode::AllSix);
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

        let mut det30 = GestureDetector::with_mode(GestureMode::AllSix);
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
            HandGesture::Three | HandGesture::Love | HandGesture::Horns | HandGesture::Fist => {
                unreachable!("landmark poses use 3D fixtures")
            }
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
        let fitted = mean
            .iter()
            .chain(&std)
            .chain(&bias)
            .chain(weights.iter().flatten());
        let shipped = FEAT_MEAN
            .iter()
            .chain(&FEAT_STD)
            .chain(&CLF_BIAS)
            .chain(CLF_WEIGHTS.iter().flatten());
        let drift = fitted
            .zip(shipped)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        println!(
            "fit={} validation={} holdout={} max_parameter_drift={drift}",
            x_train.len(),
            val.len(),
            holdout.len()
        );
    }

    fn eval_macro_f1(samples: &[SampleSpec], mode: GestureMode) -> (f32, f32) {
        let active_classes: &[HandGesture] = match mode {
            GestureMode::CoreThree => &[
                HandGesture::OpenPalm,
                HandGesture::PeaceV,
                HandGesture::ShakaCall,
            ],
            GestureMode::AllSix | GestureMode::StudioTen => &[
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

    #[allow(clippy::too_many_arguments)]
    fn make_test_hand_keypoints(
        thumb_ext: bool,
        idx_ext: bool,
        mid_ext: bool,
        rng_ext: bool,
        pnk_ext: bool,
        pinch_loop: bool,
        thumb_down: bool,
        img_tip8: [f32; 2],
    ) -> HandKeypoints {
        // Metric world coords in meters (wrist at origin, y up = negative).
        let mut w = [[0.0f32; 3]; 21];
        w[0] = [0.0, 0.0, 0.0];
        let mcps = [
            [-0.032, -0.080, 0.0],
            [-0.010, -0.085, 0.0],
            [0.012, -0.082, 0.0],
            [0.034, -0.075, 0.0],
        ];
        let dirs = [-0.28f32, -0.08, 0.12, 0.30];
        let exts = [idx_ext, mid_ext, rng_ext, pnk_ext];
        for (f_i, &is_ext) in exts.iter().enumerate() {
            let base = 5 + f_i * 4;
            let mcp = mcps[f_i];
            w[base] = mcp;
            if is_ext {
                let d = dirs[f_i];
                w[base + 1] = [mcp[0] + d * 0.030, mcp[1] - 0.030, 0.0];
                w[base + 2] = [mcp[0] + d * 0.052, mcp[1] - 0.052, 0.0];
                w[base + 3] = [mcp[0] + d * 0.072, mcp[1] - 0.072, 0.0];
            } else {
                w[base + 1] = [mcp[0], mcp[1] - 0.024, -0.012];
                w[base + 2] = [mcp[0], mcp[1] + 0.005, -0.025];
                w[base + 3] = [mcp[0], mcp[1] + 0.030, -0.015];
            }
        }
        if pinch_loop {
            // OK/Pinch loop: index tip curves to touch thumb tip
            w[5] = mcps[0];
            w[6] = [-0.042, -0.105, -0.010];
            w[7] = [-0.055, -0.100, -0.015];
            w[8] = [-0.058, -0.082, -0.010];
            w[1] = [-0.028, -0.020, 0.0];
            w[2] = [-0.045, -0.045, -0.005];
            w[3] = [-0.055, -0.068, -0.008];
            w[4] = [-0.058, -0.082, -0.010];
        } else if thumb_ext && !idx_ext && !mid_ext && !rng_ext && !pnk_ext && !thumb_down {
            // Upright ThumbsUp: thumb points straight up (-y) from a sideways fist.
            w[1] = [-0.015, -0.025, 0.0];
            w[2] = [-0.022, -0.055, 0.0];
            w[3] = [-0.024, -0.085, 0.0];
            w[4] = [-0.024, -0.115, 0.0];
        } else if thumb_ext {
            w[1] = [-0.025, -0.020, 0.0];
            w[2] = [-0.046, -0.042, 0.0];
            w[3] = [-0.068, -0.066, 0.0];
            w[4] = [-0.088, -0.090, 0.0];
        } else {
            w[1] = [-0.022, -0.022, 0.0];
            w[2] = [-0.028, -0.048, -0.010];
            w[3] = [-0.015, -0.065, -0.018];
            w[4] = [0.002, -0.068, -0.020];
        }

        let mut lm_img_norm = [[0.75f32, 0.60f32]; 21];
        for k in 0..21 {
            let y_sign = if thumb_down { -1.0 } else { 1.0 };
            lm_img_norm[k] = [0.75 + w[k][0] * 1.5, 0.65 + y_sign * w[k][1] * 1.5];
        }
        if thumb_down {
            lm_img_norm[2] = [0.70, 0.60];
            lm_img_norm[4] = [0.70, 0.78]; // pointing downward
        }
        lm_img_norm[8] = img_tip8;
        lm_img_norm[6] = [img_tip8[0], img_tip8[1] + 0.05];

        let mut lm_crop = [[0.0f32; 3]; 21];
        for k in 0..21 {
            lm_crop[k] = [
                112.0 + w[k][0] * 700.0,
                140.0 + w[k][1] * 700.0,
                w[k][2] * 700.0,
            ];
        }

        HandKeypoints {
            lm_crop,
            lm_img_norm,
            img_aspect: 16.0 / 9.0,
            lm_world: w,
            confidence: 0.95,
            handedness: 0.5,
        }
    }

    #[test]
    fn studio_ten_extra_poses_require_confident_landmarks_and_one_hold() {
        for (pose, mask) in [
            (HandGesture::Fist, 0),
            (HandGesture::Three, 14),
            (HandGesture::Horns, 18),
            (HandGesture::Love, 19),
        ] {
            let mut h = make_test_hand_keypoints(
                mask & 1 != 0,
                mask & 2 != 0,
                mask & 4 != 0,
                mask & 8 != 0,
                mask & 16 != 0,
                false,
                false,
                [0.7, 0.42],
            );
            if mask == 0 {
                h.lm_img_norm[8] = [0.71, 0.57];
                h.lm_img_norm[6] = [0.70, 0.49];
            }
            let feats = extract_keypoint_features(&h).unwrap();
            assert_eq!(extra_pose(&h, &feats), Some(pose), "{pose:?} {feats:?}");
            let mut d = GestureDetector::with_mode(GestureMode::StudioTen);
            let mut hits = 0;
            for _ in 0..28 {
                let e = d.detect_from_keypoints_dt(&[h], None, None, 100);
                if e.triggered {
                    hits += 1;
                    assert_eq!(e.gesture, pose);
                }
            }
            assert_eq!(hits, 1, "{pose:?}");
            h.confidence = 0.42;
            assert_eq!(extra_pose(&h, &feats), None);
        }
    }
    #[test]
    fn conflicting_hands_cancel_partial_hold_regardless_of_order() {
        let palm =
            make_test_hand_keypoints(true, true, true, true, true, false, false, [0.25, 0.42]);
        let peace =
            make_test_hand_keypoints(false, true, true, false, false, false, false, [0.72, 0.42]);
        for dt in [16, 33, 66] {
            let mut det = GestureDetector::with_mode(GestureMode::CoreThree);
            for _ in 0..(400 / dt) {
                assert!(
                    !det.detect_from_keypoints_dt(&[palm], None, None, dt)
                        .triggered
                );
            }
            for n in 0..100 {
                let pair = if n % 2 == 0 {
                    [palm, peace]
                } else {
                    [peace, palm]
                };
                let event = det.detect_from_keypoints_dt(&pair, None, None, dt);
                assert!(event.ambiguous && !event.triggered);
            }
            let mut count = 0;
            for n in 1..=200 {
                if det
                    .detect_from_keypoints_dt(&[palm], None, None, dt)
                    .triggered
                {
                    assert!(n * dt >= 500);
                    count += 1;
                }
            }
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn keypoint_mlp_classifies_all_six_and_rejects_clutter_and_mute() {
        let mut det = GestureDetector::with_mode(GestureMode::AllSix);

        // Realistic ThumbsUp skeleton (sideways fist facing camera, thumb extended upward).
        let _thumbs_up_kp = HandKeypoints {
            lm_crop: [
                [91.4, 163.0, 0.0],
                [123.2, 138.7, 0.4],
                [144.3, 103.1, -5.3],
                [146.3, 73.0, -10.0],
                [136.1, 47.6, -14.4],
                [140.7, 115.8, -27.0],
                [144.2, 63.2, -33.2],
                [139.3, 42.5, -31.2],
                [137.1, 39.8, -29.1],
                [112.3, 122.8, -29.3],
                [109.7, 60.5, -37.7],
                [108.4, 41.2, -33.9],
                [111.4, 43.7, -30.0],
                [82.9, 127.4, -29.4],
                [77.0, 66.8, -35.3],
                [76.7, 52.1, -29.4],
                [81.5, 55.6, -24.4],
                [52.5, 131.0, -28.9],
                [44.9, 82.2, -32.5],
                [47.6, 68.7, -28.8],
                [54.6, 69.8, -25.5],
            ],
            lm_img_norm: [
                [0.625, 0.722],
                [0.590, 0.681],
                [0.540, 0.655],
                [0.499, 0.654],
                [0.466, 0.670],
                [0.558, 0.659],
                [0.486, 0.658],
                [0.459, 0.666],
                [0.455, 0.669],
                [0.569, 0.697],
                [0.485, 0.705],
                [0.459, 0.708],
                [0.462, 0.703],
                [0.577, 0.736],
                [0.496, 0.749],
                [0.476, 0.750],
                [0.480, 0.743],
                [0.584, 0.777],
                [0.519, 0.791],
                [0.500, 0.788],
                [0.501, 0.779],
            ],
            img_aspect: 16.0 / 9.0,
            lm_world: [
                [-0.0083, 0.0332, 0.0806],
                [0.0140, 0.0092, 0.0645],
                [0.0195, -0.0076, 0.0503],
                [0.0211, -0.0296, 0.0214],
                [0.0152, -0.0418, 0.0011],
                [0.0173, -0.0065, 0.0025],
                [0.0199, -0.0314, -0.0013],
                [0.0159, -0.0452, 0.0156],
                [0.0150, -0.0437, 0.0387],
                [0.0063, -0.0012, -0.0043],
                [0.0011, -0.0276, -0.0019],
                [0.0002, -0.0444, 0.0216],
                [0.0052, -0.0405, 0.0385],
                [-0.0115, 0.0036, -0.0047],
                [-0.0201, -0.0258, -0.0013],
                [-0.0190, -0.0393, 0.0155],
                [-0.0146, -0.0342, 0.0387],
                [-0.0327, 0.0064, 0.0029],
                [-0.0384, -0.0176, 0.0079],
                [-0.0364, -0.0309, 0.0183],
                [-0.0309, -0.0234, 0.0308],
            ],
            confidence: 0.95,
            handedness: 0.5,
        };

        let cases = [
            (
                "OpenPalm",
                make_test_hand_keypoints(true, true, true, true, true, false, false, [0.72, 0.42]),
                HandGesture::OpenPalm,
            ),
            (
                "PeaceV",
                make_test_hand_keypoints(
                    false,
                    true,
                    true,
                    false,
                    false,
                    false,
                    false,
                    [0.72, 0.42],
                ),
                HandGesture::PeaceV,
            ),
            (
                "IndexPoint",
                make_test_hand_keypoints(
                    false,
                    true,
                    false,
                    false,
                    false,
                    false,
                    false,
                    [0.75, 0.42],
                ),
                HandGesture::IndexPoint,
            ),
            (
                "ShakaCall",
                make_test_hand_keypoints(
                    true,
                    false,
                    false,
                    false,
                    true,
                    false,
                    false,
                    [0.75, 0.58],
                ),
                HandGesture::ShakaCall,
            ),
            (
                "PinchOk",
                make_test_hand_keypoints(false, false, true, true, true, true, false, [0.68, 0.50]),
                HandGesture::PinchOk,
            ),
            (
                "Fist_Neg",
                make_test_hand_keypoints(
                    false,
                    false,
                    false,
                    false,
                    false,
                    false,
                    false,
                    [0.75, 0.60],
                ),
                HandGesture::None,
            ),
            (
                "Dislike_Neg",
                make_test_hand_keypoints(
                    true,
                    false,
                    false,
                    false,
                    false,
                    false,
                    true,
                    [0.75, 0.60],
                ),
                HandGesture::None,
            ),
        ];

        for (name, kp, expected) in cases {
            let mut studio = GestureDetector::with_mode(GestureMode::StudioTen);
            let studio_event = studio.detect_from_keypoints_dt(&[kp], None, None, 33);
            assert_eq!(
                studio_event.gesture, expected,
                "Studio 10 misidentified {name}"
            );
            det.reset();
            let ev = det.detect_from_keypoints_dt(&[kp], None, None, 33);
            assert_eq!(
                ev.gesture, expected,
                "{name} expected {expected:?}, got {:?}",
                ev.gesture
            );
        }

        // YuNet mouth-landmark guard must suppress IndexPoint held over the mouth ("mute").
        det.reset();
        let face = Some(FaceRect::new(0.40, 0.20, 0.20, 0.32, 0.92));
        let lm5 = [
            (0.46, 0.30),
            (0.54, 0.30),
            (0.50, 0.36),
            (0.47, 0.43),
            (0.53, 0.43),
        ];
        let mute_kp = make_test_hand_keypoints(
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            [0.50, 0.43], // fingertip directly on mouth!
        );
        let ev_mute = det.detect_from_keypoints_dt(&[mute_kp], face, Some(&lm5), 33);
        assert_eq!(
            ev_mute.gesture,
            HandGesture::None,
            "mute pose over mouth must be suppressed"
        );
    }

    #[test]
    fn purerust_fallback_rejects_skin_wall_and_symmetric_oval_thumbs_up() {
        let (w, h) = (320, 180);
        // Full skin-toned wall (>38% of grid)
        let mut wall = vec![0u8; w * h * 4];
        for px in wall.chunks_exact_mut(4) {
            px.copy_from_slice(&[120, 150, 210, 255]);
        }
        let mut det = GestureDetector::with_mode(GestureMode::AllSix);
        assert_eq!(
            det.detect_with_dt(&wall, w, h, None, 33).gesture,
            HandGesture::None
        );

        // Symmetric oval blob (empty forearm / face edge) must NOT default to ThumbsUp.
        let mut oval = make_background(w, h);
        draw_ellipse(
            &mut oval,
            (w, h),
            (220.0, 110.0),
            (24.0, 30.0),
            0.0,
            (210, 150, 120),
        );
        det.reset();
        let ev = det.detect_with_dt(&oval, w, h, None, 33);
        assert_ne!(
            ev.gesture,
            HandGesture::ThumbsUp,
            "symmetric oval must not false-trigger ThumbsUp"
        );
    }

    #[test]
    fn detector_new_defaults_to_core_three() {
        let det = GestureDetector::new();
        assert_eq!(det.mode(), GestureMode::CoreThree);
    }

    #[test]
    fn gap_cannot_finish_hold_or_count_as_release() {
        let mut detector = GestureDetector::with_mode(GestureMode::CoreThree);
        let palm = HandGesture::OpenPalm;
        for dt in [100, 100, 100, 100, 800, 100] {
            assert!(
                !detector
                    .advance_temporal_state(palm, 1., 0.4, 0.3, false, 0.6, dt)
                    .triggered
            );
        }
        assert!(detector.hold_progress() <= 0.21);
        detector.require_release();
        detector.advance_temporal_state(HandGesture::None, 0., 0.4, 0.3, false, 0.6, 900);
        for _ in 0..10 {
            assert!(
                !detector
                    .advance_temporal_state(palm, 1., 0.4, 0.3, false, 0.6, 100)
                    .triggered
            );
        }
    }

    #[test]
    fn keypoint_prototype_bank_stores_and_matches() {
        let mut bank = GesturePrototypeBank::default();
        assert_eq!(bank.total_count(), 0);

        let kp = make_test_hand_keypoints(true, true, true, true, true, false, false, [0.75, 0.45]);
        let feats = extract_keypoint_features(&kp).expect("extract 34-D feats");
        let mut detector = GestureDetector::with_mode(GestureMode::CoreThree);
        let mut staged = GesturePrototypeBank::default();
        detector.swap_bank(&mut staged);
        assert!(detector.capture_hand(HandGesture::OpenPalm, &[kp]));
        detector.swap_bank(&mut staged);
        assert_eq!(detector.prototype_bank().total_count(), 0);
        assert_eq!(staged.total_count(), 1);
        let mut invalid = kp;
        invalid.confidence = 0.4;
        assert!(!detector.capture_hand(HandGesture::OpenPalm, &[invalid]));
        assert!(!detector.capture_hand(HandGesture::OpenPalm, &[kp, kp]));
        for _ in 0..5 {
            assert!(detector.capture_hand(HandGesture::OpenPalm, &[kp]));
        }
        assert_eq!(detector.prototype_bank().active_counts(true), [5, 0, 0]);
        assert_eq!(detector.prototype_bank().active_counts(false), [0; 3]);
        detector.require_release();
        for _ in 0..100 {
            assert!(
                !detector
                    .detect_from_keypoints_dt(&[kp], None, None, 100)
                    .triggered
            );
        }
        assert!(bank.add_kp_sample(HandGesture::OpenPalm, &feats));
        assert_eq!(bank.count_for(HandGesture::OpenPalm), 1);

        let (g, sim) = bank
            .classify_kp(&feats, GestureMode::CoreThree)
            .expect("calibrated kp match");
        assert_eq!(g, HandGesture::OpenPalm);
        assert!(sim > 0.99);

        bank.clear_gesture(HandGesture::OpenPalm);
        assert_eq!(bank.total_count(), 0);
        assert!(bank.classify_kp(&feats, GestureMode::CoreThree).is_none());
    }

    #[test]
    fn face_mouth_exclusion_guards_all_gestures() {
        let mut det = GestureDetector::with_mode(GestureMode::CoreThree);
        let face = Some(FaceRect::new(0.40, 0.25, 0.20, 0.28, 0.95));
        let lm5 = [
            (0.45, 0.34),
            (0.55, 0.34),
            (0.50, 0.40),
            (0.46, 0.46),
            (0.54, 0.46),
        ];
        // OpenPalm held squarely over the face/mouth zone must be suppressed.
        let palm_on_face =
            make_test_hand_keypoints(true, true, true, true, true, false, false, [0.50, 0.44]);
        for _ in 0..25 {
            let ev = det.detect_from_keypoints_dt(&[palm_on_face], face, Some(&lm5), 33);
            assert_eq!(
                ev.gesture,
                HandGesture::None,
                "OpenPalm over face/mouth must be suppressed"
            );
        }
    }
}
