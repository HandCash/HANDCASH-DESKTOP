#!/usr/bin/env python3
"""Render the HandCash Dev Getting Started Video (1920x1080 @ 30fps).

4-chapter OLED developer documentary & getting-started film:
  1. Rented Accounts, Hidden Tolls — Platform silos own your account & sit in the middle
  2. Own Your Digital Account      — Self-custodial HandCash Desktop vault & scoped Developer Keys
  3. Cut Out the Middleman         — Direct P2P over BRC-100 (127.0.0.1:3321) with @bsv/sdk
  4. Start Building in Minutes     — 3-step getting started path & direct customer ownership
"""

from __future__ import annotations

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
import numpy as np

gi.require_version("Pango", "1.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Pango, PangoCairo  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "docs" / "video" / "handcash-dev-getting-started"
KOKORO_DIR = OUT_DIR / "kokoro"
STILLS_DIR = OUT_DIR / "stills"
TMP_DIR = OUT_DIR / ".tmp-segments"

W, H = 1920, 1080
FPS = 30

# OLED Cinema Color Palette
GREEN = (0.341, 1.000, 0.592, 1.0)      # #57FF97
GREEN_HEX = "#57FF97"
CYAN = (0.133, 0.827, 0.933, 1.0)       # #22D3EE
CYAN_HEX = "#22D3EE"
AMBER = (0.961, 0.620, 0.043, 1.0)      # #F59E0B
AMBER_HEX = "#F59E0B"
RED = (0.945, 0.365, 0.345, 1.0)        # #F15D58
RED_HEX = "#F15D58"
SLATE = (0.110, 0.145, 0.185, 1.0)
WHITE = (0.968, 0.980, 0.992, 1.0)
MUTED = (0.600, 0.675, 0.745, 1.0)
DIM = (0.380, 0.445, 0.515, 1.0)

FONT_SANS = "Adwaita Sans"
FONT_MONO = "JetBrainsMono NF"
Q = chr(34)
NL = chr(10)

BOKEH = [
    (
        (i * 419) % W,
        (i * 263) % H,
        22 + (i * 23) % 62,
        3.5 + (i % 5) * 2.2,
        -2.2 - (i % 4) * 1.3,
        i * 0.73,
        0.35 + (i % 4) * 0.18,
    )
    for i in range(26)
]


def span(text: str, hex_col: str) -> str:
    return f"<span foreground={Q}{hex_col}{Q}>{text}</span>"


# ---------------------------------------------------------------------------
# Easing & math utilities
# ---------------------------------------------------------------------------
def clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if v < lo else (hi if v > hi else v)


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def lerp_col(c1: tuple, c2: tuple, t: float) -> tuple:
    t = clamp(t)
    return tuple(lerp(c1[i], c2[i], t) for i in range(4))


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


def with_alpha(col: tuple, a: float) -> tuple:
    return (col[0], col[1], col[2], clamp(col[3] * a))


# ---------------------------------------------------------------------------
# Core Cairo & Pango primitives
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


def stroke_rounded(
    ctx: cairo.Context, x: float, y: float, w: float, h: float, r: float, color: tuple, lw: float = 1.5
) -> None:
    rounded_rect(ctx, x, y, w, h, r)
    ctx.set_source_rgba(*color)
    ctx.set_line_width(lw)
    ctx.stroke()


def draw_glass_card(
    ctx: cairo.Context,
    x: float,
    y: float,
    w: float,
    h: float,
    r: float,
    accent: tuple,
    alpha: float = 1.0,
    fill_alpha: float = 0.88,
    border_alpha: float = 0.42,
) -> None:
    a = clamp(alpha)
    if a <= 0.01:
        return
    g = cairo.LinearGradient(x, y, x, y + h)
    g.add_color_stop_rgba(0.0, 0.045 + accent[0] * 0.055, 0.058 + accent[1] * 0.055, 0.075 + accent[2] * 0.055, fill_alpha * a)
    g.add_color_stop_rgba(1.0, 0.020 + accent[0] * 0.022, 0.026 + accent[1] * 0.022, 0.036 + accent[2] * 0.022, min(0.96, fill_alpha + 0.06) * a)
    rounded_rect(ctx, x, y, w, h, r)
    ctx.set_source(g)
    ctx.fill()
    stroke_rounded(ctx, x, y, w, h, r, with_alpha(accent, border_alpha * a), lw=1.6)
    # Subtle top specular edge
    fill_rounded(ctx, x + r, y + 1, w - 2 * r, 2.0, 1.0, with_alpha(accent, 0.42 * a))


def draw_text(
    ctx: cairo.Context,
    text: str,
    x: float,
    y: float,
    size: float = 28,
    color: tuple = WHITE,
    bold: bool = False,
    mono: bool = False,
    align: str = "left",
    max_width: float | None = None,
    markup: bool = False,
    letter_spacing: int = 0,
    line_spacing: float = 1.18,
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
    if max_width is not None:
        layout.set_width(int(max_width * Pango.SCALE))
        layout.set_wrap(Pango.WrapMode.WORD_CHAR)
        layout.set_line_spacing(line_spacing)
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
    if max_width is not None:
        dx = x - max_width / 2.0 if align == "center" else (x - max_width if align == "right" else x)
    else:
        dx = x - tw / 2.0 if align == "center" else (x - tw if align == "right" else x)
    ctx.save()
    ctx.set_source_rgba(*color)
    ctx.move_to(dx, y)
    PangoCairo.show_layout(ctx, layout)
    ctx.restore()
    return tw, th


def draw_pill(
    ctx: cairo.Context,
    label: str,
    cx: float,
    cy: float,
    accent: tuple,
    alpha: float = 1.0,
    size: float = 15,
    mono: bool = True,
    dot: bool = False,
    pad_x: float = 18,
    h: float = 34,
) -> float:
    a = clamp(alpha)
    if a <= 0.01:
        return 0.0
    layout = PangoCairo.create_layout(ctx)
    family = FONT_MONO if mono else FONT_SANS
    layout.set_font_description(Pango.FontDescription(f"{family} Bold {size}px"))
    layout.set_text(label, -1)
    _, logical = layout.get_pixel_extents()
    dot_w = 16.0 if dot else 0.0
    w = logical.width + pad_x * 2 + dot_w
    x = cx - w / 2.0
    y = cy - h / 2.0
    fill_rounded(ctx, x, y, w, h, h / 2.0, (0.03 + accent[0] * 0.09, 0.04 + accent[1] * 0.09, 0.05 + accent[2] * 0.09, 0.90 * a))
    stroke_rounded(ctx, x, y, w, h, h / 2.0, with_alpha(accent, 0.64 * a), lw=1.4)
    if dot:
        ctx.new_path()
        ctx.arc(x + pad_x + 4, cy, 4.2, 0, 2 * math.pi)
        ctx.set_source_rgba(accent[0], accent[1], accent[2], 0.96 * a)
        ctx.fill()
    draw_text(
        ctx, label, x + pad_x + dot_w, cy - logical.height / 2.0 - 0.5,
        size=size, color=with_alpha(accent, 0.98 * a), bold=True, mono=mono, align="left",
    )
    return w


def draw_glow_line(
    ctx: cairo.Context,
    x1: float,
    y1: float,
    x2: float,
    y2: float,
    color: tuple,
    alpha: float,
    lw: float = 2.4,
    dashed: bool = False,
) -> None:
    a = clamp(alpha)
    if a <= 0.01:
        return
    ctx.save()
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    if dashed:
        ctx.set_dash([10.0, 9.0])
    ctx.new_path()
    ctx.move_to(x1, y1)
    ctx.line_to(x2, y2)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.22 * a)
    ctx.set_line_width(lw * 3.6)
    ctx.stroke()
    ctx.new_path()
    ctx.move_to(x1, y1)
    ctx.line_to(x2, y2)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.92 * a)
    ctx.set_line_width(lw)
    ctx.stroke()
    ctx.restore()


