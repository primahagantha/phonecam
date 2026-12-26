//! Video post-processing effects engine: 3D Color LUT presets & `.cube` loader,
//! 1/4-res Dual-Kawase Portrait Bokeh blur, One-Euro Auto-Framing digital pan/crop,
//! and AVX2/SSE2 SIMD BGRA -> NV12 conversion.

use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/* ------------------------------------------------------------------ */
/* 3D Color LUT Engine & `.cube` Loader (§Pro Controls)               */
/* ------------------------------------------------------------------ */

/// Standard 3D LUT edge resolution (`17×17×17 = 4,913` RGB entries, ~59 KB in L2 cache).
pub const LUT_3D_SIZE: usize = 17;
const LUT_3D_ENTRIES: usize = LUT_3D_SIZE * LUT_3D_SIZE * LUT_3D_SIZE;

/// Preset color grading filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LutPreset {
    #[default]
    #[serde(alias = "off")]
    None,
    Natural,
    WarmStudio,
    CoolCorporate,
    VibrantStreamer,
    Monochrome,
}

impl LutPreset {
    pub fn all() -> &'static [Self] {
        &[
            Self::None,
            Self::Natural,
            Self::WarmStudio,
            Self::CoolCorporate,
            Self::VibrantStreamer,
            Self::Monochrome,
        ]
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::None => "None / Off",
            Self::Natural => "Natural",
            Self::WarmStudio => "Warm Studio",
            Self::CoolCorporate => "Cool Corporate",
            Self::VibrantStreamer => "Vibrant Streamer",
            Self::Monochrome => "Monochrome",
        }
    }
}

/// Pre-baked `17×17×17` RGB 3D Look-Up Table evaluated with tetrahedral interpolation
/// and zero heap allocations on the 60 FPS hot path.
///
/// Entries follow the Adobe `.cube` memory order: R varies fastest, G middle, B slowest,
/// stored in `[0.0, 255.0]` output units for branchless hot-path evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct Lut3D {
    title: Option<String>,
    /// Length is always `LUT_3D_ENTRIES` (`17^3 = 4,913`), channels in `[0.0, 255.0]`.
    table: Vec<[f32; 3]>,
    /// Precomputed Q6 fixed-point BGRA entries (`[b*64, g*64, r*64, 0]`) for hot-path evaluation.
    table_q6_bgra: Vec<[i16; 4]>,
}

fn build_q6_bgra_table(table: &[[f32; 3]]) -> Vec<[i16; 4]> {
    table
        .iter()
        .map(|&[r, g, b]| {
            [
                (b * 64.0).round().clamp(0.0, 16320.0) as i16,
                (g * 64.0).round().clamp(0.0, 16320.0) as i16,
                (r * 64.0).round().clamp(0.0, 16320.0) as i16,
                0,
            ]
        })
        .collect()
}

/// Precomputed `(index0, frac, frac_q8)` lookup tables for mapping `0..=255` onto a `17`-point axis.
struct LutAxisTables {
    idx0: [u8; 256],
    frac: [f32; 256],
    frac_q8: [i16; 256],
}

fn axis_tables_17() -> &'static LutAxisTables {
    static TABLES: OnceLock<LutAxisTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut idx0 = [0u8; 256];
        let mut frac = [0.0f32; 256];
        let mut frac_q8 = [0i16; 256];
        let scale = (LUT_3D_SIZE - 1) as f32 / 255.0;
        for c in 0..256usize {
            if c == 255 {
                idx0[c] = (LUT_3D_SIZE - 2) as u8;
                frac[c] = 1.0;
                frac_q8[c] = 256;
            } else {
                let pos = c as f32 * scale;
                let i = (pos as usize).min(LUT_3D_SIZE - 2);
                let f = pos - i as f32;
                idx0[c] = i as u8;
                frac[c] = f;
                frac_q8[c] = (f * 256.0).round().clamp(0.0, 256.0) as i16;
            }
        }
        LutAxisTables {
            idx0,
            frac,
            frac_q8,
        }
    })
}

/// Evaluates an arbitrary `size^3` RGB LUT (channels in any linear scale) at normalized
/// `(r, g, b)` coordinates in `[0.0, 1.0]` using exact tetrahedral interpolation.
#[inline]
fn tetrahedral_eval_generic(table: &[[f32; 3]], size: usize, r: f32, g: f32, b: f32) -> [f32; 3] {
    let max_i = (size - 1) as f32;
    let fr = r.clamp(0.0, 1.0) * max_i;
    let fg = g.clamp(0.0, 1.0) * max_i;
    let fb = b.clamp(0.0, 1.0) * max_i;

    let r0 = (fr as usize).min(size - 2);
    let g0 = (fg as usize).min(size - 2);
    let b0 = (fb as usize).min(size - 2);

    let dr = fr - r0 as f32;
    let dg = fg - g0 as f32;
    let db = fb - b0 as f32;

    tetrahedral_eval_indexed(table, size, r0, g0, b0, dr, dg, db)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn tetrahedral_eval_indexed(
    table: &[[f32; 3]],
    size: usize,
    r0: usize,
    g0: usize,
    b0: usize,
    dr: f32,
    dg: f32,
    db: f32,
) -> [f32; 3] {
    let sg = size;
    let sb = size * size;
    let base = b0 * sb + g0 * sg + r0;

    let c000 = table[base];
    let c111 = table[base + sb + sg + 1];

    let (w0, c1, w1, c2, w2, w3) = if dr >= dg {
        if dg >= db {
            // dr >= dg >= db
            (
                1.0 - dr,
                table[base + 1],
                dr - dg,
                table[base + sg + 1],
                dg - db,
                db,
            )
        } else if dr >= db {
            // dr >= db > dg
            (
                1.0 - dr,
                table[base + 1],
                dr - db,
                table[base + sb + 1],
                db - dg,
                dg,
            )
        } else {
            // db > dr >= dg
            (
                1.0 - db,
                table[base + sb],
                db - dr,
                table[base + sb + 1],
                dr - dg,
                dg,
            )
        }
    } else if db >= dg {
        // db >= dg > dr
        (
            1.0 - db,
            table[base + sb],
            db - dg,
            table[base + sb + sg],
            dg - dr,
            dr,
        )
    } else if db >= dr {
        // dg > db >= dr
        (
            1.0 - dg,
            table[base + sg],
            dg - db,
            table[base + sb + sg],
            db - dr,
            dr,
        )
    } else {
        // dg > dr > db
        (
            1.0 - dg,
            table[base + sg],
            dg - dr,
            table[base + sg + 1],
            dr - db,
            db,
        )
    };

    [
        c000[0] * w0 + c1[0] * w1 + c2[0] * w2 + c111[0] * w3,
        c000[1] * w0 + c1[1] * w1 + c2[1] * w2 + c111[1] * w3,
        c000[2] * w0 + c1[2] * w1 + c2[2] * w2 + c111[2] * w3,
    ]
}

#[inline]
fn bt709_luma(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    let s = if max_c > 1e-6 { delta / max_c } else { 0.0 };
    let h = if delta <= 1e-6 {
        0.0
    } else if (max_c - r).abs() <= 1e-6 {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if (max_c - g).abs() <= 1e-6 {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    (h, s, max_c)
}

/// Smooth protection weight in `[0.0, 1.0]` for human skin tones centered on the
/// `15°..=45°` hue wedge (feathered smoothly across `5°..15°` and `45°..55°`).
#[inline]
fn skin_hue_protection(hue_deg: f32, saturation: f32) -> f32 {
    let sat_gate = smoothstep(0.08, 0.20, saturation);
    let low_edge = smoothstep(5.0, 15.0, hue_deg);
    let high_edge = 1.0 - smoothstep(45.0, 55.0, hue_deg);
    (low_edge * high_edge * sat_gate).clamp(0.0, 1.0)
}

/// Filmic S-curve with gentle highlight roll-off, preserving `0.0 -> 0.0` and `1.0 -> 1.0`.
#[inline]
fn filmic_tone_curve(x: f32, contrast_blend: f32, shoulder_strength: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let s = x * x * (3.0 - 2.0 * x);
    let curved = x * (1.0 - contrast_blend) + s * contrast_blend;
    // Soft highlight shoulder above 0.72 that eases cleanly into 1.0 without clipping.
    if shoulder_strength > 0.0 && curved > 0.72 {
        let t = (curved - 0.72) / 0.28;
        let rolled = 0.72 + 0.28 * (t - shoulder_strength * t * (1.0 - t));
        rolled.clamp(0.0, 1.0)
    } else {
        curved.clamp(0.0, 1.0)
    }
}

/// Applies a luminance tone curve while preserving RGB chromaticity ratios cleanly.
#[inline]
fn apply_luma_curve(r: f32, g: f32, b: f32, contrast_blend: f32, shoulder: f32) -> [f32; 3] {
    let y = bt709_luma(r, g, b);
    if y <= 1e-6 {
        return [0.0, 0.0, 0.0];
    }
    let y_new = filmic_tone_curve(y, contrast_blend, shoulder);
    let ratio = y_new / y;
    // Blend between ratio-scaled chroma and additive luma shift near highlights to prevent channel clipping.
    let hi_blend = smoothstep(0.75, 0.98, y);
    let delta = y_new - y;
    let r_out = (r * ratio) * (1.0 - hi_blend) + (r + delta) * hi_blend;
    let g_out = (g * ratio) * (1.0 - hi_blend) + (g + delta) * hi_blend;
    let b_out = (b * ratio) * (1.0 - hi_blend) + (b + delta) * hi_blend;
    [
        r_out.clamp(0.0, 1.0),
        g_out.clamp(0.0, 1.0),
        b_out.clamp(0.0, 1.0),
    ]
}

impl Lut3D {
    /// Builds an identity `17×17×17` 3D LUT.
    pub fn identity() -> Self {
        Self::bake(Some("Identity".to_string()), |r, g, b| [r, g, b])
    }

    /// Returns the edge size of this 3D LUT (`17`).
    pub fn size(&self) -> usize {
        LUT_3D_SIZE
    }

    /// Optional title parsed from a `.cube` `TITLE` header or preset name.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Bakes a `17×17×17` 3D LUT from an analytical color transform `f(r, g, b) -> [r, g, b]`
    /// operating in normalized `[0.0, 1.0]` RGB space.
    fn bake(title: Option<String>, f: impl Fn(f32, f32, f32) -> [f32; 3]) -> Self {
        let mut table = Vec::with_capacity(LUT_3D_ENTRIES);
        let inv = 1.0 / (LUT_3D_SIZE - 1) as f32;
        for bi in 0..LUT_3D_SIZE {
            let b = bi as f32 * inv;
            for gi in 0..LUT_3D_SIZE {
                let g = gi as f32 * inv;
                for ri in 0..LUT_3D_SIZE {
                    let r = ri as f32 * inv;
                    let [or, og, ob] = f(r, g, b);
                    table.push([
                        or.clamp(0.0, 1.0) * 255.0,
                        og.clamp(0.0, 1.0) * 255.0,
                        ob.clamp(0.0, 1.0) * 255.0,
                    ]);
                }
            }
        }
        let table_q6_bgra = build_q6_bgra_table(&table);
        Self {
            title,
            table,
            table_q6_bgra,
        }
    }

    /// Parses an Adobe / DaVinci Resolve / OBS `.cube` 3D LUT file from text.
    ///
    /// Supports arbitrary cube dimensions (`LUT_3D_SIZE 2..=65`, including standard
    /// `17³` and `33³` cubes). Cubes with `size != 17` are cleanly resampled onto
    /// `17×17×17` via tetrahedral interpolation so runtime application stays fast and
    /// cache-resident.
    pub fn from_cube_str(src: &str) -> Result<Self, String> {
        let mut title: Option<String> = None;
        let mut cube_size: Option<usize> = None;
        let mut domain_min = [0.0f32; 3];
        let mut domain_max = [1.0f32; 3];
        let mut raw_entries: Vec<[f32; 3]> = Vec::new();

        for (line_idx, raw_line) in src.lines().enumerate() {
            let line_no = line_idx + 1;
            // Strip comments (taking care not to break quoted TITLE strings).
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }

            let upper = trimmed.to_ascii_uppercase();
            if upper.starts_with("TITLE") {
                let rest = trimmed[5..].trim();
                let unquoted = rest.trim_matches('"').trim();
                if !unquoted.is_empty() {
                    title = Some(unquoted.to_string());
                }
                continue;
            }

            let no_comment = trimmed.split('#').next().unwrap_or("").trim();
            if no_comment.is_empty() {
                continue;
            }

            let mut parts = no_comment.split_whitespace();
            let Some(first) = parts.next() else {
                continue;
            };
            let first_upper = first.to_ascii_uppercase();

            match first_upper.as_str() {
                "LUT_1D_SIZE" => {
                    return Err(
                        "1D .cube LUTs (LUT_1D_SIZE) are not supported; expected LUT_3D_SIZE"
                            .to_string(),
                    );
                }
                "LUT_3D_SIZE" => {
                    let size_str = parts
                        .next()
                        .ok_or_else(|| format!("line {line_no}: missing LUT_3D_SIZE value"))?;
                    let parsed: usize = size_str
                        .parse()
                        .map_err(|_| format!("line {line_no}: invalid LUT_3D_SIZE '{size_str}'"))?;
                    if !(2..=65).contains(&parsed) {
                        return Err(format!(
                            "line {line_no}: LUT_3D_SIZE {parsed} out of supported range 2..=65"
                        ));
                    }
                    if cube_size.is_some() {
                        return Err(format!("line {line_no}: duplicate LUT_3D_SIZE header"));
                    }
                    cube_size = Some(parsed);
                    raw_entries.reserve(parsed * parsed * parsed);
                }
                "DOMAIN_MIN" => {
                    domain_min = parse_rgb_triple(parts, line_no, "DOMAIN_MIN")?;
                }
                "DOMAIN_MAX" => {
                    domain_max = parse_rgb_triple(parts, line_no, "DOMAIN_MAX")?;
                }
                "LUT_3D_INPUT_RANGE" => {
                    let lo: f32 = parts
                        .next()
                        .ok_or_else(|| format!("line {line_no}: missing LUT_3D_INPUT_RANGE min"))?
                        .parse()
                        .map_err(|_| format!("line {line_no}: invalid LUT_3D_INPUT_RANGE min"))?;
                    let hi: f32 = parts
                        .next()
                        .ok_or_else(|| format!("line {line_no}: missing LUT_3D_INPUT_RANGE max"))?
                        .parse()
                        .map_err(|_| format!("line {line_no}: invalid LUT_3D_INPUT_RANGE max"))?;
                    domain_min = [lo; 3];
                    domain_max = [hi; 3];
                }
                _ => {
                    // Numeric RGB triplet line: `r g b`
                    let r: f32 = first
                        .parse()
                        .map_err(|_| format!("line {line_no}: unexpected token '{first}'"))?;
                    let g: f32 = parts
                        .next()
                        .ok_or_else(|| format!("line {line_no}: expected 3 floats, found 1"))?
                        .parse()
                        .map_err(|_| format!("line {line_no}: invalid green value"))?;
                    let b: f32 = parts
                        .next()
                        .ok_or_else(|| format!("line {line_no}: expected 3 floats, found 2"))?
                        .parse()
                        .map_err(|_| format!("line {line_no}: invalid blue value"))?;
                    if !r.is_finite() || !g.is_finite() || !b.is_finite() {
                        return Err(format!("line {line_no}: non-finite LUT entry"));
                    }
                    const MAX_CUBE_ENTRIES: usize = 65 * 65 * 65;
                    let limit = cube_size.map(|s| s * s * s).unwrap_or(MAX_CUBE_ENTRIES);
                    if raw_entries.len() >= limit {
                        return Err(format!(
                            "line {line_no}: too many RGB entries (exceeds limit {limit})"
                        ));
                    }
                    raw_entries.push([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]);
                }
            }
        }

        let size =
            cube_size.ok_or_else(|| "missing LUT_3D_SIZE header in .cube file".to_string())?;
        let expected = size * size * size;
        if raw_entries.len() != expected {
            return Err(format!(
                "expected {expected} RGB entries for LUT_3D_SIZE {size}, found {}",
                raw_entries.len()
            ));
        }

        for c in 0..3 {
            if !domain_min[c].is_finite() || !domain_max[c].is_finite() {
                return Err("non-finite DOMAIN_MIN/DOMAIN_MAX in .cube file".to_string());
            }
            if domain_max[c] < domain_min[c] {
                return Err(format!(
                    "inverted domain in .cube file: DOMAIN_MAX[{c}] ({}) < DOMAIN_MIN[{c}] ({})",
                    domain_max[c], domain_min[c]
                ));
            }
        }
        let span = [
            (domain_max[0] - domain_min[0]).max(1e-6),
            (domain_max[1] - domain_min[1]).max(1e-6),
            (domain_max[2] - domain_min[2]).max(1e-6),
        ];
        let identity_domain = domain_min == [0.0, 0.0, 0.0] && domain_max == [1.0, 1.0, 1.0];

        if size == LUT_3D_SIZE && identity_domain {
            let table: Vec<[f32; 3]> = raw_entries
                .into_iter()
                .map(|[r, g, b]| [r * 255.0, g * 255.0, b * 255.0])
                .collect();
            let table_q6_bgra = build_q6_bgra_table(&table);
            return Ok(Self {
                title,
                table,
                table_q6_bgra,
            });
        }

        // Resample arbitrary cube size (e.g., 33³) and/or custom DOMAIN_MIN..DOMAIN_MAX onto 17³.
        let mut table = Vec::with_capacity(LUT_3D_ENTRIES);
        let inv = 1.0 / (LUT_3D_SIZE - 1) as f32;
        for bi in 0..LUT_3D_SIZE {
            let b_norm = ((bi as f32 * inv) - domain_min[2]) / span[2];
            for gi in 0..LUT_3D_SIZE {
                let g_norm = ((gi as f32 * inv) - domain_min[1]) / span[1];
                for ri in 0..LUT_3D_SIZE {
                    let r_norm = ((ri as f32 * inv) - domain_min[0]) / span[0];
                    let [or, og, ob] =
                        tetrahedral_eval_generic(&raw_entries, size, r_norm, g_norm, b_norm);
                    table.push([
                        or.clamp(0.0, 1.0) * 255.0,
                        og.clamp(0.0, 1.0) * 255.0,
                        ob.clamp(0.0, 1.0) * 255.0,
                    ]);
                }
            }
        }
        let table_q6_bgra = build_q6_bgra_table(&table);
        Ok(Self {
            title,
            table,
            table_q6_bgra,
        })
    }

    /// Maximum `.cube` file size accepted from disk (8 MiB).
    pub const MAX_CUBE_BYTES: u64 = 8 * 1024 * 1024;

    /// Loads a `.cube` 3D LUT file from disk (capped at 8 MiB).
    pub fn from_cube_file(path: &Path) -> Result<Self, String> {
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("failed to stat .cube LUT '{}': {e}", path.display()))?;
        if meta.len() > Self::MAX_CUBE_BYTES {
            return Err(format!(
                ".cube LUT '{}' is {} bytes, exceeding max {} bytes",
                path.display(),
                meta.len(),
                Self::MAX_CUBE_BYTES
            ));
        }
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read .cube LUT '{}': {e}", path.display()))?;
        Self::from_cube_str(&content)
    }

    /// Returns a cached `'static` reference to the crafted `17×17×17` 3D LUT for `preset`.
    /// Zero allocations on all calls after first initialization.
    pub fn from_preset(preset: LutPreset) -> &'static Self {
        match preset {
            LutPreset::None => {
                static LUT: OnceLock<Lut3D> = OnceLock::new();
                LUT.get_or_init(Self::identity)
            }
            LutPreset::Natural => {
                // Subtle filmic S-curve + soft highlight roll-off (NOT a no-op).
                static LUT: OnceLock<Lut3D> = OnceLock::new();
                LUT.get_or_init(|| {
                    Self::bake(Some("Natural Filmic".to_string()), |r, g, b| {
                        apply_luma_curve(r, g, b, 0.24, 0.22)
                    })
                })
            }
            LutPreset::WarmStudio => {
                // Warm golden midtones with protected neutral whites and clean blacks.
                static LUT: OnceLock<Lut3D> = OnceLock::new();
                LUT.get_or_init(|| {
                    Self::bake(Some("Warm Studio".to_string()), |r, g, b| {
                        let [cr, cg, cb] = apply_luma_curve(r, g, b, 0.20, 0.18);
                        let y = bt709_luma(cr, cg, cb);
                        // Bell envelope peaks at mid-gray (0.5) and vanishes at pure black (0) & white (1).
                        let w_mid = 4.0 * y * (1.0 - y);
                        [
                            (cr + 0.060 * w_mid).clamp(0.0, 1.0),
                            (cg + 0.020 * w_mid).clamp(0.0, 1.0),
                            (cb - 0.052 * w_mid).clamp(0.0, 1.0),
                        ]
                    })
                })
            }
            LutPreset::CoolCorporate => {
                // Clean cool shadows & lower midtones with skin-hue protection and neutral whites.
                static LUT: OnceLock<Lut3D> = OnceLock::new();
                LUT.get_or_init(|| {
                    Self::bake(Some("Cool Corporate".to_string()), |r, g, b| {
                        let [cr, cg, cb] = apply_luma_curve(r, g, b, 0.16, 0.14);
                        let y = bt709_luma(cr, cg, cb);
                        let (hue, sat, _) = rgb_to_hsv(cr, cg, cb);
                        let skin_protect = skin_hue_protection(hue, sat);
                        // Concentrated in shadows & midtones, vanishing cleanly at pure black and white.
                        let env = smoothstep(0.0, 0.12, y) * (1.0 - y).powf(1.15);
                        let cool_w = env * (1.0 - 0.80 * skin_protect);
                        [
                            (cr - 0.042 * cool_w).clamp(0.0, 1.0),
                            (cg + 0.008 * cool_w).clamp(0.0, 1.0),
                            (cb + 0.072 * cool_w).clamp(0.0, 1.0),
                        ]
                    })
                })
            }
            LutPreset::VibrantStreamer => {
                // Perceptual vibrance: boosts low/mid-sat hues while protecting skin hue wedge 15°..45°.
                static LUT: OnceLock<Lut3D> = OnceLock::new();
                LUT.get_or_init(|| {
                    Self::bake(Some("Vibrant Streamer".to_string()), |r, g, b| {
                        let [cr, cg, cb] = apply_luma_curve(r, g, b, 0.22, 0.15);
                        let y = bt709_luma(cr, cg, cb);
                        let (hue, sat, _) = rgb_to_hsv(cr, cg, cb);
                        let skin_protect = skin_hue_protection(hue, sat);
                        // Boost less-saturated colors more than already-saturated colors; shield skin tones.
                        let boost = 0.55 * (1.0 - 0.65 * sat) * (1.0 - 0.85 * skin_protect);
                        let gain = 1.0 + boost;
                        [
                            (y + (cr - y) * gain).clamp(0.0, 1.0),
                            (y + (cg - y) * gain).clamp(0.0, 1.0),
                            (y + (cb - y) * gain).clamp(0.0, 1.0),
                        ]
                    })
                })
            }
            LutPreset::Monochrome => {
                // BT.709 primaries + filmic contrast S-curve.
                static LUT: OnceLock<Lut3D> = OnceLock::new();
                LUT.get_or_init(|| {
                    Self::bake(Some("Monochrome".to_string()), |r, g, b| {
                        let y = bt709_luma(r, g, b);
                        let curved = filmic_tone_curve(y, 0.32, 0.16);
                        [curved, curved, curved]
                    })
                })
            }
        }
    }

    /// Evaluates the 3D LUT on a single `(r, g, b)` pixel using tetrahedral interpolation.
    #[inline(always)]
    pub fn sample_rgb(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        let tables = axis_tables_17();
        let [or, og, ob] = tetrahedral_eval_indexed(
            &self.table,
            LUT_3D_SIZE,
            tables.idx0[r as usize] as usize,
            tables.idx0[g as usize] as usize,
            tables.idx0[b as usize] as usize,
            tables.frac[r as usize],
            tables.frac[g as usize],
            tables.frac[b as usize],
        );
        [
            (or + 0.5).clamp(0.0, 255.0) as u8,
            (og + 0.5).clamp(0.0, 255.0) as u8,
            (ob + 0.5).clamp(0.0, 255.0) as u8,
        ]
    }
}

fn parse_rgb_triple<'a>(
    mut parts: impl Iterator<Item = &'a str>,
    line_no: usize,
    keyword: &str,
) -> Result<[f32; 3], String> {
    let mut out = [0.0f32; 3];
    for (idx, slot) in out.iter_mut().enumerate() {
        let tok = parts.next().ok_or_else(|| {
            format!("line {line_no}: {keyword} requires 3 floats (missing #{idx})")
        })?;
        let val: f32 = tok
            .parse()
            .map_err(|_| format!("line {line_no}: invalid float '{tok}' in {keyword}"))?;
        if !val.is_finite() {
            return Err(format!("line {line_no}: non-finite value in {keyword}"));
        }
        *slot = val;
    }
    Ok(out)
}

struct TetrahedralTap {
    idx0: usize,
    idx1: usize,
    idx2: usize,
    idx3: usize,
    w0: i16,
    w1: i16,
    w2: i16,
    w3: i16,
}

