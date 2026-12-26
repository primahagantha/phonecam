//! 100% local, offline, zero-telemetry AI Vision Engine & Async Vision Worker.
//!
//! Supports optional dynamically-loaded ONNX Runtime (`onnxruntime.dll` / `libonnxruntime.so` /
//! `libonnxruntime.dylib`) with Windows DirectML GPU acceleration and CPU fallback for:
//! - **YuNet Face Detection** (`yunet.onnx` / `face_detection_yunet_2023mar.onnx`, ~230 KB)
//! - **MediaPipe Selfie Segmentation Landscape** (`selfie_segmenter.onnx` /
//!   `selfie_segmenter_landscape.onnx`, ~454 KB, `256×144` person foreground alpha matte)
//!
//! When `onnxruntime.dll` or model files are absent (e.g. minimal install, CI, or unit tests),
//! [`LocalVisionEngine`] initializes cleanly into [`MlBackendStatus::FastCpuFallback`] and falls
//! back transparently to [`FaceDetector`] without panicking or failing startup.
//!
//! [`AsyncVisionPipeline`] runs all inference off the 60 FPS video decode thread on a dedicated
//! `phonecam-vision` worker fed by a pre-allocated triple-buffered `320×180` upright mailbox
//! (`try_lock`, dropping intermediate frames when busy so 60 FPS decode/publish NEVER stalls).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ort::environment::Environment;
use ort::ep;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::{TensorRef, ValueType};
use serde::{Deserialize, Serialize};

use crate::face_detect::{is_skin_ycbcr, FaceDetector, FaceRect};
use crate::gesture::{
    GestureDetector, GestureEvent, GestureMode, GesturePrototypeBank, HandGesture, HandKeypoints,
};

/// Five YuNet facial landmarks `[right_eye, left_eye, nose_tip, right_mouth, left_mouth]`
/// in normalized upright `[0.0, 1.0]` frame coordinates.
pub type FaceLandmarks5 = [(f32, f32); 5];

/// Canonical long-edge width of the pre-allocated async vision mailbox.
pub const VISION_MAILBOX_WIDTH: usize = 320;
/// Canonical short-edge height of the pre-allocated async vision mailbox.
pub const VISION_MAILBOX_HEIGHT: usize = 180;
/// Maximum byte capacity of one mailbox slot (`320 * 180 * 4 = 230,400` bytes).
const MAILBOX_MAX_BYTES: usize = VISION_MAILBOX_WIDTH * VISION_MAILBOX_HEIGHT * 4;

/// Canonical width of the person foreground alpha matte output (`256×144`).
pub const MATTE_WIDTH: usize = 256;
/// Canonical height of the person foreground alpha matte output (`256×144`).
pub const MATTE_HEIGHT: usize = 144;
/// Byte count of one canonical segmentation matte (`256 * 144 = 36,864` bytes).
pub const MATTE_BYTES: usize = MATTE_WIDTH * MATTE_HEIGHT;

/// Explicit status label shown while Portrait Bokeh has no segmentation model:
/// blur still runs, but only as the oval fallback — never as segmented Portrait.
pub const FALLBACK_OVAL_BOKEH_LABEL: &str = "Fallback oval — segmentation unavailable";

/// Status label shown while a real segmentation matte is being produced.
pub const SEGMENTATION_MATTE_ACTIVE_LABEL: &str = "Segmentation matte active";

/// Default YuNet dynamic-input dimensions (exact multiples of FPN stride 32, ~16:9 aspect).
const YUNET_DEFAULT_WIDTH: usize = 320;
const YUNET_DEFAULT_HEIGHT: usize = 192;
const YUNET_DEFAULT_SCORE_THRESHOLD: f32 = 0.55;
const YUNET_NMS_IOU_THRESHOLD: f32 = 0.30;

/// Active local vision inference backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MlBackendStatus {
    /// ONNX Runtime accelerated by Windows DirectML (DX12 GPU / NPU).
    OnnxDirectMl,
    /// ONNX Runtime running locally on CPU (MLAS SIMD).
    OnnxCpu,
    /// Pure-Rust zero-dependency fallback (when ONNX Runtime DLL or models are not staged).
    #[default]
    FastCpuFallback,
}

impl MlBackendStatus {
    /// Human-readable backend status label for UI badges and diagnostics.
    pub const fn status_label(self) -> &'static str {
        match self {
            Self::OnnxDirectMl => "Local AI (ONNX DirectML)",
            Self::OnnxCpu => "Local AI (ONNX CPU)",
            Self::FastCpuFallback => "Fast CPU Fallback",
        }
    }

    const fn to_u8(self) -> u8 {
        match self {
            Self::OnnxDirectMl => 2,
            Self::OnnxCpu => 1,
            Self::FastCpuFallback => 0,
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            2 => Self::OnnxDirectMl,
            1 => Self::OnnxCpu,
            _ => Self::FastCpuFallback,
        }
    }
}

/// User-selectable AI compute policy so low-end devices can eliminate DirectML GPU load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VisionComputeMode {
    /// Pure-Rust heuristic CV only (0% GPU, zero ONNX sessions or runtime DLL loads).
    PureRustOnly,
    /// Local ONNX Runtime CPU EP with bounded threads (0% GPU/VRAM load; recommended default).
    #[default]
    CpuOnly,
    /// Prefer Windows DirectML GPU/NPU EP when available, with automatic fallback to CPU.
    AutoDirectMl,
}

impl VisionComputeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PureRustOnly => "pure_rust_only",
            Self::CpuOnly => "cpu_only",
            Self::AutoDirectMl => "auto_directml",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::PureRustOnly => "Light (Pure-Rust · 0% GPU)",
            Self::CpuOnly => "Balanced (ONNX CPU · 0% GPU)",
            Self::AutoDirectMl => "GPU (ONNX DirectML)",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pure_rust_only" | "pure_rust" | "light" | "eco" | "off" => Self::PureRustOnly,
            "auto_directml" | "directml" | "gpu" | "auto" => Self::AutoDirectMl,
            _ => Self::CpuOnly,
        }
    }
}

/// Configuration for [`LocalVisionEngine`] and [`AsyncVisionPipeline`].
#[derive(Debug, Clone)]
pub struct VisionConfig {
    /// Optional explicit path to `onnxruntime.dll` (or `.so`/`.dylib`) or its directory.
    pub ort_dylib_path: Option<PathBuf>,
    /// Optional explicit directory containing `yunet.onnx` and `selfie_segmenter.onnx`.
    pub model_dir: Option<PathBuf>,
    /// Gesture recognition repertoire (defaults to [`GestureMode::CoreThree`]).
    pub gesture_mode: GestureMode,
    /// Maximum background vision inference rate in Hz (defaults to `30`).
    pub max_fps: u32,
    /// Minimum YuNet confidence threshold (`0.0..=1.0`, defaults to `0.55`).
    pub face_score_threshold: f32,
    /// Forces [`MlBackendStatus::FastCpuFallback`] without touching ONNX Runtime (useful for tests).
    pub disable_onnx: bool,
    /// Selected AI compute policy (`PureRustOnly`, `CpuOnly`, or `AutoDirectMl`).
    pub compute_mode: VisionComputeMode,
    /// Whether multi-face group framing union is enabled (used in Gate 2+).
    pub group_framing: bool,
}

impl Default for VisionConfig {
    fn default() -> Self {
        Self {
            ort_dylib_path: None,
            model_dir: None,
            gesture_mode: GestureMode::CoreThree,
            max_fps: 30,
            face_score_threshold: YUNET_DEFAULT_SCORE_THRESHOLD,
            disable_onnx: false,
            compute_mode: VisionComputeMode::CpuOnly,
            group_framing: false,
        }
    }
}

/// Person foreground alpha matte (`0 = background`, `255 = foreground`) backed by a shared
/// pre-allocated buffer so [`AsyncVisionPipeline::latest_results`] never copies pixel bytes on
/// the 60 FPS decode thread.
#[derive(Debug, Clone)]
pub struct SegmentationMatte {
    pub width: u32,
    pub height: u32,
    pub data: Arc<Vec<u8>>,
}

impl SegmentationMatte {
    /// Returns the raw row-major `u8` alpha matte slice (`width * height` bytes).
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        self.data.as_slice()
    }
}

/// Enriched gesture output from the async vision worker, including hold progress for HUD rings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GestureResult {
    pub event: GestureEvent,
    /// Normalized hold progress in `[0.0, 1.0]` toward confirming the current gesture.
    pub hold_progress: f32,
    /// Active gesture classification mode (`CoreThree` or `AllSix`).
    pub mode: GestureMode,
}

impl Default for GestureResult {
    fn default() -> Self {
        Self {
            event: GestureEvent::default(),
            hold_progress: 0.0,
            mode: GestureMode::CoreThree,
        }
    }
}

/// Lightweight snapshot of the latest async vision outputs consumed by the 60 FPS render/publish loop.
#[derive(Debug, Clone)]
pub struct VisionSnapshot {
    pub submitted: Option<Instant>,
    pub source_size: (u32, u32),
    /// Primary detected face in upright frame coordinates `[0.0, 1.0]`.
    pub face: Option<FaceRect>,
    /// Current single subject, never the group union or a held YuNet box.
    pub focus_face: Option<FaceRect>,
    pub pointer: Option<(f32, f32)>,
    /// Latest `256×144` person segmentation alpha matte (present only when `selfie_segmenter.onnx`
    /// is loaded and `want_matte` was requested).
    pub matte: Option<SegmentationMatte>,
    /// Latest hand gesture event and hold-ring progress (present when `want_gesture` was requested).
    pub gesture: Option<GestureResult>,
    /// Relative digital zoom step for the current inference only.
    pub bracket_zoom: Option<f32>,
    /// Currently held gesture candidate being debounced (`None` if idle or in cooldown).
    pub active_candidate: Option<HandGesture>,
    /// Normalized hold progress in `[0.0, 1.0]` toward confirming [`Self::active_candidate`].
    pub hold_progress: f32,
    /// Active ML backend (`OnnxDirectMl`, `OnnxCpu`, or `FastCpuFallback`).
    pub backend: MlBackendStatus,
    /// Static human-readable backend label (`"Local AI (ONNX DirectML)"`, etc.).
    pub status_label: &'static str,
    /// True when local YuNet ONNX face detection is active.
    pub has_face_model: bool,
    /// True when local MediaPipe Selfie Segmentation ONNX matting is active.
    pub has_segmentation_model: bool,
    /// Honest Portrait Bokeh status for UI/status surfaces: the segmentation
    /// matte label while a segmenter is loaded, otherwise
    /// [`FALLBACK_OVAL_BOKEH_LABEL`] (oval fallback blur, not segmented Portrait).
    pub portrait_bokeh_status: &'static str,
    /// Monotonic counter incremented each time the vision worker finishes a frame.
    pub frame_seq: u64,
    /// Clockwise rotation degrees (`0 | 90 | 180 | 270`) that was applied to make the analyzed
    /// frame upright.
    pub source_rotation_deg: u32,
    /// Monotonic generation bumped on pipeline resets / compute mode switches.
    pub generation: u64,
    /// Monotonic generation bumped whenever source rotation/transform changes.
    pub transform_generation: u64,
    /// Desktop monotonic observation timestamp in microseconds since pipeline start.
    pub observed_at_us: u64,
    /// Duration of the last vision worker inference cycle in microseconds.
    pub last_inference_us: u64,
    /// Active compute mode used to produce this snapshot.
    pub active_compute_mode: VisionComputeMode,
    /// Smoothed 5 YuNet facial landmarks `[right_eye, left_eye, nose_tip, right_mouth, left_mouth]`
    /// in normalized upright `[0.0, 1.0]` frame coordinates (present only when YuNet detects a face).
    pub landmarks: Option<FaceLandmarks5>,
    pub face_occluded: bool,
    /// Calibrated prototype counts for CoreThree `[OpenPalm, PeaceV, ShakaCall]`.
    pub prototype_counts: [u16; 3],
    pub calibration_samples: u8,
    pub keypoint_gestures: bool,
    /// Total calibrated personal gesture prototypes across all poses.
    pub prototype_total: u16,
    /// Monotonic counter bumped whenever the personal prototype bank changes.
    pub prototype_generation: u64,
    /// Last completed write (generation, success). Loaded profiles are never re-saved.
    pub profile_write: Option<(u64, bool)>,
    /// Currently calibrating gesture pose (`None` when idle).
    pub calibrating_gesture: Option<HandGesture>,
}

impl VisionSnapshot {
    pub fn usable_for_controls(&self, size: (u32, u32), rotation: u32) -> bool {
        self.frame_seq != 0
            && self.source_size == size
            && self.source_rotation_deg == rotation
            && self
                .submitted
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250))
    }
}

impl Default for VisionSnapshot {
    fn default() -> Self {
        Self {
            face: None,
            focus_face: None,
            pointer: None,
            matte: None,
            gesture: None,
            bracket_zoom: None,
            active_candidate: None,
            hold_progress: 0.0,
            backend: MlBackendStatus::FastCpuFallback,
            status_label: MlBackendStatus::FastCpuFallback.status_label(),
            has_face_model: false,
            has_segmentation_model: false,
            portrait_bokeh_status: FALLBACK_OVAL_BOKEH_LABEL,
            frame_seq: 0,
            source_rotation_deg: 0,
            generation: 0,
            transform_generation: 0,
            submitted: None,
            source_size: (0, 0),
            observed_at_us: 0,
            last_inference_us: 0,
            active_compute_mode: VisionComputeMode::CpuOnly,
            landmarks: None,
            face_occluded: false,
            prototype_counts: [0, 0, 0],
            keypoint_gestures: false,
            prototype_total: 0,
            prototype_generation: 0,
            profile_write: None,
            calibration_samples: 0,
            calibrating_gesture: None,
        }
    }
}

/* ------------------------------------------------------------------ */
/* Dynamic ONNX Runtime & Model Discovery (AGENTS.md §1.11 Compliant) */
/* ------------------------------------------------------------------ */

fn ort_dylib_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "onnxruntime.dll"
    }
    #[cfg(target_os = "macos")]
    {
        "libonnxruntime.dylib"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "libonnxruntime.so"
    }
}

fn resolve_file_or_dir(candidate: PathBuf, filename: &str) -> Option<PathBuf> {
    let target = if candidate.is_dir() {
        candidate.join(filename)
    } else {
        candidate
    };
    let meta = std::fs::symlink_metadata(&target).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        tracing::warn!(
            path = %target.display(),
            "rejecting ONNX Runtime candidate: not a regular non-symlink file"
        );
        return None;
    }
    Some(std::fs::canonicalize(&target).unwrap_or(target))
}

