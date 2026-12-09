//! 100% local, offline, zero-telemetry AI Vision Engine & Async Vision Worker.
//!
//! Supports optional dynamically-loaded ONNX Runtime (`onnxruntime.dll` / `libonnxruntime.so` /
//! `libonnxruntime.dylib`) with Windows DirectML GPU acceleration and CPU fallback for:
//! - **YuNet Face Detection** (`yunet.onnx` / `face_detection_yunet_2023mar.onnx`, ~230 KB)
//! - **MediaPipe Selfie Segmentation Landscape** (`selfie_segmenter.onnx` /
//!   `selfie_segmenter_landscape.onnx`, ~250 KB, `256×144` person foreground alpha matte)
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

use crate::face_detect::{FaceDetector, FaceRect};
use crate::gesture::{
    GestureDetector, GestureEvent, GestureMode, GesturePrototypeBank, HandGesture,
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
    /// Primary detected face in upright frame coordinates `[0.0, 1.0]`.
    pub face: Option<FaceRect>,
    /// Latest `256×144` person segmentation alpha matte (present only when `selfie_segmenter.onnx`
    /// is loaded and `want_matte` was requested).
    pub matte: Option<SegmentationMatte>,
    /// Latest hand gesture event and hold-ring progress (present when `want_gesture` was requested).
    pub gesture: Option<GestureResult>,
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
    /// Calibrated prototype counts for CoreThree `[OpenPalm, PeaceV, ShakaCall]`.
    pub prototype_counts: [u16; 3],
    /// Total calibrated personal gesture prototypes across all poses.
    pub prototype_total: u16,
    /// Monotonic counter bumped whenever the personal prototype bank changes.
    pub prototype_generation: u64,
    /// Currently calibrating gesture pose (`None` when idle).
    pub calibrating_gesture: Option<HandGesture>,
}

impl Default for VisionSnapshot {
    fn default() -> Self {
        Self {
            face: None,
            matte: None,
            gesture: None,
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
            observed_at_us: 0,
            last_inference_us: 0,
            active_compute_mode: VisionComputeMode::CpuOnly,
            landmarks: None,
            prototype_counts: [0, 0, 0],
            prototype_total: 0,
            prototype_generation: 0,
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
    dirs.push(PathBuf::from("dist/unpacked/models"));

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
            if path.is_file() {
                return Some(path);
            }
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
        }
    }

