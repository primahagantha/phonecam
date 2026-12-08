//! One-click virtual camera diagnostic (F-6).
//!
//! Proves the shared-memory framebus can be read back through
//! [`phonecam_framebus::FrameReader`] — the same reader side the virtual
//! camera DLL uses — without publishing anything or waiting for the phone.
//! The check is purely a read: it opens the mapping the way a consumer does,
//! validates the header, samples the seqlock twice, and reports the stored
//! state, dimensions, and reader count exactly as they are. A missing or
//! never-published framebus is reported as such, not as a generic error, and
//! a `Disconnected` slate (the fail-safe state after link loss) is told apart
//! from `Live`.

use phonecam_framebus::FrameReader;
use phonecam_framebus::{FrameState, ReaderError, HEADER_SIZE};

/// The result of one framebus read-back diagnostic run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcamDiagnostics {
    /// The framebus file existed and could be opened/mapped for reading.
    pub file_ok: bool,
    /// Magic and layout version matched (validated by `FrameReader::open`).
    pub header_ok: bool,
    /// The pinned 68-byte header size is in effect and the mapping covers it.
    pub header_size_ok: bool,
    /// Both seqlock samples were even and stable or advancing.
    pub seq_ok: bool,
    /// First seqlock sample, if the header could be read.
    pub seq_first: Option<u32>,
    /// Second seqlock sample, if the header could be read.
    pub seq_second: Option<u32>,
    /// Published width, if the header could be read.
    pub width: u32,
    /// Published height, if the header could be read.
    pub height: u32,
    /// Width and height are both non-zero.
    pub dimensions_ok: bool,
    /// The stored state discriminant, exactly as read.
    pub state_raw: Option<u32>,
    /// The stored state named, if it is a known discriminant.
    pub state: Option<FrameState>,
    /// Monotonic frame counter as stored.
    pub frame_index: Option<u64>,
    /// Frame capacity in NV12 bytes as stored.
    pub capacity: Option<u32>,
    /// Readers counter as stored (any value is reported as-is).
    pub readers: Option<u32>,
    /// Overall verdict: the framebus was readable and structurally sound.
    /// The current `state` is reported separately in the summary — a
    /// readable but `Disconnected` framebus is sound, just not live.
    pub ok: bool,
    /// Machine-readable failure token (`file_missing`, `file_too_small`,
    /// `bad_header`, `open_failed`, `seq_unstable`, `dimensions_invalid`,
    /// `snapshot_unavailable`), or `None` when `ok`.
    pub failure: Option<&'static str>,
    /// One plain-language sentence for the UI.
    pub summary: String,
    /// One technical line for the log.
    pub detail: String,
}

impl VcamDiagnostics {
    fn blank(failure: &'static str, summary: String, detail: String) -> Self {
        Self {
            file_ok: false,
            header_ok: false,
            header_size_ok: false,
            seq_ok: false,
            seq_first: None,
            seq_second: None,
            width: 0,
            height: 0,
            dimensions_ok: false,
            state_raw: None,
            state: None,
            frame_index: None,
            capacity: None,
            readers: None,
            ok: false,
            failure: Some(failure),
            summary,
            detail,
        }
    }
}

/// Runs the diagnostic against the production framebus
/// (`C:\ProgramData\PhoneCam\framebuffer-v2.bin`, via the framebus crate's
/// own constant — no path is hardcoded here).
pub fn run_vcam_diagnostics() -> VcamDiagnostics {
    run_vcam_diagnostics_at(phonecam_framebus::BUFFER_PATH)
}