def draw_packet_orb(ctx: cairo.Context, x: float, y: float, r: float, color: tuple, alpha: float = 1.0) -> None:
    a = clamp(alpha)
    if a <= 0.01:
        return
    rad = cairo.RadialGradient(x, y, 0.5, x, y, r * 3.2)
    rad.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.95 * a)
    rad.add_color_stop_rgba(0.35, color[0], color[1], color[2], 0.72 * a)
    rad.add_color_stop_rgba(1.0, color[0], color[1], color[2], 0.0)
    ctx.set_source(rad)
    ctx.new_path()
    ctx.arc(x, y, r * 3.2, 0, 2 * math.pi)
    ctx.fill()


def draw_lock_icon(ctx: cairo.Context, cx: float, cy: float, s: float, color: tuple, alpha: float = 1.0) -> None:
    a = clamp(alpha)
    ctx.save()
    ctx.translate(cx, cy)
    ctx.set_source_rgba(color[0], color[1], color[2], a)
    ctx.set_line_width(max(2.0, s * 0.13))
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    ctx.new_path()
    ctx.arc(0, -s * 0.34, s * 0.38, math.pi, 0)
    ctx.line_to(s * 0.38, -s * 0.04)
    ctx.move_to(-s * 0.38, -s * 0.34)
    ctx.line_to(-s * 0.38, -s * 0.04)
    ctx.stroke()
    rounded_rect(ctx, -s * 0.62, -s * 0.06, s * 1.24, s * 0.96, s * 0.18)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.18 * a)
    ctx.fill_preserve()
    ctx.set_source_rgba(color[0], color[1], color[2], a)
    ctx.stroke()
    ctx.new_path()
    ctx.arc(0, s * 0.34, s * 0.12, 0, 2 * math.pi)
    ctx.fill()
    ctx.new_path()
    ctx.move_to(0, s * 0.42)
    ctx.line_to(0, s * 0.64)
    ctx.stroke()
    ctx.restore()


def draw_key_icon(ctx: cairo.Context, cx: float, cy: float, s: float, color: tuple, alpha: float = 1.0) -> None:
    a = clamp(alpha)
    ctx.save()
    ctx.translate(cx, cy)
    ctx.set_source_rgba(color[0], color[1], color[2], a)
    ctx.set_line_width(max(2.2, s * 0.14))
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.new_path()
    ctx.arc(-s * 0.45, 0, s * 0.36, 0, 2 * math.pi)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.18 * a)
    ctx.fill_preserve()
    ctx.set_source_rgba(color[0], color[1], color[2], a)
    ctx.stroke()
    ctx.new_path()
    ctx.move_to(-s * 0.09, 0)
    ctx.line_to(s * 0.85, 0)
    ctx.move_to(s * 0.42, 0)
    ctx.line_to(s * 0.42, s * 0.28)
    ctx.move_to(s * 0.72, 0)
    ctx.line_to(s * 0.72, s * 0.34)
    ctx.stroke()
    ctx.restore()


def draw_check_circle(ctx: cairo.Context, cx: float, cy: float, r: float, color: tuple, alpha: float = 1.0) -> None:
    a = clamp(alpha)
    ctx.save()
    ctx.new_path()
    ctx.arc(cx, cy, r, 0, 2 * math.pi)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.18 * a)
    ctx.fill_preserve()
    ctx.set_source_rgba(color[0], color[1], color[2], 0.92 * a)
    ctx.set_line_width(1.8)
    ctx.stroke()
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    ctx.new_path()
    ctx.move_to(cx - r * 0.42, cy + r * 0.02)
    ctx.line_to(cx - r * 0.10, cy + r * 0.34)
    ctx.line_to(cx + r * 0.46, cy - r * 0.30)
    ctx.set_line_width(2.2)
    ctx.stroke()
    ctx.restore()


def draw_x_circle(ctx: cairo.Context, cx: float, cy: float, r: float, color: tuple, alpha: float = 1.0) -> None:
    a = clamp(alpha)
    ctx.save()
    ctx.new_path()
    ctx.arc(cx, cy, r, 0, 2 * math.pi)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.16 * a)
    ctx.fill_preserve()
    ctx.set_source_rgba(color[0], color[1], color[2], 0.90 * a)
    ctx.set_line_width(1.8)
    ctx.stroke()
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    d = r * 0.38
    ctx.new_path()
    ctx.move_to(cx - d, cy - d)
    ctx.line_to(cx + d, cy + d)
    ctx.move_to(cx + d, cy - d)
    ctx.line_to(cx - d, cy + d)
    ctx.set_line_width(2.1)
    ctx.stroke()
    ctx.restore()


# ---------------------------------------------------------------------------
# Shared OLED Atmosphere, Editorial Header, Cinema Subtitle & Progress Hairline
# ---------------------------------------------------------------------------
def draw_atmosphere(ctx: cairo.Context, gt: float, palette: str = "emerald") -> None:
    if palette == "crimson":
        bg = (0.028, 0.012, 0.016)
        aura = (0.34, 0.06, 0.07)
        grid_c = (0.94, 0.36, 0.35)
        bok = (0.95, 0.36, 0.34)
    elif palette == "cyan":
        bg = (0.010, 0.022, 0.032)
        aura = (0.04, 0.24, 0.32)
        grid_c = (0.13, 0.83, 0.93)
        bok = (0.13, 0.83, 0.93)
    else:
        bg = (0.010, 0.024, 0.018)
        aura = (0.04, 0.26, 0.15)
        grid_c = (0.34, 1.00, 0.59)
        bok = (0.34, 1.00, 0.59)

    ctx.set_source_rgba(bg[0], bg[1], bg[2], 1.0)
    ctx.paint()

    cx, cy = W * 0.50, H * 0.50
    rad = cairo.RadialGradient(cx, cy, 40, cx, cy, 1020)
    rad.add_color_stop_rgba(0.0, aura[0], aura[1], aura[2], 0.46)
    rad.add_color_stop_rgba(0.55, aura[0] * 0.45, aura[1] * 0.45, aura[2] * 0.45, 0.16)
    rad.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0)
    ctx.set_source(rad)
    ctx.paint()

    step = 64
    ox = (gt * 5.0) % step
    oy = (gt * 2.5) % step
    ctx.set_source_rgba(grid_c[0], grid_c[1], grid_c[2], 0.045)
    ctx.set_line_width(1.0)
    for gx in range(-step, W + step, step):
        x = gx + ox
        ctx.move_to(x, 0)
        ctx.line_to(x, H)
    for gy in range(-step, H + step, step):
        y = gy + oy
        ctx.move_to(0, y)
        ctx.line_to(W, y)
    ctx.stroke()

    for bx0, by0, r, vx, vy, ph, depth in BOKEH:
        bx = (bx0 + gt * vx) % (W + 160) - 80
        by = (by0 + gt * vy) % (H + 160) - 80
        op = (0.022 + 0.018 * pulse(gt, 0.16, ph)) * depth
        pat = cairo.RadialGradient(bx, by, 1, bx, by, r)
        pat.add_color_stop_rgba(0.0, bok[0], bok[1], bok[2], op)
        pat.add_color_stop_rgba(1.0, bok[0], bok[1], bok[2], 0.0)
        ctx.set_source(pat)
        ctx.new_path()
        ctx.arc(bx, by, r, 0, 2 * math.pi)
        ctx.fill()

    vig = cairo.RadialGradient(W * 0.5, H * 0.5, W * 0.34, W * 0.5, H * 0.5, W * 0.68)
    vig.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0)
    vig.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.52)
    ctx.set_source(vig)
    ctx.paint()


