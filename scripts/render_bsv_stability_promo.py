#!/usr/bin/env python3
"""Render the Bitcoin (BSV) Protocol Stability & Permissionless Innovation Promo (1920x1080 @ 30fps).

Cinematic OLED-obsidian-to-emerald visual language extending the HandCash promo pipeline:
  - Beat 1: Shifting Rules — unstable protocol committee hub + breaking fork tremor
  - Beat 2: The Internet Blueprint — locked TCP/IP bedrock powering permissionless apps above
  - Beat 3: Set in Stone — crystalline emerald BSV locked protocol shield deflecting rule-drift pulses
  - Beat 4: Walled Silos vs. Open Rails — dynamic split wipe from fragmented chains to unified rails
  - Beat 5: Built on HandCash — floating dark-glass HandCash ecosystem card + live commercial mesh
  - Beat 6: Lockup — calm pullback to the global mesh behind the HandCash mark & BSV stability tagline
  - Original 48 kHz stereo procedural electronic underscore ducked cleanly under Kokoro voiceover
"""

from __future__ import annotations

import array
import json
import math
import os
import shutil
import subprocess
import sys
import wave
from concurrent.futures import ProcessPoolExecutor, as_completed
from pathlib import Path

import cairo
import gi

gi.require_version("Pango", "1.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Pango, PangoCairo  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "docs" / "video" / "bsv-stability-promo"
KOKORO_DIR = OUT_DIR / "kokoro"
STILLS_DIR = OUT_DIR / "stills"
TMP_DIR = OUT_DIR / ".tmp-segments"
BRAND_MARK_GREEN = ROOT / "public" / "brand" / "handcash-mark-green.png"

W, H = 1920, 1080
FPS = 30

# Color palette (HandCash neon emerald & OLED dark-cinema tones)
GREEN = (0.341, 1.000, 0.592, 1.0)      # #57FF97
GREEN_HEX = "#57FF97"
CYAN = (0.133, 0.827, 0.933, 1.0)       # #22D3EE
CYAN_HEX = "#22D3EE"
AMBER = (0.961, 0.620, 0.043, 1.0)      # #F59E0B
AMBER_HEX = "#F59E0B"
RED = (0.945, 0.365, 0.345, 1.0)        # #F15D58
RED_HEX = "#F15D58"
PURPLE = (0.659, 0.333, 0.969, 1.0)     # #A855F7
WHITE = (0.965, 0.976, 0.988, 1.0)
MUTED = (0.580, 0.655, 0.720, 1.0)

FONT_SANS = "Liberation Sans"
FONT_MONO = "JetBrainsMono NF"

_IMG_CACHE: dict[str, cairo.ImageSurface] = {}


def load_png(path: Path, key_black_alpha: bool = False) -> cairo.ImageSurface:
    key = f"{path}#kba={int(key_black_alpha)}"
    surf = _IMG_CACHE.get(key)
    if surf is None:
        if not path.exists():
            raise FileNotFoundError(f"Missing asset: {path}")
        raw = cairo.ImageSurface.create_from_png(str(path))
        if not key_black_alpha:
            surf = raw
        else:
            w, h = raw.get_width(), raw.get_height()
            surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, w, h)
            c = cairo.Context(surf)
            c.set_source_surface(raw, 0, 0)
            c.paint()
            surf.flush()
            buf = surf.get_data()
            peak = 1
            for i in range(0, len(buf), 4):
                m = max(buf[i], buf[i + 1], buf[i + 2])
                if m > peak:
                    peak = m
            scale = 255.0 / peak
            for i in range(0, len(buf), 4):
                b, g, r = buf[i], buf[i + 1], buf[i + 2]
                a = min(255, int(max(b, g, r) * scale))
                if a <= 4:
                    buf[i] = buf[i + 1] = buf[i + 2] = buf[i + 3] = 0
                else:
                    buf[i] = min(b, a)
                    buf[i + 1] = min(g, a)
                    buf[i + 2] = min(r, a)
                    buf[i + 3] = a
            surf.mark_dirty()
        _IMG_CACHE[key] = surf
    return surf


# ---------------------------------------------------------------------------
# Easing & math utilities
# ---------------------------------------------------------------------------
def clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if v < lo else (hi if v > hi else v)


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def ease_out_cubic(t: float) -> float:
    t = clamp(t)
    return 1.0 - (1.0 - t) ** 3


def ease_in_out_cubic(t: float) -> float:
    t = clamp(t)
    return 4 * t * t * t if t < 0.5 else 1 - ((-2 * t + 2) ** 3) / 2


def seg(t: float, t0: float, t1: float) -> float:
    if t1 <= t0:
        return 1.0 if t >= t0 else 0.0
    return ease_out_cubic(clamp((t - t0) / (t1 - t0)))


def smooth_seg(t: float, t0: float, t1: float) -> float:
    if t1 <= t0:
        return 1.0 if t >= t0 else 0.0
    return ease_in_out_cubic(clamp((t - t0) / (t1 - t0)))


def lin_seg(t: float, t0: float, t1: float) -> float:
    if t1 <= t0:
        return 1.0 if t >= t0 else 0.0
    return clamp((t - t0) / (t1 - t0))


def pulse(t: float, freq: float = 1.0, phase: float = 0.0) -> float:
    return 0.5 + 0.5 * math.sin(2.0 * math.pi * (t * freq + phase))


def with_alpha(col: tuple[float, float, float, float], a: float) -> tuple[float, float, float, float]:
    return (col[0], col[1], col[2], clamp(col[3] * a))


# ---------------------------------------------------------------------------
# Open Commercial Mesh Topology (12 ecosystem nodes for Beats 5 & 6)
# ---------------------------------------------------------------------------
NODES = [
    ("studio",   "$studio",   "Game Studio", "studio",  240, 370, -140,  205, GREEN),
    ("commerce", "$store",    "Commerce",    "cart",    195, 420,  -95,  -45, CYAN),
    ("media",    "$creator",  "Media",       "wave",    305, 410,  255,  210, AMBER),
    ("market",   "$market",   "Marketplace", "swap",     60, 390,  180,  -80, PURPLE),
    ("payroll",  "$global",   "Global Pay",  "globe",   115, 380,  -15, -255, GREEN),
    ("social",   "$social",   "Social App",  "nodes",   155, 455, -455, -200, CYAN),
    ("wallet",   "$wallet",   "Self-Custody","lock",     20, 465,  475, -210, GREEN),
    ("saas",     "$api",      "Micro-APIs",  "code",    345, 490,  555,   85, CYAN),
    ("user1",    "$maya",     "Customer",    "player",  272, 375,  690, -110, GREEN),
    ("brand",    "$brand",    "Enterprise",  "shield",  328, 535,  710,  235, AMBER),
    ("builder",  "$dev",      "Builder",     "prism",   215, 505, -690,  235, GREEN),
    ("vault",    "$assets",   "Ownership",   "diamond", 172, 520, -710, -135, PURPLE),
]

MESH_EDGES = [
    ("vault", "social"), ("vault", "builder"), ("vault", "commerce"),
    ("social", "payroll"), ("social", "commerce"), ("social", "studio"),
    ("builder", "studio"), ("builder", "commerce"),
    ("commerce", "payroll"), ("commerce", "studio"), ("commerce", "market"),
    ("studio", "media"), ("studio", "market"),
    ("payroll", "market"), ("payroll", "wallet"),
    ("market", "wallet"), ("market", "saas"), ("market", "media"),
    ("wallet", "user1"), ("wallet", "saas"),
    ("user1", "saas"), ("user1", "brand"),
    ("saas", "brand"), ("saas", "media"), ("media", "brand"),
]

BOKEH = [
    ((i * 397) % W, (i * 251) % H, 18 + (i * 19) % 58, 4.0 + (i % 5) * 2.4, -2.2 - (i % 4) * 1.3, i * 0.71, 0.35 + (i % 4) * 0.2)
    for i in range(28)
]

SHARDS = [
    (i * (2.0 * math.pi / 42.0) + (i % 3) * 0.08, 130.0 + (i * 53) % 410, 4.0 + (i % 5) * 2.1, (i % 7) * 0.035)
    for i in range(42)
]


def mesh_pos(node: tuple, gt: float, idx: int) -> tuple[float, float]:
    dx = math.sin(gt * 0.52 + idx * 1.3) * 6.5
    dy = math.cos(gt * 0.45 + idx * 1.7) * 5.5
    return node[6] + dx, node[7] + dy


# ---------------------------------------------------------------------------
# Core Cairo drawing primitives
# ---------------------------------------------------------------------------
def rounded_rect(ctx: cairo.Context, x: float, y: float, w: float, h: float, r: float) -> None:
    r = min(r, w / 2.0, h / 2.0)
    ctx.new_sub_path()
    ctx.arc(x + w - r, y + r, r, -math.pi / 2, 0)
    ctx.arc(x + w - r, y + h - r, r, 0, math.pi / 2)
    ctx.arc(x + r, y + h - r, r, math.pi / 2, math.pi)
    ctx.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
    ctx.close_path()


def fill_rounded(ctx: cairo.Context, x: float, y: float, w: float, h: float, r: float, color: tuple) -> None:
    rounded_rect(ctx, x, y, w, h, r)
    ctx.set_source_rgba(*color)
    ctx.fill()


