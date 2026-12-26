//! Settings persistence.
//!
//! The settings file is treated as **untrusted input**. It is user-writable JSON
//! that a previous version, a partial write or a hand edit can leave malformed,
//! and a settings file that cannot be read must never stop the app from
//! starting. Every field falls back to its default independently, so one bad
//! value does not discard the rest.

use std::path::PathBuf;

use phonecam_protocol::{AntiFlickerMode, LogLevel, QualityMode, ScreenMode};
use phonecam_ui::views::state::Settings;
use serde::{Deserialize, Serialize};

#[cfg(test)]
thread_local! {
    // Unit tests run in parallel. Each worker gets its own disposable settings,
    // including while another test overrides its directory for migration checks.
    static UNIT_DIR: tempfile::TempDir = tempfile::tempdir().expect("isolated test directory");
    static UNIT_OVERRIDE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

// Integration tests may explicitly share one isolated directory across threads.
#[cfg(not(test))]
static TEST_DATA_DIR_OVERRIDE: parking_lot::RwLock<Option<PathBuf>> =
    parking_lot::RwLock::new(None);

/// Overrides the PhoneCam app-data directory for tests so test runs never
/// read or mutate the user's real `%APPDATA%\PhoneCam` directory.
pub fn set_data_dir_override_for_test(dir: Option<PathBuf>) {
    #[cfg(test)]
    UNIT_OVERRIDE.with(|slot| *slot.borrow_mut() = dir);
    #[cfg(not(test))]
    {
        *TEST_DATA_DIR_OVERRIDE.write() = dir;
    }
}

/// Base directory where PhoneCam persists settings, paired devices, and logs.
#[cfg(test)]
pub fn data_dir() -> PathBuf {
    UNIT_OVERRIDE
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| UNIT_DIR.with(|dir| dir.path().to_owned()))
}

#[cfg(not(test))]
pub fn data_dir() -> PathBuf {
    if let Some(override_dir) = TEST_DATA_DIR_OVERRIDE.read().clone() {
        return override_dir;
    }
    if let Some(env_dir) = std::env::var_os("PHONECAM_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(env_dir);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PhoneCam")
}

/// Where the settings live, beside the platform's app-data directory.
pub fn settings_path() -> PathBuf {
    data_dir().join("desktop-settings.json")
}

/// The on-disk shape. Every field is optional so a partial file still loads.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SettingsFile {
    #[serde(default)]
    accent_hue: Option<u16>,
    #[serde(default)]
    interface_font: Option<String>,
    #[serde(default)]
    vcam_enabled: Option<bool>,
    #[serde(default)]
    output_mirror: Option<bool>,
    #[serde(default)]
    output_rotation: Option<u32>,
    #[serde(default)]
    output_width: Option<u32>,
    #[serde(default)]
    output_height: Option<u32>,
    #[serde(default)]
    output_follows_stream: Option<bool>,
    #[serde(default)]
    camera: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    fps: Option<u32>,
    #[serde(default)]
    bitrate: Option<u64>,
    #[serde(default)]
    quality_mode: Option<String>,
    #[serde(default)]
    screen_mode: Option<String>,
    #[serde(default)]
    anti_flicker: Option<String>,
    #[serde(default)]
    log_level: Option<String>,
    #[serde(default)]
    always_on_top: Option<bool>,
    #[serde(default)]
    window_x: Option<f32>,
    #[serde(default)]
    window_y: Option<f32>,
    #[serde(default)]
    window_width: Option<f32>,
    #[serde(default)]
    window_height: Option<f32>,
    #[serde(default)]
    window_maximized: Option<bool>,
    #[serde(default)]
    preview_enabled: Option<bool>,
    #[serde(default)]
    last_device_id: Option<String>,
    #[serde(default)]
    exposure: Option<i32>,
    #[serde(default)]
    white_balance_kelvin: Option<u32>,
    #[serde(default)]
    focus_distance: Option<f32>,
    #[serde(default)]
    lut_preset: Option<phonecam_media::LutPreset>,
    #[serde(default)]
    lut_strength: Option<f32>,
    #[serde(default)]
    custom_lut_name: Option<String>,
    #[serde(default)]
    custom_lut_path: Option<String>,
    #[serde(default)]
    vignette_enabled: Option<bool>,
    #[serde(default)]
    portrait_blur: Option<bool>,
    #[serde(default)]
    portrait_blur_intensity: Option<f32>,
    #[serde(default)]
    background_mode: Option<phonecam_media::BackgroundMode>,
    #[serde(default)]
    seg_failure_policy: Option<phonecam_media::SegFailurePolicy>,
    #[serde(default)]
    background_image_name: Option<String>,
    #[serde(default)]
    background_image_path: Option<String>,
    #[serde(default)]
    auto_framing: Option<bool>,
    #[serde(default)]
    person_focus: Option<bool>,
    #[serde(default)]
    face_exposure: Option<bool>,
    #[serde(default)]
    group_framing: Option<bool>,
    #[serde(default)]
    hand_gestures: Option<bool>,
    #[serde(default)]
    gesture_mode: Option<phonecam_media::GestureMode>,
    #[serde(default)]
    ar_opacity: Option<u8>,
    ar_overlay_mode: Option<phonecam_media::ArOverlayMode>,
    #[serde(default)]
    vision_compute_mode: Option<phonecam_media::VisionComputeMode>,
    #[serde(default)]
    vision_max_fps: Option<u32>,
    #[serde(default)]
    preview_eco_mode: Option<bool>,
    #[serde(default)]
    show_thirds_grid: Option<bool>,
    #[serde(default)]
    show_zebra_clipping: Option<bool>,
    #[serde(default)]
    preferred_framing_preset: Option<String>,
    #[serde(default)]
    auto_update_check: Option<bool>,
    // Older builds persisted true by default, even without user consent.
    #[serde(default, rename = "usb_auto_connect_opt_in")]
    auto_connect_usb: Option<bool>,
    #[serde(default)]
    minimize_to_tray: Option<bool>,
    #[serde(default)]
    stream_audio: Option<bool>,
    #[serde(default)]
    audio_output_device: Option<String>,
    #[serde(default)]
    auto_start_stream: Option<bool>,
    #[serde(default)]
    auto_rotate: Option<bool>,
    #[serde(default)]
    show_debug_console: Option<bool>,
    #[serde(default)]
    server_id: Option<String>,
}