def draw_scene_header(
    ctx: cairo.Context,
    kicker: str,
    headline_plain: str,
    headline_markup: str,
    accent: tuple,
    t: float,
    dur: float,
    instant_in: bool = False,
    hold_end: bool = False,
) -> None:
    a_in = 1.0 if instant_in else seg(t, 0.02, 0.36)
    a_out = 1.0 if hold_end else (1.0 - lin_seg(t, dur - 0.24, dur - 0.02))
    a = clamp(min(a_in, a_out))
    if a <= 0.01:
        return
    y_shift = 0.0 if instant_in else (1.0 - a_in) * 10.0
    draw_text(
        ctx, kicker, W / 2.0, 52 + y_shift, size=15,
        color=with_alpha(accent, 0.90 * a), bold=True, mono=True, align="center", letter_spacing=3,
    )
    draw_text(ctx, headline_plain, W / 2.0, 88 + y_shift + 2, size=50, color=(0.0, 0.0, 0.0, 0.55 * a), bold=True, align="center")
    draw_text(ctx, headline_markup, W / 2.0, 88 + y_shift, size=50, color=with_alpha(WHITE, a), bold=True, align="center", markup=True)

    bar_w = 170.0 * (1.0 if instant_in else seg(t, 0.12, 0.65))
    if bar_w > 2:
        g = cairo.LinearGradient(W / 2.0 - bar_w, 0, W / 2.0 + bar_w, 0)
        g.add_color_stop_rgba(0.0, accent[0], accent[1], accent[2], 0.0)
        g.add_color_stop_rgba(0.5, accent[0], accent[1], accent[2], 0.65 * a)
        g.add_color_stop_rgba(1.0, accent[0], accent[1], accent[2], 0.0)
        ctx.set_source(g)
        ctx.rectangle(W / 2.0 - bar_w, 166 + y_shift, bar_w * 2, 2.0)
        ctx.fill()


def draw_cinema_subtitle(ctx: cairo.Context, scene: dict, local_t: float, dur: float) -> None:
    a_in = seg(local_t, 0.06, 0.32)
    a_out = 1.0 - lin_seg(local_t, dur - 0.30, dur - 0.04)
    a = clamp(min(a_in, a_out))
    if a <= 0.02:
        return
    g = cairo.LinearGradient(0, H - 165, 0, H)
    g.add_color_stop_rgba(0.0, 0.008, 0.012, 0.016, 0.0)
    g.add_color_stop_rgba(0.55, 0.008, 0.012, 0.016, 0.62 * a)
    g.add_color_stop_rgba(1.0, 0.008, 0.012, 0.016, 0.88 * a)
    ctx.set_source(g)
    ctx.rectangle(0, H - 165, W, 165)
    ctx.fill()

    cap = scene["caption"]
    accent_phrase = scene.get("accentPhrase", "")
    accent_name = scene.get("accentColor", "green")
    hex_map = {"green": GREEN_HEX, "red": RED_HEX, "cyan": CYAN_HEX, "amber": AMBER_HEX}
    ahex = hex_map.get(accent_name, GREEN_HEX)
    esc = cap.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    if accent_phrase and accent_phrase in cap:
        a_esc = accent_phrase.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
        esc = esc.replace(a_esc, span(a_esc, ahex), 1)
    y_off = (1.0 - a_in) * 6.0
    draw_text(ctx, cap, W / 2.0, H - 82 + y_off + 2, size=34, color=(0.0, 0.0, 0.0, 0.72 * a), bold=True, align="center")
    draw_text(ctx, esc, W / 2.0, H - 82 + y_off, size=34, color=with_alpha(WHITE, a), bold=True, align="center", markup=True)


def draw_progress_hairline(ctx: cairo.Context, global_t: float, total_dur: float, accent: tuple) -> None:
    frac = clamp(global_t / max(0.01, total_dur))
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.07)
    ctx.rectangle(0, H - 4, W, 4)
    ctx.fill()
    ctx.set_source_rgba(accent[0], accent[1], accent[2], 0.85)
    ctx.rectangle(0, H - 4, W * frac, 4)
    ctx.fill()