def stroke_rounded(ctx: cairo.Context, x: float, y: float, w: float, h: float, r: float, color: tuple, lw: float = 1.6) -> None:
    rounded_rect(ctx, x, y, w, h, r)
    ctx.set_source_rgba(*color)
    ctx.set_line_width(lw)
    ctx.stroke()


def draw_text(
    ctx: cairo.Context,
    text: str,
    x: float,
    y: float,
    size: float = 20,
    color: tuple = WHITE,
    bold: bool = False,
    mono: bool = False,
    align: str = "left",
    letter_spacing: int = 0,
    markup: bool = False,
) -> tuple[float, float]:
    layout = PangoCairo.create_layout(ctx)
    family = FONT_MONO if mono else FONT_SANS
    weight = "Bold" if bold else "Normal"
    desc = Pango.FontDescription(f"{family} {weight} {size}px")
    layout.set_font_description(desc)
    if letter_spacing:
        attrs = Pango.AttrList()
        attrs.insert(Pango.attr_letter_spacing_new(letter_spacing * Pango.SCALE))
        layout.set_attributes(attrs)
    if align == "center":
        layout.set_alignment(Pango.Alignment.CENTER)
    elif align == "right":
        layout.set_alignment(Pango.Alignment.RIGHT)
    if markup:
        layout.set_markup(text, -1)
    else:
        layout.set_text(text, -1)
    _, logical = layout.get_pixel_extents()
    tw, th = logical.width, logical.height
    dx = x - tw / 2.0 if align == "center" else (x - tw if align == "right" else x)
    ctx.save()
    ctx.set_source_rgba(*color)
    ctx.move_to(dx, y)
    PangoCairo.show_layout(ctx, layout)
    ctx.restore()
    return tw, th


def draw_cinema_subtitle(ctx: cairo.Context, scene: dict, local_t: float, dur: float) -> None:
    a_in = seg(local_t, 0.22, 0.58)
    a_out = 1.0 - lin_seg(local_t, dur - 0.52, dur - 0.12)
    a = clamp(min(a_in, a_out))
    if a <= 0.02:
        return
    g = cairo.LinearGradient(0, H - 175, 0, H)
    g.add_color_stop_rgba(0.0, 0.01, 0.02, 0.02, 0.0)
    g.add_color_stop_rgba(1.0, 0.01, 0.02, 0.02, 0.84 * a)
    ctx.set_source(g)
    ctx.rectangle(0, H - 175, W, 175)
    ctx.fill()

    cap = scene["caption"]
    accent_phrase = scene.get("accentPhrase", "")
    accent_name = scene.get("accentColor", "green")
    hex_map = {"green": GREEN_HEX, "red": RED_HEX, "cyan": CYAN_HEX, "amber": AMBER_HEX}
    ahex = hex_map.get(accent_name, GREEN_HEX)
    esc = cap.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    if accent_phrase and accent_phrase in cap:
        a_esc = accent_phrase.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
        esc = esc.replace(a_esc, f'<span foreground="{ahex}">{a_esc}</span>', 1)
    y_off = (1.0 - a_in) * 10.0
    draw_text(ctx, cap, W / 2.0, H - 84 + y_off + 2, size=39, color=(0.0, 0.0, 0.0, 0.68 * a), bold=True, align="center")
    draw_text(ctx, esc, W / 2.0, H - 84 + y_off, size=39, color=with_alpha(WHITE, a), bold=True, align="center", markup=True)


def draw_atmosphere(ctx: cairo.Context, gt: float, mood: float = 1.0, cyan_tint: float = 0.0) -> None:
    """OLED dark atmosphere: mood=0 crimson instability, mood=1 emerald stability, cyan_tint for TCP/IP."""
    r0 = lerp(0.034, 0.011, mood)
    g0 = lerp(0.012, lerp(0.028, 0.024, cyan_tint), mood)
    b0 = lerp(0.015, lerp(0.020, 0.034, cyan_tint), mood)
    ctx.set_source_rgba(r0, g0, b0, 1.0)
    ctx.paint()

    cx, cy = W * 0.50, H * 0.46
    rad = cairo.RadialGradient(cx, cy, 40, cx, cy, 980)
    ar = lerp(0.28, 0.035, mood)
    ag = lerp(0.045, lerp(0.22, 0.17, cyan_tint), mood)
    ab = lerp(0.045, lerp(0.12, 0.25, cyan_tint), mood)
    rad.add_color_stop_rgba(0.0, ar, ag, ab, 0.48)
    rad.add_color_stop_rgba(0.55, ar * 0.42, ag * 0.42, ab * 0.42, 0.16)
    rad.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0)
    ctx.set_source(rad)
    ctx.paint()

    br = lerp(0.86, lerp(0.34, 0.14, cyan_tint), mood)
    bg = lerp(0.24, lerp(1.00, 0.83, cyan_tint), mood)
    bb = lerp(0.18, lerp(0.59, 0.93, cyan_tint), mood)
    for bx0, by0, r, vx, vy, ph, depth in BOKEH:
        bx = (bx0 + gt * vx) % (W + 160) - 80
        by = (by0 + gt * vy) % (H + 160) - 80
        op = (0.022 + 0.018 * pulse(gt, 0.18, ph)) * depth
        pat = cairo.RadialGradient(bx, by, 1, bx, by, r)
        pat.add_color_stop_rgba(0.0, br, bg, bb, op)
        pat.add_color_stop_rgba(1.0, br, bg, bb, 0.0)
        ctx.set_source(pat)
        ctx.new_sub_path()
        ctx.arc(bx, by, r, 0, 2 * math.pi)
        ctx.fill()


def draw_node_icon(ctx: cairo.Context, kind: str, x: float, y: float, r: float, color: tuple, alpha: float) -> None:
    a = clamp(alpha)
    ctx.save()
    ctx.translate(x, y)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.96 * a)
    ctx.set_line_width(max(1.8, r * 0.095))
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    s = r * 0.44
    if kind == "studio":
        rounded_rect(ctx, -s * 1.12, -s * 0.60, s * 2.24, s * 1.20, s * 0.50)
        ctx.stroke()
        ctx.new_path()
        ctx.move_to(-s * 0.56, -s * 0.22); ctx.line_to(-s * 0.56, s * 0.22)
        ctx.move_to(-s * 0.78, 0); ctx.line_to(-s * 0.34, 0)
        ctx.stroke()
        for dx, dy in ((s * 0.45, -s * 0.14), (s * 0.70, s * 0.14)):
            ctx.new_path(); ctx.arc(dx, dy, s * 0.12, 0, 2 * math.pi); ctx.fill()
    elif kind == "prism":
        pts = [(0, -s * 1.02), (s * 0.90, -s * 0.50), (s * 0.90, s * 0.50), (0, s * 1.02), (-s * 0.90, s * 0.50), (-s * 0.90, -s * 0.50)]
        ctx.move_to(*pts[0])
        for px, py in pts[1:]:
            ctx.line_to(px, py)
        ctx.close_path(); ctx.stroke()
        ctx.move_to(0, 0); ctx.line_to(0, s * 1.02)
        ctx.move_to(0, 0); ctx.line_to(s * 0.90, -s * 0.50)
        ctx.move_to(0, 0); ctx.line_to(-s * 0.90, -s * 0.50)
        ctx.stroke()
    elif kind == "wave":
        ctx.new_path(); ctx.arc(0, s * 0.15, s * 0.22, 0, 2 * math.pi); ctx.fill()
        for rr in (s * 0.58, s * 0.98):
            ctx.new_path(); ctx.arc(0, s * 0.15, rr, -math.pi * 0.78, -math.pi * 0.22); ctx.stroke()
    elif kind == "swap":
        ctx.move_to(-s * 0.85, -s * 0.32); ctx.line_to(s * 0.85, -s * 0.32)
        ctx.move_to(s * 0.45, -s * 0.68); ctx.line_to(s * 0.85, -s * 0.32); ctx.line_to(s * 0.45, s * 0.04)
        ctx.move_to(s * 0.85, s * 0.38); ctx.line_to(-s * 0.85, s * 0.38)
        ctx.move_to(-s * 0.45, s * 0.02); ctx.line_to(-s * 0.85, s * 0.38); ctx.line_to(-s * 0.45, s * 0.74)
        ctx.stroke()
    elif kind == "shield":
        ctx.move_to(0, -s * 0.95); ctx.line_to(s * 0.82, -s * 0.55); ctx.line_to(s * 0.68, s * 0.35)
        ctx.line_to(0, s * 0.95); ctx.line_to(-s * 0.68, s * 0.35); ctx.line_to(-s * 0.82, -s * 0.55)
        ctx.close_path(); ctx.stroke()
    elif kind == "diamond":
        ctx.move_to(0, -s * 0.95); ctx.line_to(s * 0.82, 0); ctx.line_to(0, s * 0.95); ctx.line_to(-s * 0.82, 0)
        ctx.close_path(); ctx.stroke()
    elif kind == "lock":
        rounded_rect(ctx, -s * 0.72, -s * 0.12, s * 1.44, s * 1.02, s * 0.22)
        ctx.stroke()
        ctx.new_path()
        ctx.arc(0, -s * 0.12, s * 0.46, math.pi, 2 * math.pi)
        ctx.stroke()
        ctx.new_path(); ctx.arc(0, s * 0.36, s * 0.14, 0, 2 * math.pi); ctx.fill()
    elif kind == "globe":
        ctx.new_path(); ctx.arc(0, 0, s * 0.88, 0, 2 * math.pi); ctx.stroke()
        ctx.move_to(-s * 0.88, 0); ctx.line_to(s * 0.88, 0); ctx.stroke()
        ctx.save(); ctx.scale(0.48, 1.0)
        ctx.new_path(); ctx.arc(0, 0, s * 0.88, 0, 2 * math.pi); ctx.stroke()
        ctx.restore()
    elif kind == "cart":
        rounded_rect(ctx, -s * 0.78, -s * 0.35, s * 1.56, s * 1.15, s * 0.24)
        ctx.stroke()
        ctx.new_path(); ctx.arc(0, -s * 0.35, s * 0.44, math.pi, 2 * math.pi); ctx.stroke()
    elif kind == "code":
        ctx.move_to(-s * 0.36, -s * 0.55); ctx.line_to(-s * 0.92, 0); ctx.line_to(-s * 0.36, s * 0.55)
        ctx.move_to(s * 0.36, -s * 0.55); ctx.line_to(s * 0.92, 0); ctx.line_to(s * 0.36, s * 0.55)
        ctx.move_to(s * 0.14, -s * 0.68); ctx.line_to(-s * 0.14, s * 0.68)
        ctx.stroke()
    elif kind == "nodes":
        pts = [(0, -s * 0.74), (-s * 0.74, s * 0.54), (s * 0.74, s * 0.54)]
        ctx.move_to(*pts[0]); ctx.line_to(*pts[1]); ctx.line_to(*pts[2]); ctx.close_path(); ctx.stroke()
        for px, py in pts:
            ctx.new_path(); ctx.arc(px, py, s * 0.20, 0, 2 * math.pi); ctx.fill()
    elif kind == "mail":
        rounded_rect(ctx, -s * 0.94, -s * 0.62, s * 1.88, s * 1.24, s * 0.20); ctx.stroke()
        ctx.move_to(-s * 0.84, -s * 0.50); ctx.line_to(0, s * 0.14); ctx.line_to(s * 0.84, -s * 0.50); ctx.stroke()
    elif kind == "cloud":
        ctx.new_path()
        ctx.arc(-s * 0.42, s * 0.12, s * 0.42, math.pi * 0.5, math.pi * 1.5)
        ctx.arc(0, -s * 0.26, s * 0.52, math.pi, 2 * math.pi)
        ctx.arc(s * 0.48, s * 0.12, s * 0.38, -math.pi * 0.5, math.pi * 0.5)
        ctx.close_path(); ctx.stroke()
    elif kind == "fork":
        ctx.move_to(0, s * 0.85); ctx.line_to(0, 0)
        ctx.move_to(0, 0); ctx.line_to(-s * 0.70, -s * 0.72)
        ctx.move_to(0, 0); ctx.line_to(s * 0.70, -s * 0.72)
        ctx.stroke()
        for px, py in ((-s * 0.70, -s * 0.72), (s * 0.70, -s * 0.72), (0, s * 0.85)):
            ctx.new_path(); ctx.arc(px, py, s * 0.17, 0, 2 * math.pi); ctx.fill()
    else:
        ctx.new_path(); ctx.arc(0, -s * 0.36, s * 0.36, 0, 2 * math.pi); ctx.stroke()
        ctx.new_path(); ctx.arc(0, s * 0.95, s * 0.78, -math.pi * 0.84, -math.pi * 0.16); ctx.stroke()
    ctx.restore()


