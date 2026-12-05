//! Windows WinMM (`waveOut`) low-latency 16-bit mono PCM audio playback.
//!
//! Phone audio arrives as raw 16-bit little-endian mono PCM chunks over
//! `ChannelRole::Audio`. By default PhoneCam runs in monitor-only mode (driving
//! only the UI VU meter to prevent speaker/mic feedback). When the user selects
//! `"default"` or a named Windows playback device (such as VB-Audio Virtual
//! Cable's `"CABLE Input"`), [`WaveOutPlayer`] streams those chunks through
//! WinMM using pre-allocated ping-pong / ring buffers with zero per-packet heap
//! allocations on the audio hot path.

/// Number of pre-allocated WinMM buffer slots (~170 ms max ring at 48 kHz / 2048 B).
pub const RING_SLOTS: usize = 8;

/// Byte capacity of each pre-allocated PCM slot (matches `run_audio` read buffer).
pub const SLOT_CAPACITY_BYTES: usize = 4096;

/// Returns `true` if `name` looks like a virtual audio cable / loopback input
/// device (e.g. VB-Audio Virtual Cable `"CABLE Input"`).
pub fn is_virtual_audio_cable(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("cable input")
        || lower.contains("vb-audio")
        || lower.contains("vb-cable")
        || lower.contains("virtual audio")
        || lower.contains("voicemeeter")
}

/// Largest magnitude A/V sync offset tracked, in microseconds (1 s). Samples
/// beyond this are clamped before entering the EMA so a single stray pair
/// (stream start, reconnect) cannot swing the readout.
pub const MAX_SYNC_OFFSET_US: i64 = 1_000_000;

/// Pure, allocation-free A/V sync offset estimator.
///
/// Feed it one `(video_pts_us, audio_pts_us)` pair per audio packet; both
/// timestamps must come from the *same* clock domain. The per-pair sample is
/// `video_pts_us - audio_pts_us`, smoothed with an exponential moving average
/// (alpha = 1/8, fixed-point `i64`, no heap, no float) and clamped to
/// ±[`MAX_SYNC_OFFSET_US`].
///
/// Sign convention: a **positive** offset means the audio timestamps trail
/// the video timestamps — the audio is *behind* the video (lip-sync lag).
/// Negative means the audio is ahead of the video.
///
/// Note: the phone wire format carries no audio timestamp (audio is raw PCM
/// chunks), so the runtime feeds desktop-monotonic arrival times for both
/// streams; the result is therefore a desktop arrival-skew measurement, not
/// a phone-clock PTS difference. Arrival jitter between the two independent
/// channels (network, decode queueing) also shows up in the samples; the
/// EMA attenuates that jitter so the readout tracks the sustained skew.
#[derive(Debug, Clone, Copy)]
pub struct SyncEstimator {
    /// EMA of the clamped sample offset in microseconds, scaled by 256.
    ema_us_q8: i64,
    /// Whether at least one pair has been pushed.
    seeded: bool,
}

impl Default for SyncEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncEstimator {
    pub fn new() -> Self {
        Self {
            ema_us_q8: 0,
            seeded: false,
        }
    }

    /// Current smoothed offset in milliseconds, or `None` before the first
    /// pair. Positive = audio behind video (see type docs).
    pub fn offset_ms(&self) -> Option<i32> {
        if !self.seeded {
            return None;
        }
        let us = self.ema_us_q8 >> 8;
        // Round to nearest millisecond (half away from -inf bias is < 1 ms).
        let ms = us.div_euclid(1000) + if us.rem_euclid(1000) >= 500 { 1 } else { 0 };
        Some(ms.clamp(-1_000_000, 1_000_000) as i32)
    }

    /// Pushes one `(video_pts_us, audio_pts_us)` pair and returns the current
    /// smoothed offset in milliseconds (positive = audio behind video).
    pub fn push(&mut self, video_pts_us: i64, audio_pts_us: i64) -> i32 {
        let sample_us = video_pts_us
            .saturating_sub(audio_pts_us)
            .clamp(-MAX_SYNC_OFFSET_US, MAX_SYNC_OFFSET_US);
        let sample_q8 = sample_us * 256;
        if self.seeded {
            // EMA alpha = 1/8 in fixed point: ema += (sample - ema) / 8.
            self.ema_us_q8 += (sample_q8 - self.ema_us_q8) / 8;
        } else {
            self.ema_us_q8 = sample_q8;
            self.seeded = true;
        }
        self.offset_ms().unwrap_or(0)
    }