# ---------------------------------------------------------------------------
# Chapter 1: Rented Accounts, Hidden Tolls (Platform Silo Middleman)
# ---------------------------------------------------------------------------
def render_silo_middleman(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="crimson")
    draw_scene_header(
        ctx, "01  ·  THE PLATFORM SILO",
        "You don't own your account — the silo does.",
        "You don't own your account — " + span("the silo does.", RED_HEX),
        RED, t, dur, instant_in=True,
    )

    env = 1.0 - lin_seg(t, dur - 0.24, dur)

    # Left card: YOUR APP
    lx, ly, lw, lh = 110, 260, 410, 460
    la = seg(t, 0.0, 0.65) * env
    draw_glass_card(ctx, lx, ly, lw, lh, 18, MUTED, alpha=la, fill_alpha=0.86, border_alpha=0.35)
    draw_pill(ctx, "DEVELOPER", lx + lw / 2, ly + 44, MUTED, alpha=la, size=13, mono=True, pad_x=16, h=28)
    draw_text(ctx, "Your App", lx + lw / 2, ly + 78, size=34, color=with_alpha(WHITE, la), bold=True, align="center")
    draw_text(ctx, "Built on rented credentials", lx + lw / 2, ly + 126, size=18, color=with_alpha(MUTED, 0.90 * la), align="center")

    left_items = [
        ("API Key Gatekeeping", "Wait for approval to go live"),
        ("Platform Rules", "Terms can shift overnight"),
        ("Zero Account Custody", "You rent access to your own users"),
    ]
    for idx, (title, sub) in enumerate(left_items):
        ia = seg(t, 0.5 + idx * 0.45, 1.2 + idx * 0.45) * la
        iy = ly + 184 + idx * 84
        draw_glass_card(ctx, lx + 24, iy, lw - 48, 70, 12, RED, alpha=ia, fill_alpha=0.65, border_alpha=0.25)
        draw_x_circle(ctx, lx + 54, iy + 35, 13, RED, ia)
        draw_text(ctx, title, lx + 80, iy + 13, size=18, color=with_alpha(WHITE, ia), bold=True)
        draw_text(ctx, sub, lx + 80, iy + 38, size=14, color=with_alpha(MUTED, 0.88 * ia))

    # Right card: YOUR CUSTOMER
    rx, ry, rw, rh = 1400, 260, 410, 460
    ra = seg(t, 0.25, 0.95) * env
    draw_glass_card(ctx, rx, ry, rw, rh, 18, MUTED, alpha=ra, fill_alpha=0.86, border_alpha=0.35)
    draw_pill(ctx, "END USER", rx + rw / 2, ry + 44, MUTED, alpha=ra, size=13, mono=True, pad_x=16, h=28)
    draw_text(ctx, "Your Customer", rx + rw / 2, ry + 78, size=34, color=with_alpha(WHITE, ra), bold=True, align="center")
    draw_text(ctx, "Trapped behind the middleman", rx + rw / 2, ry + 126, size=18, color=with_alpha(MUTED, 0.90 * ra), align="center")

    right_items = [
        ("Silo Login Required", "Platform mediates every session"),
        ("Delayed Payouts", "Funds sit in third-party custody"),
        ("Hidden Platform Tax", "Fees extracted on every action"),
    ]
    for idx, (title, sub) in enumerate(right_items):
        ia = seg(t, 0.8 + idx * 0.45, 1.5 + idx * 0.45) * ra
        iy = ry + 184 + idx * 84
        draw_glass_card(ctx, rx + 24, iy, rw - 48, 70, 12, RED, alpha=ia, fill_alpha=0.65, border_alpha=0.25)
        draw_x_circle(ctx, rx + 54, iy + 35, 13, RED, ia)
        draw_text(ctx, title, rx + 80, iy + 13, size=18, color=with_alpha(WHITE, ia), bold=True)
        draw_text(ctx, sub, rx + 80, iy + 38, size=14, color=with_alpha(MUTED, 0.88 * ia))

    # Center towering wall: PLATFORM SILO / MIDDLEMAN
    cx, cy, cw, ch = 630, 214, 660, 558
    ca = seg(t, 1.2, 2.2) * env
    if ca > 0.01:
        # Red aura behind silo
        rad = cairo.RadialGradient(cx + cw / 2, cy + ch / 2, 40, cx + cw / 2, cy + ch / 2, 420)
        rad.add_color_stop_rgba(0.0, RED[0], RED[1], RED[2], 0.24 * ca)
        rad.add_color_stop_rgba(1.0, RED[0], RED[1], RED[2], 0.0)
        ctx.set_source(rad)
        ctx.new_path()
        ctx.arc(cx + cw / 2, cy + ch / 2, 420, 0, 2 * math.pi)
        ctx.fill()

        draw_glass_card(ctx, cx, cy, cw, ch, 20, RED, alpha=ca, fill_alpha=0.92, border_alpha=0.68)
        draw_lock_icon(ctx, cx + 56, cy + 54, 22, RED, ca)
        draw_text(ctx, "PLATFORM SILO  ·  MIDDLEMAN", cx + 96, cy + 32, size=16, color=with_alpha(RED, 0.96 * ca), bold=True, mono=True, letter_spacing=2)
        draw_text(ctx, "Owns your digital account for you", cx + 96, cy + 56, size=24, color=with_alpha(WHITE, ca), bold=True)

        rows = [
            ("RENTED IDENTITY", "Platform holds your account — revocable at will", 3.2, AMBER),
            ("API GATEKEEPER", "Approval queues, rate caps & sudden lockouts", 5.8, RED),
            ("MIDDLEMAN TOLL", "Takes a cut of every customer transaction", 9.2, RED),
            ("SHUTDOWN POWER", "Can freeze revenue or cut off your customers", 12.6, RED),
        ]
        for idx, (tag, desc, t0, col) in enumerate(rows):
            row_a = seg(t, t0, t0 + 0.9) * ca
            ry_row = cy + 114 + idx * 96
            draw_glass_card(ctx, cx + 28, ry_row, cw - 56, 80, 14, col, alpha=row_a, fill_alpha=0.78, border_alpha=0.45)
            fill_rounded(ctx, cx + 42, ry_row + 18, 6, 44, 3, with_alpha(col, row_a))
            draw_text(ctx, tag, cx + 64, ry_row + 15, size=15, color=with_alpha(col, 0.96 * row_a), bold=True, mono=True, letter_spacing=2)
            draw_text(ctx, desc, cx + 64, ry_row + 41, size=19, color=with_alpha(WHITE, 0.94 * row_a))

        bot_a = seg(t, 14.5, 15.8) * ca
        draw_pill(ctx, "EVERY INTERACTION PASSES THROUGH THEIR TOLLBOOTH", cx + cw / 2, cy + ch - 34, RED, alpha=bot_a, size=13, mono=True, dot=True, pad_x=18, h=30)

    # Interrupted dashed traffic lines Left -> Silo -> Right
    conn_a = seg(t, 2.4, 3.6) * env
    for y_line in (415, 525):
        draw_glow_line(ctx, lx + lw + 6, y_line, cx - 6, y_line, RED, 0.72 * conn_a, lw=2.2, dashed=True)
        draw_glow_line(ctx, cx + cw + 6, y_line, rx - 6, y_line, AMBER, 0.58 * conn_a, lw=2.2, dashed=True)
        u1 = (gt * 0.42 + (0.0 if y_line == 415 else 0.5)) % 1.0
        draw_packet_orb(ctx, lerp(lx + lw + 10, cx - 12, u1), y_line, 4.2, RED, 0.88 * conn_a)
        u2 = (gt * 0.28 + (0.2 if y_line == 415 else 0.7)) % 1.0
        draw_packet_orb(ctx, lerp(cx + cw + 12, rx - 10, u2), y_line, 3.5, AMBER, 0.70 * conn_a)

    # Bottom takeaway pill
    foot_a = seg(t, 15.2, 16.6) * env
    draw_pill(ctx, "RENTED ACCOUNT  =  MIDDLEMAN BETWEEN YOU AND EVERY CUSTOMER", W / 2.0, 826, RED, alpha=foot_a, size=15, mono=True, pad_x=24, h=38)

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 88.7), RED)