/// Computes lowercase SHA-256 hex digest of a file on disk using streaming reads.
pub fn compute_file_sha256_hex(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn parse_sha256_manifest(manifest_path: &Path, target_filename: &str) -> Option<String> {
    let content = std::fs::read_to_string(manifest_path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        if let Some(name_tok) = parts.next() {
            let cleaned = name_tok.trim_start_matches('*');
            let base = Path::new(cleaned)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(cleaned);
            if !base.eq_ignore_ascii_case(target_filename) {
                continue;
            }
        }
        return Some(hash.to_ascii_lowercase());
    }
    None
}

/// Verifies `path` against a 64-char hex SHA-256 digest (constant-time length-normalized compare).
pub fn verify_ort_sha256(path: &Path, expected_hex: &str) -> bool {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        tracing::warn!("invalid expected ORT SHA-256 format");
        return false;
    }
    let Ok(actual) = compute_file_sha256_hex(path) else {
        return false;
    };
    let mut diff = 0u8;
    for (a, b) in actual.as_bytes().iter().zip(expected.as_bytes().iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn validate_ort_candidate(path: PathBuf) -> Option<PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_else(|| ort_dylib_filename());

    if let Ok(env_hash) = std::env::var("PHONECAM_ORT_SHA256") {
        let trimmed = env_hash.trim();
        if !trimmed.is_empty() && !verify_ort_sha256(&path, trimmed) {
            tracing::warn!(
                path = %path.display(),
                "rejecting ONNX Runtime candidate: PHONECAM_ORT_SHA256 mismatch"
            );
            return None;
        }
    }

    let sidecar_direct = PathBuf::from(format!("{}.sha256", path.display()));
    let sidecar_dir = path.parent().map(|p| p.join("onnxruntime.sha256"));
    for manifest in [Some(sidecar_direct), sidecar_dir].into_iter().flatten() {
        if manifest.is_file() {
            match parse_sha256_manifest(&manifest, file_name) {
                Some(expected) if verify_ort_sha256(&path, &expected) => {}
                _ => {
                    tracing::warn!(
                        path = %path.display(),
                        manifest = %manifest.display(),
                        "rejecting ONNX Runtime candidate: SHA-256 manifest mismatch"
                    );
                    return None;
                }
            }
        }
    }

    Some(path)
}

/// Discovers an ONNX Runtime dynamic library (`onnxruntime.dll` / `libonnxruntime.so` /
/// `libonnxruntime.dylib`) using strictly trusted/system paths (avoiding untrusted CWD
/// hijacking by default) and validating symlink safety + optional SHA-256 manifests.
pub fn discover_ort_dylib(explicit: Option<&Path>) -> Option<PathBuf> {
    let fname = ort_dylib_filename();

    if let Some(p) = explicit {
        if let Some(found) = resolve_file_or_dir(p.to_path_buf(), fname) {
            return validate_ort_candidate(found);
        }
    }

    for env_key in ["PHONECAM_ORT_PATH", "ORT_DYLIB_PATH"] {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                if let Some(found) = resolve_file_or_dir(PathBuf::from(trimmed), fname)
                    .and_then(validate_ort_candidate)
                {
                    return Some(found);
                }
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for sub in [exe_dir.to_path_buf(), exe_dir.join("models")] {
                if let Some(found) =
                    resolve_file_or_dir(sub, fname).and_then(validate_ort_candidate)
                {
                    return Some(found);
                }
            }
        }
    }

    // Standard OS-level shared locations (prefer admin-protected Program Files first).
    #[cfg(target_os = "windows")]
    {
        for sys_dir in [
            r"C:\Program Files\PhoneCam",
            r"C:\Program Files\PhoneCam\models",
            r"C:\ProgramData\PhoneCam\models",
            r"C:\ProgramData\PhoneCam",
        ] {
            if let Some(found) =
                resolve_file_or_dir(PathBuf::from(sys_dir), fname).and_then(validate_ort_candidate)
            {
                return Some(found);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        for sys_dir in [
            "/usr/share/phonecam/models",
            "/usr/local/lib",
            "/usr/lib",
            "/usr/lib/x86_64-linux-gnu",
        ] {
            if let Some(found) =
                resolve_file_or_dir(PathBuf::from(sys_dir), fname).and_then(validate_ort_candidate)
            {
                return Some(found);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for sys_dir in [
            "/usr/local/lib",
            "/opt/homebrew/lib",
            "/Library/Application Support/PhoneCam/models",
        ] {
            if let Some(found) =
                resolve_file_or_dir(PathBuf::from(sys_dir), fname).and_then(validate_ort_candidate)
            {
                return Some(found);
            }
        }
    }

    // Opt-in dev workspace staging directories (disabled by default to prevent CWD DLL hijack).
    if std::env::var("PHONECAM_ALLOW_CWD_ORT")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        for rel in ["dist/unpacked", "dist/unpacked/models"] {
            if let Some(found) =
                resolve_file_or_dir(PathBuf::from(rel), fname).and_then(validate_ort_candidate)
            {
                return Some(found);
            }
        }
    }

    None
}

/// Discovers a model file matching any of `filenames` across configured, env, exe-relative,
/// workspace-staging, and OS-standard model directories.
pub fn discover_model_file(explicit_dir: Option<&Path>, filenames: &[&str]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::with_capacity(8);

    if let Some(dir) = explicit_dir {
        dirs.push(dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("PHONECAM_MODEL_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            dirs.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("models"));
        }
    }
    if std::env::var("PHONECAM_ALLOW_CWD_ORT")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        dirs.push(PathBuf::from("dist/unpacked/models"));
    }

    #[cfg(target_os = "windows")]
    {
        dirs.push(PathBuf::from(r"C:\ProgramData\PhoneCam\models"));
        dirs.push(PathBuf::from(r"C:\Program Files\PhoneCam\models"));
    }
    #[cfg(target_os = "linux")]
    {
        dirs.push(PathBuf::from("/usr/share/phonecam/models"));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from(
            "/Library/Application Support/PhoneCam/models",
        ));
    }

    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        for name in filenames {
            let path = dir.join(name);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            return Some(path);
        }
    }
    None
}

/// Process-global cached ONNX Runtime environment (`ort` allows at most one `Environment` per process).
static SHARED_ORT_ENV: Mutex<Option<Environment>> = Mutex::new(None);

fn get_or_init_ort_env(dylib_path: &Path) -> Result<Environment, String> {
    let mut guard = SHARED_ORT_ENV
        .lock()
        .map_err(|_| "ONNX Runtime environment mutex poisoned".to_string())?;
    if let Some(env) = guard.as_ref() {
        return Ok(env.clone());
    }

    let builder = ort::init_from(dylib_path).map_err(|e| {
        format!(
            "failed to load ONNX Runtime from '{}': {e}",
            dylib_path.display()
        )
    })?;
    // Strictly disable ONNX Runtime telemetry in accordance with AGENTS.md §1.9.
    let env = builder
        .with_name("phonecam-vision")
        .with_telemetry(false)
        .build()
        .map_err(|e| format!("failed to create ONNX Runtime environment: {e}"))?;

    *guard = Some(env.clone());
    Ok(env)
}

fn commit_with_opt_fallback<F>(model_path: &Path, mut configure: F) -> ort::Result<Session>
where
    F: FnMut(GraphOptimizationLevel) -> ort::Result<ort::session::builder::SessionBuilder>,
{
    // Avoid `Level3` (`ORT_ENABLE_LAYOUT = 3`) unconditionally because ONNX Runtime 1.20.x
    // rejects enum value 3 with "graph_optimization_level is not valid". Try All (99),
    // Level2 (2), Level1 (1), then Disable (0) so every runtime build succeeds cleanly.
    const LEVELS: [GraphOptimizationLevel; 4] = [
        GraphOptimizationLevel::All,
        GraphOptimizationLevel::Level2,
        GraphOptimizationLevel::Level1,
        GraphOptimizationLevel::Disable,
    ];
    let mut last_err = None;
    for level in LEVELS {
        match configure(level).and_then(|mut builder| builder.commit_from_file(model_path)) {
            Ok(session) => return Ok(session),
            Err(err) => {
                tracing::debug!(
                    model = %model_path.display(),
                    ?level,
                    "ONNX session commit attempt failed ({err}); trying next optimization level"
                );
                last_err = Some(err);
            }
        }
    }
    Err(last_err.expect("LEVELS is non-empty"))
}

fn build_session_with_best_ep(
    env: &Environment,
    model_path: &Path,
    compute_mode: VisionComputeMode,
) -> Result<(Session, MlBackendStatus), String> {
    if compute_mode == VisionComputeMode::PureRustOnly {
        return Err("ONNX disabled by PureRustOnly compute mode".to_string());
    }

    // 1. On Windows with AutoDirectMl, prefer DirectML (DX12 GPU/NPU) with memory-pattern &
    //    parallel-exec disabled per Microsoft DirectML EP documentation.
    #[cfg(target_os = "windows")]
    if compute_mode == VisionComputeMode::AutoDirectMl {
        let dml_attempt = commit_with_opt_fallback(model_path, |opt_level| {
            Ok(ort::session::builder::SessionBuilder::new(env)?
                .with_optimization_level(opt_level)?
                .with_memory_pattern(false)?
                .with_parallel_execution(false)?
                .with_execution_providers([ep::DirectML::default()
                    .with_device_id(0)
                    .build()
                    .error_on_failure()])?)
        });

        match dml_attempt {
            Ok(session) => {
                return Ok((session, MlBackendStatus::OnnxDirectMl));
            }
            Err(err) => {
                tracing::info!(
                    model = %model_path.display(),
                    "DirectML EP unavailable ({err}); falling back to ONNX CPU EP"
                );
            }
        }
    }

    // 2. Cross-platform local CPU EP (MLAS SIMD, bounded thread count so decode & GPU stay smooth).
    let session = commit_with_opt_fallback(model_path, |opt_level| {
        Ok(ort::session::builder::SessionBuilder::new(env)?
            .with_optimization_level(opt_level)?
            .with_intra_threads(2)?
            .with_inter_threads(1)?
            .with_execution_providers([ep::CPU::default().with_arena_allocator(true).build()])?)
    })
    .map_err(|e| {
        format!(
            "failed to create ONNX CPU session for '{}': {e}",
            model_path.display()
        )
    })?;

    Ok((session, MlBackendStatus::OnnxCpu))
}

/* ------------------------------------------------------------------ */
/* YuNet Face Detector ONNX Wrapper & Pure-Rust Decoder               */
/* ------------------------------------------------------------------ */

struct YunetModel {
    session: Session,
    input_w: usize,
    input_h: usize,
    input_buf: Vec<f32>,
    score_threshold: f32,
    raw_faces: Vec<YunetCandidate>,
    kept_faces: Vec<YunetCandidate>,
    rects_scratch: Vec<FaceRect>,
}

impl YunetModel {
    fn new(session: Session, score_threshold: f32) -> Self {
        let (input_h, input_w) =
            inspect_nchw_hw(&session).unwrap_or((YUNET_DEFAULT_HEIGHT, YUNET_DEFAULT_WIDTH));
        let input_buf = vec![0.0f32; 3 * input_h * input_w];
        Self {
            session,
            input_w,
            input_h,
            input_buf,
            score_threshold: score_threshold.clamp(0.15, 0.95),
            raw_faces: Vec::with_capacity(16),
            kept_faces: Vec::with_capacity(8),
            rects_scratch: Vec::with_capacity(8),
        }
    }

    fn detect_with_group_and_landmarks(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        prev_face: Option<FaceRect>,
        group_framing: bool,
    ) -> Option<(FaceRect, FaceRect, Option<FaceLandmarks5>)> {
        if width == 0 || height == 0 || bgra.len() < width * height * 4 {
            return None;
        }

        // OpenCV YuNet expects NCHW `[1, 3, H, W]` in **BGR** channel order with raw `[0.0, 255.0]` values.
        // Aspect-preserving letterbox + bilinear sampling prevents portrait-frame squashing.
        let lb = fill_nchw_bgr_255(
            bgra,
            width,
            height,
            self.input_w,
            self.input_h,
            &mut self.input_buf,
        );

        let tensor = TensorRef::from_array_view((
            [1usize, 3, self.input_h, self.input_w],
            self.input_buf.as_slice(),
        ))
        .ok()?;
        let outputs = self.session.run(ort::inputs![tensor]).ok()?;

        self.raw_faces.clear();

        if outputs.len() >= 12 {
            // Standard OpenCV Zoo `face_detection_yunet_2023mar.onnx` layout:
            // cls_8, cls_16, cls_32, obj_8, obj_16, obj_32, bbox_8, bbox_16, bbox_32, kps_8..32.
            const STRIDES: [usize; 3] = [8, 16, 32];
            for (s_idx, &stride) in STRIDES.iter().enumerate() {
                let cls_out = outputs
                    .get(match stride {
                        8 => "cls_8",
                        16 => "cls_16",
                        _ => "cls_32",
                    })
                    .unwrap_or(&outputs[s_idx]);
                let obj_out = outputs
                    .get(match stride {
                        8 => "obj_8",
                        16 => "obj_16",
                        _ => "obj_32",
                    })
                    .unwrap_or(&outputs[3 + s_idx]);
                let bbox_out = outputs
                    .get(match stride {
                        8 => "bbox_8",
                        16 => "bbox_16",
                        _ => "bbox_32",
                    })
                    .unwrap_or(&outputs[6 + s_idx]);
                let kps_out = outputs
                    .get(match stride {
                        8 => "kps_8",
                        16 => "kps_16",
                        _ => "kps_32",
                    })
                    .unwrap_or(&outputs[9 + s_idx]);

                if let (Ok((_, cls)), Ok((_, obj)), Ok((_, bbox))) = (
                    cls_out.try_extract_tensor::<f32>(),
                    obj_out.try_extract_tensor::<f32>(),
                    bbox_out.try_extract_tensor::<f32>(),
                ) {
                    let kps_owned = kps_out.try_extract_tensor::<f32>().ok();
                    let kps_slice = kps_owned.as_ref().map(|(_, slice)| *slice);
                    decode_yunet_stride_candidates(
                        cls,
                        obj,
                        bbox,
                        kps_slice,
                        self.input_w,
                        self.input_h,
                        stride,
                        self.score_threshold,
                        &mut self.raw_faces,
                    );
                }
            }
        } else if outputs.len() >= 1 {
            // Fallback single-output `[N, 15]` / `[N, 5+]` decoded YuNet export.
            if let Ok((shape, data)) = outputs[0].try_extract_tensor::<f32>() {
                let dims: &[i64] = shape;
                if let Some(&cols_i64) = dims.last() {
                    let cols = cols_i64.max(0) as usize;
                    if cols >= 5 {
                        for row in data.chunks_exact(cols) {
                            let score = if cols >= 15 { row[14] } else { row[4] };
                            if score >= self.score_threshold {
                                let x = row[0] / self.input_w as f32;
                                let y = row[1] / self.input_h as f32;
                                let w = row[2] / self.input_w as f32;
                                let h = row[3] / self.input_h as f32;
                                if w > 0.01 && h > 0.01 {
                                    let landmarks = if cols >= 15 {
                                        let mut pts = [(0.0f32, 0.0f32); 5];
                                        for k in 0..5 {
                                            pts[k] = (
                                                row[4 + 2 * k] / self.input_w as f32,
                                                row[4 + 2 * k + 1] / self.input_h as f32,
                                            );
                                        }
                                        validate_landmarks_5(pts)
                                    } else {
                                        None
                                    };
                                    self.raw_faces.push(YunetCandidate {
                                        rect: FaceRect::new(x, y, w, h, score),
                                        landmarks,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        // Un-letterbox candidate boxes & landmarks back into source normalized `[0, 1]` space.
        let lb_x0 = lb.off_x as f32 / self.input_w as f32;
        let lb_y0 = lb.off_y as f32 / self.input_h as f32;
        let lb_sx = self.input_w as f32 / lb.w.max(1) as f32;
        let lb_sy = self.input_h as f32 / lb.h.max(1) as f32;
        for cand in &mut self.raw_faces {
            let x = (cand.rect.x - lb_x0) * lb_sx;
            let y = (cand.rect.y - lb_y0) * lb_sy;
            let w = cand.rect.width * lb_sx;
            let h = cand.rect.height * lb_sy;
            cand.rect = FaceRect::new(x, y, w, h, cand.rect.confidence);
            if let Some(ref mut pts) = cand.landmarks {
                for pt in pts.iter_mut() {
                    pt.0 = ((pt.0 - lb_x0) * lb_sx).clamp(0.0, 1.0);
                    pt.1 = ((pt.1 - lb_y0) * lb_sy).clamp(0.0, 1.0);
                }
            }
        }

        self.raw_faces.sort_by(|a, b| {
            b.rect
                .confidence
                .partial_cmp(&a.rect.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.kept_faces.clear();
        for cand in self.raw_faces.iter().copied() {
            if self
                .kept_faces
                .iter()
                .all(|k| face_iou(k.rect, cand.rect) <= YUNET_NMS_IOU_THRESHOLD)
            {
                self.kept_faces.push(cand);
            }
        }
        self.rects_scratch.clear();
        self.rects_scratch
            .extend(self.kept_faces.iter().map(|c| c.rect));
        let primary = select_primary_face(&self.rects_scratch, prev_face)?;
        let landmarks = self
            .kept_faces
            .iter()
            .find(|c| {
                (c.rect.x - primary.x).abs() < 1e-5
                    && (c.rect.y - primary.y).abs() < 1e-5
                    && (c.rect.confidence - primary.confidence).abs() < 1e-5
            })
            .and_then(|c| c.landmarks);
        let framed = keep_group_union_if_enabled(&self.rects_scratch, prev_face, group_framing)?;
        Some((framed, primary, landmarks))
    }
}

fn inspect_nchw_hw(session: &Session) -> Option<(usize, usize)> {
    let input = session.inputs().first()?;
    if let ValueType::Tensor { shape, .. } = input.dtype() {
        let dims: &[i64] = shape;
        if dims.len() == 4 && dims[2] > 0 && dims[3] > 0 {
            return Some((dims[2] as usize, dims[3] as usize));
        }
    }
    None
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct YunetCandidate {
    pub(crate) rect: FaceRect,
    pub(crate) landmarks: Option<FaceLandmarks5>,
}

fn validate_landmarks_5(pts: FaceLandmarks5) -> Option<FaceLandmarks5> {
    for (x, y) in pts {
        if !x.is_finite()
            || !y.is_finite()
            || !(-0.25..=1.25).contains(&x)
            || !(-0.25..=1.25).contains(&y)
        {
            return None;
        }
    }
    let dx = pts[1].0 - pts[0].0;
    let dy = pts[1].1 - pts[0].1;
    if (dx * dx + dy * dy).sqrt() < 0.005 {
        return None;
    }
    Some(pts)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_yunet_stride_candidates(
    cls: &[f32],
    obj: &[f32],
    bbox: &[f32],
    kps: Option<&[f32]>,
    input_w: usize,
    input_h: usize,
    stride: usize,
    score_threshold: f32,
    out: &mut Vec<YunetCandidate>,
) {
    if stride == 0 || input_w == 0 || input_h == 0 {
        return;
    }
    let cols = (input_w + stride - 1) / stride;
    let rows = (input_h + stride - 1) / stride;
    let total = rows * cols;
    if cls.len() < total || obj.len() < total || bbox.len() < total * 4 {
        return;
    }
    let has_kps = kps.is_some_and(|k| k.len() >= total * 10);

    let inv_w = 1.0 / input_w as f32;
    let inv_h = 1.0 / input_h as f32;
    let sf = stride as f32;

    for r in 0..rows {
        let row_base = r * cols;
        for c in 0..cols {
            let idx = row_base + c;
            let c_score = cls[idx].clamp(0.0, 1.0);
            let o_score = obj[idx].clamp(0.0, 1.0);
            let score = (c_score * o_score).sqrt();
            if score < score_threshold {
                continue;
            }

            let b = idx * 4;
            let cx = (c as f32 + bbox[b]) * sf;
            let cy = (r as f32 + bbox[b + 1]) * sf;
            let bw = bbox[b + 2].clamp(-6.0, 6.0).exp() * sf;
            let bh = bbox[b + 3].clamp(-6.0, 6.0).exp() * sf;

            let x1 = (cx - bw * 0.5) * inv_w;
            let y1 = (cy - bh * 0.5) * inv_h;
            let nw = bw * inv_w;
            let nh = bh * inv_h;
            if nw >= 0.02 && nh >= 0.02 {
                let landmarks = if has_kps {
                    kps.and_then(|k_buf| {
                        let kb = idx * 10;
                        let mut pts = [(0.0f32, 0.0f32); 5];
                        for k in 0..5 {
                            pts[k] = (
                                ((c as f32 + k_buf[kb + 2 * k]) * sf) * inv_w,
                                ((r as f32 + k_buf[kb + 2 * k + 1]) * sf) * inv_h,
                            );
                        }
                        validate_landmarks_5(pts)
                    })
                } else {
                    None
                };
                out.push(YunetCandidate {
                    rect: FaceRect::new(x1, y1, nw, nh, score),
                    landmarks,
                });
            }
        }
    }
}

/// Decodes one FPN stride (`8`, `16`, or `32`) of OpenCV Zoo `face_detection_yunet_2023mar.onnx`
/// outputs into normalized [`FaceRect`] candidates.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_yunet_stride_outputs(
    cls: &[f32],
    obj: &[f32],
    bbox: &[f32],
    input_w: usize,
    input_h: usize,
    stride: usize,
    score_threshold: f32,
    out: &mut Vec<FaceRect>,
) {
    let mut cands = Vec::with_capacity(8);
    decode_yunet_stride_candidates(
        cls,
        obj,
        bbox,
        None,
        input_w,
        input_h,
        stride,
        score_threshold,
        &mut cands,
    );
    out.extend(cands.into_iter().map(|c| c.rect));
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn nms_candidates(
    mut candidates: Vec<YunetCandidate>,
    iou_threshold: f32,
) -> Vec<YunetCandidate> {
    candidates.sort_by(|a, b| {
        b.rect
            .confidence
            .partial_cmp(&a.rect.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<YunetCandidate> = Vec::with_capacity(candidates.len().min(8));
    for cand in candidates {
        if kept
            .iter()
            .all(|k| face_iou(k.rect, cand.rect) <= iou_threshold)
        {
            kept.push(cand);
        }
    }
    kept
}

fn face_iou(a: FaceRect, b: FaceRect) -> f32 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width).min(b.x + b.width);
    let y2 = (a.y + a.height).min(b.y + b.height);
    let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let union = (a.width * a.height + b.width * b.height - inter).max(1e-6);
    inter / union
}

/// Greedy Non-Maximum Suppression sorted by descending confidence.
#[cfg(test)]
pub(crate) fn nms_faces(mut faces: Vec<FaceRect>, iou_threshold: f32) -> Vec<FaceRect> {
    faces.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<FaceRect> = Vec::with_capacity(faces.len().min(8));
    for cand in faces {
        if kept.iter().all(|k| face_iou(*k, cand) <= iou_threshold) {
            kept.push(cand);
        }
    }
    kept
}

pub(crate) fn keep_group_union_if_enabled(
    faces: &[FaceRect],
    prev_face: Option<FaceRect>,
    group_framing: bool,
) -> Option<FaceRect> {
    let primary = select_primary_face(faces, prev_face)?;
    if !group_framing || faces.len() < 2 {
        return Some(primary);
    }
    let mut x0 = primary.x;
    let mut y0 = primary.y;
    let mut x1 = primary.x + primary.width;
    let mut y1 = primary.y + primary.height;
    let mut count = 1usize;
    for &f in faces {
        if f.confidence >= 0.45 && (f.center_x - primary.center_x).abs() > 0.05 {
            x0 = x0.min(f.x);
            y0 = y0.min(f.y);
            x1 = x1.max(f.x + f.width);
            y1 = y1.max(f.y + f.height);
            count += 1;
            if count >= 4 {
                break;
            }
        }
    }
    if count < 2 {
        return Some(primary);
    }
    let pad_x = (x1 - x0) * 0.08;
    let pad_y = (y1 - y0) * 0.08;
    let ux0 = (x0 - pad_x).clamp(0.0, 1.0);
    let uy0 = (y0 - pad_y).clamp(0.0, 1.0);
    let ux1 = (x1 + pad_x).clamp(0.0, 1.0);
    let uy1 = (y1 + pad_y).clamp(0.0, 1.0);
    Some(FaceRect::new(
        ux0,
        uy0,
        ux1 - ux0,
        uy1 - uy0,
        primary.confidence,
    ))
}

/// Selects the primary tracked face using confidence, foreground size, and mild temporal
/// proximity/IoU stickiness toward `prev_face` so multi-person frames stay stable.
pub(crate) fn select_primary_face(
    faces: &[FaceRect],
    prev_face: Option<FaceRect>,
) -> Option<FaceRect> {
    let mut best: Option<(FaceRect, f32)> = None;
    for &f in faces {
        if !f.confidence.is_finite() || !(f.width > 0.0 && f.height > 0.0) {
            continue;
        }
        let area = (f.width * f.height).clamp(0.0, 1.0);
        let size_bonus = (area * 2.5).min(0.25);
        let temporal_bonus = if let Some(prev) = prev_face {
            let iou = face_iou(prev, f);
            let dx = f.center_x - prev.center_x;
            let dy = f.center_y - prev.center_y;
            let dist = (dx * dx + dy * dy).sqrt();
            let prox = (1.0 - (dist / 0.25).min(1.0)) * 0.15;
            iou * 0.20
                + prox
                + if iou >= 0.45 && f.confidence >= 0.70 {
                    0.22
                } else {
                    0.0
                }
        } else {
            0.0
        };
        let score = f.confidence + size_bonus + temporal_bonus;
        if best.is_none_or(|(_, best_score)| score > best_score) {
            best = Some((f, score));
        }
    }
    best.map(|(f, _)| f)
}

/* ------------------------------------------------------------------ */
/* MediaPipe Selfie Segmentation ONNX Wrapper & Decoder               */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TensorLayout {
    Nchw,
    Nhwc,
}

struct SelfieSegmenterModel {
    session: Session,
    input_w: usize,
    input_h: usize,
    layout: TensorLayout,
    input_buf: Vec<f32>,
    /// Reusable scratch holding the decoded model-space matte before an
    /// orientation (letterbox) remap back into canonical matte coordinates.
    matte_scratch: Vec<u8>,
}

/// Aspect-preserving content rectangle of a source frame fitted inside the
/// (landscape) segmenter input. Portrait sources are letterboxed with padding
/// instead of being stretched, so the model always sees undistorted geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LetterboxRect {
    off_x: usize,
    off_y: usize,
    w: usize,
    h: usize,
}

fn fit_letterbox(src_w: usize, src_h: usize, dst_w: usize, dst_h: usize) -> LetterboxRect {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return LetterboxRect {
            off_x: 0,
            off_y: 0,
            w: dst_w,
            h: dst_h,
        };
    }
    let scale = (dst_w as f32 / src_w as f32).min(dst_h as f32 / src_h as f32);
    let w = (((src_w as f32 * scale).round() as usize).clamp(1, dst_w)).max(1);
    let h = (((src_h as f32 * scale).round() as usize).clamp(1, dst_h)).max(1);
    LetterboxRect {
        off_x: (dst_w - w) / 2,
        off_y: (dst_h - h) / 2,
        w,
        h,
    }
}

/// Remaps a decoded model-space matte (canonical `256×144`, sampled in model
/// input coordinates) back over a letterboxed content rect, so the returned
/// canonical matte again maps 1:1 onto the full source frame.
fn remap_letterboxed_matte(
    model_matte: &[u8],
    dst_matte: &mut [u8],
    rect: LetterboxRect,
    input_w: usize,
    input_h: usize,
) -> bool {
    if model_matte.len() < MATTE_BYTES
        || dst_matte.len() < MATTE_BYTES
        || rect.w == 0
        || rect.h == 0
        || input_w == 0
        || input_h == 0
    {
        return false;
    }
    let scale_x = MATTE_WIDTH as f32 / input_w as f32;
    let scale_y = MATTE_HEIGHT as f32 / input_h as f32;
    let min_sx = ((rect.off_x as f32 * scale_x).floor() as usize).min(MATTE_WIDTH - 1);
    let max_sx = ((((rect.off_x + rect.w) as f32 * scale_x).ceil() as isize - 1).max(0) as usize)
        .clamp(min_sx, MATTE_WIDTH - 1);
    let min_sy = ((rect.off_y as f32 * scale_y).floor() as usize).min(MATTE_HEIGHT - 1);
    let max_sy = ((((rect.off_y + rect.h) as f32 * scale_y).ceil() as isize - 1).max(0) as usize)
        .clamp(min_sy, MATTE_HEIGHT - 1);

    for y in 0..MATTE_HEIGHT {
        let model_y = ((rect.off_y as f32
            + ((y as f32 + 0.5) / MATTE_HEIGHT as f32) * rect.h as f32)
            * scale_y
            - 0.5)
            .clamp(min_sy as f32, max_sy as f32);
        let y0 = (model_y.floor() as usize).clamp(min_sy, max_sy);
        let y1 = (y0 + 1).min(max_sy);
        let wy = ((model_y - y0 as f32) * 256.0).round() as u32;
        let inv_wy = 256 - wy;
        let row0 = &model_matte[y0 * MATTE_WIDTH..(y0 + 1) * MATTE_WIDTH];
        let row1 = &model_matte[y1 * MATTE_WIDTH..(y1 + 1) * MATTE_WIDTH];
        let dst_row = &mut dst_matte[y * MATTE_WIDTH..(y + 1) * MATTE_WIDTH];

        for x in 0..MATTE_WIDTH {
            let model_x = ((rect.off_x as f32
                + ((x as f32 + 0.5) / MATTE_WIDTH as f32) * rect.w as f32)
                * scale_x
                - 0.5)
                .clamp(min_sx as f32, max_sx as f32);
            let x0 = (model_x.floor() as usize).clamp(min_sx, max_sx);
            let x1 = (x0 + 1).min(max_sx);
            let wx = ((model_x - x0 as f32) * 256.0).round() as u32;
            let inv_wx = 256 - wx;
            let v = row0[x0] as u32 * (inv_wx * inv_wy)
                + row0[x1] as u32 * (wx * inv_wy)
                + row1[x0] as u32 * (inv_wx * wy)
                + row1[x1] as u32 * (wx * wy);
            dst_row[x] = ((v + 32_768) >> 16).min(255) as u8;
        }
    }
    true
}

impl SelfieSegmenterModel {
    fn new(session: Session) -> Self {
        let (layout, input_h, input_w) = inspect_seg_input(&session);
        let input_buf = vec![0.0f32; 3 * input_h * input_w];
        Self {
            session,
            input_w,
            input_h,
            layout,
            input_buf,
            matte_scratch: vec![0u8; MATTE_BYTES],
        }
    }

    fn segment(&mut self, bgra: &[u8], width: usize, height: usize, dst_matte: &mut [u8]) -> bool {
        if width == 0
            || height == 0
            || bgra.len() < width * height * 4
            || dst_matte.len() < MATTE_BYTES
        {
            return false;
        }

        let shape = match self.layout {
            TensorLayout::Nchw => {
                fill_nchw_rgb_01(
                    bgra,
                    width,
                    height,
                    self.input_w,
                    self.input_h,
                    &mut self.input_buf,
                );
                [1usize, 3, self.input_h, self.input_w]
            }
            TensorLayout::Nhwc => {
                fill_nhwc_rgb_01(
                    bgra,
                    width,
                    height,
                    self.input_w,
                    self.input_h,
                    &mut self.input_buf,
                );
                [1usize, self.input_h, self.input_w, 3]
            }
        };

        let Ok(tensor) = TensorRef::from_array_view((shape, self.input_buf.as_slice())) else {
            return false;
        };
        let Ok(outputs) = self.session.run(ort::inputs![tensor]) else {
            return false;
        };
        if outputs.len() == 0 {
            return false;
        }
        let Ok((out_shape, out_data)) = outputs[0].try_extract_tensor::<f32>() else {
            return false;
        };
        let dims: &[i64] = out_shape;
        if !decode_selfie_matte_tensor(dims, out_data, dst_matte) {
            return false;
        }
        // Orientation-aware input: portrait (or otherwise non-model-aspect)
        // frames were letterboxed into the landscape model input by the fill
        // helpers, so map the decoded matte back onto the full source frame.
        let rect = fit_letterbox(width, height, self.input_w, self.input_h);
        let full_frame =
            rect.off_x == 0 && rect.off_y == 0 && rect.w == self.input_w && rect.h == self.input_h;
        if full_frame {
            return true;
        }
        if self.matte_scratch.len() < MATTE_BYTES {
            self.matte_scratch.resize(MATTE_BYTES, 0);
        }
        self.matte_scratch[..MATTE_BYTES].copy_from_slice(&dst_matte[..MATTE_BYTES]);
        remap_letterboxed_matte(
            &self.matte_scratch[..MATTE_BYTES],
            dst_matte,
            rect,
            self.input_w,
            self.input_h,
        )
    }
}

fn inspect_seg_input(session: &Session) -> (TensorLayout, usize, usize) {
    if let Some(input) = session.inputs().first() {
        if let ValueType::Tensor { shape, .. } = input.dtype() {
            let dims: &[i64] = shape;
            if dims.len() == 4 {
                if dims[3] == 3 {
                    let h = if dims[1] > 0 {
                        dims[1] as usize
                    } else {
                        MATTE_HEIGHT
                    };
                    let w = if dims[2] > 0 {
                        dims[2] as usize
                    } else {
                        MATTE_WIDTH
                    };
                    return (TensorLayout::Nhwc, h, w);
                }
                if dims[1] == 3 {
                    let h = if dims[2] > 0 {
                        dims[2] as usize
                    } else {
                        MATTE_HEIGHT
                    };
                    let w = if dims[3] > 0 {
                        dims[3] as usize
                    } else {
                        MATTE_WIDTH
                    };
                    return (TensorLayout::Nchw, h, w);
                }
            }
        }
    }
    (TensorLayout::Nhwc, MATTE_HEIGHT, MATTE_WIDTH)
}

#[inline]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x.clamp(-20.0, 20.0)).exp())
}

/// Decodes a 1-channel or 2-channel Selfie Segmentation output tensor (NHWC `[1, H, W, C]`,
/// NCHW `[1, C, H, W]`, or `[1, H, W]`) into a canonical `256×144` `u8` foreground matte.
pub(crate) fn decode_selfie_matte_tensor(dims: &[i64], data: &[f32], dst_matte: &mut [u8]) -> bool {
    if dst_matte.len() < MATTE_BYTES || data.is_empty() {
        return false;
    }

    enum OutFormat {
        Single { h: usize, w: usize },
        TwoChNhwc { h: usize, w: usize },
        TwoChNchw { h: usize, w: usize },
    }

    let fmt = match dims {
        [1, h, w, 1] if *h > 0 && *w > 0 => OutFormat::Single {
            h: *h as usize,
            w: *w as usize,
        },
        [1, 1, h, w] if *h > 0 && *w > 0 => OutFormat::Single {
            h: *h as usize,
            w: *w as usize,
        },
        [1, h, w] if *h > 0 && *w > 0 => OutFormat::Single {
            h: *h as usize,
            w: *w as usize,
        },
        [1, h, w, 2] if *h > 0 && *w > 0 => OutFormat::TwoChNhwc {
            h: *h as usize,
            w: *w as usize,
        },
        [1, 2, h, w] if *h > 0 && *w > 0 => OutFormat::TwoChNchw {
            h: *h as usize,
            w: *w as usize,
        },
        _ => return false,
    };

    // Detect whether output values are raw logits (outside [-0.05, 1.05]) vs probabilities.
    let mut looks_like_logits = false;
    for &v in data.iter().step_by((data.len() / 64).max(1)) {
        if v < -0.05 || v > 1.05 {
            looks_like_logits = true;
            break;
        }
    }

    let (src_h, src_w) = match fmt {
        OutFormat::Single { h, w }
        | OutFormat::TwoChNhwc { h, w }
        | OutFormat::TwoChNchw { h, w } => (h, w),
    };
    let Some(plane) = src_h.checked_mul(src_w) else {
        return false;
    };

    let sample_prob = |sy: usize, sx: usize| -> f32 {
        let idx = sy * src_w + sx;
        match fmt {
            OutFormat::Single { .. } => {
                let v = data[idx];
                if looks_like_logits {
                    sigmoid(v)
                } else {
                    v.clamp(0.0, 1.0)
                }
            }
            OutFormat::TwoChNhwc { .. } => {
                let bg = data[idx * 2];
                let fg = data[idx * 2 + 1];
                if looks_like_logits || (bg + fg - 1.0).abs() > 0.05 {
                    let m = bg.max(fg);
                    let e_bg = (bg - m).exp();
                    let e_fg = (fg - m).exp();
                    e_fg / (e_bg + e_fg).max(1e-6)
                } else {
                    fg.clamp(0.0, 1.0)
                }
            }
            OutFormat::TwoChNchw { .. } => {
                let bg = data[idx];
                let fg = data[plane + idx];
                if looks_like_logits || (bg + fg - 1.0).abs() > 0.05 {
                    let m = bg.max(fg);
                    let e_bg = (bg - m).exp();
                    let e_fg = (fg - m).exp();
                    e_fg / (e_bg + e_fg).max(1e-6)
                } else {
                    fg.clamp(0.0, 1.0)
                }
            }
        }
    };

    let channels = if matches!(fmt, OutFormat::Single { .. }) {
        1
    } else {
        2
    };
    if plane.checked_mul(channels) != Some(data.len()) || data.iter().any(|v| !v.is_finite()) {
        return false;
    }

    if src_w == MATTE_WIDTH && src_h == MATTE_HEIGHT {
        for y in 0..MATTE_HEIGHT {
            let row = y * MATTE_WIDTH;
            for x in 0..MATTE_WIDTH {
                dst_matte[row + x] = (sample_prob(y, x) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    } else {
        for y in 0..MATTE_HEIGHT {
            let fy = (((y as f32 + 0.5) / MATTE_HEIGHT as f32) * src_h as f32 - 0.5)
                .clamp(0.0, (src_h - 1) as f32);
            let y0 = (fy.floor() as usize).min(src_h - 1);
            let y1 = (y0 + 1).min(src_h - 1);
            let wy = fy - y0 as f32;
            let row = y * MATTE_WIDTH;
            for x in 0..MATTE_WIDTH {
                let fx = (((x as f32 + 0.5) / MATTE_WIDTH as f32) * src_w as f32 - 0.5)
                    .clamp(0.0, (src_w - 1) as f32);
                let x0 = (fx.floor() as usize).min(src_w - 1);
                let x1 = (x0 + 1).min(src_w - 1);
                let wx = fx - x0 as f32;
                let p00 = sample_prob(y0, x0);
                let p10 = sample_prob(y0, x1);
                let p01 = sample_prob(y1, x0);
                let p11 = sample_prob(y1, x1);
                let p =
                    (p00 * (1.0 - wx) + p10 * wx) * (1.0 - wy) + (p01 * (1.0 - wx) + p11 * wx) * wy;
                dst_matte[row + x] = (p * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
    true
}

/* ------------------------------------------------------------------ */
/* Zero-Allocation Preprocessing & Upright Box-Downscale Helpers      */
/* ------------------------------------------------------------------ */

#[inline(always)]
fn sample_bilinear_bgra(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    fx: f32,
    fy: f32,
) -> (f32, f32, f32) {
    let x0 = fx.floor().clamp(0.0, (src_w - 1) as f32) as usize;
    let y0 = fy.floor().clamp(0.0, (src_h - 1) as f32) as usize;
    let x1 = (x0 + 1).min(src_w - 1);
    let y1 = (y0 + 1).min(src_h - 1);
    let wx = (fx - x0 as f32).clamp(0.0, 1.0);
    let wy = (fy - y0 as f32).clamp(0.0, 1.0);
    let w00 = (1.0 - wx) * (1.0 - wy);
    let w10 = wx * (1.0 - wy);
    let w01 = (1.0 - wx) * wy;
    let w11 = wx * wy;
    let i00 = (y0 * src_w + x0) * 4;
    let i10 = (y0 * src_w + x1) * 4;
    let i01 = (y1 * src_w + x0) * 4;
    let i11 = (y1 * src_w + x1) * 4;
    let b = bgra[i00] as f32 * w00
        + bgra[i10] as f32 * w10
        + bgra[i01] as f32 * w01
        + bgra[i11] as f32 * w11;
    let g = bgra[i00 + 1] as f32 * w00
        + bgra[i10 + 1] as f32 * w10
        + bgra[i01 + 1] as f32 * w01
        + bgra[i11 + 1] as f32 * w11;
    let r = bgra[i00 + 2] as f32 * w00
        + bgra[i10 + 2] as f32 * w10
        + bgra[i01 + 2] as f32 * w01
        + bgra[i11 + 2] as f32 * w11;
    (b, g, r)
}

fn fill_nchw_bgr_255(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    out: &mut [f32],
) -> LetterboxRect {
    let rect = fit_letterbox(src_w, src_h, dst_w, dst_h);
    let plane = dst_w * dst_h;
    if out.len() < plane * 3 || src_w == 0 || src_h == 0 || rect.w == 0 || rect.h == 0 {
        return rect;
    }
    out[..plane * 3].fill(0.0);
    let (ch_b, rest) = out.split_at_mut(plane);
    let (ch_g, ch_r) = rest.split_at_mut(plane);
    let sx_scale = src_w as f32 / rect.w as f32;
    let sy_scale = src_h as f32 / rect.h as f32;

    for dy in 0..rect.h {
        let fy = ((dy as f32 + 0.5) * sy_scale - 0.5).max(0.0);
        let dst_row = (rect.off_y + dy) * dst_w + rect.off_x;
        for dx in 0..rect.w {
            let fx = ((dx as f32 + 0.5) * sx_scale - 0.5).max(0.0);
            let (b, g, r) = sample_bilinear_bgra(bgra, src_w, src_h, fx, fy);
            let di = dst_row + dx;
            ch_b[di] = b;
            ch_g[di] = g;
            ch_r[di] = r;
        }
    }
    rect
}

fn fill_nchw_rgb_01(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    out: &mut [f32],
) {
    let plane = dst_w * dst_h;
    if out.len() < plane * 3 || src_w == 0 || src_h == 0 {
        return;
    }
    // Orientation-aware: letterbox + bilinear sample into the model input.
    let rect = fit_letterbox(src_w, src_h, dst_w, dst_h);
    out[..plane * 3].fill(0.0);
    let inv = 1.0f32 / 255.0;
    let (ch_r, rest) = out.split_at_mut(plane);
    let (ch_g, ch_b) = rest.split_at_mut(plane);
    let sx_scale = src_w as f32 / rect.w.max(1) as f32;
    let sy_scale = src_h as f32 / rect.h.max(1) as f32;

    for dy in 0..rect.h {
        let fy = ((dy as f32 + 0.5) * sy_scale - 0.5).max(0.0);
        let dst_row = (rect.off_y + dy) * dst_w + rect.off_x;
        for dx in 0..rect.w {
            let fx = ((dx as f32 + 0.5) * sx_scale - 0.5).max(0.0);
            let (b, g, r) = sample_bilinear_bgra(bgra, src_w, src_h, fx, fy);
            let di = dst_row + dx;
            ch_b[di] = b * inv;
            ch_g[di] = g * inv;
            ch_r[di] = r * inv;
        }
    }
}

fn fill_nhwc_rgb_01(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    out: &mut [f32],
) {
    if out.len() < dst_w * dst_h * 3 || src_w == 0 || src_h == 0 {
        return;
    }
    // Orientation-aware: letterbox + bilinear sample into the model input.
    let rect = fit_letterbox(src_w, src_h, dst_w, dst_h);
    out[..dst_w * dst_h * 3].fill(0.0);
    let inv = 1.0f32 / 255.0;
    let sx_scale = src_w as f32 / rect.w.max(1) as f32;
    let sy_scale = src_h as f32 / rect.h.max(1) as f32;

    for dy in 0..rect.h {
        let fy = ((dy as f32 + 0.5) * sy_scale - 0.5).max(0.0);
        let dst_row = ((rect.off_y + dy) * dst_w + rect.off_x) * 3;
        for dx in 0..rect.w {
            let fx = ((dx as f32 + 0.5) * sx_scale - 0.5).max(0.0);
            let (b, g, r) = sample_bilinear_bgra(bgra, src_w, src_h, fx, fy);
            let di = dst_row + dx * 3;
            out[di] = r * inv;
            out[di + 1] = g * inv;
            out[di + 2] = b * inv;
        }
    }
}

#[inline]
fn normalize_rotation(rotation_deg: u32) -> u32 {
    match rotation_deg % 360 {
        45..=134 => 90,
        135..=224 => 180,
        225..=314 => 270,
        _ => 0,
    }
}

#[inline(always)]
fn sample_upright_bgr(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    ux: usize,
    uy: usize,
    rot: u32,
) -> (u8, u8, u8) {
    let (sx, sy) = match rot {
        90 => (uy, src_h - 1 - ux),
        180 => (src_w - 1 - ux, src_h - 1 - uy),
        270 => (src_w - 1 - uy, ux),
        _ => (ux, uy),
    };
    let idx = (sy * src_w + sx) * 4;
    (bgra[idx], bgra[idx + 1], bgra[idx + 2])
}

/// Fast 2×2 box-downscale of raw BGRA into a pre-allocated upright mailbox buffer (`<= 320×180`).
///
/// Returns `(dst_w, dst_h)` written into `dst` with zero heap allocations.
pub(crate) fn downscale_upright_bgra(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    rotation_deg: u32,
    dst: &mut [u8],
) -> Option<(usize, usize)> {
    if src_w == 0 || src_h == 0 || bgra.len() < src_w.checked_mul(src_h)?.checked_mul(4)? {
        return None;
    }

    let rot = normalize_rotation(rotation_deg);
    let (up_w, up_h) = if rot == 90 || rot == 270 {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    };

    // Fit cleanly inside the 320×180 pixel budget while preserving aspect ratio & orientation.
    let (dst_w, dst_h) = if up_w >= up_h {
        if up_w * VISION_MAILBOX_HEIGHT >= up_h * VISION_MAILBOX_WIDTH {
            let dw = VISION_MAILBOX_WIDTH.min(up_w);
            let dh = ((up_h * dw) / up_w).clamp(1, VISION_MAILBOX_HEIGHT);
            (dw, dh)
        } else {
            let dh = VISION_MAILBOX_HEIGHT.min(up_h);
            let dw = ((up_w * dh) / up_h).clamp(1, VISION_MAILBOX_WIDTH);
            (dw, dh)
        }
    } else if up_h * VISION_MAILBOX_HEIGHT >= up_w * VISION_MAILBOX_WIDTH {
        let dh = VISION_MAILBOX_WIDTH.min(up_h);
        let dw = ((up_w * dh) / up_h).clamp(1, VISION_MAILBOX_HEIGHT);
        (dw, dh)
    } else {
        let dw = VISION_MAILBOX_HEIGHT.min(up_w);
        let dh = ((up_h * dw) / up_w).clamp(1, VISION_MAILBOX_WIDTH);
        (dw, dh)
    };

    let needed = dst_w * dst_h * 4;
    if dst.len() < needed {
        return None;
    }

    let step_x = up_w as f32 / dst_w as f32;
    let step_y = up_h as f32 / dst_h as f32;
    let sub_dx = if step_x >= 2.0 { 1usize } else { 0usize };
    let sub_dy = if step_y >= 2.0 { 1usize } else { 0usize };

    for dy in 0..dst_h {
        let uy0 = (((dy as f32 + 0.5) * step_y) as usize).min(up_h - 1);
        let uy1 = (uy0 + sub_dy).min(up_h - 1);
        let row_out = dy * dst_w * 4;

        for dx in 0..dst_w {
            let ux0 = (((dx as f32 + 0.5) * step_x) as usize).min(up_w - 1);
            let ux1 = (ux0 + sub_dx).min(up_w - 1);

            let (b, g, r) = if sub_dx == 0 && sub_dy == 0 {
                sample_upright_bgr(bgra, src_w, src_h, ux0, uy0, rot)
            } else {
                let p00 = sample_upright_bgr(bgra, src_w, src_h, ux0, uy0, rot);
                let p10 = sample_upright_bgr(bgra, src_w, src_h, ux1, uy0, rot);
                let p01 = sample_upright_bgr(bgra, src_w, src_h, ux0, uy1, rot);
                let p11 = sample_upright_bgr(bgra, src_w, src_h, ux1, uy1, rot);
                (
                    ((p00.0 as u16 + p10.0 as u16 + p01.0 as u16 + p11.0 as u16 + 2) >> 2) as u8,
                    ((p00.1 as u16 + p10.1 as u16 + p01.1 as u16 + p11.1 as u16 + 2) >> 2) as u8,
                    ((p00.2 as u16 + p10.2 as u16 + p01.2 as u16 + p11.2 as u16 + 2) >> 2) as u8,
                )
            };

            let di = row_out + dx * 4;
            dst[di] = b;
            dst[di + 1] = g;
            dst[di + 2] = r;
            dst[di + 3] = 255;
        }
    }

    Some((dst_w, dst_h))
}

/* ------------------------------------------------------------------ */
/* MediaPipe Palm Detection & 21-Keypoint HandPose ONNX Wrappers      */
/* ------------------------------------------------------------------ */

const PALM_INPUT_SIZE: usize = 192;
const HANDPOSE_INPUT_SIZE: usize = 224;
const PALM_ANCHOR_COUNT: usize = 2016;
const PALM_SCORE_THRESHOLD: f32 = 0.45;
const PALM_NMS_IOU_THRESHOLD: f32 = 0.30;
const HANDPOSE_CONF_THRESHOLD: f32 = 0.55;
const PALM_TRACK_REFRESH_FRAMES: u8 = 5;

#[derive(Debug, Clone, Copy)]
struct PalmDetection {
    /// `[x0, y0, x1, y1]` in upright pixel coordinates.
    bbox: [f32; 4],
    /// Wrist (`0`) and middle-finger MCP (`2`) in upright pixel coordinates.
    wrist: [f32; 2],
    middle_mcp: [f32; 2],
    score: f32,
}

fn build_palm_anchors() -> [[f32; 2]; PALM_ANCHOR_COUNT] {
    let mut anchors = [[0.0f32; 2]; PALM_ANCHOR_COUNT];
    let mut idx = 0usize;
    for (grid, n_anc) in [(24usize, 2usize), (12usize, 6usize)] {
        let g = grid as f32;
        for y in 0..grid {
            let cy = (y as f32 + 0.5) / g;
            for x in 0..grid {
                let cx = (x as f32 + 0.5) / g;
                for _ in 0..n_anc {
                    anchors[idx] = [cx, cy];
                    idx += 1;
                }
            }
        }
    }
    anchors
}

fn palm_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = a[2].min(b[2]);
    let iy1 = a[3].min(b[3]);
    let iw = (ix1 - ix0).max(0.0);
    let ih = (iy1 - iy0).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let area_b = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    inter / (area_a + area_b - inter).max(1e-6)
}

struct PalmDetModel {
    session: Session,
    input_buf: Vec<f32>,
    anchors: [[f32; 2]; PALM_ANCHOR_COUNT],
    candidates: Vec<PalmDetection>,
}

impl PalmDetModel {
    fn new(session: Session) -> Self {
        Self {
            session,
            input_buf: vec![0.0f32; PALM_INPUT_SIZE * PALM_INPUT_SIZE * 3],
            anchors: build_palm_anchors(),
            candidates: Vec::with_capacity(32),
        }
    }

    fn detect(&mut self, bgra: &[u8], width: usize, height: usize, out: &mut Vec<PalmDetection>) {
        out.clear();
        if width == 0 || height == 0 || bgra.len() < width * height * 4 {
            return;
        }
        fill_nhwc_rgb_01(
            bgra,
            width,
            height,
            PALM_INPUT_SIZE,
            PALM_INPUT_SIZE,
            &mut self.input_buf,
        );
        let Ok(tensor) = TensorRef::from_array_view((
            [1usize, PALM_INPUT_SIZE, PALM_INPUT_SIZE, 3],
            self.input_buf.as_slice(),
        )) else {
            return;
        };
        let Ok(outputs) = self.session.run(ort::inputs![tensor]) else {
            return;
        };
        if outputs.len() < 2 {
            return;
        }

        // Match outputs by last-dimension size (18-col box/landmark deltas vs 1-col score logits).
        let (o0_shape, o0_data) = match outputs[0].try_extract_tensor::<f32>() {
            Ok(v) => v,
            Err(_) => return,
        };
        let (o1_shape, o1_data) = match outputs[1].try_extract_tensor::<f32>() {
            Ok(v) => v,
            Err(_) => return,
        };
        let (preds, logits) =
            if o0_shape.last().copied() == Some(18) && o1_shape.last().copied() == Some(1) {
                (o0_data, o1_data)
            } else if o1_shape.last().copied() == Some(18) && o0_shape.last().copied() == Some(1) {
                (o1_data, o0_data)
            } else {
                return;
            };

        if logits.len() < PALM_ANCHOR_COUNT || preds.len() < PALM_ANCHOR_COUNT * 18 {
            return;
        }

        let rect = fit_letterbox(width, height, PALM_INPUT_SIZE, PALM_INPUT_SIZE);
        let inv_sx = width as f32 / rect.w.max(1) as f32;
        let inv_sy = height as f32 / rect.h.max(1) as f32;
        let off_x = rect.off_x as f32;
        let off_y = rect.off_y as f32;
        let input_f = PALM_INPUT_SIZE as f32;

        self.candidates.clear();
        for i in 0..PALM_ANCHOR_COUNT {
            let score = sigmoid(logits[i].clamp(-40.0, 40.0));
            if score < PALM_SCORE_THRESHOLD {
                continue;
            }
            let base = i * 18;
            let cx_m = preds[base] + self.anchors[i][0] * input_f;
            let cy_m = preds[base + 1] + self.anchors[i][1] * input_f;
            let bw_m = preds[base + 2];
            let bh_m = preds[base + 3];

            let x0 = ((cx_m - bw_m * 0.5) - off_x) * inv_sx;
            let y0 = ((cy_m - bh_m * 0.5) - off_y) * inv_sy;
            let x1 = ((cx_m + bw_m * 0.5) - off_x) * inv_sx;
            let y1 = ((cy_m + bh_m * 0.5) - off_y) * inv_sy;

            // Palm landmarks: 0 = wrist, 2 = middle-finger MCP (pairs at offsets 4 + 2*k).
            let wx_m = preds[base + 4] + self.anchors[i][0] * input_f;
            let wy_m = preds[base + 5] + self.anchors[i][1] * input_f;
            let mx_m = preds[base + 8] + self.anchors[i][0] * input_f;
            let my_m = preds[base + 9] + self.anchors[i][1] * input_f;

            self.candidates.push(PalmDetection {
                bbox: [x0, y0, x1, y1],
                wrist: [(wx_m - off_x) * inv_sx, (wy_m - off_y) * inv_sy],
                middle_mcp: [(mx_m - off_x) * inv_sx, (my_m - off_y) * inv_sy],
                score,
            });
        }

        self.candidates.sort_by(|a, b| b.score.total_cmp(&a.score));

        for cand in &self.candidates {
            if out.len() >= 2 {
                break;
            }
            let overlaps = out
                .iter()
                .any(|kept| palm_iou(kept.bbox, cand.bbox) > PALM_NMS_IOU_THRESHOLD);
            if !overlaps {
                out.push(*cand);
            }
        }
    }
}

struct HandPoseModel {
    session: Session,
    input_buf: Vec<f32>,
}

impl HandPoseModel {
    fn new(session: Session) -> Self {
        Self {
            session,
            input_buf: vec![0.0f32; HANDPOSE_INPUT_SIZE * HANDPOSE_INPUT_SIZE * 3],
        }
    }

    fn infer(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        palm: &PalmDetection,
    ) -> Option<HandKeypoints> {
        if width == 0 || height == 0 || bgra.len() < width * height * 4 {
            return None;
        }

        let dx_axis = palm.middle_mcp[0] - palm.wrist[0];
        let dy_axis = palm.middle_mcp[1] - palm.wrist[1];
        let mut radians = std::f32::consts::FRAC_PI_2 - (-dy_axis).atan2(dx_axis);
        radians -= 2.0
            * std::f32::consts::PI
            * ((radians + std::f32::consts::PI) / (2.0 * std::f32::consts::PI)).floor();

        let bw = (palm.bbox[2] - palm.bbox[0]).max(1.0);
        let bh = (palm.bbox[3] - palm.bbox[1]).max(1.0);
        let cx = 0.5 * (palm.bbox[0] + palm.bbox[2]) + 0.5 * bh * radians.sin();
        let cy = 0.5 * (palm.bbox[1] + palm.bbox[3]) - 0.5 * bh * radians.cos();
        let box_size = bw.max(bh) * 2.6;
        let scale = HANDPOSE_INPUT_SIZE as f32 / box_size.max(1.0);
        let inv_scale = 1.0 / scale;
        let cos_a = radians.cos();
        let sin_a = radians.sin();
        let half_in = HANDPOSE_INPUT_SIZE as f32 * 0.5;
        let inv_255 = 1.0f32 / 255.0;
        let max_sx = (width - 1) as f32;
        let max_sy = (height - 1) as f32;

        // Zero-allocation upright bilinear affine crop into `[1, 224, 224, 3]` RGB [0, 1].
        for dy in 0..HANDPOSE_INPUT_SIZE {
            let v = (dy as f32 - half_in) * inv_scale;
            let row_off = dy * HANDPOSE_INPUT_SIZE * 3;
            for dx in 0..HANDPOSE_INPUT_SIZE {
                let u = (dx as f32 - half_in) * inv_scale;
                let sx = cx + cos_a * u - sin_a * v;
                let sy = cy + sin_a * u + cos_a * v;
                let di = row_off + dx * 3;
                if sx < 0.0 || sy < 0.0 || sx > max_sx || sy > max_sy {
                    self.input_buf[di] = 0.0;
                    self.input_buf[di + 1] = 0.0;
                    self.input_buf[di + 2] = 0.0;
                    continue;
                }
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let x1 = (x0 + 1).min(width - 1);
                let y1 = (y0 + 1).min(height - 1);
                let wx = sx - x0 as f32;
                let wy = sy - y0 as f32;
                let i00 = (y0 * width + x0) * 4;
                let i10 = (y0 * width + x1) * 4;
                let i01 = (y1 * width + x0) * 4;
                let i11 = (y1 * width + x1) * 4;

                let w00 = (1.0 - wx) * (1.0 - wy);
                let w10 = wx * (1.0 - wy);
                let w01 = (1.0 - wx) * wy;
                let w11 = wx * wy;

                let r = bgra[i00 + 2] as f32 * w00
                    + bgra[i10 + 2] as f32 * w10
                    + bgra[i01 + 2] as f32 * w01
                    + bgra[i11 + 2] as f32 * w11;
                let g = bgra[i00 + 1] as f32 * w00
                    + bgra[i10 + 1] as f32 * w10
                    + bgra[i01 + 1] as f32 * w01
                    + bgra[i11 + 1] as f32 * w11;
                let b = bgra[i00] as f32 * w00
                    + bgra[i10] as f32 * w10
                    + bgra[i01] as f32 * w01
                    + bgra[i11] as f32 * w11;

                self.input_buf[di] = r * inv_255;
                self.input_buf[di + 1] = g * inv_255;
                self.input_buf[di + 2] = b * inv_255;
            }
        }

        let tensor = TensorRef::from_array_view((
            [1usize, HANDPOSE_INPUT_SIZE, HANDPOSE_INPUT_SIZE, 3],
            self.input_buf.as_slice(),
        ))
        .ok()?;
        let outputs = self.session.run(ort::inputs![tensor]).ok()?;
        if outputs.len() < 4 {
            return None;
        }

        let conf_out = outputs.get("Identity_1").unwrap_or(&outputs[1]);
        let (_, conf_data) = conf_out.try_extract_tensor::<f32>().ok()?;
        let confidence = *conf_data.first()?;
        if !confidence.is_finite() || confidence < HANDPOSE_CONF_THRESHOLD {
            return None;
        }

        let crop_out = outputs.get("Identity").unwrap_or(&outputs[0]);
        let (_, crop_data) = crop_out.try_extract_tensor::<f32>().ok()?;
        let world_out = outputs.get("Identity_3").unwrap_or(&outputs[3]);
        let (_, world_data) = world_out.try_extract_tensor::<f32>().ok()?;
        if crop_data.len() < 63 || world_data.len() < 63 {
            return None;
        }

        let mut lm_crop = [[0.0f32; 3]; 21];
        let mut lm_img_norm = [[0.0f32; 2]; 21];
        let mut lm_world = [[0.0f32; 3]; 21];
        let inv_w = 1.0 / width as f32;
        let inv_h = 1.0 / height as f32;

        for k in 0..21 {
            let b = k * 3;
            let lx = crop_data[b];
            let ly = crop_data[b + 1];
            let lz = crop_data[b + 2];
            lm_crop[k] = [lx, ly, lz];

            let u = (lx - half_in) * inv_scale;
            let v = (ly - half_in) * inv_scale;
            let ix = cx + cos_a * u - sin_a * v;
            let iy = cy + sin_a * u + cos_a * v;
            lm_img_norm[k] = [ix * inv_w, iy * inv_h];
            lm_world[k] = [world_data[b], world_data[b + 1], world_data[b + 2]];
        }

        let handedness = outputs
            .get("Identity_2")
            .unwrap_or(&outputs[2])
            .try_extract_tensor::<f32>()
            .ok()
            .and_then(|(_, d)| d.first().copied())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(0.5);

        Some(HandKeypoints {
            lm_crop,
            lm_img_norm,
            img_aspect: width as f32 * inv_h,
            lm_world,
            confidence,
            handedness,
        })
    }
}

// Reuse hand inference only when requested. Two points near the eyes or nose
// reject stray fingertip noise and avoid drawing glasses over a raised hand.
fn hand_over_face(hands: &[HandKeypoints], lm: FaceLandmarks5) -> bool {
    hands.iter().any(|hand| {
        if !(0.8..=1.).contains(&hand.confidence) || !(0.1..=10.).contains(&hand.img_aspect) {
            return false;
        }
        let dist = |x: f32, y: f32| (x * hand.img_aspect).hypot(y);
        let radius = 0.55 * dist(lm[0].0 - lm[1].0, lm[0].1 - lm[1].1);
        hand.lm_img_norm
            .iter()
            .filter(|p| {
                lm[..3]
                    .iter()
                    .any(|&(x, y)| dist(p[0] - x, p[1] - y) < radius)
            })
            .nth(1)
            .is_some()
    })
}

// This gesture is deliberately scoped to practice. It cannot change camera settings.
pub(crate) fn closed_fist(hands: &[HandKeypoints]) -> bool {
    let [h] = hands else {
        return false;
    };
    let p = &h.lm_img_norm;
    if !(0.8..=1.0).contains(&h.confidence)
        || !(0.1..=10.).contains(&h.img_aspect)
        || !p.iter().flatten().all(|v| (0.0..=1.).contains(v))
    {
        return false;
    }
    let dist = |i: usize, j: usize| ((p[i][0] - p[j][0]) * h.img_aspect).hypot(p[i][1] - p[j][1]);
    let palm = dist(0, 9);
    palm >= 0.035
        && dist(4, 9) < 0.85 * palm
        && [8, 12, 16, 20].into_iter().all(|i| {
            dist(i, 0) < 1.1 * palm
                && dist(i, 0) + 0.1 * palm < dist(i - 2, 0)
                && dist(i, i - 3) < 0.7 * palm
        })
}

#[derive(Default)]
struct CancelHold(Option<(Instant, Instant)>);
impl CancelHold {
    fn observe(&mut self, at: Instant, fist: bool) -> bool {
        if !fist {
            self.0 = None;
            return false;
        }
        let start = match self.0 {
            Some((start, prev))
                if at > prev && at.duration_since(prev) <= Duration::from_millis(200) =>
            {
                start
            }
            _ => at,
        };
        self.0 = Some((start, at));
        at.duration_since(start) >= Duration::from_millis(500)
    }
}

#[test]
fn fist_cancel_requires_continuous_single_hand() {
    let mut hand = HandKeypoints {
        lm_img_norm: [[0.5, 0.6]; 21],
        lm_world: [[0.; 3]; 21],
        lm_crop: [[0.; 3]; 21],
        confidence: 0.9,
        handedness: 0.5,
        img_aspect: 1.,
    };
    hand.lm_img_norm[0] = [0.5, 0.8];
    for i in [6, 10, 14, 18] {
        hand.lm_img_norm[i] = [0.5, 0.54];
    }
    assert!(closed_fist(&[hand]));
    assert!(!closed_fist(&[hand, hand]));
    hand.lm_img_norm[8] = [0.5, 0.3];
    assert!(!closed_fist(&[hand]));
    let mut hold = CancelHold::default();
    let t = Instant::now();
    for ms in [0, 100, 200, 600, 700, 800, 900, 1000] {
        assert!(!hold.observe(t + Duration::from_millis(ms), true));
    }
    assert!(hold.observe(t + Duration::from_millis(1100), true));
    assert!(!hold.observe(t + Duration::from_millis(1200), false));
}

// Require one extended index finger and three folded fingers. Never infer a
// pointer location from a silhouette or choose between competing hands.
fn pointing_tip(hands: &[HandKeypoints]) -> Option<(f32, f32)> {
    let [hand] = hands else {
        return None;
    };
    if !(0.75..=1.).contains(&hand.confidence) || !(0.1..=10.).contains(&hand.img_aspect) {
        return None;
    }
    let p = &hand.lm_img_norm;
    if !p.iter().flatten().all(|v| (0.0..=1.).contains(v)) {
        return None;
    }
    let dist =
        |i: usize, j: usize| ((p[i][0] - p[j][0]) * hand.img_aspect).hypot(p[i][1] - p[j][1]);
    let palm = dist(0, 9);
    if palm < 0.035
        || dist(8, 0) < 1.45 * palm
        || dist(8, 0) < dist(6, 0) + 0.25 * palm
        || dist(5, 8) < 0.85 * (dist(5, 6) + dist(6, 7) + dist(7, 8))
        || [12, 16, 20]
            .into_iter()
            .any(|i| dist(i, 0) > dist(i - 2, 0) + 0.10 * palm)
    {
        return None;
    }
    Some((p[8][0], p[8][1]))
}

#[test]
fn pointer_requires_one_confident_index() {
    let mut hand = HandKeypoints {
        lm_img_norm: [[0.5, 0.6]; 21],
        lm_world: [[0.; 3]; 21],
        lm_crop: [[0.; 3]; 21],
        confidence: 0.9,
        handedness: 0.5,
        img_aspect: 1.,
    };
    hand.lm_img_norm[0] = [0.5, 0.8];
    for i in 5..=8 {
        hand.lm_img_norm[i] = [0.5, 0.6 - (i - 5) as f32 * 0.1];
    }
    assert!(pointing_tip(&[hand]).is_some());
    assert!(pointing_tip(&[hand, hand]).is_none());
    hand.lm_img_norm[12] = [0.5, 0.3];
    assert!(pointing_tip(&[hand]).is_none());
    hand.lm_img_norm[12] = [0.5, 0.6];
    hand.confidence = 0.2;
    assert!(pointing_tip(&[hand]).is_none());
}

fn align_palms(cur: &mut [HandKeypoints], prev: &[HandKeypoints]) -> bool {
    fn cost(a: &HandKeypoints, b: &HandKeypoints) -> f32 {
        let [x, y] = a.lm_img_norm[9];
        let [u, v] = b.lm_img_norm[9];
        (x - u).hypot(y - v)
            + if (a.handedness - b.handedness).abs() > 0.75 {
                0.2
            } else {
                0.0
            }
    }
    if cur.len() != prev.len() || cur.len() > 2 {
        return false;
    }
    if cur.len() == 2 {
        let straight = cost(&cur[0], &prev[0]) + cost(&cur[1], &prev[1]);
        let swapped = cost(&cur[1], &prev[0]) + cost(&cur[0], &prev[1]);
        if (straight - swapped).abs() < 0.04 {
            return false;
        }
        if swapped < straight {
            cur.swap(0, 1);
        }
    }
    cur.iter().zip(prev).all(|(a, b)| cost(a, b) <= 0.15)
}

fn palm_from_keypoints(kp: &HandKeypoints, width: usize, height: usize) -> PalmDetection {
    const PALM_IDS: [usize; 7] = [0, 1, 2, 5, 9, 13, 17];
    let w = width as f32;
    let h = height as f32;
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for &id in &PALM_IDS {
        let px = kp.lm_img_norm[id][0] * w;
        let py = kp.lm_img_norm[id][1] * h;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    PalmDetection {
        bbox: [min_x, min_y, max_x, max_y],
        wrist: [kp.lm_img_norm[0][0] * w, kp.lm_img_norm[0][1] * h],
        middle_mcp: [kp.lm_img_norm[9][0] * w, kp.lm_img_norm[9][1] * h],
        score: kp.confidence,
    }
}

fn compute_face_skin_prior(
    bgra: &[u8],
    width: usize,
    height: usize,
    face: FaceRect,
) -> Option<(f32, f32)> {
    if width == 0 || height == 0 || bgra.len() < width * height * 4 {
        return None;
    }
    let x0 = ((face.x + face.width * 0.25).clamp(0.0, 1.0) * width as f32) as usize;
    let x1 = ((face.x + face.width * 0.75).clamp(0.0, 1.0) * width as f32) as usize;
    let y0 = ((face.y + face.height * 0.25).clamp(0.0, 1.0) * height as f32) as usize;
    let y1 = ((face.y + face.height * 0.75).clamp(0.0, 1.0) * height as f32) as usize;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let step_x = ((x1 - x0) / 16).max(1);
    let step_y = ((y1 - y0) / 16).max(1);
    let mut sum_cb = 0.0f32;
    let mut sum_cr = 0.0f32;
    let mut count = 0usize;
    let mut y = y0;
    while y < y1 {
        let row = y * width * 4;
        let mut x = x0;
        while x < x1 {
            let i = row + x * 4;
            let (is_skin, _, cb, cr) = is_skin_ycbcr(bgra[i + 2], bgra[i + 1], bgra[i]);
            if is_skin {
                sum_cb += cb as f32;
                sum_cr += cr as f32;
                count += 1;
            }
            x += step_x;
        }
        y += step_y;
    }
    if count >= 8 {
        Some((sum_cb / count as f32, sum_cr / count as f32))
    } else {
        None
    }
}

/* ------------------------------------------------------------------ */
/* LocalVisionEngine (Synchronous Local AI + Graceful CPU Fallback)   */
/* ------------------------------------------------------------------ */

/// Self-contained 100% local vision engine supporting YuNet ONNX face detection, MediaPipe
/// Selfie Segmentation ONNX person matting, pure-Rust [`FaceDetector`] fallback, and scoped
/// [`GestureDetector`].
pub struct LocalVisionEngine {
    backend: MlBackendStatus,
    yunet: Option<YunetModel>,
    segmenter: Option<SelfieSegmenterModel>,
    palm_det: Option<PalmDetModel>,
    hand_pose: Option<HandPoseModel>,
    fallback_face: FaceDetector,
    gesture: GestureDetector,
    last_face: Option<FaceRect>,
    primary: Option<FaceRect>,
    last_landmarks: Option<FaceLandmarks5>,
    frames_without_face: usize,
    last_primary_at: Option<Instant>,
    tracked_palms: Vec<PalmDetection>,
    palm_scratch: Vec<PalmDetection>,
    hand_kp_scratch: Vec<HandKeypoints>,
    /// Previous frame's 21 hand keypoints for jitter-suppressing EMA smoothing.
    prev_hand_kps: Vec<HandKeypoints>,
    palm_refresh_countdown: u8,
    /// Pre-allocated upright scratch used by `detect_face_rotated` when YuNet is active.
    rotated_scratch: Vec<u8>,
    /// Retained so each ONNX session can be built lazily on first need (PM-3 = B).
    config: VisionConfig,
    ort_env: Option<Environment>,
    ort_env_attempted: bool,
    yunet_attempted: bool,
    segmenter_attempted: bool,
    hand_models_attempted: bool,
}

/// Backend precedence when models load one at a time: DirectML wins over CPU,
/// and any ONNX backend wins over the CPU fallback.
fn promote_backend(current: MlBackendStatus, loaded: MlBackendStatus) -> MlBackendStatus {
    if loaded == MlBackendStatus::OnnxDirectMl || current == MlBackendStatus::FastCpuFallback {
        loaded
    } else {
        current
    }
}

impl LocalVisionEngine {
    /// Initializes the local vision engine **without probing ONNX Runtime or
    /// loading any session**: each model session is built lazily on its first
    /// actual need (first face request loads YuNet only, first matte request
    /// loads the segmenter only), and a failed/absent load is attempted once.
    ///
    /// **Never panics or fails startup**: if ONNX Runtime or any model file is absent or cannot
    /// load, inference cleanly uses [`MlBackendStatus::FastCpuFallback`] (or partial ONNX
    /// coverage if only one model is present).
    pub fn new(config: &VisionConfig) -> Self {
        Self {
            backend: MlBackendStatus::FastCpuFallback,
            yunet: None,
            segmenter: None,
            palm_det: None,
            hand_pose: None,
            fallback_face: FaceDetector::new(),
            gesture: GestureDetector::with_mode(config.gesture_mode),
            last_face: None,
            primary: None,
            last_landmarks: None,
            frames_without_face: 100,
            last_primary_at: None,
            tracked_palms: Vec::with_capacity(2),
            palm_scratch: Vec::with_capacity(2),
            hand_kp_scratch: Vec::with_capacity(2),
            prev_hand_kps: Vec::with_capacity(2),
            palm_refresh_countdown: 0,
            rotated_scratch: vec![0u8; MAILBOX_MAX_BYTES],
            config: config.clone(),
            ort_env: None,
            ort_env_attempted: false,
            yunet_attempted: false,
            segmenter_attempted: false,
            hand_models_attempted: false,
        }
    }

    fn onnx_disabled(&self) -> bool {
        self.config.disable_onnx || self.config.compute_mode == VisionComputeMode::PureRustOnly
    }

    /// Updates compute mode at runtime; drops or re-probes ONNX sessions safely as needed.
    pub fn set_compute_mode(&mut self, mode: VisionComputeMode) {
        if self.config.compute_mode == mode {
            return;
        }
        self.config.compute_mode = mode;
        self.yunet = None;
        self.segmenter = None;
        self.palm_det = None;
        self.hand_pose = None;
        self.yunet_attempted = false;
        self.segmenter_attempted = false;
        self.hand_models_attempted = false;
        self.tracked_palms.clear();
        self.palm_refresh_countdown = 0;
        self.backend = MlBackendStatus::FastCpuFallback;
    }

    /// Updates group-framing mode live on the engine.
    pub fn set_group_framing(&mut self, enabled: bool) {
        self.config.group_framing = enabled;
    }

    pub fn set_prototype_bank(&mut self, bank: GesturePrototypeBank) {
        self.gesture.set_prototype_bank(bank);
    }

    pub fn prototype_bank(&self) -> &GesturePrototypeBank {
        self.gesture.prototype_bank()
    }

    pub fn clear_prototypes(&mut self) {
        self.gesture.clear_prototypes();
    }

    pub fn clear_gesture_prototypes(&mut self, gesture: HandGesture) {
        self.gesture.clear_gesture_prototypes(gesture);
    }

    pub fn capture_prototype_from_upright(
        &mut self,
        gesture: HandGesture,
        upright_bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
    ) -> bool {
        let chroma_prior = self.fallback_face.skin_chroma_prior();
        self.gesture.capture_prototype_from_frame(
            gesture,
            upright_bgra,
            width,
            height,
            face,
            chroma_prior,
        )
    }

    /// Lazily initializes the shared ONNX Runtime environment (once per engine,
    /// on top of the process-global cached environment).
    fn ort_environment(&mut self) -> Option<Environment> {
        if let Some(env) = self.ort_env.as_ref() {
            return Some(env.clone());
        }
        if self.ort_env_attempted || self.onnx_disabled() {
            return None;
        }
        self.ort_env_attempted = true;
        let Some(dylib_path) = discover_ort_dylib(self.config.ort_dylib_path.as_deref()) else {
            tracing::debug!("ONNX Runtime library not found; using Fast CPU Fallback");
            return None;
        };
        match get_or_init_ort_env(&dylib_path) {
            Ok(env) => {
                self.ort_env = Some(env.clone());
                Some(env)
            }
            Err(err) => {
                tracing::warn!("{err}; falling back to Fast CPU Fallback");
                None
            }
        }
    }

    /// Builds the YuNet session on first face-detection need; no-op afterwards.
    fn ensure_yunet(&mut self) {
        if self.yunet.is_some() || self.yunet_attempted {
            return;
        }
        self.yunet_attempted = true;
        if self.onnx_disabled() {
            return;
        }
        let Some(path) = discover_model_file(
            self.config.model_dir.as_deref(),
            &[
                "yunet.onnx",
                "face_detection_yunet_2023mar.onnx",
                "face_detection_yunet_2023mar_int8bq.onnx",
                "face_detection_yunet_2023mar_int8.onnx",
            ],
        ) else {
            return;
        };
        let Some(env) = self.ort_environment() else {
            return;
        };
        match build_session_with_best_ep(&env, &path, self.config.compute_mode) {
            Ok((session, backend)) => {
                tracing::info!(
                    model = %path.display(),
                    backend = backend.status_label(),
                    "Loaded local YuNet face detection model"
                );
                self.backend = promote_backend(self.backend, backend);
                self.yunet = Some(YunetModel::new(session, self.config.face_score_threshold));
            }
            Err(err) => {
                tracing::warn!("{err}; face detection will use Fast CPU Fallback");
            }
        }
    }

    /// Builds the selfie-segmentation session on first matte need; no-op afterwards.
    fn ensure_segmenter(&mut self) {
        if self.segmenter.is_some() || self.segmenter_attempted {
            return;
        }
        self.segmenter_attempted = true;
        if self.onnx_disabled() {
            return;
        }
        let Some(path) = discover_model_file(
            self.config.model_dir.as_deref(),
            &[
                "selfie_segmenter.onnx",
                "selfie_segmenter_landscape.onnx",
                "selfie_segmenter_int8.onnx",
            ],
        ) else {
            return;
        };
        let Some(env) = self.ort_environment() else {
            return;
        };
        match build_session_with_best_ep(&env, &path, self.config.compute_mode) {
            Ok((session, backend)) => {
                tracing::info!(
                    model = %path.display(),
                    backend = backend.status_label(),
                    "Loaded local MediaPipe Selfie Segmentation model"
                );
                self.backend = promote_backend(self.backend, backend);
                self.segmenter = Some(SelfieSegmenterModel::new(session));
            }
            Err(err) => {
                tracing::warn!("{err}; portrait segmentation matte disabled");
            }
        }
    }

    /// Builds the MediaPipe Palm Detection + 21-Keypoint HandPose sessions on first gesture
    /// need (`want_gesture == true` and `compute_mode != PureRustOnly`); no-op afterwards.
    fn ensure_hand_models(&mut self) {
        if (self.palm_det.is_some() && self.hand_pose.is_some()) || self.hand_models_attempted {
            return;
        }
        self.hand_models_attempted = true;
        if self.onnx_disabled() {
            return;
        }
        let Some(palm_path) = discover_model_file(
            self.config.model_dir.as_deref(),
            &[
                "palm_detection_mediapipe_2023feb.onnx",
                "palm_detection_mediapipe.onnx",
            ],
        ) else {
            return;
        };
        let Some(pose_path) = discover_model_file(
            self.config.model_dir.as_deref(),
            &[
                "handpose_estimation_mediapipe_2023feb.onnx",
                "handpose_estimation_mediapipe.onnx",
            ],
        ) else {
            return;
        };
        let Some(env) = self.ort_environment() else {
            return;
        };
        let palm_res = build_session_with_best_ep(&env, &palm_path, self.config.compute_mode);
        let pose_res = build_session_with_best_ep(&env, &pose_path, self.config.compute_mode);
        match (palm_res, pose_res) {
            (Ok((palm_sess, b_palm)), Ok((pose_sess, b_pose))) => {
                tracing::info!(
                    palm = %palm_path.display(),
                    pose = %pose_path.display(),
                    backend = b_pose.status_label(),
                    "Loaded local MediaPipe PalmDet + HandPose ONNX models"
                );
                self.backend = promote_backend(self.backend, b_palm);
                self.backend = promote_backend(self.backend, b_pose);
                self.palm_det = Some(PalmDetModel::new(palm_sess));
                self.hand_pose = Some(HandPoseModel::new(pose_sess));
            }
            (Err(err), _) | (_, Err(err)) => {
                tracing::warn!("{err}; hand gestures will use PureRust fallback");
            }
        }
    }

    /// Returns the active inference backend status.
    pub fn backend_status(&self) -> MlBackendStatus {
        self.backend
    }

    /// Returns the human-readable backend status label (`"Local AI (ONNX DirectML)"`,
    /// `"Local AI (ONNX CPU)"`, or `"Fast CPU Fallback"`).
    pub fn status_label(&self) -> &'static str {
        self.backend.status_label()
    }

    /// True if the local YuNet ONNX face model is loaded and active.
    pub fn has_face_model(&self) -> bool {
        self.yunet.is_some()
    }

    /// True if the local MediaPipe Selfie Segmentation ONNX model is loaded and active.
    pub fn has_segmentation_model(&self) -> bool {
        self.segmenter.is_some()
    }

    /// True if both MediaPipe Palm Detection and 21-Keypoint HandPose ONNX models are loaded.
    pub fn has_hand_models(&self) -> bool {
        self.palm_det.is_some() && self.hand_pose.is_some()
    }

    /// Honest Portrait Bokeh status: a loaded segmenter produces real mattes;
    /// without one, bokeh blur is the explicitly labelled oval fallback.
    pub fn portrait_bokeh_status_label(&self) -> &'static str {
        if self.segmenter.is_some() {
            SEGMENTATION_MATTE_ACTIVE_LABEL
        } else {
            FALLBACK_OVAL_BOKEH_LABEL
        }
    }

    /// Updates the gesture classifier repertoire (`CoreThree` vs `AllSix`).
    pub fn set_gesture_mode(&mut self, mode: GestureMode) {
        self.gesture.set_mode(mode);
    }

    /// Resets temporal tracking, face hold state, landmarks, and gesture debouncers.
    pub fn reset(&mut self) {
        self.prev_hand_kps.clear();
        self.hand_kp_scratch.clear();
        self.primary = None;
        self.fallback_face.reset();
        self.gesture.reset();
        self.last_face = None;
        self.last_landmarks = None;
        self.frames_without_face = 100;
        self.last_primary_at = None;
        self.tracked_palms.clear();
        self.palm_refresh_countdown = 0;
    }

    // Keep composition through short occlusions without transferring AR or metering
    // to a bystander. Measure elapsed time independently of inference cadence.
    fn track_detection(
        &mut self,
        detected: Option<(FaceRect, FaceRect, Option<FaceLandmarks5>)>,
        now: Instant,
    ) -> (Option<FaceRect>, Option<FaceLandmarks5>) {
        let recent = self
            .last_primary_at
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(300));
        if !recent {
            self.primary = None;
            self.last_face = None;
            self.last_landmarks = None;
        }
        if let Some((framing, primary, raw)) = detected {
            let switched = self.primary.is_some_and(|p| {
                let distance = (p.center_x - primary.center_x).hypot(p.center_y - primary.center_y);
                distance > (0.85 * p.width.max(primary.width)).clamp(0.12, 0.28)
                    && face_iou(p, primary) < 0.05
            });
            if !switched {
                self.primary = Some(primary);
                self.last_primary_at = Some(now);
                self.last_face = Some(framing);
                self.frames_without_face = 0;
                return (Some(framing), self.smooth_landmarks(raw));
            }
        }
        self.frames_without_face = self.frames_without_face.saturating_add(1);
        self.last_landmarks = None;
        let held = self.last_face.map(|mut f| {
            f.confidence *= 0.85;
            f
        });
        (held, None)
    }

    fn smooth_landmarks(&mut self, raw: Option<FaceLandmarks5>) -> Option<FaceLandmarks5> {
        let Some(curr) = raw else {
            self.last_landmarks = None;
            return None;
        };
        let smoothed = match self.last_landmarks {
            Some(prev) => {
                // Reset immediately on large jumps (e.g., camera flip or fast cut).
                let jump = (curr[2].0 - prev[2].0).abs() + (curr[2].1 - prev[2].1).abs();
                if jump > 0.28 {
                    curr
                } else {
                    // Dampen subpixel drift but follow fast head motion with little lag.
                    let motion = curr
                        .iter()
                        .zip(prev)
                        .map(|(a, b)| (a.0 - b.0).hypot(a.1 - b.1))
                        .fold(0.0_f32, f32::max);
                    let alpha = (0.32 + 12.0 * motion).min(0.93);
                    let mut out = [(0.0f32, 0.0f32); 5];
                    for k in 0..5 {
                        out[k] = (
                            prev[k].0 + (curr[k].0 - prev[k].0) * alpha,
                            prev[k].1 + (curr[k].1 - prev[k].1) * alpha,
                        );
                    }
                    out
                }
            }
            None => curr,
        };
        self.last_landmarks = Some(smoothed);
        Some(smoothed)
    }

    /// Detects the primary face and smoothed 5 facial landmarks (when YuNet is active)
    /// on an upright premultiplied BGRA buffer.
    pub fn detect_face_with_landmarks_upright(
        &mut self,
        upright_bgra: &[u8],
        width: usize,
        height: usize,
    ) -> (Option<FaceRect>, Option<FaceLandmarks5>) {
        self.ensure_yunet();
        if let Some(yunet) = self.yunet.as_mut() {
            let detected = yunet.detect_with_group_and_landmarks(
                upright_bgra,
                width,
                height,
                self.primary,
                self.config.group_framing,
            );
            return self.track_detection(detected, Instant::now());
        }

        self.last_landmarks = None;
        let face = self.fallback_face.detect_rotated_with_group(
            upright_bgra,
            width,
            height,
            0,
            self.config.group_framing,
        );
        self.last_face = face;
        (face, None)
    }

    /// Detects the primary face on an upright premultiplied BGRA buffer using YuNet ONNX when
    /// available, or transparently falling back to [`FaceDetector::detect`].
    pub fn detect_face_upright(
        &mut self,
        upright_bgra: &[u8],
        width: usize,
        height: usize,
    ) -> Option<FaceRect> {
        self.detect_face_with_landmarks_upright(upright_bgra, width, height)
            .0
    }

    /// Detects the primary face on a raw (possibly rotated) BGRA buffer, returning upright coordinates.
    pub fn detect_face_rotated(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        rotation_deg: u32,
    ) -> Option<FaceRect> {
        self.ensure_yunet();
        if self.yunet.is_none() {
            let face = self.fallback_face.detect_rotated_with_group(
                bgra,
                width,
                height,
                rotation_deg,
                self.config.group_framing,
            );
            self.last_face = face;
            return face;
        }
        if self.rotated_scratch.len() < MAILBOX_MAX_BYTES {
            self.rotated_scratch.resize(MAILBOX_MAX_BYTES, 0);
        }
        let (uw, uh) =
            downscale_upright_bgra(bgra, width, height, rotation_deg, &mut self.rotated_scratch)?;
        let active = uw * uh * 4;
        // Split borrow via Yunet path so `rotated_scratch` is reused with zero allocation.
        if let Some(yunet) = self.yunet.as_mut() {
            let detected = yunet.detect_with_group_and_landmarks(
                &self.rotated_scratch[..active],
                uw,
                uh,
                self.primary,
                self.config.group_framing,
            );
            return self.track_detection(detected, Instant::now()).0;
        }
        None
    }

    /// Runs MediaPipe Selfie Segmentation into `dst_matte` (`MATTE_BYTES = 256*144`).
    /// Returns `false` if no segmentation model is loaded.
    pub fn segment_person_upright(
        &mut self,
        upright_bgra: &[u8],
        width: usize,
        height: usize,
        dst_matte: &mut [u8],
    ) -> bool {
        self.ensure_segmenter();
        let Some(seg) = self.segmenter.as_mut() else {
            return false;
        };
        seg.segment(upright_bgra, width, height, dst_matte)
    }

    /// Detects hand gestures on an upright BGRA buffer using wall-clock `dt_ms`.
    pub fn detect_gesture_upright(
        &mut self,
        upright_bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
        dt_ms: u32,
    ) -> GestureResult {
        let landmarks = self.last_landmarks;
        self.detect_gesture_upright_with_landmarks(
            upright_bgra,
            width,
            height,
            face,
            landmarks.as_ref(),
            dt_ms,
        )
    }

    /// Detects hand gestures using MediaPipe PalmDet + 21-Keypoint HandPose ONNX when staged
    /// (and `compute_mode != PureRustOnly`), or falls back cleanly to `GestureDetector` PureRust.
    pub fn detect_gesture_upright_with_landmarks(
        &mut self,
        upright_bgra: &[u8],
        width: usize,
        height: usize,
        face: Option<FaceRect>,
        face_landmarks: Option<&FaceLandmarks5>,
        dt_ms: u32,
    ) -> GestureResult {
        self.ensure_hand_models();
        if let (Some(palm_det), Some(hand_pose)) = (self.palm_det.as_mut(), self.hand_pose.as_mut())
        {
            let run_full_palm = self.tracked_palms.is_empty() || self.palm_refresh_countdown == 0;
            if run_full_palm {
                palm_det.detect(upright_bgra, width, height, &mut self.palm_scratch);
            } else {
                self.palm_scratch.clear();
                self.palm_scratch.extend_from_slice(&self.tracked_palms);
            }

            self.hand_kp_scratch.clear();
            for palm in &self.palm_scratch {
                if let Some(kp) = hand_pose.infer(upright_bgra, width, height, palm) {
                    self.hand_kp_scratch.push(kp);
                }
            }

            // If tracked ROI lost the hand mid-stream, immediately fall back to full palm sweep.
            if !run_full_palm && self.hand_kp_scratch.is_empty() {
                palm_det.detect(upright_bgra, width, height, &mut self.palm_scratch);
                for palm in &self.palm_scratch {
                    if let Some(kp) = hand_pose.infer(upright_bgra, width, height, palm) {
                        self.hand_kp_scratch.push(kp);
                    }
                }
            }

            self.tracked_palms.clear();
            if !self.hand_kp_scratch.is_empty() {
                for kp in &self.hand_kp_scratch {
                    self.tracked_palms
                        .push(palm_from_keypoints(kp, width, height));
                }
                self.palm_refresh_countdown = if run_full_palm {
                    PALM_TRACK_REFRESH_FRAMES
                } else {
                    self.palm_refresh_countdown.saturating_sub(1)
                };
            } else {
                self.palm_refresh_countdown = 0;
            }

            // Detector order is unstable on palm refresh. Match before filtering.
            if !align_palms(&mut self.hand_kp_scratch, &self.prev_hand_kps) {
                self.prev_hand_kps.clear();
                self.gesture.interrupt_hold();
            }
            // Lightly smooth 21 hand keypoints with EMA (alpha = 0.65) to kill frame-to-frame
            // jitter and stabilize 500 ms holds before MLP classification.
            if !self.hand_kp_scratch.is_empty()
                && self.prev_hand_kps.len() == self.hand_kp_scratch.len()
            {
                const KP_EMA_ALPHA: f32 = 0.65;
                const KP_EMA_INV: f32 = 1.0 - KP_EMA_ALPHA;
                for (cur, prev) in self
                    .hand_kp_scratch
                    .iter_mut()
                    .zip(self.prev_hand_kps.iter_mut())
                {
                    // Jump guard: reset smoothing if the hand moved > 15% of frame width/height.
                    let dx = cur.lm_img_norm[9][0] - prev.lm_img_norm[9][0];
                    let dy = cur.lm_img_norm[9][1] - prev.lm_img_norm[9][1];
                    if dx * dx + dy * dy <= 0.15 * 0.15 {
                        for k in 0..21 {
                            cur.lm_img_norm[k][0] = prev.lm_img_norm[k][0] * KP_EMA_INV
                                + cur.lm_img_norm[k][0] * KP_EMA_ALPHA;
                            cur.lm_img_norm[k][1] = prev.lm_img_norm[k][1] * KP_EMA_INV
                                + cur.lm_img_norm[k][1] * KP_EMA_ALPHA;
                            for c in 0..3 {
                                cur.lm_world[k][c] = prev.lm_world[k][c] * KP_EMA_INV
                                    + cur.lm_world[k][c] * KP_EMA_ALPHA;
                            }
                        }
                    }
                    *prev = *cur;
                }
            } else {
                self.prev_hand_kps.clear();
                self.prev_hand_kps.extend_from_slice(&self.hand_kp_scratch);
            }

            let event = self.gesture.detect_from_keypoints_dt(
                &self.hand_kp_scratch,
                face,
                face_landmarks,
                dt_ms,
            );
            return GestureResult {
                event,
                hold_progress: self.gesture.hold_progress(),
                mode: self.gesture.mode(),
            };
        }

        let chroma_prior = self
            .fallback_face
            .skin_chroma_prior()
            .or_else(|| face.and_then(|f| compute_face_skin_prior(upright_bgra, width, height, f)));
        let event = self.gesture.detect_with_chroma_dt(
            upright_bgra,
            width,
            height,
            face,
            chroma_prior,
            dt_ms,
        );
        GestureResult {
            event,
            hold_progress: self.gesture.hold_progress(),
            mode: self.gesture.mode(),
        }
    }

    /// Returns the currently held gesture candidate being debounced (`None` if idle or in cooldown).
    pub fn active_gesture_candidate(&self) -> Option<HandGesture> {
        self.gesture.active_candidate()
    }
}

/* ------------------------------------------------------------------ */
/* AsyncVisionPipeline (Triple-Buffered Zero-Stall Background Worker) */
/* ------------------------------------------------------------------ */

struct MailboxSlot {
    submitted: Instant,
    source_size: (u32, u32),
    bgra: Vec<u8>,
    width: usize,
    height: usize,
    rotation_deg: u32,
    want_face: bool,
    want_matte: bool,
    want_gesture: bool,
    has_frame: bool,
}

impl MailboxSlot {
    fn new() -> Self {
        Self {
            submitted: Instant::now(),
            source_size: (0, 0),
            bgra: vec![0u8; MAILBOX_MAX_BYTES],
            width: 0,
            height: 0,
            rotation_deg: 0,
            want_face: false,
            want_matte: false,
            want_gesture: false,
            has_frame: false,
        }
    }
}

struct SharedMailbox {
    pending: MailboxSlot,
    shutdown: bool,
    reset_requested: bool,
    generation: u64,
    transform_generation: u64,
    last_submitted_rotation: u32,
    last_source_size: (u32, u32),
    gesture_mode_override: Option<GestureMode>,
    compute_mode_override: Option<VisionComputeMode>,
    max_fps_override: Option<u32>,
    group_framing_override: Option<bool>,
    prototype_bank_override: Option<GesturePrototypeBank>,
    clear_prototypes_for: Option<Option<HandGesture>>,
    calibrate_request: Option<(HandGesture, u8)>,
    cancel_practice: bool,
}

struct SharedState {
    /// Producer-owned slot guarded by `try_lock` so concurrent callers never stall.
    producer_slot: Mutex<MailboxSlot>,
    /// Shared handoff slot between producer and background `phonecam-vision` thread.
    mailbox: Mutex<SharedMailbox>,
    wake: Condvar,
    /// Latest inference outputs read by the 60 FPS decode/publish loop.
    snapshot: Mutex<VisionSnapshot>,
    /// Latest persisted/active personal gesture prototype bank (outside 60 FPS hot path).
    active_bank: Mutex<GesturePrototypeBank>,
    backend: AtomicU8,
    has_face_model: AtomicBool,
    has_segmentation_model: AtomicBool,
    ready: AtomicBool,
}

/// Non-blocking asynchronous local vision worker.
///
/// Decouples face detection, person segmentation matting, and hand gesture recognition onto a
/// dedicated `phonecam-vision` background thread fed by a pre-allocated triple-buffered
/// `320×180` upright mailbox.
///
/// - [`Self::submit_frame_bgra`] takes `~0.15 ms` on the decode thread and drops intermediate
///   frames automatically if the worker is busy — **never stalling 60 FPS video/VCam output**.
/// - [`Self::latest_results`] returns the newest [`VisionSnapshot`] with a zero-copy `Arc` matte
///   handle.
/// - [`Drop`] signals shutdown and joins the worker thread cleanly.
pub struct AsyncVisionPipeline {
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
}

impl AsyncVisionPipeline {
    /// Spawns a new `AsyncVisionPipeline` with default [`VisionConfig`].
    pub fn spawn_default() -> Self {
        Self::spawn(VisionConfig::default())
    }

    /// Spawns the dedicated `phonecam-vision` background thread and pre-allocates the
    /// triple-buffered `320×180` upright mailbox.
    pub fn spawn(config: VisionConfig) -> Self {
        Self::spawn_with_profile_writer(config, None)
    }

    /// Persistence runs only after committing or clearing a bank on the worker,
    /// outside the mailbox, snapshot and bank locks.
    pub fn spawn_with_profile_writer(config: VisionConfig, writer: Option<ProfileWriter>) -> Self {
        let initial_compute_mode = config.compute_mode;
        let shared = Arc::new(SharedState {
            producer_slot: Mutex::new(MailboxSlot::new()),
            mailbox: Mutex::new(SharedMailbox {
                pending: MailboxSlot::new(),
                shutdown: false,
                reset_requested: false,
                generation: 1,
                transform_generation: 1,
                last_submitted_rotation: 0,
                last_source_size: (0, 0),
                gesture_mode_override: None,
                compute_mode_override: None,
                max_fps_override: None,
                group_framing_override: None,
                prototype_bank_override: None,
                clear_prototypes_for: None,
                calibrate_request: None,
                cancel_practice: false,
            }),
            wake: Condvar::new(),
            snapshot: Mutex::new(VisionSnapshot {
                active_compute_mode: initial_compute_mode,
                ..VisionSnapshot::default()
            }),
            active_bank: Mutex::new(GesturePrototypeBank::default()),
            backend: AtomicU8::new(MlBackendStatus::FastCpuFallback.to_u8()),
            has_face_model: AtomicBool::new(false),
            has_segmentation_model: AtomicBool::new(false),
            ready: AtomicBool::new(false),
        });

        let thread_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("phonecam-vision".to_string())
            .spawn(move || {
                vision_worker_loop(thread_shared, config, writer);
            })
            .ok();

        Self { shared, worker }
    }

    /// Submits a raw premultiplied BGRA frame to the async vision worker without blocking.
    ///
    /// Uses `try_lock()` and box-downscales upright into a pre-allocated `320×180` mailbox slot.
    /// Returns `true` if queued for processing, or `false` if dropped due to contention, invalid
    /// input, or no requested vision tasks.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_frame_bgra(
        &self,
        bgra: &[u8],
        width: u32,
        height: u32,
        rotation_deg: u32,
        want_face: bool,
        want_matte: bool,
        want_gesture: bool,
    ) -> bool {
        if !want_face && !want_matte && !want_gesture {
            return false;
        }
        let Ok(mut prod) = self.shared.producer_slot.try_lock() else {
            return false;
        };

        prod.submitted = Instant::now();
        prod.source_size = (width, height);
        let Some((dw, dh)) = downscale_upright_bgra(
            bgra,
            width as usize,
            height as usize,
            rotation_deg,
            &mut prod.bgra,
        ) else {
            return false;
        };

        prod.width = dw;
        prod.height = dh;
        prod.rotation_deg = normalize_rotation(rotation_deg);
        prod.want_face = want_face;
        prod.want_matte = want_matte;
        prod.want_gesture = want_gesture;
        prod.has_frame = true;

        // Swap filled producer slot into the shared pending slot without blocking.
        if let Ok(mut mb) = self.shared.mailbox.try_lock() {
            if mb.shutdown {
                return false;
            }
            if prod.rotation_deg != mb.last_submitted_rotation
                || prod.source_size != mb.last_source_size
            {
                mb.last_source_size = prod.source_size;
                mb.last_submitted_rotation = prod.rotation_deg;
                mb.transform_generation = mb.transform_generation.wrapping_add(1);
            }
            std::mem::swap(&mut *prod, &mut mb.pending);
            self.shared.wake.notify_one();
            true
        } else {
            false
        }
    }

    pub fn is_current(&self, snap: &VisionSnapshot) -> bool {
        self.shared.mailbox.try_lock().is_ok_and(|mb| {
            mb.generation == snap.generation && mb.transform_generation == snap.transform_generation
        })
    }

    /// Returns the latest snapshot of async vision results (`face`, `matte`, `gesture`, and
    /// active backend status).
    pub fn latest_results(&self) -> VisionSnapshot {
        match self.shared.snapshot.lock() {
            Ok(snap) => snap.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Returns the active [`MlBackendStatus`] without locking.
    pub fn backend_status(&self) -> MlBackendStatus {
        MlBackendStatus::from_u8(self.shared.backend.load(Ordering::Acquire))
    }

    /// Returns the static human-readable backend label (`"Local AI (ONNX DirectML)"`,
    /// `"Local AI (ONNX CPU)"`, or `"Fast CPU Fallback"`).
    pub fn status_label(&self) -> &'static str {
        self.backend_status().status_label()
    }

    /// True once the background worker has finished initializing [`LocalVisionEngine`].
    pub fn is_ready(&self) -> bool {
        self.shared.ready.load(Ordering::Acquire)
    }

    /// True when the local YuNet ONNX model is loaded.
    pub fn has_face_model(&self) -> bool {
        self.shared.has_face_model.load(Ordering::Acquire)
    }

    /// True when the local MediaPipe Selfie Segmentation ONNX model is loaded.
    pub fn has_segmentation_model(&self) -> bool {
        self.shared.has_segmentation_model.load(Ordering::Acquire)
    }

    /// Updates the gesture classifier mode (`CoreThree` vs `AllSix`) on the background worker.
    pub fn set_gesture_mode(&self, mode: GestureMode) {
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.gesture_mode_override = Some(mode);
            mb.generation = mb.generation.wrapping_add(1);
            self.shared.wake.notify_one();
        }
    }

    /// Updates the AI compute mode (`PureRustOnly`, `CpuOnly`, `AutoDirectMl`) live.
    pub fn set_compute_mode(&self, mode: VisionComputeMode) {
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.compute_mode_override = Some(mode);
            mb.generation = mb.generation.wrapping_add(1);
            self.shared.wake.notify_one();
        }
    }

    /// Updates max background vision inference FPS (`1..=60`) live for CPU/GPU scaling.
    pub fn set_max_fps(&self, max_fps: u32) {
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.max_fps_override = Some(max_fps.clamp(1, 60));
            self.shared.wake.notify_one();
        }
    }

    /// Updates group-framing mode live on the background worker.
    pub fn set_group_framing(&self, enabled: bool) {
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.group_framing_override = Some(enabled);
            self.shared.wake.notify_one();
        }
    }

    /// Replaces the active personal gesture prototype bank asynchronously on the vision worker.
    pub fn set_prototype_bank(&self, bank: GesturePrototypeBank) {
        let counts = bank.core_three_counts();
        let total = bank.total_count().min(u16::MAX as usize) as u16;
        if let Ok(mut ab) = self.shared.active_bank.lock() {
            *ab = bank.clone();
        }
        if let Ok(mut snap) = self.shared.snapshot.lock() {
            snap.prototype_counts = counts;
            snap.prototype_total = total;
        }
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.prototype_bank_override = Some(bank);
            self.shared.wake.notify_one();
        }
    }

    /// Returns a clone of the current personal gesture prototype bank.
    pub fn prototype_bank(&self) -> GesturePrototypeBank {
        match self.shared.active_bank.lock() {
            Ok(b) => b.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Captures up to `samples` personal gesture samples over subsequent live frames.
    pub fn start_gesture_calibration(&self, gesture: HandGesture, samples: u8) {
        if gesture == HandGesture::None {
            return;
        }
        let target_samples = samples.clamp(1, 8);
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            if let Ok(mut snap) = self.shared.snapshot.lock() {
                snap.gesture = None;
                snap.bracket_zoom = None;
                snap.calibration_samples = 0;
                snap.calibrating_gesture = Some(gesture);
            }
            mb.calibrate_request = Some((gesture, target_samples));
            self.shared.wake.notify_one();
        }
    }

    pub fn cancel_practice(&self) {
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.cancel_practice = true;
            mb.calibrate_request = None;
            mb.generation = mb.generation.wrapping_add(1);
            if let Ok(mut snap) = self.shared.snapshot.lock() {
                snap.calibrating_gesture = None;
                snap.calibration_samples = 0;
                snap.gesture = None;
                snap.bracket_zoom = None;
            }
            self.shared.wake.notify_one();
        }
    }

    /// Clears personal gesture prototypes (`None` = clear all poses, `Some(g)` = clear pose `g`).
    pub fn clear_gesture_calibration(&self, gesture: Option<HandGesture>) {
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.clear_prototypes_for = Some(gesture);
            mb.calibrate_request = None;
            self.shared.wake.notify_one();
        }
    }

    /// Requests a full tracking/debouncer/snapshot reset (e.g. on camera switch or disconnect).
    pub fn reset(&self) {
        let next_gen = if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.reset_requested = true;
            mb.pending.has_frame = false;
            mb.calibrate_request = None;
            mb.generation = mb.generation.wrapping_add(1);
            self.shared.wake.notify_one();
            mb.generation
        } else {
            0
        };
        if let Ok(mut snap) = self.shared.snapshot.lock() {
            snap.face = None;
            snap.focus_face = None;
            snap.pointer = None;
            snap.landmarks = None;
            snap.face_occluded = false;
            snap.matte = None;
            snap.gesture = None;
            snap.bracket_zoom = None;
            snap.active_candidate = None;
            snap.hold_progress = 0.0;
            snap.calibration_samples = 0;
            snap.calibrating_gesture = None;
            snap.generation = next_gen;
        }
    }
}

impl Drop for AsyncVisionPipeline {
    fn drop(&mut self) {
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.shutdown = true;
            self.shared.wake.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

pub type ProfileWriter = fn(&GesturePrototypeBank) -> std::io::Result<()>;

fn vision_worker_loop(
    shared: Arc<SharedState>,
    config: VisionConfig,
    writer: Option<ProfileWriter>,
) {
    let persist = |bank: &GesturePrototypeBank, generation: u64| {
        if let Some(write) = writer {
            let ok = write(bank).is_ok();
            if let Ok(mut snap) = shared.snapshot.lock() {
                snap.profile_write = Some((generation, ok));
            }
        }
    };
    let mut engine = LocalVisionEngine::new(&config);
    let backend = engine.backend_status();
    let has_face = engine.has_face_model();
    let has_seg = engine.has_segmentation_model();

    shared.backend.store(backend.to_u8(), Ordering::Release);
    shared.has_face_model.store(has_face, Ordering::Release);
    shared
        .has_segmentation_model
        .store(has_seg, Ordering::Release);
    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.backend = backend;
        snap.status_label = backend.status_label();
        snap.has_face_model = has_face;
        snap.has_segmentation_model = has_seg;
        snap.portrait_bokeh_status = engine.portrait_bokeh_status_label();
    }
    shared.ready.store(true, Ordering::Release);

    let started_at = Instant::now();
    let mut active_compute_mode = config.compute_mode;
    let mut min_interval = if config.max_fps > 0 {
        Duration::from_micros(1_000_000 / config.max_fps.clamp(1, 60) as u64)
    } else {
        Duration::ZERO
    };

    // Consumer-owned mailbox slot (completes the 3-slot triple buffer: producer / pending / consumer).
    let mut consumer = MailboxSlot::new();
    // Pre-allocated 3-slot matte buffer pool so Arc reuse achieves zero steady-state allocations.
    let mut matte_pool: [Arc<Vec<u8>>; 3] = [
        Arc::new(vec![0u8; MATTE_BYTES]),
        Arc::new(vec![0u8; MATTE_BYTES]),
        Arc::new(vec![0u8; MATTE_BYTES]),
    ];
    let mut matte_cursor = 0usize;
    let mut last_process = Instant::now();
    let mut frame_seq = 0u64;
    let mut prototype_generation = 0u64;
    let mut staged = GesturePrototypeBank::default();
    let mut last_sample = None;
    let mut sample_goal = 0u8;
    let mut cancel_hold = CancelHold::default();
    let mut brackets = crate::brackets::Brackets::default();
    let mut last_bracket_generation = None;
    let mut last_transform = None;
    let mut calibration_state: Option<(HandGesture, u8, u8)> = None;

    loop {
        // Wait for a pending frame, reset, or config update.
        {
            let Ok(mut mb) = shared.mailbox.lock() else {
                break;
            };
            while !mb.shutdown
                && !mb.pending.has_frame
                && !mb.reset_requested
                && mb.gesture_mode_override.is_none()
                && mb.compute_mode_override.is_none()
                && mb.max_fps_override.is_none()
                && mb.group_framing_override.is_none()
                && mb.prototype_bank_override.is_none()
                && mb.clear_prototypes_for.is_none()
                && !mb.cancel_practice
                && mb.calibrate_request.is_none()
            {
                match shared.wake.wait(mb) {
                    Ok(guard) => mb = guard,
                    Err(_) => return,
                }
            }
            if mb.shutdown {
                break;
            }
        }

        // Rate-limit BEFORE popping `mb.pending` so we always grab the freshest frame after sleeping.
        let elapsed = last_process.elapsed();
        if elapsed < min_interval {
            std::thread::sleep(min_interval - elapsed);
        }

        let mut cleared = false;
        let (have_frame, active_generation, active_transform_gen) = {
            let Ok(mut mb) = shared.mailbox.lock() else {
                break;
            };
            if mb.shutdown {
                break;
            }
            if let Some(mode) = mb.gesture_mode_override.take() {
                engine.set_gesture_mode(mode);
            }
            if let Some(mode) = mb.compute_mode_override.take() {
                active_compute_mode = mode;
                engine.set_compute_mode(mode);
            }
            if let Some(fps) = mb.max_fps_override.take() {
                min_interval = Duration::from_micros(1_000_000 / fps.clamp(1, 60) as u64);
            }
            if let Some(group) = mb.group_framing_override.take() {
                engine.set_group_framing(group);
            }
            let mut bank_dirty = false;
            if let Some(bank) = mb.prototype_bank_override.take() {
                engine.set_prototype_bank(bank);
                bank_dirty = true;
            }
            if let Some(clear_target) = mb.clear_prototypes_for.take() {
                cleared = true;
                match clear_target {
                    Some(g) => engine.clear_gesture_prototypes(g),
                    None => engine.clear_prototypes(),
                }
                calibration_state = None;
                bank_dirty = true;
            }
            if mb.cancel_practice {
                mb.cancel_practice = false;
                calibration_state = None;
                engine.gesture.require_release();
            }
            if let Some((g, count)) = mb.calibrate_request.take() {
                staged = engine.prototype_bank().clone();
                staged.entries.reserve(count as usize);
                staged.kp_entries.reserve(count as usize);
                last_sample = None;
                sample_goal = count;
                cancel_hold = CancelHold::default();
                calibration_state = Some((g, count, 100));
            }
            if bank_dirty {
                prototype_generation = prototype_generation.wrapping_add(1);
                let cloned = engine.prototype_bank().clone();
                let counts = cloned.active_counts(engine.has_hand_models());
                let total = cloned.total_count().min(u16::MAX as usize) as u16;
                if let Ok(mut ab) = shared.active_bank.lock() {
                    *ab = cloned;
                }
                if let Ok(mut snap) = shared.snapshot.lock() {
                    snap.prototype_counts = counts;
                    snap.prototype_total = total;
                    snap.prototype_generation = prototype_generation;
                    snap.calibrating_gesture = calibration_state.map(|(g, _, _)| g);
                }
            }
            if mb.reset_requested {
                mb.reset_requested = false;
                engine.reset();
                brackets = Default::default();
                calibration_state = None;
                last_process = Instant::now();
            }
            if mb.pending.has_frame {
                std::mem::swap(&mut consumer, &mut mb.pending);
                mb.pending.has_frame = false;
                (true, mb.generation, mb.transform_generation)
            } else {
                (false, mb.generation, mb.transform_generation)
            }
        };

        if cleared {
            persist(engine.prototype_bank(), prototype_generation);
        }
        if !have_frame {
            continue;
        }

        if last_transform
            .replace(active_transform_gen)
            .is_some_and(|last| last != active_transform_gen)
        {
            engine.reset();
            brackets = Default::default();
            calibration_state = None;
        }
        let proc_now = Instant::now();
        let dt_ms = proc_now
            .saturating_duration_since(last_process)
            .as_millis()
            .clamp(1, 1000) as u32;
        last_process = proc_now;

        let active_bytes = consumer.width * consumer.height * 4;
        if active_bytes == 0 || active_bytes > consumer.bgra.len() {
            continue;
        }
        let frame_slice = &consumer.bgra[..active_bytes];

        let (face, landmarks) = if consumer.want_face || consumer.want_gesture {
            engine.detect_face_with_landmarks_upright(frame_slice, consumer.width, consumer.height)
        } else {
            (None, None)
        };

        // Lazy per-model: asking for a matte is the segmenter's first-need
        // trigger (`segment_person_upright` builds the session on demand).
        let matte = if consumer.want_matte {
            // Find an exclusively owned slot in the 3-slot matte ring for zero-allocation reuse.
            let mut target_idx = None;
            for offset in 0..matte_pool.len() {
                let idx = (matte_cursor + offset) % matte_pool.len();
                if Arc::strong_count(&matte_pool[idx]) == 1 {
                    target_idx = Some(idx);
                    break;
                }
            }
            let idx = target_idx.unwrap_or_else(|| {
                let idx = matte_cursor % matte_pool.len();
                matte_pool[idx] = Arc::new(vec![0u8; MATTE_BYTES]);
                idx
            });
            matte_cursor = (idx + 1) % matte_pool.len();

            if let Some(buf) = Arc::get_mut(&mut matte_pool[idx]) {
                if engine.segment_person_upright(frame_slice, consumer.width, consumer.height, buf)
                {
                    Some(SegmentationMatte {
                        width: MATTE_WIDTH as u32,
                        height: MATTE_HEIGHT as u32,
                        data: Arc::clone(&matte_pool[idx]),
                    })
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let training = calibration_state.is_some();
        let (gesture, active_candidate, hold_progress) = if consumer.want_gesture || training {
            let res = engine.detect_gesture_upright_with_landmarks(
                frame_slice,
                consumer.width,
                consumer.height,
                face,
                landmarks.as_ref(),
                dt_ms,
            );
            (
                Some(res),
                engine.active_gesture_candidate(),
                res.hold_progress,
            )
        } else {
            (None, None, 0.0)
        };

        if last_bracket_generation.replace(active_generation) != Some(active_generation) {
            brackets = Default::default();
        }
        let motion = if consumer.want_gesture
            && !training
            && engine.has_hand_models()
            && engine.gesture.mode() != GestureMode::CoreThree
        {
            let subject = engine.primary.filter(|_| {
                engine.frames_without_face == 0
                    && engine
                        .yunet
                        .as_ref()
                        .is_some_and(|model| model.rects_scratch.len() == 1)
                    && consumer.submitted.elapsed() < Duration::from_millis(250)
            });
            brackets.observe(consumer.submitted, &engine.hand_kp_scratch, subject)
        } else {
            brackets = Default::default();
            Default::default()
        };
        let (gesture, active_candidate, hold_progress) = if motion.suppress {
            engine.gesture.interrupt_hold();
            (None, None, motion.progress)
        } else {
            (gesture, active_candidate, hold_progress)
        };

        let fist = training
            && engine.has_hand_models()
            && consumer.submitted.elapsed() < Duration::from_millis(250)
            && closed_fist(&engine.hand_kp_scratch);
        if cancel_hold.observe(consumer.submitted, fist) {
            calibration_state = None;
        }
        let mut commit_training = false;
        if let Some((cal_g, mut remaining, mut attempts_left)) = calibration_state {
            let eligible = last_sample.is_none_or(|t| {
                consumer.submitted.saturating_duration_since(t) >= Duration::from_millis(160)
            }) && consumer.submitted.elapsed() < Duration::from_millis(250);
            if eligible && !fist {
                // Only the staging bank is modified until the final, current sample.
                engine.gesture.swap_bank(&mut staged);
                let captured = if engine.has_hand_models() {
                    engine.gesture.capture_hand(cal_g, &engine.hand_kp_scratch)
                } else {
                    engine.capture_prototype_from_upright(
                        cal_g,
                        frame_slice,
                        consumer.width,
                        consumer.height,
                        face,
                    )
                };
                engine.gesture.swap_bank(&mut staged);
                if captured {
                    last_sample = Some(consumer.submitted);
                    remaining = remaining.saturating_sub(1);
                }
            }
            attempts_left = attempts_left.saturating_sub(1);
            commit_training = remaining == 0;
            calibration_state =
                (remaining > 0 && attempts_left > 0).then_some((cal_g, remaining, attempts_left));
        }

        let (gesture, active_candidate, hold_progress) = if training {
            engine.gesture.require_release();
            (None, None, 0.0)
        } else {
            (gesture, active_candidate, hold_progress)
        };

        frame_seq = frame_seq.wrapping_add(1);

        // Lazy loads above may have changed backend/model availability this
        // frame; republish so snapshot + lock-free flags stay truthful.
        let engine_backend = engine.backend_status();
        let engine_has_face = engine.has_face_model();
        let engine_has_seg = engine.has_segmentation_model();
        shared
            .backend
            .store(engine_backend.to_u8(), Ordering::Release);
        shared
            .has_face_model
            .store(engine_has_face, Ordering::Release);
        shared
            .has_segmentation_model
            .store(engine_has_seg, Ordering::Release);

        // Discard stale results if reset or generation changed while inference was in flight.
        // Serialize the last training sample with cancel/reset. The producer uses try_lock.
        let Ok(mailbox) = shared.mailbox.lock() else {
            break;
        };
        if mailbox.reset_requested
            || mailbox.calibrate_request.is_some()
            || mailbox.clear_prototypes_for.is_some()
            || mailbox.transform_generation != active_transform_gen
            || mailbox.generation != active_generation
        {
            continue;
        }
        let training_guard = training.then_some(mailbox);
        if commit_training {
            engine.gesture.swap_bank(&mut staged);
            prototype_generation = prototype_generation.wrapping_add(1);
            if let Ok(mut active) = shared.active_bank.lock() {
                active.clone_from(engine.prototype_bank());
            }
        }
        let completed_at = Instant::now();
        let observed_at_us = completed_at
            .saturating_duration_since(started_at)
            .as_micros() as u64;
        let last_inference_us = completed_at.saturating_duration_since(proc_now).as_micros() as u64;

        if let Ok(mut snap) = shared.snapshot.lock() {
            snap.backend = engine_backend;
            snap.status_label = engine_backend.status_label();
            snap.has_face_model = engine_has_face;
            snap.has_segmentation_model = engine_has_seg;
            snap.portrait_bokeh_status = engine.portrait_bokeh_status_label();
            snap.pointer = if consumer.want_gesture && !training && engine.has_hand_models() {
                pointing_tip(&engine.hand_kp_scratch)
            } else {
                None
            };
            snap.focus_face = if !consumer.want_face {
                None
            } else if engine.yunet.is_some() {
                engine.primary.filter(|_| engine.frames_without_face == 0)
            } else if engine.config.group_framing
                || engine.fallback_face.frames_since_detection != 0
            {
                None
            } else {
                face
            };
            snap.face = if consumer.want_face { face } else { None };
            snap.face_occluded = consumer.want_face
                && consumer.want_gesture
                && engine.has_hand_models()
                && landmarks.is_some_and(|lm| hand_over_face(&engine.hand_kp_scratch, lm));
            snap.landmarks = if consumer.want_face { landmarks } else { None };
            snap.submitted = Some(consumer.submitted);
            snap.source_size = consumer.source_size;
            snap.matte = matte;
            snap.gesture = gesture;
            snap.bracket_zoom = motion.delta;
            snap.active_candidate = active_candidate;
            snap.hold_progress = hold_progress;
            snap.frame_seq = frame_seq;
            snap.source_rotation_deg = consumer.rotation_deg;
            snap.generation = active_generation;
            snap.transform_generation = active_transform_gen;
            snap.observed_at_us = observed_at_us;
            snap.last_inference_us = last_inference_us;
            snap.active_compute_mode = active_compute_mode;
            let bank = engine.prototype_bank();
            snap.keypoint_gestures = engine.has_hand_models();
            snap.calibration_samples = calibration_state
                .map_or(0, |(_, remaining, _)| sample_goal.saturating_sub(remaining));
            snap.prototype_counts = bank.active_counts(snap.keypoint_gestures);
            snap.prototype_total = bank.total_count().min(u16::MAX as usize) as u16;
            snap.prototype_generation = prototype_generation;
            snap.calibrating_gesture = calibration_state.map(|(g, _, _)| g);
        }
        drop(training_guard);
        if commit_training {
            persist(engine.prototype_bank(), prototype_generation);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stale_and_misaligned_controls_are_ignored() {
        let mut snapshot = VisionSnapshot {
            frame_seq: 1,
            source_size: (640, 480),
            submitted: Some(Instant::now()),
            ..Default::default()
        };
        assert!(snapshot.usable_for_controls((640, 480), 0));
        assert!(!snapshot.usable_for_controls((480, 640), 0));
        assert!(!snapshot.usable_for_controls((640, 480), 90));
        snapshot.submitted = Some(Instant::now() - Duration::from_millis(251));
        assert!(!snapshot.usable_for_controls((640, 480), 0));
    }

    #[test]
    fn presenter_survives_larger_bystander() {
        let a = FaceRect::new(0.1, 0.3, 0.13, 0.2, 0.75);
        let b = FaceRect::new(0.53, 0.2, 0.4, 0.6, 0.99);
        assert_eq!(select_primary_face(&[b, a], Some(a)), Some(a));
        assert_eq!(select_primary_face(&[b], Some(a)), Some(b));
        assert_eq!(select_primary_face(&[b, a], None), Some(b));
        assert_ne!(keep_group_union_if_enabled(&[b, a], Some(a), true), Some(a));
    }

    #[test]
    fn palm_order_and_crossing() {
        let hand = |x| HandKeypoints {
            lm_img_norm: [[x, 0.4]; 21],
            lm_crop: [[0.; 3]; 21],
            lm_world: [[0.; 3]; 21],
            confidence: 1.,
            img_aspect: 1.,
            handedness: 0.5,
        };
        let lm = [
            (0.45, 0.4),
            (0.55, 0.4),
            (0.5, 0.45),
            (0.46, 0.5),
            (0.54, 0.5),
        ];
        let mut covering = hand(0.2);
        covering.lm_img_norm[8] = [0.45, 0.4];
        assert!(!hand_over_face(&[covering], lm));
        covering.lm_img_norm[7] = [0.46, 0.41];
        assert!(hand_over_face(&[covering], lm));
        covering.confidence = 0.4;
        assert!(!hand_over_face(&[covering], lm));
        let prev = [hand(0.2), hand(0.8)];
        let mut cur = [hand(0.79), hand(0.19)];
        assert!(align_palms(&mut cur, &prev));
        assert_eq!(cur[0], hand(0.19));
        assert!(!align_palms(
            &mut [hand(0.49), hand(0.5)],
            &[hand(0.45), hand(0.55)]
        ));
        assert!(!align_palms(&mut [hand(0.9)], &[hand(0.2)]));
    }

    use super::*;

    fn make_synthetic_face_bgra(w: usize, h: usize) -> Vec<u8> {
        let mut bgra = vec![0u8; w * h * 4];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[180, 120, 80, 255]);
        }
        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        let rx = w as f32 * 0.14;
        let ry = h as f32 * 0.22;
        for y in 0..h {
            let dy = (y as f32 - cy) / ry;
            for x in 0..w {
                let dx = (x as f32 - cx) / rx;
                if dx * dx + dy * dy <= 1.0 {
                    let idx = (y * w + x) * 4;
                    bgra[idx] = 120;
                    bgra[idx + 1] = 150;
                    bgra[idx + 2] = 210;
                    bgra[idx + 3] = 255;
                    let rel_y = (y as f32 - (cy - ry)) / (2.0 * ry);
                    let rel_x = (x as f32 - (cx - rx)) / (2.0 * rx);
                    if (0.38..=0.55).contains(&rel_y)
                        && ((0.20..=0.40).contains(&rel_x) || (0.60..=0.80).contains(&rel_x))
                    {
                        bgra[idx] = 75;
                        bgra[idx + 1] = 95;
                        bgra[idx + 2] = 145;
                    }
                }
            }
        }
        bgra
    }

    #[test]
    fn backend_status_labels_match_contract() {
        assert_eq!(
            MlBackendStatus::OnnxDirectMl.status_label(),
            "Local AI (ONNX DirectML)"
        );
        assert_eq!(
            MlBackendStatus::OnnxCpu.status_label(),
            "Local AI (ONNX CPU)"
        );
        assert_eq!(
            MlBackendStatus::FastCpuFallback.status_label(),
            "Fast CPU Fallback"
        );
    }

    #[test]
    fn occlusion_holds_only_composition_until_reacquisition() {
        let mut engine = LocalVisionEngine::new(&VisionConfig {
            disable_onnx: true,
            ..Default::default()
        });
        let start = Instant::now();
        let a = FaceRect::new(0.2, 0.4, 0.15, 0.2, 0.9);
        let b = FaceRect::new(0.8, 0.4, 0.15, 0.2, 0.9);
        let lm = [(0.2, 0.4); 5];
        for step in [16, 33, 66] {
            engine.reset();
            engine.track_detection(Some((a, a, Some(lm))), start);
            for ms in (step..300).step_by(step as usize) {
                let (held, ar) = engine
                    .track_detection(Some((b, b, Some(lm))), start + Duration::from_millis(ms));
                assert_eq!(held.unwrap().center_x, a.center_x);
                assert!(ar.is_none() && engine.frames_without_face > 0);
            }
            let (fresh, _) =
                engine.track_detection(Some((b, b, None)), start + Duration::from_millis(300));
            assert_eq!(fresh.unwrap().center_x, b.center_x);
            assert!(engine
                .track_detection(None, start + Duration::from_millis(600))
                .0
                .is_none());
        }
    }

    #[test]
    fn local_vision_engine_falls_back_gracefully_when_missing_dll_or_models() {
        let cfg = VisionConfig {
            ort_dylib_path: Some(PathBuf::from("__nonexistent_ort_dir__/onnxruntime.dll")),
            model_dir: Some(PathBuf::from("__nonexistent_model_dir__")),
            disable_onnx: true,
            ..VisionConfig::default()
        };
        let mut engine = LocalVisionEngine::new(&cfg);
        assert_eq!(engine.backend_status(), MlBackendStatus::FastCpuFallback);
        assert_eq!(engine.status_label(), "Fast CPU Fallback");
        assert!(!engine.has_face_model());
        assert!(!engine.has_segmentation_model());

        let bgra = make_synthetic_face_bgra(320, 180);
        let face = engine
            .detect_face_upright(&bgra, 320, 180)
            .expect("fallback FaceDetector should detect synthetic face");
        assert!((face.center_x - 0.5).abs() < 0.12);
        assert!((face.center_y - 0.5).abs() < 0.12);

        let mut matte = vec![0u8; MATTE_BYTES];
        assert!(!engine.segment_person_upright(&bgra, 320, 180, &mut matte));
    }

    #[test]
    fn local_vision_engine_loads_models_lazily_per_model_on_first_need() {
        let cfg = VisionConfig {
            disable_onnx: true,
            ..VisionConfig::default()
        };
        let mut engine = LocalVisionEngine::new(&cfg);
        // Construction alone must not probe ORT or build any session.
        assert!(!engine.ort_env_attempted);
        assert!(!engine.yunet_attempted);
        assert!(!engine.segmenter_attempted);
        assert!(!engine.has_face_model());
        assert!(!engine.has_segmentation_model());
        assert_eq!(
            engine.portrait_bokeh_status_label(),
            FALLBACK_OVAL_BOKEH_LABEL
        );

        // First face need attempts only YuNet; the segmenter stays untouched.
        let bgra = make_synthetic_face_bgra(320, 180);
        let _ = engine.detect_face_upright(&bgra, 320, 180);
        assert!(engine.yunet_attempted);
        assert!(!engine.segmenter_attempted);

        // First matte need attempts only the segmenter.
        let mut matte = vec![0u8; MATTE_BYTES];
        assert!(!engine.segment_person_upright(&bgra, 320, 180, &mut matte));
        assert!(engine.segmenter_attempted);
    }

    #[test]
    fn promote_backend_prefers_directml_then_any_onnx_over_fallback() {
        use MlBackendStatus::{FastCpuFallback, OnnxCpu, OnnxDirectMl};
        assert_eq!(promote_backend(FastCpuFallback, OnnxCpu), OnnxCpu);
        assert_eq!(promote_backend(OnnxCpu, OnnxDirectMl), OnnxDirectMl);
        assert_eq!(promote_backend(OnnxDirectMl, OnnxCpu), OnnxDirectMl);
        assert_eq!(promote_backend(OnnxCpu, FastCpuFallback), OnnxCpu);
    }

    #[test]
    fn segmenter_letterbox_preserves_portrait_aspect() {
        // Portrait 180x320 into the landscape 256x144 model input: height binds.
        let rect = fit_letterbox(180, 320, 256, 144);
        assert_eq!(rect.h, 144);
        assert_eq!(rect.w, 81);
        assert_eq!(rect.off_x, 87);
        assert_eq!(rect.off_y, 0);
        // Matching landscape aspect fills the whole input (no padding/remap).
        let full = fit_letterbox(320, 180, 256, 144);
        assert_eq!(
            full,
            LetterboxRect {
                off_x: 0,
                off_y: 0,
                w: 256,
                h: 144
            }
        );
    }

    #[test]
    fn fill_nhwc_letterboxes_portrait_with_zero_padding() {
        // Solid BGRA (B=10, G=20, R=30) portrait 2x4 into an 8x8 input:
        // content is 4x8 centered at off_x=2; padding stays zero.
        let mut bgra = vec![0u8; 2 * 4 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[10, 20, 30, 255]);
        }
        let mut out = vec![0.5f32; 8 * 8 * 3];
        fill_nhwc_rgb_01(&bgra, 2, 4, 8, 8, &mut out);
        let px = |x: usize, y: usize| {
            let i = (y * 8 + x) * 3;
            [out[i], out[i + 1], out[i + 2]]
        };
        assert_eq!(px(0, 4), [0.0, 0.0, 0.0]);
        assert_eq!(px(7, 4), [0.0, 0.0, 0.0]);
        let inv = 1.0f32 / 255.0;
        assert_eq!(px(4, 4), [30.0 * inv, 20.0 * inv, 10.0 * inv]);
    }

    #[test]
    fn remap_letterboxed_matte_spans_full_frame_width() {
        // Model-space matte lit only inside the portrait content columns.
        let rect = fit_letterbox(180, 320, MATTE_WIDTH, MATTE_HEIGHT);
        let mut model = vec![0u8; MATTE_BYTES];
        for y in 0..MATTE_HEIGHT {
            for x in rect.off_x..rect.off_x + rect.w {
                model[y * MATTE_WIDTH + x] = 200;
            }
        }
        let mut dst = vec![0u8; MATTE_BYTES];
        assert!(remap_letterboxed_matte(
            &model,
            &mut dst,
            rect,
            MATTE_WIDTH,
            MATTE_HEIGHT
        ));
        // After remap the lit region spans the full canonical matte width.
        let mid = (MATTE_HEIGHT / 2) * MATTE_WIDTH;
        assert_eq!(dst[mid], 200);
        assert_eq!(dst[mid + MATTE_WIDTH - 1], 200);
        assert_eq!(dst[0], 200);
    }

    #[test]
    fn yunet_fpn_stride_decoder_and_nms_produce_clean_normalized_face() {
        let (iw, ih, stride) = (320usize, 192usize, 16usize);
        let cols = iw / stride; // 20
        let rows = ih / stride; // 12
        let total = rows * cols;
        let mut cls = vec![0.0f32; total];
        let mut obj = vec![0.0f32; total];
        let mut bbox = vec![0.0f32; total * 4];

        // Place two overlapping detections around center cell (r=6, c=10) -> (160, 96)
        let idx1 = 6 * cols + 10;
        cls[idx1] = 0.92;
        obj[idx1] = 0.90;
        bbox[idx1 * 4] = 0.0;
        bbox[idx1 * 4 + 1] = 0.0;
        bbox[idx1 * 4 + 2] = (64.0f32 / stride as f32).ln();
        bbox[idx1 * 4 + 3] = (80.0f32 / stride as f32).ln();

        // Slightly lower-score neighbor overlapping strongly -> must be suppressed by NMS.
        let idx2 = 6 * cols + 11;
        cls[idx2] = 0.70;
        obj[idx2] = 0.70;
        bbox[idx2 * 4] = -0.8;
        bbox[idx2 * 4 + 1] = 0.0;
        bbox[idx2 * 4 + 2] = (64.0f32 / stride as f32).ln();
        bbox[idx2 * 4 + 3] = (80.0f32 / stride as f32).ln();

        let mut raw = Vec::new();
        decode_yunet_stride_outputs(&cls, &obj, &bbox, iw, ih, stride, 0.55, &mut raw);
        assert_eq!(raw.len(), 2);

        let kept = nms_faces(raw, YUNET_NMS_IOU_THRESHOLD);
        assert_eq!(
            kept.len(),
            1,
            "overlapping detection must be suppressed by NMS"
        );
        let f = kept[0];
        assert!((f.center_x - 0.50).abs() < 0.02);
        assert!((f.center_y - 0.50).abs() < 0.02);
        assert!((f.width - 0.20).abs() < 0.02);
        assert!((f.height - (80.0 / 192.0)).abs() < 0.02);
    }

    #[test]
    fn selfie_matte_rejects_malformed_outputs_before_writing() {
        let mut out = vec![17; MATTE_BYTES];
        for bad in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY] {
            assert!(!decode_selfie_matte_tensor(
                &[1, 1, 2, 1],
                &[0., bad],
                &mut out
            ));
        }
        assert!(!decode_selfie_matte_tensor(
            &[1, i64::MAX, 32, 2],
            &[0.; 32],
            &mut out
        ));
        assert!(!decode_selfie_matte_tensor(
            &[1, 2, 2, 1],
            &[0.; 3],
            &mut out
        ));
        assert!(out.iter().all(|&v| v == 17));
    }

    #[test]
    fn selfie_matte_decoder_handles_single_prob_and_two_channel_logits() {
        let mut out = vec![0u8; MATTE_BYTES];

        // 1. Single-channel NHWC probabilities `[1, 144, 256, 1]`.
        let mut prob_data = vec![0.0f32; MATTE_BYTES];
        for y in 0..MATTE_HEIGHT {
            for x in 0..MATTE_WIDTH {
                prob_data[y * MATTE_WIDTH + x] = if x < MATTE_WIDTH / 2 { 1.0 } else { 0.0 };
            }
        }
        assert!(decode_selfie_matte_tensor(
            &[1, MATTE_HEIGHT as i64, MATTE_WIDTH as i64, 1],
            &prob_data,
            &mut out
        ));
        assert_eq!(out[10], 255);
        assert_eq!(out[MATTE_WIDTH - 10], 0);

        // 2. Two-channel NCHW logits `[1, 2, 144, 256]` (bg vs fg).
        let mut logit_data = vec![0.0f32; MATTE_BYTES * 2];
        for i in 0..MATTE_BYTES {
            let x = i % MATTE_WIDTH;
            if x < MATTE_WIDTH / 2 {
                logit_data[i] = -5.0; // bg low
                logit_data[MATTE_BYTES + i] = 5.0; // fg high
            } else {
                logit_data[i] = 5.0; // bg high
                logit_data[MATTE_BYTES + i] = -5.0; // fg low
            }
        }
        out.fill(0);
        assert!(decode_selfie_matte_tensor(
            &[1, 2, MATTE_HEIGHT as i64, MATTE_WIDTH as i64],
            &logit_data,
            &mut out
        ));
        assert!(out[10] >= 253);
        assert!(out[MATTE_WIDTH - 10] <= 2);
    }

    #[test]
    fn async_vision_pipeline_processes_frames_and_shuts_down_cleanly() {
        let cfg = VisionConfig {
            disable_onnx: true,
            max_fps: 60,
            ..VisionConfig::default()
        };
        let pipeline = AsyncVisionPipeline::spawn(cfg);
        assert_eq!(pipeline.status_label(), "Fast CPU Fallback");

        let bgra = make_synthetic_face_bgra(640, 360);
        assert!(pipeline.submit_frame_bgra(&bgra, 640, 360, 0, true, true, true));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut snap = pipeline.latest_results();
        while snap.frame_seq == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            snap = pipeline.latest_results();
        }

        assert!(snap.frame_seq >= 1, "worker should process submitted frame");
        assert_eq!(snap.backend, MlBackendStatus::FastCpuFallback);
        assert_eq!(snap.status_label, "Fast CPU Fallback");
        assert!(
            snap.face.is_some(),
            "fallback face detector should detect synthetic face"
        );
        assert!(
            snap.matte.is_none(),
            "matte must be None when no segmentation model is loaded"
        );
        assert!(!snap.has_segmentation_model);
        assert_eq!(snap.portrait_bokeh_status, FALLBACK_OVAL_BOKEH_LABEL);
        assert!(snap.gesture.is_some());
        assert_eq!(snap.active_candidate, None);
        assert_eq!(snap.hold_progress, 0.0);

        pipeline.reset();
        let after_reset = pipeline.latest_results();
        assert!(after_reset.face.is_none());
        assert_eq!(after_reset.active_candidate, None);
        assert_eq!(after_reset.hold_progress, 0.0);
        // Dropping `pipeline` must join cleanly without hanging.
        drop(pipeline);
    }

    #[test]
    fn vision_snapshot_tracks_active_candidate_and_hold_progress() {
        let cfg = VisionConfig {
            disable_onnx: true,
            max_fps: 60,
            gesture_mode: GestureMode::CoreThree,
            ..VisionConfig::default()
        };
        let pipeline = AsyncVisionPipeline::spawn_with_profile_writer(
            cfg,
            Some(|bank| {
                assert_eq!(bank.total_count(), 5);
                assert_eq!(std::thread::current().name(), Some("phonecam-vision"));
                Err(std::io::Error::other("simulated storage failure"))
            }),
        );

        // Draw a face on the left (with eye contrast) and an OpenPalm on the right in 16:9 (640x360)
        // so downscale_upright_bgra (320x180) preserves exact 1:1 aspect ratio.
        let (w, h) = (640usize, 360usize);
        let mut bgra = vec![0u8; w * h * 4];
        for px in bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[50, 50, 50, 255]);
        }
        // Face oval centered at (160, 140), rx=56, ry=72
        for y in 0..h {
            let dy = (y as f32 - 140.0) / 72.0;
            for x in 0..w {
                let dx = (x as f32 - 160.0) / 56.0;
                if dx * dx + dy * dy <= 1.0 {
                    let idx = (y * w + x) * 4;
                    bgra[idx] = 120;
                    bgra[idx + 1] = 150;
                    bgra[idx + 2] = 210;
                    bgra[idx + 3] = 255;
                    if (118..=138).contains(&y)
                        && ((126..=150).contains(&x) || (170..=194).contains(&x))
                    {
                        bgra[idx] = 70;
                        bgra[idx + 1] = 90;
                        bgra[idx + 2] = 140;
                    }
                }
            }
        }
        let mut paint_rect = |x0: usize, x1: usize, y0: usize, y1: usize| {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let idx = (y * w + x) * 4;
                    bgra[idx] = 120;
                    bgra[idx + 1] = 150;
                    bgra[idx + 2] = 210;
                    bgra[idx + 3] = 255;
                }
            }
        };
        paint_rect(400, 540, 195, 285);
        paint_rect(408, 426, 105, 195);
        paint_rect(442, 460, 105, 195);
        paint_rect(476, 494, 105, 195);
        paint_rect(510, 528, 105, 195);

        assert!(pipeline.submit_frame_bgra(&bgra, w as u32, h as u32, 0, true, false, true));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut snap = pipeline.latest_results();
        while snap.frame_seq == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            snap = pipeline.latest_results();
        }
        assert!(snap.frame_seq >= 1);
        assert_eq!(snap.active_candidate, Some(HandGesture::OpenPalm));
        assert!(snap.hold_progress > 0.0 && snap.hold_progress <= 1.0);
        let next_sample = || {
            let seq = pipeline.latest_results().frame_seq;
            let deadline = Instant::now() + Duration::from_secs(3);
            while !pipeline.submit_frame_bgra(&bgra, w as u32, h as u32, 0, true, false, true) {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            loop {
                let next = pipeline.latest_results();
                if next.frame_seq != seq {
                    break next;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        pipeline.start_gesture_calibration(HandGesture::OpenPalm, 5);
        let partial = next_sample();
        assert_eq!(partial.calibration_samples, 1);
        assert!(partial.gesture.is_none());
        pipeline.cancel_practice();
        assert_eq!(pipeline.prototype_bank().total_count(), 0);
        assert!(pipeline.latest_results().calibrating_gesture.is_none());
        pipeline.start_gesture_calibration(HandGesture::OpenPalm, 5);
        for n in 0..5 {
            if n != 0 {
                std::thread::sleep(Duration::from_millis(170));
            }
            let sample = next_sample();
            assert!(sample.gesture.is_none());
            if n < 4 {
                assert_eq!(pipeline.prototype_bank().total_count(), 0);
            }
        }
        assert_eq!(pipeline.prototype_bank().total_count(), 5);
        let deadline = Instant::now() + Duration::from_secs(2);
        while pipeline.latest_results().profile_write.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(pipeline.latest_results().profile_write, Some((1, false)));
        pipeline.start_gesture_calibration(HandGesture::OpenPalm, 5);
        assert_eq!(next_sample().calibration_samples, 1);
        pipeline.cancel_practice();
        assert_eq!(pipeline.prototype_bank().total_count(), 5);
        drop(pipeline);
    }

    #[test]
    fn ort_discovery_verifies_sha256_and_rejects_tampered_sidecar() {
        let dir = std::env::temp_dir().join(format!(
            "phonecam-ort-sec-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dylib = dir.join(ort_dylib_filename());
        std::fs::write(&dylib, b"dummy-ort-binary-v1").unwrap();

        let good_hash = compute_file_sha256_hex(&dylib).unwrap();
        assert!(verify_ort_sha256(&dylib, &good_hash));
        assert!(!verify_ort_sha256(&dylib, &"0".repeat(64)));

        // Without sidecar, explicit discovery finds it.
        assert!(discover_ort_dylib(Some(&dylib)).is_some());

        // With mismatched sidecar manifest, candidate is rejected (fail closed).
        let sidecar = PathBuf::from(format!("{}.sha256", dylib.display()));
        std::fs::write(
            &sidecar,
            format!("{}  {}\n", "f".repeat(64), ort_dylib_filename()),
        )
        .unwrap();
        assert!(discover_ort_dylib(Some(&dylib)).is_none());

        // With matching sidecar manifest, candidate is accepted.
        std::fs::write(&sidecar, format!("{good_hash}  {}\n", ort_dylib_filename())).unwrap();
        assert!(discover_ort_dylib(Some(&dylib)).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn yunet_kps_stride_decoder_extracts_5_landmarks_and_validates_geometry() {
        let iw = 32usize;
        let ih = 32usize;
        let stride = 8usize;
        let n = (iw / stride) * (ih / stride);
        let mut cls = vec![0.0f32; n];
        let mut obj = vec![0.0f32; n];
        let mut bbox = vec![0.0f32; n * 4];
        let mut kps = vec![0.0f32; n * 10];
        let idx = 5usize; // row=1, col=1 -> cell (8, 8)
        cls[idx] = 0.9;
        obj[idx] = 0.9;
        bbox[idx * 4 + 2] = 0.7;
        bbox[idx * 4 + 3] = 0.8;
        // [right_eye, left_eye, nose_tip, right_mouth, left_mouth] offsets
        let offsets = [-0.4f32, -0.3, 0.4, -0.3, 0.0, 0.0, -0.3, 0.4, 0.3, 0.4];
        kps[idx * 10..idx * 10 + 10].copy_from_slice(&offsets);

        let mut cands = Vec::new();
        decode_yunet_stride_candidates(
            &cls,
            &obj,
            &bbox,
            Some(&kps),
            iw,
            ih,
            stride,
            0.55,
            &mut cands,
        );
        assert_eq!(cands.len(), 1);
        let pts = cands[0].landmarks.expect("valid 5 landmarks expected");
        assert!((pts[0].0 - (0.6 * 8.0 / 32.0)).abs() < 1e-4);
        assert!((pts[1].0 - (1.4 * 8.0 / 32.0)).abs() < 1e-4);
        assert!(pts[1].0 > pts[0].0);
    }

    #[test]
    fn local_vision_engine_lazy_loads_hand_models_only_on_gesture_request() {
        let cfg = VisionConfig {
            disable_onnx: true,
            ..VisionConfig::default()
        };
        let mut engine = LocalVisionEngine::new(&cfg);
        assert!(!engine.hand_models_attempted);
        assert!(!engine.has_hand_models());

        let bgra = make_synthetic_face_bgra(320, 180);
        let _ = engine.detect_face_upright(&bgra, 320, 180);
        assert!(!engine.hand_models_attempted);

        let _ = engine.detect_gesture_upright(&bgra, 320, 180, None, 33);
        assert!(engine.hand_models_attempted);
        assert!(!engine.has_hand_models());
    }

    #[test]
    fn palm_anchor_count_and_iou_match_mediapipe_grid() {
        let anchors = build_palm_anchors();
        assert_eq!(anchors.len(), PALM_ANCHOR_COUNT);
        assert!((anchors[0][0] - (0.5 / 24.0)).abs() < 1e-6);
        assert!((anchors[2015][0] - (11.5 / 12.0)).abs() < 1e-6);
        assert!((palm_iou([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 10.0, 10.0]) - 1.0).abs() < 1e-6);
        assert!(palm_iou([0.0, 0.0, 10.0, 10.0], [20.0, 20.0, 30.0, 30.0]) < 1e-6);
    }

    #[test]
    fn fill_nchw_bgr_255_letterboxes_portrait_without_squashing() {
        // Portrait 18x32 frame filled with bright white into a 32x32 model input.
        let (sw, sh) = (18usize, 32usize);
        let (dw, dh) = (32usize, 32usize);
        let mut bgra = vec![255u8; sw * sh * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 100;
            px[1] = 150;
            px[2] = 200;
            px[3] = 255;
        }
        let mut out = vec![-1.0f32; 3 * dw * dh];
        let lb = fill_nchw_bgr_255(&bgra, sw, sh, dw, dh, &mut out);
        assert_eq!(lb.w, 18);
        assert_eq!(lb.h, 32);
        assert_eq!(lb.off_x, 7);
        assert_eq!(lb.off_y, 0);
        // Left letterbox padding column must be zeroed.
        assert_eq!(out[0], 0.0);
        // Interior pixel must preserve BGR order.
        let mid = 16 * dw + 16;
        assert!((out[mid] - 100.0).abs() < 1e-2);
        assert!((out[dw * dh + mid] - 150.0).abs() < 1e-2);
        assert!((out[2 * dw * dh + mid] - 200.0).abs() < 1e-2);
    }
}