    /// Forgets all samples; the next [`push`](Self::push) re-seeds the EMA.
    pub fn reset(&mut self) {
        self.ema_us_q8 = 0;
        self.seeded = false;
    }
}

/// Normalizes a configured audio output setting.
///
/// `None`, empty strings, and `"monitor_only"` all normalize to `None`
/// (VU meter only, no speaker/device playback).
pub fn normalize_output_device(device: Option<&str>) -> Option<String> {
    device
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "monitor_only")
        .map(ToString::to_string)
}

/// Deduplicates and sorts playback devices so virtual audio cables appear first
/// while preserving relative driver enumeration order.
pub fn prioritize_devices(devices: Vec<String>) -> Vec<String> {
    let mut virtual_cables = Vec::new();
    let mut standard = Vec::new();

    for raw in devices {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let name = trimmed.to_string();
        if virtual_cables.contains(&name) || standard.contains(&name) {
            continue;
        }
        if is_virtual_audio_cable(&name) {
            virtual_cables.push(name);
        } else {
            standard.push(name);
        }
    }

    virtual_cables.extend(standard);
    virtual_cables
}

#[cfg(windows)]
mod platform {
    use std::ptr::{addr_of, null_mut};
    use std::sync::atomic::{fence, Ordering};
    use windows::core::PSTR;
    use windows::Win32::Media::Audio::{
        waveOutClose, waveOutGetDevCapsW, waveOutGetNumDevs, waveOutOpen, waveOutPrepareHeader,
        waveOutReset, waveOutUnprepareHeader, waveOutWrite, CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX,
        WAVEHDR, WAVEOUTCAPSW, WAVE_FORMAT_PCM, WAVE_MAPPER, WHDR_DONE,
    };

    use super::{prioritize_devices, RING_SLOTS, SLOT_CAPACITY_BYTES};

    const MMSYSERR_NOERROR: u32 = 0;

    fn decode_wide_name(raw: &[u16]) -> String {
        let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        String::from_utf16_lossy(&raw[..len]).trim().to_string()
    }

    fn raw_windows_devices() -> Vec<(u32, String)> {
        // SAFETY: `waveOutGetNumDevs` takes no pointers and returns the count of
        // installed waveform-audio output devices from WinMM.
        let count = unsafe { waveOutGetNumDevs() };
        let mut out = Vec::with_capacity(count as usize);
        let caps_size = std::mem::size_of::<WAVEOUTCAPSW>() as u32;

        for idx in 0..count {
            let mut caps = WAVEOUTCAPSW::default();
            // SAFETY: `caps` is a valid, zero-initialized `WAVEOUTCAPSW` buffer of size `caps_size`.
            let res = unsafe { waveOutGetDevCapsW(idx as usize, &mut caps, caps_size) };
            if res == MMSYSERR_NOERROR {
                // Copy `szPname` out of the `#[repr(C, packed(1))]` struct by value
                // to avoid creating an unaligned slice reference.
                let raw_name = caps.szPname;
                let name = decode_wide_name(&raw_name);
                if !name.is_empty() {
                    out.push((idx, name));
                }
            }
        }
        out
    }

    /// Enumerates active Windows audio playback devices, prioritizing virtual
    /// audio cables (e.g. `"CABLE Input"`) at the front of the list.
    pub fn list_output_devices() -> Vec<String> {
        let names = raw_windows_devices()
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        prioritize_devices(names)
    }

    struct AudioSlot {
        hdr: Box<WAVEHDR>,
        data: Box<[u8]>,
        prepared: bool,
        in_flight: bool,
    }

    impl AudioSlot {
        fn new(capacity: usize) -> Self {
            Self {
                hdr: Box::new(WAVEHDR::default()),
                data: vec![0u8; capacity].into_boxed_slice(),
                prepared: false,
                in_flight: false,
            }
        }

        fn is_done(&self) -> bool {
            if !self.in_flight {
                return true;
            }
            fence(Ordering::Acquire);
            // SAFETY: `self.hdr` points to a valid heap-allocated `WAVEHDR`.
            // `read_unaligned` is required because `WAVEHDR` is `#[repr(C, packed(1))]`.
            let flags = unsafe { addr_of!(self.hdr.dwFlags).read_unaligned() };
            (flags & WHDR_DONE) != 0
        }
    }