# ---------------------------------------------------------------------------
# Chapter 2: Own Your Digital Account (Self-Custodial Vault & Developer Keys)
# ---------------------------------------------------------------------------
def render_own_your_account(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="cyan")
    draw_scene_header(
        ctx, "02  ·  SELF-CUSTODIAL OWNERSHIP",
        "Own your digital account yourself.",
        "Own your digital account " + span("yourself.", CYAN_HEX),
        CYAN, t, dur,
    )

    env = 1.0 - lin_seg(t, dur - 0.24, dur)

    # Left panel: YOUR HANDCASH DESKTOP VAULT
    lx, ly, lw, lh = 110, 224, 760, 560
    la = seg(t, 0.3, 1.2) * env
    draw_glass_card(ctx, lx, ly, lw, lh, 20, CYAN, alpha=la, fill_alpha=0.88, border_alpha=0.52)
    draw_pill(ctx, "ON YOUR DEVICE  ·  SELF-CUSTODIAL", lx + 195, ly + 42, CYAN, alpha=la, size=13, mono=True, dot=True, pad_x=16, h=28)
    draw_text(ctx, "Your HandCash Vault", lx + 34, ly + 78, size=34, color=with_alpha(WHITE, la), bold=True)
    draw_text(ctx, "You hold the root keys — no platform silo owns your identity.", lx + 34, ly + 124, size=18, color=with_alpha(MUTED, 0.92 * la))

    # Root identity node
    root_a = seg(t, 1.4, 2.4) * la
    rx_box, ry_box, rw_box, rh_box = lx + 42, ly + 178, lw - 84, 108
    draw_glass_card(ctx, rx_box, ry_box, rw_box, rh_box, 16, GREEN, alpha=root_a, fill_alpha=0.82, border_alpha=0.62)
    draw_key_icon(ctx, rx_box + 54, ry_box + 54, 24, GREEN, root_a)
    draw_text(ctx, "VAULT ROOT IDENTITY", rx_box + 102, ry_box + 22, size=15, color=with_alpha(GREEN, 0.96 * root_a), bold=True, mono=True, letter_spacing=2)
    draw_text(ctx, "100% Owned by You — Zero Third-Party Custody", rx_box + 102, ry_box + 48, size=22, color=with_alpha(WHITE, root_a), bold=True)

    # Branching derivation lines
    br_a = seg(t, 3.4, 4.6) * la
    mid_x = lx + lw / 2
    y_top = ry_box + rh_box
    y_mid = y_top + 30
    y_bot = y_top + 66
    c1_x = lx + 195
    c2_x = lx + lw - 195
    draw_glow_line(ctx, mid_x, y_top + 2, mid_x, y_mid, CYAN, br_a, lw=2.2)
    draw_glow_line(ctx, c1_x, y_mid, c2_x, y_mid, CYAN, br_a, lw=2.2)
    draw_glow_line(ctx, c1_x, y_mid, c1_x, y_bot, MUTED, 0.8 * br_a, lw=2.0)
    draw_glow_line(ctx, c2_x, y_mid, c2_x, y_bot, GREEN, br_a, lw=2.6)
    if br_a > 0.2:
        u_orb = (gt * 0.55) % 1.0
        if u_orb < 0.35:
            ox, oy = mid_x, lerp(y_top, y_mid, u_orb / 0.35)
        elif u_orb < 0.70:
            ox, oy = lerp(mid_x, c2_x, (u_orb - 0.35) / 0.35), y_mid
        else:
            ox, oy = c2_x, lerp(y_mid, y_bot, (u_orb - 0.70) / 0.30)
        draw_packet_orb(ctx, ox, oy, 4.5, GREEN, br_a)

    # Child 1: Personal Account
    ch_a = seg(t, 4.2, 5.4) * la
    draw_glass_card(ctx, lx + 42, y_bot + 4, 310, 120, 14, MUTED, alpha=ch_a, fill_alpha=0.76, border_alpha=0.36)
    draw_text(ctx, "PERSONAL ACCOUNT", lx + 64, y_bot + 24, size=14, color=with_alpha(MUTED, 0.95 * ch_a), bold=True, mono=True, letter_spacing=1)
    draw_text(ctx, "Everyday Wallet", lx + 64, y_bot + 48, size=21, color=with_alpha(WHITE, ch_a), bold=True)
    draw_text(ctx, "Isolated from app servers", lx + 64, y_bot + 80, size=15, color=with_alpha(MUTED, 0.88 * ch_a))

    # Child 2: Scoped Developer Key
    dk_a = seg(t, 6.2, 7.6) * la
    draw_glass_card(ctx, lx + lw - 352, y_bot + 4, 310, 120, 14, GREEN, alpha=dk_a, fill_alpha=0.84, border_alpha=0.68)
    draw_text(ctx, "DEVELOPER KEY", lx + lw - 330, y_bot + 24, size=14, color=with_alpha(GREEN, 0.98 * dk_a), bold=True, mono=True, letter_spacing=1)
    draw_text(ctx, "App Backend Identity", lx + lw - 330, y_bot + 48, size=21, color=with_alpha(WHITE, dk_a), bold=True)
    draw_text(ctx, "Scoped budget + BRC-52 cert", lx + lw - 330, y_bot + 80, size=15, color=with_alpha(CYAN, 0.94 * dk_a))

    # Bottom 3 badges inside left card
    b_a = seg(t, 8.8, 10.2) * la
    badges = ["NO PLATFORM SILO", "NO APPROVAL QUEUE", "YOUR KEYS"]
    for idx, label in enumerate(badges):
        draw_pill(ctx, label, lx + 146 + idx * 234, ly + lh - 38, CYAN if idx < 2 else GREEN, alpha=b_a, size=12, mono=True, pad_x=14, h=28)

    # Right panel: HANDCASH DESKTOP -> DEVELOPER KEYS (Real workflow)
    rx, ry, rw, rh = 950, 224, 860, 560
    ra = seg(t, 7.8, 9.2) * env
    if ra > 0.01:
        draw_glass_card(ctx, rx, ry, rw, rh, 20, GREEN, alpha=ra, fill_alpha=0.90, border_alpha=0.52)
        # Mock window top bar
        fill_rounded(ctx, rx + 2, ry + 2, rw - 4, 58, 18, (0.03, 0.06, 0.05, 0.92 * ra))
        draw_text(ctx, "HANDCASH DESKTOP  /  CONNECTED APPS  /  DEVELOPER KEYS", rx + 28, ry + 21, size=14, color=with_alpha(MUTED, 0.95 * ra), bold=True, mono=True, letter_spacing=1)
        draw_pill(ctx, "LOCAL VAULT", rx + rw - 92, ry + 31, GREEN, alpha=ra, size=12, mono=True, dot=True, pad_x=12, h=26)

        # Derived key card inside
        kx, ky, kw, kh = rx + 30, ry + 82, rw - 60, 444
        draw_glass_card(ctx, kx, ky, kw, kh, 16, CYAN, alpha=ra, fill_alpha=0.80, border_alpha=0.38)
        draw_text(ctx, "my-app-backend", kx + 28, ky + 24, size=26, color=with_alpha(WHITE, ra), bold=True, mono=True)
        draw_pill(ctx, "BRC-52 CERTIFIED", kx + kw - 115, ky + 38, GREEN, alpha=ra, size=12, mono=True, pad_x=14, h=26)
        draw_text(ctx, "Derived directly from your vault — ready for server signing &amp; payouts", kx + 28, ky + 62, size=16, color=with_alpha(MUTED, 0.92 * ra), markup=True)

        specs = [
            ("ACCOUNT OWNER", "You — cryptographically derived from your vault root", 10.0, GREEN),
            ("BUDGET CAP", "Set an exact satoshi budget per developer key", 12.2, CYAN),
            ("INSTANT RECOVERY", "Sweep unused funds back to your vault anytime", 14.4, GREEN),
            ("GATEKEEPERS", "Zero — no merchant portal, no third-party approval", 16.6, CYAN),
        ]
        for idx, (k_lbl, v_lbl, t0, col) in enumerate(specs):
            sa = seg(t, t0, t0 + 0.9) * ra
            sy = ky + 106 + idx * 78
            draw_glass_card(ctx, kx + 22, sy, kw - 44, 66, 12, col, alpha=sa, fill_alpha=0.72, border_alpha=0.32)
            draw_check_circle(ctx, kx + 50, sy + 33, 12, col, sa)
            draw_text(ctx, k_lbl, kx + 76, sy + 12, size=13, color=with_alpha(col, 0.96 * sa), bold=True, mono=True, letter_spacing=2)
            draw_text(ctx, v_lbl, kx + 76, sy + 34, size=18, color=with_alpha(WHITE, 0.95 * sa))

    # Beam from Left Vault -> Right Developer Keys
    beam_a = seg(t, 8.2, 9.5) * env
    draw_glow_line(ctx, lx + lw + 6, 490, rx - 6, 490, GREEN, beam_a, lw=3.0)
    if beam_a > 0.1:
        u_b = (gt * 0.75) % 1.0
        draw_packet_orb(ctx, lerp(lx + lw + 10, rx - 10, u_b), 490, 5.0, GREEN, beam_a)

    # Bottom takeaway pill
    foot_a = seg(t, 17.5, 19.0) * env
    draw_pill(ctx, "SELF-CUSTODIAL OWNERSHIP  ·  YOUR VAULT  ·  YOUR DEVELOPER KEYS", W / 2.0, 830, CYAN, alpha=foot_a, size=15, mono=True, pad_x=24, h=38)

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 88.7), CYAN)