/// Loads the settings, falling back to defaults per field.
///
/// A missing file is not an error and a corrupt one is not fatal: the app must
/// always start.
pub fn load() -> Settings {
    let path = settings_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Settings::default();
    };
    match serde_json::from_str::<SettingsFile>(&text) {
        Ok(file) => coerce(file),
        Err(error) => {
            tracing::warn!("settings file is unreadable, using defaults: {error}");
            Settings::default()
        }
    }
}

/// Applies the file over the defaults, validating each value.
fn coerce(file: SettingsFile) -> Settings {
    let defaults = Settings::default();

    Settings {
        accent_hue: file
            .accent_hue
            .filter(|h| *h < 360)
            .unwrap_or(defaults.accent_hue),
        interface_font: file
            .interface_font
            .filter(|s| !s.trim().is_empty() && s.len() <= 128 && !s.contains(char::is_control))
            .unwrap_or(defaults.interface_font),
        vcam_enabled: file.vcam_enabled.unwrap_or(defaults.vcam_enabled),
        output_mirror: file.output_mirror.unwrap_or(defaults.output_mirror),
        output_rotation: file
            .output_rotation
            .filter(|r| matches!(r, 0 | 90 | 180 | 270))
            .unwrap_or(defaults.output_rotation),
        // Both must be even (NV12 stores chroma in pairs) and inside a sane
        // range; a stale or hand-edited value must not reach the frame bus.
        output_width: file
            .output_width
            .filter(|&w| is_dimension(w))
            .unwrap_or(defaults.output_width),
        output_height: file
            .output_height
            .filter(|&h| is_dimension(h))
            .unwrap_or(defaults.output_height),
        output_follows_stream: file
            .output_follows_stream
            .unwrap_or(defaults.output_follows_stream),
        camera: file
            .camera
            .filter(|c| !c.is_empty())
            .unwrap_or(defaults.camera),
        resolution: file
            .resolution
            .filter(|r| r == "auto" || phonecam_protocol::parse_resolution(r).is_some())
            .unwrap_or(defaults.resolution),
        fps: file
            .fps
            .filter(|&f| f == 0 || (1..=120).contains(&f))
            .unwrap_or(defaults.fps),
        bitrate: file
            .bitrate
            .filter(|&b| (100_000..=50_000_000).contains(&b))
            .unwrap_or(defaults.bitrate),
        quality_mode: match file.quality_mode.as_deref() {
            Some("manual") => QualityMode::Manual,
            Some("auto") => QualityMode::Auto,
            _ => defaults.quality_mode,
        },
        screen_mode: match file.screen_mode.as_deref() {
            Some("keepOn") => ScreenMode::KeepOn,
            Some("dim") => ScreenMode::Dim,
            Some("black") => ScreenMode::Black,
            _ => defaults.screen_mode,
        },
        anti_flicker: file
            .anti_flicker
            .as_deref()
            .and_then(AntiFlickerMode::from_str_opt)
            .unwrap_or(defaults.anti_flicker),
        log_level: match file.log_level.as_deref() {
            Some("error") => LogLevel::Error,
            Some("warn") => LogLevel::Warn,
            Some("info") => LogLevel::Info,
            Some("debug") => LogLevel::Debug,
            Some("trace") => LogLevel::Trace,
            _ => defaults.log_level,
        },
        always_on_top: file.always_on_top.unwrap_or(defaults.always_on_top),
        window_x: file
            .window_x
            .filter(|x| x.is_finite() && (-10_000.0..=20_000.0).contains(x)),
        window_y: file
            .window_y
            .filter(|y| y.is_finite() && (-10_000.0..=20_000.0).contains(y)),
        window_width: file
            .window_width
            .filter(|w| (900.0..=10_000.0).contains(w))
            .unwrap_or(defaults.window_width),
        window_height: file
            .window_height
            .filter(|h| (640.0..=10_000.0).contains(h))
            .unwrap_or(defaults.window_height),
        window_maximized: file.window_maximized.unwrap_or(defaults.window_maximized),
        preview_enabled: file.preview_enabled.unwrap_or(defaults.preview_enabled),
        last_device_id: file.last_device_id.filter(|id| !id.is_empty()),
        exposure: file.exposure.unwrap_or(defaults.exposure),
        white_balance_kelvin: file.white_balance_kelvin.or(defaults.white_balance_kelvin),
        focus_distance: file.focus_distance.or(defaults.focus_distance),
        lut_preset: file.lut_preset.unwrap_or(defaults.lut_preset),
        lut_strength: file
            .lut_strength
            .filter(|s| s.is_finite())
            .map(|s| s.clamp(0.0, 1.0))
            .unwrap_or(defaults.lut_strength),
        custom_lut_name: file
            .custom_lut_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        vignette_enabled: file.vignette_enabled.unwrap_or(defaults.vignette_enabled),
        portrait_blur: file.portrait_blur.unwrap_or(defaults.portrait_blur),
        portrait_blur_intensity: file
            .portrait_blur_intensity
            .unwrap_or(defaults.portrait_blur_intensity),
        background_mode: file.background_mode.unwrap_or(defaults.background_mode),
        seg_failure_policy: file
            .seg_failure_policy
            .unwrap_or(defaults.seg_failure_policy),
        background_image_name: file
            .background_image_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        person_focus: file.person_focus.or(file.auto_framing).unwrap_or_default(),
        face_exposure: file.face_exposure.or(file.auto_framing).unwrap_or_default(),
        auto_framing: file.auto_framing.unwrap_or(defaults.auto_framing),
        group_framing: file.group_framing.unwrap_or(defaults.group_framing),
        hand_gestures: file.hand_gestures.unwrap_or(defaults.hand_gestures),
        gesture_mode: file.gesture_mode.unwrap_or(defaults.gesture_mode),
        ar_opacity: file.ar_opacity.unwrap_or(100).clamp(20, 100),
        ar_overlay_mode: file.ar_overlay_mode.unwrap_or(defaults.ar_overlay_mode),
        vision_compute_mode: file
            .vision_compute_mode
            .unwrap_or(defaults.vision_compute_mode),
        vision_max_fps: file
            .vision_max_fps
            .map(|fps| fps.clamp(5, 60))
            .unwrap_or(defaults.vision_max_fps),
        preview_eco_mode: file.preview_eco_mode.unwrap_or(defaults.preview_eco_mode),
        show_thirds_grid: file.show_thirds_grid.unwrap_or(defaults.show_thirds_grid),
        show_zebra_clipping: file
            .show_zebra_clipping
            .unwrap_or(defaults.show_zebra_clipping),
        preferred_framing_preset: file
            .preferred_framing_preset
            .as_deref()
            .and_then(phonecam_media::effects::FramingPreset::from_str_opt)
            .unwrap_or(defaults.preferred_framing_preset),
        auto_update_check: file.auto_update_check.unwrap_or(false),
        auto_connect_usb: file.auto_connect_usb.unwrap_or(defaults.auto_connect_usb),
        minimize_to_tray: file.minimize_to_tray.unwrap_or(defaults.minimize_to_tray),
        stream_audio: file.stream_audio.unwrap_or(defaults.stream_audio),
        audio_output_device: crate::audio_out::normalize_output_device(
            file.audio_output_device.as_deref(),
        ),
        auto_start_stream: file.auto_start_stream.unwrap_or(defaults.auto_start_stream),
        auto_rotate: file.auto_rotate.unwrap_or(defaults.auto_rotate),
        show_debug_console: file
            .show_debug_console
            .unwrap_or(defaults.show_debug_console),
    }
}