    fn detect_with_group_and_landmarks(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        prev_face: Option<FaceRect>,
        group_framing: bool,
    ) -> Option<(FaceRect, Option<FaceLandmarks5>)> {
        if width == 0 || height == 0 || bgra.len() < width * height * 4 {
            return None;
        }

        // OpenCV YuNet expects NCHW `[1, 3, H, W]` in **BGR** channel order with raw `[0.0, 255.0]` values.
        fill_nchw_bgr_255(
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

        let mut raw_faces: Vec<YunetCandidate> = Vec::with_capacity(16);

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
                        &mut raw_faces,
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
                                    raw_faces.push(YunetCandidate {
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

        let kept = nms_candidates(raw_faces, YUNET_NMS_IOU_THRESHOLD);
        let rects: Vec<FaceRect> = kept.iter().map(|c| c.rect).collect();
        let primary = select_primary_face(&rects, prev_face)?;
        let landmarks = kept
            .iter()
            .find(|c| {
                (c.rect.x - primary.x).abs() < 1e-5
                    && (c.rect.y - primary.y).abs() < 1e-5
                    && (c.rect.confidence - primary.confidence).abs() < 1e-5
            })
            .and_then(|c| c.landmarks);
        let framed = keep_group_union_if_enabled(&rects, prev_face, group_framing)?;
        Some((framed, landmarks))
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
        let area = (f.width * f.height).clamp(0.0, 1.0);
        let size_bonus = (area * 2.5).min(0.25);
        let temporal_bonus = if let Some(prev) = prev_face {
            let iou = face_iou(prev, f);
            let dx = f.center_x - prev.center_x;
            let dy = f.center_y - prev.center_y;
            let dist = (dx * dx + dy * dy).sqrt();
            let prox = (1.0 - (dist / 0.25).min(1.0)) * 0.15;
            iou * 0.20 + prox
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
    let plane = src_h * src_w;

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

    let required = match fmt {
        OutFormat::Single { .. } => plane,
        OutFormat::TwoChNhwc { .. } | OutFormat::TwoChNchw { .. } => plane * 2,
    };
    if data.len() < required {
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

fn fill_nchw_bgr_255(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    out: &mut [f32],
) {
    let plane = dst_w * dst_h;
    if out.len() < plane * 3 {
        return;
    }
    let (ch_b, rest) = out.split_at_mut(plane);
    let (ch_g, ch_r) = rest.split_at_mut(plane);

    for dy in 0..dst_h {
        let sy = (((dy * src_h) + (dst_h / 2)) / dst_h).min(src_h - 1);
        let src_row = sy * src_w * 4;
        let dst_row = dy * dst_w;
        for dx in 0..dst_w {
            let sx = (((dx * src_w) + (dst_w / 2)) / dst_w).min(src_w - 1);
            let si = src_row + sx * 4;
            let di = dst_row + dx;
            ch_b[di] = bgra[si] as f32;
            ch_g[di] = bgra[si + 1] as f32;
            ch_r[di] = bgra[si + 2] as f32;
        }
    }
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
    // Orientation-aware: letterbox the source into the model input instead of
    // stretching (portrait frames keep their aspect; padding reads as background).
    let rect = fit_letterbox(src_w, src_h, dst_w, dst_h);
    out[..plane * 3].fill(0.0);
    let inv = 1.0f32 / 255.0;
    let (ch_r, rest) = out.split_at_mut(plane);
    let (ch_g, ch_b) = rest.split_at_mut(plane);

    for dy in 0..rect.h {
        let sy = (((dy * src_h) + (rect.h / 2)) / rect.h).min(src_h - 1);
        let src_row = sy * src_w * 4;
        let dst_row = (rect.off_y + dy) * dst_w + rect.off_x;
        for dx in 0..rect.w {
            let sx = (((dx * src_w) + (rect.w / 2)) / rect.w).min(src_w - 1);
            let si = src_row + sx * 4;
            let di = dst_row + dx;
            ch_b[di] = bgra[si] as f32 * inv;
            ch_g[di] = bgra[si + 1] as f32 * inv;
            ch_r[di] = bgra[si + 2] as f32 * inv;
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
    // Orientation-aware: letterbox the source into the model input instead of
    // stretching (portrait frames keep their aspect; padding reads as background).
    let rect = fit_letterbox(src_w, src_h, dst_w, dst_h);
    out[..dst_w * dst_h * 3].fill(0.0);
    let inv = 1.0f32 / 255.0;

    for dy in 0..rect.h {
        let sy = (((dy * src_h) + (rect.h / 2)) / rect.h).min(src_h - 1);
        let src_row = sy * src_w * 4;
        let dst_row = ((rect.off_y + dy) * dst_w + rect.off_x) * 3;
        for dx in 0..rect.w {
            let sx = (((dx * src_w) + (rect.w / 2)) / rect.w).min(src_w - 1);
            let si = src_row + sx * 4;
            let di = dst_row + dx * 3;
            out[di] = bgra[si + 2] as f32 * inv;
            out[di + 1] = bgra[si + 1] as f32 * inv;
            out[di + 2] = bgra[si] as f32 * inv;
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
/* LocalVisionEngine (Synchronous Local AI + Graceful CPU Fallback)   */
/* ------------------------------------------------------------------ */

/// Self-contained 100% local vision engine supporting YuNet ONNX face detection, MediaPipe
/// Selfie Segmentation ONNX person matting, pure-Rust [`FaceDetector`] fallback, and scoped
/// [`GestureDetector`].
pub struct LocalVisionEngine {
    backend: MlBackendStatus,
    yunet: Option<YunetModel>,
    segmenter: Option<SelfieSegmenterModel>,
    fallback_face: FaceDetector,
    gesture: GestureDetector,
    last_face: Option<FaceRect>,
    last_landmarks: Option<FaceLandmarks5>,
    frames_without_face: usize,
    /// Pre-allocated upright scratch used by `detect_face_rotated` when YuNet is active.
    rotated_scratch: Vec<u8>,
    /// Retained so each ONNX session can be built lazily on first need (PM-3 = B).
    config: VisionConfig,
    ort_env: Option<Environment>,
    ort_env_attempted: bool,
    yunet_attempted: bool,
    segmenter_attempted: bool,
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
            fallback_face: FaceDetector::new(),
            gesture: GestureDetector::with_mode(config.gesture_mode),
            last_face: None,
            last_landmarks: None,
            frames_without_face: 100,
            rotated_scratch: vec![0u8; MAILBOX_MAX_BYTES],
            config: config.clone(),
            ort_env: None,
            ort_env_attempted: false,
            yunet_attempted: false,
            segmenter_attempted: false,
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
        self.yunet_attempted = false;
        self.segmenter_attempted = false;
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
        self.fallback_face.reset();
        self.gesture.reset();
        self.last_face = None;
        self.last_landmarks = None;
        self.frames_without_face = 100;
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
                    const ALPHA: f32 = 0.65;
                    let mut out = [(0.0f32, 0.0f32); 5];
                    for k in 0..5 {
                        out[k] = (
                            prev[k].0 + (curr[k].0 - prev[k].0) * ALPHA,
                            prev[k].1 + (curr[k].1 - prev[k].1) * ALPHA,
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
                self.last_face,
                self.config.group_framing,
            );
            if let Some((f, raw_lm)) = detected {
                self.frames_without_face = 0;
                self.last_face = Some(f);
                let lm = self.smooth_landmarks(raw_lm);
                return (Some(f), lm);
            }
            self.frames_without_face += 1;
            // Brief 4-frame (~130 ms @ 30 Hz) hold for framing, 2-frame hold for landmarks.
            if self.frames_without_face <= 4 {
                if let Some(mut prev) = self.last_face {
                    prev.confidence *= 0.85;
                    self.last_face = Some(prev);
                    let lm = if self.frames_without_face <= 2 {
                        self.last_landmarks
                    } else {
                        self.last_landmarks = None;
                        None
                    };
                    return (Some(prev), lm);
                }
            }
            self.last_face = None;
            self.last_landmarks = None;
            return (None, None);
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
                self.last_face,
                self.config.group_framing,
            );
            if let Some((f, raw_lm)) = detected {
                self.frames_without_face = 0;
                self.last_face = Some(f);
                self.smooth_landmarks(raw_lm);
                return Some(f);
            }
            self.frames_without_face += 1;
            if self.frames_without_face <= 4 {
                if let Some(mut prev) = self.last_face {
                    prev.confidence *= 0.85;
                    self.last_face = Some(prev);
                    return Some(prev);
                }
            }
            self.last_face = None;
            self.last_landmarks = None;
            return None;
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
        let chroma_prior = self.fallback_face.skin_chroma_prior();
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
    gesture_mode_override: Option<GestureMode>,
    compute_mode_override: Option<VisionComputeMode>,
    max_fps_override: Option<u32>,
    group_framing_override: Option<bool>,
    prototype_bank_override: Option<GesturePrototypeBank>,
    clear_prototypes_for: Option<Option<HandGesture>>,
    calibrate_request: Option<(HandGesture, u8)>,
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
                gesture_mode_override: None,
                compute_mode_override: None,
                max_fps_override: None,
                group_framing_override: None,
                prototype_bank_override: None,
                clear_prototypes_for: None,
                calibrate_request: None,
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
                vision_worker_loop(thread_shared, config);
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
            if prod.rotation_deg != mb.last_submitted_rotation {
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
        if let Ok(mut snap) = self.shared.snapshot.lock() {
            snap.calibrating_gesture = Some(gesture);
        }
        if let Ok(mut mb) = self.shared.mailbox.lock() {
            mb.calibrate_request = Some((gesture, target_samples));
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
            snap.landmarks = None;
            snap.matte = None;
            snap.gesture = None;
            snap.active_candidate = None;
            snap.hold_progress = 0.0;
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

fn vision_worker_loop(shared: Arc<SharedState>, config: VisionConfig) {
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
                match clear_target {
                    Some(g) => engine.clear_gesture_prototypes(g),
                    None => engine.clear_prototypes(),
                }
                calibration_state = None;
                bank_dirty = true;
            }
            if let Some((g, count)) = mb.calibrate_request.take() {
                calibration_state = Some((g, count, 45));
            }
            if bank_dirty {
                prototype_generation = prototype_generation.wrapping_add(1);
                let cloned = engine.prototype_bank().clone();
                let counts = cloned.core_three_counts();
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

        if !have_frame {
            continue;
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

        if let Some((cal_g, mut remaining, mut attempts_left)) = calibration_state {
            if engine.capture_prototype_from_upright(
                cal_g,
                frame_slice,
                consumer.width,
                consumer.height,
                face,
            ) {
                remaining = remaining.saturating_sub(1);
                prototype_generation = prototype_generation.wrapping_add(1);
                let cloned = engine.prototype_bank().clone();
                if let Ok(mut ab) = shared.active_bank.lock() {
                    *ab = cloned;
                }
            }
            attempts_left = attempts_left.saturating_sub(1);
            calibration_state = if remaining > 0 && attempts_left > 0 {
                Some((cal_g, remaining, attempts_left))
            } else {
                None
            };
        }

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

        let (gesture, active_candidate, hold_progress) = if consumer.want_gesture {
            let res = engine.detect_gesture_upright(
                frame_slice,
                consumer.width,
                consumer.height,
                face,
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
        let stale_cycle = shared
            .mailbox
            .lock()
            .map(|mb| mb.reset_requested || mb.generation != active_generation)
            .unwrap_or(true);
        if stale_cycle {
            continue;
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
            snap.face = if consumer.want_face { face } else { None };
            snap.landmarks = if consumer.want_face { landmarks } else { None };
            snap.matte = matte;
            snap.gesture = gesture;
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
            snap.prototype_counts = bank.core_three_counts();
            snap.prototype_total = bank.total_count().min(u16::MAX as usize) as u16;
            snap.prototype_generation = prototype_generation;
            snap.calibrating_gesture = calibration_state.map(|(g, _, _)| g);
        }
    }
}

#[cfg(test)]
mod tests {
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
        let pipeline = AsyncVisionPipeline::spawn(cfg);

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
}
