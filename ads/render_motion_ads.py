#!/usr/bin/env python3
"""
PhoneCam Motion Design Ad Renderer.

Reproducibly renders PhoneCam's studio-grade promotional videos and GitHub README
launch GIF using Pillow + NumPy + FFmpeg (H.264 yuv420p MP4 + palettegen GIF).

Strictly follows AGENTS.md §1.11:
- Zero hardcoded personal or machine-specific paths; all paths are resolved
  relative to this script / repository root.
- Deterministic frame rendering with cubic-bezier motion curves and three-layer
  studio choreography (ambient optical grid/glow + hero + secondary shadows/pills).
"""

from __future__ import annotations

import math
import subprocess
import sys
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

# ---------------------------------------------------------------------------
# Repository-relative paths (AGENTS.md §1.11 compliant)
# ---------------------------------------------------------------------------
ADS_DIR = Path(__file__).resolve().parent
REPO_ROOT = ADS_DIR.parent
ASSETS_DIR = REPO_ROOT / "assets"
FONTS_DIR = REPO_ROOT / "crates" / "phonecam-ui" / "assets" / "fonts"

# ---------------------------------------------------------------------------
# Optical Studio Brand Palette
# ---------------------------------------------------------------------------
BG_OBSIDIAN = (8, 11, 16)         # #080B10
BG_CARD = (16, 21, 28)            # #10151C
BG_CARD_ELEVATED = (22, 29, 39)   # #161D27
BORDER_SUBTLE = (38, 50, 68)      # #263244
BORDER_MUTED = (51, 65, 85)       # #334155
COBALT = (59, 130, 246)           # #3B82F6
COBALT_LIGHT = (96, 165, 250)     # #60A5FA
TALLY_GREEN = (16, 185, 129)      # #10B981
TALLY_DARK = (10, 64, 48)
TEXT_PRIMARY = (248, 250, 252)    # #F8FAFC
TEXT_SECONDARY = (148, 163, 184)  # #94A3B8
TEXT_MUTED = (100, 116, 139)      # #64748B
AMBER_WARN = (245, 158, 11)       # #F59E0B
RED_MUTED = (239, 68, 68)         # #EF4444

# ---------------------------------------------------------------------------
# Easing & Timing Utilities (motion-design skill)
# ---------------------------------------------------------------------------
EASE_EMPHASIZED = (0.05, 0.70, 0.10, 1.00)  # MD3 Emphasized decelerate (entrances)
EASE_PREMIUM = (0.40, 0.00, 0.20, 1.00)     # Premium smooth (on-screen transitions)
EASE_SNAPPY = (0.20, 0.00, 0.00, 1.00)      # Snappy UI settle
EASE_EXIT = (0.30, 0.00, 1.00, 1.00)        # MD3 Accelerate (exits)


def clamp01(v: float) -> float:
    return 0.0 if v < 0.0 else (1.0 if v > 1.0 else v)


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def segment(t: float, t0: float, t1: float) -> float:
    if t1 <= t0:
        return 1.0 if t >= t1 else 0.0
    return clamp01((t - t0) / (t1 - t0))


def cubic_bezier(curve: Tuple[float, float, float, float], x: float) -> float:
    """Evaluate 1D cubic-bezier y(t) where x(t) = x via Newton + bisection."""
    x = clamp01(x)
    if x <= 0.0:
        return 0.0
    if x >= 1.0:
        return 1.0
    x1, y1, x2, y2 = curve

    def sample_x(u: float) -> float:
        inv = 1.0 - u
        return 3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u

    def sample_dx(u: float) -> float:
        inv = 1.0 - u
        return 3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2)

    def sample_y(u: float) -> float:
        inv = 1.0 - u
        return 3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u

    u = x
    for _ in range(6):
        err = sample_x(u) - x
        if abs(err) < 1e-6:
            return clamp01(sample_y(u))
        dx = sample_dx(u)
        if abs(dx) < 1e-6:
            break
        u = clamp01(u - err / dx)

    lo, hi = 0.0, 1.0
    u = x
    for _ in range(14):
        sx = sample_x(u)
        if abs(sx - x) < 1e-6:
            break
        if sx < x:
            lo = u
        else:
            hi = u
        u = 0.5 * (lo + hi)
    return clamp01(sample_y(u))


def ease_in_out_sine(t: float) -> float:
    t = clamp01(t)
    return 0.5 * (1.0 - math.cos(math.pi * t))


def fade_window(t: float, enter_start: float, enter_end: float, exit_start: float, exit_end: float) -> float:
    if t < enter_start or t > exit_end:
        return 0.0
    if t < enter_end:
        return cubic_bezier(EASE_EMPHASIZED, segment(t, enter_start, enter_end))
    if t > exit_start:
        return 1.0 - cubic_bezier(EASE_EXIT, segment(t, exit_start, exit_end))
    return 1.0


# ---------------------------------------------------------------------------
# Font & Asset Cache
# ---------------------------------------------------------------------------
class StudioAssets:
    def __init__(self) -> None:
        self._fonts: Dict[Tuple[str, int], ImageFont.FreeTypeFont] = {}
        self._font_paths = {
            "sans_bold": FONTS_DIR / "Inter-Bold.ttf",
            "sans_semi": FONTS_DIR / "Inter-SemiBold.ttf",
            "sans_med": FONTS_DIR / "Inter-Medium.ttf",
            "sans_reg": FONTS_DIR / "Inter-Regular.ttf",
            "mono_bold": FONTS_DIR / "JetBrainsMono-Bold.ttf",
            "mono_semi": FONTS_DIR / "JetBrainsMono-SemiBold.ttf",
            "mono_med": FONTS_DIR / "JetBrainsMono-Medium.ttf",
        }
        for key, p in self._font_paths.items():
            if not p.exists():
                raise FileNotFoundError(f"Missing bundled font: {p}")

        self.logo = Image.open(ASSETS_DIR / "logo.png").convert("RGBA")
        self.desktop = Image.open(ASSETS_DIR / "screenshot-desktop.png").convert("RGBA")
        self.android = Image.open(ASSETS_DIR / "screenshot-android.png").convert("RGBA")

        # Extract the clean live camera preview feed inside screenshot-desktop.png
        # (measured directly from the 1280x800 screenshot: x=15..850, y=198..618)
        self.cam_feed = self.desktop.crop((15, 198, 850, 618)).convert("RGBA")
        self._scaled_cache: Dict[Tuple[str, int, int], Image.Image] = {}
        self._glow_cache: Dict[Tuple[int, Tuple[int, int, int], int], Image.Image] = {}
        self._bg_cache: Dict[Tuple[int, int], Image.Image] = {}
        self._grid_cache: Dict[Tuple[int, int, int], Image.Image] = {}

    def font(self, role: str, size: int) -> ImageFont.FreeTypeFont:
        key = (role, size)
        if key not in self._fonts:
            self._fonts[key] = ImageFont.truetype(str(self._font_paths[role]), size)
        return self._fonts[key]

    def scaled(self, name: str, w: int, h: int) -> Image.Image:
        key = (name, w, h)
        if key not in self._scaled_cache:
            src = getattr(self, name)
            self._scaled_cache[key] = src.resize((w, h), Image.Resampling.LANCZOS)
        return self._scaled_cache[key]

    def glow(self, radius: int, color: Tuple[int, int, int], peak_alpha: int) -> Image.Image:
        key = (radius, color, peak_alpha)
        if key not in self._glow_cache:
            size = radius * 2
            coords = np.linspace(-1.0, 1.0, size, dtype=np.float32)
            xx, yy = np.meshgrid(coords, coords)
            r2 = xx * xx + yy * yy
            falloff = np.exp(-3.4 * r2) * np.clip(1.0 - r2, 0.0, 1.0)
            alpha = np.clip(falloff * peak_alpha, 0, 255).astype(np.uint8)
            rgba = np.zeros((size, size, 4), dtype=np.uint8)
            rgba[..., 0] = color[0]
            rgba[..., 1] = color[1]
            rgba[..., 2] = color[2]
            rgba[..., 3] = alpha
            self._glow_cache[key] = Image.fromarray(rgba, mode="RGBA")
        return self._glow_cache[key]

    def base_bg(self, w: int, h: int) -> Image.Image:
        key = (w, h)
        if key not in self._bg_cache:
            yy = np.linspace(0.0, 1.0, h, dtype=np.float32)[:, None]
            xx = np.linspace(-1.0, 1.0, w, dtype=np.float32)[None, :]
            # Subtle top cobalt studio wash + deep obsidian vignette
            top_glow = np.exp(-3.2 * (xx * xx * 0.55 + (yy - 0.10) ** 2 * 1.4))
            edge_vig = 1.0 - 0.25 * np.clip(xx * xx * 0.5 + (yy - 0.5) ** 2 * 0.9, 0.0, 1.0)
            r = np.clip((BG_OBSIDIAN[0] + 10.0 * top_glow) * edge_vig, 0, 255)
            g = np.clip((BG_OBSIDIAN[1] + 18.0 * top_glow) * edge_vig, 0, 255)
            b = np.clip((BG_OBSIDIAN[2] + 34.0 * top_glow) * edge_vig, 0, 255)
            rgba = np.empty((h, w, 4), dtype=np.uint8)
            rgba[..., 0] = r.astype(np.uint8)
            rgba[..., 1] = g.astype(np.uint8)
            rgba[..., 2] = b.astype(np.uint8)
            rgba[..., 3] = 255
            self._bg_cache[key] = Image.fromarray(rgba, mode="RGBA")
        return self._bg_cache[key].copy()

    def optical_grid(self, w: int, h: int, spacing: int = 48) -> Image.Image:
        key = (w, h, spacing)
        if key not in self._grid_cache:
            grid = Image.new("RGBA", (w + spacing, h + spacing), (0, 0, 0, 0))
            draw = ImageDraw.Draw(grid)
            for x in range(0, w + spacing, spacing):
                draw.line([(x, 0), (x, h + spacing)], fill=(59, 130, 246, 13), width=1)
            for y in range(0, h + spacing, spacing):
                draw.line([(0, y), (w + spacing, y)], fill=(59, 130, 246, 13), width=1)
            for x in range(0, w + spacing, spacing):
                for y in range(0, h + spacing, spacing):
                    draw.rectangle([x - 1, y - 1, x + 1, y + 1], fill=(96, 165, 250, 26))
            self._grid_cache[key] = grid
        return self._grid_cache[key]