#[inline(always)]
fn tetrahedral_fixed_indices_weights(
    r0: usize,
    g0: usize,
    b0: usize,
    dr: i16,
    dg: i16,
    db: i16,
) -> TetrahedralTap {
    const SG: usize = LUT_3D_SIZE;
    const SB: usize = LUT_3D_SIZE * LUT_3D_SIZE;
    let base = b0 * SB + g0 * SG + r0;
    let c111_idx = base + SB + SG + 1;

    if dr >= dg {
        if dg >= db {
            TetrahedralTap {
                idx0: base,
                idx1: base + 1,
                idx2: base + SG + 1,
                idx3: c111_idx,
                w0: 256 - dr,
                w1: dr - dg,
                w2: dg - db,
                w3: db,
            }
        } else if dr >= db {
            TetrahedralTap {
                idx0: base,
                idx1: base + 1,
                idx2: base + SB + 1,
                idx3: c111_idx,
                w0: 256 - dr,
                w1: dr - db,
                w2: db - dg,
                w3: dg,
            }
        } else {
            TetrahedralTap {
                idx0: base,
                idx1: base + SB,
                idx2: base + SB + 1,
                idx3: c111_idx,
                w0: 256 - db,
                w1: db - dr,
                w2: dr - dg,
                w3: dg,
            }
        }
    } else if db >= dg {
        TetrahedralTap {
            idx0: base,
            idx1: base + SB,
            idx2: base + SB + SG,
            idx3: c111_idx,
            w0: 256 - db,
            w1: db - dg,
            w2: dg - dr,
            w3: dr,
        }
    } else if db >= dr {
        TetrahedralTap {
            idx0: base,
            idx1: base + SG,
            idx2: base + SB + SG,
            idx3: c111_idx,
            w0: 256 - dg,
            w1: dg - db,
            w2: db - dr,
            w3: dr,
        }
    } else {
        TetrahedralTap {
            idx0: base,
            idx1: base + SG,
            idx2: base + SG + 1,
            idx3: c111_idx,
            w0: 256 - dg,
            w1: dg - dr,
            w2: dr - db,
            w3: db,
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
/// Evaluates `lut` on `bgra` using SSE2 `_mm_madd_epi16` fixed-point arithmetic.
///
/// # Safety
/// - CPU must support `sse2` (always true on x86_64).
/// - `table_q6` must have length `LUT_3D_ENTRIES` (`4,913`).
unsafe fn apply_lut_sse2(
    bgra: &mut [u8],
    table_q6: &[[i16; 4]],
    idx0: &[u8; 256],
    frac_q8: &[i16; 256],
    s_q8: Option<i32>,
) {
    use std::arch::x86_64::*;

    let bias_8192 = _mm_set1_epi32(8192);
    let table_ptr = table_q6.as_ptr();

    if let Some(s_q8) = s_q8 {
        let inv_s_q8 = 256 - s_q8;
        let blend_weights = _mm_set1_epi32((inv_s_q8 & 0xFFFF) | (s_q8 << 16));
        let bias_128 = _mm_set1_epi32(128);
        let zero = _mm_setzero_si128();

        for chunk in bgra.chunks_exact_mut(4) {
            let b = chunk[0] as usize;
            let g = chunk[1] as usize;
            let r = chunk[2] as usize;
            let alpha = chunk[3];

            let tap = tetrahedral_fixed_indices_weights(
                idx0[r] as usize,
                idx0[g] as usize,
                idx0[b] as usize,
                frac_q8[r],
                frac_q8[g],
                frac_q8[b],
            );

            let c0 = _mm_loadl_epi64(table_ptr.add(tap.idx0) as *const __m128i);
            let c1 = _mm_loadl_epi64(table_ptr.add(tap.idx1) as *const __m128i);
            let c2 = _mm_loadl_epi64(table_ptr.add(tap.idx2) as *const __m128i);
            let c3 = _mm_loadl_epi64(table_ptr.add(tap.idx3) as *const __m128i);

            let c01 = _mm_unpacklo_epi16(c0, c1);
            let c23 = _mm_unpacklo_epi16(c2, c3);
            let w01 = _mm_set1_epi32(((tap.w0 as i32) & 0xFFFF) | ((tap.w1 as i32) << 16));
            let w23 = _mm_set1_epi32(((tap.w2 as i32) & 0xFFFF) | ((tap.w3 as i32) << 16));

            let sum = _mm_add_epi32(_mm_madd_epi16(c01, w01), _mm_madd_epi16(c23, w23));
            let lut_i32 = _mm_srai_epi32::<14>(_mm_add_epi32(sum, bias_8192));
            let lut_16 = _mm_packs_epi32(lut_i32, lut_i32);

            let orig_u32 = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]);
            let orig_16 = _mm_unpacklo_epi8(_mm_cvtsi32_si128(orig_u32), zero);
            let pairs = _mm_unpacklo_epi16(orig_16, lut_16);
            let blended = _mm_srai_epi32::<8>(_mm_add_epi32(
                _mm_madd_epi16(pairs, blend_weights),
                bias_128,
            ));
            let packed8 = _mm_packus_epi16(_mm_packs_epi32(blended, blended), zero);
            let rgb = _mm_cvtsi128_si32(packed8) as u32;
            let px = (rgb & 0x00FF_FFFF) | ((alpha as u32) << 24);
            chunk.copy_from_slice(&px.to_le_bytes());
        }
    } else {
        let zero = _mm_setzero_si128();
        for chunk in bgra.chunks_exact_mut(4) {
            let b = chunk[0] as usize;
            let g = chunk[1] as usize;
            let r = chunk[2] as usize;
            let alpha = chunk[3];

            let tap = tetrahedral_fixed_indices_weights(
                idx0[r] as usize,
                idx0[g] as usize,
                idx0[b] as usize,
                frac_q8[r],
                frac_q8[g],
                frac_q8[b],
            );

            let c0 = _mm_loadl_epi64(table_ptr.add(tap.idx0) as *const __m128i);
            let c1 = _mm_loadl_epi64(table_ptr.add(tap.idx1) as *const __m128i);
            let c2 = _mm_loadl_epi64(table_ptr.add(tap.idx2) as *const __m128i);
            let c3 = _mm_loadl_epi64(table_ptr.add(tap.idx3) as *const __m128i);

            let c01 = _mm_unpacklo_epi16(c0, c1);
            let c23 = _mm_unpacklo_epi16(c2, c3);
            let w01 = _mm_set1_epi32(((tap.w0 as i32) & 0xFFFF) | ((tap.w1 as i32) << 16));
            let w23 = _mm_set1_epi32(((tap.w2 as i32) & 0xFFFF) | ((tap.w3 as i32) << 16));

            let sum = _mm_add_epi32(_mm_madd_epi16(c01, w01), _mm_madd_epi16(c23, w23));
            let lut_i32 = _mm_srai_epi32::<14>(_mm_add_epi32(sum, bias_8192));
            let packed8 = _mm_packus_epi16(_mm_packs_epi32(lut_i32, lut_i32), zero);
            let rgb = _mm_cvtsi128_si32(packed8) as u32;
            let px = (rgb & 0x00FF_FFFF) | ((alpha as u32) << 24);
            chunk.copy_from_slice(&px.to_le_bytes());
        }
    }
}

/// Applies a [`Lut3D`] in-place to a premultiplied BGRA buffer with continuous `strength`
/// in `0.0..=1.0` and zero heap allocations on the hot path.
///
/// Channel order: `[B, G, R, A]`. Alpha is preserved untouched.
pub fn apply_lut_with_strength(bgra: &mut [u8], lut: &Lut3D, strength: f32) {
    let s = strength.clamp(0.0, 1.0);
    if s <= 0.001 || lut.table_q6_bgra.len() != LUT_3D_ENTRIES {
        return;
    }
    let tables = axis_tables_17();
    let idx0 = &tables.idx0;
    let frac_q8 = &tables.frac_q8;
    let table_q6 = &lut.table_q6_bgra;

    let s_q8 = if s >= 0.999 {
        None
    } else {
        Some((s * 256.0).round().clamp(0.0, 256.0) as i32)
    };

    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sse2") {
        // SAFETY: `sse2` availability was verified above and `table_q6.len() == LUT_3D_ENTRIES`.
        unsafe {
            apply_lut_sse2(bgra, table_q6, idx0, frac_q8, s_q8);
        }
        return;
    }

    if let Some(s_q8) = s_q8 {
        let inv_s_q8 = 256 - s_q8;
        for chunk in bgra.chunks_exact_mut(4) {
            let b = chunk[0] as usize;
            let g = chunk[1] as usize;
            let r = chunk[2] as usize;
            let tap = tetrahedral_fixed_indices_weights(
                idx0[r] as usize,
                idx0[g] as usize,
                idx0[b] as usize,
                frac_q8[r],
                frac_q8[g],
                frac_q8[b],
            );
            let c0 = table_q6[tap.idx0];
            let c1 = table_q6[tap.idx1];
            let c2 = table_q6[tap.idx2];
            let c3 = table_q6[tap.idx3];
            let (w0, w1, w2, w3) = (tap.w0 as i32, tap.w1 as i32, tap.w2 as i32, tap.w3 as i32);
            let ob = (c0[0] as i32 * w0
                + c1[0] as i32 * w1
                + c2[0] as i32 * w2
                + c3[0] as i32 * w3
                + 8192)
                >> 14;
            let og = (c0[1] as i32 * w0
                + c1[1] as i32 * w1
                + c2[1] as i32 * w2
                + c3[1] as i32 * w3
                + 8192)
                >> 14;
            let or = (c0[2] as i32 * w0
                + c1[2] as i32 * w1
                + c2[2] as i32 * w2
                + c3[2] as i32 * w3
                + 8192)
                >> 14;
            chunk[0] = ((b as i32 * inv_s_q8 + ob * s_q8 + 128) >> 8).clamp(0, 255) as u8;
            chunk[1] = ((g as i32 * inv_s_q8 + og * s_q8 + 128) >> 8).clamp(0, 255) as u8;
            chunk[2] = ((r as i32 * inv_s_q8 + or * s_q8 + 128) >> 8).clamp(0, 255) as u8;
        }
    } else {
        for chunk in bgra.chunks_exact_mut(4) {
            let b = chunk[0] as usize;
            let g = chunk[1] as usize;
            let r = chunk[2] as usize;
            let tap = tetrahedral_fixed_indices_weights(
                idx0[r] as usize,
                idx0[g] as usize,
                idx0[b] as usize,
                frac_q8[r],
                frac_q8[g],
                frac_q8[b],
            );
            let c0 = table_q6[tap.idx0];
            let c1 = table_q6[tap.idx1];
            let c2 = table_q6[tap.idx2];
            let c3 = table_q6[tap.idx3];
            let (w0, w1, w2, w3) = (tap.w0 as i32, tap.w1 as i32, tap.w2 as i32, tap.w3 as i32);
            chunk[0] = ((c0[0] as i32 * w0
                + c1[0] as i32 * w1
                + c2[0] as i32 * w2
                + c3[0] as i32 * w3
                + 8192)
                >> 14)
                .clamp(0, 255) as u8;
            chunk[1] = ((c0[1] as i32 * w0
                + c1[1] as i32 * w1
                + c2[1] as i32 * w2
                + c3[1] as i32 * w3
                + 8192)
                >> 14)
                .clamp(0, 255) as u8;
            chunk[2] = ((c0[2] as i32 * w0
                + c1[2] as i32 * w1
                + c2[2] as i32 * w2
                + c3[2] as i32 * w3
                + 8192)
                >> 14)
                .clamp(0, 255) as u8;
        }
    }
}

/// Applies a built-in [`LutPreset`] in-place to a BGRA buffer with continuous `strength`
/// in `0.0..=1.0` and zero heap allocations on the hot path.
pub fn apply_lut_preset_with_strength(bgra: &mut [u8], preset: LutPreset, strength: f32) {
    if preset == LutPreset::None || strength <= 0.001 {
        return;
    }
    apply_lut_with_strength(bgra, Lut3D::from_preset(preset), strength);
}

/// Applies a color grading filter preset at full strength (`1.0`) in-place to a premultiplied
/// BGRA pixel buffer. Channel order: `[B, G, R, A]`. Alpha channel is preserved.
pub fn apply_lut(bgra: &mut [u8], preset: LutPreset) {
    apply_lut_preset_with_strength(bgra, preset, 1.0);
}

/* ------------------------------------------------------------------ */
/* Portrait Bokeh / 1/4-Res Dual-Kawase Background Blur               */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BlurIntensity {
    #[default]
    Soft,
    Studio,
    Dreamy,
}

impl BlurIntensity {
    pub fn radius(&self) -> usize {
        match self {
            Self::Soft => 4,
            Self::Studio => 8,
            Self::Dreamy => 14,
        }
    }

    pub fn default_amount(&self) -> f32 {
        match self {
            Self::Soft => 0.40,
            Self::Studio => 0.70,
            Self::Dreamy => 1.0,
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Soft => "Soft",
            Self::Studio => "Studio",
            Self::Dreamy => "Dreamy",
        }
    }
}

/// Temporal EMA smoother with luma-difference motion gating for segmentation alpha mattes.
///
/// Stationary background/foreground boundaries are heavily stabilized (`stationary_alpha`) to
/// eliminate edge shimmer and boiling across frames, while pixels whose frame-to-frame luma
/// changes beyond `luma_gate_threshold` adapt rapidly (`motion_alpha`) so fast hand or head
/// movements never ghost.
/// Separated Virtual Background mode (all outputs conform to opaque NV12 on Virtual Camera;
/// transparency export is intentionally not claimed on the NV12 framebus).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundMode {
    /// Foreground-excluded blurred background (or torso-aware soft oval fallback when unsegmented).
    #[default]
    Blur,
    /// Solid studio backdrop (`0x00RRGGBB` color) when real segmentation matte is active.
    Solid(u32),
    /// Downstream ChromaKey studio green (`0x0000B140` default) when real matte is active.
    ChromaKey(u32),
    /// Resized static image backdrop cached outside the frame loop when real matte is active.
    Image,
}

impl BackgroundMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Blur => "Blur",
            Self::Solid(_) => "Solid Studio",
            Self::ChromaKey(_) => "Chroma Key",
            Self::Image => "Custom Image",
        }
    }
}

/// Behavior when background replacement/blur is requested but no fresh segmentation matte exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SegFailurePolicy {
    /// Blur falls back to torso-aware soft oval; Solid/Image/ChromaKey passes original camera through cleanly.
    #[default]
    Convenience,
    /// Privacy-safe fallback: outputs a solid dark slate when real segmentation is missing/stale.
    PrivacySafe,
}

#[derive(Debug, Clone)]
pub struct MatteSmoother {
    prev_matte: Vec<u8>,
    prev_raw: Vec<u8>,
    prev_luma: Vec<u8>,
    prev_chroma: Vec<u16>,
    width: usize,
    height: usize,
    last_rotation_deg: u32,
    initialized: bool,
    /// EMA blend factor in `[0.05, 1.0]` for stationary pixels (lower = smoother, less shimmer).
    pub stationary_alpha: f32,
    /// EMA blend factor in `[0.50, 1.0]` for pixels undergoing rapid luma motion.
    pub motion_alpha: f32,
    /// Absolute luma difference (`0..=255`) at which motion gating reaches `motion_alpha`.
    pub luma_gate_threshold: u8,
}

impl Default for MatteSmoother {
    fn default() -> Self {
        Self::new()
    }
}

// Reduce low-amplitude shimmer along stationary edges. When foreground disappears
// abruptly, don't blend a ghost into a similarly coloured background.
#[inline]
fn edge_alpha(old: u8, raw: u8, previous: u8, diff: u32, alpha: u32) -> u32 {
    if raw <= 16 && old >= 160 {
        return 256;
    }
    // Two consistent masks confirm motion even when foreground matches the wall.
    if old.abs_diff(raw) >= 48 && raw.abs_diff(previous) <= 10 {
        return alpha.max(224);
    }
    // Suppress alternating low-amplitude mask noise at stationary edges.
    // Preserve real motion and remove exposed background immediately above.
    if diff <= 2
        && (32..=223).contains(&old)
        && old.abs_diff(raw) <= 18
        && ((previous < old && raw > old) || (previous > old && raw < old))
    {
        return alpha.div_ceil(4);
    }
    if diff <= 2 && (32..=223).contains(&old) && old.abs_diff(raw) <= 18 {
        return alpha.div_ceil(2);
    }
    alpha
}

impl MatteSmoother {
    /// Creates a new `MatteSmoother` with webcam-tuned defaults (`stationary = 0.30`,
    /// `motion = 0.92`, `luma_gate_threshold = 20`).
    pub fn new() -> Self {
        Self {
            prev_matte: Vec::new(),
            prev_raw: Vec::new(),
            prev_luma: Vec::new(),
            prev_chroma: Vec::new(),
            width: 0,
            height: 0,
            last_rotation_deg: 0,
            initialized: false,
            stationary_alpha: 0.30,
            motion_alpha: 0.92,
            luma_gate_threshold: 20,
        }
    }

    /// Resets temporal history (call on camera switch, resolution change, or reconnect).
    pub fn reset(&mut self) {
        self.initialized = false;
    }

    /// Temporally smooths `raw_matte` (`w * h`) using co-located `luma` (`w * h`) for motion
    /// gating. Allocates only on the first call or when `(w, h)` grows; zero allocations in
    /// steady state.
    pub fn smooth(&mut self, raw_matte: &[u8], luma: &[u8], w: usize, h: usize) -> &[u8] {
        self.smooth_with_gate(raw_matte, luma, w, h, self.last_rotation_deg, true)
    }

    /// Rotation- and freshness-aware smoothing: resets immediately on any rotation change
    /// (including `0° <-> 180°` where `(w, h)` match) and avoids re-running EMA on duplicate
    /// 60 FPS video ticks when `is_new_matte == false`.
    pub fn smooth_with_gate(
        &mut self,
        raw_matte: &[u8],
        luma: &[u8],
        w: usize,
        h: usize,
        rotation_deg: u32,
        is_new_matte: bool,
    ) -> &[u8] {
        self.smooth_with_chroma_gate(raw_matte, luma, None, w, h, rotation_deg, is_new_matte)
    }

    /// Rotation-, freshness-, luma-, and chroma-aware temporal smoothing.
    /// Checking chroma differences alongside luma prevents isoluminant moving hands from ghosting.
    #[allow(clippy::too_many_arguments)]
    pub fn smooth_with_chroma_gate(
        &mut self,
        raw_matte: &[u8],
        luma: &[u8],
        chroma: Option<&[u16]>,
        w: usize,
        h: usize,
        rotation_deg: u32,
        is_new_matte: bool,
    ) -> &[u8] {
        let len = w.saturating_mul(h);
        if len == 0 || raw_matte.len() < len || luma.len() < len {
            return &[];
        }
        let chroma_slice = chroma.filter(|c| c.len() >= len);
        let rot = rotation_deg % 360;

        if !self.initialized || self.width != w || self.height != h || self.last_rotation_deg != rot
        {
            self.prev_matte.resize(len, 0);
            self.prev_raw.resize(len, 0);
            self.prev_raw.copy_from_slice(&raw_matte[..len]);
            self.prev_luma.resize(len, 0);
            self.prev_matte[..len].copy_from_slice(&raw_matte[..len]);
            self.prev_luma[..len].copy_from_slice(&luma[..len]);
            if let Some(c) = chroma_slice {
                self.prev_chroma.resize(len, 0);
                self.prev_chroma[..len].copy_from_slice(&c[..len]);
            } else {
                self.prev_chroma.clear();
            }
            self.width = w;
            self.height = h;
            self.last_rotation_deg = rot;
            self.initialized = true;
            return &self.prev_matte[..len];
        }

        if !is_new_matte {
            return &self.prev_matte[..len];
        }

        let stat_q8 = (self.stationary_alpha.clamp(0.05, 1.0) * 256.0).round() as u32;
        let mot_q8 = (self.motion_alpha.clamp(0.50, 1.0) * 256.0).round() as u32;
        let span_q8 = mot_q8.saturating_sub(stat_q8);
        let gate = (self.luma_gate_threshold.max(1)) as u32;

        let prev_m = &mut self.prev_matte[..len];
        let prev_y = &mut self.prev_luma[..len];
        let raw_m = &raw_matte[..len];
        let cur_y = &luma[..len];

        if let Some(cur_c) = chroma_slice {
            if self.prev_chroma.len() < len {
                self.prev_chroma.resize(len, 0);
                self.prev_chroma[..len].copy_from_slice(&cur_c[..len]);
            }
            let prev_c = &mut self.prev_chroma[..len];
            for i in 0..len {
                let ldiff = cur_y[i].abs_diff(prev_y[i]) as u32;
                let pc = prev_c[i];
                let cc = cur_c[i];
                let drg = ((cc & 0xFF) as i32 - (pc & 0xFF) as i32).unsigned_abs();
                let dbg = ((cc >> 8) as i32 - (pc >> 8) as i32).unsigned_abs();
                // Scale chroma diff (packed in 0..=255) so isoluminant motion triggers fast alpha.
                let cdiff = (drg.max(dbg) * 3) >> 1;
                let diff = ldiff.max(cdiff);
                let alpha_q8 = if diff >= gate {
                    mot_q8
                } else if diff <= 2 {
                    stat_q8
                } else {
                    stat_q8 + (span_q8 * diff) / gate
                };
                let alpha_q8 = edge_alpha(prev_m[i], raw_m[i], self.prev_raw[i], diff, alpha_q8);
                self.prev_raw[i] = raw_m[i];
                let inv_q8 = 256 - alpha_q8;

                let m = ((prev_m[i] as u32 * inv_q8 + raw_m[i] as u32 * alpha_q8 + 128) >> 8) as u8;
                prev_m[i] = m;
                prev_y[i] = ((prev_y[i] as u16 + cur_y[i] as u16 + 1) >> 1) as u8;
                let avg_rg = (((pc & 0xFF) + (cc & 0xFF) + 1) >> 1) & 0xFF;
                let avg_bg = (((pc >> 8) + (cc >> 8) + 1) >> 1) & 0xFF;
                prev_c[i] = (avg_bg << 8) | avg_rg;
            }
        } else {
            for i in 0..len {
                let ldiff = cur_y[i].abs_diff(prev_y[i]) as u32;
                let diff = ldiff;
                let alpha_q8 = if ldiff >= gate {
                    mot_q8
                } else if ldiff <= 2 {
                    stat_q8
                } else {
                    stat_q8 + (span_q8 * ldiff) / gate
                };
                let alpha_q8 = edge_alpha(prev_m[i], raw_m[i], self.prev_raw[i], diff, alpha_q8);
                self.prev_raw[i] = raw_m[i];
                let inv_q8 = 256 - alpha_q8;

                let m = ((prev_m[i] as u32 * inv_q8 + raw_m[i] as u32 * alpha_q8 + 128) >> 8) as u8;
                prev_m[i] = m;
                // Track luma with a responsive 50/50 blend so sustained brightness changes settle fast.
                prev_y[i] = ((prev_y[i] as u16 + cur_y[i] as u16 + 1) >> 1) as u8;
            }
        }

        &self.prev_matte[..len]
    }
}

/// Reusable scratch buffers for zero-allocation post-processing effects on the 60 FPS hot path.
#[derive(Debug, Clone, Default)]
pub struct EffectsScratch {
    /// 1/4-resolution RGB ping-pong buffer A (`ds4_w * ds4_h * 3`).
    blur_ds4_a: Vec<u8>,
    /// 1/4-resolution RGB ping-pong buffer B (`ds4_w * ds4_h * 3`).
    blur_ds4_b: Vec<u8>,
    /// 1/8-resolution RGB ping-pong buffer A (`ds8_w * ds8_h * 3`).
    blur_ds8_a: Vec<u8>,
    /// 1/8-resolution RGB ping-pong buffer B (`ds8_w * ds8_h * 3`).
    blur_ds8_b: Vec<u8>,
    /// Precomputed horizontal bilinear gather indices for 1/4-res -> full-res blend.
    blur_x0: Vec<usize>,
    blur_x1: Vec<usize>,
    blur_wx: Vec<u16>,
    /// Precomputed horizontal bilinear gather indices for sub-pixel crop/rescale.
    scale_x0: Vec<usize>,
    scale_x1: Vec<usize>,
    scale_wx: Vec<u16>,
    /// Temporal EMA + luma-gated matte smoother for alpha-matte portrait bokeh.
    pub matte_smoother: MatteSmoother,
    /// Downscaled BGRA luma at segmentation matte resolution (`matte_w * matte_h`).
    matte_luma_ds: Vec<u8>,
    /// Packed matte-resolution chroma `(R-G, B-G)` signatures for isoluminant edge separation.
    matte_chroma_ds: Vec<u16>,
    /// 1/4-resolution BGRA luma for joint-bilateral matte upsampling (`ds4_w * ds4_h`).
    luma_ds4: Vec<u8>,
    /// 1/4-resolution packed chroma for joint-bilateral edge separation (`ds4_w * ds4_h`).
    chroma_ds4: Vec<u16>,
    /// 1/4-resolution edge-refined alpha matte (`ds4_w * ds4_h`).
    matte_ds4: Vec<u8>,
    /// 1/4-res 4-channel premultiplied background `[B*w, G*w, R*w, w]` ping-pong A (`ds4_w * ds4_h * 4`).
    bg_ds4_a: Vec<u16>,
    /// 1/4-res 4-channel premultiplied background ping-pong B (`ds4_w * ds4_h * 4`).
    bg_ds4_b: Vec<u16>,
    /// 1/8-res 4-channel premultiplied background ping-pong A (`ds8_w * ds8_h * 4`).
    bg_ds8_a: Vec<u16>,
    /// 1/8-res 4-channel premultiplied background ping-pong B (`ds8_w * ds8_h * 4`).
    bg_ds8_b: Vec<u16>,
    /// Precomputed horizontal indices (`0..ds4_w`) for full-res edge-aware matte sampling.
    matte_px0: Vec<usize>,
    matte_px1: Vec<usize>,
}

impl EffectsScratch {
    /// Creates a new empty `EffectsScratch` buffer pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the temporal matte smoother state (call on camera switch or stream reconnect).
    pub fn reset_matte_smoother(&mut self) {
        self.matte_smoother.reset();
    }
}

/// Applies a 5-tap Kawase blur pass (`(4*center + TL + TR + BL + BR + 4) >> 3`) on a packed
/// RGB buffer of size `w * h * 3` with zero divisions and zero heap allocations.
fn kawase_pass_rgb(src: &[u8], dst: &mut [u8], w: usize, h: usize, offset: usize) {
    if w == 0 || h == 0 {
        return;
    }
    let row_bytes = w * 3;
    let last_x = w - 1;
    let last_y = h - 1;

    for y in 0..h {
        let ym = y.saturating_sub(offset);
        let yp = (y + offset).min(last_y);
        let row_c = &src[y * row_bytes..(y + 1) * row_bytes];
        let row_m = &src[ym * row_bytes..(ym + 1) * row_bytes];
        let row_p = &src[yp * row_bytes..(yp + 1) * row_bytes];
        let out_row = &mut dst[y * row_bytes..(y + 1) * row_bytes];

        for x in 0..w {
            let xm = x.saturating_sub(offset) * 3;
            let xp = (x + offset).min(last_x) * 3;
            let xc = x * 3;

            for c in 0..3 {
                let sum = (row_c[xc + c] as u32) * 4
                    + row_m[xm + c] as u32
                    + row_m[xp + c] as u32
                    + row_p[xm + c] as u32
                    + row_p[xp + c] as u32;
                out_row[xc + c] = ((sum + 4) >> 3) as u8;
            }
        }
    }
}

/// Applies a continuous portrait bokeh effect to a BGRA buffer with zero per-frame allocations
/// once `scratch` is warmed up.
///
/// Uses a `1/4×` + `1/8×` Dual-Kawase pyramid that honors continuous `blur_amount` (`0.0..=1.0`)
/// without 3-bucket quantization, completing 1080p frames in `< 1.5 ms` while keeping the sharp
/// foreground region centered around `face` (falling back to `(0.50, 0.45)` when `None`).
pub fn apply_portrait_blur_with_scratch(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    blur_amount: f32,
    face: Option<crate::face_detect::FaceRect>,
    scratch: &mut EffectsScratch,
) {
    apply_portrait_blur_impl(
        bgra,
        width as usize,
        height as usize,
        blur_amount,
        face,
        scratch,
    );
}

/// Applies a portrait bokeh effect to a BGRA buffer using `BlurIntensity` scaled by `amount`.
pub fn apply_portrait_blur(
    bgra: &mut [u8],
    width: usize,
    height: usize,
    intensity: BlurIntensity,
    amount: f32,
) {
    let eff = (amount.clamp(0.0, 1.0) * intensity.default_amount()).clamp(0.0, 1.0);
    thread_local! {
        static LEGACY_SCRATCH: std::cell::RefCell<EffectsScratch> =
            std::cell::RefCell::new(EffectsScratch::new());
    }
    let handled = LEGACY_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            apply_portrait_blur_impl(bgra, width, height, eff, None, &mut scratch);
            true
        } else {
            false
        }
    });
    if !handled {
        let mut fallback = EffectsScratch::new();
        apply_portrait_blur_impl(bgra, width, height, eff, None, &mut fallback);
    }
}