/// A dimension must be an even number in a range a camera could plausibly use.
fn is_dimension(value: u32) -> bool {
    value >= 16 && value <= 8192 && value % 2 == 0
}

static CACHED_SERVER_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static CACHED_CUSTOM_LUT_PATH: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
static CACHED_BG_IMAGE_PATH: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

/// Loads the persisted virtual background image file path from `desktop-settings.json`, if any.
pub fn load_background_image_path() -> Option<PathBuf> {
    let text = std::fs::read_to_string(settings_path()).ok()?;
    let file = serde_json::from_str::<SettingsFile>(&text).ok()?;
    let path = file
        .background_image_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    *CACHED_BG_IMAGE_PATH.lock() = Some(path.clone());
    Some(PathBuf::from(path))
}

/// Updates the cached background image path that is persisted alongside settings.
pub fn set_background_image_path(path: Option<&std::path::Path>) {
    *CACHED_BG_IMAGE_PATH.lock() = path.map(|p| p.to_string_lossy().into_owned());
}

/// Loads the persisted custom `.cube` LUT file path from `desktop-settings.json`, if any.
pub fn load_custom_lut_path() -> Option<PathBuf> {
    let text = std::fs::read_to_string(settings_path()).ok()?;
    let file = serde_json::from_str::<SettingsFile>(&text).ok()?;
    let path = file
        .custom_lut_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    *CACHED_CUSTOM_LUT_PATH.lock() = Some(path.clone());
    Some(PathBuf::from(path))
}

/// Updates the cached custom `.cube` LUT file path that is persisted alongside settings.
pub fn set_custom_lut_path(path: Option<&std::path::Path>) {
    *CACHED_CUSTOM_LUT_PATH.lock() = path.map(|p| p.to_string_lossy().into_owned());
}

/// Loads the persisted `server_id` from `desktop-settings.json`, or generates a
/// new one once and persists it so phones recognize this PC across restarts.
pub fn load_or_create_server_id() -> String {
    let path = settings_path();
    let id = load_or_create_server_id_at(&path);
    let _ = CACHED_SERVER_ID.set(id.clone());
    id
}

fn load_or_create_server_id_at(path: &std::path::Path) -> String {
    let existing_file = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<SettingsFile>(&text).ok());

    if let Some(existing_id) = existing_file
        .as_ref()
        .and_then(|f| f.server_id.as_ref())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return existing_id.to_string();
    }

    let generated = phonecam_core::pairing::new_server_id().unwrap_or_else(|| "pc-00000000".into());
    let mut file = existing_file.unwrap_or_default();
    file.server_id = Some(generated.clone());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(&file) {
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, text).is_ok() {
            let _ = std::fs::rename(&temp, path);
        }
    }
    generated
}

/// Writes the settings atomically.
///
/// The write goes to a temporary file and is renamed over the real one, so a
/// crash mid-write cannot leave a half-file that the next start has to discard.
pub fn save(settings: &Settings) -> std::io::Result<()> {
    save_at(&settings_path(), settings, CACHED_SERVER_ID.get().cloned())
}