# ---------------------------------------------------------------------------
# Vector & Compositing Primitives
# ---------------------------------------------------------------------------
def alpha_composite_at(dst: Image.Image, src: Image.Image, x: int, y: int, opacity: float = 1.0) -> None:
    if opacity <= 0.005:
        return
    if opacity < 0.995:
        r, g, b, a = src.split()
        a = a.point(lambda p: int(p * opacity))
        src = Image.merge("RGBA", (r, g, b, a))
    dst.alpha_composite(src, (x, y))


def make_rounded_mask(w: int, h: int, radius: int) -> Image.Image:
    ss = 2
    mask = Image.new("L", (w * ss, h * ss), 0)
    draw = ImageDraw.Draw(mask)
    draw.rounded_rectangle([0, 0, w * ss - 1, h * ss - 1], radius=radius * ss, fill=255)
    return mask.resize((w, h), Image.Resampling.LANCZOS)


def make_drop_shadow(w: int, h: int, radius: int, blur: int = 18, alpha: int = 150) -> Image.Image:
    pad = blur * 2
    sw, sh = w + pad * 2, h + pad * 2
    shadow = Image.new("RGBA", (sw, sh), (0, 0, 0, 0))
    draw = ImageDraw.Draw(shadow)
    draw.rounded_rectangle(
        [pad, pad, pad + w - 1, pad + h - 1],
        radius=radius,
        fill=(0, 0, 0, alpha),
    )
    return shadow.filter(ImageFilter.GaussianBlur(blur))


def apply_rounded_bezel(
    img: Image.Image,
    radius: int,
    border_color: Tuple[int, int, int, int] = (48, 64, 88, 235),
    border_width: int = 2,
) -> Image.Image:
    w, h = img.size
    out = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    mask = make_rounded_mask(w, h, radius)
    out.paste(img, (0, 0), mask)
    overlay = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)
    draw.rounded_rectangle(
        [0, 0, w - 1, h - 1],
        radius=radius,
        outline=border_color,
        width=border_width,
    )
    # Subtle top specular rim
    draw.line(
        [(radius, 1), (w - radius, 1)],
        fill=(255, 255, 255, 34),
        width=1,
    )
    out.alpha_composite(overlay)
    return out


def draw_panel(
    canvas: Image.Image,
    box: Tuple[int, int, int, int],
    radius: int,
    fill: Tuple[int, int, int],
    outline: Tuple[int, int, int],
    outline_w: int = 2,
    opacity: float = 1.0,
    with_shadow: bool = True,
) -> None:
    if opacity <= 0.005:
        return
    x0, y0, x1, y1 = box
    w, h = x1 - x0, y1 - y0
    if w <= 2 or h <= 2:
        return
    if with_shadow:
        blur = 14
        sh = make_drop_shadow(w, h, radius, blur=blur, alpha=int(130 * opacity))
        alpha_composite_at(canvas, sh, x0 - blur * 2, y0 - blur * 2 + 10, 1.0)
    panel = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(panel)
    a_fill = int(245 * opacity)
    a_out = int(255 * opacity)
    d.rounded_rectangle(
        [0, 0, w - 1, h - 1],
        radius=radius,
        fill=(*fill, a_fill),
        outline=(*outline, a_out),
        width=outline_w,
    )
    d.line([(radius, 1), (w - radius, 1)], fill=(255, 255, 255, int(24 * opacity)), width=1)
    canvas.alpha_composite(panel, (x0, y0))


def measure_text(font: ImageFont.FreeTypeFont, text: str) -> Tuple[int, int, int, int]:
    bbox = font.getbbox(text)
    return bbox[0], bbox[1], bbox[2] - bbox[0], bbox[3] - bbox[1]


def draw_text_centered(
    draw: ImageDraw.ImageDraw,
    cx: float,
    y: float,
    text: str,
    font: ImageFont.FreeTypeFont,
    color: Tuple[int, int, int],
    opacity: float = 1.0,
) -> int:
    if opacity <= 0.005:
        return 0
    ox, oy, w, h = measure_text(font, text)
    draw.text((cx - w * 0.5 - ox, y - oy), text, font=font, fill=(*color, int(255 * opacity)))
    return h


def draw_text_left(
    draw: ImageDraw.ImageDraw,
    x: float,
    y: float,
    text: str,
    font: ImageFont.FreeTypeFont,
    color: Tuple[int, int, int],
    opacity: float = 1.0,
) -> Tuple[int, int]:
    if opacity <= 0.005:
        return 0, 0
    ox, oy, w, h = measure_text(font, text)
    draw.text((x - ox, y - oy), text, font=font, fill=(*color, int(255 * opacity)))
    return w, h


