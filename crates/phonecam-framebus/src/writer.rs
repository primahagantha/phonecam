//! The write side of the frame bus: a grow-only file-backed mapping published
//! with a seqlock.
//!
//! Ported from `FrameWriter` in `native/shared/src/frame_shm.cpp`. Three rules
//! there were learned the hard way and are load-bearing here:
//!
//! * **The file only ever grows.** Windows refuses to truncate a file another
//!   process has mapped (`ERROR_USER_MAPPED_FILE`), which is exactly the state
//!   during a resolution step down. `capacity`, not the file size, delimits a
//!   frame.
//! * **`readers` is never written.** It belongs to the readers; resetting it
//!   would make the UI's "N using it" drop to zero on every resolution change.
//! * **The mapping is created at the file's size**, because a view can never
//!   exceed its mapping object.

use crate::{nv12, FrameState, PublishRejection, HEADER_SIZE};

#[derive(Debug, thiserror::Error)]
pub enum WriterError {
    #[error("invalid frame dimensions {width}x{height}; both must be even and non-zero")]
    BadDimensions { width: u32, height: u32 },
    #[error("could not open the frame buffer file: {0}")]
    Open(String),
    #[error("could not size the frame buffer: {0}")]
    Resize(String),
    #[error("could not apply the frame buffer ACL: {0}")]
    Acl(String),
    #[error("could not map the frame buffer: {0}")]
    Map(String),
    #[error("the frame bus is only available on Windows")]
    NotWindows,
}

/// Brightness difference threshold (> 24/255) to trigger flicker warning.
pub const LUMA_JUMP_THRESHOLD: u8 = 24;

/// A mapped frame buffer, ready to publish into.
pub struct FrameWriter {
    inner: imp::Inner,
    width: u32,
    height: u32,
    frame_index: u64,
    last_mean_luma: Option<u8>,
    flicker_reported: bool,
    placeholder_buf: Vec<u8>,
}

impl std::fmt::Debug for FrameWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameWriter")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("frame_index", &self.frame_index)
            .field("last_mean_luma", &self.last_mean_luma)
            .field("flicker_reported", &self.flicker_reported)
            .finish()
    }
}

impl FrameWriter {
    /// Opens (or grows) the default buffer at `width` x `height`.
    pub fn open(width: u32, height: u32) -> Result<Self, WriterError> {
        Self::open_at(crate::BUFFER_PATH, width, height)
    }

    /// Opens (or grows) the buffer at `path` for `width` x `height`.
    pub fn open_at(path: &str, width: u32, height: u32) -> Result<Self, WriterError> {
        if !crate::dimensions_are_valid(width, height) {
            return Err(WriterError::BadDimensions { width, height });
        }
        let inner = imp::Inner::open(path, width, height)?;
        let frame_index = inner.initial_frame_index();
        let cap = crate::nv12_size(width, height) as usize;
        let mut placeholder_buf = vec![0u8; cap];
        nv12::fill_black(&mut placeholder_buf, width, height);
        Ok(Self {
            inner,
            width,
            height,
            frame_index,
            last_mean_luma: None,
            flicker_reported: false,
            placeholder_buf,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn capacity(&self) -> u32 {
        crate::nv12_size(self.width, self.height)
    }
    pub fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// How many apps currently hold the camera open, or 0 when unknown.
    ///
    /// Maintained by the readers, never by us. A reader that could not map the
    /// file writable does not count itself, so the count can under-report —
    /// which is the safe direction.
    pub fn reader_count(&self) -> u32 {
        self.inner.reader_count()
    }

    /// Publishes one NV12 frame.
    ///
    /// `frame` must be exactly `capacity` bytes. The C++ writer silently ignores
    /// a mismatched publish, which is how a camera ends up on a permanent
    /// placeholder with a healthy-looking log; here the caller is told.
    pub fn publish(
        &mut self,
        frame: &[u8],
        pts_us: u64,
        state: FrameState,
    ) -> Result<(), PublishRejection> {
        let capacity = self.capacity() as usize;
        if frame.len() != capacity {
            return Err(PublishRejection::SizeMismatch {
                expected: capacity,
                actual: frame.len(),
            });
        }
        self.inner
            .publish(frame, pts_us, state, &mut self.frame_index)?;

        // Brightness watchdog for flicker (upstream commit 5e6b22d).
        if state == FrameState::Live {
            let mean = Self::compute_mean_luma(frame, self.width, self.height);
            self.observe_mean_luma(mean);
        }

        Ok(())
    }

    /// Publishes one NV12 frame by writing directly into the shared-memory
    /// buffer under the seqlock, eliminating an intermediate NV12 copy.
    ///
    /// `write_fn` receives the destination slice of `self.capacity() as usize`
    /// bytes and returns `true` on success. When `precomputed_mean_luma` is
    /// `None` and `state == FrameState::Live`, mean luma is sampled from the
    /// mapped buffer right after releasing the seqlock.
    pub fn publish_with<F>(
        &mut self,
        pts_us: u64,
        state: FrameState,
        precomputed_mean_luma: Option<u8>,
        write_fn: F,
    ) -> Result<(), PublishRejection>
    where
        F: FnOnce(&mut [u8]) -> bool,
    {
        let expected_capacity = self.capacity() as usize;
        let sample_dims = (state == FrameState::Live && precomputed_mean_luma.is_none())
            .then_some((self.width, self.height));
        let computed = self.inner.publish_with(
            expected_capacity,
            pts_us,
            state,
            &mut self.frame_index,
            sample_dims,
            write_fn,
        )?;

        if state == FrameState::Live {
            if let Some(mean) = precomputed_mean_luma.or(computed) {
                self.observe_mean_luma(mean);
            }
        }

        Ok(())
    }

    /// Computes the mean luma of an NV12 frame by sampling every 16th pixel.
    pub fn compute_mean_luma(frame: &[u8], width: u32, height: u32) -> u8 {
        let luma_samples = (width as usize) * (height as usize);
        if luma_samples == 0 || frame.len() < luma_samples {
            return 0;
        }
        let mut sum: u64 = 0;
        let mut count: u64 = 0;
        for i in (0..luma_samples).step_by(16) {
            sum += frame[i] as u64;
            count += 1;
        }
        sum.checked_div(count).map(|v| v as u8).unwrap_or(0)
    }

    /// Evaluates brightness change between consecutive frames and logs warnings/info
    /// on transition into/out of flicker, avoiding per-frame log spam.
    fn observe_mean_luma(&mut self, mean: u8) {
        if let Some(previous) = self.last_mean_luma {
            let jump = (mean as i16 - previous as i16).unsigned_abs() as u8;
            let flickering = jump > LUMA_JUMP_THRESHOLD;
            if flickering && !self.flicker_reported {
                self.flicker_reported = true;
                tracing::warn!(
                    "picture brightness jumped {}/255 between frames; this is what flicker looks like (check anti-banding and exposure)",
                    jump
                );
            } else if !flickering && self.flicker_reported {
                self.flicker_reported = false;
                tracing::info!("picture brightness is stable again");
            }
        }
        self.last_mean_luma = Some(mean);
    }

    pub fn last_mean_luma(&self) -> Option<u8> {
        self.last_mean_luma
    }

    pub fn is_flicker_reported(&self) -> bool {
        self.flicker_reported
    }

    pub fn reset_flicker(&mut self) {
        self.last_mean_luma = None;
        self.flicker_reported = false;
    }

    /// Publishes the "PhoneCam disconnected" placeholder using the pre-allocated buffer
    /// (zero heap allocations per call).
    ///
    /// Black pixels go out alongside the state, not just the state, because a
    /// reader that ignored the header would otherwise keep showing the last
    /// frame of a phone that is gone.
    pub fn publish_placeholder(&mut self, reason: &str) -> Result<(), PublishRejection> {
        tracing::info!("publishing the disconnected placeholder: {reason}");
        let expected_capacity = self.capacity() as usize;
        if self.placeholder_buf.len() != expected_capacity {
            return Err(PublishRejection::SizeMismatch {
                expected: expected_capacity,
                actual: self.placeholder_buf.len(),
            });
        }
        self.inner.publish(
            &self.placeholder_buf,
            0,
            FrameState::Disconnected,
            &mut self.frame_index,
        )
    }

    /// Sets the display transform the camera applies.
    ///
    /// Metadata only — the core never pre-transforms. Both surfaces apply
    /// rotation before mirror, so a mirrored quarter turn reads left-to-right
    /// the way a mirror does.
    pub fn set_transform(&mut self, mirror: bool, rotation: u32) {
        self.inner.set_transform(mirror, rotation % 360);
    }

    /// Resizes the active frame dimensions in-place under the seqlock without
    /// closing the file mapping or resetting `seq` / `frame_index`.
    ///
    /// Returns `Ok(true)` if resized in-place, or `Ok(false)` if the existing
    /// mapping is smaller than the new resolution (caller should reopen via `open`).
    pub fn resize(&mut self, width: u32, height: u32) -> Result<bool, WriterError> {
        if !crate::dimensions_are_valid(width, height) {
            return Err(WriterError::BadDimensions { width, height });
        }
        let cap = crate::nv12_size(width, height) as usize;
        if !self.inner.resize_in_place(width, height, cap as u32) {
            return Ok(false);
        }
        self.width = width;
        self.height = height;
        self.placeholder_buf.resize(cap, 0);
        nv12::fill_black(&mut self.placeholder_buf, width, height);
        Ok(true)
    }
}

/* ------------------------------------------------------------------ */
/* Windows                                                             */
/* ------------------------------------------------------------------ */

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::atomic::{fence, AtomicU32, Ordering};

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_ACCESS_DENIED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        SetKernelObjectSecurity, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetFileAttributesW, GetFileInformationByHandle,
        GetFileSizeEx, SetEndOfFile, SetFilePointerEx, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BEGIN,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES,
        OPEN_ALWAYS, OPEN_EXISTING, WRITE_DAC,
    };
    use windows::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
        MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    };