fn save_at(
    path: &std::path::Path,
    settings: &Settings,
    fallback_server_id: Option<String>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let preserved_server_id = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<SettingsFile>(&text).ok())
        .and_then(|f| f.server_id)
        .filter(|s| !s.trim().is_empty())
        .or(fallback_server_id);

    let preserved_custom_lut_path = if settings.custom_lut_name.is_some() {
        CACHED_CUSTOM_LUT_PATH.lock().clone().or_else(|| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str::<SettingsFile>(&text).ok())
                .and_then(|f| f.custom_lut_path)
                .filter(|s| !s.trim().is_empty())
        })
    } else {
        None
    };

    let preserved_bg_image_path = if settings.background_image_name.is_some() {
        CACHED_BG_IMAGE_PATH.lock().clone().or_else(|| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str::<SettingsFile>(&text).ok())
                .and_then(|f| f.background_image_path)
                .filter(|s| !s.trim().is_empty())
        })
    } else {
        None
    };

    let file = SettingsFile {
        accent_hue: Some(settings.accent_hue),
        interface_font: Some(settings.interface_font.clone()),
        vcam_enabled: Some(settings.vcam_enabled),
        output_mirror: Some(settings.output_mirror),
        output_rotation: Some(settings.output_rotation),
        output_width: Some(settings.output_width),
        output_height: Some(settings.output_height),
        output_follows_stream: Some(settings.output_follows_stream),
        camera: Some(settings.camera.clone()),
        resolution: Some(settings.resolution.clone()),
        fps: Some(settings.fps),
        bitrate: Some(settings.bitrate),
        quality_mode: Some(settings.quality_mode.as_str().to_string()),
        screen_mode: Some(settings.screen_mode.as_str().to_string()),
        anti_flicker: Some(settings.anti_flicker.as_str().to_string()),
        log_level: Some(settings.log_level.as_str().to_string()),
        always_on_top: Some(settings.always_on_top),
        window_x: settings.window_x,
        window_y: settings.window_y,
        window_width: Some(settings.window_width),
        window_height: Some(settings.window_height),
        window_maximized: Some(settings.window_maximized),
        preview_enabled: Some(settings.preview_enabled),
        last_device_id: settings.last_device_id.clone(),
        exposure: Some(settings.exposure),
        white_balance_kelvin: settings.white_balance_kelvin,
        focus_distance: settings.focus_distance,
        lut_preset: Some(settings.lut_preset),
        lut_strength: Some(settings.lut_strength.clamp(0.0, 1.0)),
        custom_lut_name: settings.custom_lut_name.clone(),
        custom_lut_path: preserved_custom_lut_path,
        vignette_enabled: Some(settings.vignette_enabled),
        portrait_blur: Some(settings.portrait_blur),
        portrait_blur_intensity: Some(settings.portrait_blur_intensity),
        background_mode: Some(settings.background_mode),
        seg_failure_policy: Some(settings.seg_failure_policy),
        background_image_name: settings.background_image_name.clone(),
        background_image_path: preserved_bg_image_path,
        person_focus: Some(settings.person_focus),
        face_exposure: Some(settings.face_exposure),
        auto_framing: Some(settings.auto_framing),
        group_framing: Some(settings.group_framing),
        hand_gestures: Some(settings.hand_gestures),
        gesture_mode: Some(settings.gesture_mode),
        ar_opacity: Some(settings.ar_opacity),
        ar_overlay_mode: Some(settings.ar_overlay_mode),
        vision_compute_mode: Some(settings.vision_compute_mode),
        vision_max_fps: Some(settings.vision_max_fps.clamp(5, 60)),
        preview_eco_mode: Some(settings.preview_eco_mode),
        show_thirds_grid: Some(settings.show_thirds_grid),
        show_zebra_clipping: Some(settings.show_zebra_clipping),
        preferred_framing_preset: Some(settings.preferred_framing_preset.as_str().to_string()),
        auto_update_check: Some(settings.auto_update_check),
        auto_connect_usb: Some(settings.auto_connect_usb),
        minimize_to_tray: Some(settings.minimize_to_tray),
        stream_audio: Some(settings.stream_audio),
        audio_output_device: settings.audio_output_device.clone(),
        auto_start_stream: Some(settings.auto_start_stream),
        auto_rotate: Some(settings.auto_rotate),
        show_debug_console: Some(settings.show_debug_console),
        server_id: preserved_server_id,
    };

    let text = serde_json::to_string_pretty(&file)?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Path where personal gesture calibration prototypes persist (`gesture_prototypes.json`).
pub fn gesture_prototypes_path() -> PathBuf {
    data_dir().join("gesture_prototypes.json")
}