def draw_pill(
    canvas: Image.Image,
    cx: Optional[float],
    x: Optional[float],
    y: int,
    text: str,
    font: ImageFont.FreeTypeFont,
    bg: Tuple[int, int, int],
    border: Tuple[int, int, int],
    text_color: Tuple[int, int, int],
    dot_color: Optional[Tuple[int, int, int]] = None,
    pad_x: int = 18,
    pad_y: int = 9,
    opacity: float = 1.0,
) -> Tuple[int, int, int, int]:
    if opacity <= 0.005:
        return (0, y, 0, y)
    ox, oy, tw, th = measure_text(font, text)
    dot_space = 18 if dot_color is not None else 0
    pw = tw + pad_x * 2 + dot_space
    ph = th + pad_y * 2
    px = int((cx - pw * 0.5) if cx is not None else (x or 0))
    py = int(y)

    pill = Image.new("RGBA", (pw, ph), (0, 0, 0, 0))
    d = ImageDraw.Draw(pill)
    d.rounded_rectangle(
        [0, 0, pw - 1, ph - 1],
        radius=ph // 2,
        fill=(*bg, int(240 * opacity)),
        outline=(*border, int(255 * opacity)),
        width=2,
    )
    tx = pad_x + dot_space
    ty = (ph - th) * 0.5 - oy
    if dot_color is not None:
        dr = 5
        dcx = pad_x + 4
        dcy = ph // 2
        d.ellipse([dcx - dr, dcy - dr, dcx + dr, dcy + dr], fill=(*dot_color, int(255 * opacity)))
    d.text((tx - ox, ty), text, font=font, fill=(*text_color, int(255 * opacity)))
    canvas.alpha_composite(pill, (px, py))
    return (px, py, px + pw, py + ph)


def draw_ambient_studio(
    assets: StudioAssets,
    w: int,
    h: int,
    t: float,
    cobalt_glow_pos: Tuple[float, float] = (0.5, 0.35),
    green_glow_pos: Tuple[float, float] = (0.82, 0.78),
    static_grid: bool = False,
) -> Image.Image:
    """Layer 3 (Ambient): obsidian wash + slowly drifting optical grid + breathing studio glows."""
    canvas = assets.base_bg(w, h)
    grid = assets.optical_grid(w, h, spacing=48)
    if static_grid:
        canvas.alpha_composite(grid, (0, 0))
    else:
        gx = -int((t * 9.0) % 48)
        gy = -int((t * 5.0) % 48)
        canvas.alpha_composite(grid, (gx, gy))

    pulse = 1.0 if static_grid else (0.85 + 0.15 * math.sin(t * 1.8))
    glow_c = assets.glow(int(max(w, h) * 0.36), COBALT, int(44 * pulse))
    cx = int(w * cobalt_glow_pos[0]) - glow_c.width // 2
    cy = int(h * cobalt_glow_pos[1]) - glow_c.height // 2
    canvas.alpha_composite(glow_c, (cx, cy))

    glow_g = assets.glow(int(max(w, h) * 0.24), TALLY_GREEN, int(24 * (1.85 - pulse)))
    gx_p = int(w * green_glow_pos[0]) - glow_g.width // 2
    gy_p = int(h * green_glow_pos[1]) - glow_g.height // 2
    canvas.alpha_composite(glow_g, (gx_p, gy_p))
    return canvas