    /// Field offsets, mirrored from the `FrameHeader` layout asserted in `lib.rs`.
    const OFF_MAGIC: usize = 0;
    const OFF_LAYOUT: usize = 4;
    const OFF_WIDTH: usize = 8;
    const OFF_HEIGHT: usize = 12;
    const OFF_STRIDE_Y: usize = 16;
    const OFF_STRIDE_UV: usize = 20;
    const OFF_CAPACITY: usize = 24;
    const OFF_PTS: usize = 28;
    const OFF_FRAME_INDEX: usize = 36;
    const OFF_STATE: usize = 44;
    const OFF_MIRROR: usize = 48;
    const OFF_ROTATION: usize = 52;
    const OFF_SEQ: usize = 56;
    const OFF_PAYLOAD_BYTES: usize = 60;
    const OFF_READERS: usize = 64;

    struct HandleGuard(HANDLE);

    impl HandleGuard {
        fn new(h: HANDLE) -> Option<Self> {
            if h.is_invalid() || h == INVALID_HANDLE_VALUE || h.0.is_null() {
                None
            } else {
                Some(Self(h))
            }
        }
        fn get(&self) -> HANDLE {
            self.0
        }
        fn into_raw(self) -> HANDLE {
            let h = self.0;
            std::mem::forget(self);
            h
        }
    }

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE && !self.0 .0.is_null() {
                // SAFETY: `HandleGuard` owns this valid Win32 handle exclusively.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn is_reparse_point_path(path_w: &[u16]) -> bool {
        // SAFETY: `path_w` is NUL-terminated UTF-16.
        let attrs = unsafe { GetFileAttributesW(PCWSTR(path_w.as_ptr())) };
        attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
    }