def draw_glow_edge(
    ctx: cairo.Context,
    x0: float,
    y0: float,
    x1: float,
    y1: float,
    color: tuple,
    alpha: float,
    gt: float,
    seed: int,
    pulse_count: int = 2,
    speed: float = 0.26,
    lw: float = 2.0,
    pulse_color: tuple | None = None,
    dashed: bool = False,
) -> None:
    a = clamp(alpha)
    if a <= 0.015:
        return
    ctx.save()
    if dashed:
        ctx.set_dash([10.0, 9.0], (gt * 28.0 + seed * 7.0) % 19.0)
    ctx.new_path()
    ctx.set_source_rgba(color[0], color[1], color[2], 0.16 * a)
    ctx.set_line_width(lw * 3.6)
    ctx.move_to(x0, y0); ctx.line_to(x1, y1); ctx.stroke()
    ctx.set_source_rgba(color[0], color[1], color[2], 0.74 * a)
    ctx.set_line_width(lw)
    ctx.move_to(x0, y0); ctx.line_to(x1, y1); ctx.stroke()
    ctx.restore()

    if pulse_count > 0:
        pc = pulse_color or color
        for k in range(pulse_count):
            u = (gt * speed + (seed * 0.19) + k / pulse_count) % 1.0
            px = lerp(x0, x1, u)
            py = lerp(y0, y1, u)
            pa = math.sin(u * math.pi) * a
            ctx.new_path(); ctx.arc(px, py, lw * 3.8, 0, 2 * math.pi)
            ctx.set_source_rgba(pc[0], pc[1], pc[2], 0.24 * pa); ctx.fill()
            ctx.new_path(); ctx.arc(px, py, lw * 1.6, 0, 2 * math.pi)
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.92 * pa); ctx.fill()


def draw_pill_badge(ctx: cairo.Context, text: str, cx: float, cy: float, color: tuple, alpha: float, font_size: float = 14.5) -> None:
    a = clamp(alpha)
    if a <= 0.02:
        return
    layout = PangoCairo.create_layout(ctx)
    layout.set_font_description(Pango.FontDescription(f"{FONT_MONO} Bold {font_size}px"))
    layout.set_text(text, -1)
    _, log = layout.get_pixel_extents()
    pw, ph = log.width + 20, log.height + 10
    fill_rounded(ctx, cx - pw / 2.0, cy - ph / 2.0, pw, ph, ph / 2.0, (0.03, 0.06, 0.05, 0.95 * a))
    stroke_rounded(ctx, cx - pw / 2.0, cy - ph / 2.0, pw, ph, ph / 2.0, with_alpha(color, 0.90 * a), 1.6)
    ctx.save()
    ctx.set_source_rgba(color[0], color[1], color[2], a)
    ctx.move_to(cx - log.width / 2.0, cy - log.height / 2.0)
    PangoCairo.show_layout(ctx, layout)
    ctx.restore()


def draw_peer_node(
    ctx: cairo.Context,
    x: float,
    y: float,
    radius: float,
    handle: str,
    role: str,
    icon_kind: str,
    ring_color: tuple,
    alpha: float = 1.0,
    glow_boost: float = 0.0,
    show_labels: bool = True,
    badge_text: str = "",
    badge_color: tuple = GREEN,
) -> None:
    a = clamp(alpha)
    if a <= 0.02:
        return
    hr = radius * (2.2 + 0.55 * glow_boost)
    pat = cairo.RadialGradient(x, y, radius * 0.45, x, y, hr)
    pat.add_color_stop_rgba(0.0, ring_color[0], ring_color[1], ring_color[2], (0.28 + 0.24 * glow_boost) * a)
    pat.add_color_stop_rgba(1.0, ring_color[0], ring_color[1], ring_color[2], 0.0)
    ctx.set_source(pat)
    ctx.new_path(); ctx.arc(x, y, hr, 0, 2 * math.pi); ctx.fill()

    ctx.new_path(); ctx.arc(x, y, radius, 0, 2 * math.pi)
    ctx.set_source_rgba(0.045, 0.068, 0.062, 0.95 * a); ctx.fill()
    ctx.new_path(); ctx.arc(x, y, radius, 0, 2 * math.pi)
    ctx.set_source_rgba(ring_color[0], ring_color[1], ring_color[2], (0.88 + 0.12 * glow_boost) * a)
    ctx.set_line_width(2.4 + glow_boost * 1.4); ctx.stroke()

    draw_node_icon(ctx, icon_kind, x, y, radius, ring_color, a)

    if show_labels:
        draw_text(ctx, handle, x, y + radius + 9, size=19.5, color=with_alpha(WHITE, a), bold=True, align="center")
        if role:
            draw_text(ctx, role, x, y + radius + 33, size=14.0, color=with_alpha(MUTED, 0.88 * a), align="center")

    if badge_text:
        draw_pill_badge(ctx, badge_text, x, y - radius - 22.0, badge_color, a)


def draw_world_mesh(
    ctx: cairo.Context,
    gt: float,
    cam_x: float,
    cam_y: float,
    zoom: float,
    edge_alpha: float = 1.0,
    node_alpha: float = 1.0,
    dim: float = 1.0,
    highlight_nodes: dict[str, tuple[float, str, tuple]] | None = None,
) -> dict[str, tuple[float, float]]:
    screen_pos: dict[str, tuple[float, float]] = {}
    for i, node in enumerate(NODES):
        wx, wy = mesh_pos(node, gt, i)
        sx = W / 2.0 + (wx - cam_x) * zoom
        sy = H * 0.47 + (wy - cam_y) * zoom
        screen_pos[node[0]] = (sx, sy)

    if edge_alpha > 0.015:
        for idx, (a_id, b_id) in enumerate(MESH_EDGES):
            x0, y0 = screen_pos[a_id]
            x1, y1 = screen_pos[b_id]
            draw_glow_edge(ctx, x0, y0, x1, y1, GREEN, edge_alpha * dim, gt, idx, pulse_count=2, speed=0.22 + (idx % 4) * 0.04, lw=2.0 * clamp(zoom, 0.7, 1.35))

    hl = highlight_nodes or {}
    for node in NODES:
        nid, handle, role, icon_kind, _, _, _, _, tint = node
        sx, sy = screen_pos[nid]
        boost, b_txt, b_col = hl.get(nid, (0.0, "", GREEN))
        rad = 31.0 * clamp(zoom, 0.78, 1.35)
        draw_peer_node(
            ctx, sx, sy, rad, handle, role, icon_kind, tint,
            alpha=node_alpha * dim, glow_boost=boost,
            show_labels=(dim > 0.35), badge_text=b_txt, badge_color=b_col
        )
    return screen_pos