# ---------------------------------------------------------------------------
# Chapter 3: Cut Out the Middleman (Direct P2P over BRC-100)
# ---------------------------------------------------------------------------
def render_cut_out_middleman(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="emerald")
    draw_scene_header(
        ctx, "03  ·  DIRECT TO CUSTOMERS",
        "Direct ownership cuts out the middleman.",
        "Direct ownership " + span("cuts out the middleman.", GREEN_HEX),
        GREEN, t, dur,
    )

    env = 1.0 - lin_seg(t, dur - 0.24, dur)

    # Left card: YOUR APP + real @bsv/sdk code
    lx, ly, lw, lh = 110, 224, 675, 494
    la = seg(t, 0.3, 1.2) * env
    draw_glass_card(ctx, lx, ly, lw, lh, 20, CYAN, alpha=la, fill_alpha=0.88, border_alpha=0.50)
    draw_pill(ctx, "YOUR OWN ACCOUNT  ·  @bsv/sdk", lx + 185, ly + 40, CYAN, alpha=la, size=13, mono=True, dot=True, pad_x=16, h=28)
    draw_text(ctx, "Your App", lx + 30, ly + 72, size=34, color=with_alpha(WHITE, la), bold=True)
    draw_text(ctx, "Talks straight to the customer's wallet over BRC-100", lx + 30, ly + 116, size=17, color=with_alpha(MUTED, 0.92 * la))

    # Code terminal window
    tx, ty, tw, th = lx + 28, ly + 160, lw - 56, 266
    ca = seg(t, 2.2, 3.4) * la
    fill_rounded(ctx, tx, ty, tw, th, 14, (0.014, 0.022, 0.030, 0.95 * ca))
    stroke_rounded(ctx, tx, ty, tw, th, 14, with_alpha(CYAN, 0.38 * ca), lw=1.4)
    # Terminal dots
    for di, dc in enumerate((RED, AMBER, GREEN)):
        ctx.new_path()
        ctx.arc(tx + 22 + di * 16, ty + 20, 4.5, 0, 2 * math.pi)
        ctx.set_source_rgba(dc[0], dc[1], dc[2], 0.80 * ca)
        ctx.fill()
    draw_text(ctx, "app.ts", tx + tw - 22, ty + 11, size=13, color=with_alpha(DIM, ca), mono=True, align="right")

    code_lines = [
        (span("import", CYAN_HEX) + " { WalletClient } " + span("from", CYAN_HEX) + " '@bsv/sdk'", 3.0),
        ("", 3.0),
        (span("const", CYAN_HEX) + " wallet = " + span("new", CYAN_HEX) + " WalletClient(" + span("'auto'", GREEN_HEX) + ")", 4.4),
        (span("await", CYAN_HEX) + " wallet.waitForAuthentication()", 5.8),
        ("", 5.8),
        (span("// Direct peer-to-peer payment — zero middleman", "#64748B"), 7.4),
        (span("await", CYAN_HEX) + " wallet.createAction({", 7.8),
        ("  description: " + span("'Direct customer purchase'", GREEN_HEX) + ",", 8.2),
        ("  outputs: [ { satoshis, lockingScript } ]", 8.6),
        ("})", 9.0),
    ]
    for idx, (line_markup, t0) in enumerate(code_lines):
        if not line_markup:
            continue
        line_a = seg(t, t0, t0 + 0.55) * ca
        draw_text(ctx, line_markup, tx + 22, ty + 42 + idx * 21, size=15.5, color=with_alpha(WHITE, line_a), mono=True, markup=True)

    draw_text(ctx, "Open standard · No vendor lock-in · Works on Desktop &amp; Mobile", lx + 30, ly + lh - 40, size=15, color=with_alpha(CYAN, 0.90 * la), markup=True)

    # Right card: CUSTOMER'S HANDCASH WALLET
    rx, ry, rw, rh = 1135, 224, 675, 494
    ra = seg(t, 0.8, 1.8) * env
    draw_glass_card(ctx, rx, ry, rw, rh, 20, GREEN, alpha=ra, fill_alpha=0.88, border_alpha=0.54)
    draw_pill(ctx, "CUSTOMER'S OWN ACCOUNT  ·  BRC-100", rx + 205, ry + 40, GREEN, alpha=ra, size=13, mono=True, dot=True, pad_x=16, h=28)
    draw_text(ctx, "Customer's Wallet", rx + 30, ry + 72, size=34, color=with_alpha(WHITE, ra), bold=True)
    draw_text(ctx, "Local bridge on http://127.0.0.1:3321", rx + 30, ry + 116, size=17, color=with_alpha(GREEN, 0.92 * ra), mono=True)

    wallet_rows = [
        ("BRC-100 IDENTITY", "Cryptographic sign-in without passwords or OAuth silos", 5.4, CYAN),
        ("INSTANT PAYMENTS", "Peer-to-peer settlement straight to your account", 9.5, GREEN),
        ("ITEMS &amp; TOKENS", "1Sat collectables &amp; BNT tokens natively in-wallet", 12.6, GREEN),
        ("100% YOUR REVENUE", "No custodian holding funds, no platform tax", 15.8, CYAN),
    ]
    for idx, (tag, desc, t0, col) in enumerate(wallet_rows):
        wa = seg(t, t0, t0 + 0.9) * ra
        wy = ry + 162 + idx * 78
        draw_glass_card(ctx, rx + 28, wy, rw - 56, 66, 12, col, alpha=wa, fill_alpha=0.76, border_alpha=0.36)
        draw_check_circle(ctx, rx + 56, wy + 33, 12, col, wa)
        draw_text(ctx, tag, rx + 82, wy + 12, size=13, color=with_alpha(col, 0.98 * wa), bold=True, mono=True, letter_spacing=2, markup=True)
        draw_text(ctx, desc, rx + 82, wy + 34, size=16.5, color=with_alpha(WHITE, 0.95 * wa), markup=True)

    # Center unobstructed P2P lanes (x=785 .. 1135)
    lanes_a = seg(t, 3.6, 4.8) * env
    draw_pill(ctx, "DIRECT P2P CHANNEL", W / 2.0, 266, GREEN, alpha=lanes_a, size=13, mono=True, dot=True, pad_x=16, h=28)
    lanes = [
        ("IDENTITY", 350, CYAN, 0.42, 0.0, 1),
        ("PAYMENTS", 438, GREEN, 0.56, 0.25, 1),
        ("1SAT ITEMS", 526, GREEN, 0.48, 0.52, -1),
        ("BNT TOKENS", 614, CYAN, 0.52, 0.78, 1),
    ]
    x_left, x_right = lx + lw + 10, rx - 10
    for idx, (lbl, ly_lane, col, spd, ph, direction) in enumerate(lanes):
        la_lane = seg(t, 4.2 + idx * 1.4, 5.2 + idx * 1.4) * env
        if la_lane <= 0.01:
            continue
        draw_glow_line(ctx, x_left, ly_lane, x_right, ly_lane, col, 0.85 * la_lane, lw=2.6)
        u = (gt * spd + ph) % 1.0
        px = lerp(x_left + 8, x_right - 8, u if direction > 0 else 1.0 - u)
        draw_packet_orb(ctx, px, ly_lane, 5.0, col, la_lane)
        draw_pill(ctx, lbl, W / 2.0, ly_lane - 24, col, alpha=0.95 * la_lane, size=12, mono=True, pad_x=12, h=24)

    # Bottom elimination bar: NO MIDDLEMAN / NO PLATFORM TAX / NO CUSTODIAN
    bar_a = seg(t, 16.4, 17.8) * env
    bx, by, bw, bh = 160, 756, 1600, 96
    draw_glass_card(ctx, bx, by, bw, bh, 18, GREEN, alpha=bar_a, fill_alpha=0.84, border_alpha=0.48)
    removed = ["NO MIDDLEMAN", "NO PLATFORM TAX", "NO CUSTODIAN"]
    for idx, label in enumerate(removed):
        px_item = bx + 135 + idx * 255
        draw_x_circle(ctx, px_item - 84, by + 48, 12, RED, 0.85 * bar_a)
        draw_text(ctx, label, px_item - 62, by + 37, size=16, color=with_alpha(MUTED, 0.95 * bar_a), bold=True, mono=True, letter_spacing=1)
    draw_glow_line(ctx, bx + 872, by + 24, bx + 872, by + bh - 24, GREEN, 0.40 * bar_a, lw=1.6)
    draw_text(ctx, "DIRECT CUSTOMER RELATIONSHIP", bx + 908, by + 24, size=14, color=with_alpha(GREEN, 0.96 * bar_a), bold=True, mono=True, letter_spacing=2)
    draw_text(ctx, "Value &amp; identity flow straight between your app and your customer.", bx + 908, by + 48, size=17.5, color=with_alpha(WHITE, bar_a), bold=True, markup=True)

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 88.7), GREEN)