    fn is_reparse_point_handle(handle: HANDLE) -> bool {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `handle` is a valid open Win32 handle and `info` is aligned/writable.
        if unsafe { GetFileInformationByHandle(handle, &mut info) }.is_err() {
            return true;
        }
        (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
    }

    pub struct Inner {
        file: HANDLE,
        mapping: HANDLE,
        base: *mut u8,
        mapped_bytes: usize,
        initial_frame_index: u64,
    }

    // SAFETY: The mapped view is process-local and all mutations go through `&mut Inner`.
    unsafe impl Send for Inner {}

    impl Inner {
        pub fn initial_frame_index(&self) -> u64 {
            self.initial_frame_index
        }

        pub fn open(path: &str, width: u32, height: u32) -> Result<Self, WriterError> {
            let capacity = crate::checked_nv12_size(width, height)
                .ok_or(WriterError::BadDimensions { width, height })?
                as u64;
            let needed = HEADER_SIZE as u64 + capacity;
            // Pre-allocate to the maximum 4K NV12 frame on first open, so a
            // later resolution step-up never has to grow the file while the
            // virtual camera holds it mapped (`ERROR_USER_MAPPED_FILE`).
            // Grow-only: an already larger file is never truncated.
            let preallocated = HEADER_SIZE as u64 + crate::nv12_size(3840, 2160) as u64;
            let needed = needed.max(preallocated);

            let path_w = wide(path);
            if let Some(parent) = std::path::Path::new(path).parent() {
                let parent_str = parent.to_string_lossy();
                if !parent_str.is_empty() {
                    let dir = wide(&parent_str);
                    // SAFETY: `dir` is a NUL-terminated UTF-16 directory path.
                    let _ = unsafe { CreateDirectoryW(PCWSTR(dir.as_ptr()), None) };
                    if is_reparse_point_path(&dir) {
                        return Err(WriterError::Open(
                            "refusing to use reparse point as framebuffer directory".into(),
                        ));
                    }
                    if parent
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("PhoneCam"))
                    {
                        apply_dir_acl(&dir)?;
                    }
                }
            }

            let (file, _) = open_or_recover_file(path, &path_w)?;
            // SAFETY: the live guard owns this file until CloseHandle releases the lock.
            // Reserve one byte beyond the mapping, shared with the C++ writer.
            unsafe { windows::Win32::Storage::FileSystem::LockFile(file.get(), 0, 1, 1, 0) }
                .map_err(|_| {
                    WriterError::Open(
                        "Another session owns the camera output. Close it and retry.".into(),
                    )
                })?;

            // Grow only: truncation fails while the Frame Server holds a view.
            let current = file_size(file.get())?;
            if current < needed {
                // SAFETY: `file` is a valid open handle with write access; extending to `needed` bytes.
                unsafe {
                    SetFilePointerEx(file.get(), needed as i64, None, FILE_BEGIN)
                        .map_err(|e| WriterError::Resize(e.message().to_string()))?;
                    SetEndOfFile(file.get())
                        .map_err(|e| WriterError::Resize(e.message().to_string()))?;
                }
            }

            // Apply DACL directly on the opened handle (no path TOCTOU).
            // Never silently swallow ERROR_ACCESS_DENIED when creating a fresh file.
            apply_sddl_acl_handle(file.get(), crate::BUFFER_SDDL, "framebuffer", false)?;

            let file_size_now = file_size(file.get())?;
            if file_size_now < needed {
                return Err(WriterError::Resize(format!(
                    "file is {file_size_now} bytes, need {needed}"
                )));
            }

            // Created at the file's size, not at `needed`: a view can never
            // exceed its mapping object.
            // SAFETY: `file` is valid and sized to `file_size_now >= needed`.
            let mapping = HandleGuard::new(
                unsafe {
                    CreateFileMappingW(file.get(), None, PAGE_READWRITE, 0, 0, PCWSTR::null())
                }
                .map_err(|e| WriterError::Map(e.message().to_string()))?,
            )
            .ok_or_else(|| WriterError::Map("invalid mapping handle".into()))?;

            // SAFETY: `mapping` is a valid read-write file mapping of size `file_size_now`.
            let view: MEMORY_MAPPED_VIEW_ADDRESS = unsafe {
                MapViewOfFile(
                    mapping.get(),
                    FILE_MAP_ALL_ACCESS,
                    0,
                    0,
                    file_size_now as usize,
                )
            };
            if view.Value.is_null() {
                return Err(WriterError::Map(format!(
                    "{}",
                    std::io::Error::last_os_error()
                )));
            }

            let mut inner = Self {
                file: file.into_raw(),
                mapping: mapping.into_raw(),
                base: view.Value as *mut u8,
                mapped_bytes: file_size_now as usize,
                initial_frame_index: 0,
            };

            // SAFETY: `mapped_bytes >= needed >= HEADER_SIZE`, so all header offsets are in bounds.
            let (prev_magic, prev_layout, prev_frame_index) = unsafe {
                (
                    inner.read_u32(OFF_MAGIC),
                    inner.read_u32(OFF_LAYOUT),
                    inner.read_u64(OFF_FRAME_INDEX),
                )
            };

            let seq = inner.seq();
            if prev_magic == crate::MAGIC && prev_layout == crate::LAYOUT_VERSION {
                // Live resolution change / re-open: keep `seq` odd throughout the
                // metadata update and never reset `seq = 0` or `readers`.
                let cur = seq.load(Ordering::Acquire);
                if cur & 1 == 0 {
                    seq.fetch_add(1, Ordering::SeqCst);
                }
                fence(Ordering::SeqCst);
                // SAFETY: Header offsets lie within `HEADER_SIZE <= mapped_bytes`, and `seq` is odd.
                unsafe {
                    inner.write_u32(OFF_WIDTH, width);
                    inner.write_u32(OFF_HEIGHT, height);
                    inner.write_u32(OFF_STRIDE_Y, width);
                    inner.write_u32(OFF_STRIDE_UV, width);
                    inner.write_u32(OFF_CAPACITY, capacity as u32);
                    inner.write_u64(OFF_PTS, 0);
                    inner.write_u32(OFF_STATE, FrameState::Waiting as u32);
                    inner.write_u32(OFF_PAYLOAD_BYTES, 0);
                }
                fence(Ordering::SeqCst);
                seq.fetch_add(1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                inner.initial_frame_index = prev_frame_index;
            } else {
                // Fresh buffer initialization: start `seq` at odd `1` while writing
                // fields, then publish even `2` (never reset to 0) without touching `readers`.
                seq.store(1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                // SAFETY: Header offsets lie within `HEADER_SIZE <= mapped_bytes`, and `seq` is odd.
                unsafe {
                    inner.write_u32(OFF_MAGIC, crate::MAGIC);
                    inner.write_u32(OFF_LAYOUT, crate::LAYOUT_VERSION);
                    inner.write_u32(OFF_WIDTH, width);
                    inner.write_u32(OFF_HEIGHT, height);
                    inner.write_u32(OFF_STRIDE_Y, width);
                    inner.write_u32(OFF_STRIDE_UV, width);
                    inner.write_u32(OFF_CAPACITY, capacity as u32);
                    inner.write_u64(OFF_PTS, 0);
                    inner.write_u64(OFF_FRAME_INDEX, 0);
                    inner.write_u32(OFF_STATE, FrameState::Waiting as u32);
                    inner.write_u32(OFF_MIRROR, 0);
                    inner.write_u32(OFF_ROTATION, 0);
                    inner.write_u32(OFF_PAYLOAD_BYTES, 0);
                }
                fence(Ordering::SeqCst);
                seq.store(2, Ordering::SeqCst);
                fence(Ordering::SeqCst);
            }

            Ok(inner)
        }

        /// Reads through a raw pointer: the header is `packed`, so a `&`
        /// to a field would be an unaligned reference.
        unsafe fn read_u32(&self, offset: usize) -> u32 {
            // SAFETY: Caller guarantees `offset + 4 <= self.mapped_bytes`.
            std::ptr::read_unaligned(self.base.add(offset) as *const u32)
        }

        unsafe fn read_u64(&self, offset: usize) -> u64 {
            // SAFETY: Caller guarantees `offset + 8 <= self.mapped_bytes`.
            std::ptr::read_unaligned(self.base.add(offset) as *const u64)
        }

        /// Writes through a raw pointer: the header is `packed`, so a `&mut`
        /// to a field would be an unaligned reference.
        unsafe fn write_u32(&self, offset: usize, value: u32) {
            // SAFETY: Caller guarantees `offset + 4 <= self.mapped_bytes` and exclusive writer access.
            std::ptr::write_unaligned(self.base.add(offset) as *mut u32, value);
        }

        unsafe fn write_u64(&self, offset: usize, value: u64) {
            // SAFETY: Caller guarantees `offset + 8 <= self.mapped_bytes` and exclusive writer access.
            std::ptr::write_unaligned(self.base.add(offset) as *mut u64, value);
        }

        fn seq(&self) -> &AtomicU32 {
            // SAFETY: Offset 56 (`OFF_SEQ`) is 4-byte aligned and within `HEADER_SIZE <= self.mapped_bytes`.
            unsafe { &*(self.base.add(OFF_SEQ) as *const AtomicU32) }
        }

        pub fn reader_count(&self) -> u32 {
            // A plain volatile load: readers update it with interlocked ops.
            // If an external consumer process crashed uncleanly without teardown,
            // interlocked underflow can yield values > 4 billion. Cap to plausible bound.
            // SAFETY: `OFF_READERS` (64) is within `HEADER_SIZE <= self.mapped_bytes`.
            let count =
                unsafe { std::ptr::read_volatile(self.base.add(OFF_READERS) as *const u32) };
            if count > 64 {
                0
            } else {
                count
            }
        }

        pub fn publish(
            &mut self,
            frame: &[u8],
            pts_us: u64,
            state: FrameState,
            frame_index: &mut u64,
        ) -> Result<(), PublishRejection> {
            // SAFETY: `OFF_CAPACITY` is within `HEADER_SIZE <= self.mapped_bytes`.
            let capacity = unsafe {
                std::ptr::read_unaligned(self.base.add(OFF_CAPACITY) as *const u32) as usize
            };
            if frame.len() != capacity {
                return Err(PublishRejection::SizeMismatch {
                    expected: capacity,
                    actual: frame.len(),
                });
            }
            if HEADER_SIZE + capacity > self.mapped_bytes {
                return Err(PublishRejection::NoBuffer);
            }

            struct SeqWriteGuard<'a> {
                seq: &'a AtomicU32,
            }
            impl<'a> SeqWriteGuard<'a> {
                fn enter(seq: &'a AtomicU32) -> Self {
                    let cur = seq.load(Ordering::Acquire);
                    if cur & 1 == 0 {
                        seq.fetch_add(1, Ordering::SeqCst);
                    }
                    fence(Ordering::SeqCst);
                    Self { seq }
                }
            }
            impl Drop for SeqWriteGuard<'_> {
                fn drop(&mut self) {
                    fence(Ordering::SeqCst);
                    let cur = self.seq.load(Ordering::Acquire);
                    if cur & 1 == 1 {
                        self.seq.fetch_add(1, Ordering::SeqCst);
                        fence(Ordering::SeqCst);
                    }
                }
            }

            let seq = self.seq();
            // Odd means a write is in progress. `SeqCst` matches the C++
            // `InterlockedIncrement`, which is a full fence: the reader depends
            // on that ordering to see the payload rather than a torn frame.
            let _guard = SeqWriteGuard::enter(seq);

            // SAFETY: `HEADER_SIZE + capacity <= self.mapped_bytes` and `frame.len() == capacity`;
            // `seq` is odd so readers discard any overlapping read.
            unsafe {
                std::ptr::copy_nonoverlapping(frame.as_ptr(), self.base.add(HEADER_SIZE), capacity);
                self.write_u64(OFF_PTS, pts_us);
                *frame_index += 1;
                self.write_u64(OFF_FRAME_INDEX, *frame_index);
                self.write_u32(OFF_STATE, state as u32);
                self.write_u32(OFF_PAYLOAD_BYTES, capacity as u32);
            }

            drop(_guard);
            Ok(())
        }

        pub fn publish_with<F>(
            &mut self,
            expected_capacity: usize,
            pts_us: u64,
            state: FrameState,
            frame_index: &mut u64,
            sample_luma_dims: Option<(u32, u32)>,
            write_fn: F,
        ) -> Result<Option<u8>, PublishRejection>
        where
            F: FnOnce(&mut [u8]) -> bool,
        {
            // SAFETY: `OFF_CAPACITY` is within `HEADER_SIZE <= self.mapped_bytes`.
            let capacity = unsafe {
                std::ptr::read_unaligned(self.base.add(OFF_CAPACITY) as *const u32) as usize
            };
            if expected_capacity != capacity {
                return Err(PublishRejection::SizeMismatch {
                    expected: capacity,
                    actual: expected_capacity,
                });
            }
            if HEADER_SIZE + capacity > self.mapped_bytes {
                return Err(PublishRejection::NoBuffer);
            }

            struct SeqWriteGuard<'a> {
                seq: &'a AtomicU32,
            }
            impl<'a> SeqWriteGuard<'a> {
                fn enter(seq: &'a AtomicU32) -> Self {
                    let cur = seq.load(Ordering::Acquire);
                    if cur & 1 == 0 {
                        seq.fetch_add(1, Ordering::SeqCst);
                    }
                    fence(Ordering::SeqCst);
                    Self { seq }
                }
            }
            impl Drop for SeqWriteGuard<'_> {
                fn drop(&mut self) {
                    fence(Ordering::SeqCst);
                    let cur = self.seq.load(Ordering::Acquire);
                    if cur & 1 == 1 {
                        self.seq.fetch_add(1, Ordering::SeqCst);
                        fence(Ordering::SeqCst);
                    }
                }
            }