# ---------------------------------------------------------------------------
# Beat 1: Shifting Rules (Committee Governance & Breaking Forks)
# ---------------------------------------------------------------------------
def render_shifting_rules(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=0.0)
    cx, cy = W / 2.0, H * 0.46
    zoom = lerp(0.95, 1.03, ease_in_out_cubic(lin_seg(t, 0.0, dur)))

    # Unstable drift & tremor escalating across the beat
    drift_phase = smooth_seg(t, 1.2, dur)
    tremor = smooth_seg(t, dur - 1.4, dur)
    jx = math.sin(t * 24.0) * (2.5 + 4.5 * tremor)
    jy = math.cos(t * 19.0) * (2.0 + 3.5 * tremor)

    # 8 businesses/apps trapped around the shifting committee hub
    trapped = [
        ("Commerce",   "Checkout",  "cart",    208, 490, "BREAKING v4",   RED,   1.8),
        ("Games",      "Live Ops",  "studio",  152, 480, "RULE DRIFT",    AMBER, 2.5),
        ("Payroll",    "Treasury",  "globe",   112, 430, "FORK RISK",     RED,   3.3),
        ("Wallets",    "Custody",   "lock",     65, 455, "RE-AUDIT",      AMBER, 4.1),
        ("Markets",    "Orderbook", "swap",     22, 515, "HALTED",        RED,   4.9),
        ("Media",      "Royalties", "wave",    336, 515, "FEE SPIKE",     AMBER, 5.6),
        ("Micro-APIs", "Endpoints", "code",    292, 425, "DEPRECATED",    RED,   6.2),
        ("Creators",   "Assets",    "diamond", 250, 445, "MIGRATE NOW",   AMBER, 6.8),
    ]

    pts = []
    for i, (title, role, icon, deg, rad, warn, wcol, wt) in enumerate(trapped):
        ang = math.radians(deg) + math.sin(t * 0.9 + i * 1.1) * 0.03 * drift_phase
        sx = cx + math.cos(ang) * rad * 1.26 * zoom
        sy = cy + math.sin(ang) * rad * 0.78 * zoom
        pts.append((title, role, icon, sx, sy, warn, wcol, wt))

    # Choked dashed crimson spokes showing unstable dependencies
    for i, (_, _, _, sx, sy, _, wcol, wt) in enumerate(pts):
        broken = t >= wt
        draw_glow_edge(
            ctx, sx, sy, cx + jx, cy + jy, RED if broken else (0.75, 0.35, 0.32, 1.0),
            0.84, gt, i, pulse_count=2, speed=0.14 + (i % 3) * 0.025, lw=2.2,
            pulse_color=AMBER, dashed=broken
        )

    for i, (title, role, icon, sx, sy, warn, wcol, wt) in enumerate(pts):
        na = seg(t, 0.08 + i * 0.05, 0.55 + i * 0.05)
        show_warn = seg(t, wt, wt + 0.45)
        draw_peer_node(
            ctx, sx, sy, 31.0 * zoom, title, role, icon,
            wcol if show_warn > 0.3 else (0.60, 0.64, 0.70, 1.0),
            alpha=na, glow_boost=0.45 * show_warn,
            badge_text=warn if show_warn > 0.25 else "", badge_color=wcol
        )

    # Central Committee Governance Hub (unstable rotating fractured ring)
    hr = 148.0 * zoom
    glow = cairo.RadialGradient(cx + jx, cy + jy, hr * 0.3, cx + jx, cy + jy, hr * 2.15)
    glow.add_color_stop_rgba(0.0, RED[0], RED[1], RED[2], 0.34 + 0.24 * tremor)
    glow.add_color_stop_rgba(1.0, RED[0], RED[1], RED[2], 0.0)
    ctx.set_source(glow)
    ctx.new_sub_path(); ctx.arc(cx + jx, cy + jy, hr * 2.15, 0, 2 * math.pi); ctx.fill()

    ctx.new_path(); ctx.arc(cx + jx, cy + jy, hr, 0, 2 * math.pi)
    ctx.set_source_rgba(0.09, 0.09, 0.12, 0.98); ctx.fill()

    # Segmented shifting outer arcs representing competing dev committees
    ctx.save()
    ctx.translate(cx + jx, cy + jy)
    ctx.rotate(t * 0.35)
    for k in range(3):
        a0 = k * (2 * math.pi / 3.0) + 0.14
        a1 = (k + 1) * (2 * math.pi / 3.0) - 0.14
        ctx.new_path(); ctx.arc(0, 0, hr + 12, a0, a1)
        ctx.set_source_rgba(AMBER[0], AMBER[1], AMBER[2], 0.72)
        ctx.set_line_width(3.0); ctx.stroke()
    ctx.restore()

    ctx.new_path(); ctx.arc(cx + jx, cy + jy, hr, 0, 2 * math.pi)
    ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.94); ctx.set_line_width(3.8); ctx.stroke()

    # Emerald cracks forming right before Beat 2 reveal
    if tremor > 0.05:
        ctx.save()
        ctx.set_source_rgba(CYAN[0], CYAN[1], CYAN[2], 0.85 * tremor)
        ctx.set_line_width(2.5)
        for k in range(6):
            ang = k * (math.pi / 3.0) + 0.25
            ctx.move_to(cx + jx, cy + jy)
            ctx.line_to(cx + jx + math.cos(ang) * hr * 0.92 * tremor, cy + jy + math.sin(ang) * hr * 0.92 * tremor)
        ctx.stroke()
        ctx.restore()

    # Rotating version text showing constant protocol churn
    vers = ["SPEC v2.4", "FORK v3.1", "UPGRADE v4.0", "PATCH v4.8"]
    ver_lbl = vers[int(t / 2.2) % len(vers)]
    draw_text(ctx, "Core Committee", cx + jx, cy + jy - 34, size=30, color=WHITE, bold=True, align="center")
    draw_text(ctx, "rewrites rules underneath you", cx + jx, cy + jy + 8, size=15.5, color=MUTED, align="center")
    draw_pill_badge(ctx, ver_lbl, cx + jx, cy + jy + 58, RED, 0.95, font_size=14.0)

    pill_a = seg(t, 0.55, 1.1)
    if pill_a > 0.02:
        pw, ph = 380, 44
        px, py = cx + jx - pw / 2.0, cy + jy - hr - 66
        fill_rounded(ctx, px, py, pw, ph, 22, with_alpha(AMBER, 0.96 * pill_a))
        draw_text(ctx, "MOVING GOALPOSTS · BREAKING FORKS", cx + jx, py + 12, size=15.5, color=(0.06, 0.05, 0.03, pill_a), bold=True, mono=True, align="center")


