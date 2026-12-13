#!/usr/bin/env python3
"""Render the Protocol Stability Storytelling Short (1920x1080 @ 30fps).

4-chapter OLED documentary motion graphics film (no commercial bookends):
  1. When the Ground Moves  — Years of builder work shaken by overnight rule shifts
  2. The Walled Detours     — Closed insider control scattering builders into workarounds
  3. The Lesson of 1983     — TCP/IP freezing base rules so four decades of industries grew
  4. One Quiet Promise      — Locked Bitcoin BSV foundation & unobstructed builder horizon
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
OUT_DIR = ROOT / "docs" / "video" / "protocol-stability-promo"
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

# Deterministic bokeh depth particles: (x0, y0, r, vx, vy, phase, depth)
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


def ease_out_back(t: float) -> float:
    t = clamp(t)
    c1 = 1.25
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


def stroke_rounded(ctx: cairo.Context, x: float, y: float, w: float, h: float, r: float, color: tuple, lw: float = 1.6) -> None:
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
    fill_alpha: float = 0.84,
    border_alpha: float = 0.42,
    top_glow: float = 0.22,
) -> None:
    a = clamp(alpha)
    if a <= 0.01:
        return
    fill_rounded(ctx, x + 2, y + 8, w, h, r, (0.0, 0.0, 0.0, 0.42 * a))
    rounded_rect(ctx, x, y, w, h, r)
    g = cairo.LinearGradient(x, y, x, y + h)
    g.add_color_stop_rgba(0.0, 0.065 + accent[0] * 0.04, 0.082 + accent[1] * 0.04, 0.105 + accent[2] * 0.04, fill_alpha * a)
    g.add_color_stop_rgba(1.0, 0.025, 0.034, 0.046, min(0.95, fill_alpha + 0.08) * a)
    ctx.set_source(g)
    ctx.fill()
    if top_glow > 0:
        ctx.save()
        rounded_rect(ctx, x, y, w, h, r)
        ctx.clip()
        tg = cairo.LinearGradient(x, y, x, y + min(70, h * 0.45))
        tg.add_color_stop_rgba(0.0, accent[0], accent[1], accent[2], top_glow * a)
        tg.add_color_stop_rgba(1.0, accent[0], accent[1], accent[2], 0.0)
        ctx.set_source(tg)
        ctx.rectangle(x, y, w, min(70, h * 0.45))
        ctx.fill()
        ctx.restore()
    stroke_rounded(ctx, x, y, w, h, r, with_alpha(accent, border_alpha * a), lw=1.6)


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
    max_width: float | None = None,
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
    size: float = 16,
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
    fill_rounded(ctx, x, y, w, h, h / 2.0, (0.03 + accent[0] * 0.08, 0.04 + accent[1] * 0.08, 0.05 + accent[2] * 0.08, 0.88 * a))
    stroke_rounded(ctx, x, y, w, h, h / 2.0, with_alpha(accent, 0.62 * a), lw=1.4)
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
    ctx.set_source_rgba(color[0], color[1], color[2], 0.20 * a)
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
        aura = (0.04, 0.25, 0.15)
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
        ctx, kicker, W / 2.0, 58 + y_shift, size=15,
        color=with_alpha(accent, 0.88 * a), bold=True, mono=True, align="center", letter_spacing=3,
    )
    draw_text(ctx, headline_plain, W / 2.0, 96 + y_shift + 2, size=52, color=(0.0, 0.0, 0.0, 0.55 * a), bold=True, align="center")
    draw_text(ctx, headline_markup, W / 2.0, 96 + y_shift, size=52, color=with_alpha(WHITE, a), bold=True, align="center", markup=True)

    bar_w = 160.0 * (1.0 if instant_in else seg(t, 0.12, 0.65))
    if bar_w > 2:
        g = cairo.LinearGradient(W / 2.0 - bar_w, 0, W / 2.0 + bar_w, 0)
        g.add_color_stop_rgba(0.0, accent[0], accent[1], accent[2], 0.0)
        g.add_color_stop_rgba(0.5, accent[0], accent[1], accent[2], 0.62 * a)
        g.add_color_stop_rgba(1.0, accent[0], accent[1], accent[2], 0.0)
        ctx.set_source(g)
        ctx.rectangle(W / 2.0 - bar_w, 174 + y_shift, bar_w * 2, 2.0)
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
    draw_text(ctx, cap, W / 2.0, H - 82 + y_off + 2, size=36, color=(0.0, 0.0, 0.0, 0.72 * a), bold=True, align="center")
    draw_text(ctx, esc, W / 2.0, H - 82 + y_off, size=36, color=with_alpha(WHITE, a), bold=True, align="center", markup=True)


def draw_progress_hairline(ctx: cairo.Context, global_t: float, total_dur: float, accent: tuple) -> None:
    frac = clamp(global_t / max(0.01, total_dur))
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.07)
    ctx.rectangle(0, H - 4, W, 4)
    ctx.fill()
    ctx.set_source_rgba(accent[0], accent[1], accent[2], 0.85)
    ctx.rectangle(0, H - 4, W * frac, 4)
    ctx.fill()


# ---------------------------------------------------------------------------
# Chapter 1: When the Ground Moves — Years of Work Shaken by Rule Shifts
# ---------------------------------------------------------------------------
def render_shifting_rules(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="crimson")
    draw_scene_header(
        ctx, "WHEN THE GROUND MOVES",
        "What happens when the ground moves?",
        "What happens when " + span("the ground moves?", RED_HEX),
        RED, t, dur, instant_in=True,
    )

    env = 1.0 - lin_seg(t, dur - 0.24, dur)
    shift = smooth_seg(t, 3.0, 6.6)
    tremor = math.sin(gt * 13.0) * 2.0 * shift * (1.0 - 0.35 * smooth_seg(t, 8.2, 11.0))

    stack_cx = W / 2.0 + tremor * 1.4
    stack_y_base = 242
    tiers = [
        ("YEAR 3  ·  PRODUCTION COMPANY", "Real customers, live revenue &amp; daily operations", 0),
        ("YEAR 2  ·  PAYMENT &amp; APP LOGIC", "Settlement flows, contracts &amp; user accounts", 1),
        ("YEAR 1  ·  CORE ARCHITECTURE", "Code written directly against the base protocol", 2),
    ]
    stack_col = lerp_col(CYAN, RED, shift)
    for title, sub, idx in tiers:
        ty = stack_y_base + idx * 98
        tw, th = 760, 82
        tilt = (idx - 1) * 0.011 * shift + math.sin(gt * 3.0 + idx) * 0.007 * shift
        dx = math.sin(idx * 1.7 + 0.5) * 18.0 * shift
        ctx.save()
        ctx.translate(stack_cx + dx, ty + th / 2)
        ctx.rotate(tilt)
        draw_glass_card(
            ctx, -tw / 2, -th / 2, tw, th, 14, stack_col,
            alpha=env, fill_alpha=0.86, border_alpha=lerp(0.42, 0.76, shift),
        )
        led_c = lerp_col(GREEN, RED, shift)
        fill_rounded(ctx, -tw / 2 + 16, -20, 6, 40, 3, with_alpha(led_c, env))
        draw_text(ctx, title, -tw / 2 + 38, -24, size=18, color=with_alpha(WHITE, env), bold=True, mono=True, markup=True)
        draw_text(ctx, sub, -tw / 2 + 38, 4, size=16, color=with_alpha(MUTED, env), markup=True)
        if shift > 0.35:
            wa = seg(shift, 0.35, 0.75) * env
            st_txt = ("AT RISK", "REWRITE", "BROKEN")[idx]
            draw_pill(ctx, st_txt, tw / 2 - 84, 0, RED, alpha=wa, size=12, mono=True, pad_x=14, h=26)
        else:
            oa = (1.0 - lin_seg(shift, 0.15, 0.45)) * env
            draw_pill(ctx, "RUNNING", tw / 2 - 82, 0, GREEN, alpha=oa, size=12, mono=True, pad_x=14, h=26)
        ctx.restore()

    strut_xs = [-270, -90, 90, 270]
    for si, sx in enumerate(strut_xs):
        top_x = stack_cx + sx
        top_y = 532
        bot_x = W / 2.0 + sx + (sx * 0.28) * shift
        bot_y = 626 + (14 if si in (1, 2) else -6) * shift
        if shift < 0.45:
            draw_glow_line(ctx, top_x, top_y, bot_x, bot_y, lerp_col(CYAN, RED, shift * 2), env * 0.85, lw=2.4)
        else:
            mx = lerp(top_x, bot_x, 0.42)
            my = lerp(top_y, bot_y, 0.42)
            mx2 = lerp(top_x, bot_x, 0.62)
            my2 = lerp(top_y, bot_y, 0.62)
            draw_glow_line(ctx, top_x, top_y, mx, my, RED, env * 0.85, lw=2.4)
            draw_glow_line(ctx, mx2, my2, bot_x, bot_y, RED, env * 0.85, lw=2.4)
            spark_a = (0.45 + 0.55 * pulse(gt, 2.2, si * 0.31)) * env
            draw_packet_orb(ctx, (mx + mx2) / 2, (my + my2) / 2, 4.5, RED, spark_a)

    plates = [
        ("CONSENSUS", "HARD FORK", -465, -70, -0.092, 22),
        ("OPCODES", "RULE CHANGE", -155, -22, 0.062, 34),
        ("TX FORMAT", "REWRITE", 155, 26, -0.072, 18),
        ("BASE RULES", "OVERNIGHT SHIFT", 465, 74, 0.088, 28),
    ]
    for pi, (name, warn, base_dx, shear_dx, rot_max, drop_y) in enumerate(plates):
        px = W / 2.0 + base_dx + shear_dx * shift
        py = 694 + drop_y * shift + math.sin(gt * 2.1 + pi) * 3.0 * shift
        rot = rot_max * shift
        pw, ph = 286, 134
        ctx.save()
        ctx.translate(px, py)
        ctx.rotate(rot)
        draw_glass_card(ctx, -pw / 2, -ph / 2, pw, ph, 14, RED if shift > 0.25 else CYAN, alpha=env, fill_alpha=0.88, border_alpha=lerp(0.35, 0.82, shift))
        if shift > 0.15:
            sa = seg(shift, 0.15, 0.55) * env
            fill_rounded(ctx, -pw / 2 + 12, -ph / 2 + 10, pw - 24, 5, 2.5, with_alpha(RED, 0.85 * sa))
        draw_text(ctx, name, 0, -34, size=18, color=with_alpha(WHITE, env), bold=True, mono=True, align="center")
        if shift > 0.28:
            wa = seg(shift, 0.28, 0.68) * env
            draw_pill(ctx, warn, 0, 22, RED, alpha=wa, size=13, mono=True, pad_x=14, h=28)
        else:
            draw_text(ctx, "BASE LAYER", 0, 12, size=14, color=with_alpha(MUTED, env), mono=True, align="center")
        ctx.restore()

    if shift > 0.30:
        fa = seg(shift, 0.30, 0.75) * env
        for gap_x in (W / 2.0 - 310, W / 2.0, W / 2.0 + 310):
            ctx.save()
            ctx.new_path()
            ctx.move_to(gap_x - 8, 620)
            ctx.line_to(gap_x + 12, 666)
            ctx.line_to(gap_x - 10, 710)
            ctx.line_to(gap_x + 14, 760)
            ctx.line_to(gap_x - 4, 802)
            ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.28 * fa)
            ctx.set_line_width(9.0)
            ctx.stroke_preserve()
            ctx.set_source_rgba(1.0, 0.72, 0.68, 0.92 * fa)
            ctx.set_line_width(2.2)
            ctx.stroke()
            ctx.restore()

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 60.2), RED)


# ---------------------------------------------------------------------------
# Chapter 2: The Walled Detours — Insider Control Scattering Builders
# ---------------------------------------------------------------------------
def render_gatekeepers(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="crimson")
    draw_scene_header(
        ctx, "THE WALLED DETOURS",
        "When insiders steer the protocol.",
        "When insiders " + span("steer the protocol.", RED_HEX),
        RED, t, dur,
    )

    env = clamp(min(seg(t, 0.0, 0.32), 1.0 - lin_seg(t, dur - 0.24, dur)))
    ring_in = seg(t, 0.12, 0.95)
    frac_p = smooth_seg(t, 3.2, 8.2)

    gx, gy = 500.0, 540.0
    ring_r = 175.0

    rad = cairo.RadialGradient(gx, gy, 18, gx, gy, 290)
    rad.add_color_stop_rgba(0.0, RED[0], RED[1], RED[2], (0.28 + 0.08 * pulse(gt, 0.9)) * ring_in * env)
    rad.add_color_stop_rgba(1.0, RED[0], RED[1], RED[2], 0.0)
    ctx.set_source(rad)
    ctx.new_path()
    ctx.arc(gx, gy, 290, 0, 2 * math.pi)
    ctx.fill()

    sweep_ang = gt * 1.05
    ctx.save()
    ctx.new_path()
    ctx.move_to(gx, gy)
    ctx.arc(gx, gy, ring_r - 4, sweep_ang, sweep_ang + 0.65)
    ctx.close_path()
    ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.13 * ring_in * env)
    ctx.fill()
    ctx.restore()

    ctx.save()
    ctx.set_dash([8.0, 8.0])
    ctx.new_path()
    ctx.arc(gx, gy, ring_r + 34, 0, 2 * math.pi)
    ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.30 * ring_in * env)
    ctx.set_line_width(1.6)
    ctx.stroke()
    ctx.restore()

    ctx.new_path()
    ctx.arc(gx, gy, ring_r, 0, 2 * math.pi)
    ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.65 * ring_in * env)
    ctx.set_line_width(2.6)
    ctx.stroke()

    ctx.new_path()
    ctx.arc(gx, gy, 84, 0, 2 * math.pi)
    ctx.set_source_rgba(0.11, 0.03, 0.04, 0.92 * ring_in * env)
    ctx.fill_preserve()
    ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.88 * ring_in * env)
    ctx.set_line_width(2.4)
    ctx.stroke()
    draw_lock_icon(ctx, gx, gy - 18, 26, RED, ring_in * env)
    draw_text(ctx, "CLOSED ROOM", gx, gy + 18, size=14, color=with_alpha(WHITE, ring_in * env), bold=True, mono=True, align="center")
    draw_text(ctx, "INSIDER STEERING", gx, gy + 38, size=11, color=with_alpha(RED, 0.90 * ring_in * env), bold=True, mono=True, align="center")

    for k in range(5):
        ang = -math.pi / 2 + k * (2 * math.pi / 5) + gt * 0.20
        nx = gx + math.cos(ang) * ring_r
        ny = gy + math.sin(ang) * ring_r
        draw_glow_line(ctx, gx + math.cos(ang) * 86, gy + math.sin(ang) * 86, nx, ny, RED, 0.52 * ring_in * env, lw=1.8)
        ctx.new_path()
        ctx.arc(nx, ny, 22, 0, 2 * math.pi)
        ctx.set_source_rgba(0.14, 0.04, 0.05, 0.95 * ring_in * env)
        ctx.fill_preserve()
        ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.92 * ring_in * env)
        ctx.set_line_width(2.0)
        ctx.stroke()
        draw_text(ctx, f"G{k + 1}", nx, ny - 9, size=13, color=with_alpha(WHITE, ring_in * env), bold=True, mono=True, align="center")

    draw_text(ctx, "A SMALL CIRCLE DECIDING WHAT BELONGS", gx, gy + ring_r + 58, size=13, color=with_alpha(MUTED, 0.90 * ring_in * env), bold=True, mono=True, align="center")

    for bi, by_off in enumerate((-85, 0, 85)):
        sx, sy = 155.0, gy + by_off
        hit_x = gx - ring_r - 40
        hit_y = gy + by_off * 0.65
        draw_glow_line(ctx, sx, sy, hit_x, hit_y, AMBER, 0.45 * ring_in * env, lw=1.8, dashed=True)
        cycle = (gt * 0.72 + bi * 0.33) % 1.0
        if cycle < 0.55:
            u = cycle / 0.55
            px, py = lerp(sx, hit_x, u), lerp(sy, hit_y, u)
            draw_packet_orb(ctx, px, py, 4.0, AMBER, ring_in * env)
        else:
            u = (cycle - 0.55) / 0.45
            px, py = lerp(hit_x, hit_x - 42, u), lerp(hit_y, hit_y + (bi - 1) * 38, u)
            draw_packet_orb(ctx, px, py, 4.2, RED, (1.0 - u) * ring_in * env)
        ctx.new_path()
        ctx.arc(sx, sy, 8, 0, 2 * math.pi)
        ctx.set_source_rgba(AMBER[0], AMBER[1], AMBER[2], 0.85 * ring_in * env)
        ctx.fill()
    draw_text(ctx, "BUILDERS", 155, gy + 114, size=13, color=with_alpha(AMBER, 0.85 * ring_in * env), bold=True, mono=True, align="center")

    islands = [
        ("SIDE CHAINS", "Split liquidity &amp; scattered users", "DETOUR 01", 910, 290, RED),
        ("FRAGILE PATCHES", "Extra trust layers &amp; sequencers", "DETOUR 02", 1360, 290, AMBER),
        ("WRAPPED BRIDGES", "Custodial hops between networks", "DETOUR 03", 910, 558, RED),
        ("ENDLESS REWRITES", "Working around the base layer", "DETOUR 04", 1360, 558, AMBER),
    ]
    cw, ch = 395, 200
    for idx, (title, desc, tag, ix, iy, col) in enumerate(islands):
        ia = seg(t, 2.8 + idx * 0.85, 3.9 + idx * 0.85) * env
        if ia <= 0.01:
            continue
        drift_x = (1.0 - ia) * -42.0 + math.sin(gt * 0.9 + idx * 1.4) * 4.5 * frac_p
        drift_y = math.cos(gt * 0.8 + idx * 1.1) * 3.5 * frac_p
        x, y = ix + drift_x, iy + drift_y

        if idx in (0, 2):
            beam_sx = gx + ring_r + 18
            beam_sy = gy + (-55 if idx == 0 else 55)
            draw_glow_line(ctx, beam_sx, beam_sy, x - 6, y + ch / 2, RED, 0.40 * ia, lw=1.7, dashed=True)

        draw_glass_card(ctx, x, y, cw, ch, 16, col, alpha=ia, fill_alpha=0.86, border_alpha=0.52)
        fill_rounded(ctx, x + 22, y + 14, 90, 4, 2, with_alpha(col, 0.80 * ia))
        draw_text(ctx, tag, x + cw - 24, y + 22, size=12, color=with_alpha(col, 0.78 * ia), bold=True, mono=True, align="right")

        draw_text(ctx, title, x + 24, y + 64, size=21, color=with_alpha(WHITE, ia), bold=True, mono=True)
        draw_text(ctx, desc, x + 24, y + 102, size=16, color=with_alpha(MUTED, ia), max_width=cw - 48, markup=True)

        for mk in range(4):
            mx = x + 42 + mk * 38
            my = y + 166
            ctx.new_path()
            ctx.arc(mx, my, 5.0, 0, 2 * math.pi)
            ctx.set_source_rgba(col[0], col[1], col[2], 0.72 * ia)
            ctx.fill()
            if mk < 3:
                ctx.new_path()
                ctx.move_to(mx + 7, my)
                ctx.line_to(mx + 31, my)
                ctx.set_source_rgba(col[0], col[1], col[2], 0.30 * ia)
                ctx.set_line_width(1.4)
                ctx.stroke()

    if frac_p > 0.25:
        xa = seg(frac_p, 0.25, 0.75) * env
        for mx, my in ((1332, 390), (1332, 658), (1108, 524), (1558, 524)):
            ctx.new_path()
            ctx.arc(mx, my, 14, 0, 2 * math.pi)
            ctx.set_source_rgba(0.14, 0.03, 0.04, 0.92 * xa)
            ctx.fill_preserve()
            ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.80 * xa)
            ctx.set_line_width(1.5)
            ctx.stroke()
            ctx.new_path()
            ctx.move_to(mx - 5, my - 5); ctx.line_to(mx + 5, my + 5)
            ctx.move_to(mx + 5, my - 5); ctx.line_to(mx - 5, my + 5)
            ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.92 * xa)
            ctx.set_line_width(1.9)
            ctx.stroke()

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 60.2), RED)


# ---------------------------------------------------------------------------
# Beat 3: The TCP/IP Blueprint — Neutral Locked Slab & Rising Global Industries
# ---------------------------------------------------------------------------
def draw_industry_glyph(ctx: cairo.Context, kind: str, cx: float, cy: float, r: float, color: tuple, alpha: float) -> None:
    a = clamp(alpha)
    ctx.save()
    ctx.translate(cx, cy)
    ctx.set_source_rgba(color[0], color[1], color[2], 0.96 * a)
    ctx.set_line_width(2.2)
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    if kind == "web":
        ctx.new_path(); ctx.arc(0, 0, r, 0, 2 * math.pi); ctx.stroke()
        ctx.new_path(); ctx.move_to(-r, 0); ctx.line_to(r, 0); ctx.stroke()
        ctx.save(); ctx.scale(0.52, 1.0)
        ctx.new_path(); ctx.arc(0, 0, r, 0, 2 * math.pi); ctx.stroke()
        ctx.restore()
    elif kind == "cloud":
        for dy in (-r * 0.55, 0, r * 0.55):
            rounded_rect(ctx, -r * 0.95, dy - r * 0.22, r * 1.9, r * 0.44, 5)
            ctx.stroke()
    elif kind == "commerce":
        ctx.move_to(-r * 0.85, -r * 0.30); ctx.line_to(r * 0.85, -r * 0.30)
        ctx.move_to(r * 0.45, -r * 0.68); ctx.line_to(r * 0.85, -r * 0.30); ctx.line_to(r * 0.45, r * 0.08)
        ctx.move_to(r * 0.85, r * 0.34); ctx.line_to(-r * 0.85, r * 0.34)
        ctx.move_to(-r * 0.45, -r * 0.04); ctx.line_to(-r * 0.85, r * 0.34); ctx.line_to(-r * 0.45, r * 0.72)
        ctx.stroke()
    elif kind == "media":
        ctx.new_path(); ctx.arc(0, r * 0.15, r * 0.24, 0, 2 * math.pi); ctx.fill()
        for rr in (r * 0.58, r * 0.95):
            ctx.new_path(); ctx.arc(0, r * 0.15, rr, -math.pi * 0.80, -math.pi * 0.20); ctx.stroke()
    else:
        pts = [(0, -r * 0.82), (r * 0.80, r * 0.28), (-r * 0.80, r * 0.28), (0, r * 0.82)]
        for i in range(len(pts)):
            for j in range(i + 1, len(pts)):
                ctx.new_path(); ctx.move_to(*pts[i]); ctx.line_to(*pts[j]); ctx.stroke()
        for px, py in pts:
            ctx.new_path(); ctx.arc(px, py, 4.2, 0, 2 * math.pi); ctx.fill()
    ctx.restore()


def render_tcpip_blueprint(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="cyan")
    draw_scene_header(
        ctx, "THE LESSON OF 1983",
        "1983: The rules stopped moving.",
        "1983: " + span("The rules stopped moving.", CYAN_HEX),
        CYAN, t, dur,
    )

    env = clamp(min(seg(t, 0.0, 0.32), 1.0 - lin_seg(t, dur - 0.24, dur)))
    slab_in = seg(t, 0.12, 1.05)

    sx, sy, sw, sh = 160.0, 678.0 + (1.0 - slab_in) * 24.0, 1600.0, 144.0
    draw_glass_card(ctx, sx, sy, sw, sh, 18, CYAN, alpha=slab_in * env, fill_alpha=0.90, border_alpha=0.72, top_glow=0.30)
    fill_rounded(ctx, sx + 22, sy + 2, sw - 44, 4.5, 2.2, with_alpha(CYAN, 0.95 * slab_in * env))

    for rail_idx, ry in enumerate((sy + 48, sy + 72, sy + 96)):
        ctx.new_path()
        ctx.move_to(sx + 28, ry)
        ctx.line_to(sx + sw - 28, ry)
        ctx.set_source_rgba(CYAN[0], CYAN[1], CYAN[2], 0.13 * slab_in * env)
        ctx.set_line_width(1.2)
        ctx.stroke()
        direction = 1 if rail_idx % 2 == 0 else -1
        for pk in range(4):
            u = (gt * (0.24 + rail_idx * 0.05) + pk * 0.25 + rail_idx * 0.13) % 1.0
            if direction < 0:
                u = 1.0 - u
            px = lerp(sx + 42, sx + sw - 42, u)
            draw_packet_orb(ctx, px, ry, 3.8, CYAN, 0.85 * slab_in * env)

    draw_lock_icon(ctx, sx + 74, sy + 70, 26, CYAN, slab_in * env)
    draw_text(ctx, "TCP / IP  ·  1983  ·  FROZEN BASE PROTOCOL", W / 2.0, sy + 30, size=27, color=with_alpha(WHITE, slab_in * env), bold=True, mono=True, align="center", letter_spacing=3)
    draw_text(ctx, "SIMPLE PACKET RULES  ·  NEVER MOVED  ·  NO PERMISSION NEEDED", W / 2.0, sy + 88, size=15, color=with_alpha(CYAN, 0.92 * slab_in * env), bold=True, mono=True, align="center", letter_spacing=2)

    decades = [
        ("1990s", "THE OPEN WEB", "Browsers &amp; global publishing", "web", 345),
        ("2000s", "DIGITAL COMMERCE", "Borderless online markets", "commerce", 755),
        ("2010s", "CLOUD &amp; STREAMING", "Real-time video &amp; compute", "media", 1165),
        ("2020s", "OPEN AI &amp; APPS", "Permissionless software", "apps", 1575),
    ]
    tw, th = 345, 268
    tower_y = 330.0
    for idx, (era, title, sub, glyph, cx) in enumerate(decades):
        ta = seg(t, 2.2 + idx * 1.15, 3.5 + idx * 1.15) * env
        if ta <= 0.01:
            continue
        ty = tower_y + (1.0 - ta) * 52.0
        conduit_top = ty + th
        conduit_bot = sy
        draw_glow_line(ctx, cx, conduit_top, cx, conduit_bot, CYAN, 0.72 * ta, lw=2.8)
        u_up = (gt * 0.82 + idx * 0.23) % 1.0
        draw_packet_orb(ctx, cx, lerp(conduit_bot - 6, conduit_top + 6, u_up), 4.0, CYAN, ta)
        ctx.new_path()
        ctx.arc(cx, sy, 6.5, 0, 2 * math.pi)
        ctx.set_source_rgba(CYAN[0], CYAN[1], CYAN[2], 0.95 * ta)
        ctx.fill()

        draw_glass_card(ctx, cx - tw / 2, ty, tw, th, 16, CYAN, alpha=ta, fill_alpha=0.84, border_alpha=0.50, top_glow=0.22)
        draw_text(ctx, era, cx, ty + 20, size=14, color=with_alpha(CYAN, 0.90 * ta), bold=True, mono=True, align="center", letter_spacing=3)
        ctx.new_path()
        ctx.arc(cx, ty + 90, 34, 0, 2 * math.pi)
        ctx.set_source_rgba(CYAN[0], CYAN[1], CYAN[2], 0.12 * ta)
        ctx.fill_preserve()
        ctx.set_source_rgba(CYAN[0], CYAN[1], CYAN[2], 0.44 * ta)
        ctx.set_line_width(1.5)
        ctx.stroke()
        draw_industry_glyph(ctx, glyph, cx, ty + 90, 21, CYAN, ta)
        draw_text(ctx, title, cx, ty + 148, size=20, color=with_alpha(WHITE, ta), bold=True, mono=True, align="center", markup=True)
        draw_text(ctx, sub, cx, ty + 188, size=16, color=with_alpha(MUTED, ta), align="center", max_width=tw - 40, markup=True)

    arc_a = seg(t, 7.2, 8.8) * env
    if arc_a > 0.02:
        pairs = [(0, 1), (1, 2), (2, 3), (0, 3)]
        for pi, (i1, i2) in enumerate(pairs):
            x1 = decades[i1][4]
            x2 = decades[i2][4]
            y_base = tower_y - 4
            h_arc = 44 + (i2 - i1) * 18
            ctx.save()
            ctx.new_path()
            ctx.move_to(x1, y_base)
            ctx.curve_to(x1, y_base - h_arc, x2, y_base - h_arc, x2, y_base)
            ctx.set_source_rgba(CYAN[0], CYAN[1], CYAN[2], 0.34 * arc_a)
            ctx.set_line_width(2.0)
            ctx.stroke()
            u = (gt * 0.42 + pi * 0.27) % 1.0
            mt = 1.0 - u
            bx = mt**3 * x1 + 3 * mt**2 * u * x1 + 3 * mt * u**2 * x2 + u**3 * x2
            by = mt**3 * y_base + 3 * mt**2 * u * (y_base - h_arc) + 3 * mt * u**2 * (y_base - h_arc) + u**3 * y_base
            draw_packet_orb(ctx, bx, by, 3.6, CYAN, 0.85 * arc_a)
            ctx.restore()

    perm_a = seg(t, 8.4, 9.8) * env
    draw_text(
        ctx, "BUILT WITHOUT ASKING THE CREATORS FOR PERMISSION",
        W / 2.0, 214, size=15, color=with_alpha(CYAN, 0.90 * perm_a),
        bold=True, mono=True, align="center", letter_spacing=2,
    )

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 60.2), CYAN)


# ---------------------------------------------------------------------------
# Chapter 4: One Quiet Promise — Locked Bitcoin BSV Foundation & Open Horizon
# ---------------------------------------------------------------------------
def render_bedrock_ending(ctx: cairo.Context, scene: dict, t: float, dur: float, gt: float) -> None:
    draw_atmosphere(ctx, gt, palette="emerald")
    draw_scene_header(
        ctx, "LOCKED BITCOIN PROTOCOL  ·  BSV",
        "One quiet promise.",
        "One " + span("quiet promise.", GREEN_HEX),
        GREEN, t, dur, hold_end=True,
    )

    env = seg(t, 0.0, 0.32)

    lx, lw = 135.0, 520.0
    left_in = seg(t, 0.8, 1.8) * env
    draw_text(ctx, "WHAT IT WON'T HAND YOU", lx + 8, 240, size=14, color=with_alpha(MUTED, 0.88 * left_in), bold=True, mono=True, letter_spacing=2)

    myths = [
        ("Guaranteed Customers", "No protocol builds demand for you.", 1.6, 4.4),
        ("Hype Cycles", "Noise fades; real utility lasts.", 2.4, 5.2),
        ("Shortcuts", "Lasting companies are earned.", 3.2, 6.0),
    ]
    for idx, (m_title, m_sub, t_in, t_strike) in enumerate(myths):
        ma = seg(t, t_in, t_in + 0.7) * env
        strike = smooth_seg(t, t_strike, t_strike + 0.65)
        if ma <= 0.01:
            continue
        cy = 282.0 + idx * 176.0
        ch = 150.0
        card_dim = lerp(1.0, 0.44, strike)
        draw_glass_card(ctx, lx, cy, lw, ch, 16, RED if strike > 0.3 else MUTED, alpha=ma * card_dim, fill_alpha=0.80, border_alpha=0.34, top_glow=0.06)
        icx, icy = lx + 46, cy + ch / 2
        ctx.new_path(); ctx.arc(icx, icy, 19, 0, 2 * math.pi)
        ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.14 * ma * lerp(0.5, 1.0, strike)); ctx.fill_preserve()
        ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.68 * ma * card_dim); ctx.set_line_width(1.6); ctx.stroke()
        ctx.new_path()
        ctx.move_to(icx - 6, icy - 6); ctx.line_to(icx + 6, icy + 6)
        ctx.move_to(icx + 6, icy - 6); ctx.line_to(icx - 6, icy + 6)
        ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.88 * ma * card_dim); ctx.set_line_width(2.0); ctx.stroke()

        tw_title, th_title = draw_text(ctx, m_title, lx + 86, cy + 38, size=24, color=with_alpha(WHITE, ma * card_dim), bold=True)
        draw_text(ctx, m_sub, lx + 86, cy + 80, size=16, color=with_alpha(MUTED, ma * card_dim))

        if strike > 0.02:
            sw_line = (tw_title + 8.0) * strike
            sy_line = cy + 38 + th_title * 0.54
            ctx.new_path()
            ctx.move_to(lx + 82, sy_line)
            ctx.line_to(lx + 82 + sw_line, sy_line)
            ctx.set_source_rgba(RED[0], RED[1], RED[2], 0.80 * ma)
            ctx.set_line_width(2.5)
            ctx.stroke()

    rx, ry, rw, rh = 705.0, 240.0, 1080.0, 586.0
    right_in = seg(t, 0.35, 1.45) * env
    if right_in > 0.01:
        draw_glass_card(ctx, rx, ry, rw, rh, 22, GREEN, alpha=right_in, fill_alpha=0.88, border_alpha=0.66, top_glow=0.26)

        ctx.save()
        rounded_rect(ctx, rx + 2, ry + 2, rw - 4, rh - 4, 20)
        ctx.clip()

        slab_h = 84.0
        slab_y = ry + rh - slab_h
        hy = ry + 305.0
        vx, vy = rx + rw * 0.54, hy
        hrad = cairo.RadialGradient(vx, vy, 12, vx, vy, 460)
        hrad.add_color_stop_rgba(0.0, GREEN[0], GREEN[1], GREEN[2], 0.26 * right_in)
        hrad.add_color_stop_rgba(0.5, GREEN[0], GREEN[1], GREEN[2], 0.07 * right_in)
        hrad.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0)
        ctx.set_source(hrad)
        ctx.rectangle(rx, ry, rw, rh)
        ctx.fill()

        ctx.set_line_width(1.4)
        for i in range(-8, 9):
            bx = vx + i * 115.0
            ctx.new_path()
            ctx.move_to(vx, vy)
            ctx.line_to(bx, slab_y)
            ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], (0.26 if abs(i) <= 2 else 0.12) * right_in)
            ctx.stroke()

        for k in range(9):
            u = ((k / 9.0) + gt * 0.24) % 1.0
            yy = hy + (u ** 2.10) * (slab_y - hy)
            ctx.new_path()
            ctx.move_to(rx, yy)
            ctx.line_to(rx + rw, yy)
            ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], (0.06 + 0.22 * u) * right_in)
            ctx.set_line_width(1.0 + u * 1.1)
            ctx.stroke()

        draw_glow_line(ctx, rx + 24, hy, rx + rw - 24, hy, GREEN, 0.60 * right_in, lw=1.6)

        # Locked Bitcoin BSV foundation strip along the base of the horizon
        ctx.set_source_rgba(0.02, 0.08, 0.05, 0.94 * right_in)
        ctx.rectangle(rx, slab_y, rw, slab_h)
        ctx.fill()
        fill_rounded(ctx, rx + 18, slab_y, rw - 36, 3.0, 1.5, with_alpha(GREEN, 0.90 * right_in))
        for pk in range(4):
            u = (gt * 0.26 + pk * 0.25) % 1.0
            draw_packet_orb(ctx, lerp(rx + 80, rx + rw - 40, u), slab_y + slab_h * 0.52, 3.2, GREEN, 0.72 * right_in)
        draw_lock_icon(ctx, rx + 56, slab_y + slab_h * 0.50, 22, GREEN, right_in)
        draw_text(
            ctx, "BITCOIN BSV  ·  FIXED RULES  ·  OPEN SCALE",
            rx + rw * 0.44, slab_y + 28, size=18, color=with_alpha(WHITE, 0.95 * right_in),
            bold=True, mono=True, align="center", letter_spacing=2,
        )

        curve_p = smooth_seg(t, 6.4, 11.4)
        if curve_p > 0.02:
            pts = []
            steps = 48
            x0, y0 = rx + 92, slab_y - 34
            x1, y1 = rx + rw - 110, ry + 230
            for s in range(steps + 1):
                u = (s / steps) * curve_p
                px = lerp(x0, x1, u)
                py = lerp(y0, y1, u ** 0.72) - math.sin(u * math.pi) * 24.0
                pts.append((px, py))
            ctx.new_path(); ctx.move_to(*pts[0])
            for p in pts[1:]: ctx.line_to(*p)
            ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.24 * right_in)
            ctx.set_line_width(12.0); ctx.set_line_cap(cairo.LINE_CAP_ROUND); ctx.stroke()
            ctx.new_path(); ctx.move_to(*pts[0])
            for p in pts[1:]: ctx.line_to(*p)
            ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.96 * right_in)
            ctx.set_line_width(3.6); ctx.stroke()
            draw_packet_orb(ctx, pts[-1][0], pts[-1][1], 6.5, GREEN, right_in)

            milestones = [
                (0.18, "YOUR CODE"),
                (0.55, "YOUR PRODUCT"),
                (0.90, "YEARS AHEAD"),
            ]
            for mu, mlabel in milestones:
                if curve_p >= mu:
                    ma = seg(curve_p, mu, min(1.0, mu + 0.14)) * right_in
                    mx = lerp(x0, x1, mu)
                    my = lerp(y0, y1, mu ** 0.72) - math.sin(mu * math.pi) * 24.0
                    ctx.new_path(); ctx.arc(mx, my, 7.5, 0, 2 * math.pi)
                    ctx.set_source_rgba(0.02, 0.08, 0.05, 0.96 * ma); ctx.fill_preserve()
                    ctx.set_source_rgba(GREEN[0], GREEN[1], GREEN[2], 0.98 * ma); ctx.set_line_width(2.2); ctx.stroke()
                    draw_pill(ctx, mlabel, mx, my + 34, GREEN, alpha=ma, size=13, mono=True, pad_x=14, h=26)

        ctx.restore()

        quote_a = seg(t, 6.2, 7.6) * right_in
        draw_text(ctx, "The foundation stays still,", rx + rw / 2, ry + 54, size=36, color=with_alpha(WHITE, quote_a), bold=True, align="center")
        draw_text(ctx, "and the platform never gets in your way.", rx + rw / 2, ry + 104, size=36, color=with_alpha(GREEN, quote_a), bold=True, align="center")

        rest_a = seg(t, 12.6, 14.0) * right_in
        if rest_a > 0.01:
            draw_pill(ctx, "THE REST IS UP TO YOU.", rx + rw - 178, ry + rh - 42, GREEN, alpha=0.96 * rest_a, size=14, mono=True, pad_x=18, h=32)

    draw_progress_hairline(ctx, gt, scene.get("_totalDur", 60.2), GREEN)


SCENE_RENDERERS = {
    "shifting-rules": render_shifting_rules,
    "gatekeepers": render_gatekeepers,
    "tcpip-blueprint": render_tcpip_blueprint,
    "bedrock-ending": render_bedrock_ending,
}


# ---------------------------------------------------------------------------
# Original 48 kHz Stereo Procedural Underscore (Documentary Arc)
# ---------------------------------------------------------------------------
def synthesize_soundtrack(out_wav: Path, total_sec: float, scenes: list[dict]) -> None:
    sr = 48000
    n = int(math.ceil(total_sec * sr))
    t = np.arange(n, dtype=np.float64) / sr
    twopi = 2.0 * math.pi

    t_gate = float(scenes[1]["start"]) if len(scenes) > 1 else 11.3
    t_tcpip = float(scenes[2]["start"]) if len(scenes) > 2 else 26.0
    t_bedrock = float(scenes[3]["start"]) if len(scenes) > 3 else 42.7

    env_master = np.clip(t / 0.25, 0.0, 1.0) * np.clip((total_sec - t) / 0.75, 0.0, 1.0)
    is_open = np.clip((t - t_tcpip) / 1.6, 0.0, 1.0)
    is_bedrock = np.clip((t - t_bedrock) / 1.8, 0.0, 1.0)

    bpm = 92.0
    step_dur = 60.0 / bpm / 2.0
    bar_dur = step_dur * 8.0
    bar_idx = (np.floor(t / bar_dur).astype(np.int64)) % 4

    roots_open = np.array([73.42, 58.27, 65.41, 55.00])
    root_freq = np.where(t < t_tcpip, 73.42, roots_open[bar_idx])
    phase_bass = np.cumsum(twopi * root_freq / sr)
    bass_breath = 0.72 + 0.28 * np.sin(twopi * 0.20 * t)
    bass = (
        0.20 * np.sin(phase_bass)
        + 0.08 * np.sin(phase_bass * 0.5)
        + 0.05 * np.sin(phase_bass * 2.0)
    ) * bass_breath

    third_freq = 174.61 + (185.00 - 174.61) * is_bedrock
    phase_third = np.cumsum(twopi * third_freq / sr)
    tension = np.clip(1.0 - (t - t_tcpip) / 1.2, 0.0, 1.0)
    pad_l = (
        0.082 * np.sin(twopi * 146.83 * t)
        + 0.068 * np.sin(twopi * 220.00 * t + 0.4)
        + 0.058 * np.sin(phase_third + 0.9)
        + 0.036 * tension * np.sin(twopi * 155.56 * t + 0.2)
        + 0.052 * is_open * np.sin(twopi * 329.63 * t + 0.6)
        + 0.040 * is_bedrock * np.sin(twopi * 293.66 * t)
    )
    pad_r = (
        0.082 * np.sin(twopi * 147.15 * t + 0.7)
        + 0.068 * np.sin(twopi * 219.65 * t + 1.2)
        + 0.058 * np.sin(phase_third + 0.1)
        + 0.036 * tension * np.sin(twopi * 155.88 * t + 1.1)
        + 0.052 * is_open * np.sin(twopi * 330.05 * t + 1.4)
        + 0.040 * is_bedrock * np.sin(twopi * 294.02 * t + 0.8)
    )

    step_idx = np.floor(t / step_dur).astype(np.int64)
    local_s = t - step_idx * step_dur
    pluck_env = np.exp(-local_s * 11.0) * np.clip(local_s / 0.008, 0.0, 1.0)
    arp_cyan = np.array([293.66, 329.63, 440.00, 523.25, 659.25, 523.25, 440.00, 329.63])
    arp_warm = np.array([293.66, 369.99, 440.00, 554.37, 659.25, 587.33, 440.00, 369.99])
    arp_f = np.where(is_bedrock > 0.45, arp_warm[step_idx % 8], arp_cyan[step_idx % 8])
    arp_raw = is_open * pluck_env * (
        0.095 * np.sin(twopi * arp_f * t)
        + 0.030 * np.sin(twopi * arp_f * 2.0 * t)
    )

    d1 = int(sr * 0.244)
    d2 = int(sr * 0.488)
    arp_l = arp_raw * 0.80
    arp_r = arp_raw * 0.70
    arp_l[d1:] += arp_raw[:-d1] * 0.32
    arp_r[d1:] += arp_raw[:-d1] * 0.44
    arp_l[d2:] += arp_raw[:-d2] * 0.20
    arp_r[d2:] += arp_raw[:-d2] * 0.14

    sfx = np.zeros(n, dtype=np.float64)
    for t_hit, amp, f0 in (
        (t_gate, 0.14, 92.0),
        (t_tcpip, 0.22, 118.0),
        (t_bedrock, 0.22, 110.0),
    ):
        dt = t - t_hit
        mask = (dt >= 0.0) & (dt < 1.6)
        dtm = dt[mask]
        f_drop = f0 * np.exp(-dtm * 3.8) + 38.0
        sfx[mask] += amp * np.exp(-dtm * 2.6) * np.sin(twopi * f_drop * dtm)

    out_l = (bass + pad_l + arp_l + sfx) * env_master * 0.58
    out_r = (bass + pad_r + arp_r + sfx) * env_master * 0.58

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
        ctx, "WHEN THE GROUND STAYS STILL  ·  4-CHAPTER STORYBOARD",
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
        "shifting-rules": 0.72,
        "gatekeepers": 0.70,
        "tcpip-blueprint": 0.76,
        "bedrock-ending": 0.88,
    }
    still_frame = min(n_frames - 1, int(n_frames * still_fracs.get(sid, 0.65)))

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
        sys.exit("Missing narration artifacts. Run: node scripts/narrate_protocol_stability_promo.mjs")

    manifest = json.loads(manifest_path.read_text())
    scenes = manifest["scenes"]
    total_dur = float(manifest.get("totalDuration", 76.83))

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

    silent_mp4 = OUT_DIR / "protocol-stability-promo-silent.mp4"
    final_mp4 = OUT_DIR / "protocol-stability-promo.mp4"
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