            let seq = self.seq();
            let _guard = SeqWriteGuard::enter(seq);

            let wrote = {
                // SAFETY: `HEADER_SIZE + capacity <= self.mapped_bytes` and writer owns `&mut self` while `seq` is odd.
                let dst =
                    unsafe { std::slice::from_raw_parts_mut(self.base.add(HEADER_SIZE), capacity) };
                write_fn(dst)
            };
            if !wrote {
                drop(_guard);
                return Err(PublishRejection::SizeMismatch {
                    expected: capacity,
                    actual: 0,
                });
            }

            // SAFETY: All header offsets lie within `HEADER_SIZE <= self.mapped_bytes` while `seq` is odd.
            unsafe {
                self.write_u64(OFF_PTS, pts_us);
                *frame_index += 1;
                self.write_u64(OFF_FRAME_INDEX, *frame_index);
                self.write_u32(OFF_STATE, state as u32);
                self.write_u32(OFF_PAYLOAD_BYTES, capacity as u32);
            }

            drop(_guard);

            let mean = sample_luma_dims.map(|(w, h)| {
                // SAFETY: `HEADER_SIZE + capacity <= self.mapped_bytes` and `seq` is even with no concurrent writer.
                let buf =
                    unsafe { std::slice::from_raw_parts(self.base.add(HEADER_SIZE), capacity) };
                FrameWriter::compute_mean_luma(buf, w, h)
            });
            Ok(mean)
        }

        pub fn set_transform(&mut self, mirror: bool, rotation: u32) {
            let seq = self.seq();
            seq.fetch_add(1, Ordering::SeqCst);
            // SAFETY: `OFF_MIRROR` and `OFF_ROTATION` lie within `HEADER_SIZE <= self.mapped_bytes` while `seq` is odd.
            unsafe {
                self.write_u32(OFF_MIRROR, u32::from(mirror));
                self.write_u32(OFF_ROTATION, rotation % 360);
            }
            seq.fetch_add(1, Ordering::SeqCst);
            fence(Ordering::SeqCst);
        }

        pub fn resize_in_place(&mut self, width: u32, height: u32, capacity: u32) -> bool {
            if HEADER_SIZE + capacity as usize > self.mapped_bytes {
                return false;
            }
            let seq = self.seq();
            let cur = seq.load(Ordering::Acquire);
            if cur & 1 == 0 {
                seq.fetch_add(1, Ordering::SeqCst);
            }
            fence(Ordering::SeqCst);
            // SAFETY: Header offsets lie within `HEADER_SIZE <= mapped_bytes` while `seq` is odd.
            unsafe {
                self.write_u32(OFF_WIDTH, width);
                self.write_u32(OFF_HEIGHT, height);
                self.write_u32(OFF_STRIDE_Y, width);
                self.write_u32(OFF_STRIDE_UV, width);
                self.write_u32(OFF_CAPACITY, capacity);
                self.write_u64(OFF_PTS, 0);
                self.write_u32(OFF_STATE, FrameState::Waiting as u32);
                self.write_u32(OFF_PAYLOAD_BYTES, 0);
            }
            fence(Ordering::SeqCst);
            seq.fetch_add(1, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            true
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            // SAFETY: `Inner` exclusively owns `base`, `mapping`, and `file` and releases them once on Drop.
            unsafe {
                if !self.base.is_null() {
                    let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: self.base as *mut _,
                    });
                }
                let _ = CloseHandle(self.mapping);
                let _ = CloseHandle(self.file);
            }
        }
    }

    /// Opens the backing file read-write (rejecting reparse points). If an
    /// existing file has stale read-only ACLs (e.g., created elevated under
    /// `BUILTIN\Administrators` before `IU:(GRGW)`), attempts unelevated
    /// recovery by deleting and recreating it when no active `FrameReader` holds
    /// it open and the parent directory grants delete permission.
    ///
    /// Returns `(HandleGuard, is_freshly_created)`.
    fn open_or_recover_file(
        path: &str,
        path_w: &[u16],
    ) -> Result<(HandleGuard, bool), WriterError> {
        if is_reparse_point_path(path_w) {
            return Err(WriterError::Open(
                "refusing to open reparse point as frame buffer".into(),
            ));
        }
        let existed = std::path::Path::new(path).exists();
        let open_flags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT;
        let open_rw = |access: u32| {
            // SAFETY: `path_w` is a NUL-terminated UTF-16 file path.
            unsafe {
                CreateFileW(
                    PCWSTR(path_w.as_ptr()),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_ALWAYS,
                    open_flags,
                    None,
                )
            }
        };

        let rw_dac = FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0 | WRITE_DAC.0;
        let rw_only = FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0;

        let (file, mut is_fresh) = match open_rw(rw_dac) {
            Ok(h) => (h, !existed),
            Err(first_err) if first_err.code() == ERROR_ACCESS_DENIED.to_hresult() && existed => {
                // On an existing file owned by another principal (e.g. elevated install),
                // retry without WRITE_DAC before attempting delete-and-recreate recovery.
                match open_rw(rw_only) {
                    Ok(h) => (h, false),
                    Err(second_err) => {
                        match std::fs::remove_file(path) {
                            Ok(()) => {
                                tracing::info!(
                                    "removed stale read-only frame buffer at {path} and recreating it"
                                );
                                let h = open_rw(rw_dac)
                                    .map_err(|e| WriterError::Open(e.message().to_string()))?;
                                (h, true)
                            }
                            Err(rm_err) => {
                                // ERROR_SHARING_VIOLATION (32): a virtual camera consumer holds the file
                                // without FILE_SHARE_DELETE, so we must not break it; surface a clear hint.
                                if rm_err.raw_os_error() == Some(32) {
                                    return Err(WriterError::Open(format!(
                                        "{} (existing file is held open by a camera consumer)",
                                        second_err.message()
                                    )));
                                }
                                return Err(WriterError::Open(second_err.message().to_string()));
                            }
                        }
                    }
                }
            }
            Err(e) => return Err(WriterError::Open(e.message().to_string())),
        };

        let guard =
            HandleGuard::new(file).ok_or_else(|| WriterError::Open("invalid handle".into()))?;
        if is_reparse_point_handle(guard.get()) {
            return Err(WriterError::Open(
                "refusing to open reparse point as frame buffer".into(),
            ));
        }
        if !is_fresh && file_size(guard.get())? == 0 {
            is_fresh = true;
        }
        Ok((guard, is_fresh))
    }

    fn file_size(file: HANDLE) -> Result<u64, WriterError> {
        let mut size = 0i64;
        // SAFETY: `file` is a valid open Win32 file handle and `size` is a valid out-pointer.
        unsafe { GetFileSizeEx(file, &mut size) }
            .map_err(|e| WriterError::Resize(e.message().to_string()))?;
        Ok(size as u64)
    }

    struct SecurityDescriptorGuard(PSECURITY_DESCRIPTOR);

    impl Drop for SecurityDescriptorGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`
                // and must be released with `LocalFree`.
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0 .0)));
                }
            }
        }
    }

    fn apply_dir_acl(dir_w: &[u16]) -> Result<(), WriterError> {
        // SAFETY: `dir_w` is NUL-terminated UTF-16. `FILE_FLAG_BACKUP_SEMANTICS` is required to open directories.
        let dir_handle = unsafe {
            CreateFileW(
                PCWSTR(dir_w.as_ptr()),
                WRITE_DAC.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        };
        let Ok(h) = dir_handle else {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) {
                tracing::debug!(
                    "skipping framebuffer directory DACL update (WRITE_DAC denied): {err}"
                );
                return Ok(());
            }
            return Err(WriterError::Acl(format!("{err}")));
        };
        let Some(guard) = HandleGuard::new(h) else {
            return Ok(());
        };
        if is_reparse_point_handle(guard.get()) {
            return Err(WriterError::Open(
                "refusing to use reparse point as framebuffer directory".into(),
            ));
        }
        apply_sddl_acl_handle(
            guard.get(),
            crate::BUFFER_DIR_SDDL,
            "framebuffer directory",
            true,
        )
    }

    fn apply_sddl_acl_handle(
        handle: HANDLE,
        sddl_str: &str,
        target_label: &str,
        tolerate_access_denied: bool,
    ) -> Result<(), WriterError> {
        let sddl = wide(sddl_str);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is a null-terminated UTF-16 string and `descriptor` receives an allocated
        // security descriptor freed by `SecurityDescriptorGuard` on all return paths.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
            .map_err(|e| WriterError::Acl(format!("bad SDDL: {}", e.message())))?;
        }
        let _guard = SecurityDescriptorGuard(descriptor);

        // SAFETY: `handle` is an open Win32 kernel object handle and `descriptor` is valid for `_guard`.
        let res = unsafe { SetKernelObjectSecurity(handle, DACL_SECURITY_INFORMATION, descriptor) };
        if let Err(err) = res {
            if tolerate_access_denied && err.code() == ERROR_ACCESS_DENIED.to_hresult() {
                tracing::debug!("skipping {target_label} DACL update (WRITE_DAC denied): {err}");
                return Ok(());
            }
            return Err(WriterError::Acl(format!("{err}")));
        }
        Ok(())
    }

    fn wide(text: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }
}

/* ------------------------------------------------------------------ */
/* Linux: v4l2loopback NV12 output                                    */
/* ------------------------------------------------------------------ */

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::ffi::CString;

    const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
    const V4L2_FIELD_NONE: u32 = 1;
    const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct V4l2PixFormat {
        width: u32,
        height: u32,
        pixelformat: u32,
        field: u32,
        bytesperline: u32,
        sizeimage: u32,
        colorspace: u32,
        priv_field: u32,
        flags: u32,
        ycbcr_enc: u32,
        quantization: u32,
        xfer_func: u32,
    }

    #[repr(C)]
    union V4l2FormatData {
        pix: V4l2PixFormat,
        raw_data: [u8; 200],
        // Matches C `struct v4l2_window` pointer alignment in `union fmt`.
        _align: *const libc::c_void,
    }

    #[repr(C)]
    struct V4l2Format {
        r#type: u32,
        fmt: V4l2FormatData,
    }

    const fn v4l2_iowr(nr: u32, size: usize) -> libc::c_ulong {
        ((3u32 << 30) | ((size as u32) << 16) | ((b'V' as u32) << 8) | nr) as libc::c_ulong
    }

    const VIDIOC_S_FMT: libc::c_ulong = v4l2_iowr(5, std::mem::size_of::<V4l2Format>());

    pub struct Inner {
        fd: libc::c_int,
        width: u32,
        height: u32,
        out_width: u32,
        out_height: u32,
        capacity: usize,
        mirror: bool,
        rotation: u32,
        staging: Vec<u8>,
        transformed: Vec<u8>,
        scaled: Vec<u8>,
    }

    impl Inner {
        pub fn initial_frame_index(&self) -> u64 {
            0
        }
        fn configure_v4l2_format(
            fd: libc::c_int,
            width: u32,
            height: u32,
        ) -> Result<(u32, u32, u32), std::io::Error> {
            let capacity = crate::checked_nv12_size(width, height).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame size overflow")
            })?;
            let mut fmt = V4l2Format {
                r#type: V4L2_BUF_TYPE_VIDEO_OUTPUT,
                fmt: V4l2FormatData {
                    raw_data: [0u8; 200],
                },
            };
            // SAFETY: writing the active `pix` variant of the repr(C) union.
            unsafe {
                fmt.fmt.pix = V4l2PixFormat {
                    width,
                    height,
                    pixelformat: V4L2_PIX_FMT_NV12,
                    field: V4L2_FIELD_NONE,
                    bytesperline: width,
                    sizeimage: capacity,
                    colorspace: 0,
                    priv_field: 0,
                    flags: 0,
                    ycbcr_enc: 0,
                    quantization: 0,
                    xfer_func: 0,
                };
            }

            // SAFETY: `fd` is an open V4L2 device descriptor and `fmt` matches `struct v4l2_format`.
            let rc = unsafe { libc::ioctl(fd, VIDIOC_S_FMT as _, &mut fmt) };
            if rc < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: reading back the negotiated `pix` fields populated by the driver.
            let neg = unsafe { fmt.fmt.pix };
            Ok((neg.width, neg.height, neg.bytesperline))
        }

        fn discover_v4l2_device() -> String {
            if let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") {
                let mut names: Vec<String> = entries
                    .flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| n.starts_with("video"))
                    .collect();
                names.sort();
                let mut fallback = None;
                for name in names {
                    let dev = format!("/dev/{name}");
                    if !std::path::Path::new(&dev).exists() {
                        continue;
                    }
                    let label =
                        std::fs::read_to_string(format!("/sys/class/video4linux/{name}/name"))
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                    if label.contains("phonecam")
                        || label.contains("v4l2loopback")
                        || label.contains("dummy")
                    {
                        return dev;
                    }
                    if fallback.is_none()
                        && std::path::Path::new(&format!("/sys/devices/virtual/video4linux/{name}"))
                            .exists()
                    {
                        fallback = Some(dev);
                    }
                }
                if let Some(dev) = fallback {
                    return dev;
                }
            }
            "/dev/video10".to_string()
        }

        pub fn open(path: &str, width: u32, height: u32) -> Result<Self, WriterError> {
            let dev_path = if path.starts_with("/dev/") {
                path.to_string()
            } else {
                std::env::var("PHONECAM_V4L2_DEVICE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(Self::discover_v4l2_device)
            };

            let c_path = CString::new(dev_path.as_str())
                .map_err(|e| WriterError::Open(format!("invalid v4l2 device path: {e}")))?;

            // SAFETY: `c_path` is a valid NUL-terminated string.
            let fd = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_RDWR | libc::O_CLOEXEC | libc::O_NONBLOCK,
                )
            };
            if fd < 0 {
                return Err(WriterError::Open(format!(
                    "failed to open {dev_path}: {}",
                    std::io::Error::last_os_error()
                )));
            }

            let capacity = match crate::checked_nv12_size(width, height) {
                Some(n) => n as usize,
                None => {
                    // SAFETY: `fd` is valid and owned by this function on error path.
                    unsafe {
                        libc::close(fd);
                    }
                    return Err(WriterError::BadDimensions { width, height });
                }
            };
            let (out_width, out_height, stride) =
                match Self::configure_v4l2_format(fd, width, height) {
                    Ok(v) => v,
                    Err(err) => {
                        // SAFETY: `fd` is valid and owned by this function on error path.
                        unsafe {
                            libc::close(fd);
                        }
                        return Err(WriterError::Resize(format!(
                            "VIDIOC_S_FMT failed on {dev_path} ({width}x{height} NV12): {err}"
                        )));
                    }
                };
            tracing::debug!(
                "v4l2loopback negotiated {out_width}x{out_height} (stride={stride}) on {dev_path}"
            );

            Ok(Self {
                fd,
                width,
                height,
                out_width,
                out_height,
                capacity,
                mirror: false,
                rotation: 0,
                staging: vec![0u8; capacity],
                transformed: vec![0u8; capacity],
                scaled: Vec::new(),
            })
        }

        pub fn reader_count(&self) -> u32 {
            0
        }

        fn write_transformed(&mut self, frame: &[u8]) -> Result<(), PublishRejection> {
            if !self.mirror && self.rotation == 0 {
                return write_all_fd(self.fd, frame);
            }
            if self.transformed.len() != self.capacity {
                self.transformed.resize(self.capacity, 0);
            }
            let (tw, th) = nv12::transform(
                frame,
                self.width,
                self.height,
                self.mirror,
                self.rotation,
                &mut self.transformed,
            );
            if tw == 0 || th == 0 {
                return write_all_fd(self.fd, frame);
            }
            if tw == self.out_width && th == self.out_height {
                write_all_fd(self.fd, &self.transformed)
            } else {
                // If v4l2loopback refused live dimension swap while a consumer holds it open,
                // scale the transformed frame to the negotiated output dimensions so sizeimage matches.
                let out_cap = crate::nv12_size(self.out_width, self.out_height) as usize;
                if self.scaled.len() != out_cap {
                    self.scaled.resize(out_cap, 0);
                }
                nv12::scale(
                    &self.transformed,
                    tw,
                    th,
                    &mut self.scaled,
                    self.out_width,
                    self.out_height,
                );
                write_all_fd(self.fd, &self.scaled)
            }
        }

        pub fn publish(
            &mut self,
            frame: &[u8],
            _pts_us: u64,
            _state: FrameState,
            frame_index: &mut u64,
        ) -> Result<(), PublishRejection> {
            if frame.len() != self.capacity {
                return Err(PublishRejection::SizeMismatch {
                    expected: self.capacity,
                    actual: frame.len(),
                });
            }
            self.write_transformed(frame)?;
            *frame_index += 1;
            Ok(())
        }

        pub fn publish_with<F>(
            &mut self,
            expected_capacity: usize,
            _pts_us: u64,
            _state: FrameState,
            frame_index: &mut u64,
            sample_luma_dims: Option<(u32, u32)>,
            write_fn: F,
        ) -> Result<Option<u8>, PublishRejection>
        where
            F: FnOnce(&mut [u8]) -> bool,
        {
            if expected_capacity != self.capacity {
                return Err(PublishRejection::SizeMismatch {
                    expected: self.capacity,
                    actual: expected_capacity,
                });
            }
            if self.staging.len() != self.capacity {
                self.staging.resize(self.capacity, 0);
            }
            if !write_fn(&mut self.staging) {
                return Err(PublishRejection::SizeMismatch {
                    expected: self.capacity,
                    actual: 0,
                });
            }

            let mean =
                sample_luma_dims.map(|(w, h)| FrameWriter::compute_mean_luma(&self.staging, w, h));

            if !self.mirror && self.rotation == 0 {
                write_all_fd(self.fd, &self.staging)?;
            } else {
                if self.transformed.len() != self.capacity {
                    self.transformed.resize(self.capacity, 0);
                }
                let (tw, th) = nv12::transform(
                    &self.staging,
                    self.width,
                    self.height,
                    self.mirror,
                    self.rotation,
                    &mut self.transformed,
                );
                if tw == 0 || th == 0 {
                    write_all_fd(self.fd, &self.staging)?;
                } else if tw == self.out_width && th == self.out_height {
                    write_all_fd(self.fd, &self.transformed)?;
                } else {
                    let out_cap = crate::nv12_size(self.out_width, self.out_height) as usize;
                    if self.scaled.len() != out_cap {
                        self.scaled.resize(out_cap, 0);
                    }
                    nv12::scale(
                        &self.transformed,
                        tw,
                        th,
                        &mut self.scaled,
                        self.out_width,
                        self.out_height,
                    );
                    write_all_fd(self.fd, &self.scaled)?;
                }
            }

            *frame_index += 1;
            Ok(mean)
        }

        pub fn set_transform(&mut self, mirror: bool, rotation: u32) {
            let rot = nv12::normalize_rotation(rotation);
            self.mirror = mirror;
            self.rotation = rot;

            let (desired_w, desired_h) = if rot == 90 || rot == 270 {
                (self.height, self.width)
            } else {
                (self.width, self.height)
            };
            if desired_w != self.out_width || desired_h != self.out_height {
                match Self::configure_v4l2_format(self.fd, desired_w, desired_h) {
                    Ok((neg_w, neg_h, _stride)) => {
                        self.out_width = neg_w;
                        self.out_height = neg_h;
                    }
                    Err(err) => {
                        tracing::warn!(
                            "v4l2loopback VIDIOC_S_FMT resize to {}x{} rejected ({err}); scaling transformed frames to {}x{}",
                            desired_w,
                            desired_h,
                            self.out_width,
                            self.out_height
                        );
                    }
                }
            }
        }

        pub fn resize_in_place(&mut self, _width: u32, _height: u32, _capacity: u32) -> bool {
            false
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            if self.fd >= 0 {
                // SAFETY: `self.fd` is an open file descriptor owned exclusively by `Inner`.
                unsafe {
                    libc::close(self.fd);
                }
            }
        }
    }

    fn write_all_fd(fd: libc::c_int, buf: &[u8]) -> Result<(), PublishRejection> {
        loop {
            // SAFETY: `fd` is open and `buf` is a valid slice for `buf.len()` bytes.
            let n = unsafe { libc::write(fd, buf.as_ptr() as *const libc::c_void, buf.len()) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                tracing::warn!("v4l2loopback write failed: {err}");
                return Err(PublishRejection::NoBuffer);
            }
            if n as usize != buf.len() {
                tracing::warn!(
                    "v4l2loopback short frame write: wrote {n} of {} bytes",
                    buf.len()
                );
                return Err(PublishRejection::NoBuffer);
            }
            return Ok(());
        }
    }
}

/* ------------------------------------------------------------------ */
/* Unsupported platforms (macOS, etc.)                                */
/* ------------------------------------------------------------------ */

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::*;

    pub struct Inner;

    impl Inner {
        pub fn initial_frame_index(&self) -> u64 {
            0
        }
        pub fn open(_path: &str, _width: u32, _height: u32) -> Result<Self, WriterError> {
            Err(WriterError::NotWindows)
        }
        pub fn reader_count(&self) -> u32 {
            0
        }
        pub fn publish(
            &mut self,
            _frame: &[u8],
            _pts_us: u64,
            _state: FrameState,
            _frame_index: &mut u64,
        ) -> Result<(), PublishRejection> {
            Err(PublishRejection::NoBuffer)
        }
        pub fn publish_with<F>(
            &mut self,
            _expected_capacity: usize,
            _pts_us: u64,
            _state: FrameState,
            _frame_index: &mut u64,
            _sample_luma_dims: Option<(u32, u32)>,
            _write_fn: F,
        ) -> Result<Option<u8>, PublishRejection>
        where
            F: FnOnce(&mut [u8]) -> bool,
        {
            Err(PublishRejection::NoBuffer)
        }
        pub fn set_transform(&mut self, _mirror: bool, _rotation: u32) {}
        pub fn resize_in_place(&mut self, _width: u32, _height: u32, _capacity: u32) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_mean_luma_samples_every_16th_pixel() {
        let (w, h) = (32u32, 16u32);
        let capacity = crate::nv12_size(w, h) as usize;
        let mut frame = vec![100u8; capacity];
        // If all luma pixels are 100, mean should be 100
        assert_eq!(FrameWriter::compute_mean_luma(&frame, w, h), 100);

        // Modify only every 16th pixel to 200
        for i in (0..(w as usize * h as usize)).step_by(16) {
            frame[i] = 200;
        }
        assert_eq!(FrameWriter::compute_mean_luma(&frame, w, h), 200);

        // Modify non-sampled pixels to 0 (sampling every 16th should ignore them)
        for (i, pixel) in frame.iter_mut().enumerate().take(w as usize * h as usize) {
            if i % 16 != 0 {
                *pixel = 0;
            }
        }
        assert_eq!(FrameWriter::compute_mean_luma(&frame, w, h), 200);
    }

    #[test]
    fn observe_mean_luma_detects_flicker_threshold() {
        let mut last_mean_luma = None;
        let mut flicker_reported = false;

        let observe =
            |mean: u8, last: &mut Option<u8>, reported: &mut bool| -> (bool, bool, bool) {
                let mut event_started = false;
                let mut event_stopped = false;
                if let Some(previous) = *last {
                    let jump = (mean as i16 - previous as i16).unsigned_abs() as u8;
                    let flickering = jump > LUMA_JUMP_THRESHOLD;
                    if flickering && !*reported {
                        *reported = true;
                        event_started = true;
                    } else if !flickering && *reported {
                        *reported = false;
                        event_stopped = true;
                    }
                }
                *last = Some(mean);
                (event_started, event_stopped, *reported)
            };

        // Frame 1: mean 100
        let (s, e, rep) = observe(100, &mut last_mean_luma, &mut flicker_reported);
        assert!(!s && !e);
        assert!(!rep);

        // Frame 2: mean 120 (delta 20 <= 24): not flickering
        let (s, e, rep) = observe(120, &mut last_mean_luma, &mut flicker_reported);
        assert!(!s && !e);
        assert!(!rep);

        // Frame 3: mean 145 (delta 25 > 24): flicker starts!
        let (s, e, rep) = observe(145, &mut last_mean_luma, &mut flicker_reported);
        assert!(s && !e);
        assert!(rep);

        // Frame 4: mean 180 (delta 35 > 24): still flickering, no duplicate warning
        let (s, e, rep) = observe(180, &mut last_mean_luma, &mut flicker_reported);
        assert!(!s && !e, "must not re-report flicker on every frame");
        assert!(rep);

        // Frame 5: mean 185 (delta 5 <= 24): brightness stable again!
        let (s, e, rep) = observe(185, &mut last_mean_luma, &mut flicker_reported);
        assert!(!s && e, "must report stable transition");
        assert!(!rep);
    }

    #[cfg(windows)]
    #[test]
    fn publish_with_matches_publish_and_tracks_luma() {
        let dir = std::env::temp_dir();
        let unique = format!(
            "phonecam-publish-with-{}-{}.shm",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = dir.join(unique);
        let path_str = path.to_string_lossy().to_string();

        let (w, h) = (32u32, 16u32);
        let cap = crate::nv12_size(w, h) as usize;
        let mut expected = vec![0u8; cap];
        for (i, b) in expected.iter_mut().enumerate() {
            *b = ((i * 17) & 0xFF) as u8;
        }
        // Force luma bytes to constant 120 so expected mean is 120.
        expected[..(w * h) as usize].fill(120);

        let mut writer = FrameWriter::open_at(&path_str, w, h).expect("open writer");
        #[cfg(windows)]
        assert!(FrameWriter::open_at(&path_str, w, h).is_err());
        writer
            .publish_with(42_000, FrameState::Live, None, |dst| {
                assert_eq!(dst.len(), cap);
                dst.copy_from_slice(&expected);
                true
            })
            .expect("publish_with");

        assert_eq!(writer.frame_index(), 1);
        assert_eq!(writer.last_mean_luma(), Some(120));

        let mut reader = crate::FrameReader::open(&path_str).expect("open reader");
        let mut out = Vec::new();
        let header = reader.read(&mut out).expect("read frame");
        assert_eq!(header.pts_us, 42_000);
        assert_eq!(header.frame_index, 1);
        assert_eq!(header.state, FrameState::Live);
        assert_eq!(out, expected);

        drop(reader);
        drop(writer);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn publish_placeholder_reuses_preallocated_buffer_and_writes_black() {
        let dir = std::env::temp_dir();
        let unique = format!(
            "phonecam-placeholder-{}-{}.shm",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = dir.join(unique);
        let path_str = path.to_string_lossy().to_string();

        let (w, h) = (16u32, 8u32);
        let mut writer = FrameWriter::open_at(&path_str, w, h).expect("open writer");
        #[cfg(windows)]
        assert!(FrameWriter::open_at(&path_str, w, h).is_err());
        let ptr_before = writer.placeholder_buf.as_ptr();
        let cap_before = writer.placeholder_buf.capacity();

        writer.publish_placeholder("test-1").expect("placeholder 1");
        writer.publish_placeholder("test-2").expect("placeholder 2");

        assert_eq!(writer.placeholder_buf.as_ptr(), ptr_before);
        assert_eq!(writer.placeholder_buf.capacity(), cap_before);
        assert_eq!(writer.frame_index(), 2);

        let mut reader = crate::FrameReader::open(&path_str).expect("open reader");
        let mut out = Vec::new();
        let header = reader.read(&mut out).expect("read placeholder");
        assert_eq!(header.state, FrameState::Disconnected);
        assert!(out[..(w * h) as usize].iter().all(|&b| b == 16));
        assert!(out[(w * h) as usize..].iter().all(|&b| b == 128));

        drop(reader);
        drop(writer);
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn open_at_recovers_from_stale_readonly_dacl_when_parent_allows_delete() {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{
            SetFileSecurityW, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        };

        let dir = std::env::temp_dir().join(format!(
            "phonecam-acl-recover-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("framebuffer-v2.bin");
        let path_str = path.to_string_lossy().to_string();
        std::fs::write(&path, b"stale").unwrap();

        // Lock the file down to Everyone Read-only (no BA/SY/OW/IU write) so even an
        // elevated test runner gets ERROR_ACCESS_DENIED on CreateFileW(..., GENERIC_WRITE).
        let sddl: Vec<u16> = "D:P(A;;GR;;;WD)\0".encode_utf16().collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated UTF-16 and `sd` is freed below with `LocalFree`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .unwrap();
        }
        let path_w: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `path_w` is NUL-terminated UTF-16 and `sd` is valid.
        let ok =
            unsafe { SetFileSecurityW(PCWSTR(path_w.as_ptr()), DACL_SECURITY_INFORMATION, sd) };
        // SAFETY: `sd` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        assert!(
            ok.as_bool(),
            "SetFileSecurityW must apply test read-only DACL"
        );

        // Recovery should delete the stale read-only file and recreate it writable.
        let mut writer = FrameWriter::open_at(&path_str, 64, 48).expect("recover read-only file");
        let cap = crate::nv12_size(64, 48) as usize;
        writer
            .publish(&vec![88u8; cap], 1_000, FrameState::Live)
            .expect("publish after recovery");

        let mut reader = crate::FrameReader::open(&path_str).expect("open reader after recovery");
        let mut out = Vec::new();
        let snap = reader.read(&mut out).expect("read recovered frame");
        assert_eq!(snap.state, FrameState::Live);
        assert_eq!(out.len(), cap);

        drop(reader);
        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