# ---------------------------------------------------------------------------
# Chapter 4: Start Building in Minutes (3-Step Path + Closing Lockup)
# ---------------------------------------------------------------------------
def render_build_direct(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="emerald")
    draw_scene_header(
        ctx, "04  ·  GET STARTED IN MINUTES",
        "Start building directly on HandCash.",
        "Start building " + span("directly on HandCash.", GREEN_HEX),
        GREEN, t, dur, hold_end=True,
    )

    # 3 horizontal step cards
    steps = [
        (
            "STEP 01", "Own Your Account", CYAN, 0.6,
            [
                "Install HandCash Desktop",
                "Create your self-custodial vault",
                "Your keys — never a platform silo",
            ],
        ),
        (
            "STEP 02", "Connect Over BRC-100", GREEN, 3.8,
            [
                "Local bridge on 127.0.0.1:3321",
                "Instantiate @bsv/sdk WalletClient",
                "Derive a Developer Key for servers",
            ],
        ),
        (
            "STEP 03", "Transact Directly", GREEN, 7.6,
            [
                "Instant BSV &amp; Multi-Coin payments",
                "1Sat Collectables &amp; BNT Tokens",
                "Zero middleman in your revenue",
            ],
        ),
    ]
    card_w, card_h, gap = 530, 344, 40
    start_x = (W - (card_w * 3 + gap * 2)) / 2.0
    card_y = 228

    for idx, (num, title, col, t0, bullets) in enumerate(steps):
        sa = seg(t, t0, t0 + 1.0)
        if sa <= 0.01:
            continue
        x = start_x + idx * (card_w + gap)
        y = card_y + (1.0 - sa) * 14.0
        draw_glass_card(ctx, x, y, card_w, card_h, 20, col, alpha=sa, fill_alpha=0.88, border_alpha=0.52)
        draw_pill(ctx, num, x + 78, y + 40, col, alpha=sa, size=13, mono=True, dot=True, pad_x=14, h=28)
        draw_text(ctx, title, x + 30, y + 74, size=30, color=with_alpha(WHITE, sa), bold=True)
        for b_idx, b_text in enumerate(bullets):
            ba = seg(t, t0 + 0.4 + b_idx * 0.45, t0 + 1.1 + b_idx * 0.45) * sa
            by_row = y + 144 + b_idx * 58
            draw_check_circle(ctx, x + 46, by_row + 13, 11, col, ba)
            draw_text(ctx, b_text, x + 70, by_row, size=19, color=with_alpha(WHITE, 0.94 * ba), markup=True)

    # Connectors between step cards
    for idx, t0 in enumerate((3.6, 7.4)):
        ca = seg(t, t0, t0 + 0.8)
        x1 = start_x + (idx + 1) * card_w + idx * gap + 4
        x2 = x1 + gap - 8
        ym = card_y + card_h / 2
        draw_glow_line(ctx, x1, ym, x2, ym, GREEN, ca, lw=3.0)

    # Capability strip
    cap_a = seg(t, 10.6, 12.0)
    caps = ["PAYMENTS", "MULTI-COIN", "1SAT ITEMS", "BNT TOKENS", "BRC-52 CERTS"]
    cap_spacing = 248
    cap_start = W / 2.0 - (len(caps) - 1) * cap_spacing / 2.0
    for idx, label in enumerate(caps):
        draw_pill(ctx, label, cap_start + idx * cap_spacing, 622, GREEN if idx % 2 == 0 else CYAN, alpha=cap_a, size=13, mono=True, pad_x=18, h=32)

    # Closing Hero Lockup Card
    hero_a = seg(t, 12.4, 14.0)
    if hero_a > 0.01:
        hx, hy, hw, hh = 240, 676, 1440, 186
        # Subtle emerald halo
        rad = cairo.RadialGradient(W / 2.0, hy + hh / 2, 30, W / 2.0, hy + hh / 2, 540)
        rad.add_color_stop_rgba(0.0, GREEN[0], GREEN[1], GREEN[2], 0.18 * hero_a)
        rad.add_color_stop_rgba(1.0, GREEN[0], GREEN[1], GREEN[2], 0.0)
        ctx.set_source(rad)
        ctx.new_path()
        ctx.arc(W / 2.0, hy + hh / 2, 540, 0, 2 * math.pi)
        ctx.fill()

        draw_glass_card(ctx, hx, hy, hw, hh, 22, GREEN, alpha=hero_a, fill_alpha=0.92, border_alpha=0.68)
        draw_text(
            ctx,
            "Own your account. " + span("Cut out the middleman.", GREEN_HEX),
            W / 2.0, hy + 34, size=42, color=with_alpha(WHITE, hero_a), bold=True, align="center", markup=True,
        )
        draw_text(
            ctx,
            "HANDCASH FOR DEVELOPERS  ·  OPEN BRC-100 STANDARD  ·  docs.handcash.io",
            W / 2.0, hy + 108, size=18, color=with_alpha(GREEN, 0.94 * hero_a), bold=True, mono=True, align="center", letter_spacing=2,
        )
        # Animated shimmer sweep along top of lockup
        u_sh = (gt * 0.35) % 1.0
        draw_packet_orb(ctx, lerp(hx + 60, hx + hw - 60, u_sh), hy + 2, 3.8, GREEN, 0.85 * hero_a)

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 88.7), GREEN)


SCENE_RENDERERS = {
    "silo-middleman": render_silo_middleman,
    "own-your-account": render_own_your_account,
    "cut-out-middleman": render_cut_out_middleman,
    "build-direct": render_build_direct,
}