/// Loads saved personal gesture prototypes, falling back to an empty bank on error.
pub fn load_gesture_prototypes() -> phonecam_media::GesturePrototypeBank {
    const MAX_PROTOTYPES_BYTES: u64 = 256 * 1024;
    let path = gesture_prototypes_path();
    let Ok(meta) = std::fs::metadata(&path) else {
        return phonecam_media::GesturePrototypeBank::default();
    };
    if meta.len() > MAX_PROTOTYPES_BYTES {
        return phonecam_media::GesturePrototypeBank::default();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return phonecam_media::GesturePrototypeBank::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Atomically persists personal gesture prototypes into `%APPDATA%\PhoneCam\gesture_prototypes.json`.
pub fn save_gesture_prototypes(bank: &phonecam_media::GesturePrototypeBank) -> std::io::Result<()> {
    let path = gesture_prototypes_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(bank).map_err(std::io::Error::other)?;
    write_private_atomic(&path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Settings {
        coerce(serde_json::from_str::<SettingsFile>(json).unwrap_or_default())
    }

    #[test]
    fn person_metering_migrates_without_overwriting_explicit_choices() {
        let old = parse(r#"{"auto_framing":true,"seg_failure_policy":"convenience"}"#);
        assert!(old.person_focus && old.face_exposure);
        assert_eq!(
            old.seg_failure_policy,
            phonecam_media::SegFailurePolicy::Convenience
        );
        let new = parse(r#"{"auto_framing":true,"person_focus":false,"face_exposure":false}"#);
        assert!(!new.person_focus && !new.face_exposure);
        assert_eq!(
            new.seg_failure_policy,
            phonecam_media::SegFailurePolicy::PrivacySafe
        );
    }

    #[test]
    fn an_empty_file_yields_the_defaults() {
        let settings = parse("{}");
        let defaults = Settings::default();
        assert_eq!(settings.vcam_enabled, defaults.vcam_enabled);
        assert_eq!(settings.resolution, defaults.resolution);
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        // Loading is total: it must never fail, whatever the disk says.
        let _ = load();
    }

    #[test]
    fn the_camera_is_on_by_default() {
        // The camera is the product; a false default hid it from OBS and Meet
        // on first run.
        assert!(Settings::default().vcam_enabled);
    }

    #[test]
    fn the_default_resolution_is_720p30_not_auto() {
        // Auto resolves to the largest advertised size, which measured at 31%
        // app CPU and 130% camera-HAL CPU on a Redmi Note 11.
        let defaults = Settings::default();
        assert_eq!(defaults.resolution, "1280x720");
        assert_eq!(defaults.fps, 30);
    }

    #[test]
    fn an_odd_output_width_is_refused() {
        let settings = parse(r#"{"output_width": 1921}"#);
        assert_eq!(
            settings.output_width, 1920,
            "NV12 has no layout for an odd width"
        );
    }

    #[test]
    fn an_absurd_dimension_is_refused() {
        assert_eq!(parse(r#"{"output_height": 100000}"#).output_height, 1080);
        assert_eq!(parse(r#"{"output_width": 0}"#).output_width, 1920);
    }

    #[test]
    fn an_invalid_rotation_is_refused() {
        assert_eq!(parse(r#"{"output_rotation": 45}"#).output_rotation, 0);
        assert_eq!(parse(r#"{"output_rotation": 90}"#).output_rotation, 90);
        assert_eq!(parse(r#"{"output_rotation": 270}"#).output_rotation, 270);
    }

    #[test]
    fn one_bad_field_does_not_discard_the_others() {
        let settings = parse(r#"{"output_rotation": 45, "resolution": "1920x1080"}"#);
        assert_eq!(settings.output_rotation, 0, "the bad field falls back");
        assert_eq!(settings.resolution, "1920x1080", "the good field survives");
    }

    #[test]
    fn a_malformed_resolution_falls_back() {
        assert_eq!(parse(r#"{"resolution": "huge"}"#).resolution, "1280x720");
        assert_eq!(parse(r#"{"resolution": "auto"}"#).resolution, "auto");
        assert_eq!(parse(r#"{"resolution": "640x480"}"#).resolution, "640x480");
    }

    #[test]
    fn an_out_of_range_bitrate_falls_back() {
        assert_eq!(parse(r#"{"bitrate": 1}"#).bitrate, 4_000_000);
        assert_eq!(parse(r#"{"bitrate": 8000000}"#).bitrate, 8_000_000);
    }

    #[test]
    fn enums_parse_from_their_wire_strings() {
        assert_eq!(
            parse(r#"{"quality_mode": "manual"}"#).quality_mode,
            QualityMode::Manual
        );
        assert_eq!(
            parse(r#"{"screen_mode": "black"}"#).screen_mode,
            ScreenMode::Black
        );
        assert_eq!(
            parse(r#"{"log_level": "debug"}"#).log_level,
            LogLevel::Debug
        );
        assert_eq!(
            parse(r#"{"anti_flicker": "50hz"}"#).anti_flicker,
            AntiFlickerMode::Hz50
        );
        assert_eq!(
            parse(r#"{"anti_flicker": "60hz"}"#).anti_flicker,
            AntiFlickerMode::Hz60
        );
        // An unknown string is not an error.
        assert_eq!(
            parse(r#"{"quality_mode": "sideways"}"#).quality_mode,
            QualityMode::Auto
        );
    }

    #[test]
    fn the_last_device_id_survives_and_empty_is_none() {
        assert_eq!(
            parse(r#"{"last_device_id": "android-a31f92"}"#)
                .last_device_id
                .as_deref(),
            Some("android-a31f92")
        );
        assert_eq!(parse(r#"{"last_device_id": ""}"#).last_device_id, None);
    }

    #[test]
    fn a_corrupt_file_is_not_fatal() {
        // The caller gets defaults rather than a panic or an error to handle.
        let settings = coerce(serde_json::from_str::<SettingsFile>("not json").unwrap_or_default());
        assert_eq!(settings.resolution, Settings::default().resolution);
    }

    #[test]
    fn window_position_coerces_valid_and_rejects_out_of_range() {
        let defaults = parse("{}");
        assert_eq!(defaults.window_x, None);
        assert_eq!(defaults.window_y, None);

        let valid = parse(r#"{"window_x": -120.5, "window_y": 240.0}"#);
        assert_eq!(valid.window_x, Some(-120.5));
        assert_eq!(valid.window_y, Some(240.0));

        let invalid = parse(r#"{"window_x": -20000.0, "window_y": 25000.0}"#);
        assert_eq!(invalid.window_x, None);
        assert_eq!(invalid.window_y, None);
    }

    #[test]
    fn framing_guides_and_preset_default_and_parse() {
        let defaults = parse("{}");
        assert!(!defaults.show_thirds_grid);
        assert!(!defaults.show_zebra_clipping);
        assert_eq!(
            defaults.preferred_framing_preset,
            phonecam_media::effects::FramingPreset::DeskSetup
        );

        let toggled = parse(
            r#"{"show_thirds_grid": true, "show_zebra_clipping": true, "preferred_framing_preset": "headshot"}"#,
        );
        assert!(toggled.show_thirds_grid);
        assert!(toggled.show_zebra_clipping);
        assert_eq!(
            toggled.preferred_framing_preset,
            phonecam_media::effects::FramingPreset::Headshot
        );

        let unknown = parse(r#"{"preferred_framing_preset": "sideways"}"#);
        assert_eq!(
            unknown.preferred_framing_preset,
            phonecam_media::effects::FramingPreset::DeskSetup,
            "an unknown preset falls back without discarding other fields"
        );
    }

    #[test]
    fn auto_start_and_auto_rotate_defaults_and_parse() {
        let defaults = parse("{}");
        assert!(defaults.auto_start_stream);
        assert!(!defaults.auto_rotate);
        assert!(!defaults.show_debug_console);

        let toggled = parse(
            r#"{"auto_start_stream": false, "auto_rotate": true, "show_debug_console": true}"#,
        );
        assert!(!toggled.auto_start_stream);
        assert!(toggled.auto_rotate);
        assert!(toggled.show_debug_console);
    }

    #[test]
    fn lut_strength_and_custom_lut_name_coerce_and_clamp() {
        let defaults = parse("{}");
        assert!((defaults.lut_strength - 1.0).abs() < 1e-6);
        assert_eq!(defaults.custom_lut_name, None);

        let valid = parse(r#"{"lut_strength": 0.65, "custom_lut_name": "Kodak 2383"}"#);
        assert!((valid.lut_strength - 0.65).abs() < 1e-6);
        assert_eq!(valid.custom_lut_name.as_deref(), Some("Kodak 2383"));

        let clamped_hi = parse(r#"{"lut_strength": 2.5, "custom_lut_name": "  "}"#);
        assert!((clamped_hi.lut_strength - 1.0).abs() < 1e-6);
        assert_eq!(clamped_hi.custom_lut_name, None);

        let clamped_lo = parse(r#"{"lut_strength": -0.5}"#);
        assert!((clamped_lo.lut_strength - 0.0).abs() < 1e-6);
    }

    #[test]
    fn audio_output_device_defaults_none_and_normalizes_monitor_only() {
        assert_eq!(parse("{}").audio_output_device, None);
        assert_eq!(
            parse(r#"{"audio_output_device": "monitor_only"}"#).audio_output_device,
            None
        );
        assert_eq!(
            parse(r#"{"audio_output_device": ""}"#).audio_output_device,
            None
        );
        assert_eq!(
            parse(r#"{"audio_output_device": "default"}"#).audio_output_device,
            Some("default".into())
        );
        assert_eq!(
            parse(r#"{"audio_output_device": "CABLE Input (VB-Audio Virtual Cable)"}"#)
                .audio_output_device,
            Some("CABLE Input (VB-Audio Virtual Cable)".into())
        );
    }

    #[test]
    fn server_id_is_generated_once_and_preserved_across_saves() {
        let dir = std::env::temp_dir().join(format!(
            "phonecam-settings-server-id-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("desktop-settings.json");

        let first = load_or_create_server_id_at(&path);
        assert!(!first.is_empty());

        let mut s = Settings::default();
        s.auto_start_stream = true;
        s.auto_rotate = true;
        save_at(&path, &s, None).expect("save settings");

        let second = load_or_create_server_id_at(&path);
        assert_eq!(first, second, "server_id must survive subsequent saves");

        let text = std::fs::read_to_string(&path).expect("settings file readable");
        let parsed = coerce(serde_json::from_str::<SettingsFile>(&text).unwrap());
        assert!(parsed.auto_start_stream);
        assert!(parsed.auto_rotate);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A persisted paired device.
///
/// The field names are the C++ core's, not Rust's: `deviceSecret` and `lastSeen`
/// rather than `secret_hex` and `last_seen_ms`. That is deliberate. The original
/// writes `%APPDATA%\PhoneCam\devices.json`, and a phone already paired to it
/// holds a secret that only matches that file, so this build has to read the same
/// one or every user has to rescan. An earlier version here wrote a bare array
/// with Rust names, which failed to parse the real file outright.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct StoredDevice {
    #[serde(rename = "deviceId")]
    pub device_id: String,
    pub name: String,
    #[serde(rename = "deviceSecret")]
    pub secret_hex: String,
    #[serde(rename = "lastSeen")]
    pub last_seen_ms: i64,
    #[serde(default = "default_camera")]
    pub preferred_camera: String,
    #[serde(default = "default_resolution")]
    pub preferred_resolution: String,
    #[serde(default = "default_fps")]
    pub preferred_fps: u32,
    #[serde(default = "default_connection")]
    pub preferred_connection: String,
    #[serde(default, rename = "lastNonce")]
    pub last_nonce: u64,
}

fn default_camera() -> String {
    "back".into()
}
fn default_resolution() -> String {
    "1920x1080".into()
}
fn default_fps() -> u32 {
    30
}
fn default_connection() -> String {
    "auto".into()
}

/// The on-disk envelope: `{"devices": [...]}`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct DevicesFile {
    devices: Vec<StoredDevice>,
}

const DPAPI_PREFIX: &str = "dpapi:";

#[cfg(windows)]
mod dpapi {
    use core::ffi::c_void;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};

    #[repr(C)]
    struct CryptDataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            pDataIn: *const CryptDataBlob,
            szDataDescr: *const u16,
            pOptionalEntropy: *const CryptDataBlob,
            pvReserved: *mut c_void,
            pPromptStruct: *mut c_void,
            dwFlags: u32,
            pDataOut: *mut CryptDataBlob,
        ) -> i32;

        fn CryptUnprotectData(
            pDataIn: *const CryptDataBlob,
            ppszDataDescr: *mut *mut u16,
            pOptionalEntropy: *const CryptDataBlob,
            pvReserved: *mut c_void,
            pPromptStruct: *mut c_void,
            dwFlags: u32,
            pDataOut: *mut CryptDataBlob,
        ) -> i32;
    }

    pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let len = u32::try_from(plaintext.len()).map_err(|_| "secret too large".to_string())?;
        let input = CryptDataBlob {
            cb_data: len,
            pb_data: plaintext.as_ptr() as *mut u8,
        };
        let mut output = CryptDataBlob {
            cb_data: 0,
            pb_data: core::ptr::null_mut(),
        };
        let descr: [u16; 9] = [
            b'P' as u16,
            b'h' as u16,
            b'o' as u16,
            b'n' as u16,
            b'e' as u16,
            b'C' as u16,
            b'a' as u16,
            b'm' as u16,
            0,
        ];
        // SAFETY: `input` points to `plaintext` for the duration of the call, `descr` is
        // null-terminated UTF-16, and `output` receives a LocalAlloc buffer freed below.
        let ok = unsafe {
            CryptProtectData(
                &input,
                descr.as_ptr(),
                core::ptr::null(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err("CryptProtectData failed".to_string());
        }
        if output.cb_data == 0 || output.pb_data.is_null() {
            if !output.pb_data.is_null() {
                // SAFETY: `output.pb_data` was returned by CryptProtectData via LocalAlloc.
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(output.pb_data as *mut c_void)));
                }
            }
            return Err("CryptProtectData returned empty buffer".to_string());
        }
        // SAFETY: `output.pb_data` is non-null, valid for `output.cb_data` bytes, and allocated via LocalAlloc.
        let bytes = unsafe {
            let slice = core::slice::from_raw_parts(output.pb_data, output.cb_data as usize);
            let copied = slice.to_vec();
            let _ = LocalFree(Some(HLOCAL(output.pb_data as *mut c_void)));
            copied
        };
        Ok(bytes)
    }

    pub fn unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        let len =
            u32::try_from(ciphertext.len()).map_err(|_| "ciphertext too large".to_string())?;
        let input = CryptDataBlob {
            cb_data: len,
            pb_data: ciphertext.as_ptr() as *mut u8,
        };
        let mut output = CryptDataBlob {
            cb_data: 0,
            pb_data: core::ptr::null_mut(),
        };
        // SAFETY: `input` points to `ciphertext` for the duration of the call, `ppszDataDescr`
        // is null, and `output` receives a LocalAlloc buffer freed below.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                core::ptr::null_mut(),
                core::ptr::null(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err("CryptUnprotectData failed".to_string());
        }
        if output.cb_data == 0 || output.pb_data.is_null() {
            if !output.pb_data.is_null() {
                // SAFETY: `output.pb_data` was returned by CryptUnprotectData via LocalAlloc.
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(output.pb_data as *mut c_void)));
                }
            }
            return Err("CryptUnprotectData returned empty buffer".to_string());
        }
        // SAFETY: `output.pb_data` is non-null, valid for `output.cb_data` bytes, and allocated via LocalAlloc.
        let bytes = unsafe {
            let slice = core::slice::from_raw_parts(output.pb_data, output.cb_data as usize);
            let copied = slice.to_vec();
            let _ = LocalFree(Some(HLOCAL(output.pb_data as *mut c_void)));
            copied
        };
        Ok(bytes)
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16)? as u8;
        let lo = (bytes[i + 1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn protect_secret_for_disk(secret_hex: &str) -> std::io::Result<String> {
    if secret_hex.is_empty() || secret_hex.starts_with(DPAPI_PREFIX) {
        return Ok(secret_hex.to_string());
    }
    #[cfg(windows)]
    {
        match dpapi::protect(secret_hex.as_bytes()) {
            Ok(cipher) => Ok(format!("{DPAPI_PREFIX}{}", encode_hex(&cipher))),
            Err(err) => {
                tracing::warn!("DPAPI protect failed, refusing plaintext secret storage: {err}");
                Err(std::io::Error::other(format!(
                    "DPAPI protect failed: {err}"
                )))
            }
        }
    }
    #[cfg(not(windows))]
    Ok(secret_hex.to_string())
}

fn write_private_atomic(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("phonecam");
    let temp = path.with_file_name(format!("{file_name}.tmp.{}", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&temp)?;
    file.write_all(contents)?;
    file.flush()?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)?;
    Ok(())
}

fn unprotect_secret_from_disk(stored: &str) -> Option<String> {
    if let Some(hex_cipher) = stored.strip_prefix(DPAPI_PREFIX) {
        #[cfg(windows)]
        {
            let cipher = decode_hex(hex_cipher)?;
            let plain = dpapi::unprotect(&cipher).ok()?;
            return String::from_utf8(plain).ok();
        }
        #[cfg(not(windows))]
        {
            let _ = hex_cipher;
            return None;
        }
    }
    // Legacy plaintext entry (pre-v1.6.0): accepted on load and upgraded to DPAPI on next save.
    Some(stored.to_string())
}

/// Where the paired devices live.
pub fn devices_path() -> PathBuf {
    settings_path().with_file_name("devices.json")
}

/// Where the persisted TLS 1.3 ECDSA P-256 server identity lives.
pub fn tls_identity_path() -> PathBuf {
    data_dir().join("tls-identity.json")
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TlsIdentityFile {
    cert_der_hex: String,
    key_pkcs8_der_hex: String,
}

static TLS_IDENTITY_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
static DEVICES_FILE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Loads the persisted TLS 1.3 server identity from `data_dir()/tls-identity.json`,
/// or generates a fresh ECDSA P-256 identity and persists it (with the private key
/// DPAPI-protected on Windows) so phones recognize the pinned `tlsCertSha256` across restarts.
pub fn load_or_create_tls_identity() -> phonecam_core::TlsIdentity {
    load_or_create_tls_identity_at(&tls_identity_path())
}

fn load_or_create_tls_identity_at(path: &std::path::Path) -> phonecam_core::TlsIdentity {
    let _guard = TLS_IDENTITY_LOCK.lock();
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(file) = serde_json::from_str::<TlsIdentityFile>(&text) {
            if let (Some(cert_der), Some(key_hex)) = (
                decode_hex(&file.cert_der_hex),
                unprotect_secret_from_disk(&file.key_pkcs8_der_hex),
            ) {
                if let Some(key_pkcs8_der) = decode_hex(&key_hex) {
                    match phonecam_core::TlsIdentity::from_der(cert_der, key_pkcs8_der) {
                        Ok(id) => return id,
                        Err(err) => {
                            tracing::warn!("persisted TLS identity invalid, regenerating: {err}");
                        }
                    }
                }
            }
        }
    }

    let generated = phonecam_core::TlsIdentity::generate()
        .expect("ECDSA P-256 TLS 1.3 server identity generation must succeed");
    let protected_key = match protect_secret_for_disk(&encode_hex(generated.key_pkcs8_der())) {
        Ok(k) => k,
        Err(err) => {
            tracing::warn!("could not protect TLS identity key for disk persistence: {err}");
            return generated;
        }
    };
    let file = TlsIdentityFile {
        cert_der_hex: encode_hex(generated.cert_der()),
        key_pkcs8_der_hex: protected_key,
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(&file) {
        if let Err(err) = write_private_atomic(path, text.as_bytes()) {
            tracing::warn!("could not persist TLS identity: {err}");
        }
    }
    generated
}

/// Loads the paired devices.
///
/// A missing file is a first run, not an error. A file this build cannot parse is
/// warned about and skipped, because throwing away a user's pairing because of one
/// bad field is worse than ignoring it.
pub fn load_devices() -> Vec<StoredDevice> {
    load_devices_at(&devices_path())
}

fn load_devices_at(path: &std::path::Path) -> Vec<StoredDevice> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    match serde_json::from_str::<DevicesFile>(&text) {
        Ok(file) => file
            .devices
            .into_iter()
            .filter_map(|mut dev| {
                let decrypted = unprotect_secret_from_disk(&dev.secret_hex);
                match decrypted {
                    Some(secret) => {
                        dev.secret_hex = secret;
                        Some(dev)
                    }
                    None => {
                        tracing::warn!(
                            "skipping paired device {} whose DPAPI secret could not be decrypted",
                            dev.device_id
                        );
                        None
                    }
                }
            })
            .collect(),
        Err(error) => {
            tracing::warn!("devices.json is unreadable, starting empty: {error}");
            Vec::new()
        }
    }
}

/// Writes the paired devices atomically, encrypting secrets with Windows DPAPI.
///
/// Secrets are written to a user-private file and never to a log.
pub fn save_devices(devices: &[StoredDevice]) -> std::io::Result<()> {
    save_devices_at(&devices_path(), devices)
}

fn save_devices_at(path: &std::path::Path, devices: &[StoredDevice]) -> std::io::Result<()> {
    let _guard = DEVICES_FILE_LOCK.lock();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut encrypted = Vec::with_capacity(devices.len());
    for mut d in devices.iter().cloned() {
        d.secret_hex = protect_secret_for_disk(&d.secret_hex)?;
        encrypted.push(d);
    }
    let text = serde_json::to_string_pretty(&DevicesFile { devices: encrypted })?;
    write_private_atomic(path, text.as_bytes())
}

#[cfg(test)]
mod dpapi_and_isolation_tests {
    use super::*;

    #[test]
    fn old_implicit_usb_default_does_not_start_adb() {
        let old: SettingsFile = serde_json::from_str(r#"{"auto_connect_usb":true}"#).unwrap();
        let current = coerce(old);
        assert!(!current.auto_connect_usb);
        assert!(!current.auto_update_check);
        let explicit: SettingsFile =
            serde_json::from_str(r#"{"usb_auto_connect_opt_in":true,"auto_update_check":true}"#)
                .unwrap();
        let opted_in = coerce(explicit);
        assert!(opted_in.auto_connect_usb && opted_in.auto_update_check);
    }
    #[test]
    fn appearance_settings_are_optional_and_validated() {
        let valid = coerce(SettingsFile {
            accent_hue: Some(280),
            interface_font: Some("Georgia".into()),
            ..Default::default()
        });
        assert_eq!(valid.accent_hue, 280);
        assert_eq!(valid.interface_font, "Georgia");
        let invalid = coerce(SettingsFile {
            accent_hue: Some(360),
            interface_font: Some(" ".into()),
            ..Default::default()
        });
        assert_eq!(invalid.accent_hue, 174);
        assert_eq!(invalid.interface_font, "Inter");
    }
    #[test]
    fn simultaneous_settings_writers_use_distinct_directories() {
        let here = settings_path();
        let sibling = std::thread::spawn(settings_path).join().unwrap();
        assert_ne!(here, sibling);
        assert_eq!(settings_path(), here);
    }

    #[test]
    fn data_dir_override_isolates_settings_and_devices_paths() {
        let temp_dir = std::env::temp_dir().join(format!(
            "phonecam-settings-isolation-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        set_data_dir_override_for_test(Some(temp_dir.clone()));

        assert_eq!(settings_path(), temp_dir.join("desktop-settings.json"));
        assert_eq!(devices_path(), temp_dir.join("devices.json"));

        set_data_dir_override_for_test(None);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(windows)]
    #[test]
    fn devices_json_encrypts_secret_with_dpapi_and_migrates_legacy_plaintext() {
        let dir = std::env::temp_dir().join(format!("phonecam-dpapi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("devices.json");

        let secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let dev = StoredDevice {
            device_id: "phone-1".into(),
            name: "Pixel".into(),
            secret_hex: secret.into(),
            last_seen_ms: 1234,
            preferred_camera: "back".into(),
            preferred_resolution: "1280x720".into(),
            preferred_fps: 30,
            preferred_connection: "auto".into(),
            last_nonce: 42,
        };

        save_devices_at(&path, std::slice::from_ref(&dev)).unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            on_disk.contains("\"dpapi:"),
            "expected dpapi-prefixed secret on disk, got: {on_disk}"
        );
        assert!(
            !on_disk.contains(secret),
            "plaintext secret must never appear on disk"
        );

        let loaded = load_devices_at(&path);
        assert_eq!(loaded, vec![dev.clone()]);

        // Legacy plaintext file still loads seamlessly.
        let legacy_json = serde_json::to_string_pretty(&DevicesFile {
            devices: vec![dev.clone()],
        })
        .unwrap();
        std::fs::write(&path, legacy_json).unwrap();
        assert_eq!(load_devices_at(&path), vec![dev]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tls_identity_persists_with_dpapi_protected_key() {
        let dir = std::env::temp_dir().join(format!("phonecam-tls-id-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tls-identity.json");

        let first = load_or_create_tls_identity_at(&path);
        assert_eq!(first.cert_sha256().len(), 64);

        let on_disk = std::fs::read_to_string(&path).unwrap();
        #[cfg(windows)]
        {
            assert!(
                on_disk.contains("\"dpapi:"),
                "expected dpapi-protected TLS private key on disk"
            );
            assert!(
                !on_disk.contains(&encode_hex(first.key_pkcs8_der())),
                "plaintext PKCS#8 key must never appear on disk"
            );
        }

        let second = load_or_create_tls_identity_at(&path);
        assert_eq!(first.cert_sha256(), second.cert_sha256());
        assert_eq!(first.cert_der(), second.cert_der());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gesture_prototypes_json_roundtrip_and_reset_stay_clean() {
        let dir = std::env::temp_dir().join(format!("phonecam-proto-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        set_data_dir_override_for_test(Some(dir.clone()));

        let mut bank = phonecam_media::GesturePrototypeBank::new();
        let sample = [1.0f32; phonecam_media::GESTURE_FEATURE_DIM];
        assert!(bank.add_sample(phonecam_media::HandGesture::OpenPalm, &sample));
        save_gesture_prototypes(&bank).unwrap();

        let reloaded = load_gesture_prototypes();
        assert_eq!(reloaded.total_count(), 1);
        assert_eq!(reloaded.core_three_counts(), [1, 0, 0]);

        let cleared = phonecam_media::GesturePrototypeBank::default();
        save_gesture_prototypes(&cleared).unwrap();
        assert_eq!(load_gesture_prototypes().total_count(), 0);

        set_data_dir_override_for_test(None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