fn apply_portrait_blur_impl(
    bgra: &mut [u8],
    width: usize,
    height: usize,
    blur_amount: f32,
    face: Option<crate::face_detect::FaceRect>,
    scratch: &mut EffectsScratch,
) {
    let eff_amount = blur_amount.clamp(0.0, 1.0);
    if eff_amount <= 0.001 || width < 2 || height < 2 {
        return;
    }

    let Some(total_pixels) = width.checked_mul(height) else {
        return;
    };
    let Some(byte_len) = total_pixels.checked_mul(4) else {
        return;
    };
    if bgra.len() < byte_len {
        return;
    }

    // 1. 1/4-res downsample (BGRA -> packed BGR RGB buffer, 16x fewer pixels).
    let ds4_w = (width / 4).max(1);
    let ds4_h = (height / 4).max(1);
    let ds4_bytes = ds4_w * ds4_h * 3;
    scratch.blur_ds4_a.resize(ds4_bytes, 0);
    scratch.blur_ds4_b.resize(ds4_bytes, 0);

    let row_bytes = width * 4;
    let ds4_row_bytes = ds4_w * 3;

    // Anti-aliased 4-tap staggered downsample across each 4x4 tile (handles even 1px checkerboards
    // without aliasing while touching only 25% of source pixels for sub-millisecond 1080p speed).
    for dy in 0..ds4_h {
        let sy0 = (dy * 4).min(height - 1);
        let sy1 = (dy * 4 + 3).min(height - 1);
        let r0 = &bgra[sy0 * row_bytes..(sy0 + 1) * row_bytes];
        let r1 = &bgra[sy1 * row_bytes..(sy1 + 1) * row_bytes];
        let dst_row = &mut scratch.blur_ds4_a[dy * ds4_row_bytes..(dy + 1) * ds4_row_bytes];

        for dx in 0..ds4_w {
            let sx0 = (dx * 4).min(width - 1) * 4;
            let sx1 = (dx * 4 + 3).min(width - 1) * 4;
            let di = dx * 3;

            let b = r0[sx0] as u32 + r0[sx1] as u32 + r1[sx0] as u32 + r1[sx1] as u32;
            let g =
                r0[sx0 + 1] as u32 + r0[sx1 + 1] as u32 + r1[sx0 + 1] as u32 + r1[sx1 + 1] as u32;
            let r =
                r0[sx0 + 2] as u32 + r0[sx1 + 2] as u32 + r1[sx0 + 2] as u32 + r1[sx1 + 2] as u32;

            dst_row[di] = ((b + 2) >> 2) as u8;
            dst_row[di + 1] = ((g + 2) >> 2) as u8;
            dst_row[di + 2] = ((r + 2) >> 2) as u8;
        }
    }

    // 2. Dual-Kawase pyramid:
    //    - Level 1 (1/4-res): 2 Kawase passes -> clean soft bokeh in `blur_ds4_a`
    //    - Level 2 (1/8-res): downsample + 2 Kawase passes -> creamy deep bokeh blended
    //      continuously into `blur_ds4_a` proportional to `eff_amount`.
    kawase_pass_rgb(
        &scratch.blur_ds4_a,
        &mut scratch.blur_ds4_b,
        ds4_w,
        ds4_h,
        1,
    );
    kawase_pass_rgb(
        &scratch.blur_ds4_b,
        &mut scratch.blur_ds4_a,
        ds4_w,
        ds4_h,
        2,
    );

    if ds4_w >= 2 && ds4_h >= 2 && eff_amount > 0.25 {
        let ds8_w = (ds4_w / 2).max(1);
        let ds8_h = (ds4_h / 2).max(1);
        let ds8_bytes = ds8_w * ds8_h * 3;
        scratch.blur_ds8_a.resize(ds8_bytes, 0);
        scratch.blur_ds8_b.resize(ds8_bytes, 0);

        let ds8_row_bytes = ds8_w * 3;
        for dy in 0..ds8_h {
            let sy0 = (dy * 2).min(ds4_h - 1);
            let sy1 = (dy * 2 + 1).min(ds4_h - 1);
            let r0 = &scratch.blur_ds4_a[sy0 * ds4_row_bytes..(sy0 + 1) * ds4_row_bytes];
            let r1 = &scratch.blur_ds4_a[sy1 * ds4_row_bytes..(sy1 + 1) * ds4_row_bytes];
            let out_row = &mut scratch.blur_ds8_a[dy * ds8_row_bytes..(dy + 1) * ds8_row_bytes];
            for dx in 0..ds8_w {
                let sx0 = (dx * 2).min(ds4_w - 1) * 3;
                let sx1 = (dx * 2 + 1).min(ds4_w - 1) * 3;
                let di = dx * 3;
                for c in 0..3 {
                    let s = r0[sx0 + c] as u32
                        + r0[sx1 + c] as u32
                        + r1[sx0 + c] as u32
                        + r1[sx1 + c] as u32;
                    out_row[di + c] = ((s + 2) >> 2) as u8;
                }
            }
        }

        kawase_pass_rgb(
            &scratch.blur_ds8_a,
            &mut scratch.blur_ds8_b,
            ds8_w,
            ds8_h,
            1,
        );
        kawase_pass_rgb(
            &scratch.blur_ds8_b,
            &mut scratch.blur_ds8_a,
            ds8_w,
            ds8_h,
            2,
        );

        // Continuous pyramid blend weight: ramps smoothly from 0 at amount=0.25 to 1.0 at amount=1.0.
        let deep_w = (((eff_amount - 0.25) / 0.75).clamp(0.0, 1.0) * 256.0).round() as u32;
        let inv_deep_w = 256 - deep_w;

        for dy in 0..ds4_h {
            let fy = (((2 * dy as i64 + 1) * (ds8_h as i64) * 256) / (2 * ds4_h as i64) - 128)
                .clamp(0, ((ds8_h - 1) as i64) * 256);
            let y0 = (fy >> 8) as usize;
            let wy = (fy & 0xFF) as u32;
            let inv_wy = 256 - wy;
            let y1 = (y0 + 1).min(ds8_h - 1);

            let r0 = &scratch.blur_ds8_a[y0 * ds8_row_bytes..(y0 + 1) * ds8_row_bytes];
            let r1 = &scratch.blur_ds8_a[y1 * ds8_row_bytes..(y1 + 1) * ds8_row_bytes];
            let dst_row = &mut scratch.blur_ds4_a[dy * ds4_row_bytes..(dy + 1) * ds4_row_bytes];

            for dx in 0..ds4_w {
                let fx = (((2 * dx as i64 + 1) * (ds8_w as i64) * 256) / (2 * ds4_w as i64) - 128)
                    .clamp(0, ((ds8_w - 1) as i64) * 256);
                let x0 = ((fx >> 8) as usize) * 3;
                let wx = (fx & 0xFF) as u32;
                let inv_wx = 256 - wx;
                let x1 = (((fx >> 8) as usize) + 1).min(ds8_w - 1) * 3;

                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;
                let di = dx * 3;

                for c in 0..3 {
                    let up = (r0[x0 + c] as u32 * w00
                        + r0[x1 + c] as u32 * w10
                        + r1[x0 + c] as u32 * w01
                        + r1[x1 + c] as u32 * w11
                        + 32_768)
                        >> 16;
                    dst_row[di + c] =
                        ((dst_row[di + c] as u32 * inv_deep_w + up * deep_w + 128) >> 8) as u8;
                }
            }
        }
    }

    // 3. Precompute horizontal bilinear upsample coordinates for full-res -> 1/4-res blend.
    scratch.blur_x0.resize(width, 0);
    scratch.blur_x1.resize(width, 0);
    scratch.blur_wx.resize(width, 0);

    let max_ds_x_fp = ((ds4_w - 1) as i64) * 256;
    let max_ds_y_fp = ((ds4_h - 1) as i64) * 256;
    for x in 0..width {
        let fx = (((2 * x as i64 + 1) * (ds4_w as i64) * 256) / (2 * width as i64) - 128)
            .clamp(0, max_ds_x_fp);
        let x0 = (fx >> 8) as usize;
        let x1 = (x0 + 1).min(ds4_w - 1);
        scratch.blur_x0[x] = x0 * 3;
        scratch.blur_x1[x] = x1 * 3;
        scratch.blur_wx[x] = (fx & 0xFF) as u16;
    }

    // 4. Composite full-res BGRA with bilinearly-upsampled bokeh using smooth elliptical mask.
    let (center_x, center_y, semi_x, semi_y) = if let Some(f) = face {
        let cx = f.center_x.clamp(0.05, 0.95) * width as f32;
        let cy = (f.center_y + f.height * 0.20).clamp(0.05, 0.95) * height as f32;
        let sx = (f.width * 1.35).clamp(0.18, 0.42) * width as f32;
        let sy = (f.height * 1.75).clamp(0.24, 0.52) * height as f32;
        (cx, cy, sx, sy)
    } else {
        (
            width as f32 * 0.50,
            height as f32 * 0.45,
            width as f32 * 0.30,
            height as f32 * 0.40,
        )
    };

    let inv_semi_x = 1.0 / semi_x.max(1.0);
    let inv_semi_y = 1.0 / semi_y.max(1.0);
    let eff_u32 = (eff_amount * 256.0).round() as u32;
    let blurred = &scratch.blur_ds4_a;
    let blur_x0 = &scratch.blur_x0;
    let blur_x1 = &scratch.blur_x1;
    let blur_wx = &scratch.blur_wx;

    const INNER_D2: f32 = 0.85 * 0.85;
    const OUTER_D2: f32 = 1.40 * 1.40;
    const INV_SPAN_D2: f32 = 1.0 / (OUTER_D2 - INNER_D2);

    for y in 0..height {
        // Widen lower half below face center smoothly to keep shoulders unblurred in fallback Blur mode.
        let (eff_semi_x, dy) = if face.is_some() && y as f32 > center_y {
            let lower_t =
                ((y as f32 - center_y) / (height as f32 - center_y).max(1.0)).clamp(0.0, 1.0);
            let sx_row = (semi_x * (1.0 + 0.55 * lower_t)).min(width as f32 * 0.52);
            let dy_row = (y as f32 - center_y) / (semi_y * 1.25).max(1.0);
            (1.0 / sx_row.max(1.0), dy_row)
        } else {
            (inv_semi_x, (y as f32 - center_y) * inv_semi_y)
        };
        let dy2 = dy * dy;
        let row_offset = y * row_bytes;

        let fy = (((2 * y as i64 + 1) * (ds4_h as i64) * 256) / (2 * height as i64) - 128)
            .clamp(0, max_ds_y_fp);
        let y0 = (fy >> 8) as usize;
        let wy = (fy & 0xFF) as u32;
        let inv_wy = 256 - wy;
        let y1 = (y0 + 1).min(ds4_h - 1);

        let b_row0 = &blurred[y0 * ds4_row_bytes..(y0 + 1) * ds4_row_bytes];
        let b_row1 = &blurred[y1 * ds4_row_bytes..(y1 + 1) * ds4_row_bytes];

        for x in 0..width {
            let dx = (x as f32 - center_x) * eff_semi_x;
            let d2 = dx * dx + dy2;
            if d2 <= INNER_D2 {
                continue;
            }

            let blend_u32 = if d2 >= OUTER_D2 {
                eff_u32
            } else {
                // Smoothstep directly on d2: eliminates per-pixel sqrt() on the hot path.
                let t = (d2 - INNER_D2) * INV_SPAN_D2;
                let s = t * t * (3.0 - 2.0 * t);
                (s * eff_amount * 256.0) as u32
            };

            if blend_u32 == 0 {
                continue;
            }

            let x0 = blur_x0[x];
            let x1 = blur_x1[x];
            let wx = blur_wx[x] as u32;
            let inv_wx = 256 - wx;

            let w00 = inv_wx * inv_wy;
            let w10 = wx * inv_wy;
            let w01 = inv_wx * wy;
            let w11 = wx * wy;

            let bb = (b_row0[x0] as u32 * w00
                + b_row0[x1] as u32 * w10
                + b_row1[x0] as u32 * w01
                + b_row1[x1] as u32 * w11
                + 32_768)
                >> 16;
            let bg = (b_row0[x0 + 1] as u32 * w00
                + b_row0[x1 + 1] as u32 * w10
                + b_row1[x0 + 1] as u32 * w01
                + b_row1[x1 + 1] as u32 * w11
                + 32_768)
                >> 16;
            let br = (b_row0[x0 + 2] as u32 * w00
                + b_row0[x1 + 2] as u32 * w10
                + b_row1[x0 + 2] as u32 * w01
                + b_row1[x1 + 2] as u32 * w11
                + 32_768)
                >> 16;

            let idx = row_offset + x * 4;
            let inv = 256 - blend_u32;
            bgra[idx] = ((bgra[idx] as u32 * inv + bb * blend_u32 + 128) >> 8) as u8;
            bgra[idx + 1] = ((bgra[idx + 1] as u32 * inv + bg * blend_u32 + 128) >> 8) as u8;
            bgra[idx + 2] = ((bgra[idx + 2] as u32 * inv + br * blend_u32 + 128) >> 8) as u8;
        }
    }
}

/// Precomputed 256-entry Gaussian range-weight table for joint-bilateral luma edge guidance.
///
/// Maps `|luma_a - luma_b|` (`0..=255`) to fixed-point weight in `[1, 256]` (`sigma_r = 14.0`).
/// A non-zero floor (`1`) ensures weight sums can never degenerate to zero on high-contrast corners.
fn bilateral_range_lut() -> &'static [u16; 256] {
    static LUT: OnceLock<[u16; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = [1u16; 256];
        let two_sigma_sq = 2.0f32 * 14.0 * 14.0;
        for d in 0..256usize {
            let df = d as f32;
            let w = ((-(df * df) / two_sigma_sq).exp() * 256.0).round() as u16;
            lut[d] = w.max(1);
        }
        lut
    })
}

/// Fast fixed-point BT.709 luma from `[B, G, R]` bytes (`(19*B + 183*G + 54*R) >> 8`).
#[inline(always)]
fn bgra_luma_u8(b: u8, g: u8, r: u8) -> u8 {
    ((19u32 * b as u32 + 183u32 * g as u32 + 54u32 * r as u32 + 128) >> 8) as u8
}

/// Packs two opponent-chroma channels `((R-G)/2 + 128, (B-G)/2 + 128)` into 16 bits for fast
/// isoluminant range weighting alongside luma.
#[inline(always)]
fn pack_chroma_u16(b: u8, g: u8, r: u8) -> u16 {
    let rg = (((r as i16 - g as i16) >> 1) + 128).clamp(0, 255) as u16;
    let bg = (((b as i16 - g as i16) >> 1) + 128).clamp(0, 255) as u16;
    (rg << 8) | bg
}