    /// WinMM `waveOut` player with pre-allocated, pre-prepared ring buffers.
    pub struct WaveOutPlayer {
        hwo: HWAVEOUT,
        slots: Vec<AudioSlot>,
        cursor: usize,
        sample_rate: u32,
        device_name: String,
    }

    impl WaveOutPlayer {
        /// Opens a Windows playback device (`"default"` uses `WAVE_MAPPER`, any
        /// other string matches a device name returned by [`list_output_devices`]),
        /// preparing all [`RING_SLOTS`] `WAVEHDR` buffers once up front.
        pub fn open(device: &str, sample_rate: u32) -> Result<Self, String> {
            let rate = if sample_rate == 0 {
                48_000
            } else {
                sample_rate
            };
            let device_id = if device.eq_ignore_ascii_case("default") {
                WAVE_MAPPER
            } else {
                raw_windows_devices()
                    .into_iter()
                    .find(|(_, name)| name == device)
                    .map(|(id, _)| id)
                    .ok_or_else(|| format!("audio output device not found: {device}"))?
            };

            let wfx = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };

            let mut hwo = HWAVEOUT::default();
            // SAFETY: `hwo` and `wfx` are valid stack-allocated structs that live for
            // the duration of `waveOutOpen`; `CALLBACK_NULL` indicates polling via
            // `WAVEHDR.dwFlags & WHDR_DONE` without callbacks.
            let open_res =
                unsafe { waveOutOpen(Some(&mut hwo), device_id, &wfx, None, None, CALLBACK_NULL) };
            if open_res != MMSYSERR_NOERROR || hwo.is_invalid() {
                return Err(format!(
                    "waveOutOpen failed for '{device}' at {rate} Hz (code {open_res})"
                ));
            }

            let mut player = Self {
                hwo,
                slots: Vec::with_capacity(RING_SLOTS),
                cursor: 0,
                sample_rate: rate,
                device_name: device.to_string(),
            };

            let hdr_size = std::mem::size_of::<WAVEHDR>() as u32;
            for _ in 0..RING_SLOTS {
                let mut slot = AudioSlot::new(SLOT_CAPACITY_BYTES);
                slot.hdr.lpData = PSTR(slot.data.as_mut_ptr());
                slot.hdr.dwBufferLength = SLOT_CAPACITY_BYTES as u32;
                slot.hdr.dwBytesRecorded = 0;
                slot.hdr.dwUser = 0;
                slot.hdr.dwFlags = 0;
                slot.hdr.dwLoops = 0;
                slot.hdr.lpNext = null_mut();
                slot.hdr.reserved = 0;

                let hdr_ptr: *mut WAVEHDR = &mut *slot.hdr;
                // SAFETY: `player.hwo` is an open WinMM output handle; `hdr_ptr` and its
                // `lpData` point to stable boxed heap allocations of `SLOT_CAPACITY_BYTES`
                // that remain pinned at the same addresses until `close()`/`Drop` unprepares
                // them via `waveOutUnprepareHeader`.
                let prep_res = unsafe { waveOutPrepareHeader(player.hwo, hdr_ptr, hdr_size) };
                if prep_res != MMSYSERR_NOERROR {
                    player.close();
                    return Err(format!("waveOutPrepareHeader failed (code {prep_res})"));
                }
                slot.prepared = true;
                player.slots.push(slot);
            }

            Ok(player)
        }

        pub fn sample_rate(&self) -> u32 {
            self.sample_rate
        }

        pub fn device_name(&self) -> &str {
            &self.device_name
        }

        /// Stops playback, unprepares all pre-prepared `WAVEHDR` buffers once, and closes `hwo`.
        pub fn close(&mut self) {
            if !self.hwo.is_invalid() {
                // SAFETY: `self.hwo` is an open WinMM output handle; `waveOutReset` stops
                // playback and marks all queued headers `WHDR_DONE` so they can be
                // safely unprepared before freeing `slots`.
                unsafe {
                    let _ = waveOutReset(self.hwo);
                }

                let hdr_size = std::mem::size_of::<WAVEHDR>() as u32;
                for slot in &mut self.slots {
                    if slot.prepared {
                        slot.hdr.dwBufferLength = SLOT_CAPACITY_BYTES as u32;
                        let hdr_ptr: *mut WAVEHDR = &mut *slot.hdr;
                        // SAFETY: `waveOutReset` has completed and `hdr_ptr` was prepared on
                        // `self.hwo` with the full `SLOT_CAPACITY_BYTES` backing buffer.
                        unsafe {
                            let _ = waveOutUnprepareHeader(self.hwo, hdr_ptr, hdr_size);
                        }
                        slot.prepared = false;
                        slot.in_flight = false;
                    }
                }

                // SAFETY: All prepared headers have been reset and unprepared; closing `self.hwo`
                // releases the WinMM device handle exactly once.
                unsafe {
                    let _ = waveOutClose(self.hwo);
                }
                self.hwo = HWAVEOUT::default();
            }
        }