def draw_optical_aperture_hero(
    canvas: Image.Image,
    assets: StudioAssets,
    cx: int,
    cy: int,
    logo_size: int,
    open_p: float,
    t: float,
    opacity: float,
) -> None:
    """Precision concentric optical ring + iris aperture blades + Studio logo."""
    if opacity <= 0.005:
        return
    ring_r = int(logo_size * 0.68)
    box_s = ring_r * 2 + 40
    layer = Image.new("RGBA", (box_s, box_s), (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    lc = box_s // 2

    # Outer concentric optical dial ticks
    rot = t * 0.25
    for i in range(36):
        ang = rot + (2.0 * math.pi * i) / 36.0
        r_in = ring_r - (7 if i % 3 == 0 else 4)
        r_out = ring_r
        alpha = int((90 if i % 3 == 0 else 36) * opacity)
        d.line(
            [
                (lc + r_in * math.cos(ang), lc + r_in * math.sin(ang)),
                (lc + r_out * math.cos(ang), lc + r_out * math.sin(ang)),
            ],
            fill=(96, 165, 250, alpha),
            width=2 if i % 3 == 0 else 1,
        )

    # Expanding cobalt focus ring
    r_focus = int(lerp(ring_r * 0.72, ring_r * 0.90, open_p))
    d.ellipse(
        [lc - r_focus, lc - r_focus, lc + r_focus, lc + r_focus],
        outline=(59, 130, 246, int(110 * opacity)),
        width=2,
    )

    # Iris blades sweeping open during reveal
    if open_p < 0.98:
        blade_alpha = int(170 * (1.0 - open_p) * opacity)
        ir = int(logo_size * 0.45)
        offset = lerp(0.0, ir * 1.15, open_p)
        for i in range(6):
            ang = rot * 2.0 + i * (math.pi / 3.0)
            bx = lc + offset * math.cos(ang)
            by = lc + offset * math.sin(ang)
            pts = []
            for k in range(3):
                ka = ang + k * (2.0 * math.pi / 3.0)
                pts.append((bx + ir * 0.72 * math.cos(ka), by + ir * 0.72 * math.sin(ka)))
            d.polygon(pts, fill=(16, 24, 38, blade_alpha), outline=(59, 130, 246, blade_alpha))

    canvas.alpha_composite(layer, (cx - lc, cy - lc))

    # Scaled studio logo mark
    scale = lerp(0.84, 1.0, open_p)
    ls = max(16, int(logo_size * scale))
    logo_img = assets.scaled("logo", ls, ls)
    sh = make_drop_shadow(ls, ls, ls // 4, blur=16, alpha=int(140 * opacity))
    alpha_composite_at(canvas, sh, cx - ls // 2 - 32, cy - ls // 2 - 32 + 12, 1.0)
    alpha_composite_at(canvas, logo_img, cx - ls // 2, cy - ls // 2, opacity)


def draw_framed_device(
    canvas: Image.Image,
    img: Image.Image,
    x: int,
    y: int,
    radius: int,
    border_color: Tuple[int, int, int] = (56, 74, 100),
    opacity: float = 1.0,
    shadow_alpha: int = 165,
) -> None:
    if opacity <= 0.005:
        return
    w, h = img.size
    blur = 18
    sh = make_drop_shadow(w, h, radius, blur=blur, alpha=int(shadow_alpha * opacity))
    alpha_composite_at(canvas, sh, x - blur * 2, y - blur * 2 + 14, 1.0)
    framed = apply_rounded_bezel(img, radius, border_color=(*border_color, 235), border_width=2)
    alpha_composite_at(canvas, framed, x, y, opacity)


def apply_lut_grade(img_rgb: np.ndarray, preset: str, strength: float) -> np.ndarray:
    """Apply realistic preview grade for Warm Studio / Vibrant Streamer LUT demo."""
    s = clamp01(strength)
    if s <= 0.001 or preset == "Natural":
        return img_rgb
    arr = img_rgb.astype(np.float32) / 255.0
    if preset == "Warm Studio":
        graded = arr.copy()
        graded[..., 0] = np.clip(arr[..., 0] * 1.12 + 0.03, 0.0, 1.0)
        graded[..., 1] = np.clip(arr[..., 1] * 1.03 + 0.01, 0.0, 1.0)
        graded[..., 2] = np.clip(arr[..., 2] * 0.86, 0.0, 1.0)
        # Subtle S-curve contrast
        graded = np.clip((graded - 0.5) * 1.12 + 0.5, 0.0, 1.0)
    else:  # Vibrant Streamer
        luma = 0.2126 * arr[..., 0] + 0.7152 * arr[..., 1] + 0.0722 * arr[..., 2]
        sat = arr + (arr - luma[..., None]) * 0.42
        graded = np.clip((sat - 0.5) * 1.18 + 0.51, 0.0, 1.0)
        graded[..., 2] = np.clip(graded[..., 2] * 1.05, 0.0, 1.0)
    blended = arr * (1.0 - s) + graded * s
    return (np.clip(blended, 0.0, 1.0) * 255.0).astype(np.uint8)


# ---------------------------------------------------------------------------
# Video 1: 16:9 Product Launch Promo (1280x720, 60 FPS, 10.0s)
# ---------------------------------------------------------------------------
def render_launch_16x9_frame(assets: StudioAssets, t: float, static_grid: bool = False) -> Image.Image:
    W, H = 1280, 720
    canvas = draw_ambient_studio(
        assets, W, H, t, cobalt_glow_pos=(0.50, 0.34), green_glow_pos=(0.82, 0.80), static_grid=static_grid
    )
    draw = ImageDraw.Draw(canvas)

    # --- Beat 1 (0.0s - 2.35s): Optical Aperture Reveal ---
    b1 = fade_window(t, 0.0, 0.45, 1.95, 2.35)
    if b1 > 0.0:
        open_p = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.15, 1.15))
        draw_optical_aperture_hero(canvas, assets, W // 2, 238, 206, open_p, t, b1)
        draw = ImageDraw.Draw(canvas)

        t_title = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.35, 0.95))
        ty_off = lerp(24.0, 0.0, t_title)
        draw_text_centered(
            draw,
            W // 2,
            398 + ty_off,
            "PhoneCam",
            assets.font("sans_bold", 62),
            TEXT_PRIMARY,
            b1 * t_title,
        )

        t_sub = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.52, 1.15))
        sy_off = lerp(18.0, 0.0, t_sub)
        draw_text_centered(
            draw,
            W // 2,
            476 + sy_off,
            "Native Rust + GPUI Webcam Studio",
            assets.font("sans_med", 26),
            TEXT_SECONDARY,
            b1 * t_sub,
        )

        t_pill = cubic_bezier(EASE_SNAPPY, segment(t, 0.72, 1.25))
        draw_pill(
            canvas,
            cx=W // 2,
            x=None,
            y=int(536 + lerp(14.0, 0.0, t_pill)),
            text="MIT / Apache-2.0 · v1.5.2",
            font=assets.font("mono_med", 16),
            bg=BG_CARD,
            border=BORDER_SUBTLE,
            text_color=TEXT_PRIMARY,
            dot_color=TALLY_GREEN,
            opacity=b1 * t_pill,
        )

    # --- Beat 2 (2.20s - 5.95s): Live Studio Mockups + Metric Cards ---
    b2 = fade_window(t, 2.20, 2.65, 5.55, 5.95)
    if b2 > 0.0:
        # Header bar
        hdr_p = cubic_bezier(EASE_EMPHASIZED, segment(t, 2.25, 2.75))
        draw_pill(
            canvas,
            cx=None,
            x=52,
            y=40,
            text="LIVE · USB & WI-FI",
            font=assets.font("mono_semi", 15),
            bg=BG_CARD,
            border=TALLY_GREEN,
            text_color=TALLY_GREEN,
            dot_color=TALLY_GREEN,
            pad_x=14,
            pad_y=7,
            opacity=b2 * hdr_p,
        )
        draw = ImageDraw.Draw(canvas)
        draw_text_left(
            draw,
            286,
            45,
            "Android Camera2 straight to OBS, Zoom, Discord & Meet",
            assets.font("sans_semi", 23),
            TEXT_PRIMARY,
            b2 * hdr_p,
        )

        # Left column: Desktop Studio screenshot (712 x 445)
        desk_p = cubic_bezier(EASE_EMPHASIZED, segment(t, 2.30, 2.95))
        desk_y = int(112 + lerp(28.0, 0.0, desk_p) + 2.5 * math.sin(t * 1.4))
        desk_img = assets.scaled("desktop", 712, 445)
        draw_framed_device(canvas, desk_img, 52, desk_y, radius=14, border_color=BORDER_SUBTLE, opacity=b2 * desk_p)

        # Left footer label below desktop
        draw = ImageDraw.Draw(canvas)
        draw_text_left(
            draw,
            56,
            584,
            "Single in-process openh264 decode · DirectX 11 GPUI preview",
            assets.font("sans_med", 17),
            TEXT_SECONDARY,
            b2 * desk_p,
        )

        # Right column top: Android Studio screenshot (430 x 195)
        and_p = cubic_bezier(EASE_EMPHASIZED, segment(t, 2.52, 3.15))
        and_y = int(112 + lerp(24.0, 0.0, and_p) - 2.5 * math.sin(t * 1.4))
        and_img = assets.scaled("android", 430, 195)
        draw_framed_device(canvas, and_img, 798, and_y, radius=18, border_color=COBALT, opacity=b2 * and_p)

        # Right column bottom: 2x2 Kinetic Metric Cards (non-overlapping, staggered)
        metrics = [
            ("1080p@60", "& 4K@30 Video", TALLY_GREEN, 2.75),
            ("~10.5 MB", "Rust + GPUI Exe", COBALT_LIGHT, 2.88),
            ("Win10 & 11", "User-Mode VCam", COBALT_LIGHT, 3.01),
            ("Zero", "Watermarks or Ads", TALLY_GREEN, 3.14),
        ]
        card_w, card_h = 207, 108
        gap = 16
        for idx, (val, lbl, accent, start_t) in enumerate(metrics):
            col = idx % 2
            row = idx // 2
            mp = cubic_bezier(EASE_SNAPPY, segment(t, start_t, start_t + 0.42))
            if mp <= 0.005:
                continue
            cx0 = 798 + col * (card_w + gap)
            cy0 = int(336 + row * (card_h + gap) + lerp(16.0, 0.0, mp))
            draw_panel(
                canvas,
                (cx0, cy0, cx0 + card_w, cy0 + card_h),
                radius=12,
                fill=BG_CARD,
                outline=BORDER_SUBTLE,
                outline_w=2,
                opacity=b2 * mp,
                with_shadow=True,
            )
            draw = ImageDraw.Draw(canvas)
            draw_text_left(draw, cx0 + 18, cy0 + 20, val, assets.font("mono_bold", 25), accent, b2 * mp)
            draw_text_left(draw, cx0 + 18, cy0 + 62, lbl, assets.font("sans_med", 16), TEXT_SECONDARY, b2 * mp)

        # Bottom subtle status ticker across bottom
        bar_p = cubic_bezier(EASE_PREMIUM, segment(t, 3.25, 3.75))
        draw_pill(
            canvas,
            cx=None,
            x=798,
            y=582,
            text="68B SEQLOCK SHM · ZERO KERNEL DRIVERS",
            font=assets.font("mono_med", 13),
            bg=BG_CARD_ELEVATED,
            border=BORDER_SUBTLE,
            text_color=TEXT_SECONDARY,
            dot_color=COBALT_LIGHT,
            pad_x=14,
            pad_y=7,
            opacity=b2 * bar_p,
        )

    # --- Beat 3 (5.80s - 8.35s): Auto-Framing Zoom + 3D LUT Interactive Flash ---
    b3 = fade_window(t, 5.80, 6.22, 7.95, 8.35)
    if b3 > 0.0:
        h3 = cubic_bezier(EASE_EMPHASIZED, segment(t, 5.85, 6.32))
        draw = ImageDraw.Draw(canvas)
        draw_text_left(
            draw,
            56,
            40,
            "In-Process Studio Pipeline",
            assets.font("sans_bold", 34),
            TEXT_PRIMARY,
            b3 * h3,
        )
        draw_pill(
            canvas,
            cx=None,
            x=924,
            y=40,
            text="100% LOCAL · ZERO CLOUD",
            font=assets.font("mono_semi", 14),
            bg=BG_CARD,
            border=BORDER_SUBTLE,
            text_color=COBALT_LIGHT,
            dot_color=TALLY_GREEN,
            pad_x=14,
            pad_y=8,
            opacity=b3 * h3,
        )

        # Left Feature Card: One-Euro Auto-Framing Zoom
        c1_p = cubic_bezier(EASE_EMPHASIZED, segment(t, 5.95, 6.45))
        c1_y = int(112 + lerp(22.0, 0.0, c1_p))
        draw_panel(canvas, (56, c1_y, 620, c1_y + 528), radius=16, fill=BG_CARD, outline=BORDER_SUBTLE, opacity=b3 * c1_p)
        draw = ImageDraw.Draw(canvas)
        draw_text_left(draw, 84, c1_y + 24, "One-Euro Auto-Framing", assets.font("sans_bold", 24), TEXT_PRIMARY, b3 * c1_p)
        draw_text_left(draw, 84, c1_y + 58, "Smooth temporal PTZ crop with zero jitter", assets.font("sans_reg", 16), TEXT_SECONDARY, b3 * c1_p)

        zoom_anim = ease_in_out_sine(segment(t, 6.30, 7.75))
        zoom_factor = lerp(1.0, 1.65, zoom_anim)
        draw_pill(
            canvas,
            cx=None,
            x=472,
            y=c1_y + 24,
            text=f"ZOOM {zoom_factor:.2f}x",
            font=assets.font("mono_bold", 14),
            bg=BG_CARD_ELEVATED,
            border=COBALT,
            text_color=COBALT_LIGHT,
            pad_x=12,
            pad_y=6,
            opacity=b3 * c1_p,
        )

        # Animated zoom viewport inside left card
        vp_w, vp_h = 508, 300
        src_w, src_h = assets.cam_feed.size
        crop_w = int(src_w / zoom_factor)
        crop_h = int(src_h / zoom_factor)
        # Pan gently toward the subject center-right
        cx_crop = lerp(src_w * 0.50, src_w * 0.56, zoom_anim)
        cy_crop = lerp(src_h * 0.50, src_h * 0.48, zoom_anim)
        x0_c = int(max(0, min(src_w - crop_w, cx_crop - crop_w * 0.5)))
        y0_c = int(max(0, min(src_h - crop_h, cy_crop - crop_h * 0.5)))
        zoomed_crop = assets.cam_feed.crop((x0_c, y0_c, x0_c + crop_w, y0_c + crop_h)).resize((vp_w, vp_h), Image.Resampling.LANCZOS)
        # Draw target tracking reticle onto zoomed viewport
        zd = ImageDraw.Draw(zoomed_crop)
        rx0 = int(lerp(130, 155, zoom_anim))
        ry0 = int(lerp(36, 48, zoom_anim))
        rx1 = int(lerp(380, 355, zoom_anim))
        ry1 = int(lerp(264, 252, zoom_anim))
        blen = 22
        for px, py, sx, sy in [(rx0, ry0, 1, 1), (rx1, ry0, -1, 1), (rx0, ry1, 1, -1), (rx1, ry1, -1, -1)]:
            zd.line([(px, py), (px + blen * sx, py)], fill=(96, 165, 250, 230), width=3)
            zd.line([(px, py), (px, py + blen * sy)], fill=(96, 165, 250, 230), width=3)
        draw_framed_device(canvas, zoomed_crop, 84, c1_y + 104, radius=10, border_color=COBALT, opacity=b3 * c1_p, shadow_alpha=90)

        draw = ImageDraw.Draw(canvas)
        draw_text_left(draw, 84, c1_y + 428, "Aspect-preserving sub-pixel crop · Preview + VCam match", assets.font("sans_med", 15), TEXT_SECONDARY, b3 * c1_p)
        # Animated PTZ progress track
        draw.rounded_rectangle([84, c1_y + 468, 592, c1_y + 480], radius=6, fill=(*BG_CARD_ELEVATED, int(255 * b3 * c1_p)))
        fill_x = int(lerp(84, 592, zoom_anim))
        if fill_x > 96:
            draw.rounded_rectangle([84, c1_y + 468, fill_x, c1_y + 480], radius=6, fill=(*COBALT, int(255 * b3 * c1_p)))

        # Right Feature Card: 3D .cube Color LUTs
        c2_p = cubic_bezier(EASE_EMPHASIZED, segment(t, 6.08, 6.58))
        c2_y = int(112 + lerp(22.0, 0.0, c2_p))
        draw_panel(canvas, (660, c2_y, 1224, c2_y + 528), radius=16, fill=BG_CARD, outline=BORDER_SUBTLE, opacity=b3 * c2_p)
        draw = ImageDraw.Draw(canvas)
        draw_text_left(draw, 688, c2_y + 24, "3D .cube Color LUTs", assets.font("sans_bold", 24), TEXT_PRIMARY, b3 * c2_p)
        draw_text_left(draw, 688, c2_y + 58, "Tetrahedral 17x17x17 presets & custom .cube files", assets.font("sans_reg", 16), TEXT_SECONDARY, b3 * c2_p)

        lut_sweep = ease_in_out_sine(segment(t, 6.30, 7.80))
        active_preset = "Natural" if t < 6.65 else ("Warm Studio" if t < 7.35 else "Vibrant")
        strength_pct = int(lerp(0, 88, lut_sweep))
        draw_pill(
            canvas,
            cx=None,
            x=1048,
            y=c2_y + 24,
            text=f"MIX {strength_pct}%",
            font=assets.font("mono_bold", 14),
            bg=BG_CARD_ELEVATED,
            border=TALLY_GREEN,
            text_color=TALLY_GREEN,
            pad_x=12,
            pad_y=6,
            opacity=b3 * c2_p,
        )

        # LUT Split Wipe Preview
        base_vp = assets.cam_feed.resize((vp_w, vp_h), Image.Resampling.LANCZOS).convert("RGB")
        base_arr = np.asarray(base_vp)
        grade_target = "Warm Studio" if t < 7.35 else "Vibrant Streamer"
        graded_arr = apply_lut_grade(base_arr, grade_target, 0.88)
        split_x = int(lerp(40, vp_w - 40, lut_sweep))
        comp_arr = base_arr.copy()
        comp_arr[:, :split_x] = graded_arr[:, :split_x]
        lut_img = Image.fromarray(comp_arr, mode="RGB").convert("RGBA")
        ld = ImageDraw.Draw(lut_img)
        ld.line([(split_x, 0), (split_x, vp_h)], fill=(248, 250, 252, 235), width=3)
        draw_framed_device(canvas, lut_img, 688, c2_y + 104, radius=10, border_color=TALLY_GREEN, opacity=b3 * c2_p, shadow_alpha=90)

        # 3 Preset selector pills
        presets = ["Natural", "Warm Studio", "Vibrant"]
        px_cur = 688
        for p_name in presets:
            is_act = p_name == active_preset
            box_p = draw_pill(
                canvas,
                cx=None,
                x=px_cur,
                y=c2_y + 432,
                text=p_name,
                font=assets.font("sans_semi", 15),
                bg=BG_CARD_ELEVATED if is_act else BG_OBSIDIAN,
                border=COBALT if is_act else BORDER_SUBTLE,
                text_color=TEXT_PRIMARY if is_act else TEXT_SECONDARY,
                dot_color=TALLY_GREEN if is_act else None,
                pad_x=16,
                pad_y=8,
                opacity=b3 * c2_p,
            )
            px_cur = box_p[2] + 12

    # --- Beat 4 (8.20s - 10.0s): Clean CTA Endcard ---
    b4 = cubic_bezier(EASE_EMPHASIZED, segment(t, 8.20, 8.68))
    if b4 > 0.0:
        draw_optical_aperture_hero(canvas, assets, W // 2, 200, 146, 1.0, t, b4)
        draw = ImageDraw.Draw(canvas)
        e1 = cubic_bezier(EASE_EMPHASIZED, segment(t, 8.32, 8.80))
        draw_text_centered(
            draw,
            W // 2,
            326 + lerp(18.0, 0.0, e1),
            "PhoneCam",
            assets.font("sans_bold", 58),
            TEXT_PRIMARY,
            b4 * e1,
        )
        e2 = cubic_bezier(EASE_EMPHASIZED, segment(t, 8.44, 8.95))
        draw_text_centered(
            draw,
            W // 2,
            402 + lerp(14.0, 0.0, e2),
            "1080p@60 & 4K@30 Android Webcam for Windows 10 & 11",
            assets.font("sans_med", 24),
            TEXT_SECONDARY,
            b4 * e2,
        )
        e3 = cubic_bezier(EASE_SNAPPY, segment(t, 8.58, 9.10))
        draw_pill(
            canvas,
            cx=W // 2,
            x=None,
            y=int(472 + lerp(16.0, 0.0, e3)),
            text="Free & Open Source · github.com/primahagantha/phonecam",
            font=assets.font("sans_bold", 22),
            bg=COBALT,
            border=COBALT_LIGHT,
            text_color=TEXT_PRIMARY,
            dot_color=None,
            pad_x=28,
            pad_y=15,
            opacity=b4 * e3,
        )
        draw = ImageDraw.Draw(canvas)
        draw_text_centered(
            draw,
            W // 2,
            566,
            "MIT / Apache-2.0 · Zero Telemetry · USB & Wi-Fi",
            assets.font("mono_med", 16),
            TEXT_MUTED,
            b4 * e3,
        )

    return canvas.convert("RGB")


# ---------------------------------------------------------------------------
# Video 2: 1:1 Social Feed Ad (1080x1080, 30 FPS, 8.0s)
# ---------------------------------------------------------------------------
def render_social_1x1_frame(assets: StudioAssets, t: float) -> Image.Image:
    W, H = 1080, 1080
    canvas = draw_ambient_studio(assets, W, H, t, cobalt_glow_pos=(0.50, 0.25), green_glow_pos=(0.78, 0.78))
    draw = ImageDraw.Draw(canvas)

    # --- Beat 1 (0.0s - 2.85s): Quality Hook + Side-by-Side Comparison ---
    b1 = fade_window(t, 0.0, 0.35, 2.45, 2.85)
    if b1 > 0.0:
        p_top = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.05, 0.50))
        draw_pill(
            canvas,
            cx=W // 2,
            x=None,
            y=74,
            text="LIVE · 1080p@60 & 4K@30",
            font=assets.font("mono_semi", 17),
            bg=BG_CARD,
            border=BORDER_SUBTLE,
            text_color=COBALT_LIGHT,
            dot_color=TALLY_GREEN,
            pad_x=20,
            pad_y=9,
            opacity=b1 * p_top,
        )
        draw = ImageDraw.Draw(canvas)
        draw_text_centered(
            draw,
            W // 2,
            148 + lerp(18.0, 0.0, p_top),
            "Turn your Android phone",
            assets.font("sans_bold", 54),
            TEXT_PRIMARY,
            b1 * p_top,
        )
        draw_text_centered(
            draw,
            W // 2,
            214 + lerp(18.0, 0.0, p_top),
            "into a 1080p60 webcam",
            assets.font("sans_bold", 54),
            COBALT_LIGHT,
            b1 * p_top,
        )

        # Left comparison card: Typical Free Tier (pixelated/480p simulation)
        c_left = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.30, 0.85))
        ly = int(324 + lerp(24.0, 0.0, c_left))
        draw_panel(canvas, (72, ly, 516, ly + 606), radius=18, fill=BG_CARD, outline=BORDER_MUTED, opacity=b1 * c_left)
        draw = ImageDraw.Draw(canvas)
        draw_text_left(draw, 102, ly + 28, "Typical Free Apps", assets.font("sans_bold", 26), TEXT_SECONDARY, b1 * c_left)
        draw_pill(canvas, cx=None, x=102, y=ly + 70, text="480p PAYWALL", font=assets.font("mono_semi", 14), bg=BG_OBSIDIAN, border=BORDER_MUTED, text_color=RED_MUTED, pad_x=12, pad_y=6, opacity=b1 * c_left)

        low_preview = assets.cam_feed.resize((96, 54), Image.Resampling.BILINEAR).resize((384, 216), Image.Resampling.NEAREST)
        low_d = ImageDraw.Draw(low_preview)
        low_d.rounded_rectangle([240, 166, 368, 200], radius=6, fill=(15, 23, 42, 210))
        low_d.text((254, 173), "WATERMARK", font=assets.font("mono_bold", 15), fill=(248, 113, 113, 240))
        draw_framed_device(canvas, low_preview, 102, ly + 126, radius=12, border_color=BORDER_MUTED, opacity=b1 * c_left, shadow_alpha=70)

        draw = ImageDraw.Draw(canvas)
        for i, item in enumerate(["480p resolution cap", "Watermark on video feed", "Closed kernel drivers"]):
            draw_text_left(draw, 106, ly + 378 + i * 62, f"×  {item}", assets.font("sans_med", 21), TEXT_MUTED, b1 * c_left)

        # Right comparison card: PhoneCam Open Source
        c_right = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.45, 1.00))
        ry = int(324 + lerp(24.0, 0.0, c_right))
        draw_panel(canvas, (564, ry, 1008, ry + 606), radius=18, fill=BG_CARD_ELEVATED, outline=COBALT, outline_w=3, opacity=b1 * c_right)
        draw = ImageDraw.Draw(canvas)
        draw_text_left(draw, 594, ry + 28, "PhoneCam Studio", assets.font("sans_bold", 26), TEXT_PRIMARY, b1 * c_right)
        draw_pill(canvas, cx=None, x=594, y=ry + 70, text="OPEN SOURCE · FREE", font=assets.font("mono_semi", 14), bg=TALLY_DARK, border=TALLY_GREEN, text_color=TALLY_GREEN, dot_color=TALLY_GREEN, pad_x=12, pad_y=6, opacity=b1 * c_right)

        hd_preview = assets.cam_feed.resize((384, 216), Image.Resampling.LANCZOS)
        draw_framed_device(canvas, hd_preview, 594, ry + 126, radius=12, border_color=TALLY_GREEN, opacity=b1 * c_right, shadow_alpha=110)

        draw = ImageDraw.Draw(canvas)
        for i, item in enumerate(["1080p@60 & 4K@30 unlocked", "Zero watermarks or ads", "User-mode Win10/11 VCam"]):
            draw_text_left(draw, 598, ry + 378 + i * 62, f"✓  {item}", assets.font("sans_semi", 21), TEXT_PRIMARY, b1 * c_right)

    # --- Beat 2 (2.70s - 5.85s): Live Studio Showcase + Architecture Metrics ---
    b2 = fade_window(t, 2.70, 3.15, 5.45, 5.85)
    if b2 > 0.0:
        hp = cubic_bezier(EASE_EMPHASIZED, segment(t, 2.75, 3.25))
        draw = ImageDraw.Draw(canvas)
        draw_text_centered(draw, W // 2, 68 + lerp(16.0, 0.0, hp), "Single-Process Rust + GPUI", assets.font("sans_bold", 44), TEXT_PRIMARY, b2 * hp)
        draw_text_centered(draw, W // 2, 128 + lerp(16.0, 0.0, hp), "One H.264 decode drives preview & virtual camera", assets.font("sans_med", 22), TEXT_SECONDARY, b2 * hp)

        dp = cubic_bezier(EASE_EMPHASIZED, segment(t, 2.85, 3.45))
        dw, dh = 860, 538
        dy = int(196 + lerp(26.0, 0.0, dp))
        draw_framed_device(canvas, assets.scaled("desktop", dw, dh), (W - dw) // 2, dy, radius=16, border_color=COBALT, opacity=b2 * dp)

        # 3 bottom metric cards cleanly aligned below desktop screen
        m_items = [
            ("~10.5 MB", "Single Rust Exe", 3.15),
            ("~50 MB", "Active RAM RSS", 3.28),
            ("USB / Wi-Fi", "Zero Telemetry", 3.41),
        ]
        cw, ch = 270, 134
        gap = 25
        start_x = (W - (3 * cw + 2 * gap)) // 2
        for i, (val, lbl, st) in enumerate(m_items):
            mp = cubic_bezier(EASE_SNAPPY, segment(t, st, st + 0.40))
            if mp <= 0.005:
                continue
            mx0 = start_x + i * (cw + gap)
            my0 = int(788 + lerp(18.0, 0.0, mp))
            draw_panel(canvas, (mx0, my0, mx0 + cw, my0 + ch), radius=14, fill=BG_CARD, outline=BORDER_SUBTLE, opacity=b2 * mp)
            draw = ImageDraw.Draw(canvas)
            draw_text_centered(draw, mx0 + cw // 2, my0 + 28, val, assets.font("mono_bold", 30), COBALT_LIGHT if i != 2 else TALLY_GREEN, b2 * mp)
            draw_text_centered(draw, mx0 + cw // 2, my0 + 80, lbl, assets.font("sans_med", 18), TEXT_SECONDARY, b2 * mp)

    # --- Beat 3 (5.70s - 8.0s): CTA Endcard ---
    b3 = cubic_bezier(EASE_EMPHASIZED, segment(t, 5.70, 6.18))
    if b3 > 0.0:
        draw_optical_aperture_hero(canvas, assets, W // 2, 315, 210, 1.0, t, b3)
        draw = ImageDraw.Draw(canvas)
        e1 = cubic_bezier(EASE_EMPHASIZED, segment(t, 5.82, 6.32))
        draw_text_centered(draw, W // 2, 470 + lerp(18.0, 0.0, e1), "PhoneCam", assets.font("sans_bold", 68), TEXT_PRIMARY, b3 * e1)
        draw_text_centered(draw, W // 2, 558 + lerp(14.0, 0.0, e1), "Free & Open-Source Android Webcam", assets.font("sans_med", 28), TEXT_SECONDARY, b3 * e1)

        e2 = cubic_bezier(EASE_SNAPPY, segment(t, 6.00, 6.50))
        draw_pill(
            canvas,
            cx=W // 2,
            x=None,
            y=int(640 + lerp(18.0, 0.0, e2)),
            text="github.com/primahagantha/phonecam",
            font=assets.font("mono_bold", 23),
            bg=COBALT,
            border=COBALT_LIGHT,
            text_color=TEXT_PRIMARY,
            dot_color=None,
            pad_x=30,
            pad_y=16,
            opacity=b3 * e2,
        )
        draw = ImageDraw.Draw(canvas)
        draw_text_centered(draw, W // 2, 748, "Windows 10 & 11 · Android 8+ · MIT / Apache-2.0", assets.font("mono_med", 18), TEXT_MUTED, b3 * e2)

    return canvas.convert("RGB")


# ---------------------------------------------------------------------------
# Video 3: 9:16 Vertical Reels / Shorts / TikTok (720x1280, 30 FPS, 9.0s)
# Safe band: x in [120, 600], y in [165, 930] (clears top tabs, bottom caption/CTA, right action rail)
# ---------------------------------------------------------------------------
def render_vertical_9x16_frame(assets: StudioAssets, t: float) -> Image.Image:
    W, H = 720, 1280
    CX = W // 2
    canvas = draw_ambient_studio(assets, W, H, t, cobalt_glow_pos=(0.50, 0.30), green_glow_pos=(0.74, 0.72))
    draw = ImageDraw.Draw(canvas)

    # --- Beat 1 (0.0s - 2.85s): Hook + Optical Aperture Reveal ---
    b1 = fade_window(t, 0.0, 0.40, 2.45, 2.85)
    if b1 > 0.0:
        open_p = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.12, 1.05))
        draw_optical_aperture_hero(canvas, assets, CX, 310, 176, open_p, t, b1)
        draw = ImageDraw.Draw(canvas)

        h1 = cubic_bezier(EASE_EMPHASIZED, segment(t, 0.32, 0.90))
        y_off = lerp(22.0, 0.0, h1)
        draw_text_centered(draw, CX, 464 + y_off, "Turn your Android phone", assets.font("sans_bold", 38), TEXT_PRIMARY, b1 * h1)
        draw_text_centered(draw, CX, 514 + y_off, "into a 1080p60 webcam", assets.font("sans_bold", 38), COBALT_LIGHT, b1 * h1)

        h2 = cubic_bezier(EASE_SNAPPY, segment(t, 0.58, 1.15))
        draw_text_centered(draw, CX, 584 + lerp(14.0, 0.0, h2), "Built in Native Rust + GPUI", assets.font("sans_med", 22), TEXT_SECONDARY, b1 * h2)

        draw_pill(
            canvas,
            cx=CX,
            x=None,
            y=646,
            text="100% FREE · OPEN SOURCE",
            font=assets.font("mono_semi", 15),
            bg=BG_CARD,
            border=TALLY_GREEN,
            text_color=TALLY_GREEN,
            dot_color=TALLY_GREEN,
            pad_x=18,
            pad_y=9,
            opacity=b1 * h2,
        )

    # --- Beat 2 (2.70s - 6.30s): Phone + Desktop Live Sync ---
    b2 = fade_window(t, 2.70, 3.15, 5.88, 6.30)
    if b2 > 0.0:
        hp = cubic_bezier(EASE_EMPHASIZED, segment(t, 2.75, 3.22))
        draw = ImageDraw.Draw(canvas)
        draw_text_centered(draw, CX, 174 + lerp(16.0, 0.0, hp), "USB or Wi-Fi. One Native App.", assets.font("sans_bold", 31), TEXT_PRIMARY, b2 * hp)

        # Android frame inside safe band (480 x 218)
        ap = cubic_bezier(EASE_EMPHASIZED, segment(t, 2.85, 3.38))
        aw, ah = 480, 218
        ax = CX - aw // 2
        ay = int(236 + lerp(20.0, 0.0, ap))
        draw_framed_device(canvas, assets.scaled("android", aw, ah), ax, ay, radius=16, border_color=COBALT, opacity=b2 * ap)

        # Animated bridge pulse line between Android and Desktop
        draw = ImageDraw.Draw(canvas)
        bp = cubic_bezier(EASE_SNAPPY, segment(t, 3.10, 3.55))
        draw.line([(CX, ay + ah + 4), (CX, ay + ah + 58)], fill=(*COBALT, int(190 * b2 * bp)), width=3)
        pulse_dot_y = int(lerp(ay + ah + 6, ay + ah + 54, (t * 1.4) % 1.0))
        draw.ellipse([CX - 5, pulse_dot_y - 5, CX + 5, pulse_dot_y + 5], fill=(*TALLY_GREEN, int(255 * b2 * bp)))
        draw_pill(
            canvas,
            cx=CX,
            x=None,
            y=ay + ah + 14,
            text="TCP 48721 · H.264",
            font=assets.font("mono_semi", 13),
            bg=BG_CARD_ELEVATED,
            border=BORDER_SUBTLE,
            text_color=COBALT_LIGHT,
            pad_x=12,
            pad_y=5,
            opacity=b2 * bp,
        )

        # Desktop Studio frame inside safe band (480 x 300)
        dp = cubic_bezier(EASE_EMPHASIZED, segment(t, 3.15, 3.72))
        dw, dh = 480, 300
        dx = CX - dw // 2
        dy = int(516 + lerp(24.0, 0.0, dp))
        draw_framed_device(canvas, assets.scaled("desktop", dw, dh), dx, dy, radius=14, border_color=BORDER_SUBTLE, opacity=b2 * dp)

        # Feature chips cleanly below Desktop (y=842 <= 930 safe band)
        fp = cubic_bezier(EASE_SNAPPY, segment(t, 3.55, 4.05))
        draw_pill(canvas, cx=None, x=CX - 236, y=844, text="3D .cube LUTs", font=assets.font("sans_semi", 16), bg=BG_CARD, border=COBALT, text_color=TEXT_PRIMARY, dot_color=COBALT_LIGHT, pad_x=16, pad_y=8, opacity=b2 * fp)
        draw_pill(canvas, cx=None, x=CX + 20, y=844, text="Auto-Framing", font=assets.font("sans_semi", 16), bg=BG_CARD, border=TALLY_GREEN, text_color=TEXT_PRIMARY, dot_color=TALLY_GREEN, pad_x=16, pad_y=8, opacity=b2 * fp)

    # --- Beat 3 (6.15s - 9.0s): Guarantees + CTA Endcard ---
    b3 = cubic_bezier(EASE_EMPHASIZED, segment(t, 6.15, 6.62))
    if b3 > 0.0:
        draw_optical_aperture_hero(canvas, assets, CX, 240, 108, 1.0, t, b3)
        draw = ImageDraw.Draw(canvas)
        draw_text_centered(draw, CX, 318, "PhoneCam", assets.font("sans_bold", 46), TEXT_PRIMARY, b3)

        # 3 Studio Guarantee Cards inside safe band (x=120..600, y=396..692)
        guarantees = [
            ("No 480p Paywall", "Full 1080p@60 & 4K@30 unlocked", 6.30),
            ("No Kernel Drivers", "User-mode Win10 & Win11 VCam", 6.45),
            ("MIT / Apache-2.0", "~10.5 MB Rust app · Zero telemetry", 6.60),
        ]
        for idx, (title, sub, st) in enumerate(guarantees):
            gp = cubic_bezier(EASE_EMPHASIZED, segment(t, st, st + 0.42))
            if gp <= 0.005:
                continue
            gy0 = int(398 + idx * 100 + lerp(16.0, 0.0, gp))
            draw_panel(canvas, (CX - 240, gy0, CX + 240, gy0 + 84), radius=14, fill=BG_CARD, outline=BORDER_SUBTLE, opacity=b3 * gp)
            draw = ImageDraw.Draw(canvas)
            draw.ellipse([CX - 220, gy0 + 22, CX - 208, gy0 + 34], fill=(*TALLY_GREEN, int(255 * b3 * gp)))
            draw_text_left(draw, CX - 192, gy0 + 16, title, assets.font("sans_bold", 22), TEXT_PRIMARY, b3 * gp)
            draw_text_left(draw, CX - 192, gy0 + 48, sub, assets.font("sans_reg", 15), TEXT_SECONDARY, b3 * gp)

        cp = cubic_bezier(EASE_SNAPPY, segment(t, 6.80, 7.30))
        draw = ImageDraw.Draw(canvas)
        draw_text_centered(
            draw,
            CX,
            718,
            "No 480p Paywall · No Kernel Drivers · MIT/Apache-2.0",
            assets.font("mono_med", 14),
            TEXT_SECONDARY,
            b3 * cp,
        )
        draw_pill(
            canvas,
            cx=CX,
            x=None,
            y=int(768 + lerp(14.0, 0.0, cp)),
            text="github.com/primahagantha/phonecam",
            font=assets.font("mono_bold", 18),
            bg=COBALT,
            border=COBALT_LIGHT,
            text_color=TEXT_PRIMARY,
            dot_color=None,
            pad_x=22,
            pad_y=14,
            opacity=b3 * cp,
        )

    return canvas.convert("RGB")


# ---------------------------------------------------------------------------
# FFmpeg Streaming Encoder & GIF Exporter
# ---------------------------------------------------------------------------
def encode_mp4(
    assets: StudioAssets,
    out_path: Path,
    width: int,
    height: int,
    fps: int,
    duration_sec: float,
    frame_fn,
    crf: int = 20,
    maxrate: str = "2400k",
) -> None:
    total_frames = int(round(duration_sec * fps))
    cmd = [
        "ffmpeg",
        "-y",
        "-f",
        "rawvideo",
        "-vcodec",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{width}x{height}",
        "-r",
        str(fps),
        "-i",
        "-",
        "-c:v",
        "libx264",
        "-preset",
        "slow",
        "-profile:v",
        "high",
        "-level",
        "4.1",
        "-pix_fmt",
        "yuv420p",
        "-crf",
        str(crf),
        "-maxrate",
        maxrate,
        "-bufsize",
        "4800k",
        "-movflags",
        "+faststart",
        str(out_path),
    ]
    print(f"[render] {out_path.name} ({width}x{height} @ {fps}fps, {total_frames} frames)...")
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    assert proc.stdin is not None
    try:
        for i in range(total_frames):
            t = i / float(fps)
            frame = frame_fn(assets, t)
            proc.stdin.write(frame.tobytes())
        proc.stdin.close()
    except BrokenPipeError:
        pass
    stderr_out = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
    ret = proc.wait()
    if ret != 0:
        raise RuntimeError(f"ffmpeg failed for {out_path.name} (code {ret}):\n{stderr_out}")
    size_mb = out_path.stat().st_size / (1024 * 1024)
    print(f"[done]   {out_path.name} -> {size_mb:.2f} MB")


def export_gif(
    assets: StudioAssets,
    gif_path: Path,
    width: int = 800,
    height: int = 450,
    fps: int = 20,
    duration_sec: float = 10.0,
) -> None:
    """Render an optimized 20 FPS palettegen GIF (< 3 MB) using static ambient grid for high delta compression."""
    print(f"[render] {gif_path.name} ({width}x{height} @ {fps}fps palettegen)...")
    total_frames = int(round(duration_sec * fps))
    vf = (
        f"scale={width}:{height}:flags=lanczos,"
        f"split[s0][s1];"
        f"[s0]palettegen=max_colors=80:stats_mode=diff[p];"
        f"[s1][p]paletteuse=dither=none:diff_mode=rectangle"
    )
    cmd = [
        "ffmpeg",
        "-y",
        "-f",
        "rawvideo",
        "-vcodec",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        "1280x720",
        "-r",
        str(fps),
        "-i",
        "-",
        "-vf",
        vf,
        "-loop",
        "0",
        str(gif_path),
    ]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    assert proc.stdin is not None
    try:
        for i in range(total_frames):
            t = i / float(fps)
            frame = render_launch_16x9_frame(assets, t, static_grid=True)
            proc.stdin.write(frame.tobytes())
        proc.stdin.close()
    except BrokenPipeError:
        pass
    stderr_out = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
    ret = proc.wait()
    if ret != 0:
        raise RuntimeError(f"ffmpeg GIF export failed (code {ret}):\n{stderr_out}")
    size_mb = gif_path.stat().st_size / (1024 * 1024)
    print(f"[done]   {gif_path.name} -> {size_mb:.2f} MB")


def main() -> int:
    assets = StudioAssets()

    launch_mp4 = ADS_DIR / "phonecam-ad-launch-16x9.mp4"
    launch_gif = ADS_DIR / "phonecam-ad-launch-16x9.gif"
    social_mp4 = ADS_DIR / "phonecam-ad-social-1x1.mp4"
    vertical_mp4 = ADS_DIR / "phonecam-ad-vertical-9x16.mp4"

    encode_mp4(assets, launch_mp4, 1280, 720, 60, 10.0, render_launch_16x9_frame, crf=19, maxrate="2600k")
    export_gif(assets, launch_gif, width=800, height=450, fps=20, duration_sec=10.0)
    encode_mp4(assets, social_mp4, 1080, 1080, 30, 8.0, render_social_1x1_frame, crf=20, maxrate="2400k")
    encode_mp4(assets, vertical_mp4, 720, 1280, 30, 9.0, render_vertical_9x16_frame, crf=20, maxrate="2200k")

    return 0


if __name__ == "__main__":
    sys.exit(main())