#[inline(always)]
fn luma_chroma_diff(luma_a: u8, chroma_a: u16, luma_b: u8, chroma_b: u16) -> usize {
    let dl = luma_a.abs_diff(luma_b) as usize;
    let rg_d = ((chroma_a >> 8) as u8).abs_diff((chroma_b >> 8) as u8) as usize;
    let bg_d = ((chroma_a & 0xFF) as u8).abs_diff((chroma_b & 0xFF) as u8) as usize;
    (dl + ((rg_d + bg_d) >> 1)).min(255)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn refine_fg_alpha_4tap(
    px_b: u8,
    px_g: u8,
    px_r: u8,
    a00: u8,
    a10: u8,
    a01: u8,
    a11: u8,
    l00: u8,
    l10: u8,
    l01: u8,
    l11: u8,
    c00: u16,
    c10: u16,
    c01: u16,
    c11: u16,
    w00: u32,
    w10: u32,
    w01: u32,
    w11: u32,
    range_lut: &[u16; 256],
) -> u32 {
    let px_l = bgra_luma_u8(px_b, px_g, px_r);
    let px_c = pack_chroma_u16(px_b, px_g, px_r);
    let jb00 = ((w00 >> 8) + 1) * range_lut[luma_chroma_diff(px_l, px_c, l00, c00)] as u32;
    let jb10 = ((w10 >> 8) + 1) * range_lut[luma_chroma_diff(px_l, px_c, l10, c10)] as u32;
    let jb01 = ((w01 >> 8) + 1) * range_lut[luma_chroma_diff(px_l, px_c, l01, c01)] as u32;
    let jb11 = ((w11 >> 8) + 1) * range_lut[luma_chroma_diff(px_l, px_c, l11, c11)] as u32;
    let jb_sum = jb00 + jb10 + jb01 + jb11;
    if jb_sum > 0 {
        ((a00 as u32 * jb00
            + a10 as u32 * jb10
            + a01 as u32 * jb01
            + a11 as u32 * jb11
            + (jb_sum >> 1))
            / jb_sum)
            .min(255)
    } else {
        a00 as u32
    }
}

/// 5-tap Dual-Kawase pass on 4-channel `u16` premultiplied background buffers `[B*w, G*w, R*w, w]`.
///
/// Maximum value per channel is `255 * 255 = 65,025`, so the 8-tap weighted sum fits comfortably
/// in `u32` (`<= 520,200`) and shifts back into `u16` with zero overflow and zero allocations.
fn kawase_pass_bg_u16(src: &[u16], dst: &mut [u16], w: usize, h: usize, offset: usize) {
    if w == 0 || h == 0 {
        return;
    }
    let row_elems = w * 4;
    let last_x = w - 1;
    let last_y = h - 1;

    for y in 0..h {
        let ym = y.saturating_sub(offset);
        let yp = (y + offset).min(last_y);
        let row_c = &src[y * row_elems..(y + 1) * row_elems];
        let row_m = &src[ym * row_elems..(ym + 1) * row_elems];
        let row_p = &src[yp * row_elems..(yp + 1) * row_elems];
        let out_row = &mut dst[y * row_elems..(y + 1) * row_elems];

        for x in 0..w {
            let xm = x.saturating_sub(offset) * 4;
            let xp = (x + offset).min(last_x) * 4;
            let xc = x * 4;

            for c in 0..4 {
                let sum = (row_c[xc + c] as u32) * 4
                    + row_m[xm + c] as u32
                    + row_m[xp + c] as u32
                    + row_p[xm + c] as u32
                    + row_p[xp + c] as u32;
                out_row[xc + c] = ((sum + 4) >> 3) as u16;
            }
        }
    }
}

/// Applies real foreground-excluded Alpha-Matte Portrait Bokeh to a premultiplied BGRA buffer
/// with zero per-frame heap allocations once `scratch` is warmed up.
///
/// Pipeline:
/// 1. Downscales BGRA luma to `matte_w × matte_h` and runs [`MatteSmoother`] (temporal EMA with
///    luma-difference motion gating) to eliminate boundary shimmer without ghosting.
/// 2. Performs 3×3 luma-guided joint-bilateral upsampling of the smoothed segmentation matte
///    onto the `1/4×` processing grid so coarse `256×144` ML mattes snap crisply to hair,
///    shoulders, and ears.
/// 3. Builds a foreground-excluded premultiplied background buffer `(1 - alpha) * BGR` +
///    `(1 - alpha)` weight, runs a `1/4×` + `1/8×` Dual-Kawase blur pyramid, and normalizes by
///    the blurred background weight so foreground colors NEVER halo-bleed into the background.
/// 4. Composites full-res BGRA with fast edge-aware matte refinement on boundary pixels while
///    skipping pure-foreground interiors completely (zero foreground softening).
///
/// If `matte` is empty or has invalid dimensions, falls back cleanly to
/// [`apply_portrait_blur_with_scratch`] (oval vignette) so callers never crash.
/// That fallback is the explicitly labelled oval path — callers surface it via
/// `VisionSnapshot::portrait_bokeh_status`
/// (`Fallback oval — segmentation unavailable`) instead of claiming segmented
/// Portrait Bokeh.
#[allow(clippy::too_many_arguments)]
pub fn apply_portrait_bokeh_with_matte(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    matte: &[u8],
    matte_w: u32,
    matte_h: u32,
    blur_amount: f32,
    scratch: &mut EffectsScratch,
) {
    apply_background_effect_with_matte(
        bgra,
        width,
        height,
        matte,
        matte_w,
        matte_h,
        BackgroundMode::Blur,
        blur_amount,
        None,
        SegFailurePolicy::Convenience,
        None,
        0,
        true,
        scratch,
    );
}

/// Unified background pipeline supporting `Blur`, `Solid`, `ChromaKey`, and cached `Image`,
/// with rotation/freshness-gated `MatteSmoother`, Chroma+Luma joint bilateral edges, and
/// explicit `SegFailurePolicy` (`PrivacySafe` slate vs `Convenience`).
#[allow(clippy::too_many_arguments)]
pub fn apply_background_effect_with_matte(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    matte: &[u8],
    matte_w: u32,
    matte_h: u32,
    mode: BackgroundMode,
    blur_amount: f32,
    bg_image_bgra: Option<&[u8]>,
    failure_policy: SegFailurePolicy,
    fallback_face: Option<crate::face_detect::FaceRect>,
    rotation_deg: u32,
    is_new_matte: bool,
    scratch: &mut EffectsScratch,
) {
    let w = width as usize;
    let h = height as usize;
    if w < 2 || h < 2 {
        return;
    }
    let Some(total_pixels) = w.checked_mul(h) else {
        return;
    };
    let Some(byte_len) = total_pixels.checked_mul(4) else {
        return;
    };
    if bgra.len() < byte_len {
        return;
    }

    let eff_amount = if mode == BackgroundMode::Blur {
        blur_amount.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if mode == BackgroundMode::Blur && eff_amount <= 0.001 {
        return;
    }

    let mw = matte_w as usize;
    let mh = matte_h as usize;
    let valid_matte = mw > 0 && mh > 0 && mw.checked_mul(mh).is_some_and(|l| matte.len() >= l);

    if !valid_matte {
        match (mode, failure_policy) {
            (_, SegFailurePolicy::PrivacySafe) => {
                // Full slate fill (dark slate #18181B) when real segmentation is missing/stale.
                for px in bgra[..byte_len].chunks_exact_mut(4) {
                    px[0] = 0x1B;
                    px[1] = 0x18;
                    px[2] = 0x18;
                    px[3] = 0xFF;
                }
            }
            (BackgroundMode::Blur, SegFailurePolicy::Convenience) => {
                apply_portrait_blur_impl(bgra, w, h, eff_amount, fallback_face, scratch);
            }
            (_, SegFailurePolicy::Convenience) => {
                // Never paste an oval cutout onto Solid/Image/ChromaKey; pass original cleanly.
            }
        }
        return;
    }
    let matte_len = mw * mh;

    let row_bytes = w * 4;
    let range_lut = bilateral_range_lut();

    // 1. Extract co-located BGRA luma + chroma at matte resolution (`mw x mh`) via 2x2 box average
    //    and smooth with luma + chroma motion gating.
    scratch.matte_luma_ds.resize(matte_len, 0);
    scratch.matte_chroma_ds.resize(matte_len, 0);
    for my in 0..mh {
        let sy0 = (my * h / mh).min(h - 1);
        let sy1 = ((my + 1) * h / mh).saturating_sub(1).max(sy0).min(h - 1);
        let r0 = &bgra[sy0 * row_bytes..(sy0 + 1) * row_bytes];
        let r1 = &bgra[sy1 * row_bytes..(sy1 + 1) * row_bytes];
        let dst_row = &mut scratch.matte_luma_ds[my * mw..(my + 1) * mw];
        let dst_c_row = &mut scratch.matte_chroma_ds[my * mw..(my + 1) * mw];
        for mx in 0..mw {
            let sx0 = (mx * w / mw).min(w - 1) * 4;
            let sx1 = ((mx + 1) * w / mw)
                .saturating_sub(1)
                .max(sx0 / 4)
                .min(w - 1)
                * 4;
            let b = ((r0[sx0] as u32 + r0[sx1] as u32 + r1[sx0] as u32 + r1[sx1] as u32 + 2) >> 2)
                as u8;
            let g = ((r0[sx0 + 1] as u32
                + r0[sx1 + 1] as u32
                + r1[sx0 + 1] as u32
                + r1[sx1 + 1] as u32
                + 2)
                >> 2) as u8;
            let r = ((r0[sx0 + 2] as u32
                + r0[sx1 + 2] as u32
                + r1[sx0 + 2] as u32
                + r1[sx1 + 2] as u32
                + 2)
                >> 2) as u8;
            dst_row[mx] = bgra_luma_u8(b, g, r);
            dst_c_row[mx] = pack_chroma_u16(b, g, r);
        }
    }
    let smoothed_len = scratch
        .matte_smoother
        .smooth_with_chroma_gate(
            &matte[..matte_len],
            &scratch.matte_luma_ds[..matte_len],
            Some(&scratch.matte_chroma_ds[..matte_len]),
            mw,
            mh,
            rotation_deg,
            is_new_matte,
        )
        .len();
    if smoothed_len < matte_len {
        return;
    }

    // 2. 1/4-res BGRA downsample + Chroma-Luma 3x3 joint-bilateral matte upsampling (`matte_ds4`).
    let ds4_w = (w / 4).max(1);
    let ds4_h = (h / 4).max(1);
    let ds4_pixels = ds4_w * ds4_h;
    let ds4_row_bytes = ds4_w * 3;
    let ds4_bg_elems = ds4_pixels * 4;

    scratch.blur_ds4_a.resize(ds4_pixels * 3, 0);
    scratch.luma_ds4.resize(ds4_pixels, 0);
    scratch.chroma_ds4.resize(ds4_pixels, 0);
    scratch.matte_ds4.resize(ds4_pixels, 0);
    scratch.bg_ds4_a.resize(ds4_bg_elems, 0);
    scratch.bg_ds4_b.resize(ds4_bg_elems, 0);

    // Full 4x4 box-average downsample to eliminate shimmering on hair & fine edges.
    for dy in 0..ds4_h {
        let sy0 = (dy * 4).min(h - 1);
        let sy1 = (dy * 4 + 1).min(h - 1);
        let sy2 = (dy * 4 + 2).min(h - 1);
        let sy3 = (dy * 4 + 3).min(h - 1);
        let r0 = &bgra[sy0 * row_bytes..(sy0 + 1) * row_bytes];
        let r1 = &bgra[sy1 * row_bytes..(sy1 + 1) * row_bytes];
        let r2 = &bgra[sy2 * row_bytes..(sy2 + 1) * row_bytes];
        let r3 = &bgra[sy3 * row_bytes..(sy3 + 1) * row_bytes];
        let dst_rgb = &mut scratch.blur_ds4_a[dy * ds4_row_bytes..(dy + 1) * ds4_row_bytes];
        let dst_luma = &mut scratch.luma_ds4[dy * ds4_w..(dy + 1) * ds4_w];
        let dst_chroma = &mut scratch.chroma_ds4[dy * ds4_w..(dy + 1) * ds4_w];

        for dx in 0..ds4_w {
            let bx = dx * 4;
            let sx0 = bx.min(w - 1) * 4;
            let sx1 = (bx + 1).min(w - 1) * 4;
            let sx2 = (bx + 2).min(w - 1) * 4;
            let sx3 = (bx + 3).min(w - 1) * 4;
            let di = dx * 3;

            let sb = r0[sx0] as u32
                + r0[sx1] as u32
                + r0[sx2] as u32
                + r0[sx3] as u32
                + r1[sx0] as u32
                + r1[sx1] as u32
                + r1[sx2] as u32
                + r1[sx3] as u32
                + r2[sx0] as u32
                + r2[sx1] as u32
                + r2[sx2] as u32
                + r2[sx3] as u32
                + r3[sx0] as u32
                + r3[sx1] as u32
                + r3[sx2] as u32
                + r3[sx3] as u32;
            let sg = r0[sx0 + 1] as u32
                + r0[sx1 + 1] as u32
                + r0[sx2 + 1] as u32
                + r0[sx3 + 1] as u32
                + r1[sx0 + 1] as u32
                + r1[sx1 + 1] as u32
                + r1[sx2 + 1] as u32
                + r1[sx3 + 1] as u32
                + r2[sx0 + 1] as u32
                + r2[sx1 + 1] as u32
                + r2[sx2 + 1] as u32
                + r2[sx3 + 1] as u32
                + r3[sx0 + 1] as u32
                + r3[sx1 + 1] as u32
                + r3[sx2 + 1] as u32
                + r3[sx3 + 1] as u32;
            let sr = r0[sx0 + 2] as u32
                + r0[sx1 + 2] as u32
                + r0[sx2 + 2] as u32
                + r0[sx3 + 2] as u32
                + r1[sx0 + 2] as u32
                + r1[sx1 + 2] as u32
                + r1[sx2 + 2] as u32
                + r1[sx3 + 2] as u32
                + r2[sx0 + 2] as u32
                + r2[sx1 + 2] as u32
                + r2[sx2 + 2] as u32
                + r2[sx3 + 2] as u32
                + r3[sx0 + 2] as u32
                + r3[sx1 + 2] as u32
                + r3[sx2 + 2] as u32
                + r3[sx3 + 2] as u32;

            let b = ((sb + 8) >> 4) as u8;
            let g = ((sg + 8) >> 4) as u8;
            let r = ((sr + 8) >> 4) as u8;

            dst_rgb[di] = b;
            dst_rgb[di + 1] = g;
            dst_rgb[di + 2] = r;
            dst_luma[dx] = bgra_luma_u8(b, g, r);
            dst_chroma[dx] = pack_chroma_u16(b, g, r);
        }
    }

    // 3x3 Chroma + Luma joint-bilateral upsampling of `smoothed_matte` (`mw x mh`).
    {
        const SPATIAL_W: [[u32; 3]; 3] = [[1, 2, 1], [2, 4, 2], [1, 2, 1]];
        let smoothed = &scratch.matte_smoother.prev_matte[..matte_len];
        let m_luma = &scratch.matte_luma_ds[..matte_len];
        let m_chroma = &scratch.matte_chroma_ds[..matte_len];
        let luma_ds4 = &scratch.luma_ds4[..ds4_pixels];
        let chroma_ds4 = &scratch.chroma_ds4[..ds4_pixels];
        let out_matte = &mut scratch.matte_ds4[..ds4_pixels];

        let max_mx = mw as isize - 1;
        let max_my = mh as isize - 1;

        for dy in 0..ds4_h {
            let cy = (((dy * mh) + (ds4_h / 2)) / ds4_h).min(mh - 1) as isize;
            let ds_row = dy * ds4_w;
            for dx in 0..ds4_w {
                let cx = (((dx * mw) + (ds4_w / 2)) / ds4_w).min(mw - 1) as isize;
                let guide_y = luma_ds4[ds_row + dx];
                let guide_c = chroma_ds4[ds_row + dx];

                let mut acc_a = 0u32;
                let mut acc_w = 0u32;

                for ky in 0..3usize {
                    let sy = (cy + ky as isize - 1).clamp(0, max_my) as usize;
                    let m_row = sy * mw;
                    for kx in 0..3usize {
                        let sx = (cx + kx as isize - 1).clamp(0, max_mx) as usize;
                        let idx = m_row + sx;
                        let diff = luma_chroma_diff(guide_y, guide_c, m_luma[idx], m_chroma[idx]);
                        let w_tot = SPATIAL_W[ky][kx] * range_lut[diff] as u32;
                        acc_a += smoothed[idx] as u32 * w_tot;
                        acc_w += w_tot;
                    }
                }

                out_matte[ds_row + dx] = if acc_w > 0 {
                    ((acc_a + (acc_w >> 1)) / acc_w).min(255) as u8
                } else {
                    smoothed[cy as usize * mw + cx as usize]
                };
            }
        }
    }

    // 3. Replacement modes (`Solid` / `ChromaKey` / cached `Image`) skip the Dual-Kawase blur pyramid!
    if !matches!(mode, BackgroundMode::Blur) {
        scratch.matte_px0.resize(w, 0);
        scratch.matte_px1.resize(w, 0);
        scratch.blur_wx.resize(w, 0);
        let max_ds_x_fp = ((ds4_w - 1) as i64) * 256;
        let max_ds_y_fp = ((ds4_h - 1) as i64) * 256;
        let ds4_w_step_q24 = ((ds4_w as u64) << 24) / (w as u64).max(1);
        let ds4_h_step_q24 = ((ds4_h as u64) << 24) / (h as u64).max(1);
        for x in 0..w {
            let fx =
                ((((2 * x as u64 + 1) * ds4_w_step_q24) >> 17) as i64 - 128).clamp(0, max_ds_x_fp);
            let x0 = (fx >> 8) as usize;
            let x1 = (x0 + 1).min(ds4_w - 1);
            scratch.matte_px0[x] = x0;
            scratch.matte_px1[x] = x1;
            scratch.blur_wx[x] = (fx & 0xFF) as u16;
        }
        let solid_rgb = match mode {
            BackgroundMode::Solid(rgb) | BackgroundMode::ChromaKey(rgb) => Some((
                (rgb & 0xFF) as u8,
                ((rgb >> 8) & 0xFF) as u8,
                ((rgb >> 16) & 0xFF) as u8,
            )),
            BackgroundMode::Image => None,
            BackgroundMode::Blur => unreachable!(),
        };
        let valid_bg_img = bg_image_bgra.filter(|img| img.len() >= byte_len);
        if mode == BackgroundMode::Image && valid_bg_img.is_none() {
            if failure_policy == SegFailurePolicy::PrivacySafe {
                for px in bgra[..byte_len].chunks_exact_mut(4) {
                    px[0] = 0x1B;
                    px[1] = 0x18;
                    px[2] = 0x18;
                    px[3] = 0xFF;
                }
            }
            return;
        }

        let matte_ds4 = &scratch.matte_ds4[..ds4_pixels];
        let luma_ds4 = &scratch.luma_ds4[..ds4_pixels];
        let chroma_ds4 = &scratch.chroma_ds4[..ds4_pixels];
        let px0 = &scratch.matte_px0;
        let px1 = &scratch.matte_px1;
        let wxs = &scratch.blur_wx;

        for y in 0..h {
            let row_offset = y * row_bytes;
            let fy =
                ((((2 * y as u64 + 1) * ds4_h_step_q24) >> 17) as i64 - 128).clamp(0, max_ds_y_fp);
            let y0 = (fy >> 8) as usize;
            let wy = (fy & 0xFF) as u32;
            let inv_wy = 256 - wy;
            let y1 = (y0 + 1).min(ds4_h - 1);
            let m_row0 = &matte_ds4[y0 * ds4_w..(y0 + 1) * ds4_w];
            let m_row1 = &matte_ds4[y1 * ds4_w..(y1 + 1) * ds4_w];
            let l_row0 = &luma_ds4[y0 * ds4_w..(y0 + 1) * ds4_w];
            let l_row1 = &luma_ds4[y1 * ds4_w..(y1 + 1) * ds4_w];
            let c_row0 = &chroma_ds4[y0 * ds4_w..(y0 + 1) * ds4_w];
            let c_row1 = &chroma_ds4[y1 * ds4_w..(y1 + 1) * ds4_w];

            for x in 0..w {
                let mx0 = px0[x];
                let mx1 = px1[x];
                let a00 = m_row0[mx0];
                let a10 = m_row0[mx1];
                let a01 = m_row1[mx0];
                let a11 = m_row1[mx1];
                if a00 >= 252 && a10 >= 252 && a01 >= 252 && a11 >= 252 {
                    continue;
                }
                let idx = row_offset + x * 4;
                let (bg_b, bg_g, bg_r) = if let Some((sb, sg, sr)) = solid_rgb {
                    (sb as u32, sg as u32, sr as u32)
                } else {
                    let img = valid_bg_img.unwrap();
                    (img[idx] as u32, img[idx + 1] as u32, img[idx + 2] as u32)
                };
                if a00 <= 3 && a10 <= 3 && a01 <= 3 && a11 <= 3 {
                    bgra[idx] = bg_b as u8;
                    bgra[idx + 1] = bg_g as u8;
                    bgra[idx + 2] = bg_r as u8;
                    continue;
                }
                let wx = wxs[x] as u32;
                let inv_wx = 256 - wx;
                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;
                let fg_a = refine_fg_alpha_4tap(
                    bgra[idx],
                    bgra[idx + 1],
                    bgra[idx + 2],
                    a00,
                    a10,
                    a01,
                    a11,
                    l_row0[mx0],
                    l_row0[mx1],
                    l_row1[mx0],
                    l_row1[mx1],
                    c_row0[mx0],
                    c_row0[mx1],
                    c_row1[mx0],
                    c_row1[mx1],
                    w00,
                    w10,
                    w01,
                    w11,
                    range_lut,
                );
                let bg_a = 255 - fg_a;
                let mut fb = bgra[idx] as u32;
                let mut fg = bgra[idx + 1] as u32;
                let mut fr = bgra[idx + 2] as u32;
                // Subtle edge color decontamination / despill on transition pixels (0.10 < alpha < 0.90)
                // to reduce background haloing on hair and shoulders.
                if fg_a > 26 && fg_a < 230 {
                    let y_fg = (fb * 29 + fg * 150 + fr * 77 + 128) >> 8;
                    let despill = ((230 - fg_a) * 64) / 204; // 0..=64 (<= 25% chroma pull toward luma)
                    let inv_d = 256 - despill;
                    fb = (fb * inv_d + y_fg * despill + 128) >> 8;
                    fg = (fg * inv_d + y_fg * despill + 128) >> 8;
                    fr = (fr * inv_d + y_fg * despill + 128) >> 8;
                }
                bgra[idx] = (((fb * fg_a + bg_b * bg_a + 127) * 257) >> 16) as u8;
                bgra[idx + 1] = (((fg * fg_a + bg_g * bg_a + 127) * 257) >> 16) as u8;
                bgra[idx + 2] = (((fr * fg_a + bg_r * bg_a + 127) * 257) >> 16) as u8;
            }
        }
        return;
    }

    // 3. Build foreground-excluded premultiplied background `[B*bg_w, G*bg_w, R*bg_w, bg_w]`.
    //    Foreground pixels (`fg_alpha >= 224`) get exact weight `0`, making foreground color
    //    bleed / haloing into the blurred background mathematically impossible.
    for i in 0..ds4_pixels {
        let fg = scratch.matte_ds4[i] as u32;
        let bg_w: u16 = if fg >= 224 {
            0
        } else if fg == 0 {
            255
        } else {
            (((224 - fg) * 255 + 112) / 224) as u16
        };
        let si = i * 3;
        let di = i * 4;
        scratch.bg_ds4_a[di] = scratch.blur_ds4_a[si] as u16 * bg_w;
        scratch.bg_ds4_a[di + 1] = scratch.blur_ds4_a[si + 1] as u16 * bg_w;
        scratch.bg_ds4_a[di + 2] = scratch.blur_ds4_a[si + 2] as u16 * bg_w;
        scratch.bg_ds4_a[di + 3] = bg_w;
    }

    // Level 1 (1/4-res): 2 premultiplied Kawase passes.
    kawase_pass_bg_u16(&scratch.bg_ds4_a, &mut scratch.bg_ds4_b, ds4_w, ds4_h, 1);
    kawase_pass_bg_u16(&scratch.bg_ds4_b, &mut scratch.bg_ds4_a, ds4_w, ds4_h, 2);

    // Level 2 (1/8-res): downsample + 2..3 premultiplied Kawase passes blended continuously
    // with `eff_amount` for creamy optical bokeh.
    if ds4_w >= 2 && ds4_h >= 2 && eff_amount > 0.20 {
        let ds8_w = (ds4_w / 2).max(1);
        let ds8_h = (ds4_h / 2).max(1);
        let ds8_elems = ds8_w * ds8_h * 4;
        scratch.bg_ds8_a.resize(ds8_elems, 0);
        scratch.bg_ds8_b.resize(ds8_elems, 0);

        let ds4_row_elems = ds4_w * 4;
        let ds8_row_elems = ds8_w * 4;
        for dy in 0..ds8_h {
            let sy0 = (dy * 2).min(ds4_h - 1);
            let sy1 = (dy * 2 + 1).min(ds4_h - 1);
            let r0 = &scratch.bg_ds4_a[sy0 * ds4_row_elems..(sy0 + 1) * ds4_row_elems];
            let r1 = &scratch.bg_ds4_a[sy1 * ds4_row_elems..(sy1 + 1) * ds4_row_elems];
            let out_row = &mut scratch.bg_ds8_a[dy * ds8_row_elems..(dy + 1) * ds8_row_elems];
            for dx in 0..ds8_w {
                let sx0 = (dx * 2).min(ds4_w - 1) * 4;
                let sx1 = (dx * 2 + 1).min(ds4_w - 1) * 4;
                let di = dx * 4;
                for c in 0..4 {
                    let s = r0[sx0 + c] as u32
                        + r0[sx1 + c] as u32
                        + r1[sx0 + c] as u32
                        + r1[sx1 + c] as u32;
                    out_row[di + c] = ((s + 2) >> 2) as u16;
                }
            }
        }

        kawase_pass_bg_u16(&scratch.bg_ds8_a, &mut scratch.bg_ds8_b, ds8_w, ds8_h, 1);
        kawase_pass_bg_u16(&scratch.bg_ds8_b, &mut scratch.bg_ds8_a, ds8_w, ds8_h, 2);
        let ds8_src: &[u16] = if eff_amount > 0.65 {
            kawase_pass_bg_u16(&scratch.bg_ds8_a, &mut scratch.bg_ds8_b, ds8_w, ds8_h, 3);
            &scratch.bg_ds8_b
        } else {
            &scratch.bg_ds8_a
        };

        let deep_w = (((eff_amount - 0.20) / 0.80).clamp(0.0, 1.0) * 256.0).round() as u32;
        let inv_deep_w = 256 - deep_w;

        let ds8_w_step_q24 = ((ds8_w as u64) << 24) / (ds4_w as u64).max(1);
        let ds8_h_step_q24 = ((ds8_h as u64) << 24) / (ds4_h as u64).max(1);
        let max_ds8_x_fp = ((ds8_w - 1) as i64) * 256;
        let max_ds8_y_fp = ((ds8_h - 1) as i64) * 256;

        for dy in 0..ds4_h {
            let fy = ((((2 * dy as u64 + 1) * ds8_h_step_q24) >> 17) as i64 - 128)
                .clamp(0, max_ds8_y_fp);
            let y0 = (fy >> 8) as usize;
            let wy = (fy & 0xFF) as u32;
            let inv_wy = 256 - wy;
            let y1 = (y0 + 1).min(ds8_h - 1);

            let r0 = &ds8_src[y0 * ds8_row_elems..(y0 + 1) * ds8_row_elems];
            let r1 = &ds8_src[y1 * ds8_row_elems..(y1 + 1) * ds8_row_elems];
            let dst_row = &mut scratch.bg_ds4_a[dy * ds4_row_elems..(dy + 1) * ds4_row_elems];

            for dx in 0..ds4_w {
                let fx = ((((2 * dx as u64 + 1) * ds8_w_step_q24) >> 17) as i64 - 128)
                    .clamp(0, max_ds8_x_fp);
                let x0 = ((fx >> 8) as usize) * 4;
                let wx = (fx & 0xFF) as u32;
                let inv_wx = 256 - wx;
                let x1 = (((fx >> 8) as usize) + 1).min(ds8_w - 1) * 4;

                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;
                let di = dx * 4;

                for c in 0..4 {
                    let up = ((r0[x0 + c] as u64 * w00 as u64
                        + r0[x1 + c] as u64 * w10 as u64
                        + r1[x0 + c] as u64 * w01 as u64
                        + r1[x1 + c] as u64 * w11 as u64
                        + 32_768)
                        >> 16) as u32;
                    dst_row[di + c] =
                        ((dst_row[di + c] as u32 * inv_deep_w + up * deep_w + 128) >> 8) as u16;
                }
            }
        }
    }

    // Normalize premultiplied background `[B*w, G*w, R*w] / w` back into `scratch.blur_ds4_a`
    // using a precomputed Q16 reciprocal LUT (zero integer divisions per pixel).
    static RECIP_Q16: OnceLock<[u32; 256]> = OnceLock::new();
    let recip_lut = RECIP_Q16.get_or_init(|| {
        let mut t = [0u32; 256];
        for i in 1..256 {
            t[i] = ((1u32 << 16) + (i as u32 / 2)) / i as u32;
        }
        t
    });
    for i in 0..ds4_pixels {
        let bi = i * 4;
        let w_sum = scratch.bg_ds4_a[bi + 3] as usize;
        if w_sum > 0 && w_sum < 256 {
            let recip = recip_lut[w_sum];
            let si = i * 3;
            scratch.blur_ds4_a[si] =
                (((scratch.bg_ds4_a[bi] as u32 * recip) + 32_768) >> 16).min(255) as u8;
            scratch.blur_ds4_a[si + 1] =
                (((scratch.bg_ds4_a[bi + 1] as u32 * recip) + 32_768) >> 16).min(255) as u8;
            scratch.blur_ds4_a[si + 2] =
                (((scratch.bg_ds4_a[bi + 2] as u32 * recip) + 32_768) >> 16).min(255) as u8;
        } else if w_sum >= 256 {
            let half = w_sum as u32 >> 1;
            let ws = w_sum as u32;
            let si = i * 3;
            scratch.blur_ds4_a[si] = ((scratch.bg_ds4_a[bi] as u32 + half) / ws).min(255) as u8;
            scratch.blur_ds4_a[si + 1] =
                ((scratch.bg_ds4_a[bi + 1] as u32 + half) / ws).min(255) as u8;
            scratch.blur_ds4_a[si + 2] =
                ((scratch.bg_ds4_a[bi + 2] as u32 + half) / ws).min(255) as u8;
        }
    }

    // 4. Precompute horizontal bilinear upsample indices for 1/4-res -> full-res composite.
    scratch.blur_x0.resize(w, 0);
    scratch.blur_x1.resize(w, 0);
    scratch.blur_wx.resize(w, 0);
    scratch.matte_px0.resize(w, 0);
    scratch.matte_px1.resize(w, 0);

    let max_ds_x_fp = ((ds4_w - 1) as i64) * 256;
    let max_ds_y_fp = ((ds4_h - 1) as i64) * 256;
    let ds4_w_step_q24 = ((ds4_w as u64) << 24) / (w as u64).max(1);
    let ds4_h_step_q24 = ((ds4_h as u64) << 24) / (h as u64).max(1);
    for x in 0..w {
        let fx = ((((2 * x as u64 + 1) * ds4_w_step_q24) >> 17) as i64 - 128).clamp(0, max_ds_x_fp);
        let x0 = (fx >> 8) as usize;
        let x1 = (x0 + 1).min(ds4_w - 1);
        scratch.blur_x0[x] = x0 * 3;
        scratch.blur_x1[x] = x1 * 3;
        scratch.blur_wx[x] = (fx & 0xFF) as u16;
        scratch.matte_px0[x] = x0;
        scratch.matte_px1[x] = x1;
    }

    // 5. Composite full-res BGRA with edge-aware joint-bilateral matte refinement on boundaries.
    //    Pure-foreground interiors (`a00..a11 == 255`) skip immediately for bit-exact sharpness.
    let eff_u32 = (eff_amount * 256.0).round() as u32;
    let blurred = &scratch.blur_ds4_a;
    let matte_ds4 = &scratch.matte_ds4;
    let luma_ds4 = &scratch.luma_ds4;
    let chroma_ds4 = &scratch.chroma_ds4;
    let blur_x0 = &scratch.blur_x0;
    let blur_x1 = &scratch.blur_x1;
    let blur_wx = &scratch.blur_wx;
    let matte_px0 = &scratch.matte_px0;
    let matte_px1 = &scratch.matte_px1;

    for y in 0..h {
        let row_offset = y * row_bytes;

        let fy = ((((2 * y as u64 + 1) * ds4_h_step_q24) >> 17) as i64 - 128).clamp(0, max_ds_y_fp);
        let y0 = (fy >> 8) as usize;
        let wy = (fy & 0xFF) as u32;
        let inv_wy = 256 - wy;
        let y1 = (y0 + 1).min(ds4_h - 1);

        let b_row0 = &blurred[y0 * ds4_row_bytes..(y0 + 1) * ds4_row_bytes];
        let b_row1 = &blurred[y1 * ds4_row_bytes..(y1 + 1) * ds4_row_bytes];
        let m_row0 = &matte_ds4[y0 * ds4_w..(y0 + 1) * ds4_w];
        let m_row1 = &matte_ds4[y1 * ds4_w..(y1 + 1) * ds4_w];
        let l_row0 = &luma_ds4[y0 * ds4_w..(y0 + 1) * ds4_w];
        let l_row1 = &luma_ds4[y1 * ds4_w..(y1 + 1) * ds4_w];
        let c_row0 = &chroma_ds4[y0 * ds4_w..(y0 + 1) * ds4_w];
        let c_row1 = &chroma_ds4[y1 * ds4_w..(y1 + 1) * ds4_w];

        for x in 0..w {
            let mx0 = matte_px0[x];
            let mx1 = matte_px1[x];
            let a00 = m_row0[mx0];
            let a10 = m_row0[mx1];
            let a01 = m_row1[mx0];
            let a11 = m_row1[mx1];

            // Fast path 1: pure foreground -> leave pixel 100% untouched.
            if a00 == 255 && a10 == 255 && a01 == 255 && a11 == 255 {
                continue;
            }

            let wx = blur_wx[x] as u32;
            let inv_wx = 256 - wx;
            let w00 = inv_wx * inv_wy;
            let w10 = wx * inv_wy;
            let w01 = inv_wx * wy;
            let w11 = wx * wy;

            let idx = row_offset + x * 4;

            let blend_u32 = if a00 == 0 && a10 == 0 && a01 == 0 && a11 == 0 {
                // Fast path 2: pure background -> full continuous blur amount.
                eff_u32
            } else {
                let fg_alpha = refine_fg_alpha_4tap(
                    bgra[idx],
                    bgra[idx + 1],
                    bgra[idx + 2],
                    a00,
                    a10,
                    a01,
                    a11,
                    l_row0[mx0],
                    l_row0[mx1],
                    l_row1[mx0],
                    l_row1[mx1],
                    c_row0[mx0],
                    c_row0[mx1],
                    c_row1[mx0],
                    c_row1[mx1],
                    w00,
                    w10,
                    w01,
                    w11,
                    range_lut,
                );
                let bg_alpha = 255u32.saturating_sub(fg_alpha);
                ((bg_alpha * eff_u32 + 127) * 257) >> 16
            };

            if blend_u32 == 0 {
                continue;
            }

            let x0 = blur_x0[x];
            let x1 = blur_x1[x];

            let bb = (b_row0[x0] as u32 * w00
                + b_row0[x1] as u32 * w10
                + b_row1[x0] as u32 * w01
                + b_row1[x1] as u32 * w11
                + 32_768)
                >> 16;
            let bg = (b_row0[x0 + 1] as u32 * w00
                + b_row0[x1 + 1] as u32 * w10
                + b_row1[x0 + 1] as u32 * w01
                + b_row1[x1 + 1] as u32 * w11
                + 32_768)
                >> 16;
            let br = (b_row0[x0 + 2] as u32 * w00
                + b_row0[x1 + 2] as u32 * w10
                + b_row1[x0 + 2] as u32 * w01
                + b_row1[x1 + 2] as u32 * w11
                + 32_768)
                >> 16;

            let inv = 256 - blend_u32;
            bgra[idx] = ((bgra[idx] as u32 * inv + bb * blend_u32 + 128) >> 8) as u8;
            bgra[idx + 1] = ((bgra[idx + 1] as u32 * inv + bg * blend_u32 + 128) >> 8) as u8;
            bgra[idx + 2] = ((bgra[idx + 2] as u32 * inv + br * blend_u32 + 128) >> 8) as u8;
        }
    }
}

/* ------------------------------------------------------------------ */
/* One-Euro Filter & Auto-Framing Digital Pan/Crop                    */
/* ------------------------------------------------------------------ */

/// Adaptive low-pass filter (Casiez et al., CHI 2012) that stays rock-steady when
/// stationary (`min_cutoff`) and responds quickly without lag during rapid motion (`beta`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OneEuroFilter {
    pub min_cutoff: f32,
    pub beta: f32,
    pub d_cutoff: f32,
    prev_x: Option<f32>,
    #[serde(default)]
    prev_raw_x: Option<f32>,
    prev_dx: f32,
}

impl Default for OneEuroFilter {
    fn default() -> Self {
        Self::new(0.6, 0.04, 1.0)
    }
}

impl OneEuroFilter {
    pub fn new(min_cutoff: f32, beta: f32, d_cutoff: f32) -> Self {
        Self {
            min_cutoff: min_cutoff.max(1e-3),
            beta: beta.max(0.0),
            d_cutoff: d_cutoff.max(1e-3),
            prev_x: None,
            prev_raw_x: None,
            prev_dx: 0.0,
        }
    }

    pub fn with_initial(min_cutoff: f32, beta: f32, d_cutoff: f32, initial: f32) -> Self {
        let mut f = Self::new(min_cutoff, beta, d_cutoff);
        f.prev_x = Some(initial);
        f.prev_raw_x = Some(initial);
        f
    }

    /// Resets the internal filter state completely (next `filter()` seeds directly).
    pub fn reset(&mut self) {
        self.prev_x = None;
        self.prev_raw_x = None;
        self.prev_dx = 0.0;
    }

    /// Resets the filter to a known resting position with zero velocity.
    pub fn reset_to(&mut self, value: f32) {
        self.prev_x = Some(value);
        self.prev_raw_x = Some(value);
        self.prev_dx = 0.0;
    }

    #[inline]
    fn smoothing_alpha(cutoff_hz: f32, dt_secs: f32) -> f32 {
        // Exact continuous-time 1-pole exponential low-pass alpha for frame-rate invariance.
        let exponent = -2.0 * std::f32::consts::PI * cutoff_hz.max(1e-4) * dt_secs.max(1e-4);
        (1.0 - exponent.exp()).clamp(0.0, 1.0)
    }

    /// Filters a new raw sample `x` over elapsed interval `dt_secs`.
    pub fn filter(&mut self, x: f32, dt_secs: f32) -> f32 {
        let dt = dt_secs.clamp(1e-4, 1.0);
        let Some(prev) = self.prev_x else {
            self.prev_x = Some(x);
            self.prev_raw_x = Some(x);
            self.prev_dx = 0.0;
            return x;
        };

        let prev_raw = self.prev_raw_x.unwrap_or(prev);
        let dx = (x - prev_raw) / dt;
        let a_d = Self::smoothing_alpha(self.d_cutoff, dt);
        let dx_hat = a_d * dx + (1.0 - a_d) * self.prev_dx;

        let cutoff = self.min_cutoff + self.beta * dx_hat.abs();
        let a = Self::smoothing_alpha(cutoff, dt);
        let x_hat = a * x + (1.0 - a) * prev;

        self.prev_x = Some(x_hat);
        self.prev_raw_x = Some(x);
        self.prev_dx = dx_hat;
        x_hat
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Sub-pixel floating-point crop window for jitter-free BGRA digital pan/zoom.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropRectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl From<CropRect> for CropRectF {
    fn from(r: CropRect) -> Self {
        Self {
            x: r.x as f32,
            y: r.y as f32,
            width: r.width as f32,
            height: r.height as f32,
        }
    }
}

impl From<&CropRect> for CropRectF {
    fn from(r: &CropRect) -> Self {
        (*r).into()
    }
}

impl From<&CropRectF> for CropRectF {
    fn from(r: &CropRectF) -> Self {
        *r
    }
}

/// A named local crop/zoom starting point for the preview and virtual camera.
///
/// A preset is only a starting point for [`AutoFramingTracker`]: it sets the
/// target crop the same way a gesture zoom override does, and the user can
/// adjust framing manually afterwards. It does not change the wire protocol
/// or the phone's lens zoom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FramingPreset {
    /// Wide uncropped desk view: `1.0x` at the frame centre.
    #[default]
    DeskSetup,
    /// Tight head-and-shoulders view: `1.8x`, centre slightly above middle.
    Headshot,
    /// Board-filling view: `1.3x` at the frame centre.
    Whiteboard,
}

impl FramingPreset {
    pub fn all() -> &'static [Self] {
        &[Self::DeskSetup, Self::Headshot, Self::Whiteboard]
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::DeskSetup => "Desk Setup",
            Self::Headshot => "Headshot",
            Self::Whiteboard => "Whiteboard",
        }
    }

    /// Stable string used in the persisted settings file.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DeskSetup => "desk_setup",
            Self::Headshot => "headshot",
            Self::Whiteboard => "whiteboard",
        }
    }

    pub fn from_str_opt(value: &str) -> Option<Self> {
        match value {
            "desk_setup" => Some(Self::DeskSetup),
            "headshot" => Some(Self::Headshot),
            "whiteboard" => Some(Self::Whiteboard),
            _ => None,
        }
    }

    /// Local crop zoom for this preset, inside the tracker's `1.0..=2.5` range.
    pub fn target_zoom(&self) -> f32 {
        match self {
            Self::DeskSetup => 1.0,
            Self::Headshot => 1.8,
            Self::Whiteboard => 1.3,
        }
    }

    /// Normalised crop centre for this preset. The headshot centre sits
    /// slightly above the middle so the eyes land in the upper third and
    /// shoulders stay in frame, matching the tracker's headroom bias.
    pub fn target_center(&self) -> (f32, f32) {
        match self {
            Self::DeskSetup => (0.50, 0.50),
            Self::Headshot => (0.50, 0.42),
            Self::Whiteboard => (0.50, 0.50),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoFramingTracker {
    pub target_center_x: f32,
    pub target_center_y: f32,
    pub current_center_x: f32,
    pub current_center_y: f32,
    pub zoom: f32,
    pub smoothing: f32,
    #[serde(default)]
    pub target_zoom: f32,
    #[serde(default)]
    pub tracking_locked: bool,
    #[serde(default)]
    pub face_detected: bool,
    #[serde(default)]
    pub last_face: Option<crate::face_detect::FaceRect>,
    /// Elapsed milliseconds since the last confirmed face detection (for smooth 2.5s return).
    #[serde(default)]
    pub no_face_ms: u32,
    /// True when the user explicitly overrode zoom via gesture (`toggle_zoom` / `set_zoom`).
    #[serde(default)]
    pub zoom_override: bool,
    #[serde(skip)]
    no_face_dt_accounted: bool,
    #[serde(default)]
    filter_x: OneEuroFilter,
    #[serde(default)]
    filter_y: OneEuroFilter,
    #[serde(default = "default_zoom_one_euro")]
    filter_zoom: OneEuroFilter,
}

fn default_zoom_one_euro() -> OneEuroFilter {
    OneEuroFilter::with_initial(0.45, 0.35, 1.0, 1.0)
}

impl Default for AutoFramingTracker {
    fn default() -> Self {
        Self::new(1.20, 0.12)
    }
}

/// Milliseconds without a detected face before auto-framing smoothly eases back to `1.0x @ (0.5, 0.5)`.
const LOST_FACE_RETURN_MS: u32 = 2500;
/// Minimum change in desired auto-zoom required to update `target_zoom` (prevents zoom breathing).
const AUTO_ZOOM_DEADBAND: f32 = 0.06;

impl AutoFramingTracker {
    pub fn new(zoom: f32, smoothing: f32) -> Self {
        let z = zoom.clamp(1.0, 2.5);
        Self {
            target_center_x: 0.50,
            target_center_y: 0.50,
            current_center_x: 0.50,
            current_center_y: 0.50,
            zoom: z,
            target_zoom: z,
            smoothing: smoothing.clamp(0.01, 1.0),
            tracking_locked: false,
            face_detected: false,
            last_face: None,
            no_face_ms: 0,
            zoom_override: false,
            no_face_dt_accounted: false,
            filter_x: OneEuroFilter::with_initial(0.6, 0.04, 1.0, 0.50),
            filter_y: OneEuroFilter::with_initial(0.6, 0.04, 1.0, 0.50),
            filter_zoom: OneEuroFilter::with_initial(0.45, 0.35, 1.0, z),
        }
    }

    /// Completely resets tracker position, zoom, lock state, One-Euro filters, and cached face.
    pub fn reset(&mut self) {
        self.target_center_x = 0.50;
        self.target_center_y = 0.50;
        self.current_center_x = 0.50;
        self.current_center_y = 0.50;
        self.zoom = 1.0;
        self.target_zoom = 1.0;
        self.tracking_locked = false;
        self.face_detected = false;
        self.last_face = None;
        self.no_face_ms = 0;
        self.zoom_override = false;
        self.no_face_dt_accounted = false;
        self.filter_x.reset_to(0.50);
        self.filter_y.reset_to(0.50);
        self.filter_zoom.reset_to(1.0);
    }

    /// Sets the target center normalized coordinates (0.0 to 1.0).
    pub fn set_target(&mut self, x: f32, y: f32) {
        if self.tracking_locked {
            return;
        }
        self.target_center_x = x.clamp(0.15, 0.85);
        self.target_center_y = y.clamp(0.15, 0.85);
    }

    /// Computes NVIDIA-Broadcast-style head-and-shoulders target zoom from upright face height.
    ///
    /// Aims for the face occupying ~38% of the cropped frame height, clamped to `[1.25, 2.35]`.
    #[inline]
    pub fn compute_desired_zoom(upright_face_h: f32) -> f32 {
        (0.38 / upright_face_h.clamp(0.10, 0.55)).clamp(1.25, 2.35)
    }

    /// Updates the auto-framing target from an optional detected face, using explicit upright
    /// face height (pre-`unrotate` height so 90°/270° rotated feeds compute true vertical scale
    /// for the desired zoom) and elapsed milliseconds `dt_ms` for lost-face smooth return.
    /// The `face` itself is already in raw source space (post-`unrotate`), so the headroom
    /// offsets below must use `face.height` — the height along the face's own y axis — not
    /// the upright height; mixing the two skews the offsets on 90°/270° feeds.
    pub fn update_face_with_dt(
        &mut self,
        face: Option<crate::face_detect::FaceRect>,
        upright_face_h: Option<f32>,
        dt_ms: u32,
    ) {
        self.update_face_internal(face, upright_face_h, Some(dt_ms));
    }

    /// Connects a detected face to the auto-framing target (compatibility wrapper).
    ///
    /// When tracking is unlocked and a face is detected, updates `target_zoom` (unless overridden
    /// by a gesture), `target_center_x`, and headroom-biased `target_center_y` with deadband
    /// hysteresis. When `face` is `None`, clears stale `last_face` so downstream effects do not
    /// freeze on outdated coordinates.
    pub fn update_face(&mut self, face: Option<crate::face_detect::FaceRect>) {
        self.update_face_internal(face, face.map(|f| f.height), None);
    }

    fn update_face_internal(
        &mut self,
        face: Option<crate::face_detect::FaceRect>,
        upright_face_h: Option<f32>,
        dt_ms: Option<u32>,
    ) {
        if let Some(f) = face {
            self.face_detected = true;
            self.last_face = Some(f);
            self.no_face_ms = 0;
            self.no_face_dt_accounted = false;

            if !self.tracking_locked {
                let face_h = upright_face_h.unwrap_or(f.height).clamp(0.05, 0.90);

                // Dynamic NVIDIA-Broadcast-style auto-zoom unless user overrode zoom via gesture.
                if !self.zoom_override {
                    let desired_zoom = Self::compute_desired_zoom(face_h);
                    if (desired_zoom - self.target_zoom).abs() > AUTO_ZOOM_DEADBAND {
                        self.target_zoom = desired_zoom;
                    }
                }

                // Head-and-shoulders headroom bias: shift framing center downward so eyes sit in
                // the upper ~38-42% of the crop with shoulders visible, while clamping so the top
                // of the head (`f.y - 0.12 * f.height`) is never clipped above the crop window.
                // `f` is in raw source space, so these y-axis offsets use `f.height`; the
                // upright `face_h` above is only for the zoom scale (see `update_face_with_dt`).
                let eff_zoom = self.target_zoom.max(1.0);
                let head_top = (f.y - 0.12 * f.height).max(0.0);
                let max_target_y = (head_top + 0.5 / eff_zoom).clamp(0.15, 0.85);
                let desired_y = (f.center_y + f.height * 0.24).clamp(0.15, max_target_y);

                // Apply 1.5% deadband to eliminate micro-jitter
                let dx = (f.center_x - self.target_center_x).abs();
                let dy = (desired_y - self.target_center_y).abs();
                if dx > 0.015 || dy > 0.015 {
                    self.set_target(f.center_x, desired_y);
                }
            }
        } else {
            self.face_detected = false;
            self.last_face = None;
            if let Some(ms) = dt_ms {
                self.no_face_ms = self.no_face_ms.saturating_add(ms);
                self.no_face_dt_accounted = true;
                self.maybe_apply_lost_face_return();
            } else {
                self.no_face_dt_accounted = false;
            }
        }
    }

    #[inline]
    fn maybe_apply_lost_face_return(&mut self) {
        if !self.tracking_locked && self.no_face_ms >= LOST_FACE_RETURN_MS {
            self.target_center_x = 0.50;
            self.target_center_y = 0.50;
            self.target_zoom = 1.0;
            self.zoom_override = false;
        }
    }

    /// Toggles the tracking lock (pause/resume face tracking).
    pub fn toggle_tracking_lock(&mut self) -> bool {
        self.tracking_locked = !self.tracking_locked;
        self.tracking_locked
    }

    /// Sets the tracking lock state.
    pub fn set_tracking_locked(&mut self, locked: bool) {
        self.tracking_locked = locked;
    }

    /// Returns true if face tracking is locked.
    pub fn is_tracking_locked(&self) -> bool {
        self.tracking_locked
    }

    /// Returns true if a manual/gesture zoom override is active.
    pub fn is_zoom_overridden(&self) -> bool {
        self.zoom_override
    }

    /// Clears any manual/gesture zoom override so automatic face-size framing resumes.
    pub fn clear_zoom_override(&mut self) {
        self.zoom_override = false;
    }

    /// Sets the target zoom factor (1.0 to 2.5) and marks a manual/gesture zoom override.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.target_zoom = zoom.clamp(1.0, 2.5);
        self.zoom_override = true;
    }

    /// Toggles zoom between two levels (e.g. 1.0x and 2.0x) and marks a gesture zoom override.
    pub fn toggle_zoom(&mut self, low: f32, high: f32) -> f32 {
        let low = low.clamp(1.0, 2.5);
        let high = high.clamp(1.0, 2.5);
        if (self.zoom - low).abs() < (self.zoom - high).abs() {
            self.set_zoom(high);
            high
        } else {
            self.set_zoom(low);
            low
        }
    }

    /// Applies a named framing preset as the crop starting point.
    ///
    /// Sets the target zoom (marked as a manual override, so face-size
    /// auto-zoom does not immediately replace it) and the target centre,
    /// clamped to the same `0.15..=0.85` bounds as [`Self::set_target`].
    /// When tracking is locked the smoothed current centre stays frozen
    /// until unlock, exactly as with a manual target change. This is a
    /// starting point only: the user can move framing manually afterwards.
    pub fn apply_framing_preset(&mut self, preset: FramingPreset) {
        let (center_x, center_y) = preset.target_center();
        self.target_center_x = center_x.clamp(0.15, 0.85);
        self.target_center_y = center_y.clamp(0.15, 0.85);
        self.set_zoom(preset.target_zoom());
    }

    /// Resets framing target to uncropped center (0.50, 0.50), zoom to 1.0x, and clears overrides.
    pub fn reset_framing(&mut self) {
        self.target_center_x = 0.50;
        self.target_center_y = 0.50;
        self.target_zoom = 1.0;
        self.zoom_override = false;
        self.tracking_locked = false;
        self.no_face_ms = 0;
    }

    /// Handles a detected hand gesture event.
    pub fn handle_gesture(&mut self, event: &crate::gesture::GestureEvent) -> Option<&'static str> {
        if !event.triggered {
            return None;
        }
        match event.gesture {
            crate::gesture::HandGesture::OpenPalm => {
                let locked = self.toggle_tracking_lock();
                if locked {
                    Some("Tracking Locked")
                } else {
                    Some("Tracking Unlocked")
                }
            }
            crate::gesture::HandGesture::PeaceV => {
                self.toggle_zoom(1.0, 2.0);
                Some("Zoom Toggled (1.0x / 2.0x)")
            }
            crate::gesture::HandGesture::IndexPoint => {
                self.set_zoom(1.5);
                Some("☝ Index: 1.5x Zoom")
            }
            crate::gesture::HandGesture::ShakaCall => {
                self.reset_framing();
                Some("🤙 Shaka: Framing & Zoom Reset")
            }
            crate::gesture::HandGesture::PinchOk => {
                self.set_zoom(2.2);
                Some("🤏 Pinch: 2.2x Macro")
            }
            crate::gesture::HandGesture::ThumbsUp => {
                self.toggle_zoom(1.0, 2.0);
                Some("👍 Thumbs Up: Zoom Toggled (1.0x / 2.0x)")
            }
            crate::gesture::HandGesture::Fist => {
                self.set_tracking_locked(false);
                self.set_zoom(1.);
                Some("Wide · 1×")
            }
            crate::gesture::HandGesture::Three => {
                self.set_zoom(1.25);
                Some("Three · 1.25×")
            }
            crate::gesture::HandGesture::Love => {
                self.set_zoom(1.75);
                Some("Love · 1.75×")
            }
            crate::gesture::HandGesture::Horns => Some("Autofocus requested"),
            crate::gesture::HandGesture::None => None,
        }
    }

    /// Processes a video frame with face detection and updates the target tracking center.
    pub fn process_frame(
        &mut self,
        detector: &mut crate::face_detect::FaceDetector,
        bgra: &[u8],
        width: usize,
        height: usize,
    ) -> Option<crate::face_detect::FaceRect> {
        let face = detector.detect(bgra, width, height);
        self.update_face(face);
        face
    }

    /// Advances the One-Euro filter toward the target center and target zoom
    /// assuming a nominal 30 FPS step (`dt_secs = 1.0 / 30.0`).
    pub fn step(&mut self) {
        self.step_with_dt(None, 1.0 / 30.0);
    }

    /// Frame-rate independent One-Euro filter step with optional fresh face target
    /// and elapsed delta time in seconds.
    pub fn step_manual_zoom(&mut self, dt: f32) {
        if dt.is_finite() && dt > 0. {
            self.zoom = self
                .filter_zoom
                .filter(self.target_zoom, dt.min(0.25))
                .clamp(1., 2.5);
        }
    }
    pub fn step_with_dt(&mut self, face: Option<crate::face_detect::FaceRect>, dt_secs: f32) {
        let dt = dt_secs.clamp(0.0, 1.0);
        let dt_ms = (dt * 1000.0).round() as u32;
        if let Some(f) = face {
            self.update_face_with_dt(Some(f), Some(f.height), dt_ms);
        } else if !self.face_detected {
            if self.no_face_dt_accounted {
                self.no_face_dt_accounted = false;
            } else if dt_ms > 0 {
                self.no_face_ms = self.no_face_ms.saturating_add(dt_ms);
                self.maybe_apply_lost_face_return();
            }
        }

        if dt <= 0.0 {
            return;
        }

        if !self.tracking_locked {
            self.current_center_x = self
                .filter_x
                .filter(self.target_center_x, dt)
                .clamp(0.0, 1.0);
            self.current_center_y = self
                .filter_y
                .filter(self.target_center_y, dt)
                .clamp(0.0, 1.0);
            self.zoom = self
                .filter_zoom
                .filter(self.target_zoom, dt)
                .clamp(1.0, 2.5);
        }
    }

    /// Computes the sub-pixel floating-point crop rectangle matching the original aspect ratio
    /// without `& !1` integer micro-judder.
    pub fn compute_crop_f32(&self, src_width: u32, src_height: u32) -> CropRectF {
        if self.zoom <= 1.001 || src_width == 0 || src_height == 0 {
            return CropRectF {
                x: 0.0,
                y: 0.0,
                width: src_width as f32,
                height: src_height as f32,
            };
        }

        let sw = src_width as f32;
        let sh = src_height as f32;
        let crop_w = (sw / self.zoom).clamp(16.0_f32.min(sw), sw);
        let crop_h = (sh / self.zoom).clamp(16.0_f32.min(sh), sh);

        let max_x = (sw - crop_w).max(0.0);
        let max_y = (sh - crop_h).max(0.0);
        let x = (self.current_center_x * sw - crop_w * 0.5).clamp(0.0, max_x);
        let y = (self.current_center_y * sh - crop_h * 0.5).clamp(0.0, max_y);

        CropRectF {
            x,
            y,
            width: crop_w,
            height: crop_h,
        }
    }

    /// Computes the even-pixel-aligned integer cropped sub-rectangle matching the original aspect ratio.
    pub fn compute_crop(&self, src_width: u32, src_height: u32) -> CropRect {
        if self.zoom <= 1.001 || src_width == 0 || src_height == 0 {
            return CropRect {
                x: 0,
                y: 0,
                width: src_width,
                height: src_height,
            };
        }

        let crop_w = ((src_width as f32 / self.zoom).round() as u32).max(16) & !1;
        let crop_h = ((src_height as f32 / self.zoom).round() as u32).max(16) & !1;

        let center_px_x = (self.current_center_x * src_width as f32).round() as i32;
        let center_px_y = (self.current_center_y * src_height as f32).round() as i32;

        let mut x = center_px_x - (crop_w as i32 / 2);
        let mut y = center_px_y - (crop_h as i32 / 2);

        if x < 0 {
            x = 0;
        } else if x + crop_w as i32 > src_width as i32 {
            x = (src_width as i32 - crop_w as i32).max(0);
        }

        if y < 0 {
            y = 0;
        } else if y + crop_h as i32 > src_height as i32 {
            y = (src_height as i32 - crop_h as i32).max(0);
        }

        CropRect {
            x: (x as u32) & !1,
            y: (y as u32) & !1,
            width: crop_w,
            height: crop_h,
        }
    }

    /// Crops and bilinear-rescales a BGRA source image into a destination buffer with sub-pixel
    /// floating-point crop origin (`CropRectF` or `CropRect`), constant opaque alpha `0xFF`, and
    /// zero per-frame allocations once `scratch` is warmed up.
    #[allow(clippy::too_many_arguments)]
    pub fn crop_bgra_with_scratch(
        src: &[u8],
        src_w: usize,
        src_h: usize,
        crop: impl Into<CropRectF>,
        dst: &mut [u8],
        dst_w: usize,
        dst_h: usize,
        scratch: &mut EffectsScratch,
    ) {
        let crop = crop.into();
        if src_w == 0
            || src_h == 0
            || dst_w == 0
            || dst_h == 0
            || crop.width <= 0.0
            || crop.height <= 0.0
        {
            return;
        }
        let Some(src_bytes) = src_w.checked_mul(src_h).and_then(|p| p.checked_mul(4)) else {
            return;
        };
        let Some(dst_bytes) = dst_w.checked_mul(dst_h).and_then(|p| p.checked_mul(4)) else {
            return;
        };
        if src.len() < src_bytes || dst.len() < dst_bytes {
            return;
        }

        let max_src_x = (src_w - 1) as f32;
        let max_src_y = (src_h - 1) as f32;
        let crop_x = crop.x.clamp(0.0, max_src_x);
        let crop_y = crop.y.clamp(0.0, max_src_y);
        let crop_w = crop.width.min(src_w as f32 - crop_x);
        let crop_h = crop.height.min(src_h as f32 - crop_y);
        if crop_w <= 0.0 || crop_h <= 0.0 {
            return;
        }

        // Fast 1:1 copy only when origin is integer-aligned and dimensions match exactly.
        let int_aligned =
            (crop_x - crop_x.round()).abs() < 1e-4 && (crop_y - crop_y.round()).abs() < 1e-4;
        if int_aligned
            && (crop_w - dst_w as f32).abs() < 1e-4
            && (crop_h - dst_h as f32).abs() < 1e-4
        {
            let ix = crop_x.round() as usize;
            let iy = crop_y.round() as usize;
            if ix + dst_w <= src_w && iy + dst_h <= src_h {
                let row_bytes = dst_w * 4;
                for dy in 0..dst_h {
                    let s_off = ((iy + dy) * src_w + ix) * 4;
                    let d_off = dy * row_bytes;
                    dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
                }
                return;
            }
        }

        scratch.scale_x0.resize(dst_w, 0);
        scratch.scale_x1.resize(dst_w, 0);
        scratch.scale_wx.resize(dst_w, 0);

        let inv_dst_w = crop_w / dst_w as f32;
        let inv_dst_h = crop_h / dst_h as f32;
        let max_x_fp = ((src_w - 1) as i64) * 256;
        let max_y_fp = ((src_h - 1) as i64) * 256;

        for dx in 0..dst_w {
            let fx = crop_x + (dx as f32 + 0.5) * inv_dst_w - 0.5;
            let fx_fp = ((fx * 256.0).round() as i64).clamp(0, max_x_fp);
            let x0 = (fx_fp >> 8) as usize;
            let wx = (fx_fp & 0xFF) as u16;
            let x1 = (x0 + 1).min(src_w - 1);
            scratch.scale_x0[dx] = x0 * 4;
            scratch.scale_x1[dx] = x1 * 4;
            scratch.scale_wx[dx] = wx;
        }

        let src_row_bytes = src_w * 4;
        let dst_row_bytes = dst_w * 4;

        for dy in 0..dst_h {
            let fy = crop_y + (dy as f32 + 0.5) * inv_dst_h - 0.5;
            let fy_fp = ((fy * 256.0).round() as i64).clamp(0, max_y_fp);
            let y0 = (fy_fp >> 8) as usize;
            let wy = (fy_fp & 0xFF) as u32;
            let inv_wy = 256 - wy;
            let y1 = (y0 + 1).min(src_h - 1);

            let row0 = &src[y0 * src_row_bytes..(y0 + 1) * src_row_bytes];
            let row1 = &src[y1 * src_row_bytes..(y1 + 1) * src_row_bytes];
            let dst_row = &mut dst[dy * dst_row_bytes..(dy + 1) * dst_row_bytes];
            let sx0s = &scratch.scale_x0[..dst_w];
            let sx1s = &scratch.scale_x1[..dst_w];
            let swxs = &scratch.scale_wx[..dst_w];

            for (dx, dst_px) in dst_row.chunks_exact_mut(4).enumerate() {
                let x0_off = sx0s[dx];
                let x1_off = sx1s[dx];
                let wx = swxs[dx] as u32;
                let inv_wx = 256 - wx;

                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;

                let s00 = &row0[x0_off..x0_off + 3];
                let s10 = &row0[x1_off..x1_off + 3];
                let s01 = &row1[x0_off..x0_off + 3];
                let s11 = &row1[x1_off..x1_off + 3];

                let b = s00[0] as u32 * w00
                    + s10[0] as u32 * w10
                    + s01[0] as u32 * w01
                    + s11[0] as u32 * w11;
                let g = s00[1] as u32 * w00
                    + s10[1] as u32 * w10
                    + s01[1] as u32 * w01
                    + s11[1] as u32 * w11;
                let r = s00[2] as u32 * w00
                    + s10[2] as u32 * w10
                    + s01[2] as u32 * w01
                    + s11[2] as u32 * w11;

                dst_px[0] = ((b + 32_768) >> 16) as u8;
                dst_px[1] = ((g + 32_768) >> 16) as u8;
                dst_px[2] = ((r + 32_768) >> 16) as u8;
                dst_px[3] = 0xFF;
            }
        }
    }

    /// Crops and bilinear-rescales a BGRA source image into a destination buffer.
    pub fn crop_bgra(
        src: &[u8],
        src_w: usize,
        src_h: usize,
        crop: impl Into<CropRectF>,
        dst: &mut [u8],
        dst_w: usize,
        dst_h: usize,
    ) {
        let crop_f = crop.into();
        thread_local! {
            static CROP_SCRATCH: std::cell::RefCell<EffectsScratch> =
                std::cell::RefCell::new(EffectsScratch::new());
        }
        let handled = CROP_SCRATCH.with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                Self::crop_bgra_with_scratch(
                    src,
                    src_w,
                    src_h,
                    crop_f,
                    dst,
                    dst_w,
                    dst_h,
                    &mut scratch,
                );
                true
            } else {
                false
            }
        });
        if !handled {
            let mut fallback = EffectsScratch::new();
            Self::crop_bgra_with_scratch(
                src,
                src_w,
                src_h,
                crop_f,
                dst,
                dst_w,
                dst_h,
                &mut fallback,
            );
        }
    }
}