        /// Writes 16-bit mono PCM bytes to the WinMM output ring without allocating or
        /// re-preparing `WAVEHDR` buffers.
        pub fn write_pcm(&mut self, pcm: &[u8]) -> Result<(), String> {
            let aligned_len = pcm.len() & !1;
            if aligned_len == 0 {
                return Ok(());
            }

            for chunk in pcm[..aligned_len].chunks(SLOT_CAPACITY_BYTES) {
                self.write_chunk(chunk)?;
            }
            Ok(())
        }

        fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), String> {
            let slot = &mut self.slots[self.cursor];
            if slot.in_flight && !slot.is_done() {
                // Brief bounded wait (up to 4 ms) so jitter bursts don't immediately
                // drop frames, while ensuring the audio socket reader never stalls.
                let mut ready = false;
                for _ in 0..4 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    if slot.is_done() {
                        ready = true;
                        break;
                    }
                }
                if !ready {
                    tracing::debug!("audio_out ring full; dropping {} byte chunk", chunk.len());
                    return Ok(());
                }
            }

            slot.data[..chunk.len()].copy_from_slice(chunk);
            slot.hdr.dwBufferLength = chunk.len() as u32;
            // Clear WHDR_DONE while keeping WHDR_PREPARED intact across reuses.
            // SAFETY: `slot.hdr` is a valid heap-allocated `WAVEHDR` not currently owned by
            // WinMM (`!in_flight || WHDR_DONE`), and `read_unaligned`/`write_unaligned` handle
            // `#[repr(C, packed(1))]` safely.
            unsafe {
                let flags_ptr = std::ptr::addr_of_mut!(slot.hdr.dwFlags);
                let flags = flags_ptr.read_unaligned() & !WHDR_DONE;
                flags_ptr.write_unaligned(flags);
            }

            let hdr_size = std::mem::size_of::<WAVEHDR>() as u32;
            let hdr_ptr: *mut WAVEHDR = &mut *slot.hdr;
            // SAFETY: `self.hwo` is open; `hdr_ptr` was prepared once in `open()` for
            // `SLOT_CAPACITY_BYTES` and `chunk.len() <= SLOT_CAPACITY_BYTES`. WinMM retains
            // read access until `WHDR_DONE` is observed or `waveOutReset` completes in `close()`.
            let write_res = unsafe { waveOutWrite(self.hwo, hdr_ptr, hdr_size) };
            if write_res != MMSYSERR_NOERROR {
                slot.in_flight = false;
                return Err(format!("waveOutWrite failed (code {write_res})"));
            }
            slot.in_flight = true;

            self.cursor = (self.cursor + 1) % self.slots.len();
            Ok(())
        }
    }

    impl Drop for WaveOutPlayer {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(not(windows))]
mod platform {
    /// Non-Windows stub: returns no Windows playback devices.
    pub fn list_output_devices() -> Vec<String> {
        Vec::new()
    }

    /// Non-Windows stub for `WaveOutPlayer`.
    pub struct WaveOutPlayer {
        sample_rate: u32,
        device_name: String,
    }

    impl WaveOutPlayer {
        pub fn open(device: &str, sample_rate: u32) -> Result<Self, String> {
            let _ = (device, sample_rate);
            Err("Windows waveOut audio playback is only supported on Windows".into())
        }

        pub fn sample_rate(&self) -> u32 {
            self.sample_rate
        }

        pub fn device_name(&self) -> &str {
            &self.device_name
        }

        pub fn write_pcm(&mut self, _pcm: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }
}

pub use platform::{list_output_devices, WaveOutPlayer};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_audio_cable_detection_matches_vb_cable_and_similar() {
        assert!(is_virtual_audio_cable(
            "CABLE Input (VB-Audio Virtual Cable)"
        ));
        assert!(is_virtual_audio_cable("VB-Audio Point"));
        assert!(is_virtual_audio_cable("Line 1 (Virtual Audio Cable)"));
        assert!(is_virtual_audio_cable(
            "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)"
        ));
        assert!(!is_virtual_audio_cable("Speakers (Realtek(R) Audio)"));
        assert!(!is_virtual_audio_cable("Headphones (USB Audio)"));
        assert!(is_virtual_audio_cable("VB-CABLE"));
        assert!(!is_virtual_audio_cable("USB Audio Device"));
    }

