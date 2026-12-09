//! High-performance Computer Vision Face Detection on premultiplied BGRA frames in pure Rust.
//!
//! Features:
//! - Zero heap allocations on the 60 FPS hot path.
//! - Fast downscaled skin-chrominance segmentation in YCbCr color space.
//! - Contiguous component clustering with facial geometry and Haar-like contrast verification.
//! - Temporal exponential smoothing and tracking hysteresis.

use serde::{Deserialize, Serialize};

/// Maximum grid dimensions for downscaled analysis.
pub const MAX_GRID_W: usize = 160;
pub const MAX_GRID_H: usize = 120;
pub const MAX_GRID_CELLS: usize = MAX_GRID_W * MAX_GRID_H;
/// Fixed upper bound on tracked candidate blobs (guarantees zero heap growth on noisy frames).
pub const MAX_CANDIDATES: usize = 64;

/// Normalized bounding box of a detected human face.
///
/// Coordinates are in the normalized range `[0.0, 1.0]` relative to frame dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FaceRect {
    /// Normalized x coordinate of top-left corner `[0.0, 1.0]`.
    pub x: f32,
    /// Normalized y coordinate of top-left corner `[0.0, 1.0]`.
    pub y: f32,
    /// Normalized width `[0.0, 1.0]`.
    pub width: f32,
    /// Normalized height `[0.0, 1.0]`.
    pub height: f32,
    /// Normalized center x coordinate `[0.0, 1.0]`.
    pub center_x: f32,
    /// Normalized center y coordinate `[0.0, 1.0]`.
    pub center_y: f32,
    /// Detection confidence score `[0.0, 1.0]`.
    pub confidence: f32,
}

impl FaceRect {
    pub fn new(x: f32, y: f32, width: f32, height: f32, confidence: f32) -> Self {
        let x = x.clamp(0.0, 1.0);
        let y = y.clamp(0.0, 1.0);
        let width = width.clamp(0.0, 1.0 - x);
        let height = height.clamp(0.0, 1.0 - y);
        let center_x = (x + width * 0.5).clamp(0.0, 1.0);
        let center_y = (y + height * 0.5).clamp(0.0, 1.0);
        Self {
            x,
            y,
            width,
            height,
            center_x,
            center_y,
            confidence: confidence.clamp(0.0, 1.0),
        }
    }

    /// Maps an upright face box detected after clockwise `rotation_degrees` (`0 | 90 | 180 | 270`)
    /// back into the unrotated raw source frame coordinate space.
    pub fn unrotate(self, rotation_degrees: u32) -> Self {
        let rot = match rotation_degrees % 360 {
            45..=134 => 90,
            135..=224 => 180,
            225..=314 => 270,
            _ => 0,
        };
        match rot {
            90 => Self::new(
                self.y,
                1.0 - self.x - self.width,
                self.height,
                self.width,
                self.confidence,
            ),
            180 => Self::new(
                1.0 - self.x - self.width,
                1.0 - self.y - self.height,
                self.width,
                self.height,
                self.confidence,
            ),
            270 => Self::new(
                1.0 - self.y - self.height,
                self.x,
                self.height,
                self.width,
                self.confidence,
            ),
            _ => self,
        }
    }
}

/// Internal candidate face region prior to geometry verification.
#[derive(Debug, Clone, Copy, Default)]
struct CandidateRegion {
    min_gx: usize,
    max_gx: usize,
    min_gy: usize,
    max_gy: usize,
    pixel_count: usize,
}

/// Fast, zero-allocation Computer Vision Face Detector.
#[derive(Debug, Clone)]
pub struct FaceDetector {
    skin_mask: Vec<u8>,
    filtered_mask: Vec<u8>,
    luma: Vec<u8>,
    cb_buf: Vec<u8>,
    cr_buf: Vec<u8>,
    visited: Vec<bool>,
    queue: Vec<usize>,
    candidates: Vec<CandidateRegion>,
    pub last_face: Option<FaceRect>,
    pub frames_since_detection: usize,
    skin_cb_mean: f32,
    skin_cr_mean: f32,
    has_skin_model: bool,
}

impl Default for FaceDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl FaceDetector {
    /// Creates a new `FaceDetector` with pre-allocated scratch buffers.
    pub fn new() -> Self {
        Self {
            skin_mask: vec![0u8; MAX_GRID_CELLS],
            filtered_mask: vec![0u8; MAX_GRID_CELLS],
            luma: vec![0u8; MAX_GRID_CELLS],
            cb_buf: vec![0u8; MAX_GRID_CELLS],
            cr_buf: vec![0u8; MAX_GRID_CELLS],
            visited: vec![false; MAX_GRID_CELLS],
            queue: Vec::with_capacity(MAX_GRID_CELLS),
            candidates: Vec::with_capacity(MAX_CANDIDATES),
            last_face: None,
            frames_since_detection: 100,
            skin_cb_mean: 112.0,
            skin_cr_mean: 152.0,
            has_skin_model: false,
        }
    }