# ---------------------------------------------------------------------------
# Beat 2: The Internet Blueprint (Locked TCP/IP Bedrock)
# ---------------------------------------------------------------------------
def render_tcpip_blueprint(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    mood = smooth_seg(t, 0.0, 1.3)
    draw_atmosphere(ctx, gt, mood=mood, cyan_tint=0.85)

    # Residual dispersing shards from Beat 1 hub
    if t < 1.9:
        cx, cy = W / 2.0, H * 0.46
        for ang, dist, sz, dly in SHARDS:
            sp = lin_seg(t, dly, dly + 1.5)
            if 0.0 < sp < 1.0:
                ep = ease_out_cubic(sp)
                sx = cx + math.cos(ang) * (45.0 + dist * ep)
                sy = cy + math.sin(ang) * (45.0 + dist * ep * 0.72)
                sa = (1.0 - sp) ** 1.5
                col = CYAN if sp > 0.25 else RED
                ctx.new_path(); ctx.arc(sx, sy, sz * (1.0 - 0.5 * sp), 0, 2 * math.pi)
                ctx.set_source_rgba(col[0], col[1], col[2], 0.85 * sa); ctx.fill()

    # Horizontal Locked TCP/IP Bedrock Band
    bar_in = ease_out_cubic(lin_seg(t, 0.25, 1.45))
    bx, by, bw, bh = 136.0, 588.0, 1648.0, 178.0
    cur_w = bw * bar_in
    cur_x = W / 2.0 - cur_w / 2.0

    if bar_in > 0.02:
        # Bedrock outer cyan glow
        g = cairo.LinearGradient(0, by - 48, 0, by + bh + 48)
        g.add_color_stop_rgba(0.0, CYAN[0], CYAN[1], CYAN[2], 0.0)
        g.add_color_stop_rgba(0.5, CYAN[0], CYAN[1], CYAN[2], 0.16 * bar_in)
        g.add_color_stop_rgba(1.0, CYAN[0], CYAN[1], CYAN[2], 0.0)
        ctx.set_source(g)
        ctx.rectangle(cur_x - 40, by - 48, cur_w + 80, bh + 96)
        ctx.fill()

        fill_rounded(ctx, cur_x, by, cur_w, bh, 22, (0.028, 0.062, 0.082, 0.96 * bar_in))
        stroke_rounded(ctx, cur_x, by, cur_w, bh, 22, with_alpha(CYAN, 0.88 * bar_in), 2.4)

        # Internal horizontal packet rails (smooth, predictable, zero jitter)
        if bar_in > 0.55:
            ra = seg(t, 0.75, 1.5)
            for lane_i, ly in enumerate((by + 42, by + 136)):
                draw_glow_edge(ctx, bx + 42, ly, bx + bw - 42, ly, CYAN, 0.55 * ra, gt, lane_i * 5 + 3, pulse_count=5, speed=0.20 + lane_i * 0.05, lw=1.8, pulse_color=GREEN)

            # Bedrock title & locked timeline milestones
            draw_text(ctx, "TCP/IP  ·  LOCKED OPEN PROTOCOL", W / 2.0, by + 68, size=29, color=with_alpha(WHITE, ra), bold=True, mono=True, align="center", letter_spacing=3)
            milestones = [(1983, 0.12), (1995, 0.31), (2007, 0.50), (2016, 0.69), (2026, 0.88)]
            for yr, frac in milestones:
                mx = bx + bw * frac
                ctx.new_path(); ctx.move_to(mx, by + bh - 26); ctx.line_to(mx, by + bh - 8)
                ctx.set_source_rgba(CYAN[0], CYAN[1], CYAN[2], 0.75 * ra); ctx.set_line_width(2.0); ctx.stroke()
                draw_text(ctx, str(yr), mx, by + bh + 12, size=15.5, color=with_alpha(MUTED, 0.9 * ra), mono=True, align="center")

    # Permissionless Internet Apps blooming freely ABOVE the locked bedrock
    apps = [
        ("Open Web",   "HTTP / HTML",  "globe",  230, 260, CYAN,   1.3),
        ("Email",      "SMTP",         "mail",   485, 230, GREEN,  1.8),
        ("Streaming",  "Live Media",   "wave",   735, 260, AMBER,  2.3),
        ("Cloud",      "Global Scale", "cloud", 1185, 230, CYAN,   2.8),
        ("Commerce",   "Online Trade", "cart",  1435, 260, GREEN,  3.3),
        ("Platforms",  "Open Markets", "nodes", 1690, 230, PURPLE, 3.8),
    ]
    for idx, (title, role, icon, ax, ay, col, t0) in enumerate(apps):
        aa = seg(t, t0, t0 + 0.75)
        if aa <= 0.02:
            continue
        # Clean vertical pillar rising straight out of the locked TCP/IP layer below the node label
        stem_y = lerp(by, ay + 102, ease_out_cubic(lin_seg(t, t0, t0 + 0.65)))
        draw_glow_edge(ctx, ax, by, ax, stem_y, col, 0.88 * aa, gt, 20 + idx, pulse_count=2, speed=0.30, lw=2.4)
        draw_peer_node(ctx, ax, ay, 42.0, title, role, icon, col, alpha=aa, glow_boost=0.30)

    # Permissionless seam badge right above the bedrock
    seam_a = seg(t, 2.2, 3.0)
    if seam_a > 0.02:
        draw_pill_badge(ctx, "NO GATEKEEPERS  ·  NO PERMISSION NEEDED", W / 2.0, by - 28, GREEN, seam_a, font_size=15.5)


# ---------------------------------------------------------------------------
# Beat 3: Set in Stone (Locked Bitcoin BSV Base Layer + Rule-Drift Shield)
# ---------------------------------------------------------------------------
def render_locked_protocol(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    ct = 1.0 - smooth_seg(t, 0.0, 1.2)
    draw_atmosphere(ctx, gt, mood=1.0, cyan_tint=ct * 0.8)

    cx, cy = W / 2.0, 468.0
    a_in = seg(t, 0.15, 0.95)

    # Continuous high-throughput bedrock streams running seamlessly underneath the shield
    stream_y = 772.0
    for lane_i, dy in enumerate((-24, 0, 24)):
        ly = stream_y + dy
        draw_glow_edge(ctx, 110, ly, W - 110, ly, GREEN, 0.62 * a_in, gt, 40 + lane_i, pulse_count=7, speed=0.32 + lane_i * 0.06, lw=2.0, pulse_color=CYAN if lane_i == 1 else GREEN)
    draw_pill_badge(ctx, "UNBOUNDED ON-CHAIN THROUGHPUT · SUB-CENT FEES", W / 2.0, stream_y + 58, GREEN, seg(t, 0.9, 1.6), font_size=15.0)

    # Outer immutable emerald perimeter shield ring
    shield_r = 204.0
    sg = cairo.RadialGradient(cx, cy, 40, cx, cy, shield_r * 1.65)
    sg.add_color_stop_rgba(0.0, GREEN[0], GREEN[1], GREEN[2], 0.30 * a_in)
    sg.add_color_stop_rgba(0.6, GREEN[0], GREEN[1], GREEN[2], 0.08 * a_in)
    sg.add_color_stop_rgba(1.0, GREEN[0], GREEN[1], GREEN[2], 0.0)
    ctx.set_source(sg)
    ctx.new_path(); ctx.arc(cx, cy, shield_r * 1.65, 0, 2 * math.pi); ctx.fill()

    # Deflecting red "rule change" attacks bouncing harmlessly off the locked shield!
    attacks = [
        (-0.82 * math.pi, 1.8, "DEV FORK"),
        (-0.18 * math.pi, 4.4, "RULE CHANGE"),
        ( 0.86 * math.pi, 7.0, "FEE CAP"),
    ]
    shield_flash = 0.0
    for ang, at0, albl in attacks:
        dt = t - at0
        if 0.0 <= dt <= 2.4:
            if dt < 0.85:
                # Incoming red pulse toward shield
                u = ease_in_out_cubic(dt / 0.85)
                dist = lerp(490.0, shield_r + 8.0, u)
                px = cx + math.cos(ang) * dist
                py = cy + math.sin(ang) * dist
                ctx.new_path(); ctx.arc(px, py, 14, 0, 2 * math.pi)
                ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.36); ctx.fill()
                ctx.new_path(); ctx.arc(px, py, 6.5, 0, 2 * math.pi)
                ctx.set_source_rgba(1.0, 0.88, 0.88, 0.95); ctx.fill()
                draw_pill_badge(ctx, albl, px, py - 28, RED, clamp(dt / 0.25), font_size=13.5)
            else:
                # Impact flash & clean deflection ring
                dd = (dt - 0.85) / 1.55
                shield_flash = max(shield_flash, math.exp(-((dt - 0.85) / 0.28) ** 2))
                ix = cx + math.cos(ang) * shield_r
                iy = cy + math.sin(ang) * shield_r
                rr = 14.0 + ease_out_cubic(dd) * 76.0
                ctx.new_path(); ctx.arc(ix, iy, rr, 0, 2 * math.pi)
                ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.72 * (1.0 - dd))
                ctx.set_line_width(2.6); ctx.stroke()
                draw_pill_badge(ctx, "REJECTED · LOCKED", ix + math.cos(ang) * 145, iy + math.sin(ang) * 76, GREEN, clamp(1.0 - dd * 1.1), font_size=13.5)

    # Perimeter shield circle
    ctx.new_path(); ctx.arc(cx, cy, shield_r, 0, 2 * math.pi)
    ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], (0.34 + 0.50 * shield_flash) * a_in)
    ctx.set_line_width(2.4 + 2.2 * shield_flash); ctx.stroke()

    # Central Stone-Locked Hexagonal BSV Monolith
    hex_r = 128.0
    ctx.save()
    ctx.translate(cx, cy)
    for k in range(6):
        ang = k * math.pi / 3.0 - math.pi / 2.0
        vx, vy = math.cos(ang) * hex_r, math.sin(ang) * hex_r
        if k == 0:
            ctx.move_to(vx, vy)
        else:
            ctx.line_to(vx, vy)
    ctx.close_path()
    ctx.set_source_rgba(0.032, 0.072, 0.058, 0.97 * a_in)
    ctx.fill_preserve()
    ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], (0.94 + 0.06 * shield_flash) * a_in)
    ctx.set_line_width(3.6 + 1.6 * shield_flash)
    ctx.stroke()
    ctx.restore()

    # Crisp lock glyph + BSV SET IN STONE text inside hexagon
    draw_node_icon(ctx, "lock", cx, cy - 42, 46.0, GREEN, a_in)
    draw_text(ctx, "BITCOIN BSV", cx, cy + 4, size=24, color=with_alpha(WHITE, a_in), bold=True, mono=True, align="center", letter_spacing=2)
    draw_text(ctx, "SET IN STONE", cx, cy + 38, size=15.5, color=with_alpha(GREEN, a_in), bold=True, mono=True, align="center", letter_spacing=3)

    # 3 Clean Architectural Pillar Cards flanking the locked core
    pillars = [
        (295.0, 468.0, "LOCKED RULES",      "No committee override",     "lock",   GREEN, 1.0),
        (960.0, 132.0, "PREDICTABLE BASE",  "Same spec in 10 years",     "shield", CYAN,  2.1),
        (1625.0, 468.0, "COMMERCIAL SCALE", "Sub-cent · unbounded tx/s", "globe",  GREEN, 3.2),
    ]
    for px, py, ptitle, psub, picon, pcol, pt0 in pillars:
        pa = seg(t, pt0, pt0 + 0.70)
        if pa <= 0.02:
            continue
        cw, ch = 326.0, 126.0
        # Connector beam to central shield
        ang = math.atan2(py - cy, px - cx)
        ex0, ey0 = cx + math.cos(ang) * shield_r, cy + math.sin(ang) * shield_r
        ex1 = px - (cw / 2.0 if px > cx else (-cw / 2.0 if px < cx else 0))
        ey1 = py + (ch / 2.0 if py < cy else 0)
        draw_glow_edge(ctx, ex0, ey0, ex1, ey1, pcol, 0.72 * pa, gt, int(pt0 * 10), pulse_count=2, speed=0.26, lw=2.0)

        fill_rounded(ctx, px - cw / 2.0, py - ch / 2.0, cw, ch, 20, (0.036, 0.062, 0.056, 0.94 * pa))
        stroke_rounded(ctx, px - cw / 2.0, py - ch / 2.0, cw, ch, 20, with_alpha(pcol, 0.65 * pa), 1.8)
        draw_node_icon(ctx, picon, px - cw / 2.0 + 44, py, 36.0, pcol, pa)
        draw_text(ctx, ptitle, px - cw / 2.0 + 82, py - 27, size=18.5, color=with_alpha(WHITE, pa), bold=True, mono=True)
        draw_text(ctx, psub, px - cw / 2.0 + 82, py + 4, size=16.0, color=with_alpha(MUTED, 0.95 * pa))