/* ------------------------------------------------------------------ */
/* AVX2 / SSE2 SIMD BGRA -> NV12 Color Conversion (VCam Parity)       */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Copy)]
struct RgbToYuvCoeffs {
    yr: i16,
    yg: i16,
    yb: i16,
    ur: i16,
    ug: i16,
    ub: i16,
    vr: i16,
    vg: i16,
    vb: i16,
}

const BT709_TO_YUV: RgbToYuvCoeffs = RgbToYuvCoeffs {
    yr: 187,
    yg: 629,
    yb: 63,
    ur: -103,
    ug: -347,
    ub: 450,
    vr: 450,
    vg: -409,
    vb: -41,
};

const BT601_TO_YUV: RgbToYuvCoeffs = RgbToYuvCoeffs {
    yr: 263,
    yg: 516,
    yb: 100,
    ur: -152,
    ug: -298,
    ub: 450,
    vr: 450,
    vg: -377,
    vb: -73,
};

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn bgra_to_nv12_pair_scalar(
    row0: &[u8],
    row1: &[u8],
    y0_row: &mut [u8],
    y1_row: &mut [u8],
    uv_row: &mut [u8],
    start_col: usize,
    width: usize,
    c: RgbToYuvCoeffs,
) {
    let yr = c.yr as i32;
    let yg = c.yg as i32;
    let yb = c.yb as i32;
    let ur = c.ur as i32;
    let ug = c.ug as i32;
    let ub = c.ub as i32;
    let vr = c.vr as i32;
    let vg = c.vg as i32;
    let vb = c.vb as i32;

    let mut px = start_col;
    while px + 1 < width {
        let i0 = px * 4;
        let i1 = i0 + 4;

        let b00 = row0[i0] as i32;
        let g00 = row0[i0 + 1] as i32;
        let r00 = row0[i0 + 2] as i32;
        let b01 = row0[i1] as i32;
        let g01 = row0[i1 + 1] as i32;
        let r01 = row0[i1 + 2] as i32;

        let b10 = row1[i0] as i32;
        let g10 = row1[i0 + 1] as i32;
        let r10 = row1[i0 + 2] as i32;
        let b11 = row1[i1] as i32;
        let g11 = row1[i1 + 1] as i32;
        let r11 = row1[i1 + 2] as i32;

        y0_row[px] = (((yr * r00 + yg * g00 + yb * b00 + 512) >> 10) + 16).clamp(16, 235) as u8;
        y0_row[px + 1] = (((yr * r01 + yg * g01 + yb * b01 + 512) >> 10) + 16).clamp(16, 235) as u8;
        y1_row[px] = (((yr * r10 + yg * g10 + yb * b10 + 512) >> 10) + 16).clamp(16, 235) as u8;
        y1_row[px + 1] = (((yr * r11 + yg * g11 + yb * b11 + 512) >> 10) + 16).clamp(16, 235) as u8;

        let b = (b00 + b01 + b10 + b11 + 2) >> 2;
        let g = (g00 + g01 + g10 + g11 + 2) >> 2;
        let r = (r00 + r01 + r10 + r11 + 2) >> 2;

        let u = ((ur * r + ug * g + ub * b + 512) >> 10) + 128;
        let v = ((vr * r + vg * g + vb * b + 512) >> 10) + 128;

        uv_row[px] = u.clamp(16, 240) as u8;
        uv_row[px + 1] = v.clamp(16, 240) as u8;

        px += 2;
    }
}

/// Fused 2-row scalar BGRA -> NV12 conversion.
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
fn bgra_to_nv12_scalar(bgra: &[u8], w: usize, h: usize, out_nv12: &mut [u8], c: RgbToYuvCoeffs) {
    let luma_len = w * h;
    let nv12_len = luma_len + luma_len / 2;
    let (y_plane, uv_plane) = out_nv12[..nv12_len].split_at_mut(luma_len);
    let row_bgra = w * 4;

    for cy in 0..(h / 2) {
        let r0 = cy * 2;
        let row0 = &bgra[r0 * row_bgra..(r0 + 1) * row_bgra];
        let row1 = &bgra[(r0 + 1) * row_bgra..(r0 + 2) * row_bgra];
        let (y0_row, y1_rest) = y_plane[r0 * w..(r0 + 2) * w].split_at_mut(w);
        let uv_row = &mut uv_plane[cy * w..(cy + 1) * w];
        bgra_to_nv12_pair_scalar(row0, row1, y0_row, y1_rest, uv_row, 0, w, c);
    }
}

/// Fused 2-row AVX2 BGRA -> NV12 conversion processing 8 columns (16 pixels, 4 UV pairs) per
/// iteration with bit-exact parity to [`bgra_to_nv12_scalar`].
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn bgra_to_nv12_avx2(
    bgra: &[u8],
    w: usize,
    h: usize,
    out_nv12: &mut [u8],
    c: RgbToYuvCoeffs,
) {
    use std::arch::x86_64::*;

    let luma_len = w * h;
    let nv12_len = luma_len + luma_len / 2;
    let (y_plane, uv_plane) = out_nv12[..nv12_len].split_at_mut(luma_len);
    let row_bgra = w * 4;

    let coeff_y = _mm256_setr_epi16(
        c.yb, c.yg, c.yr, 0, c.yb, c.yg, c.yr, 0, c.yb, c.yg, c.yr, 0, c.yb, c.yg, c.yr, 0,
    );
    let coeff_u = _mm256_setr_epi16(
        c.ub, c.ug, c.ur, 0, c.ub, c.ug, c.ur, 0, c.ub, c.ug, c.ur, 0, c.ub, c.ug, c.ur, 0,
    );
    let coeff_v = _mm256_setr_epi16(
        c.vb, c.vg, c.vr, 0, c.vb, c.vg, c.vr, 0, c.vb, c.vg, c.vr, 0, c.vb, c.vg, c.vr, 0,
    );

    let v_512 = _mm256_set1_epi32(512);
    let v_16 = _mm256_set1_epi32(16);
    let v_128 = _mm256_set1_epi32(128);
    let v_235 = _mm256_set1_epi32(235);
    let v_240 = _mm256_set1_epi32(240);
    let v_2_i16 = _mm256_set1_epi16(2);
    let perm_y = _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7);
    let perm_uv = _mm256_setr_epi32(0, 2, 4, 6, 1, 3, 5, 7);

    let simd_w = w & !7usize;

    for cy in 0..(h / 2) {
        let r0 = cy * 2;
        let row0 = &bgra[r0 * row_bgra..(r0 + 1) * row_bgra];
        let row1 = &bgra[(r0 + 1) * row_bgra..(r0 + 2) * row_bgra];
        let (y0_row, y1_row) = y_plane[r0 * w..(r0 + 2) * w].split_at_mut(w);
        let uv_row = &mut uv_plane[cy * w..(cy + 1) * w];

        let r0_ptr = row0.as_ptr();
        let r1_ptr = row1.as_ptr();
        let y0_ptr = y0_row.as_mut_ptr();
        let y1_ptr = y1_row.as_mut_ptr();
        let uv_ptr = uv_row.as_mut_ptr();

        let mut px = 0usize;
        while px < simd_w {
            let off = px * 4;
            // Load 8 BGRA pixels from row 0 and 8 BGRA pixels from row 1 as i16.
            let v0a = _mm256_cvtepu8_epi16(_mm_loadu_si128(r0_ptr.add(off) as *const __m128i));
            let v0b = _mm256_cvtepu8_epi16(_mm_loadu_si128(r0_ptr.add(off + 16) as *const __m128i));
            let v1a = _mm256_cvtepu8_epi16(_mm_loadu_si128(r1_ptr.add(off) as *const __m128i));
            let v1b = _mm256_cvtepu8_epi16(_mm_loadu_si128(r1_ptr.add(off + 16) as *const __m128i));

            // Row 0 luma: 8 pixels -> 8 bytes.
            let y0a = _mm256_madd_epi16(v0a, coeff_y);
            let y0b = _mm256_madd_epi16(v0b, coeff_y);
            let y0_ord = _mm256_permutevar8x32_epi32(_mm256_hadd_epi32(y0a, y0b), perm_y);
            let y0_val = _mm256_min_epi32(
                v_235,
                _mm256_max_epi32(
                    v_16,
                    _mm256_add_epi32(
                        _mm256_srai_epi32::<10>(_mm256_add_epi32(y0_ord, v_512)),
                        v_16,
                    ),
                ),
            );
            let y0_p16 = _mm_packs_epi32(
                _mm256_castsi256_si128(y0_val),
                _mm256_extracti128_si256::<1>(y0_val),
            );
            let y0_p8 = _mm_packus_epi16(y0_p16, y0_p16);
            _mm_storel_epi64(y0_ptr.add(px) as *mut __m128i, y0_p8);

            // Row 1 luma: 8 pixels -> 8 bytes.
            let y1a = _mm256_madd_epi16(v1a, coeff_y);
            let y1b = _mm256_madd_epi16(v1b, coeff_y);
            let y1_ord = _mm256_permutevar8x32_epi32(_mm256_hadd_epi32(y1a, y1b), perm_y);
            let y1_val = _mm256_min_epi32(
                v_235,
                _mm256_max_epi32(
                    v_16,
                    _mm256_add_epi32(
                        _mm256_srai_epi32::<10>(_mm256_add_epi32(y1_ord, v_512)),
                        v_16,
                    ),
                ),
            );
            let y1_p16 = _mm_packs_epi32(
                _mm256_castsi256_si128(y1_val),
                _mm256_extracti128_si256::<1>(y1_val),
            );
            let y1_p8 = _mm_packus_epi16(y1_p16, y1_p16);
            _mm_storel_epi64(y1_ptr.add(px) as *mut __m128i, y1_p8);

            // Fused 2x2 chroma average on the same loaded registers (zero second memory pass).
            let sum_a = _mm256_add_epi16(v0a, v1a);
            let sum_b = _mm256_add_epi16(v0b, v1b);
            let quad_a = _mm256_add_epi16(sum_a, _mm256_srli_si256::<8>(sum_a));
            let quad_b = _mm256_add_epi16(sum_b, _mm256_srli_si256::<8>(sum_b));
            let quads = _mm256_unpacklo_epi64(quad_a, quad_b);
            let avg = _mm256_srli_epi16::<2>(_mm256_add_epi16(quads, v_2_i16));

            let u_pairs = _mm256_madd_epi16(avg, coeff_u);
            let v_pairs = _mm256_madd_epi16(avg, coeff_v);
            let uv_ord = _mm256_permutevar8x32_epi32(_mm256_hadd_epi32(u_pairs, v_pairs), perm_uv);
            let uv_val = _mm256_min_epi32(
                v_240,
                _mm256_max_epi32(
                    v_16,
                    _mm256_add_epi32(
                        _mm256_srai_epi32::<10>(_mm256_add_epi32(uv_ord, v_512)),
                        v_128,
                    ),
                ),
            );
            let uv_p16 = _mm_packs_epi32(
                _mm256_castsi256_si128(uv_val),
                _mm256_extracti128_si256::<1>(uv_val),
            );
            let uv_p8 = _mm_packus_epi16(uv_p16, uv_p16);
            _mm_storel_epi64(uv_ptr.add(px) as *mut __m128i, uv_p8);

            px += 8;
        }

        if px < w {
            bgra_to_nv12_pair_scalar(row0, row1, y0_row, y1_row, uv_row, px, w, c);
        }
    }
}