    /// Resets detector state and tracking history.
    pub fn reset(&mut self) {
        self.last_face = None;
        self.frames_since_detection = 100;
        self.has_skin_model = false;
        self.skin_cb_mean = 112.0;
        self.skin_cr_mean = 152.0;
    }

    /// Returns the currently tracked facial skin `(cb_mean, cr_mean)` when valid,
    /// allowing [`crate::gesture::GestureDetector`] to adapt weakly to local lighting.
    pub fn skin_chroma_prior(&self) -> Option<(f32, f32)> {
        if self.has_skin_model && self.frames_since_detection <= 12 {
            Some((self.skin_cb_mean, self.skin_cr_mean))
        } else {
            None
        }
    }

    /// Detects the primary human face in an upright premultiplied BGRA image buffer.
    ///
    /// Guarantees zero heap allocations when called repeatedly at 60 FPS.
    pub fn detect(&mut self, bgra: &[u8], width: usize, height: usize) -> Option<FaceRect> {
        self.detect_rotated_with_group(bgra, width, height, 0, false)
    }

    /// Detects the primary human face in a premultiplied BGRA buffer that will be displayed
    /// with clockwise `rotation_degrees` (`0 | 90 | 180 | 270`).
    pub fn detect_rotated(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        rotation_degrees: u32,
    ) -> Option<FaceRect> {
        self.detect_rotated_with_group(bgra, width, height, rotation_degrees, false)
    }