/// Runs the diagnostic against the framebus at `path`. Synchronous and
/// local: one mapping open and two header reads, no network, no publishing.
pub fn run_vcam_diagnostics_at(path: &str) -> VcamDiagnostics {
    // A missing file is an expected first-run state ("the virtual camera has
    // not published yet"), so it gets its own honest sentence, not an error.
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return VcamDiagnostics::blank(
                "file_missing",
                "No framebus yet: the virtual camera has not published a frame.".to_string(),
                format!("vcam-diag ok=false failure=file_missing path={path}"),
            );
        }
        Err(err) => {
            return VcamDiagnostics::blank(
                "open_failed",
                "Framebus unreadable: could not open the framebus file.".to_string(),
                format!("vcam-diag ok=false failure=open_failed path={path} error={err}"),
            );
        }
    };
    if metadata.len() < HEADER_SIZE as u64 {
        return VcamDiagnostics::blank(
            "file_too_small",
            "No framebus yet: the virtual camera has not published a frame (framebus file too small).".to_string(),
            format!(
                "vcam-diag ok=false failure=file_too_small path={path} len={}",
                metadata.len()
            ),
        );
    }

    // Opening the reader validates magic + layout version and requires the
    // mapping to cover the 68-byte header. A BadHeader here means whatever
    // file is at the path is not a framebus this build can hand the camera.
    let reader = match FrameReader::open(path) {
        Ok(reader) => reader,
        Err(ReaderError::BadHeader) => {
            return VcamDiagnostics::blank(
                "bad_header",
                "Framebus file exists, but its header is corrupted: the virtual camera has not published a valid frame.".to_string(),
                format!("vcam-diag ok=false failure=bad_header path={path}"),
            );
        }
        Err(ReaderError::TooSmall) => {
            return VcamDiagnostics::blank(
                "file_too_small",
                "No framebus yet: the virtual camera has not published a frame (framebus file too small).".to_string(),
                format!("vcam-diag ok=false failure=file_too_small path={path}"),
            );
        }
        Err(err) => {
            return VcamDiagnostics::blank(
                "open_failed",
                "Framebus unreadable: could not open the framebus file.".to_string(),
                format!("vcam-diag ok=false failure=open_failed path={path} error={err}"),
            );
        }
    };

    let first = reader.header_snapshot();
    let second = reader.header_snapshot();
    // peek() is the reader's own coherent metadata path; a framebus whose
    // seqlock never settles has no peek to offer.
    let peeked = reader.peek();

    let seq_ok = seq_is_stable_or_advancing(first.seq, second.seq);
    let dimensions_ok = first.width != 0 && first.height != 0;
    let header_size_ok = HEADER_SIZE == 68 && reader.mapped_capacity() > 0;
    let state = frame_state_of(first.state_raw);

    let failure = if peeked.is_none() {
        Some("snapshot_unavailable")
    } else if !seq_ok {
        Some("seq_unstable")
    } else if !dimensions_ok {
        Some("dimensions_invalid")
    } else {
        None
    };
    let ok = failure.is_none() && header_size_ok;

    let summary = diagnostic_summary(
        ok,
        state,
        first.state_raw,
        first.width,
        first.height,
        first.readers,
    );
    let detail = format!(
        "vcam-diag ok={ok} failure={} file=true header=true header_size={HEADER_SIZE} \
         state={}({}) seq={}->{} seq_ok={seq_ok} size={}x{} dims_ok={dimensions_ok} \
         frame_index={} capacity={} readers={} stale={} path={path}",
        failure.unwrap_or("none"),
        state_name(state),
        first.state_raw,
        first.seq,
        second.seq,
        first.width,
        first.height,
        first.frame_index,
        first.capacity,
        first.readers,
        reader.is_stale(),
    );

    VcamDiagnostics {
        file_ok: true,
        header_ok: true,
        header_size_ok,
        seq_ok,
        seq_first: Some(first.seq),
        seq_second: Some(second.seq),
        width: first.width,
        height: first.height,
        dimensions_ok,
        state_raw: Some(first.state_raw),
        state,
        frame_index: Some(first.frame_index),
        capacity: Some(first.capacity),
        readers: Some(first.readers),
        ok,
        failure,
        summary,
        detail,
    }
}