/// Fused 2-row SSE2 BGRA -> NV12 conversion processing 4 columns (8 pixels, 2 UV pairs) per
/// iteration for x86_64 CPUs without AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn bgra_to_nv12_sse2(
    bgra: &[u8],
    w: usize,
    h: usize,
    out_nv12: &mut [u8],
    c: RgbToYuvCoeffs,
) {
    use std::arch::x86_64::*;

    let luma_len = w * h;
    let nv12_len = luma_len + luma_len / 2;
    let (y_plane, uv_plane) = out_nv12[..nv12_len].split_at_mut(luma_len);
    let row_bgra = w * 4;

    let zero = _mm_setzero_si128();
    let coeff_y = _mm_setr_epi16(c.yb, c.yg, c.yr, 0, c.yb, c.yg, c.yr, 0);
    let coeff_u = _mm_setr_epi16(c.ub, c.ug, c.ur, 0, c.ub, c.ug, c.ur, 0);
    let coeff_v = _mm_setr_epi16(c.vb, c.vg, c.vr, 0, c.vb, c.vg, c.vr, 0);
    let v_512 = _mm_set1_epi32(512);
    let v_16 = _mm_set1_epi32(16);
    let v_128 = _mm_set1_epi32(128);
    let v_2_i16 = _mm_set1_epi16(2);
    let v_16_i16 = _mm_set1_epi16(16);
    let v_235_i16 = _mm_set1_epi16(235);
    let v_240_i16 = _mm_set1_epi16(240);

    let simd_w = w & !3usize;

    #[inline(always)]
    unsafe fn hadd_pairs_sse2(a: __m128i, b: __m128i) -> __m128i {
        // a = [BG0, R0, BG1, R1], b = [BG2, R2, BG3, R3]
        // evens = [BG0, BG1, BG2, BG3], odds = [R0, R1, R2, R3]
        let evens = _mm_castps_si128(_mm_shuffle_ps::<0x88>(
            _mm_castsi128_ps(a),
            _mm_castsi128_ps(b),
        ));
        let odds = _mm_castps_si128(_mm_shuffle_ps::<0xDD>(
            _mm_castsi128_ps(a),
            _mm_castsi128_ps(b),
        ));
        _mm_add_epi32(evens, odds)
    }

    for cy in 0..(h / 2) {
        let r0 = cy * 2;
        let row0 = &bgra[r0 * row_bgra..(r0 + 1) * row_bgra];
        let row1 = &bgra[(r0 + 1) * row_bgra..(r0 + 2) * row_bgra];
        let (y0_row, y1_row) = y_plane[r0 * w..(r0 + 2) * w].split_at_mut(w);
        let uv_row = &mut uv_plane[cy * w..(cy + 1) * w];

        let r0_ptr = row0.as_ptr();
        let r1_ptr = row1.as_ptr();
        let y0_ptr = y0_row.as_mut_ptr();
        let y1_ptr = y1_row.as_mut_ptr();
        let uv_ptr = uv_row.as_mut_ptr();

        let mut px = 0usize;
        while px < simd_w {
            let off = px * 4;
            let raw0 = _mm_loadu_si128(r0_ptr.add(off) as *const __m128i);
            let raw1 = _mm_loadu_si128(r1_ptr.add(off) as *const __m128i);
            let v0a = _mm_unpacklo_epi8(raw0, zero);
            let v0b = _mm_unpackhi_epi8(raw0, zero);
            let v1a = _mm_unpacklo_epi8(raw1, zero);
            let v1b = _mm_unpackhi_epi8(raw1, zero);

            // Row 0 luma: 4 pixels -> 4 bytes.
            let y0_sum =
                hadd_pairs_sse2(_mm_madd_epi16(v0a, coeff_y), _mm_madd_epi16(v0b, coeff_y));
            let y0_32 = _mm_add_epi32(_mm_srai_epi32::<10>(_mm_add_epi32(y0_sum, v_512)), v_16);
            let y0_16 = _mm_min_epi16(
                v_235_i16,
                _mm_max_epi16(v_16_i16, _mm_packs_epi32(y0_32, y0_32)),
            );
            let y0_u32 = _mm_cvtsi128_si32(_mm_packus_epi16(y0_16, y0_16)) as u32;
            std::ptr::write_unaligned(y0_ptr.add(px) as *mut u32, y0_u32);

            // Row 1 luma: 4 pixels -> 4 bytes.
            let y1_sum =
                hadd_pairs_sse2(_mm_madd_epi16(v1a, coeff_y), _mm_madd_epi16(v1b, coeff_y));
            let y1_32 = _mm_add_epi32(_mm_srai_epi32::<10>(_mm_add_epi32(y1_sum, v_512)), v_16);
            let y1_16 = _mm_min_epi16(
                v_235_i16,
                _mm_max_epi16(v_16_i16, _mm_packs_epi32(y1_32, y1_32)),
            );
            let y1_u32 = _mm_cvtsi128_si32(_mm_packus_epi16(y1_16, y1_16)) as u32;
            std::ptr::write_unaligned(y1_ptr.add(px) as *mut u32, y1_u32);

            // Fused 2x2 chroma average: 2 UV pairs -> 4 bytes [U0, V0, U1, V1].
            let sum_a = _mm_add_epi16(v0a, v1a);
            let sum_b = _mm_add_epi16(v0b, v1b);
            let quad_a = _mm_add_epi16(sum_a, _mm_srli_si128::<8>(sum_a));
            let quad_b = _mm_add_epi16(sum_b, _mm_srli_si128::<8>(sum_b));
            let quads = _mm_unpacklo_epi64(quad_a, quad_b);
            let avg = _mm_srli_epi16::<2>(_mm_add_epi16(quads, v_2_i16));

            let uv_sum =
                hadd_pairs_sse2(_mm_madd_epi16(avg, coeff_u), _mm_madd_epi16(avg, coeff_v));
            // uv_sum = [U0, U1, V0, V1] -> interleave to [U0, V0, U1, V1] via shuffle 0xD8 (3,1,2,0).
            let uv_interleaved = _mm_shuffle_epi32::<0xD8>(uv_sum);
            let uv_32 = _mm_add_epi32(
                _mm_srai_epi32::<10>(_mm_add_epi32(uv_interleaved, v_512)),
                v_128,
            );
            let uv_16 = _mm_min_epi16(
                v_240_i16,
                _mm_max_epi16(v_16_i16, _mm_packs_epi32(uv_32, uv_32)),
            );
            let uv_u32 = _mm_cvtsi128_si32(_mm_packus_epi16(uv_16, uv_16)) as u32;
            std::ptr::write_unaligned(uv_ptr.add(px) as *mut u32, uv_u32);

            px += 4;
        }

        if px < w {
            bgra_to_nv12_pair_scalar(row0, row1, y0_row, y1_row, uv_row, px, w, c);
        }
    }
}

/// Converts a premultiplied BGRA buffer (`width * height * 4` bytes) into packed NV12
/// (`width * height * 3 / 2` bytes) so post-processed BGRA frames can be written directly
/// to the virtual camera framebus without preview/vcam drift.
///
/// Uses fused 2-row AVX2 / SSE2 SIMD on `x86_64` with safe scalar fallback, and selects
/// ITU-R BT.709 limited-range coefficients for HD (`width >= 1280 || height >= 720`)
/// and BT.601 limited-range coefficients for SD.
pub fn bgra_to_nv12(bgra: &[u8], width: u32, height: u32, out_nv12: &mut [u8]) {
    let w = width as usize;
    let h = height as usize;
    if w < 2 || h < 2 || (w & 1) != 0 || (h & 1) != 0 {
        return;
    }
    let Some(luma_len) = w.checked_mul(h) else {
        return;
    };
    let Some(bgra_len) = luma_len.checked_mul(4) else {
        return;
    };
    let nv12_len = luma_len + luma_len / 2;
    if bgra.len() < bgra_len || out_nv12.len() < nv12_len {
        return;
    }

    let coeffs = if width >= 1280 || height >= 720 {
        BT709_TO_YUV
    } else {
        BT601_TO_YUV
    };

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability verified at runtime via `is_x86_feature_detected!`;
            // `bgra` has at least `w * h * 4` bytes, `out_nv12` has at least `w * h * 3 / 2`
            // bytes, and `w` & `h` are even and `>= 2`.
            unsafe {
                bgra_to_nv12_avx2(bgra, w, h, out_nv12, coeffs);
            }
            return;
        }
        // SAFETY: SSE2 is guaranteed on all x86_64 targets; buffer bounds and even dimensions
        // are verified above.
        unsafe {
            bgra_to_nv12_sse2(bgra, w, h, out_nv12, coeffs);
        }
    }

    #[cfg(not(target_arch = "x86_64"))]
    bgra_to_nv12_scalar(bgra, w, h, out_nv12, coeffs);
}

/* ------------------------------------------------------------------ */
/* Zebra / clipping analysis                                          */
/* ------------------------------------------------------------------ */

/// BT.709 luma at or above this value counts as clipped (over-exposed).
pub const ZEBRA_OVEREXPOSED_LUMA_THRESHOLD: u8 = 250;
/// BT.709 luma at or below this value counts as crushed (under-exposed).
pub const ZEBRA_UNDEREXPOSED_LUMA_THRESHOLD: u8 = 8;

/// Per-frame clipping summary for the zebra overlay.
///
/// Ratios are in `0.0..=1.0` over the pixels actually examined. An empty or
/// short buffer yields zero counts and zero ratios rather than NaN.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ZebraReport {
    pub total_pixels: u32,
    pub overexposed_pixels: u32,
    pub underexposed_pixels: u32,
    pub overexposed_ratio: f32,
    pub underexposed_ratio: f32,
}

/// Counts clipped and crushed pixels in a premultiplied BGRA buffer.
///
/// Pure analysis over the existing buffer: it allocates nothing, writes
/// nothing (so the shared preview/virtual-camera frame is never marked up),
/// and examines at most `width * height` pixels. Channel order is
/// `[B, G, R, A]`; alpha is ignored.
pub fn analyze_zebra(bgra: &[u8], width: u32, height: u32) -> ZebraReport {
    let Some(wanted) = (width as usize).checked_mul(height as usize) else {
        return ZebraReport::default();
    };
    let available = bgra.len() / 4;
    let total = wanted.min(available);

    let mut overexposed: u32 = 0;
    let mut underexposed: u32 = 0;
    for px in bgra[..total * 4].chunks_exact(4) {
        let luma = bgra_luma_u8(px[0], px[1], px[2]);
        if luma >= ZEBRA_OVEREXPOSED_LUMA_THRESHOLD {
            overexposed += 1;
        } else if luma <= ZEBRA_UNDEREXPOSED_LUMA_THRESHOLD {
            underexposed += 1;
        }
    }

    let total_u32 = total as u32;
    let ratio = |count: u32| {
        if total_u32 == 0 {
            0.0
        } else {
            count as f32 / total_u32 as f32
        }
    };
    ZebraReport {
        total_pixels: total_u32,
        overexposed_pixels: overexposed,
        underexposed_pixels: underexposed,
        overexposed_ratio: ratio(overexposed),
        underexposed_ratio: ratio(underexposed),
    }
}

/* ------------------------------------------------------------------ */
/* Gate 4B: Lightweight 2D Landmark AR Overlays & Creative Vignette   */
/* ------------------------------------------------------------------ */

/// 2D procedural AR face overlay anchored to YuNet 5-point landmarks (`Off` by default).
///
/// Overlays draw cleanly in pure Rust over a tight ROI using premultiplied BGRA
/// alpha blending with zero heap allocations, and hide immediately when valid
/// YuNet facial landmarks are absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArOverlayMode {
    #[default]
    Off,
    StudioGlasses,
    PrivacyVisor,
    FramingBadge,
    Halo,
    CatEars,
    FocusCorners,
    Pointer,
    Crown,
    BearEars,
    RoundGlasses,
    Whiskers,
    Headband,
}

impl ArOverlayMode {
    pub const fn all() -> &'static [Self] {
        &[
            Self::Off,
            Self::StudioGlasses,
            Self::PrivacyVisor,
            Self::FramingBadge,
            Self::Halo,
            Self::CatEars,
            Self::FocusCorners,
            Self::Pointer,
            Self::Crown,
            Self::BearEars,
            Self::RoundGlasses,
            Self::Whiskers,
            Self::Headband,
        ]
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Pointer => "Finger pointer",
            Self::Crown => "Crown",
            Self::BearEars => "Bear ears",
            Self::RoundGlasses => "Round frames",
            Self::Whiskers => "Whiskers",
            Self::Headband => "Headband",
            Self::Off => "Off",
            Self::StudioGlasses => "Studio Glasses",
            Self::PrivacyVisor => "Tinted Visor",
            Self::Halo => "Halo",
            Self::CatEars => "Cat ears",
            Self::FocusCorners => "Focus frame",
            Self::FramingBadge => "Studio Badge",
        }
    }
}

#[inline]
pub fn draw_pointer(buf: &mut [u8], width: u32, height: u32, rotation: u32, tip: (f32, f32)) {
    let (u, v) = unrotate_norm_point(tip, rotation);
    if !(0.0..=1.).contains(&u)
        || !(0.0..=1.).contains(&v)
        || width == 0
        || height == 0
        || width as u64 * height as u64 > (buf.len() / 4) as u64
    {
        return;
    }
    let cx = u * (width - 1) as f32;
    let cy = v * (height - 1) as f32;
    let r = (width.min(height) as f32 * 0.026).max(6.);
    for y in (cy - r - 5.) as u32..((cy + r + 6.) as u32).min(height) {
        for x in (cx - r - 5.) as u32..((cx + r + 6.) as u32).min(width) {
            let i = (y as usize * width as usize + x as usize) * 4;
            let px = &mut buf[i..i + 4];
            let d = ((x as f32 - cx).hypot(y as f32 - cy) - r).abs();
            blend_premul_bgra(px, 12., 24., 4., 3.8 - d);
            blend_premul_bgra(px, 132., 255., 91., 2.1 - d);
        }
    }
}

#[test]
fn pointer_rotation_and_clipping() {
    let mut b = vec![0; 100 * 100 * 4];
    draw_pointer(&mut b, 100, 100, 90, (1., 1.));
    assert!(b
        .chunks_exact(400)
        .take(10)
        .any(|row| row[360..].iter().any(|v| *v > 0)));
    assert!(b[4000..].iter().all(|v| *v == 0));
}

#[inline]
fn unrotate_norm_point(pt: (f32, f32), rotation_degrees: u32) -> (f32, f32) {
    match rotation_degrees % 360 {
        45..=134 => (pt.1, 1.0 - pt.0),
        135..=224 => (1.0 - pt.0, 1.0 - pt.1),
        225..=314 => (1.0 - pt.1, pt.0),
        _ => pt,
    }
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let qx = px.abs() - half_w + radius;
    let qy = py.abs() - half_h + radius;
    let out = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - radius
}

#[inline]
fn blend_premul_bgra(px: &mut [u8], src_b: f32, src_g: f32, src_r: f32, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.002 {
        return;
    }
    let inv_a = 1.0 - a;
    px[0] = (px[0] as f32 * inv_a + src_b * a).round().clamp(0.0, 255.0) as u8;
    px[1] = (px[1] as f32 * inv_a + src_g * a).round().clamp(0.0, 255.0) as u8;
    px[2] = (px[2] as f32 * inv_a + src_r * a).round().clamp(0.0, 255.0) as u8;
}

/// Renders a lightweight 2D AR overlay onto `bgra` anchored to YuNet 5-point
/// upright normalized `landmarks` (`rotation_deg` maps landmarks into raw `bgra` space).
///
/// Performs zero heap allocations and hides cleanly when `mode == ArOverlayMode::Off`
/// or `landmarks` is `None`.
/// Computes pixel-space orthonormal basis vectors `(mid_px, ex, ey, eye_dist)` from upright
/// normalized YuNet eye landmarks. Computing the orthogonal `up` vector in **pixel coordinates**
/// (after aspect scaling and unrotation) eliminates skew/shear on non-square (e.g. 16:9) frames.
#[allow(clippy::type_complexity)]
fn ar_basis_px(
    pts: [(f32, f32); 5],
    width: usize,
    height: usize,
    rotation_deg: u32,
) -> Option<((f32, f32), (f32, f32), (f32, f32), f32)> {
    let r_eye_up = pts[0];
    let l_eye_up = pts[1];
    let mid_up = (
        0.5 * (r_eye_up.0 + l_eye_up.0),
        0.5 * (r_eye_up.1 + l_eye_up.1),
    );
    let eye_r = unrotate_norm_point(r_eye_up, rotation_deg);
    let eye_l = unrotate_norm_point(l_eye_up, rotation_deg);
    let eye_mid = unrotate_norm_point(mid_up, rotation_deg);

    let wf = width as f32;
    let hf = height as f32;
    let mid = (eye_mid.0 * wf, eye_mid.1 * hf);
    let rx_vec = (eye_l.0 * wf - eye_r.0 * wf, eye_l.1 * hf - eye_r.1 * hf);
    let eye_dist = (rx_vec.0 * rx_vec.0 + rx_vec.1 * rx_vec.1).sqrt();
    if !eye_dist.is_finite() || eye_dist < 8.0 || eye_dist > wf.max(hf) * 0.9 {
        return None;
    }
    let ex = (rx_vec.0 / eye_dist, rx_vec.1 / eye_dist);
    let ey = (ex.1, -ex.0);
    Some((mid, ex, ey, eye_dist))
}

pub fn apply_ar_overlay_with_landmarks(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    landmarks: Option<[(f32, f32); 5]>,
    rotation_deg: u32,
    mode: ArOverlayMode,
) {
    apply_ar_styled(bgra, width, height, landmarks, rotation_deg, mode, 100);
}
pub fn apply_ar_styled(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    landmarks: Option<[(f32, f32); 5]>,
    rotation_deg: u32,
    mode: ArOverlayMode,
    opacity: u8,
) {
    let opacity = u32::from(opacity.min(100));
    if opacity == 0 {
        return;
    }
    if mode == ArOverlayMode::Off {
        return;
    }
    let Some(pts) = landmarks else {
        return;
    };
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return;
    }

    let Some(((mx, my), ex, ey, eye_dist)) = ar_basis_px(pts, w, h, rotation_deg) else {
        return;
    };

    // Anchor center slightly above forehead for FramingBadge, at eye center otherwise.
    let (ax, ay, half_extent_x, half_extent_y) = match mode {
        ArOverlayMode::Off | ArOverlayMode::Pointer => return,
        ArOverlayMode::RoundGlasses | ArOverlayMode::StudioGlasses => {
            (mx, my, eye_dist * 1.15, eye_dist * 0.45)
        }
        ArOverlayMode::PrivacyVisor => (mx, my, eye_dist * 1.05, eye_dist * 0.36),
        ArOverlayMode::Whiskers => (
            mx - ey.0 * eye_dist * 0.61,
            my - ey.1 * eye_dist * 0.61,
            eye_dist * 1.1,
            eye_dist * 0.4,
        ),
        ArOverlayMode::Headband => (
            mx + ey.0 * eye_dist * 0.61,
            my + ey.1 * eye_dist * 0.61,
            eye_dist * 1.1,
            eye_dist * 0.32,
        ),
        ArOverlayMode::Crown
        | ArOverlayMode::BearEars
        | ArOverlayMode::Halo
        | ArOverlayMode::CatEars => (
            mx + ey.0 * eye_dist * 1.20,
            my + ey.1 * eye_dist * 1.20,
            eye_dist * 1.20,
            eye_dist * 0.56,
        ),
        ArOverlayMode::FocusCorners => (
            mx - ey.0 * eye_dist * 0.24,
            my - ey.1 * eye_dist * 0.24,
            eye_dist * 1.08,
            eye_dist * 1.28,
        ),
        ArOverlayMode::FramingBadge => (
            mx + ey.0 * eye_dist * 1.18,
            my + ey.1 * eye_dist * 1.18,
            eye_dist * 0.65,
            eye_dist * 0.24,
        ),
    };

    let bound_r = (half_extent_x * half_extent_x + half_extent_y * half_extent_y).sqrt() + 4.0;
    let x0 = ((ax - bound_r).floor() as isize).clamp(0, w as isize - 1) as usize;
    let x1 = ((ax + bound_r).ceil() as isize).clamp(0, w as isize - 1) as usize;
    let y0 = ((ay - bound_r).floor() as isize).clamp(0, h as isize - 1) as usize;
    let y1 = ((ay + bound_r).ceil() as isize).clamp(0, h as isize - 1) as usize;

    let half_eye = eye_dist * 0.5;
    let frame_w = (eye_dist * 0.055).max(1.5);

    for py in y0..=y1 {
        let dy = py as f32 - ay;
        let row_off = py * w * 4;
        for px in x0..=x1 {
            let dx = px as f32 - ax;
            let u = dx * ex.0 + dy * ex.1;
            let v = dx * ey.0 + dy * ey.1;

            let p = &mut bgra[row_off + px * 4..row_off + px * 4 + 4];
            let original = [p[0], p[1], p[2]];
            match mode {
                ArOverlayMode::Off | ArOverlayMode::Pointer => {}
                ArOverlayMode::RoundGlasses => {
                    let lens = ((u.abs() - half_eye).hypot(v) - eye_dist * 0.35).abs();
                    let bridge = sd_rounded_box(u, v, eye_dist * 0.16, frame_w * 0.32, 0.5);
                    blend_premul_bgra(
                        p,
                        63.,
                        181.,
                        248.,
                        0.5 - (lens - frame_w * 0.48).min(bridge),
                    );
                }
                ArOverlayMode::BearEars => {
                    let r = (u.abs() - eye_dist * 0.77).hypot(v);
                    blend_premul_bgra(p, 43., 78., 131., 0.5 + eye_dist * 0.34 - r);
                    blend_premul_bgra(p, 151., 187., 255., 0.5 + eye_dist * 0.20 - r);
                }
                ArOverlayMode::Crown => {
                    let x = u.abs() / eye_dist;
                    let top = (0.39 - x * 1.6)
                        .max(0.32 - (x - 0.64).abs() * 1.24)
                        .max(-0.04);
                    let d = (u.abs() - eye_dist * 0.73)
                        .max(-v - eye_dist * 0.26)
                        .max(v - top * eye_dist);
                    blend_premul_bgra(p, 41., 193., 252., 0.5 - d);
                    blend_premul_bgra(
                        p,
                        192.,
                        223.,
                        57.,
                        0.5 + eye_dist * 0.10 - u.abs() - (v + eye_dist * 0.09).abs(),
                    );
                }
                ArOverlayMode::Whiskers => {
                    let x = u.abs();
                    let h = (x - eye_dist * 0.6).abs() - eye_dist * 0.39;
                    let d = (v.abs() - x * 0.23).abs().min(v.abs()).max(h);
                    blend_premul_bgra(p, 232., 242., 255., 0.5 + 0.31 * frame_w - d);
                    blend_premul_bgra(
                        p,
                        164.,
                        127.,
                        255.,
                        0.5 - sd_rounded_box(
                            u,
                            v,
                            eye_dist * 0.105,
                            eye_dist * 0.066,
                            eye_dist * 0.05,
                        ),
                    );
                }
                ArOverlayMode::Headband => {
                    let y = v + u * u * 0.08 / eye_dist;
                    let d = sd_rounded_box(u, y, eye_dist * 0.98, eye_dist * 0.155, frame_w);
                    blend_premul_bgra(p, 147., 66., 47., 0.5 - d);
                    blend_premul_bgra(p, 224., 253., 103., 0.5 - d.max(y.abs() - 0.6 * frame_w));
                }
                ArOverlayMode::Halo => {
                    let d = ((u * u + v * v * 16.).sqrt() - eye_dist * 0.92).abs();
                    blend_premul_bgra(p, 60., 192., 255., 0.32 * (1. - d / (frame_w * 2.)).max(0.));
                    blend_premul_bgra(p, 150., 238., 255., frame_w * 0.62 + 0.5 - d);
                }
                ArOverlayMode::CatEars => {
                    let x = (u.abs() - eye_dist * 0.78 - v * 0.33).abs();
                    let d = (x + v * 0.43 - eye_dist * 0.17).max(-v - eye_dist * 0.32);
                    blend_premul_bgra(p, 54., 35., 41., 0.5 - d);
                    blend_premul_bgra(p, 184., 145., 252., 0.5 - d - frame_w * 1.65);
                }
                ArOverlayMode::FocusCorners => {
                    let x = eye_dist - u.abs();
                    let y = eye_dist * 1.2 - v.abs();
                    let d = x
                        .abs()
                        .max(y - eye_dist * 0.30)
                        .min(y.abs().max(x - eye_dist * 0.30));
                    if x >= -frame_w && y >= -frame_w {
                        blend_premul_bgra(p, 178., 250., 93., frame_w * 0.48 + 0.5 - d);
                    }
                }
                ArOverlayMode::StudioGlasses => {
                    let lens_hw = eye_dist * 0.40;
                    let lens_hh = eye_dist * 0.26;
                    let radius = eye_dist * 0.11;
                    let dl = sd_rounded_box(u + half_eye, v, lens_hw, lens_hh, radius);
                    let dr = sd_rounded_box(u - half_eye, v, lens_hw, lens_hh, radius);
                    let d_lens = dl.min(dr);

                    // Nose bridge & outer temple arms.
                    let bridge_w = (half_eye - lens_hw).max(2.0);
                    let d_bridge = sd_rounded_box(
                        u,
                        v - eye_dist * 0.05,
                        bridge_w + frame_w * 0.5,
                        frame_w * 0.55,
                        1.5,
                    );
                    let arm_center = half_eye + lens_hw + eye_dist * 0.09;
                    let d_arm_l = sd_rounded_box(
                        u + arm_center,
                        v - eye_dist * 0.06,
                        eye_dist * 0.10,
                        frame_w * 0.5,
                        1.0,
                    );
                    let d_arm_r = sd_rounded_box(
                        u - arm_center,
                        v - eye_dist * 0.06,
                        eye_dist * 0.10,
                        frame_w * 0.5,
                        1.0,
                    );

                    if d_lens < 0.0 {
                        // Subtle anti-reflective cyan tint inside lens + diagonal specular sheen.
                        let sheen = if (u + v * 1.4).abs() < eye_dist * 0.07 {
                            0.18
                        } else {
                            0.10
                        };
                        let tint = if sheen > 0.12 {
                            (255.0, 240.0, 215.0)
                        } else {
                            (215.0, 175.0, 110.0)
                        };
                        blend_premul_bgra(p, tint.0, tint.1, tint.2, sheen);
                    }
                    let d_rim = d_lens.abs() - frame_w * 0.5;
                    let d_frame = d_rim.min(d_bridge).min(d_arm_l).min(d_arm_r);
                    if d_frame < 1.0 {
                        let cov = (1.0 - d_frame).clamp(0.0, 1.0);
                        blend_premul_bgra(p, 38.0, 34.0, 28.0, cov * 0.92);
                    }
                }
                ArOverlayMode::PrivacyVisor => {
                    let d = sd_rounded_box(u, v, eye_dist * 0.96, eye_dist * 0.28, eye_dist * 0.12);
                    if d < 1.0 {
                        let cov = (1.0 - d).clamp(0.0, 1.0);
                        // Sleek dark obsidian visor with subtle cyan studio stripe.
                        let stripe = (v.abs() / (eye_dist * 0.04).max(1.0)).clamp(0.0, 1.0);
                        let b = 36.0 + (1.0 - stripe) * 190.0;
                        let g = 32.0 + (1.0 - stripe) * 145.0;
                        let r = 28.0 + (1.0 - stripe) * 40.0;
                        blend_premul_bgra(p, b, g, r, cov * 0.94);
                    }
                }
                ArOverlayMode::FramingBadge => {
                    // Crisp studio tally indicator pill with hairline border, green tally dot,
                    // and inner framing bracket glyph.
                    let pill_hw = eye_dist * 0.54;
                    let pill_hh = eye_dist * 0.145;
                    let d = sd_rounded_box(u, v, pill_hw, pill_hh, eye_dist * 0.10);
                    if d < 1.0 {
                        let cov = (1.0 - d).clamp(0.0, 1.0);
                        blend_premul_bgra(p, 32.0, 26.0, 22.0, cov * 0.86);
                    }
                    let d_border = d.abs() - (eye_dist * 0.012).max(0.75);
                    if d_border < 1.0 {
                        let cov = (1.0 - d_border).clamp(0.0, 1.0);
                        blend_premul_bgra(p, 210.0, 200.0, 190.0, cov * 0.45);
                    }
                    // Studio live tally dot with soft outer halo.
                    let dot_dx = u + eye_dist * 0.34;
                    let dot_dist = (dot_dx * dot_dx + v * v).sqrt();
                    let halo_r = eye_dist * 0.088;
                    if dot_dist < halo_r {
                        let halo_cov = (1.0 - dot_dist / halo_r).clamp(0.0, 1.0);
                        blend_premul_bgra(p, 110.0, 220.0, 55.0, halo_cov * 0.28);
                    }
                    let dot_r = dot_dist - eye_dist * 0.050;
                    if dot_r < 1.0 {
                        let cov = (1.0 - dot_r).clamp(0.0, 1.0);
                        blend_premul_bgra(p, 115.0, 230.0, 60.0, cov * 0.96);
                    }
                    // Inner framing bracket glyph (four corner L-ticks on the right side of the pill).
                    let bx = u - eye_dist * 0.12;
                    let by = v;
                    let bw = eye_dist * 0.24;
                    let bh = eye_dist * 0.082;
                    let stroke = (eye_dist * 0.014).max(0.9);
                    let abx = bx.abs();
                    let aby = by.abs();
                    let in_corner_x = abx >= bw - eye_dist * 0.075 && abx <= bw + stroke;
                    let in_corner_y = aby >= bh - eye_dist * 0.045 && aby <= bh + stroke;
                    let on_h = (aby - bh).abs() <= stroke && in_corner_x;
                    let on_v = (abx - bw).abs() <= stroke && in_corner_y;
                    if on_h || on_v {
                        blend_premul_bgra(p, 240.0, 238.0, 234.0, 0.92);
                    }
                }
            }
            if opacity != 100 {
                for c in 0..3 {
                    p[c] = ((u32::from(original[c]) * (100 - opacity)
                        + u32::from(p[c]) * opacity
                        + 50)
                        / 100) as u8;
                }
            }
        }
    }
}