# ---------------------------------------------------------------------------
# Original 48 kHz Stereo Procedural Underscore (Documentary Arc)
# ---------------------------------------------------------------------------
def synthesize_soundtrack(out_wav: Path, total_sec: float, scenes: list[dict]) -> None:
    sr = 48000
    n = int(math.ceil(total_sec * sr))
    t = np.arange(n, dtype=np.float64) / sr
    twopi = 2.0 * math.pi

    t_own = float(scenes[1]["start"]) if len(scenes) > 1 else 20.8
    t_direct = float(scenes[2]["start"]) if len(scenes) > 2 else 43.5
    t_build = float(scenes[3]["start"]) if len(scenes) > 3 else 67.7

    env_master = np.clip(t / 0.25, 0.0, 1.0) * np.clip((total_sec - t) / 0.80, 0.0, 1.0)
    is_open = np.clip((t - t_own) / 1.8, 0.0, 1.0)
    is_direct = np.clip((t - t_direct) / 1.6, 0.0, 1.0)
    is_build = np.clip((t - t_build) / 1.8, 0.0, 1.0)

    bpm = 96.0
    step_dur = 60.0 / bpm / 2.0
    bar_dur = step_dur * 8.0
    bar_idx = (np.floor(t / bar_dur).astype(np.int64)) % 4

    roots_open = np.array([73.42, 65.41, 58.27, 55.00])
    root_freq = np.where(t < t_own, 73.42, roots_open[bar_idx])
    phase_bass = np.cumsum(twopi * root_freq / sr)
    bass_breath = 0.72 + 0.28 * np.sin(twopi * 0.20 * t)
    bass = (
        0.19 * np.sin(phase_bass)
        + 0.075 * np.sin(phase_bass * 0.5)
        + 0.045 * np.sin(phase_bass * 2.0)
    ) * bass_breath

    third_freq = 174.61 + (185.00 - 174.61) * is_direct
    phase_third = np.cumsum(twopi * third_freq / sr)
    tension = np.clip(1.0 - (t - t_own) / 1.4, 0.0, 1.0)
    pad_l = (
        0.080 * np.sin(twopi * 146.83 * t)
        + 0.065 * np.sin(twopi * 220.00 * t + 0.4)
        + 0.056 * np.sin(phase_third + 0.9)
        + 0.034 * tension * np.sin(twopi * 155.56 * t + 0.2)
        + 0.048 * is_open * np.sin(twopi * 329.63 * t + 0.6)
        + 0.042 * is_build * np.sin(twopi * 293.66 * t)
    )
    pad_r = (
        0.080 * np.sin(twopi * 147.15 * t + 0.7)
        + 0.065 * np.sin(twopi * 219.65 * t + 1.2)
        + 0.056 * np.sin(phase_third + 0.1)
        + 0.034 * tension * np.sin(twopi * 155.88 * t + 1.1)
        + 0.048 * is_open * np.sin(twopi * 330.05 * t + 1.4)
        + 0.042 * is_build * np.sin(twopi * 294.02 * t + 0.8)
    )

    step_idx = np.floor(t / step_dur).astype(np.int64)
    local_s = t - step_idx * step_dur
    pluck_env = np.exp(-local_s * 11.0) * np.clip(local_s / 0.008, 0.0, 1.0)
    arp_cyan = np.array([293.66, 329.63, 440.00, 523.25, 659.25, 523.25, 440.00, 329.63])
    arp_warm = np.array([293.66, 369.99, 440.00, 554.37, 659.25, 587.33, 440.00, 369.99])
    arp_f = np.where(is_direct > 0.45, arp_warm[step_idx % 8], arp_cyan[step_idx % 8])
    arp_raw = is_open * pluck_env * (
        0.090 * np.sin(twopi * arp_f * t)
        + 0.028 * np.sin(twopi * arp_f * 2.0 * t)
    )

    d1 = int(sr * 0.234)
    d2 = int(sr * 0.468)
    arp_l = arp_raw * 0.80
    arp_r = arp_raw * 0.70
    arp_l[d1:] += arp_raw[:-d1] * 0.32
    arp_r[d1:] += arp_raw[:-d1] * 0.44
    arp_l[d2:] += arp_raw[:-d2] * 0.20
    arp_r[d2:] += arp_raw[:-d2] * 0.14

    sfx = np.zeros(n, dtype=np.float64)
    for t_hit, amp, f0 in (
        (t_own, 0.18, 108.0),
        (t_direct, 0.22, 122.0),
        (t_build, 0.20, 114.0),
    ):
        dt = t - t_hit
        mask = (dt >= 0.0) & (dt < 1.6)
        dtm = dt[mask]
        f_drop = f0 * np.exp(-dtm * 3.8) + 38.0
        sfx[mask] += amp * np.exp(-dtm * 2.6) * np.sin(twopi * f_drop * dtm)

    out_l = (bass + pad_l + arp_l + sfx) * env_master * 0.56
    out_r = (bass + pad_r + arp_r + sfx) * env_master * 0.56

    interleaved = np.empty(n * 2, dtype=np.int16)
    interleaved[0::2] = np.clip(out_l * 32767.0, -32767, 32767).astype(np.int16)
    interleaved[1::2] = np.clip(out_r * 32767.0, -32767, 32767).astype(np.int16)

    with wave.open(str(out_wav), "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(interleaved.tobytes())


# ---------------------------------------------------------------------------
# Preview Contact Sheet Builder (1920x1080 2x2 labeled grid of all 4 chapters)
# ---------------------------------------------------------------------------
def build_contact_sheet(stills: list[tuple[dict, str]], out_png: Path) -> None:
    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, W, H)
    ctx = cairo.Context(surf)
    ctx.set_source_rgba(0.012, 0.018, 0.022, 1.0)
    ctx.paint()

    draw_text(
        ctx, "HANDCASH DEV GETTING STARTED  ·  4-CHAPTER STORYBOARD",
        W / 2.0, 22, size=22, color=WHITE, bold=True, mono=True, align="center", letter_spacing=3,
    )

    cols, rows = 2, 2
    pad_x, pad_y = 64.0, 68.0
    gap_x, gap_y = 36.0, 44.0
    cell_w = min((W - pad_x * 2 - gap_x) / cols, ((H - pad_y - 44.0 - gap_y) / rows - 26.0) * (16.0 / 9.0))
    cell_h = cell_w * (9.0 / 16.0)
    total_w = cols * cell_w + gap_x
    start_x = (W - total_w) / 2.0

    for i, (scene, still_p) in enumerate(stills[:4]):
        r, c = divmod(i, cols)
        x = start_x + c * (cell_w + gap_x)
        y = pad_y + r * (cell_h + gap_y + 22)
        img = cairo.ImageSurface.create_from_png(still_p)
        ctx.save()
        rounded_rect(ctx, x, y, cell_w, cell_h, 12)
        ctx.clip()
        ctx.translate(x, y)
        ctx.scale(cell_w / img.get_width(), cell_h / img.get_height())
        pat = cairo.SurfacePattern(img)
        pat.set_filter(cairo.FILTER_BEST)
        ctx.set_source(pat)
        ctx.paint()
        ctx.restore()

        accent_map = {"red": RED, "cyan": CYAN, "green": GREEN}
        ac = accent_map.get(scene.get("accentColor", "green"), GREEN)
        stroke_rounded(ctx, x, y, cell_w, cell_h, 12, with_alpha(ac, 0.55), lw=1.6)
        label = f"0{scene['index']} · {scene['title'].upper()} ({scene['start']:.1f}s – {scene['end']:.1f}s)"
        draw_text(ctx, label, x + 6, y + cell_h + 10, size=14, color=with_alpha(MUTED, 0.95), bold=True, mono=True)

    surf.write_to_png(str(out_png))


# ---------------------------------------------------------------------------
# Per-Scene Segment Worker & Orchestrator
# ---------------------------------------------------------------------------
def render_scene_segment(args: tuple[dict, float]) -> tuple[int, str, str]:
    scene, total_dur = args
    scene = dict(scene)
    scene["_totalDur"] = total_dur
    sid = scene["id"]
    idx = int(scene["index"])
    n_frames = int(scene["frames"])
    start_sec = float(scene.get("start", 0.0))
    dur = float(scene["duration"])

    still_fracs = {
        "silo-middleman": 0.82,
        "own-your-account": 0.86,
        "cut-out-middleman": 0.80,
        "build-direct": 0.82,
    }
    still_frame = min(n_frames - 1, int(n_frames * still_fracs.get(sid, 0.78)))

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
        sys.exit("Missing narration artifacts. Run: node scripts/narrate_handcash_dev_getting_started.mjs")

    manifest = json.loads(manifest_path.read_text())
    scenes = manifest["scenes"]
    total_dur = float(manifest.get("totalDuration", 88.70))

    if STILLS_DIR.exists():
        shutil.rmtree(STILLS_DIR)
    STILLS_DIR.mkdir(parents=True, exist_ok=True)
    if TMP_DIR.exists():
        shutil.rmtree(TMP_DIR)
    TMP_DIR.mkdir(parents=True, exist_ok=True)

    music_wav = KOKORO_DIR / "music.wav"
    print(f"Synthesizing 48 kHz stereo cinematic underscore ({total_dur:.2f}s)...")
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
    concat_list.write_text(NL.join(f"file '{Path(seg_p).name}'" for _, seg_p, _ in results) + NL)

    silent_mp4 = OUT_DIR / "handcash-dev-getting-started-silent.mp4"
    final_mp4 = OUT_DIR / "handcash-dev-getting-started.mp4"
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
        "[2:a]volume=0.32[mus];"
        "[mus][vo_sc]sidechaincompress=threshold=0.03:ratio=5:attack=15:release=280[mus_duck];"
        "[vo][mus_duck]amix=inputs=2:duration=longest:dropout_transition=0:normalize=0,alimiter=limit=0.95[aout]",
        "-map", "0:v:0", "-map", "[aout]",
        "-c:v", "copy", "-c:a", "aac", "-b:a", "192k", "-ar", "48000", "-ac", "2",
        "-shortest", "-movflags", "+faststart",
        str(final_mp4),
    ], check=True)

    scene_by_idx = {int(s["index"]): s for s in scenes}
    ordered_stills = [(scene_by_idx[idx], still_p) for idx, _, still_p in results]
    build_contact_sheet(ordered_stills, preview_png)
    shutil.rmtree(TMP_DIR, ignore_errors=True)

    print(f"Done -> {final_mp4} ({final_mp4.stat().st_size / 1e6:.2f} MB), contact sheet -> {preview_png.name}, and {len(scenes)} stills in {STILLS_DIR}")


if __name__ == "__main__":
    main()