# ---------------------------------------------------------------------------
# Beat 4: Walled Silos vs. Open Rails (Cinematic Split Wipe)
# ---------------------------------------------------------------------------
def render_fragmented_vs_open(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=0.72)
    a_in = seg(t, 0.12, 0.75)

    # Divider smoothly sweeps left so calm open emerald rails overtake fragmented silos
    wipe = smooth_seg(t, 2.8, dur - 1.2)
    div_x = lerp(940.0, 620.0, wipe)

    # ---- LEFT SIDE: Fragmented, Gatekept Silos (clipped to x < div_x) ----
    ctx.save()
    ctx.rectangle(0, 0, div_x, H)
    ctx.clip()

    # Crimson tint overlay on left
    lg = cairo.LinearGradient(0, 0, div_x, 0)
    lg.add_color_stop_rgba(0.0, 0.14, 0.025, 0.03, 0.58 * a_in)
    lg.add_color_stop_rgba(1.0, 0.06, 0.015, 0.02, 0.35 * a_in)
    ctx.set_source(lg)
    ctx.rectangle(0, 0, div_x, H)
    ctx.fill()

    draw_text(ctx, "FRAGMENTED ECOSYSTEMS", 110, 118, size=22, color=with_alpha(RED, 0.95 * a_in), bold=True, mono=True, letter_spacing=2)

    silos = [
        (240, 315, "Chain A",   "Hard Fork",  "fork",   RED),
        (540, 265, "L2 Rollup", "Sequencer",  "shield", AMBER),
        (330, 560, "Bridge",    "Custodial",  "swap",   RED),
        (665, 515, "Dev DAO",   "Gatekeeper", "lock",   AMBER),
        (210, 745, "App Silo",  "Re-platform","code",   RED),
        (555, 735, "Token Gate","Rule Vote",  "nodes",  AMBER),
    ]
    silo_edges = [(0, 1), (0, 2), (1, 3), (2, 3), (2, 4), (3, 5)]
    for idx, (i0, i1) in enumerate(silo_edges):
        x0, y0 = silos[i0][0], silos[i0][1]
        x1, y1 = silos[i1][0], silos[i1][1]
        draw_glow_edge(ctx, x0, y0, x1, y1, RED if idx % 2 == 0 else AMBER, 0.65 * a_in, gt, idx, pulse_count=1, speed=0.10, lw=2.0, dashed=True)
    for i, (sx, sy, title, role, icon, col) in enumerate(silos):
        jx = math.sin(t * 9.0 + i * 1.7) * 2.5
        jy = math.cos(t * 7.5 + i * 2.1) * 2.0
        draw_peer_node(ctx, sx + jx, sy + jy, 32.0, title, role, icon, col, alpha=a_in)
    draw_pill_badge(ctx, "BRIDGE RISK", 420, 418, RED, a_in, font_size=13.5)
    draw_pill_badge(ctx, "RULE DRIFT", 390, 668, AMBER, a_in, font_size=13.5)
    ctx.restore()

    # ---- RIGHT SIDE: Calm Unified Stable Rails (clipped to x > div_x) ----
    ctx.save()
    ctx.rectangle(div_x, 0, W - div_x, H)
    ctx.clip()

    rg = cairo.LinearGradient(div_x, 0, W, 0)
    rg.add_color_stop_rgba(0.0, 0.015, 0.085, 0.060, 0.30 * a_in)
    rg.add_color_stop_rgba(1.0, 0.020, 0.145, 0.095, 0.55 * a_in)
    ctx.set_source(rg)
    ctx.rectangle(div_x, 0, W - div_x, H)
    ctx.fill()

    draw_text(ctx, "STABLE OPEN INFRASTRUCTURE", div_x + 64, 118, size=22, color=with_alpha(GREEN, 0.98 * a_in), bold=True, mono=True, letter_spacing=2)

    # Continuous calm horizontal bedrock rail along bottom-right
    rail_y = 758.0
    fill_rounded(ctx, div_x + 56, rail_y - 44, W - div_x - 130, 88, 16, (0.030, 0.075, 0.062, 0.94 * a_in))
    stroke_rounded(ctx, div_x + 56, rail_y - 44, W - div_x - 130, 88, 16, with_alpha(GREEN, 0.85 * a_in), 2.2)
    draw_text(ctx, "LOCKED BITCOIN BSV BASE LAYER", (div_x + 56 + W - 74) / 2.0, rail_y - 28, size=17.5, color=with_alpha(WHITE, a_in), bold=True, mono=True, align="center", letter_spacing=2)
    draw_glow_edge(ctx, div_x + 86, rail_y + 18, W - 104, rail_y + 18, GREEN, 0.78 * a_in, gt, 99, pulse_count=6, speed=0.28, lw=2.2, pulse_color=CYAN)

    # Calm open commercial nodes smoothly anchored to the bedrock rail
    open_nodes = [
        (880,  300, "Commerce",  "Direct Pay",  "cart",    GREEN),
        (1170, 245, "Games",     "Live Loot",   "studio",  CYAN),
        (1465, 280, "Markets",   "Open Trade",  "swap",    PURPLE),
        (1735, 330, "Enterprise","Global Rail", "shield",  AMBER),
        (1025, 505, "Wallets",   "Self-Custody","lock",    GREEN),
        (1345, 495, "Creators",  "Instant Pay", "wave",    CYAN),
        (1635, 525, "Micro-APIs","Sub-Cent",    "code",    GREEN),
    ]
    open_edges = [(0, 1), (1, 2), (2, 3), (0, 4), (1, 4), (1, 5), (2, 5), (2, 6), (3, 6), (4, 5), (5, 6)]
    for idx, (i0, i1) in enumerate(open_edges):
        x0, y0 = open_nodes[i0][0], open_nodes[i0][1]
        x1, y1 = open_nodes[i1][0], open_nodes[i1][1]
        draw_glow_edge(ctx, x0, y0, x1, y1, GREEN, 0.78 * a_in, gt, 50 + idx, pulse_count=2, speed=0.24, lw=2.0)
    # Anchor vertical stems from below bottom-row labels to stable bedrock rail
    for idx in (4, 5, 6):
        nx, ny = open_nodes[idx][0], open_nodes[idx][1]
        draw_glow_edge(ctx, nx, ny + 92, nx, rail_y - 44, GREEN, 0.85 * a_in, gt, 70 + idx, pulse_count=2, speed=0.30, lw=2.2)
    for nx, ny, title, role, icon, col in open_nodes:
        draw_peer_node(ctx, nx, ny, 34.0, title, role, icon, col, alpha=a_in, glow_boost=0.25)
    ctx.restore()

    # Luminous vertical divider beam
    dg = cairo.LinearGradient(div_x - 28, 0, div_x + 28, 0)
    dg.add_color_stop_rgba(0.0, GREEN[0], GREEN[1], GREEN[2], 0.0)
    dg.add_color_stop_rgba(0.5, GREEN[0], GREEN[1], GREEN[2], 0.35 * a_in)
    dg.add_color_stop_rgba(1.0, GREEN[0], GREEN[1], GREEN[2], 0.0)
    ctx.set_source(dg)
    ctx.rectangle(div_x - 28, 90, 56, H - 230)
    ctx.fill()
    ctx.new_path(); ctx.move_to(div_x, 90); ctx.line_to(div_x, H - 140)
    ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.92 * a_in); ctx.set_line_width(2.4); ctx.stroke()