/// Applies an optional subtle optical corner vignette (`strength` in `0.0..=1.0`,
/// default off in settings) with zero heap allocations.
pub fn apply_studio_vignette(bgra: &mut [u8], width: u32, height: u32, strength: f32) {
    let s = strength.clamp(0.0, 1.0);
    if s <= 0.001 {
        return;
    }
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return;
    }
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let inv_rx = 1.0 / cx.max(1.0);
    let inv_ry = 1.0 / cy.max(1.0);
    // Max corner darkening ~32% at strength = 1.0 so center skin tones stay untouched.
    let drop = 0.32 * s;

    for y in 0..h {
        let ny = (y as f32 - cy) * inv_ry;
        let ny2 = ny * ny;
        let row_off = y * w * 4;
        for x in 0..w {
            let nx = (x as f32 - cx) * inv_rx;
            let r2 = (nx * nx + ny2) * 0.5; // 0 at center, ~1.0 at extreme corners
            if r2 <= 0.25 {
                continue;
            }
            let t = ((r2 - 0.25) / 0.75).clamp(0.0, 1.0);
            let gain = (1.0 - drop * t * t).clamp(0.4, 1.0);
            let gain_q8 = (gain * 256.0).round() as u32;
            let i = row_off + x * 4;
            bgra[i] = ((bgra[i] as u32 * gain_q8) >> 8) as u8;
            bgra[i + 1] = ((bgra[i + 1] as u32 * gain_q8) >> 8) as u8;
            bgra[i + 2] = ((bgra[i + 2] as u32 * gain_q8) >> 8) as u8;
        }
    }
}

