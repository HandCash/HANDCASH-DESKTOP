#!/usr/bin/env python3
"""Render the HandCash Open Gaming Monetization Mesh Trailer (1920x1080 @ 30fps).

Abstract cinematic peer-to-peer mesh aesthetic modeled on handcash-mesh-30s-v15:
  - Zero UI chrome, zero top bars, zero callout highlight boxes
  - Continuous glowing OLED-obsidian-to-emerald living network mesh
  - Clean floating real HandCash Mobile wallet in Beat 3 (no highlights)
  - Atomic Prism 3-way split (70% Studio / 25% Modder / 5% Streamer) in Beat 4
  - Floating dark-glass Starforge Studio mint card + automatic royalty arc in Beat 5
  - Pure neon-green HandCash mark + wide wordmark pullback lockup in Beat 6
  - Original 48 kHz stereo procedural electronic underscore ducked under Kokoro voiceover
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
OUT_DIR = ROOT / "docs" / "video" / "game-monetization-promo"
KOKORO_DIR = OUT_DIR / "kokoro"
STILLS_DIR = OUT_DIR / "stills"
TMP_DIR = OUT_DIR / ".tmp-segments"
BRAND_MARK_GREEN = ROOT / "public" / "brand" / "handcash-mark-green.png"
STORE_MOB_WALLET = ROOT / "docs" / "store-screenshots" / "android" / "01-wallet.png"
MOB_CROP = (236, 661, 608, 1190)

W, H = 1920, 1080
FPS = 30

# Color palette (exact HandCash neon emerald & OLED dark-cinema tones)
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
            # Find peak channel so anti-aliased green-on-black becomes exact premultiplied alpha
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


def load_cropped(path: Path, crop: tuple[int, int, int, int]) -> cairo.ImageSurface:
    cx, cy, cw, ch = crop
    key = f"{path}#crop:{cx},{cy},{cw},{ch}"
    surf = _IMG_CACHE.get(key)
    if surf is None:
        src = load_png(path)
        surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, cw, ch)
        c = cairo.Context(surf)
        c.set_source_surface(src, -cx, -cy)
        c.paint()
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


def ease_out_back(t: float) -> float:
    t = clamp(t)
    c1 = 1.35
    c3 = c1 + 1.0
    return 1.0 + c3 * ((t - 1.0) ** 3) + c1 * ((t - 1.0) ** 2)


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
# Gaming Ecosystem Mesh Topology (12 distinct nodes + organic mesh edges)
# ---------------------------------------------------------------------------
# Each node: (id, handle, role, icon_kind, hub_angle_deg, hub_r, mesh_x, mesh_y, tint)
# Coordinates are in centered 1920x1080 world space (origin = 960, 520)
NODES = [
    ("studio",   "$studio",   "Game Studio", "studio",    240, 390, -140,  215, GREEN),
    ("modder",   "$modder",   "3D Artist",   "prism",     195, 440, -100,  -35, CYAN),
    ("streamer", "$streamer", "Streamer",    "wave",      305, 430,  255,  220, AMBER),
    ("market",   "$market",   "Open Market", "swap",       60, 405,  175,  -75, PURPLE),
    ("esports",  "$arena",    "Tournament",  "trophy",    115, 400,  -15, -260, AMBER),
    ("guild",    "$guild",    "Guild",       "shield",    155, 480, -455, -205, CYAN),
    ("kai",      "$kai",      "Player",      "player",     20, 490,  475, -215, GREEN),
    ("maya",     "$maya",     "Player",      "player",    345, 515,  550,   90, GREEN),
    ("soren",    "$soren",    "Player",      "player",    272, 390,  690, -110, GREEN),
    ("zoe",      "$zoe",      "Designer",    "diamond",   328, 560,  715,  245, CYAN),
    ("leo",      "$leo",      "Player",      "player",    215, 525, -695,  245, GREEN),
    ("nina",     "$nina",     "Collector",   "gem",       172, 545, -715, -135, PURPLE),
]
NODE_IDX = {n[0]: i for i, n in enumerate(NODES)}

MESH_EDGES = [
    ("nina", "guild"), ("nina", "leo"), ("nina", "modder"),
    ("guild", "esports"), ("guild", "modder"), ("guild", "studio"),
    ("leo", "studio"), ("leo", "modder"),
    ("modder", "esports"), ("modder", "studio"), ("modder", "market"),
    ("studio", "streamer"), ("studio", "market"),
    ("esports", "market"), ("esports", "kai"),
    ("market", "kai"), ("market", "maya"), ("market", "streamer"),
    ("kai", "soren"), ("kai", "maya"),
    ("soren", "maya"), ("soren", "zoe"),
    ("maya", "zoe"), ("maya", "streamer"), ("streamer", "zoe"),
]

# Deterministic bokeh depth particles (x0, y0, r, vx, vy, phase, depth)
BOKEH = [
    ((i * 397) % W, (i * 251) % H, 18 + (i * 19) % 58, 4.0 + (i % 5) * 2.5, -2.5 - (i % 4) * 1.4, i * 0.71, 0.35 + (i % 4) * 0.2)
    for i in range(28)
]

# Deterministic shatter shards for Beat 2 hub explosion
SHARDS = [
    (i * (2.0 * math.pi / 44.0) + (i % 3) * 0.08, 120.0 + (i * 53) % 420, 4.0 + (i % 5) * 2.2, (i % 7) * 0.04)
    for i in range(44)
]


def hub_pos(node: tuple) -> tuple[float, float]:
    ang = math.radians(node[4])
    r = node[5]
    # Slight elliptical spread matching 16:9 cinema aspect
    return math.cos(ang) * r * 1.32, math.sin(ang) * r * 0.86


def mesh_pos(node: tuple, gt: float, idx: int) -> tuple[float, float]:
    # Subtle organic breathing float in the open mesh
    dx = math.sin(gt * 0.55 + idx * 1.3) * 7.5
    dy = math.cos(gt * 0.48 + idx * 1.7) * 6.5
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
    """Clean centered cinema subtitle at bottom — exact handcash-mesh-30s-v15 look."""
    a_in = seg(local_t, 0.22, 0.60)
    a_out = 1.0 - lin_seg(local_t, dur - 0.55, dur - 0.12)
    a = clamp(min(a_in, a_out))
    if a <= 0.02:
        return
    # Subtle bottom gradient vignette so white subtitle pops cleanly over any mesh edge
    g = cairo.LinearGradient(0, H - 180, 0, H)
    g.add_color_stop_rgba(0.0, 0.01, 0.02, 0.02, 0.0)
    g.add_color_stop_rgba(1.0, 0.01, 0.02, 0.02, 0.80 * a)
    ctx.set_source(g)
    ctx.rectangle(0, H - 180, W, 180)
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
    # Soft text shadow
    draw_text(ctx, cap, W / 2.0, H - 86 + y_off + 2, size=40, color=(0.0, 0.0, 0.0, 0.65 * a), bold=True, align="center")
    draw_text(ctx, esc, W / 2.0, H - 86 + y_off, size=40, color=with_alpha(WHITE, a), bold=True, align="center", markup=True)


def draw_atmosphere(ctx: cairo.Context, gt: float, mood: float = 1.0) -> None:
    """OLED dark atmosphere: mood=0 crimson bottleneck, mood=1 deep HandCash emerald."""
    # Base obsidian
    r0 = lerp(0.032, 0.012, mood)
    g0 = lerp(0.012, 0.028, mood)
    b0 = lerp(0.014, 0.020, mood)
    ctx.set_source_rgba(r0, g0, b0, 1.0)
    ctx.paint()

    # Central radial aura
    cx, cy = W * 0.50, H * 0.48
    rad = cairo.RadialGradient(cx, cy, 40, cx, cy, 980)
    ar = lerp(0.28, 0.04, mood)
    ag = lerp(0.05, 0.22, mood)
    ab = lerp(0.04, 0.12, mood)
    rad.add_color_stop_rgba(0.0, ar, ag, ab, 0.48)
    rad.add_color_stop_rgba(0.55, ar * 0.45, ag * 0.45, ab * 0.45, 0.16)
    rad.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0)
    ctx.set_source(rad)
    ctx.paint()

    # Subtle bokeh depth orbs
    br = lerp(0.85, 0.34, mood)
    bg = lerp(0.24, 1.00, mood)
    bb = lerp(0.18, 0.59, mood)
    for bx0, by0, r, vx, vy, ph, depth in BOKEH:
        bx = (bx0 + gt * vx) % (W + 160) - 80
        by = (by0 + gt * vy) % (H + 160) - 80
        op = (0.024 + 0.020 * pulse(gt, 0.18, ph)) * depth
        pat = cairo.RadialGradient(bx, by, 1, bx, by, r)
        pat.add_color_stop_rgba(0.0, br, bg, bb, op)
        pat.add_color_stop_rgba(1.0, br, bg, bb, 0.0)
        ctx.set_source(pat)
        ctx.new_sub_path()
        ctx.arc(bx, by, r, 0, 2 * math.pi)
        ctx.fill()


def draw_node_icon(ctx: cairo.Context, kind: str, x: float, y: float, r: float, color: tuple, alpha: float) -> None:
    """Crisp abstract geometric glyph inside each ecosystem peer node."""
    a = clamp(alpha)
    ctx.save()
    ctx.translate(x, y)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.96 * a)
    ctx.set_line_width(max(1.8, r * 0.095))
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    s = r * 0.44
    if kind == "studio":
        # Clean stylized controller / diamond console glyph
        rounded_rect(ctx, -s * 1.15, -s * 0.62, s * 2.30, s * 1.24, s * 0.52)
        ctx.stroke()
        ctx.new_path()
        ctx.move_to(-s * 0.58, -s * 0.22); ctx.line_to(-s * 0.58, s * 0.22)
        ctx.move_to(-s * 0.80, 0); ctx.line_to(-s * 0.36, 0)
        ctx.stroke()
        for dx, dy in ((s * 0.46, -s * 0.14), (s * 0.72, s * 0.14)):
            ctx.new_path(); ctx.arc(dx, dy, s * 0.12, 0, 2 * math.pi); ctx.fill()
    elif kind == "prism":
        # Isometric 3D cube (Modder / 3D Artist)
        pts = [(0, -s * 1.05), (s * 0.92, -s * 0.52), (s * 0.92, s * 0.52), (0, s * 1.05), (-s * 0.92, s * 0.52), (-s * 0.92, -s * 0.52)]
        ctx.move_to(*pts[0])
        for px, py in pts[1:]: ctx.line_to(px, py)
        ctx.close_path(); ctx.stroke()
        ctx.move_to(0, 0); ctx.line_to(0, s * 1.05)
        ctx.move_to(0, 0); ctx.line_to(s * 0.92, -s * 0.52)
        ctx.move_to(0, 0); ctx.line_to(-s * 0.92, -s * 0.52)
        ctx.stroke()
    elif kind == "wave":
        # Broadcast / Streamer arcs
        ctx.new_path(); ctx.arc(0, s * 0.15, s * 0.22, 0, 2 * math.pi); ctx.fill()
        for rr in (s * 0.58, s * 0.98):
            ctx.new_path(); ctx.arc(0, s * 0.15, rr, -math.pi * 0.78, -math.pi * 0.22); ctx.stroke()
    elif kind == "swap":
        # Bidirectional open market arrows
        ctx.move_to(-s * 0.85, -s * 0.32); ctx.line_to(s * 0.85, -s * 0.32)
        ctx.move_to(s * 0.45, -s * 0.68); ctx.line_to(s * 0.85, -s * 0.32); ctx.line_to(s * 0.45, s * 0.04)
        ctx.move_to(s * 0.85, s * 0.38); ctx.line_to(-s * 0.85, s * 0.38)
        ctx.move_to(-s * 0.45, s * 0.02); ctx.line_to(-s * 0.85, s * 0.38); ctx.line_to(-s * 0.45, s * 0.74)
        ctx.stroke()
    elif kind == "trophy":
        # Tournament / Arena cup
        ctx.move_to(-s * 0.65, -s * 0.75); ctx.line_to(s * 0.65, -s * 0.75)
        ctx.line_to(s * 0.42, s * 0.15); ctx.line_to(-s * 0.42, s * 0.15); ctx.close_path(); ctx.stroke()
        ctx.move_to(0, s * 0.15); ctx.line_to(0, s * 0.75)
        ctx.move_to(-s * 0.45, s * 0.75); ctx.line_to(s * 0.45, s * 0.75); ctx.stroke()
    elif kind == "shield":
        ctx.move_to(0, -s * 0.95); ctx.line_to(s * 0.82, -s * 0.55); ctx.line_to(s * 0.68, s * 0.35)
        ctx.line_to(0, s * 0.95); ctx.line_to(-s * 0.68, s * 0.35); ctx.line_to(-s * 0.82, -s * 0.55)
        ctx.close_path(); ctx.stroke()
    elif kind in ("diamond", "gem"):
        ctx.move_to(0, -s * 0.95); ctx.line_to(s * 0.82, 0); ctx.line_to(0, s * 0.95); ctx.line_to(-s * 0.82, 0)
        ctx.close_path(); ctx.stroke()
    else:
        # Crisp abstract player silhouette (head + shoulders arc)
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
    speed: float = 0.28,
    lw: float = 2.0,
    pulse_color: tuple | None = None,
) -> None:
    a = clamp(alpha)
    if a <= 0.015:
        return
    # Outer bloom pass
    ctx.save()
    ctx.new_path()
    ctx.set_source_rgba(color[0], color[1], color[2], 0.16 * a)
    ctx.set_line_width(lw * 3.8)
    ctx.move_to(x0, y0); ctx.line_to(x1, y1); ctx.stroke()
    # Crisp glowing core
    ctx.set_source_rgba(color[0], color[1], color[2], 0.72 * a)
    ctx.set_line_width(lw)
    ctx.move_to(x0, y0); ctx.line_to(x1, y1); ctx.stroke()
    ctx.restore()

    pcol = pulse_color if pulse_color is not None else color
    for k in range(pulse_count):
        u = (gt * speed + (seed * 0.173) + k / max(1, pulse_count)) % 1.0
        px = lerp(x0, x1, u)
        py = lerp(y0, y1, u)
        # Soft orb halo + bright core
        ctx.new_path()
        ctx.arc(px, py, 9.5, 0, 2 * math.pi)
        ctx.set_source_rgba(pcol[0], pcol[1], pcol[2], 0.26 * a)
        ctx.fill()
        ctx.new_path()
        ctx.arc(px, py, 4.2, 0, 2 * math.pi)
        ctx.set_source_rgba(pcol[0], pcol[1], pcol[2], 0.96 * a)
        ctx.fill()
        ctx.new_path()
        ctx.arc(px, py, 2.0, 0, 2 * math.pi)
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.92 * a)
        ctx.fill()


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
    # Outer emerald/tint halo
    hr = radius * (2.25 + 0.55 * glow_boost)
    pat = cairo.RadialGradient(x, y, radius * 0.45, x, y, hr)
    pat.add_color_stop_rgba(0.0, ring_color[0], ring_color[1], ring_color[2], (0.28 + 0.24 * glow_boost) * a)
    pat.add_color_stop_rgba(1.0, ring_color[0], ring_color[1], ring_color[2], 0.0)
    ctx.set_source(pat)
    ctx.new_path()
    ctx.arc(x, y, hr, 0, 2 * math.pi)
    ctx.fill()

    # Dark glass disc
    ctx.new_path()
    ctx.arc(x, y, radius, 0, 2 * math.pi)
    ctx.set_source_rgba(0.045, 0.068, 0.062, 0.94 * a)
    ctx.fill()
    # Crisp specular rim
    ctx.new_path()
    ctx.arc(x, y, radius, 0, 2 * math.pi)
    ctx.set_source_rgba(ring_color[0], ring_color[1], ring_color[2], (0.88 + 0.12 * glow_boost) * a)
    ctx.set_line_width(2.4 + glow_boost * 1.4)
    ctx.stroke()

    draw_node_icon(ctx, icon_kind, x, y, radius, ring_color, a)

    if show_labels:
        draw_text(ctx, handle, x, y + radius + 9, size=20, color=with_alpha(WHITE, a), bold=True, align="center")
        draw_text(ctx, role, x, y + radius + 34, size=14.5, color=with_alpha(MUTED, 0.88 * a), align="center")

    if badge_text:
        bx, by = x, y - radius - 22.0
        draw_pill_badge(ctx, badge_text, bx, by, badge_color, a)


def draw_pill_badge(ctx: cairo.Context, text: str, cx: float, cy: float, color: tuple, alpha: float) -> None:
    a = clamp(alpha)
    if a <= 0.02:
        return
    layout = PangoCairo.create_layout(ctx)
    layout.set_font_description(Pango.FontDescription(f"{FONT_MONO} Bold 15px"))
    layout.set_text(text, -1)
    _, log = layout.get_pixel_extents()
    pw, ph = log.width + 20, log.height + 10
    fill_rounded(ctx, cx - pw / 2.0, cy - ph / 2.0, pw, ph, ph / 2.0, (0.03, 0.06, 0.05, 0.94 * a))
    stroke_rounded(ctx, cx - pw / 2.0, cy - ph / 2.0, pw, ph, ph / 2.0, with_alpha(color, 0.92 * a), 1.6)
    ctx.save()
    ctx.set_source_rgba(color[0], color[1], color[2], a)
    ctx.move_to(cx - log.width / 2.0, cy - log.height / 2.0)
    PangoCairo.show_layout(ctx, layout)
    ctx.restore()


def draw_floating_phone(ctx: cairo.Context, x: float, y: float, w: float, h: float, alpha: float, glow: float = 0.0) -> tuple[float, float, float, float]:
    """Render clean uncropped real HandCash Mobile wallet in dark titanium bezel (ZERO highlight boxes!)."""
    a = clamp(alpha)
    surf = load_cropped(STORE_MOB_WALLET, MOB_CROP)
    bezel = 11.0
    outer_r = 42.0
    inner_r = 32.0
    sw, sh = surf.get_width(), surf.get_height()
    scale = min((w - bezel * 2) / sw, (h - bezel * 2) / sh)
    dw, dh = sw * scale, sh * scale
    fw, fh = dw + bezel * 2, dh + bezel * 2
    fx, fy = x + (w - fw) / 2.0, y + (h - fh) / 2.0
    if a <= 0.02:
        return fx, fy, fw, fh

    # Soft cinema drop shadow & emerald rim aura
    for pad, oy, op in ((26, 16, 0.30), (12, 8, 0.42)):
        fill_rounded(ctx, fx - pad, fy - pad + oy, fw + pad * 2, fh + pad * 2, outer_r + pad * 0.4, (0.0, 0.0, 0.0, op * a))
    fill_rounded(ctx, fx - 8, fy - 8, fw + 16, fh + 16, outer_r + 8, with_alpha(GREEN, (0.14 + 0.22 * glow) * a))
    fill_rounded(ctx, fx, fy, fw, fh, outer_r, (0.06, 0.08, 0.09, 0.98 * a))
    stroke_rounded(ctx, fx, fy, fw, fh, outer_r, with_alpha(GREEN, (0.45 + 0.35 * glow) * a), 2.0)

    sx, sy = fx + bezel, fy + bezel
    ctx.save()
    rounded_rect(ctx, sx, sy, dw, dh, inner_r)
    ctx.clip()
    ctx.translate(sx, sy)
    ctx.scale(scale, scale)
    pat = cairo.SurfacePattern(surf)
    pat.set_filter(cairo.FILTER_BEST)
    ctx.set_source(pat)
    ctx.paint_with_alpha(a)
    ctx.restore()
    return fx, fy, fw, fh


def draw_world_mesh(
    ctx: cairo.Context,
    gt: float,
    morph: float,
    cam_x: float,
    cam_y: float,
    zoom: float,
    edge_alpha: float = 1.0,
    node_alpha: float = 1.0,
    dim: float = 1.0,
    highlight_nodes: dict[str, tuple[float, str, tuple]] | None = None,
) -> dict[str, tuple[float, float]]:
    """Draw the full 12-node mesh in world space under camera transform; return screen positions."""
    screen_pos: dict[str, tuple[float, float]] = {}
    for i, node in enumerate(NODES):
        hx, hy = hub_pos(node)
        mx, my = mesh_pos(node, gt, i)
        wx = lerp(hx, mx, morph)
        wy = lerp(hy, my, morph)
        sx = W / 2.0 + (wx - cam_x) * zoom
        sy = H * 0.48 + (wy - cam_y) * zoom
        screen_pos[node[0]] = (sx, sy)

    # Draw peer-to-peer emerald edges
    if edge_alpha > 0.015:
        for idx, (a_id, b_id) in enumerate(MESH_EDGES):
            x0, y0 = screen_pos[a_id]
            x1, y1 = screen_pos[b_id]
            draw_glow_edge(ctx, x0, y0, x1, y1, GREEN, edge_alpha * dim, gt, idx, pulse_count=2, speed=0.22 + (idx % 4) * 0.04, lw=2.0 * clamp(zoom, 0.7, 1.35))

    # Draw nodes
    hl = highlight_nodes or {}
    for i, node in enumerate(NODES):
        nid, handle, role, icon_kind, _, _, _, _, tint = node
        sx, sy = screen_pos[nid]
        col = tint if morph > 0.35 else (0.62, 0.66, 0.72, 1.0)
        boost, b_txt, b_col = hl.get(nid, (0.0, "", GREEN))
        rad = 32.0 * clamp(zoom, 0.78, 1.35)
        draw_peer_node(
            ctx, sx, sy, rad, handle, role, icon_kind, col,
            alpha=node_alpha * dim, glow_boost=boost,
            show_labels=(dim > 0.35), badge_text=b_txt, badge_color=b_col
        )
    return screen_pos


# ---------------------------------------------------------------------------
# Beat 1: The Platform Tax (Hub-and-Spoke Bottleneck)
# ---------------------------------------------------------------------------
def render_platform_tax(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=0.0)
    zoom = lerp(0.94, 1.04, ease_in_out_cubic(lin_seg(t, 0.0, dur)))
    cx, cy = W / 2.0, H * 0.48

    # Subtle overload tremor in final 1.2s before shatter
    tremor = smooth_seg(t, dur - 1.3, dur)
    jx = math.sin(t * 58.0) * 5.0 * tremor
    jy = math.cos(t * 49.0) * 4.0 * tremor

    # Compute spoke node positions
    pts = []
    for i, node in enumerate(NODES):
        hx, hy = hub_pos(node)
        sx = cx + hx * zoom
        sy = cy + hy * zoom
        pts.append((node, sx, sy))

    # Red/amber choked radial spokes with queuing toll dots
    for i, (node, sx, sy) in enumerate(pts):
        draw_glow_edge(
            ctx, sx, sy, cx + jx, cy + jy, RED, 0.88, gt, i,
            pulse_count=3, speed=0.14 + (i % 3) * 0.025, lw=2.3, pulse_color=AMBER
        )

    # Outer peer nodes (dim grey rims trapped by hub)
    for i, (node, sx, sy) in enumerate(pts):
        draw_peer_node(
            ctx, sx, sy, 31.0 * zoom, node[1], node[2], node[3],
            (0.60, 0.64, 0.70, 1.0), alpha=seg(t, 0.05 + i * 0.03, 0.55 + i * 0.03),
            show_labels=True
        )

    # Central ominous PLATFORM HUB monolith
    hr = 148.0 * zoom
    glow = cairo.RadialGradient(cx + jx, cy + jy, hr * 0.3, cx + jx, cy + jy, hr * 2.1)
    glow.add_color_stop_rgba(0.0, RED[0], RED[1], RED[2], 0.36 + 0.24 * tremor)
    glow.add_color_stop_rgba(1.0, RED[0], RED[1], RED[2], 0.0)
    ctx.set_source(glow)
    ctx.new_sub_path(); ctx.arc(cx + jx, cy + jy, hr * 2.1, 0, 2 * math.pi); ctx.fill()

    ctx.new_path(); ctx.arc(cx + jx, cy + jy, hr, 0, 2 * math.pi)
    ctx.set_source_rgba(0.09, 0.10, 0.13, 0.98); ctx.fill()
    ctx.new_path(); ctx.arc(cx + jx, cy + jy, hr, 0, 2 * math.pi)
    ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.95); ctx.set_line_width(4.0); ctx.stroke()

    # Emerald overload fracture lines appearing right before Beat 2 shatter
    if tremor > 0.05:
        ctx.save()
        ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.9 * tremor)
        ctx.set_line_width(2.6)
        for k in range(6):
            ang = k * (math.pi / 3.0) + 0.35
            ctx.move_to(cx + jx, cy + jy)
            ctx.line_to(cx + jx + math.cos(ang) * hr * 0.92 * tremor, cy + jy + math.sin(ang) * hr * 0.92 * tremor)
        ctx.stroke()
        ctx.restore()

    draw_text(ctx, "Platform Stores", cx + jx, cy + jy - 28, size=32, color=WHITE, bold=True, align="center")
    draw_text(ctx, "every payment goes through here", cx + jx, cy + jy + 16, size=16.5, color=MUTED, align="center")

    # Crisp amber toll pill above hub (exact mesh-v15 visual signature!)
    pill_a = seg(t, 0.55, 1.05)
    if pill_a > 0.02:
        pw, ph = 340, 44
        px, py = cx + jx - pw / 2.0, cy + jy - hr - 62
        fill_rounded(ctx, px, py, pw, ph, 22, with_alpha(AMBER, 0.96 * pill_a))
        draw_text(ctx, "TOLL · 30% CUT · $0.30 FLOOR", cx + jx, py + 12, size=16.5, color=(0.06, 0.05, 0.03, pill_a), bold=True, mono=True, align="center")


# ---------------------------------------------------------------------------
# Beat 2: Hub Shatters -> Open Peer-to-Peer Gaming Mesh
# ---------------------------------------------------------------------------
def render_open_mesh(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    mood = smooth_seg(t, 0.0, 1.4)
    draw_atmosphere(ctx, gt, mood=mood)

    morph = ease_out_cubic(lin_seg(t, 0.15, 2.3))
    zoom = lerp(1.04, 0.98, smooth_seg(t, 0.0, dur))
    edge_a = seg(t, 0.75, 2.2)

    # Draw morphing nodes & snapping emerald mesh edges
    draw_world_mesh(ctx, gt, morph=morph, cam_x=0.0, cam_y=0.0, zoom=zoom, edge_alpha=edge_a, node_alpha=1.0)

    # Expanding shockwave ring + 44 glowing shards as the central monolith shatters!
    if t < 2.6:
        cx, cy = W / 2.0, H * 0.48
        p = lin_seg(t, 0.0, 2.4)
        ring_r = 90.0 + ease_out_cubic(p) * 560.0
        ring_a = (1.0 - p) ** 1.6
        ctx.new_path()
        ctx.arc(cx, cy, ring_r, 0, 2 * math.pi)
        ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.55 * ring_a)
        ctx.set_line_width(4.0 * (1.0 - p * 0.7))
        ctx.stroke()

        for ang, dist, sz, dly in SHARDS:
            sp = lin_seg(t, dly, dly + 1.9)
            if 0.0 < sp < 1.0:
                ep = ease_out_cubic(sp)
                sx = cx + math.cos(ang) * (40.0 + dist * ep)
                sy = cy + math.sin(ang) * (40.0 + dist * ep * 0.76)
                sa = (1.0 - sp) ** 1.4
                col = GREEN if sp > 0.25 else RED
                ctx.new_path()
                ctx.arc(sx, sy, sz * (1.0 - 0.5 * sp), 0, 2 * math.pi)
                ctx.set_source_rgba(col[0], col[1], col[2], 0.9 * sa)
                ctx.fill()


# ---------------------------------------------------------------------------
# Beat 3: Direct Micro-Pricing (Abstract Mesh + Clean Floating Mobile Wallet)
# ---------------------------------------------------------------------------
def render_micro_checkout(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=1.0)

    # Pan mesh gently right and zoom out slightly so all 12 nodes fit cleanly beside the wallet
    pan = smooth_seg(t, 0.0, 1.4)
    cam_x = lerp(0.0, -260.0, pan)
    cam_y = lerp(0.0, 8.0, pan)
    zoom = lerp(0.98, 0.80, pan)

    screen_pos = draw_world_mesh(
        ctx, gt, morph=1.0, cam_x=cam_x, cam_y=cam_y, zoom=zoom,
        edge_alpha=0.55, node_alpha=0.88,
        highlight_nodes={"studio": (0.85, "<1s Direct", GREEN)}
    )

    # Clean floating real HandCash Mobile Wallet on left (ZERO callout highlight boxes!)
    w_in = ease_out_cubic(lin_seg(t, 0.25, 1.15))
    slide_x = lerp(-240.0, 118.0, w_in)
    fx, fy, fw, fh = draw_floating_phone(ctx, slide_x, 128, 372, 742, alpha=w_in, glow=0.4 + 0.3 * pulse(t, 0.9))

    # Direct luminous micro-payment arcs shooting from Wallet -> Studio node ($0.10, $0.25, $1.99)
    st_x, st_y = screen_pos["studio"]
    src_x, src_y = fx + fw + 6, fy + fh * 0.44
    mics = [
        ("$0.10 · Match Entry", 1.4, -140, GREEN),
        ("$0.25 · Revive",      3.4,  -40, CYAN),
        ("$1.99 · Hero Skin",   5.4,   75, GREEN),
    ]
    for lbl, t0, lift, col in mics:
        a_arc = seg(t, t0, t0 + 0.55)
        if a_arc <= 0.02:
            continue
        u = ease_in_out_cubic(lin_seg(t, t0 + 0.1, t0 + 1.5))
        cx = (src_x + st_x) / 2.0
        cy = (src_y + st_y) / 2.0 + lift
        # Glowing bezier arc
        ctx.save()
        ctx.new_path()
        ctx.set_source_rgba(col[0], col[1], col[2], 0.18 * a_arc)
        ctx.set_line_width(8.0)
        ctx.move_to(src_x, src_y); ctx.curve_to(cx, cy, cx, cy, st_x, st_y); ctx.stroke()
        ctx.set_source_rgba(col[0], col[1], col[2], 0.85 * a_arc)
        ctx.set_line_width(2.4)
        ctx.move_to(src_x, src_y); ctx.curve_to(cx, cy, cx, cy, st_x, st_y); ctx.stroke()
        ctx.restore()

        # Traveling orb
        mt = 1.0 - u
        ox = mt * mt * src_x + 2 * mt * u * cx + u * u * st_x
        oy = mt * mt * src_y + 2 * mt * u * cy + u * u * st_y
        ctx.new_path(); ctx.arc(ox, oy, 14, 0, 2 * math.pi)
        ctx.set_source_rgba(col[0], col[1], col[2], 0.30 * a_arc); ctx.fill()
        ctx.new_path(); ctx.arc(ox, oy, 6, 0, 2 * math.pi)
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.96 * a_arc); ctx.fill()

        # Crisp floating micro-tag along midpoint of curve
        mx = 0.25 * src_x + 0.5 * cx + 0.25 * st_x
        my = 0.25 * src_y + 0.5 * cy + 0.25 * st_y
        draw_pill_badge(ctx, lbl, mx, my, col, a_arc)


# ---------------------------------------------------------------------------
# Beat 4: Atomic Revenue Splits (The UGC & Streamer Prism!)
# ---------------------------------------------------------------------------
def render_atomic_splits(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=1.0)

    # Dim background mesh subtly (dim <= 0.35 hides background labels so zero ghost text clashes)
    draw_world_mesh(ctx, gt, morph=1.0, cam_x=0.0, cam_y=0.0, zoom=1.18, edge_alpha=0.50, node_alpha=0.45, dim=0.22)

    a_in = seg(t, 0.15, 0.85)
    px_in, py_in = 330.0, 500.0
    prism_x, prism_y = 870.0, 500.0
    targets = [
        (1470.0, 250.0, "$studio",   "Game Studio", "studio", "70%  ·  +$7.00", GREEN),
        (1530.0, 500.0, "$modder",   "3D Artist",   "prism",  "25%  ·  +$2.50", CYAN),
        (1470.0, 750.0, "$streamer", "Streamer",    "wave",   "5%   ·  +$0.50", AMBER),
    ]

    # Repeating 3.4s atomic wave cycle so the split visually pulses live throughout the beat
    cyc = (t - 0.5) % 3.4 if t >= 0.5 else -1.0
    in_u = clamp(cyc / 1.1) if cyc >= 0 else 0.0
    out_u = clamp((cyc - 1.1) / 1.3) if cyc >= 1.1 else 0.0
    hit_flash = math.exp(-((cyc - 2.35) / 0.35) ** 2) if cyc >= 1.8 else 0.0
    prism_flash = math.exp(-((cyc - 1.10) / 0.25) ** 2) if cyc >= 0.8 else 0.0

    # Incoming beam: $player -> Atomic Prism
    draw_glow_edge(ctx, px_in + 46, py_in, prism_x - 62, prism_y, WHITE, 0.80 * a_in, gt, 1, pulse_count=0, lw=3.2)
    if 0.0 < in_u < 1.0:
        ox = lerp(px_in + 46, prism_x - 62, ease_in_out_cubic(in_u))
        ctx.new_path(); ctx.arc(ox, py_in, 18, 0, 2 * math.pi)
        ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.35); ctx.fill()
        ctx.new_path(); ctx.arc(ox, py_in, 8, 0, 2 * math.pi)
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.98); ctx.fill()
    draw_pill_badge(ctx, "$10.00 Skin Checkout", (px_in + prism_x) / 2.0 - 15, py_in - 44, GREEN, a_in)

    # Outgoing refracted 3-way simultaneous beams: Prism -> Studio / Modder / Streamer
    for idx, (tx, ty, handle, role, icon, split_lbl, col) in enumerate(targets):
        ta = seg(t, 0.45 + idx * 0.22, 1.05 + idx * 0.22)
        draw_glow_edge(ctx, prism_x + 58, prism_y, tx - 50, ty, col, 0.88 * ta, gt, 10 + idx, pulse_count=0, lw=3.0)
        if 0.0 < out_u < 1.0:
            eu = ease_out_cubic(out_u)
            ox = lerp(prism_x + 58, tx - 50, eu)
            oy = lerp(prism_y, ty, eu)
            ctx.new_path(); ctx.arc(ox, oy, 18, 0, 2 * math.pi)
            ctx.set_source_rgba(col[0], col[1], col[2], 0.35); ctx.fill()
            ctx.new_path(); ctx.arc(ox, oy, 7.5, 0, 2 * math.pi)
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.98); ctx.fill()

        # Concentric impact ring on simultaneous arrival
        if hit_flash > 0.03:
            rr = 52.0 + (1.0 - hit_flash) * 54.0
            ctx.new_path(); ctx.arc(tx, ty, rr, 0, 2 * math.pi)
            ctx.set_source_rgba(col[0], col[1], col[2], 0.65 * hit_flash)
            ctx.set_line_width(2.6); ctx.stroke()

        draw_peer_node(
            ctx, tx, ty, 46.0, handle, role, icon, col,
            alpha=ta, glow_boost=0.35 + 0.65 * hit_flash, show_labels=True
        )
        # Clean split pill along each beam
        bx = lerp(prism_x + 58, tx - 50, 0.50)
        by = lerp(prism_y, ty, 0.50) - (34 if idx == 0 else (-36 if idx == 2 else 36))
        draw_pill_badge(ctx, split_lbl, bx, by, col, ta)

    # Left player node
    draw_peer_node(ctx, px_in, py_in, 46.0, "$player", "Buys Item", "player", GREEN, alpha=a_in, glow_boost=0.25)

    # Central rotating hexagonal Atomic Split Prism
    pr = 66.0
    pg = cairo.RadialGradient(prism_x, prism_y, 8, prism_x, prism_y, pr * 2.4)
    pg.add_color_stop_rgba(0.0, GREEN[0], GREEN[1], GREEN[2], (0.35 + 0.45 * prism_flash) * a_in)
    pg.add_color_stop_rgba(1.0, GREEN[0], GREEN[1], GREEN[2], 0.0)
    ctx.set_source(pg)
    ctx.new_path(); ctx.arc(prism_x, prism_y, pr * 2.4, 0, 2 * math.pi); ctx.fill()

    ctx.save()
    ctx.translate(prism_x, prism_y)
    ctx.rotate(t * 0.25)
    for k in range(6):
        ang = k * math.pi / 3.0 - math.pi / 6.0
        vx, vy = math.cos(ang) * pr, math.sin(ang) * pr
        if k == 0:
            ctx.move_to(vx, vy)
        else:
            ctx.line_to(vx, vy)
    ctx.close_path()
    ctx.set_source_rgba(0.04, 0.09, 0.08, 0.96 * a_in)
    ctx.fill_preserve()
    ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], (0.92 + 0.08 * prism_flash) * a_in)
    ctx.set_line_width(3.2 + 1.8 * prism_flash)
    ctx.stroke()
    ctx.restore()
    draw_text(ctx, "ATOMIC", prism_x, prism_y - 19, size=15.5, color=with_alpha(GREEN, a_in), bold=True, mono=True, align="center")
    draw_text(ctx, "1 TX", prism_x, prism_y + 2, size=20, color=with_alpha(WHITE, a_in), bold=True, mono=True, align="center")


# ---------------------------------------------------------------------------
# Beat 5: Open Royalty Markets (Floating Studio Mint Card + Mesh Resale Royalty)
# ---------------------------------------------------------------------------
def render_open_markets(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=1.0)

    # Shift mesh right and zoom to 0.78 so all 12 nodes + pills stay inside frame with generous margin
    pan = smooth_seg(t, 0.0, 1.0)
    cam_x = lerp(0.0, -335.0, pan)
    zoom = lerp(0.98, 0.78, pan)

    # Track which players received minted items
    mint_times = [1.0, 2.2, 3.4, 4.6]
    mint_targets = ["kai", "maya", "soren", "zoe"]
    mint_badges = ["Skin ✓", "Pass ✓", "NEON ✓", "Arena ✓"]
    mint_cols = [GREEN, CYAN, AMBER, PURPLE]

    hl: dict[str, tuple[float, str, tuple]] = {}
    for m_t, tid, b_txt, col in zip(mint_times, mint_targets, mint_badges, mint_cols):
        arr = seg(t, m_t + 0.9, m_t + 1.4)
        if arr > 0.1:
            hl[tid] = (0.45 * arr, b_txt, col)

    # Secondary resale royalty beat (second half of Beat 5!)
    t_resale = dur * 0.56
    resale_u = ease_in_out_cubic(lin_seg(t, t_resale, t_resale + 1.6))
    roy_u = ease_in_out_cubic(lin_seg(t, t_resale + 0.9, t_resale + 2.4))
    if t >= t_resale:
        hl["market"] = (0.75, "Zero Escrow", PURPLE)
    if t >= t_resale + 1.9:
        hl["studio"] = (0.95, "+5% Royalty ✓", GREEN)

    screen_pos = draw_world_mesh(
        ctx, gt, morph=1.0, cam_x=cam_x, cam_y=0.0, zoom=zoom,
        edge_alpha=0.82, node_alpha=1.0, highlight_nodes=hl
    )

    # Draw clean floating dark-glass Starforge Studio mint card (homage to Devon's Studio in mesh-v15!)
    c_in = ease_out_cubic(lin_seg(t, 0.18, 0.95))
    cx = lerp(-460.0, 72.0, c_in)
    cy, cw, ch = 152.0, 512.0, 720.0
    if c_in > 0.02:
        fill_rounded(ctx, cx - 10, cy - 10, cw + 20, ch + 20, 34, (0.0, 0.0, 0.0, 0.45 * c_in))
        fill_rounded(ctx, cx, cy, cw, ch, 26, (0.042, 0.062, 0.055, 0.95 * c_in))
        stroke_rounded(ctx, cx, cy, cw, ch, 26, with_alpha(GREEN, 0.46 * c_in), 2.0)

        # Header with pure green HandCash mark + Starforge Studio + Open pill
        mark = load_png(BRAND_MARK_GREEN, key_black_alpha=True)
        ctx.save()
        ctx.translate(cx + 34, cy + 38)
        ctx.scale(40.0 / mark.get_width(), 40.0 / mark.get_height())
        ctx.set_source_surface(mark, 0, 0)
        ctx.paint_with_alpha(c_in)
        ctx.restore()
        draw_text(ctx, "Starforge Studio", cx + 88, cy + 32, size=27, color=with_alpha(WHITE, c_in), bold=True)
        draw_text(ctx, "$studio · open storefront", cx + 88, cy + 68, size=15.5, color=with_alpha(MUTED, c_in), mono=True)
        fill_rounded(ctx, cx + cw - 118, cy + 38, 86, 36, 18, with_alpha(GREEN, 0.12 * c_in))
        stroke_rounded(ctx, cx + cw - 118, cy + 38, 86, 36, 18, with_alpha(GREEN, 0.85 * c_in), 1.6)
        draw_text(ctx, "Open", cx + cw - 75, cy + 46, size=16.5, color=with_alpha(GREEN, c_in), bold=True, align="center")

        # Subtle divider
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.09 * c_in)
        ctx.rectangle(cx + 30, cy + 108, cw - 60, 1.2)
        ctx.fill()
        draw_text(ctx, "Issue & verify on-chain", cx + 34, cy + 126, size=16.5, color=with_alpha(MUTED, c_in))

        # 2x2 crisp geometric mint tiles (Rare Skin, Season Pass, NEON Coin, Arena Pass)
        tiles = [
            ("Rare Skin",   "diamond", GREEN,  mint_times[0]),
            ("Season Pass", "shield",  CYAN,   mint_times[1]),
            ("NEON Coin",   "prism",   AMBER,  mint_times[2]),
            ("Arena Pass",  "trophy",  PURPLE, mint_times[3]),
        ]
        for i, (tlbl, ikind, tcol, mt0) in enumerate(tiles):
            ta = seg(t, mt0 - 0.35, mt0 + 0.25) * c_in
            if ta <= 0.02:
                continue
            col_i, row_i = i % 2, i // 2
            tx = cx + 32 + col_i * 234
            ty = cy + 170 + row_i * 232
            tw, th = 220, 212
            minted = seg(t, mt0, mt0 + 0.4)
            fill_rounded(ctx, tx, ty, tw, th, 18, (0.065, 0.095, 0.085, 0.90 * ta))
            stroke_rounded(ctx, tx, ty, tw, th, 18, with_alpha(tcol if minted > 0.5 else MUTED, (0.55 if minted > 0.5 else 0.25) * ta), 1.6)
            draw_node_icon(ctx, ikind, tx + tw / 2.0, ty + 68, 52.0, tcol, ta)
            draw_text(ctx, tlbl, tx + tw / 2.0, ty + 114, size=19, color=with_alpha(WHITE, ta), bold=True, align="center")
            if minted > 0.05:
                fill_rounded(ctx, tx + 32, ty + 152, tw - 64, 38, 19, with_alpha(GREEN, 0.96 * minted * ta))
                draw_text(ctx, "Minted ✓", tx + tw / 2.0, ty + 161, size=16, color=(0.02, 0.06, 0.04, minted * ta), bold=True, align="center")

        # Clean footer inside card
        draw_text(ctx, "Zero custodial escrow · Automatic royalty", cx + cw / 2.0, cy + ch - 46, size=16.5, color=with_alpha(GREEN, 0.92 * c_in), bold=True, align="center")

    # Flying minted orbs from Studio card out to player nodes in the mesh
    for mt0, tid, col in zip(mint_times, mint_targets, mint_cols):
        u = lin_seg(t, mt0 + 0.15, mt0 + 1.05)
        if 0.0 < u < 1.0:
            eu = ease_out_cubic(u)
            sx, sy = cx + cw, cy + ch * 0.50
            ex, ey = screen_pos[tid]
            ox = lerp(sx, ex, eu)
            oy = lerp(sy, ey, eu) - math.sin(u * math.pi) * 85.0
            ctx.new_path(); ctx.arc(ox, oy, 16, 0, 2 * math.pi)
            ctx.set_source_rgba(col[0], col[1], col[2], 0.35); ctx.fill()
            ctx.new_path(); ctx.arc(ox, oy, 7, 0, 2 * math.pi)
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.98); ctx.fill()

    # Secondary Market Trade ($kai -> $market -> $maya) + Automatic 5% Royalty Beam -> $studio!
    if t >= t_resale:
        kx, ky = screen_pos["kai"]
        mx, my = screen_pos["market"]
        myx, myy = screen_pos["maya"]
        stx, sty = screen_pos["studio"]
        ra = seg(t, t_resale, t_resale + 0.5)
        # Item trade beam
        draw_glow_edge(ctx, kx, ky, myx, myy, PURPLE, 0.92 * ra, gt, 77, pulse_count=0, lw=3.2)
        if 0.0 < resale_u < 1.0:
            ox, oy = lerp(kx, myx, resale_u), lerp(ky, myy, resale_u)
            ctx.new_path(); ctx.arc(ox, oy, 15, 0, 2 * math.pi)
            ctx.set_source_rgba(PURPLE[0], PURPLE[1], PURPLE[2], 0.35); ctx.fill()
            ctx.new_path(); ctx.arc(ox, oy, 6.5, 0, 2 * math.pi)
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.98); ctx.fill()
        draw_pill_badge(ctx, "P2P Resale", (kx + myx) / 2.0 + 36, (ky + myy) / 2.0, PURPLE, ra)

        # Automatic royalty return beam from Open Market -> Studio!
        if t >= t_resale + 0.7:
            roya = seg(t, t_resale + 0.7, t_resale + 1.2)
            draw_glow_edge(ctx, mx, my, stx, sty, GREEN, 0.95 * roya, gt, 88, pulse_count=0, lw=3.6)
            if 0.0 < roy_u < 1.0:
                rx, ry = lerp(mx, stx, roy_u), lerp(my, sty, roy_u)
                ctx.new_path(); ctx.arc(rx, ry, 18, 0, 2 * math.pi)
                ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.40); ctx.fill()
                ctx.new_path(); ctx.arc(rx, ry, 7.5, 0, 2 * math.pi)
                ctx.set_source_rgba(1.0, 1.0, 1.0, 0.98); ctx.fill()
            draw_pill_badge(ctx, "5% Royalty → $studio", lerp(mx, stx, 0.44) + 52, lerp(my, sty, 0.44) + 26, GREEN, roya)


# ---------------------------------------------------------------------------
# Beat 6: Pullback to Full Gaming Mesh + Iconic HandCash Lockup
# ---------------------------------------------------------------------------
def render_lockup(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, mood=1.0)

    # Smooth camera pullback to full global mesh, dimming smoothly behind hero brand mark
    pull = smooth_seg(t, 0.0, 2.2)
    cam_x = lerp(-335.0, 0.0, pull)
    zoom = lerp(0.78, 0.86, pull)
    hero_a = smooth_seg(t, 1.4, 2.7)
    mesh_dim = lerp(0.88, 0.24, hero_a)

    draw_world_mesh(ctx, gt, morph=1.0, cam_x=cam_x, cam_y=0.0, zoom=zoom, edge_alpha=0.85, node_alpha=0.92, dim=mesh_dim)

    if hero_a > 0.02:
        cx, cy = W / 2.0, H * 0.45
        # Radiant emerald cinema glow behind mark
        r_glow = 360 + 28 * pulse(t, 0.55)
        rad = cairo.RadialGradient(cx, cy - 20, 16, cx, cy - 20, r_glow)
        rad.add_color_stop_rgba(0.0, GREEN[0], GREEN[1], GREEN[2], 0.34 * hero_a)
        rad.add_color_stop_rgba(0.55, GREEN[0], GREEN[1], GREEN[2], 0.10 * hero_a)
        rad.add_color_stop_rgba(1.0, GREEN[0], GREEN[1], GREEN[2], 0.0)
        ctx.set_source(rad)
        ctx.new_path(); ctx.arc(cx, cy - 20, r_glow, 0, 2 * math.pi); ctx.fill()

        # Official pure neon-green HandCash C-mark with transparent background
        mark = load_png(BRAND_MARK_GREEN, key_black_alpha=True)
        msize = 176.0 * (0.90 + 0.10 * ease_out_cubic(lin_seg(t, 1.4, 2.5)))
        ctx.save()
        ctx.translate(cx - msize / 2.0, cy - 175.0)
        ctx.scale(msize / mark.get_width(), msize / mark.get_height())
        pat = cairo.SurfacePattern(mark)
        pat.set_filter(cairo.FILTER_BEST)
        ctx.set_source(pat)
        ctx.paint_with_alpha(hero_a)
        ctx.restore()

        # Wide-tracked crisp uppercase HANDCASH wordmark
        draw_text(
            ctx, "HANDCASH", cx, cy + 36, size=76, color=with_alpha(WHITE, hero_a),
            bold=True, align="center", letter_spacing=18
        )
        sub_a = seg(t, 2.2, 3.1)
        if sub_a > 0.02:
            draw_text(
                ctx, "Open monetization for games. Direct to everyone.",
                cx, cy + 144, size=29, color=with_alpha(MUTED, 0.95 * sub_a), align="center"
            )


SCENE_RENDERERS = {
    "platform-tax": render_platform_tax,
    "open-mesh": render_open_mesh,
    "micro-checkout": render_micro_checkout,
    "atomic-splits": render_atomic_splits,
    "open-markets": render_open_markets,
    "lockup": render_lockup,
}


# ---------------------------------------------------------------------------
# Original 48 kHz Stereo Procedural Dark-Emerald Electronic Underscore
# ---------------------------------------------------------------------------
def synthesize_soundtrack(out_wav: Path, total_sec: float, scenes: list[dict]) -> None:
    """Synthesize a clean, moody A-minor -> A-major9 electronic underscore (48 kHz stereo)."""
    sr = 48000
    n_samples = int(math.ceil(total_sec * sr))
    t_shatter = scenes[1]["start"] if len(scenes) > 1 else 10.0
    t_lockup = scenes[-1]["start"] if scenes else total_sec - 8.0

    # Musical frequencies (Hz): A minor -> F -> C -> G -> A major9 lockup
    # Low bass roots (A1=55, F1=43.65, C2=65.41, G1=49.00, A1=55)
    arp_minor = [220.0, 261.63, 329.63, 392.00, 440.00, 329.63, 261.63, 329.63]
    arp_major = [220.0, 277.18, 329.63, 415.30, 493.88, 659.25, 493.88, 329.63]
    bpm = 100.0
    step_dur = 60.0 / bpm / 2.0  # eighth-note pulse = 0.30s

    buf = array.array("h", [0] * (n_samples * 2))
    twopi = 2.0 * math.pi
    # Precompute simple stereo delay ring buffer (~0.225s dotted-16th shimmer)
    dlen = int(sr * 0.225)
    dl = [0.0] * dlen
    dr = [0.0] * dlen
    di = 0

    for i in range(n_samples):
        t = i / sr
        # Global fade in & gentle tail fade out
        env_master = clamp(t / 1.2) * clamp((total_sec - t) / 2.2)
        is_open = clamp((t - t_shatter) / 1.4)
        is_lock = clamp((t - t_lockup) / 1.8)

        # Evolving warm bass drone (55 Hz A1 + subtle 110 Hz harmonic)
        bar = int(t / (step_dur * 8.0)) % 4
        if t < t_shatter:
            root = 55.0  # tense A1 pedal
        elif t >= t_lockup:
            root = 55.0  # triumphant A1 pedal
        else:
            root = (55.0, 43.65, 65.41, 49.00)[bar]

        bass = (
            0.22 * math.sin(twopi * root * t)
            + 0.08 * math.sin(twopi * root * 2.0 * t)
            + 0.03 * math.sin(twopi * root * 3.0 * t)
        ) * (0.65 + 0.35 * math.sin(twopi * 0.25 * t))

        # Warm atmospheric pad (A minor -> A major9 bloom at lockup)
        pad_l = (
            0.09 * math.sin(twopi * 110.0 * t)
            + 0.07 * math.sin(twopi * 164.81 * t + 0.4)
            + 0.06 * math.sin(twopi * (lerp(130.81, 138.59, is_lock)) * t + 1.1)  # C3 -> C#3
            + 0.05 * is_lock * math.sin(twopi * 246.94 * t)  # B3 (9th)
        )
        pad_r = (
            0.09 * math.sin(twopi * 110.3 * t + 0.7)
            + 0.07 * math.sin(twopi * 164.55 * t + 1.3)
            + 0.06 * math.sin(twopi * (lerp(130.81, 138.59, is_lock)) * t + 0.2)
            + 0.05 * is_lock * math.sin(twopi * 247.25 * t + 0.9)
        )

        # Crystalline emerald plucked arpeggio entering once hub shatters!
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

        # Soft low-end impact swell right at Beat 2 shatter
        shatter_hit = 0.0
        dt_s = t - t_shatter
        if 0.0 <= dt_s < 1.8:
            f_drop = 120.0 * math.exp(-dt_s * 3.8) + 42.0
            shatter_hit = 0.28 * math.exp(-dt_s * 2.2) * math.sin(twopi * f_drop * dt_s)

        # Subtle ping-pong delay on arpeggio for wide stereo cinema space
        wet_l = dl[di]
        wet_r = dr[di]
        dl[di] = arp_s * 0.65 + wet_r * 0.36
        dr[di] = arp_s * 0.35 + wet_l * 0.36
        di = (di + 1) % dlen

        out_l = (bass + pad_l + arp_s * 0.8 + wet_l * 0.45 + shatter_hit) * env_master * 0.62
        out_r = (bass + pad_r + arp_s * 0.7 + wet_r * 0.45 + shatter_hit) * env_master * 0.62
        buf[i * 2] = max(-32767, min(32767, int(out_l * 32767)))
        buf[i * 2 + 1] = max(-32767, min(32767, int(out_r * 32767)))

    with wave.open(str(out_wav), "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(buf.tobytes())


def render_scene_segment(args: tuple[dict, float]) -> tuple[int, str, str]:
    scene, total_dur = args
    sid = scene["id"]
    idx = int(scene["index"])
    n_frames = int(scene["frames"])
    start_sec = float(scene.get("start", 0.0))
    dur = float(scene["duration"])

    still_fracs = {
        "platform-tax": 0.55,
        "open-mesh": 0.62,
        "micro-checkout": 0.72,
        "atomic-splits": 0.62,
        "open-markets": 0.80,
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
        sys.exit("Missing narration artifacts. Run: node scripts/narrate_game_monetization_promo.mjs")

    manifest = json.loads(manifest_path.read_text())
    scenes = manifest["scenes"]
    total_dur = float(manifest.get("totalDuration", 60.0))

    # Clean old stills so only current 6 beats exist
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
    print(f"Rendering {len(scenes)} abstract mesh beats at {W}x{H} @ {FPS}fps ({manifest['totalFrames']} frames) with {workers} workers...")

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

    silent_mp4 = OUT_DIR / "game-monetization-promo-silent.mp4"
    final_mp4 = OUT_DIR / "game-monetization-promo.mp4"
    preview_png = OUT_DIR / "preview.png"

    subprocess.run([
        "ffmpeg", "-y", "-loglevel", "error",
        "-f", "concat", "-safe", "0", "-i", str(concat_list),
        "-c", "copy", "-movflags", "+faststart",
        str(silent_mp4),
    ], check=True)

    # Mix stereo underscore ducked cleanly under crisp voiceover (sidechain compression)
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

    # Use Beat 2 (living emerald gaming mesh) as preview thumbnail
    shutil.copy2(results[1][2], preview_png)
    shutil.rmtree(TMP_DIR, ignore_errors=True)

    print(f"Done -> {final_mp4} ({final_mp4.stat().st_size / 1e6:.2f} MB) and {len(scenes)} stills in {STILLS_DIR}")


if __name__ == "__main__":
    main()