# ---------------------------------------------------------------------------
# Beat 5: Built on HandCash (Floating Ecosystem Card + Living Open Mesh)
# ---------------------------------------------------------------------------
def render_handcash_builders(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=1.0)

    pan = smooth_seg(t, 0.0, 1.0)
    cam_x = lerp(-210.0, -335.0, pan)
    zoom = lerp(0.86, 0.78, pan)

    launch_times = [1.0, 2.4, 3.8, 5.2]
    launch_targets = ["studio", "commerce", "media", "payroll"]
    launch_badges = ["Instant Pay ✓", "0 Gatekeepers ✓", "Direct Assets ✓", "Stable Rules ✓"]
    launch_cols = [GREEN, CYAN, AMBER, PURPLE]

    hl: dict[str, tuple[float, str, tuple]] = {}
    for mt0, tid, btxt, col in zip(launch_times, launch_targets, launch_badges, launch_cols):
        arr = seg(t, mt0 + 0.85, mt0 + 1.35)
        if arr > 0.1:
            hl[tid] = (0.65 * arr, btxt, col)

    screen_pos = draw_world_mesh(
        ctx, gt, cam_x=cam_x, cam_y=0.0, zoom=zoom,
        edge_alpha=0.82, node_alpha=1.0, highlight_nodes=hl
    )

    # Floating dark-glass HandCash Open Ecosystem Card on left
    c_in = ease_out_cubic(lin_seg(t, 0.15, 0.90))
    cx = lerp(-480.0, 72.0, c_in)
    cy, cw, ch = 148.0, 518.0, 720.0
    if c_in > 0.02:
        fill_rounded(ctx, cx - 10, cy - 10, cw + 20, ch + 20, 34, (0.0, 0.0, 0.0, 0.45 * c_in))
        fill_rounded(ctx, cx, cy, cw, ch, 26, (0.040, 0.062, 0.056, 0.96 * c_in))
        stroke_rounded(ctx, cx, cy, cw, ch, 26, with_alpha(GREEN, 0.50 * c_in), 2.0)

        mark = load_png(BRAND_MARK_GREEN, key_black_alpha=True)
        ctx.save()
        ctx.translate(cx + 34, cy + 36)
        ctx.scale(42.0 / mark.get_width(), 42.0 / mark.get_height())
        ctx.set_source_surface(mark, 0, 0)
        ctx.paint_with_alpha(c_in)
        ctx.restore()

        draw_text(ctx, "HandCash Apps", cx + 90, cy + 30, size=27, color=with_alpha(WHITE, c_in), bold=True)
        draw_text(ctx, "permissionless BSV rails", cx + 90, cy + 66, size=15.5, color=with_alpha(MUTED, c_in), mono=True)
        fill_rounded(ctx, cx + cw - 118, cy + 36, 86, 36, 18, with_alpha(GREEN, 0.14 * c_in))
        stroke_rounded(ctx, cx + cw - 118, cy + 36, 86, 36, 18, with_alpha(GREEN, 0.88 * c_in), 1.6)
        draw_text(ctx, "Open", cx + cw - 75, cy + 44, size=16.5, color=with_alpha(GREEN, c_in), bold=True, align="center")

        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.09 * c_in)
        ctx.rectangle(cx + 30, cy + 106, cw - 60, 1.2)
        ctx.fill()
        draw_text(ctx, "Ship without asking permission", cx + 34, cy + 124, size=16.5, color=with_alpha(MUTED, c_in))

        tiles = [
            ("Games",      "studio", GREEN,  launch_times[0]),
            ("Commerce",   "cart",   CYAN,   launch_times[1]),
            ("Media",      "wave",   AMBER,  launch_times[2]),
            ("Global Pay", "globe",  PURPLE, launch_times[3]),
        ]
        for i, (tlbl, ikind, tcol, mt0) in enumerate(tiles):
            ta = seg(t, mt0 - 0.35, mt0 + 0.25) * c_in
            if ta <= 0.02:
                continue
            col_i, row_i = i % 2, i // 2
            tx = cx + 34 + col_i * 234
            ty = cy + 168 + row_i * 232
            tw, th = 220, 212
            live = seg(t, mt0, mt0 + 0.4)
            fill_rounded(ctx, tx, ty, tw, th, 18, (0.062, 0.095, 0.086, 0.92 * ta))
            stroke_rounded(ctx, tx, ty, tw, th, 18, with_alpha(tcol if live > 0.5 else MUTED, (0.60 if live > 0.5 else 0.25) * ta), 1.6)
            draw_node_icon(ctx, ikind, tx + tw / 2.0, ty + 68, 52.0, tcol, ta)
            draw_text(ctx, tlbl, tx + tw / 2.0, ty + 114, size=19, color=with_alpha(WHITE, ta), bold=True, align="center")
            if live > 0.05:
                fill_rounded(ctx, tx + 34, ty + 152, tw - 68, 38, 19, with_alpha(GREEN, 0.96 * live * ta))
                draw_text(ctx, "Live ✓", tx + tw / 2.0, ty + 161, size=16, color=(0.02, 0.06, 0.04, live * ta), bold=True, align="center")

        draw_text(ctx, "Locked base protocol · Direct ownership", cx + cw / 2.0, cy + ch - 46, size=16.5, color=with_alpha(GREEN, 0.94 * c_in), bold=True, align="center")

    # Luminous deployment orbs arcing from HandCash card into live mesh nodes
    for mt0, tid, col in zip(launch_times, launch_targets, launch_cols):
        u = lin_seg(t, mt0 + 0.12, mt0 + 1.05)
        if 0.0 < u < 1.0:
            eu = ease_out_cubic(u)
            sx, sy = cx + cw, cy + ch * 0.48
            ex, ey = screen_pos[tid]
            ox = lerp(sx, ex, eu)
            oy = lerp(sy, ey, eu) - math.sin(u * math.pi) * 82.0
            ctx.new_path(); ctx.arc(ox, oy, 16, 0, 2 * math.pi)
            ctx.set_source_rgba(col[0], col[1], col[2], 0.36); ctx.fill()
            ctx.new_path(); ctx.arc(ox, oy, 7, 0, 2 * math.pi)
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.98); ctx.fill()


# ---------------------------------------------------------------------------
# Beat 6: Pullback Lockup (HandCash · Built on Bitcoin BSV)
# ---------------------------------------------------------------------------
def render_lockup(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=1.0)

    pull = smooth_seg(t, 0.0, 2.2)
    cam_x = lerp(-335.0, 0.0, pull)
    zoom = lerp(0.78, 0.86, pull)
    hero_a = smooth_seg(t, 1.2, 2.5)
    mesh_dim = lerp(0.88, 0.22, hero_a)

    draw_world_mesh(ctx, gt, cam_x=cam_x, cam_y=0.0, zoom=zoom, edge_alpha=0.85, node_alpha=0.92, dim=mesh_dim)

    if hero_a > 0.02:
        cx, cy = W / 2.0, H * 0.45
        r_glow = 370 + 26 * pulse(t, 0.55)
        rad = cairo.RadialGradient(cx, cy - 20, 16, cx, cy - 20, r_glow)
        rad.add_color_stop_rgba(0.0, GREEN[0], GREEN[1], GREEN[2], 0.34 * hero_a)
        rad.add_color_stop_rgba(0.55, GREEN[0], GREEN[1], GREEN[2], 0.10 * hero_a)
        rad.add_color_stop_rgba(1.0, GREEN[0], GREEN[1], GREEN[2], 0.0)
        ctx.set_source(rad)
        ctx.new_path(); ctx.arc(cx, cy - 20, r_glow, 0, 2 * math.pi); ctx.fill()

        mark = load_png(BRAND_MARK_GREEN, key_black_alpha=True)
        msize = 176.0 * (0.90 + 0.10 * ease_out_cubic(lin_seg(t, 1.2, 2.4)))
        ctx.save()
        ctx.translate(cx - msize / 2.0, cy - 182.0)
        ctx.scale(msize / mark.get_width(), msize / mark.get_height())
        pat = cairo.SurfacePattern(mark)
        pat.set_filter(cairo.FILTER_BEST)
        ctx.set_source(pat)
        ctx.paint_with_alpha(hero_a)
        ctx.restore()

        draw_text(
            ctx, "HANDCASH", cx, cy + 28, size=76, color=with_alpha(WHITE, hero_a),
            bold=True, align="center", letter_spacing=18
        )
        sub_a = seg(t, 2.0, 2.9)
        if sub_a > 0.02:
            draw_text(
                ctx, "Stable protocol. Permissionless innovation.",
                cx, cy + 136, size=30, color=with_alpha(WHITE, 0.90 * sub_a), align="center"
            )
        foot_a = seg(t, 2.6, 3.5)
        if foot_a > 0.02:
            draw_pill_badge(ctx, "BITCOIN BSV  ·  SET IN STONE", cx, cy + 206, GREEN, foot_a, font_size=15.5)


SCENE_RENDERERS = {
    "shifting-rules": render_shifting_rules,
    "tcpip-blueprint": render_tcpip_blueprint,
    "locked-protocol": render_locked_protocol,
    "fragmented-vs-open": render_fragmented_vs_open,
    "handcash-builders": render_handcash_builders,
    "lockup": render_lockup,
}