/* ------------------------------------------------------------------ */
/* Unit Tests                                                         */
/* ------------------------------------------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zebra_counts_white_as_clipped_and_black_as_crushed() {
        // 2x2: white (clipped), black (crushed), mid-grey (neither), near-white below threshold.
        let bgra: Vec<u8> = vec![
            255, 255, 255, 255, //
            0, 0, 0, 255, //
            128, 128, 128, 255, //
            240, 240, 240, 255,
        ];
        let report = analyze_zebra(&bgra, 2, 2);
        assert_eq!(report.total_pixels, 4);
        assert_eq!(report.overexposed_pixels, 1);
        assert_eq!(report.underexposed_pixels, 1);
        assert!((report.overexposed_ratio - 0.25).abs() < 1e-6);
        assert!((report.underexposed_ratio - 0.25).abs() < 1e-6);
    }

    #[test]
    fn zebra_thresholds_are_inclusive_named_bounds() {
        let at_over: Vec<u8> = vec![ZEBRA_OVEREXPOSED_LUMA_THRESHOLD; 3]
            .into_iter()
            .chain([255])
            .collect();
        let at_under: Vec<u8> = vec![ZEBRA_UNDEREXPOSED_LUMA_THRESHOLD; 3]
            .into_iter()
            .chain([255])
            .collect();
        assert_eq!(analyze_zebra(&at_over, 1, 1).overexposed_pixels, 1);
        assert_eq!(analyze_zebra(&at_under, 1, 1).underexposed_pixels, 1);
    }

    #[test]
    fn zebra_empty_and_short_buffers_report_zero_without_panicking() {
        let empty = analyze_zebra(&[], 4, 4);
        assert_eq!(empty.total_pixels, 0);
        assert_eq!(empty.overexposed_ratio, 0.0);
        assert_eq!(empty.underexposed_ratio, 0.0);

        // Only one whole pixel present although 4x4 was requested.
        let short = analyze_zebra(&[255, 255, 255, 255, 9], 4, 4);
        assert_eq!(short.total_pixels, 1);
        assert_eq!(short.overexposed_pixels, 1);
        assert_eq!(short.overexposed_ratio, 1.0);
    }

    #[test]
    fn zebra_leaves_the_shared_frame_untouched() {
        let mut bgra: Vec<u8> = vec![255, 255, 255, 255, 0, 0, 0, 255];
        let before = bgra.clone();
        let _ = analyze_zebra(&bgra, 2, 1);
        assert_eq!(bgra, before);
        bgra[0] = 254;
        assert_ne!(bgra, before);
    }

    #[test]
    fn framing_preset_applies_zoom_and_centre_as_starting_point() {
        let mut tracker = AutoFramingTracker::default();

        tracker.apply_framing_preset(FramingPreset::Headshot);
        assert_eq!(tracker.target_zoom, FramingPreset::Headshot.target_zoom());
        assert!(tracker.is_zoom_overridden());
        assert_eq!(tracker.target_center_x, 0.50);
        assert_eq!(tracker.target_center_y, 0.42);

        tracker.apply_framing_preset(FramingPreset::DeskSetup);
        assert_eq!(tracker.target_zoom, 1.0);
        assert_eq!(tracker.target_center_x, 0.50);
        assert_eq!(tracker.target_center_y, 0.50);

        tracker.apply_framing_preset(FramingPreset::Whiteboard);
        assert_eq!(tracker.target_zoom, 1.3);
        assert_eq!(tracker.target_center_x, 0.50);
        assert_eq!(tracker.target_center_y, 0.50);
    }

    #[test]
    fn framing_preset_names_round_trip_and_unknown_is_none() {
        for preset in FramingPreset::all() {
            assert_eq!(FramingPreset::from_str_opt(preset.as_str()), Some(*preset));
            assert!(!preset.display_name().is_empty());
            let (x, y) = preset.target_center();
            assert!((0.15..=0.85).contains(&x));
            assert!((0.15..=0.85).contains(&y));
            assert!((1.0..=2.5).contains(&preset.target_zoom()));
        }
        assert_eq!(FramingPreset::from_str_opt("sideways"), None);
        assert_eq!(FramingPreset::default(), FramingPreset::DeskSetup);
    }

    #[test]
    fn lut_none_leaves_pixels_unchanged() {
        let mut pixels = vec![100, 150, 200, 255];
        let original = pixels.clone();
        apply_lut(&mut pixels, LutPreset::None);
        assert_eq!(pixels, original);
    }

    #[test]
    fn lut_natural_applies_filmic_curve_and_is_not_noop() {
        let mut mid = vec![180, 140, 210, 255];
        let original = mid.clone();
        apply_lut(&mut mid, LutPreset::Natural);
        assert_ne!(
            mid, original,
            "Natural preset must apply filmic curve, not be a no-op"
        );
        assert_eq!(mid[3], 255, "Alpha channel must be preserved");

        // Pure black and pure white anchors stay neutral.
        let mut anchors = vec![0, 0, 0, 255, 255, 255, 255, 255];
        apply_lut(&mut anchors, LutPreset::Natural);
        assert_eq!(&anchors[0..4], &[0, 0, 0, 255]);
        assert_eq!(&anchors[4..8], &[255, 255, 255, 255]);
    }

    #[test]
    fn lut_monochrome_uses_bt709_primaries_and_filmic_curve() {
        // Pure red (B=0, G=0, R=255) and pure green (B=0, G=255, R=0)
        let mut red = vec![0, 0, 255, 255];
        let mut green = vec![0, 255, 0, 255];
        let mut blue = vec![255, 0, 0, 255];
        apply_lut(&mut red, LutPreset::Monochrome);
        apply_lut(&mut green, LutPreset::Monochrome);
        apply_lut(&mut blue, LutPreset::Monochrome);

        for px in [&red, &green, &blue] {
            assert_eq!(px[0], px[1]);
            assert_eq!(px[1], px[2]);
            assert_eq!(px[3], 255);
        }
        // BT.709 weights: green (0.7152) > red (0.2126) > blue (0.0722)
        assert!(green[0] > red[0] && red[0] > blue[0]);
        // BT.709 red with filmic S-curve is around ~42..60 (distinctly lower than BT.601 ~77)
        assert!(
            red[0] >= 35 && red[0] <= 65,
            "unexpected BT.709 red luma {}",
            red[0]
        );
    }

    #[test]
    fn lut_warm_and_cool_shift_midtones_while_protecting_anchors_and_skin() {
        let mut warm_px = vec![128, 128, 128, 255];
        apply_lut(&mut warm_px, LutPreset::WarmStudio);
        assert!(
            warm_px[2] > warm_px[0],
            "Red channel should exceed Blue in WarmStudio"
        );
        // Pure white & black must stay neutral in WarmStudio (no yellow white clip!).
        let mut warm_anchors = vec![0, 0, 0, 255, 255, 255, 255, 255];
        apply_lut(&mut warm_anchors, LutPreset::WarmStudio);
        assert_eq!(&warm_anchors[0..4], &[0, 0, 0, 255]);
        assert_eq!(&warm_anchors[4..8], &[255, 255, 255, 255]);

        let mut cool_px = vec![128, 128, 128, 255];
        apply_lut(&mut cool_px, LutPreset::CoolCorporate);
        assert!(
            cool_px[0] > cool_px[2],
            "Blue channel should exceed Red in CoolCorporate"
        );

        // VibrantStreamer protects skin tone (hue ~25°) vs blue background (hue ~220°).
        let mut skin = vec![120, 150, 210, 255]; // BGR
        let skin_orig_sat = (skin[2] as i32 - skin[0] as i32).abs();
        apply_lut(&mut skin, LutPreset::VibrantStreamer);
        let skin_new_sat = (skin[2] as i32 - skin[0] as i32).abs();

        let mut blue_bg = vec![180, 130, 100, 255]; // desaturated blue
        let blue_orig_sat = (blue_bg[0] as i32 - blue_bg[2] as i32).abs();
        apply_lut(&mut blue_bg, LutPreset::VibrantStreamer);
        let blue_new_sat = (blue_bg[0] as i32 - blue_bg[2] as i32).abs();

        let skin_boost = skin_new_sat - skin_orig_sat;
        let blue_boost = blue_new_sat - blue_orig_sat;
        assert!(
            blue_boost > skin_boost,
            "VibrantStreamer should boost blue background ({blue_boost}) more than skin ({skin_boost})"
        );
    }

    #[test]
    fn lut_cube_parser_supports_17_and_33_and_continuous_strength() {
        // Construct a valid 33^3 .cube file that inverts R/B channels (swap R and B).
        let mut cube =
            String::from("# Test DaVinci Resolve 33^3 LUT\nTITLE \"SwapRB\"\nLUT_3D_SIZE 33\n");
        let n = 33usize;
        for b in 0..n {
            let bf = b as f32 / (n - 1) as f32;
            for g in 0..n {
                let gf = g as f32 / (n - 1) as f32;
                for r in 0..n {
                    let rf = r as f32 / (n - 1) as f32;
                    cube.push_str(&format!("{bf:.6} {gf:.6} {rf:.6}\n"));
                }
            }
        }

        let lut = Lut3D::from_cube_str(&cube).expect("33^3 .cube should parse cleanly");
        assert_eq!(lut.title(), Some("SwapRB"));
        assert_eq!(lut.size(), LUT_3D_SIZE);

        // Full strength swaps R=200, G=100, B=40 -> R=40, G=100, B=200.
        let mut px_full = vec![40, 100, 200, 255];
        apply_lut_with_strength(&mut px_full, &lut, 1.0);
        assert!((px_full[0] as i32 - 200).abs() <= 1);
        assert!((px_full[1] as i32 - 100).abs() <= 1);
        assert!((px_full[2] as i32 - 40).abs() <= 1);
        assert_eq!(px_full[3], 255);

        // Half strength (0.5) blends halfway: R=120, G=100, B=120.
        let mut px_half = vec![40, 100, 200, 255];
        apply_lut_with_strength(&mut px_half, &lut, 0.5);
        assert!((px_half[0] as i32 - 120).abs() <= 1);
        assert!((px_half[1] as i32 - 100).abs() <= 1);
        assert!((px_half[2] as i32 - 120).abs() <= 1);

        // Zero strength leaves pixel untouched.
        let mut px_zero = vec![40, 100, 200, 255];
        apply_lut_with_strength(&mut px_zero, &lut, 0.0);
        assert_eq!(px_zero, vec![40, 100, 200, 255]);

        // Reject 1D LUTs and truncated cubes cleanly.
        assert!(Lut3D::from_cube_str("LUT_1D_SIZE 32\n").is_err());
        assert!(Lut3D::from_cube_str("LUT_3D_SIZE 17\n0 0 0\n").is_err());
    }

    #[test]
    fn fixed_point_lut_matches_f32_reference_within_one_lsb() {
        let mut grid = Vec::with_capacity(16 * 16 * 16 * 4);
        for bi in (0..=255usize).step_by(17) {
            for gi in (0..=255usize).step_by(17) {
                for ri in (0..=255usize).step_by(17) {
                    grid.extend_from_slice(&[bi as u8, gi as u8, ri as u8, 200]);
                }
            }
        }

        for preset in [
            LutPreset::Natural,
            LutPreset::WarmStudio,
            LutPreset::CoolCorporate,
            LutPreset::VibrantStreamer,
            LutPreset::Monochrome,
        ] {
            let lut = Lut3D::from_preset(preset);
            for strength in [1.0f32, 0.55f32] {
                let mut actual = grid.clone();
                apply_lut_with_strength(&mut actual, lut, strength);

                for (src, dst) in grid.chunks_exact(4).zip(actual.chunks_exact(4)) {
                    assert_eq!(dst[3], 200, "alpha must remain untouched");
                    let [ref_r, ref_g, ref_b] = lut.sample_rgb(src[2], src[1], src[0]);
                    let exp_b = (src[0] as f32 + (ref_b as f32 - src[0] as f32) * strength)
                        .round()
                        .clamp(0.0, 255.0) as i32;
                    let exp_g = (src[1] as f32 + (ref_g as f32 - src[1] as f32) * strength)
                        .round()
                        .clamp(0.0, 255.0) as i32;
                    let exp_r = (src[2] as f32 + (ref_r as f32 - src[2] as f32) * strength)
                        .round()
                        .clamp(0.0, 255.0) as i32;
                    assert!(
                        (dst[0] as i32 - exp_b).abs() <= 1
                            && (dst[1] as i32 - exp_g).abs() <= 1
                            && (dst[2] as i32 - exp_r).abs() <= 1,
                        "preset={preset:?} strength={strength} src={src:?} dst={dst:?} exp=({exp_b},{exp_g},{exp_r})"
                    );
                }
            }
        }
    }

    #[test]
    fn portrait_blur_preserves_center_focus() {
        let (w, h) = (32, 32);
        let mut bgra = vec![120u8; w * h * 4];
        let center_idx = (16 * w + 16) * 4;
        bgra[center_idx] = 200;
        bgra[center_idx + 1] = 200;
        bgra[center_idx + 2] = 200;

        apply_portrait_blur(&mut bgra, w, h, BlurIntensity::Soft, 1.0);
        assert_eq!(bgra[center_idx], 200);
    }

    #[test]
    fn auto_framing_crop_computation_and_subpixel_f32() {
        let mut tracker = AutoFramingTracker::new(1.50, 0.50);
        let crop = tracker.compute_crop(1920, 1080);
        assert_eq!(crop.width, 1280);
        assert_eq!(crop.height, 720);
        assert_eq!(crop.x, 320);
        assert_eq!(crop.y, 180);

        let crop_f = tracker.compute_crop_f32(1920, 1080);
        assert!((crop_f.x - 320.0).abs() < 0.01);
        assert!((crop_f.y - 180.0).abs() < 0.01);

        // Pan to right with One-Euro filter
        tracker.set_target(0.80, 0.50);
        tracker.step();
        let panned = tracker.compute_crop(1920, 1080);
        assert!(panned.x > crop.x);

        // Full reset restores center, 1.0x zoom, unlocked, no face
        tracker.set_tracking_locked(true);
        tracker.reset();
        assert_eq!(tracker.current_center_x, 0.50);
        assert_eq!(tracker.current_center_y, 0.50);
        assert_eq!(tracker.zoom, 1.0);
        assert_eq!(tracker.target_zoom, 1.0);
        assert!(!tracker.is_tracking_locked());
        assert_eq!(tracker.last_face, None);
    }

    #[test]
    fn one_euro_filter_suppresses_jitter_and_tracks_fast_motion() {
        let mut f = OneEuroFilter::with_initial(0.6, 0.04, 1.0, 0.5);
        // Small high-frequency jitter around 0.50 should be heavily damped.
        let mut max_dev = 0.0f32;
        for i in 0..30 {
            let noisy = if i % 2 == 0 { 0.51 } else { 0.49 };
            let out = f.filter(noisy, 1.0 / 60.0);
            max_dev = max_dev.max((out - 0.50).abs());
        }
        assert!(
            max_dev < 0.005,
            "One-Euro filter should damp stationary jitter, got max_dev={max_dev}"
        );

        // Large step to 0.85 should move quickly toward target.
        let mut pos = 0.50;
        for _ in 0..60 {
            pos = f.filter(0.85, 1.0 / 60.0);
        }
        assert!(
            (pos - 0.85).abs() < 0.02,
            "One-Euro filter should converge rapidly to 0.85, got {pos}"
        );
    }

    #[test]
    fn auto_framing_crop_rescale_and_subpixel_shift() {
        let src_w = 4;
        let src_h = 4;
        let mut src = vec![0u8; src_w * src_h * 4];
        for (i, p) in src.chunks_exact_mut(4).enumerate() {
            p[0] = (i * 10) as u8;
            p[3] = 255;
        }

        let crop = CropRect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        };
        let mut dst = vec![0u8; 2 * 2 * 4];
        AutoFramingTracker::crop_bgra(&src, src_w, src_h, crop, &mut dst, 2, 2);
        assert_eq!(dst.len(), 16);

        // Sub-pixel origin (x = 0.5) must interpolate instead of snapping to integer pixel.
        let grad = vec![
            0, 0, 0, 255, 200, 200, 200, 255, // row 0
            0, 0, 0, 255, 200, 200, 200, 255, // row 1
        ];
        let sub_crop = CropRectF {
            x: 0.5,
            y: 0.0,
            width: 1.0,
            height: 2.0,
        };
        let mut sub_dst = vec![0u8; 2 * 4];
        let mut scratch = EffectsScratch::new();
        AutoFramingTracker::crop_bgra_with_scratch(
            &grad,
            2,
            2,
            sub_crop,
            &mut sub_dst,
            1,
            2,
            &mut scratch,
        );
        assert_eq!(
            sub_dst[0], 100,
            "0.5px sub-pixel origin should interpolate midpoint 100"
        );
        assert_eq!(sub_dst[3], 0xFF, "alpha must be written cleanly as 0xFF");
    }

    #[test]
    fn auto_framing_tracks_face_and_respects_lock() {
        let mut tracker = AutoFramingTracker::new(1.50, 0.50);
        let face = crate::face_detect::FaceRect::new(0.65, 0.40, 0.15, 0.20, 0.85);

        tracker.update_face(Some(face));
        assert!(tracker.face_detected);
        assert_eq!(tracker.last_face, Some(face));
        assert!((tracker.target_center_x - face.center_x).abs() < 0.001);

        tracker.step();
        assert!(tracker.current_center_x > 0.50);

        tracker.toggle_tracking_lock();
        assert!(tracker.is_tracking_locked());

        let new_face = crate::face_detect::FaceRect::new(0.20, 0.20, 0.15, 0.20, 0.85);
        tracker.update_face(Some(new_face));
        assert_eq!(tracker.target_center_x, face.center_x);

        tracker.toggle_tracking_lock();
        tracker.update_face(Some(new_face));
        assert_eq!(tracker.target_center_x, new_face.center_x);
    }

    #[test]
    fn auto_framing_handles_gestures() {
        let mut tracker = AutoFramingTracker::new(1.0, 0.50);

        let palm_event = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::OpenPalm,
            confidence: 0.9,
            center_x: 0.5,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        assert_eq!(tracker.handle_gesture(&palm_event), Some("Tracking Locked"));
        assert!(tracker.is_tracking_locked());
        assert_eq!(
            tracker.handle_gesture(&palm_event),
            Some("Tracking Unlocked")
        );
        assert!(!tracker.is_tracking_locked());

        let peace_event = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::PeaceV,
            confidence: 0.9,
            center_x: 0.5,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        assert_eq!(
            tracker.handle_gesture(&peace_event),
            Some("Zoom Toggled (1.0x / 2.0x)")
        );
        assert_eq!(tracker.target_zoom, 2.0);

        let index_event = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::IndexPoint,
            confidence: 0.9,
            center_x: 0.5,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        assert_eq!(
            tracker.handle_gesture(&index_event),
            Some("☝ Index: 1.5x Zoom")
        );
        assert_eq!(tracker.target_zoom, 1.5);

        let pinch_event = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::PinchOk,
            confidence: 0.9,
            center_x: 0.5,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        assert_eq!(
            tracker.handle_gesture(&pinch_event),
            Some("🤏 Pinch: 2.2x Macro")
        );
        assert_eq!(tracker.target_zoom, 2.2);

        tracker.set_target(0.80, 0.70);
        tracker.set_tracking_locked(true);
        let shaka_event = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::ShakaCall,
            confidence: 0.9,
            center_x: 0.5,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        assert_eq!(
            tracker.handle_gesture(&shaka_event),
            Some("🤙 Shaka: Framing & Zoom Reset")
        );
        assert_eq!(tracker.target_center_x, 0.50);
        assert_eq!(tracker.target_center_y, 0.50);
        assert_eq!(tracker.target_zoom, 1.0);
        assert!(!tracker.is_tracking_locked());

        let thumbs_event = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::ThumbsUp,
            confidence: 0.9,
            center_x: 0.5,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        assert_eq!(
            tracker.handle_gesture(&thumbs_event),
            Some("👍 Thumbs Up: Zoom Toggled (1.0x / 2.0x)")
        );
        assert_eq!(tracker.target_zoom, 2.0);

        let mut inactive = peace_event;
        inactive.triggered = false;
        assert_eq!(tracker.handle_gesture(&inactive), None);
    }

    #[test]
    fn portrait_blur_with_scratch_tracks_face_and_is_continuous() {
        let (w, h) = (64u32, 48u32);
        let mut base = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let val = if (x + y) % 2 == 0 { 220 } else { 40 };
                let idx = (y * w as usize + x) * 4;
                base[idx] = val;
                base[idx + 1] = val;
                base[idx + 2] = val;
                base[idx + 3] = 255;
            }
        }

        let face = crate::face_detect::FaceRect::new(0.15, 0.15, 0.20, 0.20, 0.9);
        let mut scratch = EffectsScratch::new();

        // Warm up at high amount so ds4 & ds8 buffers are allocated once.
        let mut warm_buf = base.clone();
        apply_portrait_blur_with_scratch(&mut warm_buf, w, h, 1.0, Some(face), &mut scratch);
        let cap_before = scratch.blur_ds4_a.capacity();
        let ptr_before = scratch.blur_ds4_a.as_ptr();

        // Verify continuous monotonic response across 5 distinct slider steps (NO 3-bucket quantization!).
        let amounts = [0.15f32, 0.35, 0.55, 0.75, 1.0];
        let bg_px = (40 * w as usize + 56) * 4;
        let orig_diff = (base[bg_px] as i32 - 130).abs();
        let mut prev_diff = orig_diff;
        for &amt in &amounts {
            let mut buf = base.clone();
            apply_portrait_blur_with_scratch(&mut buf, w, h, amt, Some(face), &mut scratch);
            assert_eq!(scratch.blur_ds4_a.capacity(), cap_before);
            assert_eq!(scratch.blur_ds4_a.as_ptr(), ptr_before);

            let face_px = (12 * w as usize + 16) * 4;
            assert_eq!(buf[face_px], base[face_px], "face center must remain sharp");

            let diff = (buf[bg_px] as i32 - 130).abs();
            assert!(
                diff < prev_diff,
                "blur_amount={amt} diff ({diff}) should strictly improve over previous ({prev_diff})"
            );
            prev_diff = diff;
        }
    }

    #[test]
    fn auto_framing_step_with_dt_is_framerate_consistent() {
        let mut t30 = AutoFramingTracker::new(1.0, 0.20);
        let mut t60 = AutoFramingTracker::new(1.0, 0.20);
        let face = crate::face_detect::FaceRect::new(0.70, 0.30, 0.10, 0.15, 0.9);

        t30.set_zoom(2.0);
        t60.set_zoom(2.0);
        for i in 0..10 {
            t30.step_with_dt(if i == 0 { Some(face) } else { None }, 1.0 / 30.0);
            t60.step_with_dt(if i == 0 { Some(face) } else { None }, 1.0 / 60.0);
            t60.step_with_dt(None, 1.0 / 60.0);
        }

        assert!(
            (t30.current_center_x - t60.current_center_x).abs() < 0.02,
            "30 vs 60 fps center_x drift too high: {} vs {}",
            t30.current_center_x,
            t60.current_center_x
        );
        assert!(
            (t30.current_center_y - t60.current_center_y).abs() < 0.02,
            "30 vs 60 fps center_y drift too high: {} vs {}",
            t30.current_center_y,
            t60.current_center_y
        );
        assert!(
            (t30.zoom - t60.zoom).abs() < 0.05,
            "30 vs 60 fps zoom drift too high: {} vs {}",
            t30.zoom,
            t60.zoom
        );
    }

    #[test]
    fn auto_framing_dynamic_zoom_headroom_deadband_and_lost_face_return() {
        let mut tracker = AutoFramingTracker::new(1.25, 0.12);
        // Simulate enable toggle calling reset() -> rests at 1.0x.
        tracker.reset();
        assert_eq!(tracker.zoom, 1.0);
        assert_eq!(tracker.target_zoom, 1.0);

        // Small distant face (height = 0.20) -> desired_zoom = (0.38 / 0.20) = 1.90x.
        let face = crate::face_detect::FaceRect::new(0.45, 0.30, 0.14, 0.20, 0.90);
        tracker.update_face_with_dt(Some(face), Some(face.height), 33);
        assert!(
            (tracker.target_zoom - 1.90).abs() < 0.01,
            "expected dynamic auto-zoom ~1.90 after reset, got {}",
            tracker.target_zoom
        );
        // Headroom bias shifts center_y below face center while keeping head top unclipped.
        assert!(
            tracker.target_center_y > face.center_y,
            "headroom bias should shift target_center_y downward: {} vs face.center_y {}",
            tracker.target_center_y,
            face.center_y
        );
        let crop_top = tracker.target_center_y - 0.5 / tracker.target_zoom;
        let head_top = face.y - 0.12 * face.height;
        assert!(
            crop_top <= head_top + 1e-4,
            "top of head must not be clipped: crop_top={crop_top}, head_top={head_top}"
        );

        // Advance 90 frames (~3s at 30fps) so One-Euro zoom filter converges smoothly.
        for _ in 0..90 {
            tracker.update_face_with_dt(Some(face), Some(face.height), 33);
            tracker.step_with_dt(None, 1.0 / 30.0);
        }
        assert!(
            (tracker.zoom - 1.90).abs() < 0.08,
            "zoom should converge toward 1.90x, got {}",
            tracker.zoom
        );

        // Minor bbox jitter (height +/- 0.005 -> desired_zoom within deadband 0.06) must not change target_zoom.
        let prev_target_zoom = tracker.target_zoom;
        let jitter_face = crate::face_detect::FaceRect::new(0.452, 0.302, 0.14, 0.204, 0.90);
        tracker.update_face_with_dt(Some(jitter_face), Some(jitter_face.height), 33);
        assert_eq!(
            tracker.target_zoom, prev_target_zoom,
            "minor bbox height jitter within deadband must not breathe target_zoom"
        );

        // Gesture toggle_zoom overrides dynamic auto-zoom until ShakaCall/reset().
        let peace = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::PeaceV,
            confidence: 0.95,
            center_x: 0.2,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        tracker.handle_gesture(&peace);
        assert!(tracker.is_zoom_overridden());
        assert_eq!(tracker.target_zoom, 1.0);
        // Subsequent face detection must respect the user's explicit gesture zoom override.
        tracker.update_face_with_dt(Some(face), Some(face.height), 33);
        assert_eq!(tracker.target_zoom, 1.0);

        // ShakaCall clears the override so auto-framing resumes on subsequent detections.
        let shaka = crate::gesture::GestureEvent {
            gesture: crate::gesture::HandGesture::ShakaCall,
            confidence: 0.95,
            center_x: 0.2,
            center_y: 0.5,
            triggered: true,
            ..Default::default()
        };
        tracker.handle_gesture(&shaka);
        assert!(!tracker.is_zoom_overridden());
        tracker.update_face_with_dt(Some(face), Some(face.height), 33);
        assert!((tracker.target_zoom - 1.90).abs() < 0.01);

        // Lost face for < 2500 ms holds current framing; after 2500 ms eases back to 1.0x @ (0.5, 0.5).
        for _ in 0..20 {
            tracker.update_face_with_dt(None, None, 100);
            tracker.step_with_dt(None, 0.1);
        }
        assert!(tracker.no_face_ms >= 2000 && tracker.no_face_ms < 2500);
        assert!(tracker.target_zoom > 1.5);

        for _ in 0..6 {
            tracker.update_face_with_dt(None, None, 100);
            tracker.step_with_dt(None, 0.1);
        }
        assert!(tracker.no_face_ms >= 2500);
        assert_eq!(tracker.target_zoom, 1.0);
        assert_eq!(tracker.target_center_x, 0.50);
        assert_eq!(tracker.target_center_y, 0.50);
    }

    #[test]
    fn crop_bgra_bilinear_interpolates_smoothly() {
        let src = vec![
            0, 0, 0, 255, 200, 200, 200, 255, // row 0
            0, 0, 0, 255, 200, 200, 200, 255, // row 1
        ];
        let crop = CropRect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        let mut dst = vec![0u8; 4 * 4 * 4];
        let mut scratch = EffectsScratch::new();
        AutoFramingTracker::crop_bgra_with_scratch(&src, 2, 2, crop, &mut dst, 4, 4, &mut scratch);

        assert_eq!(dst[0], 0);
        assert_eq!(dst[4], 50);
        assert_eq!(dst[8], 150);
        assert_eq!(dst[12], 200);
    }

    #[test]
    fn bgra_to_nv12_simd_matches_scalar_bit_for_bit() {
        for (w, h, coeffs) in [
            (14u32, 8u32, BT601_TO_YUV),
            (64, 48, BT601_TO_YUV),
            (1280, 720, BT709_TO_YUV),
            (1920, 1080, BT709_TO_YUV),
        ] {
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
                px[0] = ((i * 37 + 13) & 0xFF) as u8;
                px[1] = ((i * 73 + 91) & 0xFF) as u8;
                px[2] = ((i * 19 + 211) & 0xFF) as u8;
                px[3] = 255;
            }
            let nv12_len = (w * h * 3 / 2) as usize;
            let mut simd_out = vec![0u8; nv12_len];
            let mut scalar_out = vec![0u8; nv12_len];

            bgra_to_nv12(&bgra, w, h, &mut simd_out);
            bgra_to_nv12_scalar(&bgra, w as usize, h as usize, &mut scalar_out, coeffs);
            assert_eq!(simd_out, scalar_out, "SIMD mismatch for {w}x{h}");

            #[cfg(target_arch = "x86_64")]
            {
                let mut sse2_out = vec![0u8; nv12_len];
                // SAFETY: SSE2 is guaranteed on x86_64 and slice lengths match `w x h`.
                unsafe {
                    bgra_to_nv12_sse2(&bgra, w as usize, h as usize, &mut sse2_out, coeffs);
                }
                assert_eq!(sse2_out, scalar_out, "SSE2 mismatch for {w}x{h}");
            }
        }
    }

    #[test]
    fn bgra_to_nv12_parity_bt601_and_bt709() {
        let (sw, sh) = (4u32, 4u32);
        let mut sd_bgra = vec![0u8; (sw * sh * 4) as usize];
        for (i, px) in sd_bgra.chunks_exact_mut(4).enumerate() {
            if i < 8 {
                px.copy_from_slice(&[0, 0, 255, 255]);
            } else {
                px.copy_from_slice(&[128, 128, 128, 255]);
            }
        }
        let mut sd_nv12 = vec![0u8; (sw * sh * 3 / 2) as usize];
        bgra_to_nv12(&sd_bgra, sw, sh, &mut sd_nv12);

        let luma_len = (sw * sh) as usize;
        let cw = (sw / 2) as usize;
        let ch = (sh / 2) as usize;
        let mut u_plane = Vec::with_capacity(cw * ch);
        let mut v_plane = Vec::with_capacity(cw * ch);
        for pair in sd_nv12[luma_len..].chunks_exact(2) {
            u_plane.push(pair[0]);
            v_plane.push(pair[1]);
        }
        let planes = crate::YuvPlanes {
            width: sw,
            height: sh,
            y: &sd_nv12[..luma_len],
            u: &u_plane,
            v: &v_plane,
            y_stride: sw as usize,
            u_stride: cw,
            v_stride: cw,
        };
        let mut rt_bgra = vec![0u8; sd_bgra.len()];
        assert!(crate::write_planes_bgra(&planes, &mut rt_bgra, sw as usize));
        for i in 0..sd_bgra.len() {
            let diff = (sd_bgra[i] as i32 - rt_bgra[i] as i32).abs();
            assert!(diff <= 3, "SD round-trip drift at byte {i}: {diff}");
        }

        let (hw, hh) = (1280u32, 720u32);
        let mut hd_bgra = vec![0u8; (hw * hh * 4) as usize];
        for px in hd_bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 255, 255]);
        }
        let mut hd_nv12 = vec![0u8; (hw * hh * 3 / 2) as usize];
        bgra_to_nv12(&hd_bgra, hw, hh, &mut hd_nv12);
        assert!(
            (hd_nv12[0] as i32 - 63).abs() <= 2,
            "Expected BT.709 red luma ~63, got {}",
            hd_nv12[0]
        );
        let h_luma = (hw * hh) as usize;
        let h_cw = (hw / 2) as usize;
        let h_ch = (hh / 2) as usize;
        let mut hu = Vec::with_capacity(h_cw * h_ch);
        let mut hv = Vec::with_capacity(h_cw * h_ch);
        for pair in hd_nv12[h_luma..].chunks_exact(2) {
            hu.push(pair[0]);
            hv.push(pair[1]);
        }
        let h_planes = crate::YuvPlanes {
            width: hw,
            height: hh,
            y: &hd_nv12[..h_luma],
            u: &hu,
            v: &hv,
            y_stride: hw as usize,
            u_stride: h_cw,
            v_stride: h_cw,
        };
        let mut h_rt = vec![0u8; hd_bgra.len()];
        assert!(crate::write_planes_bgra(&h_planes, &mut h_rt, hw as usize));
        assert!(h_rt[2] >= 252 && h_rt[1] <= 3 && h_rt[0] <= 3);
    }

    #[test]
    fn portrait_bokeh_with_matte_preserves_fg_blurs_bg_and_has_zero_halo_bleed() {
        let (w, h) = (128u32, 96u32);
        let (mw, mh) = (32u32, 24u32);
        let mut base = vec![0u8; (w * h * 4) as usize];

        // Left half (x < 64): high-contrast bright neon-red foreground `(B=0, G=0, R=255)`.
        // Right half (x >= 64): dark blue checkerboard background `(B=200/40, G=16, R=0)`.
        for y in 0..h as usize {
            for x in 0..w as usize {
                let idx = (y * w as usize + x) * 4;
                if x < 64 {
                    base[idx] = 0;
                    base[idx + 1] = 0;
                    base[idx + 2] = 255;
                    base[idx + 3] = 255;
                } else {
                    let b = if ((x / 2) + (y / 2)) % 2 == 0 {
                        200
                    } else {
                        40
                    };
                    base[idx] = b;
                    base[idx + 1] = 16;
                    base[idx + 2] = 0;
                    base[idx + 3] = 255;
                }
            }
        }

        // Foreground matte matching left half (`mx < 16` => 255, `mx >= 16` => 0).
        let mut matte = vec![0u8; (mw * mh) as usize];
        for my in 0..mh as usize {
            for mx in 0..mw as usize {
                matte[my * mw as usize + mx] = if mx < 16 { 255 } else { 0 };
            }
        }

        let mut scratch = EffectsScratch::new();
        let mut out = base.clone();
        apply_portrait_bokeh_with_matte(&mut out, w, h, &matte, mw, mh, 1.0, &mut scratch);

        // 1. Foreground interior must stay 100% bit-for-bit untouched.
        for y in 8..(h as usize - 8) {
            for x in 4..56 {
                let idx = (y * w as usize + x) * 4;
                assert_eq!(
                    &out[idx..idx + 4],
                    &base[idx..idx + 4],
                    "foreground pixel ({x},{y}) must stay sharp and untouched"
                );
            }
        }

        // 2. Zero foreground red halo bleed into the blurred background right next to the edge!
        for y in 8..(h as usize - 8) {
            for x in 68..(w as usize - 4) {
                let idx = (y * w as usize + x) * 4;
                assert_eq!(
                    out[idx + 2],
                    0,
                    "red foreground must NOT halo-bleed into background at ({x},{y}): R={}",
                    out[idx + 2]
                );
            }
        }

        // 3. Background checkerboard must be strongly blurred toward its mean (120).
        let mut bg_dev_orig = 0u64;
        let mut bg_dev_blur = 0u64;
        for y in 16..(h as usize - 16) {
            for x in 80..(w as usize - 16) {
                let idx = (y * w as usize + x) * 4;
                bg_dev_orig += (base[idx] as i32 - 120).unsigned_abs() as u64;
                bg_dev_blur += (out[idx] as i32 - 120).unsigned_abs() as u64;
            }
        }
        assert!(
            bg_dev_blur * 4 < bg_dev_orig,
            "background checkerboard should blur smoothly: orig_dev={bg_dev_orig}, blur_dev={bg_dev_blur}"
        );
    }

    #[test]
    fn portrait_bokeh_with_matte_continuous_slider_and_zero_steady_state_alloc() {
        let (w, h) = (128u32, 96u32);
        let (mw, mh) = (32u32, 24u32);
        let mut base = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let idx = (y * w as usize + x) * 4;
                let v = if ((x / 2) + (y / 2)) % 2 == 0 {
                    220
                } else {
                    20
                };
                base[idx] = v;
                base[idx + 1] = v;
                base[idx + 2] = v;
                base[idx + 3] = 255;
            }
        }
        let matte = vec![0u8; (mw * mh) as usize];
        let mut scratch = EffectsScratch::new();

        // Warm up at full blur_amount so all pyramid buffers reach steady-state capacity.
        let mut warm = base.clone();
        apply_portrait_bokeh_with_matte(&mut warm, w, h, &matte, mw, mh, 1.0, &mut scratch);

        let ptrs_before = (
            scratch.blur_ds4_a.as_ptr(),
            scratch.bg_ds4_a.as_ptr(),
            scratch.bg_ds4_b.as_ptr(),
            scratch.bg_ds8_a.as_ptr(),
            scratch.bg_ds8_b.as_ptr(),
            scratch.matte_ds4.as_ptr(),
            scratch.luma_ds4.as_ptr(),
            scratch.matte_luma_ds.as_ptr(),
        );
        let caps_before = (
            scratch.blur_ds4_a.capacity(),
            scratch.bg_ds4_a.capacity(),
            scratch.bg_ds4_b.capacity(),
            scratch.bg_ds8_a.capacity(),
            scratch.bg_ds8_b.capacity(),
            scratch.matte_ds4.capacity(),
            scratch.luma_ds4.capacity(),
            scratch.matte_luma_ds.capacity(),
        );

        let bg_px = (48 * w as usize + 64) * 4;
        let mut prev_diff = (base[bg_px] as i32 - 120).abs();
        for amt in [0.15f32, 0.40, 0.70, 1.0] {
            let mut buf = base.clone();
            apply_portrait_bokeh_with_matte(&mut buf, w, h, &matte, mw, mh, amt, &mut scratch);

            assert_eq!(
                (
                    scratch.blur_ds4_a.as_ptr(),
                    scratch.bg_ds4_a.as_ptr(),
                    scratch.bg_ds4_b.as_ptr(),
                    scratch.bg_ds8_a.as_ptr(),
                    scratch.bg_ds8_b.as_ptr(),
                    scratch.matte_ds4.as_ptr(),
                    scratch.luma_ds4.as_ptr(),
                    scratch.matte_luma_ds.as_ptr(),
                ),
                ptrs_before,
                "steady-state matte bokeh must not reallocate any scratch buffer"
            );
            assert_eq!(
                (
                    scratch.blur_ds4_a.capacity(),
                    scratch.bg_ds4_a.capacity(),
                    scratch.bg_ds4_b.capacity(),
                    scratch.bg_ds8_a.capacity(),
                    scratch.bg_ds8_b.capacity(),
                    scratch.matte_ds4.capacity(),
                    scratch.luma_ds4.capacity(),
                    scratch.matte_luma_ds.capacity(),
                ),
                caps_before
            );

            let diff = (buf[bg_px] as i32 - 120).abs();
            assert!(
                diff <= prev_diff,
                "blur_amount={amt} diff ({diff}) should not regress vs previous ({prev_diff})"
            );
            prev_diff = diff;
        }
        assert!(
            prev_diff < 25,
            "full blur should converge strongly toward mean"
        );
    }

    #[test]
    fn portrait_bokeh_with_matte_falls_back_to_oval_when_matte_absent() {
        let (w, h) = (64u32, 48u32);
        let mut base = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let v = if (x + y) % 2 == 0 { 220 } else { 40 };
                let idx = (y * w as usize + x) * 4;
                base[idx] = v;
                base[idx + 1] = v;
                base[idx + 2] = v;
                base[idx + 3] = 255;
            }
        }

        let mut via_matte_fallback = base.clone();
        let mut via_oval = base.clone();
        let mut s1 = EffectsScratch::new();
        let mut s2 = EffectsScratch::new();

        apply_portrait_bokeh_with_matte(&mut via_matte_fallback, w, h, &[], 0, 0, 0.75, &mut s1);
        apply_portrait_blur_with_scratch(&mut via_oval, w, h, 0.75, None, &mut s2);

        assert_eq!(
            via_matte_fallback, via_oval,
            "absent matte should fall back identically to oval portrait vignette"
        );
    }

    #[test]
    fn edge_shimmer_and_disappearing_subject() {
        let mut s = MatteSmoother::new();
        s.smooth(&[128, 240], &[80, 80], 2, 1);
        let m = s.smooth(&[144, 0], &[80, 80], 2, 1);
        assert!((129..=131).contains(&m[0]));
        assert_eq!(m[1], 0);
        assert_eq!(s.smooth(&[144, 0], &[150, 80], 2, 1)[0], 143);
    }

    #[test]
    fn static_edges_reject_alternating_noise_but_release_background() {
        assert!(edge_alpha(120, 132, 109, 1, 80) < edge_alpha(120, 132, 128, 1, 80));
        assert_eq!(edge_alpha(120, 132, 109, 40, 220), 220);
        assert_eq!(edge_alpha(192, 4, 210, 0, 80), 256);
    }
    #[test]
    fn matte_smoother_confirms_isoluminant_edges_only_on_new_masks() {
        let mut s = MatteSmoother::new();
        let y = [100; 4];
        s.smooth(&[210, 40, 128, 128], &y, 2, 2);
        let next = [40, 210, 139, 117];
        let first = s.smooth(&next, &y, 2, 2).to_vec();
        assert!(first[0] > 140 && first[1] < 110 && first[2] <= 131 && first[3] >= 125);
        assert_eq!(s.smooth_with_gate(&next, &y, 2, 2, 0, false), first);
        let confirmed = s.smooth(&next, &y, 2, 2);
        assert!(confirmed[0] < 60 && confirmed[1] > 190);
        assert_eq!(
            s.smooth_with_gate(&[120; 4], &y, 2, 2, 180, true),
            &[120; 4]
        );
    }

    #[test]
    fn matte_smoother_stabilizes_stationary_shimmer_and_tracks_motion() {
        let mut smoother = MatteSmoother::new();
        let (w, h) = (4, 4);
        let len = w * h;

        let luma_still = vec![100u8; len];
        let raw_fg = vec![240u8; len];
        let first = smoother.smooth(&raw_fg, &luma_still, w, h).to_vec();
        assert_eq!(first, raw_fg);

        // Stationary frame with sudden noisy drop to 140: heavy EMA smoothing dampens shimmer.
        let noisy_drop = vec![140u8; len];
        let smoothed_still = smoother.smooth(&noisy_drop, &luma_still, w, h).to_vec();
        assert!(
            smoothed_still[0] > 195 && smoothed_still[0] < 225,
            "stationary noise should be strongly damped, got {}",
            smoothed_still[0]
        );

        // High-motion frame (luma jumps by +60) with matte drop to 20: motion gate opens immediately.
        let luma_motion = vec![160u8; len];
        let fast_bg = vec![20u8; len];
        let smoothed_motion = smoother.smooth(&fast_bg, &luma_motion, w, h).to_vec();
        assert!(
            smoothed_motion[0] < 50,
            "motion-gated pixel should adapt rapidly without ghosting, got {}",
            smoothed_motion[0]
        );
    }

    #[test]
    fn ar_overlay_tracks_eye_landmarks_across_rotations_and_hides_when_absent() {
        let (w, h) = (160u32, 120u32);
        let mut base = vec![200u8; w as usize * h as usize * 4];
        for px in base.chunks_exact_mut(4) {
            px[3] = 255;
        }

        // Absent landmarks must be an exact no-op.
        let mut absent = base.clone();
        apply_ar_overlay_with_landmarks(&mut absent, w, h, None, 0, ArOverlayMode::PrivacyVisor);
        assert_eq!(absent, base);

        // Off mode must be an exact no-op even when landmarks exist.
        let lm = Some([
            (0.40, 0.45),
            (0.60, 0.45),
            (0.50, 0.56),
            (0.43, 0.68),
            (0.57, 0.68),
        ]);
        apply_ar_overlay_with_landmarks(&mut absent, w, h, lm, 0, ArOverlayMode::Off);
        assert_eq!(absent, base);

        for mode in [
            ArOverlayMode::Crown,
            ArOverlayMode::BearEars,
            ArOverlayMode::RoundGlasses,
            ArOverlayMode::Whiskers,
            ArOverlayMode::Headband,
            ArOverlayMode::Halo,
            ArOverlayMode::CatEars,
            ArOverlayMode::FocusCorners,
        ] {
            for angle in [0, 90, 180, 270] {
                let mut buf = base.clone();
                apply_ar_overlay_with_landmarks(&mut buf, w, h, None, angle, mode);
                assert_eq!(buf, base);
                apply_ar_overlay_with_landmarks(&mut buf, w, h, lm, angle, mode);
                assert!(buf != base, "{mode:?} {angle}");
                let mut faint = base.clone();
                apply_ar_styled(&mut faint, w, h, lm, angle, mode, 0);
                assert_eq!(faint, base);
                apply_ar_styled(&mut faint, w, h, lm, angle, mode, 50);
                assert!(faint != base && faint != buf);
                assert_eq!(&buf[..4], &base[..4]);
            }
        }
        // PrivacyVisor at 0 deg darkens center eye band while leaving edges untouched.
        let mut visor = base.clone();
        apply_ar_overlay_with_landmarks(&mut visor, w, h, lm, 0, ArOverlayMode::PrivacyVisor);
        let mid_idx = (54usize * w as usize + 80usize) * 4;
        assert!(
            visor[mid_idx + 2] < 100,
            "eye center should be darkened by visor"
        );
        assert_eq!(visor[0], 200, "frame corner should stay untouched");

        // At 90 deg rotation, landmark (0.50, 0.45) maps to raw x=0.45*w=72, y=0.50*h=60.
        let mut visor_rot = base.clone();
        apply_ar_overlay_with_landmarks(&mut visor_rot, w, h, lm, 90, ArOverlayMode::PrivacyVisor);
        let rot_idx = (60usize * w as usize + 72usize) * 4;
        assert!(
            visor_rot[rot_idx + 2] < 100,
            "rotated visor must track unrotated eye midpoint"
        );
    }

    #[test]
    fn studio_vignette_keeps_center_bright_and_darkens_corners() {
        let (w, h) = (80u32, 60u32);
        let mut buf = vec![200u8; w as usize * h as usize * 4];
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        apply_studio_vignette(&mut buf, w, h, 1.0);
        let center_idx = (30usize * w as usize + 40usize) * 4;
        assert_eq!(buf[center_idx], 200, "center pixel should remain unchanged");
        assert!(
            buf[0] < 150,
            "corner pixel should gently darken, got {}",
            buf[0]
        );
    }

    #[test]
    fn ar_basis_16x9_roll_45_is_orthogonal_and_unit_length() {
        let (w, h) = (1920usize, 1080usize);
        // Place eyes separated by 200 px at a 45° head roll in pixel space.
        let half = 100.0f32 * std::f32::consts::FRAC_1_SQRT_2;
        let cx = 960.0f32;
        let cy = 540.0f32;
        let pts = [
            ((cx - half) / w as f32, (cy - half) / h as f32),
            ((cx + half) / w as f32, (cy + half) / h as f32),
            (cx / w as f32, (cy + 80.0) / h as f32),
            ((cx - 40.0) / w as f32, (cy + 140.0) / h as f32),
            ((cx + 40.0) / w as f32, (cy + 140.0) / h as f32),
        ];
        for rot in [0u32, 90, 180, 270] {
            let (_, ex, ey, dist) = ar_basis_px(pts, w, h, rot).expect("valid basis");
            let dot = ex.0 * ey.0 + ex.1 * ey.1;
            let lx = (ex.0 * ex.0 + ex.1 * ex.1).sqrt();
            let ly = (ey.0 * ey.0 + ey.1 * ey.1).sqrt();
            assert!(
                dot.abs() < 1e-5,
                "rot={rot}: expected orthogonal basis, got dot={dot}"
            );
            assert!((lx - 1.0).abs() < 1e-5, "rot={rot}: ||ex||={lx}");
            assert!((ly - 1.0).abs() < 1e-5, "rot={rot}: ||ey||={ly}");
            assert!(dist > 100.0, "rot={rot}: eye_dist={dist}");
        }
    }

    #[test]
    fn framing_badge_renders_pill_tally_and_bracket() {
        let (w, h) = (320u32, 180u32);
        let mut buf = vec![200u8; w as usize * h as usize * 4];
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let lm = Some([
            (0.40, 0.55),
            (0.60, 0.55),
            (0.50, 0.65),
            (0.44, 0.74),
            (0.56, 0.74),
        ]);
        apply_ar_overlay_with_landmarks(&mut buf, w, h, lm, 0, ArOverlayMode::FramingBadge);
        // Tally area above forehead must have green-dominant pixels and dark pill background.
        let mut green_tally_px = 0usize;
        let mut bright_bracket_px = 0usize;
        for py in 0..80usize {
            for px in 100..220usize {
                let i = (py * w as usize + px) * 4;
                let (b, g, r) = (buf[i], buf[i + 1], buf[i + 2]);
                if (g as u16) > (r as u16) + 40 && (g as u16) > (b as u16) + 30 {
                    green_tally_px += 1;
                }
                if r > 205 && g > 205 && b > 205 {
                    bright_bracket_px += 1;
                }
            }
        }
        assert!(
            green_tally_px > 5,
            "expected green tally dot pixels, got {green_tally_px}"
        );
        assert!(
            bright_bracket_px > 5,
            "expected bright framing bracket glyph pixels, got {bright_bracket_px}"
        );
    }

    #[test]
    fn cube_parser_rejects_duplicate_size_and_inverted_domain() {
        let dup = "LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n0 0 0\n";
        let err = Lut3D::from_cube_str(dup).expect_err("duplicate LUT_3D_SIZE must fail");
        assert!(err.contains("duplicate"), "unexpected error: {err}");

        let inverted = "LUT_3D_SIZE 2\nDOMAIN_MIN 1.0 0.0 0.0\nDOMAIN_MAX 0.0 1.0 1.0\n\
                        0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let err = Lut3D::from_cube_str(inverted).expect_err("inverted domain must fail");
        assert!(err.contains("inverted"), "unexpected error: {err}");
    }

    #[test]
    fn matte_smoother_chroma_gate_opens_on_isoluminant_motion() {
        let mut smoother = MatteSmoother::new();
        let (w, h) = (4usize, 4usize);
        let len = w * h;
        let luma = vec![128u8; len];
        let chroma_a = vec![pack_chroma_u16(128, 128, 128); len];
        let chroma_b = vec![pack_chroma_u16(40, 120, 220); len];
        let m0 = vec![240u8; len];
        let m1 = vec![20u8; len];

        let _ = smoother.smooth_with_chroma_gate(&m0, &luma, Some(&chroma_a), w, h, 0, true);
        let out = smoother
            .smooth_with_chroma_gate(&m1, &luma, Some(&chroma_b), w, h, 0, true)
            .to_vec();
        assert!(
            out[0] < 50,
            "isoluminant chroma motion should open gate immediately, got {}",
            out[0]
        );
    }

    #[test]
    fn tracking_locked_freezes_zoom_and_center() {
        let mut tracker = AutoFramingTracker::new(1.20, 0.12);
        let face_a = crate::face_detect::FaceRect::new(0.4, 0.3, 0.2, 0.3, 0.9);
        tracker.step_with_dt(Some(face_a), 0.033);
        let locked_zoom = tracker.zoom;
        let locked_x = tracker.current_center_x;
        tracker.set_tracking_locked(true);
        // Move face drastically and change scale.
        let face_b = crate::face_detect::FaceRect::new(0.1, 0.1, 0.08, 0.12, 0.9);
        for _ in 0..20 {
            tracker.step_with_dt(Some(face_b), 0.033);
        }
        assert!(
            (tracker.zoom - locked_zoom).abs() < 1e-6,
            "zoom drifted while tracking_locked: {locked_zoom} -> {}",
            tracker.zoom
        );
        assert!(
            (tracker.current_center_x - locked_x).abs() < 1e-6,
            "center_x drifted while tracking_locked: {locked_x} -> {}",
            tracker.current_center_x
        );
    }
}