    #[test]
    fn sync_estimator_constant_offset_stays_constant() {
        let mut est = SyncEstimator::new();
        assert_eq!(est.offset_ms(), None);
        // Audio pts trails video pts by a constant 40 ms (audio behind).
        let mut video = 1_000_000_i64;
        for _ in 0..32 {
            let audio = video - 40_000;
            est.push(video, audio);
            video += 21_000;
        }
        assert_eq!(est.offset_ms(), Some(40));
    }

    #[test]
    fn sync_estimator_sign_convention_is_consistent() {
        // Positive: audio behind video (video pts ahead of audio pts).
        let mut behind = SyncEstimator::new();
        behind.push(1_025_000, 1_000_000);
        assert_eq!(behind.offset_ms(), Some(25));
        // Negative: audio ahead of video.
        let mut ahead = SyncEstimator::new();
        ahead.push(975_000, 1_000_000);
        assert_eq!(ahead.offset_ms(), Some(-25));
        // Zero: identical timestamps.
        let mut synced = SyncEstimator::new();
        synced.push(1_000_000, 1_000_000);
        assert_eq!(synced.offset_ms(), Some(0));
    }

    #[test]
    fn sync_estimator_follows_drift() {
        let mut est = SyncEstimator::new();
        let mut halfway = 0_i32;
        let mut last = 0_i32;
        // Lag grows 1 ms per pair, reaching ~199 ms behind.
        for i in 0..200_i64 {
            let video = i * 21_000;
            let audio = video - i * 1_000;
            last = est.push(video, audio);
            if i == 99 {
                halfway = last;
            }
        }
        // EMA tracks the ramp: still growing at the end, near the true lag
        // (steady-state EMA lag on a 1 ms/step ramp is only a few ms).
        assert!(last > halfway, "offset should grow: {halfway} -> {last}");
        assert!(
            (170..=210).contains(&last),
            "drift end near 192 ms, got {last}"
        );
        assert_eq!(est.offset_ms(), Some(last));
    }

    #[test]
    fn sync_estimator_clamps_extreme_samples() {
        let mut est = SyncEstimator::new();
        let ms = est.push(10_000_000, 0);
        assert_eq!(ms, 1_000);
        est.reset();
        assert_eq!(est.offset_ms(), None);
        assert_eq!(est.push(0, 10_000_000), -1_000);
    }

    #[test]
    fn prioritize_devices_places_virtual_cables_first_and_dedups() {
        let input = vec![
            "Speakers (Realtek(R) Audio)".to_string(),
            "  ".to_string(),
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            "Speakers (Realtek(R) Audio)".to_string(),
            "Headphones (Sony)".to_string(),
            "VoiceMeeter Input".to_string(),
        ];
        let prioritized = prioritize_devices(input);
        assert_eq!(
            prioritized,
            vec![
                "CABLE Input (VB-Audio Virtual Cable)",
                "VoiceMeeter Input",
                "Speakers (Realtek(R) Audio)",
                "Headphones (Sony)",
            ]
        );
    }

    #[test]
    fn normalize_output_device_treats_monitor_only_and_empty_as_none() {
        assert_eq!(normalize_output_device(None), None);
        assert_eq!(normalize_output_device(Some("")), None);
        assert_eq!(normalize_output_device(Some("   ")), None);
        assert_eq!(normalize_output_device(Some("monitor_only")), None);
        assert_eq!(
            normalize_output_device(Some("default")),
            Some("default".into())
        );
        assert_eq!(
            normalize_output_device(Some(" CABLE Input (VB-Audio) ")),
            Some("CABLE Input (VB-Audio)".into())
        );
    }

    #[test]
    fn list_output_devices_enumerates_without_panicking() {
        let devices = list_output_devices();
        // On Windows CI / dev machines with or without audio hardware, this must succeed safely.
        for dev in &devices {
            assert!(!dev.trim().is_empty());
        }
    }

    #[test]
    fn opening_nonexistent_device_returns_clean_error() {
        let res = WaveOutPlayer::open("__NonExistent_PhoneCam_Audio_Device__", 48_000);
        assert!(res.is_err());
    }
}