# ---------------------------------------------------------------------------
# Original 48 kHz Stereo Procedural Dark-Emerald Electronic Underscore
# ---------------------------------------------------------------------------
def synthesize_soundtrack(out_wav: Path, total_sec: float, scenes: list[dict]) -> None:
    """Synthesize a clean A-minor -> A-major9 electronic underscore (48 kHz stereo)."""
    sr = 48000
    n_samples = int(math.ceil(total_sec * sr))
    t_open = scenes[1]["start"] if len(scenes) > 1 else 10.0
    t_lockup = scenes[-1]["start"] if scenes else total_sec - 8.0

    arp_minor = [220.0, 261.63, 329.63, 392.00, 440.00, 329.63, 261.63, 329.63]
    arp_major = [220.0, 277.18, 329.63, 415.30, 493.88, 659.25, 493.88, 329.63]
    bpm = 100.0
    step_dur = 60.0 / bpm / 2.0

    buf = array.array("h", [0] * (n_samples * 2))
    twopi = 2.0 * math.pi
    dlen = int(sr * 0.225)
    dl = [0.0] * dlen
    dr = [0.0] * dlen
    di = 0

    for i in range(n_samples):
        t = i / sr
        env_master = clamp(t / 1.2) * clamp((total_sec - t) / 2.2)
        is_open = clamp((t - t_open) / 1.4)
        is_lock = clamp((t - t_lockup) / 1.8)

        bar = int(t / (step_dur * 8.0)) % 4
        if t < t_open:
            root = 55.0
        elif t >= t_lockup:
            root = 55.0
        else:
            root = (55.0, 43.65, 65.41, 49.00)[bar]

        bass = (
            0.22 * math.sin(twopi * root * t)
            + 0.08 * math.sin(twopi * root * 2.0 * t)
            + 0.03 * math.sin(twopi * root * 3.0 * t)
        ) * (0.65 + 0.35 * math.sin(twopi * 0.25 * t))

        pad_l = (
            0.09 * math.sin(twopi * 110.0 * t)
            + 0.07 * math.sin(twopi * 164.81 * t + 0.4)
            + 0.06 * math.sin(twopi * (lerp(130.81, 138.59, is_lock)) * t + 1.1)
            + 0.05 * is_lock * math.sin(twopi * 246.94 * t)
        )
        pad_r = (
            0.09 * math.sin(twopi * 110.3 * t + 0.7)
            + 0.07 * math.sin(twopi * 164.55 * t + 1.3)
            + 0.06 * math.sin(twopi * (lerp(130.81, 138.59, is_lock)) * t + 0.2)
            + 0.05 * is_lock * math.sin(twopi * 247.25 * t + 0.9)
        )

        arp_s = 0.0
        if is_open > 0.01:
            step_idx = int(t / step_dur)
            local_s = t - step_idx * step_dur
            pl = math.exp(-local_s * 11.5) * clamp(local_s / 0.008)
            notes = arp_major if is_lock > 0.5 else arp_minor
            freq = notes[step_idx % len(notes)]
            arp_s = is_open * pl * (
                0.13 * math.sin(twopi * freq * t)
                + 0.045 * math.sin(twopi * freq * 2.0 * t)
            )

        impact = 0.0
        dt_s = t - t_open
        if 0.0 <= dt_s < 1.8:
            f_drop = 120.0 * math.exp(-dt_s * 3.8) + 42.0
            impact = 0.28 * math.exp(-dt_s * 2.2) * math.sin(twopi * f_drop * dt_s)

        wet_l = dl[di]
        wet_r = dr[di]
        dl[di] = arp_s * 0.65 + wet_r * 0.36
        dr[di] = arp_s * 0.35 + wet_l * 0.36
        di = (di + 1) % dlen

        out_l = (bass + pad_l + arp_s * 0.8 + wet_l * 0.45 + impact) * env_master * 0.62
        out_r = (bass + pad_r + arp_s * 0.7 + wet_r * 0.45 + impact) * env_master * 0.62
        buf[i * 2] = max(-32767, min(32767, int(out_l * 32767)))
        buf[i * 2 + 1] = max(-32767, min(32767, int(out_r * 32767)))

    with wave.open(str(out_wav), "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(buf.tobytes())


def render_scene_segment(args: tuple[dict, float]) -> tuple[int, str, str]:
    scene, _ = args
    sid = scene["id"]
    idx = int(scene["index"])
    n_frames = int(scene["frames"])
    start_sec = float(scene.get("start", 0.0))
    dur = float(scene["duration"])

    still_fracs = {
        "shifting-rules": 0.66,
        "tcpip-blueprint": 0.64,
        "locked-protocol": 0.56,
        "fragmented-vs-open": 0.60,
        "handcash-builders": 0.78,
        "lockup": 0.78,
    }
    still_frame = min(n_frames - 1, int(n_frames * still_fracs.get(sid, 0.60)))

    seg_path = TMP_DIR / f"seg-{idx:02d}-{sid}.mp4"
    still_path = STILLS_DIR / f"scene-{idx:02d}-{sid}.png"

    render_fn = SCENE_RENDERERS[sid]
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, W, H)
    ctx = cairo.Context(surface)

    cmd = [
        "ffmpeg", "-y", "-loglevel", "error",
        "-f", "rawvideo", "-pix_fmt", "bgra", "-s", f"{W}x{H}", "-r", str(FPS), "-i", "-",
        "-c:v", "libx264", "-preset", "medium", "-crf", "18", "-pix_fmt", "yuv420p",
        "-movflags", "+faststart",
        str(seg_path),
    ]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE)
    assert proc.stdin is not None
    try:
        for f in range(n_frames):
            local_t = f / FPS
            global_t = start_sec + local_t
            render_fn(ctx, scene, local_t, dur, global_t)
            if sid != "lockup":
                draw_cinema_subtitle(ctx, scene, local_t, dur)
            surface.flush()
            if f == still_frame:
                surface.write_to_png(str(still_path))
            proc.stdin.write(surface.get_data())
    finally:
        proc.stdin.close()
        rc = proc.wait()
        if rc != 0:
            raise RuntimeError(f"FFmpeg failed on scene {sid} (exit {rc})")
    return idx, str(seg_path), str(still_path)


def main() -> None:
    manifest_path = KOKORO_DIR / "narration.json"
    vo_wav = KOKORO_DIR / "voiceover.wav"
    if not manifest_path.exists() or not vo_wav.exists():
        sys.exit("Missing narration artifacts. Run: node scripts/narrate_bsv_stability_promo.mjs")

    manifest = json.loads(manifest_path.read_text())
    scenes = manifest["scenes"]
    total_dur = float(manifest.get("totalDuration", 60.0))

    if STILLS_DIR.exists():
        shutil.rmtree(STILLS_DIR)
    STILLS_DIR.mkdir(parents=True, exist_ok=True)
    if TMP_DIR.exists():
        shutil.rmtree(TMP_DIR)
    TMP_DIR.mkdir(parents=True, exist_ok=True)

    music_wav = KOKORO_DIR / "music.wav"
    print(f"Synthesizing 48 kHz stereo dark-emerald underscore ({total_dur:.2f}s)...")
    synthesize_soundtrack(music_wav, total_dur, scenes)

    workers = min(len(scenes), max(1, (os.cpu_count() or 4) // 2))
    print(f"Rendering {len(scenes)} beats at {W}x{H} @ {FPS}fps ({manifest['totalFrames']} frames) with {workers} workers...")

    results: list[tuple[int, str, str]] = []
    with ProcessPoolExecutor(max_workers=workers) as pool:
        futs = [pool.submit(render_scene_segment, (s, total_dur)) for s in scenes]
        for fut in as_completed(futs):
            idx, seg_p, still_p = fut.result()
            print(f"  finished beat {idx:02d} -> {Path(still_p).name}")
            results.append((idx, seg_p, still_p))

    results.sort(key=lambda r: r[0])
    concat_list = TMP_DIR / "concat.txt"
    concat_list.write_text("\n".join(f"file '{Path(seg_p).name}'" for _, seg_p, _ in results) + "\n")

    silent_mp4 = OUT_DIR / "bsv-stability-promo-silent.mp4"
    final_mp4 = OUT_DIR / "bsv-stability-promo.mp4"
    preview_png = OUT_DIR / "preview.png"

    subprocess.run([
        "ffmpeg", "-y", "-loglevel", "error",
        "-f", "concat", "-safe", "0", "-i", str(concat_list),
        "-c", "copy", "-movflags", "+faststart",
        str(silent_mp4),
    ], check=True)

    subprocess.run([
        "ffmpeg", "-y", "-loglevel", "error",
        "-i", str(silent_mp4),
        "-i", str(vo_wav),
        "-i", str(music_wav),
        "-filter_complex",
        "[1:a]aresample=48000,pan=stereo|c0=c0|c1=c0,asplit=2[vo][vo_sc];"
        "[2:a]volume=0.34[mus];"
        "[mus][vo_sc]sidechaincompress=threshold=0.03:ratio=5:attack=15:release=280[mus_duck];"
        "[vo][mus_duck]amix=inputs=2:duration=longest:dropout_transition=0:normalize=0,alimiter=limit=0.95[aout]",
        "-map", "0:v:0", "-map", "[aout]",
        "-c:v", "copy", "-c:a", "aac", "-b:a", "192k", "-ar", "48000", "-ac", "2",
        "-shortest", "-movflags", "+faststart",
        str(final_mp4),
    ], check=True)

    # Use Beat 3 (Set in Stone BSV locked shield) as preview thumbnail
    shutil.copy2(results[2][2], preview_png)
    shutil.rmtree(TMP_DIR, ignore_errors=True)

    print(f"Done -> {final_mp4} ({final_mp4.stat().st_size / 1e6:.2f} MB) and {len(scenes)} stills in {STILLS_DIR}")


if __name__ == "__main__":
    main()