    /// Detects the primary face or, when `group_framing` is `true`, a padded union box
    /// covering multiple verified speakers without cropping anyone out. Zero heap allocations.
    pub fn detect_rotated_with_group(
        &mut self,
        bgra: &[u8],
        width: usize,
        height: usize,
        rotation_degrees: u32,
        group_framing: bool,
    ) -> Option<FaceRect> {
        if width == 0 || height == 0 || bgra.len() < width * height * 4 {
            return None;
        }

        let rot = match rotation_degrees % 360 {
            45..=134 => 90,
            135..=224 => 180,
            225..=314 => 270,
            _ => 0,
        };
        let (upright_w, upright_h) = if rot == 90 || rot == 270 {
            (height, width)
        } else {
            (width, height)
        };

        // Determine downscaled upright grid dimensions strictly within [MAX_GRID_W, MAX_GRID_H]
        let (grid_w, grid_h) = if upright_w >= upright_h {
            let gw = MAX_GRID_W;
            let gh = ((upright_h * MAX_GRID_W) / upright_w).clamp(45, MAX_GRID_H);
            (gw, gh)
        } else {
            let gh = MAX_GRID_H;
            let gw = ((upright_w * MAX_GRID_H) / upright_h).clamp(45, MAX_GRID_W);
            (gw, gh)
        };

        let grid_cells = grid_w * grid_h;
        if grid_cells > MAX_GRID_CELLS {
            return None;
        }

        let step_x = upright_w as f32 / grid_w as f32;
        let step_y = upright_h as f32 / grid_h as f32;
        let pixel_aspect_scale = step_y / step_x.max(1e-4);

        // 1. Virtual upright 2x2-averaged skin-chrominance segmentation & luma extraction
        let sub_dx = if step_x >= 2.0 { 1usize } else { 0usize };
        let sub_dy = if step_y >= 2.0 { 1usize } else { 0usize };

        for gy in 0..grid_h {
            let uy0 = (((gy as f32 + 0.5) * step_y) as usize).min(upright_h - 1);
            let uy1 = (uy0 + sub_dy).min(upright_h - 1);
            let grid_row = gy * grid_w;

            for gx in 0..grid_w {
                let ux0 = (((gx as f32 + 0.5) * step_x) as usize).min(upright_w - 1);
                let ux1 = (ux0 + sub_dx).min(upright_w - 1);

                let (b, g, r) = if sub_dx == 0 && sub_dy == 0 {
                    sample_rotated_bgr(bgra, width, height, ux0, uy0, rot)
                } else {
                    let p00 = sample_rotated_bgr(bgra, width, height, ux0, uy0, rot);
                    let p10 = sample_rotated_bgr(bgra, width, height, ux1, uy0, rot);
                    let p01 = sample_rotated_bgr(bgra, width, height, ux0, uy1, rot);
                    let p11 = sample_rotated_bgr(bgra, width, height, ux1, uy1, rot);
                    (
                        ((p00.0 as u16 + p10.0 as u16 + p01.0 as u16 + p11.0 as u16 + 2) >> 2)
                            as u8,
                        ((p00.1 as u16 + p10.1 as u16 + p01.1 as u16 + p11.1 as u16 + 2) >> 2)
                            as u8,
                        ((p00.2 as u16 + p10.2 as u16 + p01.2 as u16 + p11.2 as u16 + 2) >> 2)
                            as u8,
                    )
                };

                let (base_skin, y, cb, cr) = is_skin_ycbcr(r, g, b);
                let chroma_locked = !base_skin
                    && self.has_skin_model
                    && self.frames_since_detection <= 12
                    && y >= 15
                    && r > 22
                    && r >= g
                    && g >= b.saturating_sub(24)
                    && (65..=142).contains(&cb)
                    && (122..=186).contains(&cr)
                    && (cb as f32 - self.skin_cb_mean).abs() <= 18.0
                    && (cr as f32 - self.skin_cr_mean).abs() <= 18.0;
                let cell_idx = grid_row + gx;
                self.skin_mask[cell_idx] = if base_skin || chroma_locked { 1 } else { 0 };
                self.luma[cell_idx] = y;
                self.cb_buf[cell_idx] = cb;
                self.cr_buf[cell_idx] = cr;
            }
        }

        // 2. Morphological 3x3 filter: remove isolated noise and fill minor holes
        for gy in 0..grid_h {
            let row = gy * grid_w;
            for gx in 0..grid_w {
                let idx = row + gx;
                if gx == 0 || gx == grid_w - 1 || gy == 0 || gy == grid_h - 1 {
                    self.filtered_mask[idx] = self.skin_mask[idx];
                    continue;
                }

                let mut skin_neighbors = 0u8;
                for dy in [-1, 0, 1] {
                    let n_row = (gy as isize + dy) as usize * grid_w;
                    for dx in [-1, 0, 1] {
                        let n_idx = n_row + (gx as isize + dx) as usize;
                        skin_neighbors += self.skin_mask[n_idx];
                    }
                }

                if self.skin_mask[idx] == 1 {
                    self.filtered_mask[idx] = if skin_neighbors >= 3 { 1 } else { 0 };
                } else {
                    self.filtered_mask[idx] = if skin_neighbors >= 6 { 1 } else { 0 };
                }
            }
        }

        // 3. Connected components blob extraction via BFS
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

                // Preliminary face candidate filter: minimum 4% of grid dimensions, at least 16 pixels
                let min_dim = (grid_w.min(grid_h) / 25).max(4);
                if bw >= min_dim && bh >= min_dim && pixel_count >= 16 {
                    let raw_aspect = (bh as f32 / bw as f32) * pixel_aspect_scale;
                    let raw_fill = pixel_count as f32 / (bw * bh) as f32;

                    if (0.70..=3.20).contains(&raw_aspect) && (0.24..=0.96).contains(&raw_fill) {
                        // Split elongated torso/neck merge by finding neck constriction or top 38% width.
                        let cand = if raw_aspect > 1.65 {
                            let sample_rows = ((bh * 38) / 100).max(min_dim).min(bh);
                            let mut top_min_gx = max_gx;
                            let mut top_max_gx = min_gx;
                            for gy in min_gy..(min_gy + sample_rows) {
                                let row = gy * grid_w;
                                for gx in min_gx..=max_gx {
                                    if self.filtered_mask[row + gx] == 1 {
                                        top_min_gx = top_min_gx.min(gx);
                                        top_max_gx = top_max_gx.max(gx);
                                    }
                                }
                            }
                            let est_head_bw = top_max_gx.saturating_sub(top_min_gx) + 1;
                            let neck_y0 = min_gy + (bh * 25) / 100;
                            let neck_y1 = (min_gy + (bh * 58) / 100).min(max_gy);
                            let mut min_row_w = usize::MAX;
                            let mut neck_split_gy = None;
                            for gy in neck_y0..=neck_y1 {
                                let row = gy * grid_w;
                                let mut r_l = usize::MAX;
                                let mut r_r = 0usize;
                                for gx in min_gx..=max_gx {
                                    if self.filtered_mask[row + gx] == 1 {
                                        r_l = r_l.min(gx);
                                        r_r = r_r.max(gx);
                                    }
                                }
                                if r_r >= r_l {
                                    let w_row = r_r - r_l + 1;
                                    if w_row < min_row_w {
                                        min_row_w = w_row;
                                        neck_split_gy = Some(gy);
                                    }
                                }
                            }
                            let est_bh = ((est_head_bw.max(min_dim) as f32 * 1.38).round()
                                as usize)
                                .clamp(min_dim, bh);
                            let head_bh = if let Some(split_gy) = neck_split_gy {
                                if min_row_w * 100 <= est_head_bw * 78 {
                                    (split_gy - min_gy + 1).clamp(min_dim, est_bh)
                                } else {
                                    est_bh
                                }
                            } else {
                                est_bh
                            };
                            let head_max_gy = min_gy + head_bh - 1;

                            let mut h_min_gx = max_gx;
                            let mut h_max_gx = min_gx;
                            let mut h_pixels = 0usize;
                            for gy in min_gy..=head_max_gy {
                                let row = gy * grid_w;
                                for gx in min_gx..=max_gx {
                                    if self.filtered_mask[row + gx] == 1 {
                                        h_min_gx = h_min_gx.min(gx);
                                        h_max_gx = h_max_gx.max(gx);
                                        h_pixels += 1;
                                    }
                                }
                            }
                            if h_pixels >= 16 && h_max_gx >= h_min_gx {
                                let h_bw = h_max_gx - h_min_gx + 1;
                                let h_aspect = (head_bh as f32 / h_bw as f32) * pixel_aspect_scale;
                                let h_fill = h_pixels as f32 / (h_bw * head_bh) as f32;
                                if h_bw >= min_dim
                                    && (0.70..=1.80).contains(&h_aspect)
                                    && (0.28..=0.96).contains(&h_fill)
                                {
                                    Some(CandidateRegion {
                                        min_gx: h_min_gx,
                                        max_gx: h_max_gx,
                                        min_gy,
                                        max_gy: head_max_gy,
                                        pixel_count: h_pixels,
                                    })
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else if (0.75..=1.75).contains(&raw_aspect)
                            && (0.28..=0.96).contains(&raw_fill)
                        {
                            Some(CandidateRegion {
                                min_gx,
                                max_gx,
                                min_gy,
                                max_gy,
                                pixel_count,
                            })
                        } else {
                            None
                        };

                        if let Some(cand) = cand {
                            if self.candidates.len() < MAX_CANDIDATES {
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
        }

        // 4. Facial Geometry & Haar-like Eye-Region Verification
        let mut best_candidate: Option<(FaceRect, f32, f32, f32)> = None;
        let mut group_faces: [Option<FaceRect>; 4] = [None; 4];
        let mut group_len = 0usize;

        for cand in &self.candidates {
            let bw = cand.max_gx - cand.min_gx + 1;
            let bh = cand.max_gy - cand.min_gy + 1;
            let aspect = (bh as f32 / bw as f32) * pixel_aspect_scale;
            let fill = cand.pixel_count as f32 / (bw * bh) as f32;

            // Facial vertical zones: forehead (10-35%), central eyes (35-60%), cheeks (60-85%)
            let y_fh_start = cand.min_gy + (bh * 10 / 100);
            let y_fh_end = cand.min_gy + (bh * 35 / 100);
            let y_eye_start = cand.min_gy + (bh * 35 / 100);
            let y_eye_end = cand.min_gy + (bh * 60 / 100);
            let y_ck_start = cand.min_gy + (bh * 60 / 100);
            let y_ck_end = cand.min_gy + (bh * 85 / 100);

            // Sample central 20%..80% horizontally inside the eye band so bright nose edges/temples
            // do not mask orbital eye contrast.
            let eye_x0 = cand.min_gx + (bw * 18 / 100);
            let eye_x1 = cand.max_gx.saturating_sub(bw * 18 / 100).max(eye_x0);

            let luma_fh =
                self.average_interior_luma(cand.min_gx, cand.max_gx, y_fh_start, y_fh_end, grid_w);
            let luma_eye =
                self.average_interior_luma(eye_x0, eye_x1, y_eye_start, y_eye_end, grid_w);
            let luma_ck =
                self.average_interior_luma(cand.min_gx, cand.max_gx, y_ck_start, y_ck_end, grid_w);

            // Check top-crown taper to distinguish real oval faces from featureless rectangular slabs.
            let crown_y = cand.min_gy + (bh * 12 / 100);
            let mid_y = cand.min_gy + (bh / 2);
            let row_span = |row_y: usize| -> usize {
                let row = row_y.min(grid_h - 1) * grid_w;
                let mut rl = usize::MAX;
                let mut rr = 0usize;
                for gx in cand.min_gx..=cand.max_gx {
                    if self.filtered_mask[row + gx] == 1 {
                        rl = rl.min(gx);
                        rr = rr.max(gx);
                    }
                }
                if rr >= rl {
                    rr - rl + 1
                } else {
                    0
                }
            };
            let crown_w = row_span(crown_y);
            let mid_w = row_span(mid_y).max(1);
            let is_rectangular_slab = fill > 0.85 && (crown_w * 100 >= mid_w * 90);

            // Eye sockets are darker than BOTH forehead and cheeks (true two-sided Haar polarity).
            let d_fh = (luma_fh - luma_eye).max(0.0);
            let d_ck = (luma_ck - luma_eye).max(0.0);
            let eye_contrast = (d_fh * d_ck).sqrt();

            // Reject featureless rectangular warm/beige walls/doors cleanly.
            if is_rectangular_slab && eye_contrast < 1.2 {
                continue;
            }

            // Bilateral symmetry
            let mid_x = (cand.min_gx + cand.max_gx) / 2;
            let luma_left = self.average_luma(cand.min_gx, mid_x, cand.min_gy, cand.max_gy, grid_w);
            let luma_right =
                self.average_luma(mid_x, cand.max_gx, cand.min_gy, cand.max_gy, grid_w);
            let sym_diff = (luma_left - luma_right).abs();
            let sym_score = 1.0 - (sym_diff / 80.0).min(1.0);

            let aspect_score = 1.0 - ((aspect - 1.32).abs() / 1.0).min(1.0);
            let fill_score = 1.0 - ((fill - 0.62).abs() / 0.40).min(1.0);
            let size_score = (cand.pixel_count as f32 / grid_cells as f32 * 8.0).clamp(0.2, 1.0);
            let contrast_score = (eye_contrast / 14.0).clamp(0.0, 1.0);

            let raw_confidence = aspect_score * 0.25
                + fill_score * 0.23
                + sym_score * 0.17
                + size_score * 0.10
                + contrast_score * 0.25;
            let eye_factor = if eye_contrast < 1.5 {
                0.76 + 0.24 * (eye_contrast / 1.5).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let confidence = (raw_confidence * eye_factor).clamp(0.0, 1.0);

            // Compute mean skin (Cb, Cr) inside candidate for temporal chroma lock.
            let mut cb_sum = 0u32;
            let mut cr_sum = 0u32;
            let mut chroma_cnt = 0u32;
            for gy in cand.min_gy..=cand.max_gy {
                let row = gy * grid_w;
                for gx in cand.min_gx..=cand.max_gx {
                    let idx = row + gx;
                    if self.filtered_mask[idx] == 1 {
                        cb_sum += self.cb_buf[idx] as u32;
                        cr_sum += self.cr_buf[idx] as u32;
                        chroma_cnt += 1;
                    }
                }
            }
            let cand_cb = if chroma_cnt > 0 {
                cb_sum as f32 / chroma_cnt as f32
            } else {
                112.0
            };
            let cand_cr = if chroma_cnt > 0 {
                cr_sum as f32 / chroma_cnt as f32
            } else {
                152.0
            };

            let norm_x = cand.min_gx as f32 / grid_w as f32;
            let norm_y = cand.min_gy as f32 / grid_h as f32;
            let norm_w = bw as f32 / grid_w as f32;
            let norm_h = bh as f32 / grid_h as f32;
            let norm_cx = (cand.min_gx as f32 + bw as f32 * 0.5) / grid_w as f32;
            let norm_cy = (cand.min_gy as f32 + bh as f32 * 0.5) / grid_h as f32;

            // Proximity + skin-chroma lock bonuses to maintain steady lock onto tracked face.
            let mut total_score = confidence;
            if let Some(prev) = self.last_face {
                let dx = norm_cx - prev.center_x;
                let dy = norm_cy - prev.center_y;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < 0.25 {
                    total_score += 0.20 * (1.0 - dist / 0.25);
                }
            }
            if self.has_skin_model {
                let c_dist = ((cand_cb - self.skin_cb_mean).abs()
                    + (cand_cr - self.skin_cr_mean).abs())
                    * 0.5;
                if c_dist < 14.0 {
                    total_score += 0.08 * (1.0 - c_dist / 14.0);
                }
            }

            let is_better =
                best_candidate.is_none_or(|(_, _, _, best_score)| total_score > best_score);
            if confidence >= 0.30 {
                let rect = FaceRect::new(norm_x, norm_y, norm_w, norm_h, confidence);
                if group_framing && confidence >= 0.35 && group_len < group_faces.len() {
                    group_faces[group_len] = Some(rect);
                    group_len += 1;
                }
                if is_better {
                    best_candidate = Some((rect, cand_cb, cand_cr, total_score));
                }
            }
        }

        // 5. Temporal smoothing & tracking hysteresis (supporting optional group union)
        if let Some((mut detected, cand_cb, cand_cr, _score)) = best_candidate {
            if group_framing && group_len >= 2 {
                let mut gx0 = detected.x;
                let mut gy0 = detected.y;
                let mut gx1 = detected.x + detected.width;
                let mut gy1 = detected.y + detected.height;
                for gf in group_faces.iter().take(group_len).flatten() {
                    gx0 = gx0.min(gf.x);
                    gy0 = gy0.min(gf.y);
                    gx1 = gx1.max(gf.x + gf.width);
                    gy1 = gy1.max(gf.y + gf.height);
                }
                let pad_x = (gx1 - gx0) * 0.08;
                let pad_y = (gy1 - gy0) * 0.08;
                let ux0 = (gx0 - pad_x).clamp(0.0, 1.0);
                let uy0 = (gy0 - pad_y).clamp(0.0, 1.0);
                let ux1 = (gx1 + pad_x).clamp(0.0, 1.0);
                let uy1 = (gy1 + pad_y).clamp(0.0, 1.0);
                detected = FaceRect::new(ux0, uy0, ux1 - ux0, uy1 - uy0, detected.confidence);
            }
            self.frames_since_detection = 0;
            if self.has_skin_model {
                self.skin_cb_mean = self.skin_cb_mean * 0.75 + cand_cb * 0.25;
                self.skin_cr_mean = self.skin_cr_mean * 0.75 + cand_cr * 0.25;
            } else {
                self.skin_cb_mean = cand_cb;
                self.skin_cr_mean = cand_cr;
                self.has_skin_model = true;
            }

            let smoothed = if let Some(prev) = self.last_face {
                let alpha = 0.30f32;
                let cx = prev.center_x * (1.0 - alpha) + detected.center_x * alpha;
                let cy = prev.center_y * (1.0 - alpha) + detected.center_y * alpha;
                let w = prev.width * (1.0 - alpha) + detected.width * alpha;
                let h = prev.height * (1.0 - alpha) + detected.height * alpha;
                FaceRect::new(cx - w * 0.5, cy - h * 0.5, w, h, detected.confidence)
            } else {
                detected
            };
            self.last_face = Some(smoothed);
            Some(smoothed)
        } else {
            self.frames_since_detection += 1;
            // Hold previous face for up to 12 frames (~400ms @ 30fps) with gentle decay
            if self.frames_since_detection <= 12 {
                if let Some(mut prev) = self.last_face {
                    prev.confidence *= 0.92;
                    self.last_face = Some(prev);
                    Some(prev)
                } else {
                    None
                }
            } else {
                self.last_face = None;
                self.has_skin_model = false;
                None
            }
        }
    }

    /// Computes average luma inside the per-row horizontal skin span of a sub-rectangle
    /// (excludes exterior background outside oval corners while retaining interior eye sockets).
    fn average_interior_luma(
        &self,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        grid_w: usize,
    ) -> f32 {
        if min_x > max_x || min_y > max_y {
            return 0.0;
        }
        let mut sum = 0u32;
        let mut count = 0u32;
        for gy in min_y..=max_y {
            let row = gy * grid_w;
            let mut row_l = None;
            let mut row_r = 0usize;
            for gx in min_x..=max_x {
                if self.filtered_mask[row + gx] == 1 {
                    if row_l.is_none() {
                        row_l = Some(gx);
                    }
                    row_r = gx;
                }
            }
            if let Some(l) = row_l {
                for gx in l..=row_r {
                    sum += self.luma[row + gx] as u32;
                    count += 1;
                }
            }
        }
        if count == 0 {
            self.average_luma(min_x, max_x, min_y, max_y, grid_w)
        } else {
            sum as f32 / count as f32
        }
    }

    /// Computes average luma in a sub-rectangle of the downscaled grid.
    fn average_luma(
        &self,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        grid_w: usize,
    ) -> f32 {
        if min_x > max_x || min_y > max_y {
            return 0.0;
        }
        let mut sum = 0u32;
        let mut count = 0u32;
        for gy in min_y..=max_y {
            let row = gy * grid_w;
            for gx in min_x..=max_x {
                sum += self.luma[row + gx] as u32;
                count += 1;
            }
        }
        if count == 0 {
            0.0
        } else {
            sum as f32 / count as f32
        }
    }
}

/// Samples `(B, G, R)` from a raw BGRA buffer at upright coordinates `(ux, uy)` given clockwise
/// display rotation `rot` (`0 | 90 | 180 | 270`).
#[inline(always)]
fn sample_rotated_bgr(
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

/// Standalone face detection function with zero allocations on the hot path.
#[inline]
pub fn detect_face(
    detector: &mut FaceDetector,
    bgra: &[u8],
    width: usize,
    height: usize,
) -> Option<FaceRect> {
    detector.detect(bgra, width, height)
}

/// Standalone upright-rotated face detection function with zero allocations on the hot path.
#[inline]
pub fn detect_face_rotated(
    detector: &mut FaceDetector,
    bgra: &[u8],
    width: usize,
    height: usize,
    rotation_degrees: u32,
) -> Option<FaceRect> {
    detector.detect_rotated(bgra, width, height, rotation_degrees)
}

/// Luma-compensated YCbCr skin classification returning `(is_skin, y, cb, cr)`.
#[inline(always)]
pub(crate) fn is_skin_ycbcr(r: u8, g: u8, b: u8) -> (bool, u8, u8, u8) {
    let r_i = r as i32;
    let g_i = g as i32;
    let b_i = b as i32;

    // Fixed-point BT.601 integer math:
    // Y  =  (77*R + 150*G + 29*B) >> 8
    // Cb = 128 + (-43*R - 85*G + 128*B) >> 8
    // Cr = 128 + (128*R - 107*G - 21*B) >> 8
    let y = (77 * r_i + 150 * g_i + 29 * b_i) >> 8;
    let cb = 128 + ((-43 * r_i - 85 * g_i + 128 * b_i) >> 8);
    let cr = 128 + ((128 * r_i - 107 * g_i - 21 * b_i) >> 8);

    // Luma-compensated chroma envelope: chroma naturally compresses toward neutral (128, 128)
    // in dim rooms and under bright ring-light / cool-LED highlights.
    let extreme_luma = y < 55 || y > 175;
    let cb_max = if extreme_luma { 138 } else { 135 };
    let cr_min = if extreme_luma { 126 } else { 128 };
    let cool_awb = y >= 65 && (85..=132).contains(&cb) && (130..=172).contains(&cr);
    let min_rg_diff = if cool_awb {
        -2
    } else if y > 185 || y < 55 {
        2
    } else {
        4
    };

    let is_skin = (70..=cb_max).contains(&cb)
        && (cr_min..=182).contains(&cr)
        && (r_i - g_i) >= min_rg_diff
        && (r_i - b_i) >= if cool_awb { 0 } else { 2 }
        && g_i >= b_i - 22
        && r > if y < 45 { 20 } else { 28 }
        && y >= 14;

    (
        is_skin,
        y.clamp(0, 255) as u8,
        cb.clamp(0, 255) as u8,
        cr.clamp(0, 255) as u8,
    )
}

/// Chrominance skin classification in YCbCr space using fixed-point BT.601 math.
#[inline(always)]
pub fn is_skin_rgb(r: u8, g: u8, b: u8) -> (bool, u8) {
    let (is_skin, y, _, _) = is_skin_ycbcr(r, g, b);
    (is_skin, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skin_chrominance_detection() {
        // Natural skin tone (R=210, G=150, B=120)
        let (skin, y) = is_skin_rgb(210, 150, 120);
        assert!(skin, "Skin color should be detected as skin");
        assert!(y > 100);

        // Deep skin tone (R=110, G=70, B=50)
        let (skin_deep, _) = is_skin_rgb(110, 70, 50);
        assert!(skin_deep, "Deep skin tone should be detected as skin");

        // Non-skin: pure blue wall
        let (skin_blue, _) = is_skin_rgb(20, 50, 200);
        assert!(!skin_blue, "Blue wall should NOT be skin");

        // Non-skin: pure white sheet
        let (skin_white, _) = is_skin_rgb(255, 255, 255);
        assert!(!skin_white, "White sheet should NOT be skin");

        // Non-skin: dark background
        let (skin_dark, _) = is_skin_rgb(10, 10, 10);
        assert!(!skin_dark, "Dark background should NOT be skin");
    }

    #[test]
    fn face_detector_empty_or_zero_frame_returns_none() {
        let mut detector = FaceDetector::new();
        assert_eq!(detector.detect(&[], 0, 0), None);
        assert_eq!(detector.detect(&[0u8; 10], 10, 10), None);
    }

    #[test]
    fn face_detector_detects_synthetic_face() {
        let mut detector = FaceDetector::new();
        let (w, h) = (320, 240);
        // Background: cool blue-gray
        let mut bgra = vec![0u8; w * h * 4];
        for chunk in bgra.chunks_exact_mut(4) {
            chunk[0] = 180; // B
            chunk[1] = 120; // G
            chunk[2] = 80; // R
            chunk[3] = 255; // A
        }

        // Draw synthetic face oval centered at (160, 120), w=80, h=100
        let face_cx = 160f32;
        let face_cy = 120f32;
        let face_rx = 40f32;
        let face_ry = 50f32;

        for y in 0..h {
            let dy = (y as f32 - face_cy) / face_ry;
            for x in 0..w {
                let dx = (x as f32 - face_cx) / face_rx;
                if dx * dx + dy * dy <= 1.0 {
                    let idx = (y * w + x) * 4;
                    // Natural skin tone
                    bgra[idx] = 120; // B
                    bgra[idx + 1] = 150; // G
                    bgra[idx + 2] = 210; // R
                    bgra[idx + 3] = 255;

                    // Eye sockets: slightly darker horizontal band
                    if y >= 110 && y <= 125 && (x >= 135 && x <= 150 || x >= 170 && x <= 185) {
                        bgra[idx] = 80;
                        bgra[idx + 1] = 100;
                        bgra[idx + 2] = 150;
                    }
                }
            }
        }

        let face = detector
            .detect(&bgra, w, h)
            .expect("Face should be detected");
        assert!(
            (face.center_x - 0.50).abs() < 0.10,
            "Face center_x should be near 0.50, got {}",
            face.center_x
        );
        assert!(
            (face.center_y - 0.50).abs() < 0.10,
            "Face center_y should be near 0.50, got {}",
            face.center_y
        );
        assert!(face.confidence >= 0.30);
    }

    #[test]
    fn face_detector_zero_allocation_hot_path() {
        let mut detector = FaceDetector::new();
        let (w, h) = (160, 120);
        let bgra = vec![128u8; w * h * 4];

        // Call 60 times simulating 60 FPS
        for _ in 0..60 {
            let _ = detector.detect(&bgra, w, h);
        }
        assert!(detector.queue.capacity() <= MAX_GRID_CELLS);
        assert!(detector.candidates.capacity() <= MAX_CANDIDATES);
    }

    #[test]
    fn face_detector_caps_candidates_on_noisy_skin_grid() {
        let mut detector = FaceDetector::new();
        let (w, h) = (160, 120);
        let mut bgra = vec![0u8; w * h * 4];
        // Create > 100 isolated skin blobs (each 5x6 separated by non-skin gaps).
        for by in (2..h - 8).step_by(8) {
            for bx in (2..w - 7).step_by(7) {
                for y in by..by + 6 {
                    for x in bx..bx + 5 {
                        let idx = (y * w + x) * 4;
                        bgra[idx] = 120;
                        bgra[idx + 1] = 150;
                        bgra[idx + 2] = 210;
                        bgra[idx + 3] = 255;
                    }
                }
            }
        }
        let ptr_before = detector.candidates.as_ptr();
        let cap_before = detector.candidates.capacity();
        let _ = detector.detect(&bgra, w, h);
        assert_eq!(detector.candidates.capacity(), cap_before);
        assert_eq!(detector.candidates.as_ptr(), ptr_before);
        assert!(detector.candidates.len() <= MAX_CANDIDATES);
    }

    #[test]
    fn face_detector_detect_rotated_finds_90deg_sideways_face() {
        let mut detector = FaceDetector::new();
        // Raw 320x240 landscape buffer holding a portrait face rotated 90° CCW (needs 90° CW to be upright).
        let (raw_w, raw_h) = (320usize, 240usize);
        let mut bgra = vec![0u8; raw_w * raw_h * 4];
        for chunk in bgra.chunks_exact_mut(4) {
            chunk.copy_from_slice(&[180, 120, 80, 255]);
        }

        // Upright dimensions after 90° CW are 240x320.
        // Draw upright face centered at (120, 160), rx=40, ry=55, writing into raw (sx=uy, sy=raw_h-1-ux).
        let (up_w, up_h) = (raw_h, raw_w);
        for uy in 0..up_h {
            let dy = (uy as f32 - 160.0) / 55.0;
            for ux in 0..up_w {
                let dx = (ux as f32 - 120.0) / 40.0;
                if dx * dx + dy * dy <= 1.0 {
                    let sx = uy;
                    let sy = raw_h - 1 - ux;
                    let idx = (sy * raw_w + sx) * 4;
                    bgra[idx] = 120;
                    bgra[idx + 1] = 150;
                    bgra[idx + 2] = 210;
                    bgra[idx + 3] = 255;

                    if (150..=165).contains(&uy)
                        && ((95..=112).contains(&ux) || (128..=145).contains(&ux))
                    {
                        bgra[idx] = 80;
                        bgra[idx + 1] = 100;
                        bgra[idx + 2] = 150;
                    }
                }
            }
        }

        let face = detector
            .detect_rotated(&bgra, raw_w, raw_h, 90)
            .expect("90-degree rotated face should be detected upright");
        assert!((face.center_x - 0.50).abs() < 0.12);
        assert!((face.center_y - 0.50).abs() < 0.12);

        let raw_face = face.unrotate(90);
        assert!((raw_face.center_x - 0.50).abs() < 0.12);
        assert!((raw_face.center_y - 0.50).abs() < 0.12);
    }

    #[test]
    fn face_detector_handles_cool_dim_skin_torso_merge_flat_eyes_and_12_frame_hold() {
        // 1. Luma-compensated skin bounds cover cool LED & dim deep skin without false-accepting gray/blue.
        assert!(is_skin_rgb(185, 165, 162).0, "cool daylight skin");
        assert!(is_skin_rgb(65, 42, 32).0, "dim deep skin");
        assert!(!is_skin_rgb(140, 140, 140).0, "neutral gray wall");

        // 2. Elongated torso/neck merge (bh / bw > 1.65) crops to upper head box + flat eye contrast.
        let mut detector = FaceDetector::new();
        let (w, h) = (320, 240);
        let mut bgra = vec![0u8; w * h * 4];
        for chunk in bgra.chunks_exact_mut(4) {
            chunk.copy_from_slice(&[170, 115, 75, 255]);
        }

        // Head oval centered at (160, 75), rx=34, ry=42 (y=33..117) with ring-light flat eye luma
        for y in 0..h {
            let dy = (y as f32 - 75.0) / 42.0;
            for x in 0..w {
                let dx = (x as f32 - 160.0) / 34.0;
                let in_head = dx * dx + dy * dy <= 1.0;
                // Connected bare neck & V-neck chest extending down to y=215
                let in_neck = (110..=215).contains(&y) && (142..=178).contains(&x);
                if in_head || in_neck {
                    let idx = (y * w + x) * 4;
                    // Cool daylight skin tone (R=190, G=162, B=155), no strong dark eye band
                    bgra[idx] = 155;
                    bgra[idx + 1] = 162;
                    bgra[idx + 2] = 190;
                    bgra[idx + 3] = 255;
                }
            }
        }

        let face = detector
            .detect(&bgra, w, h)
            .expect("head merged with neck under flat ring light should still detect");
        assert!(
            face.center_y < 0.42,
            "cropped upper head center_y should stay near head (~0.32), not torso: {}",
            face.center_y
        );
        assert!(
            face.height < 0.55,
            "cropped head height should not include full torso: {}",
            face.height
        );

        // 3. 12-frame hold hysteresis prevents rapid drop-out on transient occlusion.
        let blank = vec![80u8; w * h * 4];
        for frame in 1..=12 {
            assert!(
                detector.detect(&blank, w, h).is_some(),
                "face should hold on frame {frame} of 12-frame hysteresis"
            );
        }
        assert!(
            detector.detect(&blank, w, h).is_none(),
            "face should clear after >12 frames without detection"
        );
    }
}