/// The seqlock is healthy when the second sample is even (no write in
/// progress) and either matches the first or has advanced by a whole number
/// of publishes. The writer adds 2 per publish, so an odd or backwards step
/// means the samples do not describe a settled header.
fn seq_is_stable_or_advancing(first: u32, second: u32) -> bool {
    if second % 2 != 0 {
        return false;
    }
    let delta = second.wrapping_sub(first);
    delta == 0 || (delta % 2 == 0 && delta < (1 << 31))
}

fn frame_state_of(state_raw: u32) -> Option<FrameState> {
    match state_raw {
        0 => Some(FrameState::Waiting),
        1 => Some(FrameState::Live),
        2 => Some(FrameState::Stale),
        3 => Some(FrameState::Disconnected),
        _ => None,
    }
}

fn state_name(state: Option<FrameState>) -> &'static str {
    match state {
        Some(FrameState::Waiting) => "waiting",
        Some(FrameState::Live) => "live",
        Some(FrameState::Stale) => "stale",
        Some(FrameState::Disconnected) => "disconnected",
        None => "unknown",
    }
}

fn diagnostic_summary(
    ok: bool,
    state: Option<FrameState>,
    state_raw: u32,
    width: u32,
    height: u32,
    readers: u32,
) -> String {
    if !ok {
        return match state {
            _ if width == 0 || height == 0 => {
                "Framebus readable, but dimensions are not valid yet: the virtual camera has not published a frame.".to_string()
            }
            _ => {
                "Framebus readable, but its sequence number was unstable during read: the virtual camera may be stalling.".to_string()
            }
        };
    }
    match state {
        Some(FrameState::Live) => format!(
            "Virtual camera healthy: framebus read back Live ({width}x{height}, {readers} active readers)."
        ),
        Some(FrameState::Disconnected) => format!(
            "Framebus readable, phone disconnected: virtual camera is showing the disconnected slate ({width}x{height}, {readers} active readers)."
        ),
        Some(FrameState::Waiting) => {
            "No framebus yet: the virtual camera has not published a frame (waiting for first frame).".to_string()
        }
        Some(FrameState::Stale) => format!(
            "Framebus readable, but status is Stale: the virtual camera has not received a new frame ({width}x{height}, {readers} active readers)."
        ),
        None => format!(
            "Framebus readable, unknown state ({state_raw}): {width}x{height}, {readers} active readers."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phonecam_framebus::{nv12_size, FrameWriter};

    fn unique_temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "phonecam-diag-{tag}-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[cfg(windows)]
    #[test]
    fn diagnostic_succeeds_on_a_published_framebus() {
        let path = unique_temp_path("live");
        let path_str = path.to_string_lossy().to_string();
        let (w, h) = (64u32, 48u32);
        let mut writer = FrameWriter::open_at(&path_str, w, h).unwrap();
        let frame = vec![42u8; nv12_size(w, h) as usize];
        writer.publish(&frame, 1_000, FrameState::Live).unwrap();

        let result = run_vcam_diagnostics_at(&path_str);

        assert!(
            result.ok,
            "published framebus must diagnose OK: {}",
            result.detail
        );
        assert_eq!(result.failure, None);
        assert!(result.file_ok);
        assert!(result.header_ok);
        assert!(result.header_size_ok);
        assert!(result.seq_ok);
        assert_eq!(result.width, w);
        assert_eq!(result.height, h);
        assert!(result.dimensions_ok);
        assert_eq!(result.state, Some(FrameState::Live));
        assert_eq!(result.state_raw, Some(FrameState::Live as u32));
        assert_eq!(result.frame_index, Some(1));
        assert_eq!(result.capacity, Some(nv12_size(w, h)));
        assert!(
            matches!(result.readers, Some(0 | 1)),
            "diagnostic reader opens read-only (0) or writable (1 while held), got {:?}",
            result.readers
        );
        assert_eq!(writer.reader_count(), 0);
        assert!(
            result.summary.contains("Live"),
            "summary: {}",
            result.summary
        );
        assert!(result.detail.contains("seq="), "detail: {}", result.detail);

        drop(writer);
        let _ = std::fs::remove_file(path);
    }

    #[cfg(windows)]
    #[test]
    fn diagnostic_tells_disconnected_apart_from_live() {
        let path = unique_temp_path("disconnected");
        let path_str = path.to_string_lossy().to_string();
        let (w, h) = (64u32, 48u32);
        let mut writer = FrameWriter::open_at(&path_str, w, h).unwrap();
        let frame = vec![42u8; nv12_size(w, h) as usize];
        writer
            .publish(&frame, 1_000, FrameState::Disconnected)
            .unwrap();

        let result = run_vcam_diagnostics_at(&path_str);

        // Structurally readable, honestly not live: the fail-safe slate.
        assert!(
            result.ok,
            "disconnected slate must still read back: {}",
            result.detail
        );
        assert_eq!(result.state, Some(FrameState::Disconnected));
        assert!(
            result.summary.contains("disconnected"),
            "summary must say the phone is gone: {}",
            result.summary
        );

        drop(writer);
        let _ = std::fs::remove_file(path);
    }

    #[cfg(windows)]
    #[test]
    fn diagnostic_reports_unpublished_framebus_honestly() {
        let path = unique_temp_path("waiting");
        let path_str = path.to_string_lossy().to_string();
        let writer = FrameWriter::open_at(&path_str, 64, 48).unwrap();

        let result = run_vcam_diagnostics_at(&path_str);

        assert_eq!(result.state, Some(FrameState::Waiting));
        assert_eq!(result.frame_index, Some(0));
        assert!(
            result.summary.contains("No framebus yet"),
            "summary: {}",
            result.summary
        );
        assert!(
            result.summary.contains("has not published a frame"),
            "summary: {}",
            result.summary
        );

        drop(writer);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn diagnostic_reports_a_missing_file_as_no_framebus_yet() {
        let path = unique_temp_path("missing");
        let _ = std::fs::remove_file(&path);
        let path_str = path.to_string_lossy().to_string();

        let result = run_vcam_diagnostics_at(&path_str);

        assert!(!result.ok);
        assert!(!result.file_ok);
        assert_eq!(result.failure, Some("file_missing"));
        assert!(
            result.summary.contains("No framebus yet"),
            "summary: {}",
            result.summary
        );
        assert!(
            result.summary.contains("has not published a frame"),
            "summary: {}",
            result.summary
        );
    }

    #[test]
    fn diagnostic_rejects_an_empty_file_as_too_small() {
        let path = unique_temp_path("empty");
        std::fs::write(&path, []).unwrap();
        let path_str = path.to_string_lossy().to_string();

        let result = run_vcam_diagnostics_at(&path_str);

        assert!(!result.ok);
        assert_eq!(
            result.failure,
            Some("file_too_small"),
            "detail: {}",
            result.detail
        );

        let _ = std::fs::remove_file(path);
    }

    #[cfg(windows)]
    #[test]
    fn diagnostic_rejects_a_corrupt_header() {
        let path = unique_temp_path("corrupt");
        std::fs::write(&path, vec![0xABu8; 256]).unwrap();
        let path_str = path.to_string_lossy().to_string();

        let result = run_vcam_diagnostics_at(&path_str);

        assert!(!result.ok);
        assert!(!result.header_ok);
        assert_eq!(
            result.failure,
            Some("bad_header"),
            "detail: {}",
            result.detail
        );
        assert!(
            result.summary.contains("header is corrupted"),
            "summary: {}",
            result.summary
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn seq_stability_accepts_stable_and_advancing_even_samples() {
        assert!(seq_is_stable_or_advancing(4, 4));
        assert!(seq_is_stable_or_advancing(4, 6));
        assert!(seq_is_stable_or_advancing(0, 0));
        assert!(
            !seq_is_stable_or_advancing(4, 5),
            "odd second sample is mid-write"
        );
        assert!(
            !seq_is_stable_or_advancing(6, 4),
            "backwards seq is not a publish"
        );
        assert!(!seq_is_stable_or_advancing(4, 7), "odd step is a torn read");
    }
}
