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

use crate::face_detect::{is_skin_rgb, FaceRect, MAX_GRID_CELLS, MAX_GRID_H, MAX_GRID_W};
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
}

impl Default for GestureEvent {
    fn default() -> Self {
        Self {
            gesture: HandGesture::None,
            confidence: 0.0,
            center_x: 0.5,
            center_y: 0.5,
            triggered: false,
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
/// Nominal step duration used by legacy [`GestureDetector::detect`] without explicit `dt_ms`.
const DEFAULT_DETECT_DT_MS: u32 = 84;
/// Fixed upper bound on hand candidates (zero heap growth on noisy frames).
const MAX_HAND_CANDIDATES: usize = 32;
/// Number of angular bins in the 360° radial contour profile around `(palm_cx, palm_cy)`.
const NUM_RADIAL_BINS: usize = 36;
/// Dimension of the rotation- and scale-invariant hand feature vector.
const N_FEATURES: usize = 22;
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

/// Feature standardization means (computed strictly from the stratified training split).
const FEAT_MEAN: [f32; N_FEATURES] = [
    1.3641889,
    0.52604777,
    0.7969758,
    0.320537,
    0.4,
    0.8431406,
    0.25783476,
    0.31108484,
    0.22991498,
    0.3959276,
    1.0440034,
    -0.18338469,
    1.2327734,
    0.43558154,
    0.09401458,
    0.019084197,
    0.06410257,
    0.26923078,
    0.15384616,
    0.12820514,
    0.23076923,
    0.15384616,
];
/// Feature standardization scales (computed strictly from the stratified training split).
const FEAT_STD: [f32; N_FEATURES] = [
    0.47618937,
    0.11300928,
    0.105305955,
    0.11457772,
    0.26409012,
    0.2110743,
    0.29099253,
    0.32136905,
    0.27081138,
    0.19479366,
    0.9515084,
    1.225698,
    0.64989346,
    0.18411633,
    0.22066638,
    0.05,
    0.24493554,
    0.44356006,
    0.36080143,
    0.33431807,
    0.4213253,
    0.36080128,
];
/// Calibrated L2-regularized multinomial logistic weights `[N_CLASSES][N_FEATURES]` (lambda = 0.025).
const CLF_WEIGHTS: [[f32; N_FEATURES]; N_CLASSES] = [
    [
        -0.22131123,
        0.41512555,
        0.37474012,
        0.3688652,
        -0.037654784,
        -0.36912718,
        0.16393906,
        -0.081962824,
        -0.012982987,
        -0.12347362,
        -0.19774584,
        0.043924276,
        -0.009260156,
        -0.2884173,
        -0.16041285,
        -0.14466378,
        0.38580802,
        -0.09963337,
        -0.077178776,
        0.2035154,
        -0.07714415,
        -0.16073823,
    ],
    [
        -0.00088138017,
        -0.098509274,
        -0.115922086,
        -0.19636966,
        0.47978598,
        -0.05087714,
        0.20118634,
        -0.020199696,
        0.0014404549,
        0.68824595,
        0.3629352,
        -0.28279424,
        0.103942916,
        -0.26474035,
        -0.054673728,
        -0.04811645,
        -0.016000494,
        -0.11787146,
        -0.18122704,
        -0.11090743,
        0.42359784,
        -0.054891758,
    ],
    [
        0.18089114,
        0.17891306,
        -0.18863364,
        0.039428446,
        -0.044697445,
        0.07588973,
        -0.047154386,
        0.40858737,
        -0.22245358,
        -0.055847276,
        0.23048082,
        0.109364934,
        0.01812338,
        0.07372924,
        -0.0726013,
        -0.064674586,
        -0.039810278,
        -0.28276706,
        0.8937254,
        -0.16236623,
        -0.2529303,
        -0.07326595,
    ],
    [
        0.52029616,
        -0.24150833,
        -0.19973563,
        -0.13860887,
        -0.0927328,
        0.4329289,
        -0.0975856,
        -0.21389985,
        -0.5474141,
        -0.4020675,
        0.31189904,
        -0.37415335,
        -0.35925016,
        0.5133371,
        -0.0096457675,
        -0.008275474,
        0.0001962512,
        0.23186894,
        -0.2390936,
        -0.010096919,
        -0.022766821,
        -0.010151681,
    ],
    [
        -0.31782803,
        -0.3404673,
        -0.32823926,
        -0.22877806,
        -0.08400455,
        0.13570777,
        0.18315703,
        0.2275343,
        -0.23582931,
        -0.2903602,
        -0.5010006,
        0.5004464,
        0.27384385,
        -0.110835515,
        -0.021746,
        -0.019153193,
        -0.0815344,
        -0.0346041,
        -0.19857852,
        0.2990846,
        0.035315324,
        -0.021900069,
    ],
    [
        0.019014131,
        0.13295904,
        0.030403804,
        0.20191787,
        -0.12741743,
        -0.2877248,
        -0.16503504,
        -0.15314448,
        0.02000148,
        0.17543422,
        -0.10940798,
        0.016903583,
        -0.02526588,
        -0.0860421,
        0.50045174,
        0.44160616,
        -0.11272475,
        -0.14621058,
        -0.0807617,
        -0.081161484,
        -0.076025106,
        0.5010165,
    ],
    [
        -0.1801809,
        -0.046512753,
        0.4273866,
        -0.04645492,
        -0.09327896,
        0.063202724,
        -0.23850746,
        -0.16691487,
        0.9972379,
        0.00806766,
        -0.09716054,
        -0.0136916805,
        -0.0021339706,
        0.16296904,
        -0.18137221,
        -0.15672271,
        -0.13593438,
        0.44921756,
        -0.11688594,
        -0.138068,
        -0.030046877,
        -0.18006882,
    ],
];
/// Calibrated L2-regularized multinomial logistic biases `[N_CLASSES]`.
const CLF_BIAS: [f32; N_CLASSES] = [
    -0.4821557,
    0.063690044,
    0.38822848,
    -0.5122641,
    -0.10594361,
    -0.09340665,
    0.74185,
];

/// Minimum calibrated top-class probability required to emit a non-`None` gesture.
const SCORE_THRESHOLD_ALL_SIX: f32 = 0.42;
const SCORE_THRESHOLD_CORE_THREE: f32 = 0.48;
/// Minimum probability margin `P(top1) - P(top2)` required to reject ambiguous poses.
const MARGIN_THRESHOLD_ALL_SIX: f32 = 0.10;
const MARGIN_THRESHOLD_CORE_THREE: f32 = 0.14;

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

    current_candidate: HandGesture,
    held_ms: u32,
    cooldown_remaining_ms: u32,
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

            current_candidate: HandGesture::None,
            held_ms: 0,
            cooldown_remaining_ms: 0,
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
        if self.current_candidate == HandGesture::None || self.cooldown_remaining_ms > 0 {
            return 0.0;
        }
        (self.held_ms as f32 / self.debounce_ms.max(1) as f32).clamp(0.0, 1.0)
    }

    /// Returns the currently held candidate gesture being debounced (`None` if idle or in cooldown).
    pub fn active_candidate(&self) -> Option<HandGesture> {
        if self.current_candidate == HandGesture::None || self.cooldown_remaining_ms > 0 {
            None
        } else {
            Some(self.current_candidate)
        }
    }

    /// Resets gesture detection state and wall-clock debouncers.
    pub fn reset(&mut self) {
        self.current_candidate = HandGesture::None;
        self.held_ms = 0;
        self.cooldown_remaining_ms = 0;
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
        let dt_ms = dt_ms.min(1000);
        if width == 0 || height == 0 || bgra.len() < width * height * 4 {
            self.cooldown_remaining_ms = self.cooldown_remaining_ms.saturating_sub(dt_ms);
            return GestureEvent::default();
        }

        self.cooldown_remaining_ms = self.cooldown_remaining_ms.saturating_sub(dt_ms);

        // Determine downscaled grid dimensions clamped strictly within [MAX_GRID_W, MAX_GRID_H]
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
            return GestureEvent::default();
        }

        // Compute face + neck column exclusion bounds in grid coordinates.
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

        // 1. Skin-chrominance segmentation masking out face + neck column
        for gy in 0..grid_h {
            let in_face_y = gy >= face_gy0 && gy <= face_gy1;
            let in_neck_y = gy > face_gy1 && gy <= neck_gy1;
            let py = ((gy as f32 + 0.5) * step_y) as usize;
            let row_offset = py.min(height - 1) * width * 4;
            let grid_row = gy * grid_w;

            for gx in 0..grid_w {
                let cell_idx = grid_row + gx;
                if (in_face_y && gx >= face_gx0 && gx <= face_gx1)
                    || (in_neck_y && gx >= neck_gx0 && gx <= neck_gx1)
                {
                    self.skin_mask[cell_idx] = 0;
                    continue;
                }

                let px = ((gx as f32 + 0.5) * step_x) as usize;
                let px_idx = row_offset + px.min(width - 1) * 4;

                let b = bgra[px_idx];
                let g = bgra[px_idx + 1];
                let r = bgra[px_idx + 2];

                let (is_skin, _) = is_skin_rgb(r, g, b);
                self.skin_mask[cell_idx] = if is_skin { 1 } else { 0 };
            }
        }

        // 2. Morphological filter: clean isolated 1-cell noise while preserving slender fingers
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
                    self.filtered_mask[idx] = if neighbors >= 2 { 1 } else { 0 };
                } else {
                    self.filtered_mask[idx] = if neighbors >= 6 { 1 } else { 0 };
                }
            }
        }

        // 3. Connected components blob extraction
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

                // Minimum candidate hand size: at least 3% of grid dimensions, >= 12 pixels.
                // Allow taller raw aspect (up to 5.5) because attached forearms elongate raw blobs
                // before Chamfer forearm severing trims them to the hand.
                let min_dim = (grid_w.min(grid_h) / 30).max(3);
                if bw >= min_dim && bh >= min_dim && pixel_count >= 12 {
                    let aspect = bh as f32 / bw as f32;
                    let fill = pixel_count as f32 / (bw * bh) as f32;

                    if (0.45..=5.50).contains(&aspect) && (0.10..=0.95).contains(&fill) {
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

        // 4. Extract geometric features (Chamfer palm-center + forearm severing + PCA + 36-bin
        //    radial contour + convex hull + enclosed hole) and evaluate calibrated classifier.
        let mut best_gesture = HandGesture::None;
        let mut best_conf = 0.0f32;
        let mut best_cx = 0.5f32;
        let mut best_cy = 0.5f32;

        for cand_idx in 0..self.candidates.len() {
            let cand = self.candidates[cand_idx];
            let Some((feats, cx_norm, cy_norm, portrait_head_likely)) =
                self.extract_hand_features(cand, grid_w, grid_h, face.is_none())
            else {
                continue;
            };

            // When face == None, guard against bare head/neck in the upper-center portrait band
            // unless the blob exhibits clear hand-finger or ring-loop structure.
            if portrait_head_likely {
                continue;
            }

            let (gesture, confidence) = classify_features(&feats, self.mode);
            if gesture != HandGesture::None && confidence > best_conf {
                best_conf = confidence;
                best_gesture = gesture;
                best_cx = cx_norm;
                best_cy = cy_norm;
            }
        }

        // 5. Wall-clock millisecond debouncing and rising-edge trigger with refractory cooldown
        let min_conf = match self.mode {
            GestureMode::CoreThree => SCORE_THRESHOLD_CORE_THREE,
            GestureMode::AllSix => SCORE_THRESHOLD_ALL_SIX,
        };
        let mut triggered = false;
        if self.cooldown_remaining_ms > 0 {
            // Do not accumulate hold time while in refractory cooldown so a continuously held
            // hand requires a fresh `debounce_ms` hold after cooldown expires.
            self.held_ms = 0;
        } else if best_gesture != HandGesture::None && best_conf >= min_conf {
            if best_gesture == self.current_candidate {
                self.held_ms = self.held_ms.saturating_add(dt_ms);
            } else {
                self.current_candidate = best_gesture;
                self.held_ms = dt_ms;
            }

            if self.held_ms >= self.debounce_ms {
                triggered = true;
                self.cooldown_remaining_ms = self.cooldown_ms;
                self.held_ms = 0;
            }
        } else {
            self.held_ms = 0;
            self.current_candidate = HandGesture::None;
        }

        GestureEvent {
            gesture: best_gesture,
            confidence: best_conf,
            center_x: best_cx,
            center_y: best_cy,
            triggered,
        }
    }

    /// Extracts the 18D rotation- and scale-invariant feature vector for one candidate blob,
    /// returning `(features, norm_cx, norm_cy, portrait_head_likely)`.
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

        // B. Fast integer 3-4 Chamfer Distance Transform on (skin | enclosed_hole) mask
        //    so ring-shaped PinchOk centers cleanly at the loop while solid palms find max inscribed R_palm.
        const INF_D: u16 = 30_000;
        for gy in cand.min_gy..=cand.max_gy {
            let row = gy * grid_w;
            for gx in cand.min_gx..=cand.max_gx {
                let idx = row + gx;
                if self.filtered_mask[idx] == 1 || self.hole_mask[idx] == 1 {
                    let mut d = INF_D;
                    if gx > cand.min_gx {
                        d = d.min(self.dist_map[idx - 1].saturating_add(3));
                    } else {
                        d = d.min(3);
                    }
                    if gy > cand.min_gy {
                        d = d.min(self.dist_map[idx - grid_w].saturating_add(3));
                    } else {
                        d = d.min(3);
                    }
                    if gx > cand.min_gx && gy > cand.min_gy {
                        d = d.min(self.dist_map[idx - grid_w - 1].saturating_add(4));
                    } else {
                        d = d.min(4);
                    }
                    if gx < cand.max_gx && gy > cand.min_gy {
                        d = d.min(self.dist_map[idx - grid_w + 1].saturating_add(4));
                    } else {
                        d = d.min(4);
                    }
                    self.dist_map[idx] = d;
                } else {
                    self.dist_map[idx] = 0;
                }
            }
        }

        let mut max_d = 0u16;
        let touches_bottom = cand.max_gy + 1 >= grid_h;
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
                } else {
                    d = d.min(3);
                }
                if gy < cand.max_gy {
                    d = d.min(self.dist_map[idx + grid_w].saturating_add(3));
                } else if !touches_bottom {
                    d = d.min(3);
                }
                if gx < cand.max_gx && gy < cand.max_gy {
                    d = d.min(self.dist_map[idx + grid_w + 1].saturating_add(4));
                } else if !touches_bottom {
                    d = d.min(4);
                }
                if gx > cand.min_gx && gy < cand.max_gy {
                    d = d.min(self.dist_map[idx + grid_w - 1].saturating_add(4));
                } else if !touches_bottom {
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

        // Locate palm center `(palm_cx, palm_cy)` from the upper plateau of max Chamfer distance
        // (avoids forearm near bottom edge dragging `palm_cy` down).
        let plateau_high = ((max_d as u32 * 88) / 100).max(1) as u16;
        let plateau_low = ((max_d as u32 * 82) / 100).max(1) as u16;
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
        let max_plateau_gy = (top_plateau_gy + (max_d as usize / 2).max(4)).min(cand.max_gy);

        let mut pcx_sum = 0.0f32;
        let mut pcy_sum = 0.0f32;
        let mut p_cnt = 0.0f32;
        for gy in top_plateau_gy..=max_plateau_gy {
            let row = gy * grid_w;
            for gx in cand.min_gx..=cand.max_gx {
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
        let palm_cx = pcx_sum / p_cnt;
        let palm_cy = pcy_sum / p_cnt;
        let r_palm = (max_d as f32 / 3.0).max(1.5);

        // C. Sever forearm/wrist pixels below `palm_cy + 1.45 * R_palm`.
        let sever_gy = ((palm_cy + 1.45 * r_palm).floor() as usize).min(cand.max_gy);
        if sever_gy < cand.min_gy + 2 {
            return None;
        }

        let mut sev_min_gx = cand.max_gx;
        let mut sev_max_gx = cand.min_gx;
        let mut sev_min_gy = sever_gy;
        let mut sev_max_gy = cand.min_gy;
        let mut sev_pixels = 0usize;
        let mut sev_hole_cells = 0usize;
        let mut hole_perim = 0usize;
        let mut sum_x = 0.0f32;
        let mut sum_y = 0.0f32;

        for gy in cand.min_gy..=sever_gy {
            let row = gy * grid_w;
            for gx in cand.min_gx..=cand.max_gx {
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
                    if gx == cand.min_gx || self.hole_mask[idx - 1] == 0 {
                        hole_perim += 1;
                    }
                    if gx == cand.max_gx || self.hole_mask[idx + 1] == 0 {
                        hole_perim += 1;
                    }
                    if gy == cand.min_gy || self.hole_mask[idx - grid_w] == 0 {
                        hole_perim += 1;
                    }
                    if gy == sever_gy || self.hole_mask[idx + grid_w] == 0 {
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

        // D. PCA principal-axis & excess-radius orientation alignment (`±35°` tilt invariance).
        let mut cxx = 0.0f32;
        let mut cxy = 0.0f32;
        let mut cyy = 0.0f32;
        let mut exc_vx = 0.0f32;
        let mut exc_vy = 0.0f32;

        for gy in sev_min_gy..=sev_max_gy {
            let row = gy * grid_w;
            for gx in sev_min_gx..=sev_max_gx {
                if self.filtered_mask[row + gx] == 1 {
                    let mx = gx as f32 - mean_x;
                    let my = gy as f32 - mean_y;
                    cxx += mx * mx;
                    cxy += mx * my;
                    cyy += my * my;

                    let dx = gx as f32 - palm_cx;
                    let dy = gy as f32 - palm_cy;
                    let r = (dx * dx + dy * dy).sqrt();
                    if r > 1.15 * r_palm && dy < 0.35 * r {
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
        if pca_angle.sin() > 0.0 {
            pca_angle -= PI;
        }
        let pca_tilt = wrap_angle(pca_angle + FRAC_PI_2);

        let exc_len = (exc_vx * exc_vx + exc_vy * exc_vy).sqrt();
        // Use PCA major axis only when strongly elongated (`eig_ratio > 2.0`, e.g. IndexPoint /
        // PeaceV) so compact ThumbsUp fists are never rotated onto their lateral thumb; for wider
        // or symmetric shapes, use wrist-to-excess-finger orientation (tracks ShakaCall/OpenPalm
        // tilt up to ±35° cleanly).
        let theta_hand = if eig_ratio > 2.05 && pca_tilt.abs() <= 0.72 {
            pca_angle
        } else if exc_len > 1e-3 && eig_ratio < 1.35 {
            let exc_tilt = wrap_angle(exc_vy.atan2(exc_vx) + FRAC_PI_2);
            -FRAC_PI_2 + exc_tilt.clamp(-0.62, 0.62)
        } else {
            -FRAC_PI_2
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

        let single_lateral_flag = if !has_hole && peaks == 1 && single_peak_angle_deg >= 20.0 {
            1.0
        } else {
            0.0
        };
        let single_central_flag = if !has_hole && peaks == 1 && single_peak_angle_deg < 20.0 {
            1.0
        } else {
            0.0
        };
        let two_narrow_flag = if !has_hole && peaks == 2 && peak_span_deg < 72.0 {
            1.0
        } else {
            0.0
        };
        let two_wide_flag = if !has_hole && peaks == 2 && peak_span_deg >= 72.0 {
            1.0
        } else {
            0.0
        };
        let multi_peaks_flag = if !has_hole && peaks >= 3 { 1.0 } else { 0.0 };
        let has_hole_flag = if has_hole { 1.0 } else { 0.0 };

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

/// Evaluates the calibrated L2-regularized multinomial logistic classifier with rejection margin.
fn classify_features(feats: &[f32; N_FEATURES], mode: GestureMode) -> (HandGesture, f32) {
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

    classify_from_probs(&probs, mode)
}

fn classify_from_probs(probs: &[f32; N_CLASSES], mode: GestureMode) -> (HandGesture, f32) {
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
    if raw_gesture == HandGesture::None
        || top1_p < score_thresh
        || (top1_p - top2_p) < margin_thresh
    {
        return (HandGesture::None, 0.0);
    }

    let mapped = match (mode, raw_gesture) {
        (
            GestureMode::CoreThree,
            HandGesture::IndexPoint | HandGesture::PinchOk | HandGesture::ThumbsUp,
        ) => {
            return (HandGesture::None, 0.0);
        }
        (_, g) => g,
    };

    (mapped, top1_p.clamp(0.0, 1.0))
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
        let mut bgra = make_background(w, h);
        draw_skin_rect(&mut bgra, w, 140, 180, 130, 180);
        draw_skin_rect(&mut bgra, w, 154, 166, 60, 130);

        let ev1 = detector.detect_with_dt(&bgra, w, h, None, 100);
        assert!(!ev1.triggered);

        let ev2 = detector.detect_with_dt(&bgra, w, h, None, 100);
        assert!(ev2.triggered);

        for _ in 0..9 {
            let ev = detector.detect_with_dt(&bgra, w, h, None, 100);
            assert!(!ev.triggered);
        }

        let _ = detector.detect_with_dt(&bgra, w, h, None, 100);
        let ev_again = detector.detect_with_dt(&bgra, w, h, None, 100);
        assert!(ev_again.triggered);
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
            assert_eq!(
                classify_from_probs(&probs, GestureMode::CoreThree),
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
}
