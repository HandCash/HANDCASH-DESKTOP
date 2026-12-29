//! Native CSS value projection. Unsupported properties leave the computed style unchanged.
use crate::style::*;
use std::collections::HashMap;

/// Logical-pixel edge insets (top, right, bottom, left).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InsetEdges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl InsetEdges {
    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    pub const fn zero() -> Self {
        Self::new(0.0, 0.0, 0.0, 0.0)
    }

    /// Clamp non-finite and negative edge values to `0.0`.
    pub fn sanitized(self) -> Self {
        let clean = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
        Self {
            top: clean(self.top),
            right: clean(self.right),
            bottom: clean(self.bottom),
            left: clean(self.left),
        }
    }

    pub fn is_zero(self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
}

/// Live platform viewport insets projected into CSS `env(safe-area-inset-*)` and
/// `env(keyboard-inset-*)` and used for focused-input scroll-into-view.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewportInsets {
    pub safe_area: InsetEdges,
    pub keyboard: InsetEdges,
}

impl ViewportInsets {
    pub const fn new(safe_area: InsetEdges, keyboard: InsetEdges) -> Self {
        Self { safe_area, keyboard }
    }

    pub const fn with_safe_area(mut self, safe_area: InsetEdges) -> Self {
        self.safe_area = safe_area;
        self
    }

    pub const fn with_keyboard(mut self, keyboard: InsetEdges) -> Self {
        self.keyboard = keyboard;
        self
    }

    pub fn sanitized(self) -> Self {
        Self {
            safe_area: self.safe_area.sanitized(),
            keyboard: self.keyboard.sanitized(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
    pub width: f32,
    pub height: f32,
    pub reduced_motion: bool,
    pub hover: bool,
    pub insets: ViewportInsets,
}
impl Default for Environment {
    fn default() -> Self {
        Self {
            width: 1280.,
            height: 800.,
            reduced_motion: false,
            hover: !cfg!(any(target_os = "android", target_os = "ios")),
            insets: ViewportInsets::default(),
        }
    }
}

/// Split only outside strings and parentheses.
pub fn split(raw: &str, delimiter: char) -> Vec<&str> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut escaped = false;
    let mut start = 0;
    let mut result = Vec::new();
    for (i, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }
        if ch == '(' {
            depth += 1;
        }
        if ch == ')' {
            depth = depth.saturating_sub(1);
        }
        if depth == 0 && (ch == delimiter || delimiter == ' ' && ch.is_whitespace()) {
            if i > start {
                result.push(raw[start..i].trim());
            }
            start = i + ch.len_utf8();
        }
    }
    if start < raw.len() {
        result.push(raw[start..].trim());
    }
    result
}

pub fn variables(raw: &str, vars: &HashMap<String, String>) -> Option<String> {
    fn resolve(
        raw: &str,
        vars: &HashMap<String, String>,
        stack: &mut Vec<String>,
        depth: usize,
    ) -> Option<String> {
        if depth > 64 {
            return None;
        }
        let mut result = String::new();
        let mut rest = raw;
        while let Some(i) = rest.find("var(") {
            result.push_str(&rest[..i]);
            let tail = &rest[i + 4..];
            let mut nesting = 1usize;
            let mut end = None;
            for (j, ch) in tail.char_indices() {
                if ch == '(' {
                    nesting += 1;
                }
                if ch == ')' {
                    nesting -= 1;
                    if nesting == 0 {
                        end = Some(j);
                        break;
                    }
                }
            }
            let end = end?;
            let args = split(&tail[..end], ',');
            let name = *args.first()?;
            let replacement = if stack.iter().any(|s| s == name) {
                None
            } else {
                vars.get(name).and_then(|v| {
                    stack.push(name.to_owned());
                    let out = resolve(v, vars, stack, depth + 1);
                    stack.pop();
                    out
                })
            };
            result.push_str(
                &replacement
                    .or_else(|| args.get(1).and_then(|v| resolve(v, vars, stack, depth + 1)))?,
            );
            rest = &tail[end + 1..];
        }
        result.push_str(rest);
        Some(result)
    }
    resolve(raw, vars, &mut vec![], 0)
}

pub fn length(raw: &str, env: Environment, font: f32) -> Option<Length> {
    let s = raw.trim();
    if matches!(
        s,
        "auto" | "none" | "max-content" | "min-content" | "fit-content"
    ) {
        return Some(Length::Auto);
    }
    if let Some(v) = s.strip_suffix('%') {
        if !v.contains('(') {
            return v.trim().parse().ok().map(Length::Percent);
        }
    }
    if s.contains('(') {
        let mut parser = MathParser::new(s, env, font);
        let val = parser.parse_expr()?;
        parser.skip_ws();
        if parser.pos == s.len() && val.px.is_finite() && val.pct.is_finite() {
            return Some(if val.pct.abs() < 1e-6 {
                Length::Px(val.px)
            } else if val.px.abs() < 1e-6 {
                Length::Percent(val.pct)
            } else {
                Length::Calc {
                    percent: val.pct,
                    px: val.px,
                }
            });
        }
        return None;
    }
    scalar(s, env, font).map(Length::Px)
}
/// Splits `min()`/`max()`/`clamp()` holding one percentage into that percentage
/// (resolved by layout against the containing block) plus pixel min/max bounds.
fn percent_bounds(raw: &str, env: Environment, font: f32) -> Option<(Length, Option<f32>, Option<f32>)> {
    let (function, args) = raw.trim().split_once('(')?;
    let args = split(args.strip_suffix(')')?, ',');
    let pct = args.iter().position(|a| a.trim().ends_with('%'))?;
    let p = args[pct].trim().strip_suffix('%')?.trim().parse::<f32>().ok()?;
    let mut others = Vec::new();
    for (i, a) in args.iter().enumerate() {
        if i != pct {
            others.push(scalar(a, env, font)?);
        }
    }
    let main = Length::Percent(p);
    match function.trim() {
        "min" => Some((main, None, others.into_iter().reduce(f32::min))),
        "max" => Some((main, others.into_iter().reduce(f32::max), None)),
        "clamp" if args.len() == 3 && pct == 1 => Some((main, Some(others[0]), Some(others[1]))),
        _ => None,
    }
}

/// min-*/max-* hold one length: a percentage mixed with pixels in min()/max()/clamp()
/// keeps the pixel bound (a containing-block percentage cannot be combined there).
fn bound_len(raw: &str, env: Environment, font: f32) -> Option<Length> {
    match percent_bounds(raw, env, font) {
        Some((main, lo, hi)) => Some(hi.or(lo).map_or(main, Length::Px)),
        None => length(raw, env, font),
    }
}

#[derive(Clone, Copy)]
struct CalcVal {
    pct: f32,
    px: f32,
}

impl CalcVal {
    fn px(v: f32) -> Self {
        Self { pct: 0.0, px: v }
    }
    fn pct(v: f32) -> Self {
        Self { pct: v, px: 0.0 }
    }
    fn collapse(self, env: Environment) -> f32 {
        self.pct * env.width / 100.0 + self.px
    }
}

struct MathParser<'a> {
    src: &'a str,
    pos: usize,
    env: Environment,
    font: f32,
}

impl<'a> MathParser<'a> {
    fn new(src: &'a str, env: Environment, font: f32) -> Self {
        Self { src, pos: 0, env, font }
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn parse_expr(&mut self) -> Option<CalcVal> {
        let mut left = self.parse_term()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    let right = self.parse_term()?;
                    left.pct += right.pct;
                    left.px += right.px;
                }
                Some('-') => {
                    self.pos += 1;
                    let right = self.parse_term()?;
                    left.pct -= right.pct;
                    left.px -= right.px;
                }
                _ => break,
            }
        }
        Some(left)
    }

    fn parse_term(&mut self) -> Option<CalcVal> {
        let mut left = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    let right = self.parse_unary()?;
                    if right.pct.abs() < 1e-6 {
                        left.pct *= right.px;
                        left.px *= right.px;
                    } else if left.pct.abs() < 1e-6 {
                        left = CalcVal {
                            pct: right.pct * left.px,
                            px: right.px * left.px,
                        };
                    } else {
                        left = CalcVal::px(left.collapse(self.env) * right.collapse(self.env));
                    }
                }
                Some('/') => {
                    self.pos += 1;
                    let right = self.parse_unary()?;
                    let denom = if right.pct.abs() < 1e-6 {
                        right.px
                    } else {
                        right.collapse(self.env)
                    };
                    if denom == 0.0 {
                        return None;
                    }
                    left.pct /= denom;
                    left.px /= denom;
                }
                _ => break,
            }
        }
        Some(left)
    }

    fn parse_unary(&mut self) -> Option<CalcVal> {
        self.skip_ws();
        match self.peek() {
            Some('+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some('-') => {
                self.pos += 1;
                self.parse_unary().map(|v| CalcVal {
                    pct: -v.pct,
                    px: -v.px,
                })
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<CalcVal> {
        self.skip_ws();
        if self.peek() == Some('(') {
            self.pos += 1;
            let val = self.parse_expr()?;
            self.skip_ws();
            if self.peek() != Some(')') {
                return None;
            }
            self.pos += 1;
            return Some(val);
        }
        let rest = &self.src[self.pos..];
        if let Some(after_env) = rest.strip_prefix("env(") {
            let _ = after_env;
            self.pos += 4;
            self.skip_ws();
            let name_start = self.pos;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let env_name = &self.src[name_start..self.pos];
            if env_name.is_empty() {
                return None;
            }
            self.skip_ws();
            let fallback = if self.peek() == Some(',') {
                self.pos += 1;
                Some(self.parse_expr()?)
            } else {
                None
            };
            self.skip_ws();
            if self.peek() != Some(')') {
                return None;
            }
            self.pos += 1;
            let resolved = match env_name {
                "safe-area-inset-top" => Some(self.env.insets.safe_area.top),
                "safe-area-inset-right" => Some(self.env.insets.safe_area.right),
                "safe-area-inset-bottom" => Some(self.env.insets.safe_area.bottom),
                "safe-area-inset-left" => Some(self.env.insets.safe_area.left),
                "keyboard-inset-top" => Some(self.env.insets.keyboard.top),
                "keyboard-inset-right" => Some(self.env.insets.keyboard.right),
                "keyboard-inset-bottom" => Some(self.env.insets.keyboard.bottom),
                "keyboard-inset-left" => Some(self.env.insets.keyboard.left),
                "titlebar-area-x" | "titlebar-area-y" => Some(0.0),
                _ => None,
            };
            return Some(match resolved {
                Some(px) => CalcVal::px(if px.is_finite() && px > 0.0 { px } else { 0.0 }),
                None => fallback.unwrap_or_else(|| CalcVal::px(0.0)),
            });
        }
        for func in ["calc", "min", "max", "clamp"] {
            if let Some(after_name) = rest.strip_prefix(func) {
                if after_name.starts_with('(') {
                    self.pos += func.len() + 1;
                    let mut args = Vec::new();
                    loop {
                        args.push(self.parse_expr()?);
                        self.skip_ws();
                        match self.peek() {
                            Some(',') => {
                                self.pos += 1;
                            }
                            Some(')') => {
                                self.pos += 1;
                                break;
                            }
                            _ => return None,
                        }
                    }
                    return match func {
                        "calc" if args.len() == 1 => Some(args[0]),
                        "min" => args
                            .into_iter()
                            .map(|a| a.collapse(self.env))
                            .reduce(f32::min)
                            .map(CalcVal::px),
                        "max" => args
                            .into_iter()
                            .map(|a| a.collapse(self.env))
                            .reduce(f32::max)
                            .map(CalcVal::px),
                        "clamp" if args.len() == 3 => {
                            let a = args[0].collapse(self.env);
                            let b = args[1].collapse(self.env);
                            let c = args[2].collapse(self.env);
                            Some(CalcVal::px(b.max(a).min(c)))
                        }
                        _ => None,
                    };
                }
            }
        }
        // Parse numeric literal + optional CSS unit.
        let start = self.pos;
        let mut saw_digit = false;
        let mut saw_dot = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                saw_digit = true;
                self.pos += 1;
            } else if ch == '.' && !saw_dot {
                saw_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if !saw_digit {
            return None;
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let exp_start = self.pos;
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    exp_digits = true;
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !exp_digits {
                self.pos = exp_start;
            }
        }
        let num: f32 = self.src[start..self.pos].parse().ok()?;
        let unit_start = self.pos;
        if self.peek() == Some('%') {
            self.pos += 1;
        } else {
            while let Some(ch) = self.peek() {
                if ch.is_ascii_alphabetic() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let unit = &self.src[unit_start..self.pos];
        if unit == "%" {
            return Some(CalcVal::pct(num));
        }
        let factor = match unit {
            "" | "px" => 1.0,
            "rem" => 16.0,
            "dvh" | "svh" | "vh" => self.env.height / 100.0,
            "vw" => self.env.width / 100.0,
            "em" => self.font,
            // Advance of "0" in typical UI sans fonts (browsers measure the font).
            "ch" => self.font * 0.6,
            _ => return None,
        };
        Some(CalcVal::px(num * factor))
    }
}

pub fn scalar(raw: &str, env: Environment, font: f32) -> Option<f32> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Fast path for plain unit/number literals without math functions.
    if !s.contains('(') {
        for (unit, factor) in [
            ("rem", 16.),
            ("dvh", env.height / 100.),
            ("svh", env.height / 100.),
            ("vw", env.width / 100.),
            ("vh", env.height / 100.),
            ("em", font),
            ("ch", font * 0.6),
            ("px", 1.),
        ] {
            if let Some(v) = s.strip_suffix(unit) {
                return v.trim().parse::<f32>().ok().map(|n| n * factor);
            }
        }
        if let Some(v) = s.strip_suffix('%') {
            return v.trim().parse::<f32>().ok().map(|n| n * env.width / 100.);
        }
        return s.parse().ok();
    }
    let mut parser = MathParser::new(s, env, font);
    let val = parser.parse_expr()?;
    parser.skip_ws();
    let collapsed = val.collapse(env);
    if parser.pos == s.len() && collapsed.is_finite() {
        Some(collapsed)
    } else {
        None
    }
}

pub fn color(raw: &str, current: Color) -> Option<Color> {
    let s = raw.trim().to_ascii_lowercase();
    // Validate ASCII before slicing hexadecimal components (malformed Unicode must not panic).
    if s.starts_with('#') && s.is_ascii() {
        let h = &s[1..];
        if h.len() == 4 {
            return Some(Color::rgba(
                u8::from_str_radix(&h[0..1], 16).ok()? * 17,
                u8::from_str_radix(&h[1..2], 16).ok()? * 17,
                u8::from_str_radix(&h[2..3], 16).ok()? * 17,
                u8::from_str_radix(&h[3..4], 16).ok()? * 17,
            ));
        }
        if h.len() == 8 {
            return Some(Color::rgba(
                u8::from_str_radix(&h[0..2], 16).ok()?,
                u8::from_str_radix(&h[2..4], 16).ok()?,
                u8::from_str_radix(&h[4..6], 16).ok()?,
                u8::from_str_radix(&h[6..8], 16).ok()?,
            ));
        }
        return Color::parse_hex(&s);
    }
    if s != "currentcolor" && !s.starts_with("color-mix(") {
        if let Ok(parsed) = s.parse::<peniko::Color>() {
            let rgba = parsed.to_rgba8();
            return Some(Color::rgba(rgba.r, rgba.g, rgba.b, rgba.a));
        }
    }
    let named = match s.as_str() {
        "transparent" => Color::TRANSPARENT,
        "currentcolor" => current,
        "black" => Color::BLACK,
        "white" => Color::WHITE,
        "red" => Color::rgb(255, 0, 0),
        "green" => Color::rgb(0, 128, 0),
        "blue" => Color::rgb(0, 0, 255),
        "gray" | "grey" => Color::rgb(128, 128, 128),
        "silver" => Color::rgb(192, 192, 192),
        "yellow" => Color::rgb(255, 255, 0),
        "orange" => Color::rgb(255, 165, 0),
        "purple" => Color::rgb(128, 0, 128),
        "rebeccapurple" => Color::rgb(102, 51, 153),
        "pink" => Color::rgb(255, 192, 203),
        _ => {
            if let Some(args) = s
                .strip_prefix("color-mix(")
                .and_then(|v| v.strip_suffix(')'))
            {
                let parts = split(args, ',');
                if parts.len() != 3 {
                    return None;
                }
                let space_tokens: Vec<&str> = parts[0].split_whitespace().collect();
                if space_tokens.first().copied() != Some("in") || space_tokens.len() < 2 {
                    return None;
                }
                let space = space_tokens[1];
                let hue_mode = match space_tokens.get(2).copied() {
                    Some("longer") => HueInterpolation::Longer,
                    Some("increasing") => HueInterpolation::Increasing,
                    Some("decreasing") => HueInterpolation::Decreasing,
                    _ => HueInterpolation::Shorter,
                };
                let stop = |v: &str| {
                    let words = split(v, ' ');
                    let weight = words
                        .last()
                        .and_then(|w| w.strip_suffix('%'))
                        .and_then(|w| w.parse::<f32>().ok());
                    let value = if weight.is_some() {
                        v[..v.rfind(' ')?].trim()
                    } else {
                        v
                    };
                    Some((color(value, current)?, weight))
                };
                let (a, wa) = stop(parts[1])?;
                let (b, wb) = stop(parts[2])?;
                let (wa, wb) = match (wa, wb) {
                    (Some(p1), Some(p2)) => (p1.max(0.0), p2.max(0.0)),
                    (Some(p1), None) => (p1.clamp(0.0, 100.0), (100.0 - p1.clamp(0.0, 100.0)).max(0.0)),
                    (None, Some(p2)) => ((100.0 - p2.clamp(0.0, 100.0)).max(0.0), p2.clamp(0.0, 100.0)),
                    (None, None) => (50.0, 50.0),
                };
                let sum = wa + wb;
                if sum <= 0.0 {
                    return Some(Color::TRANSPARENT);
                }
                // CSS Color 5: if sum < 100%, scale alpha by sum/100; normalize weights to sum to 1.
                let alpha_multiplier = if sum < 100.0 { sum / 100.0 } else { 1.0 };
                let nw_a = wa / sum;
                let nw_b = wb / sum;
                return Some(match space {
                    "oklab" => Color::mix_oklab(a, b, nw_a, nw_b, alpha_multiplier),
                    "oklch" => Color::mix_oklch(a, b, nw_a, nw_b, alpha_multiplier, hue_mode),
                    "srgb-linear" => Color::mix_srgb_linear(a, b, nw_a, nw_b, alpha_multiplier),
                    _ => {
                        let aa = (a.a as f32 / 255.0) * nw_a;
                        let ba = (b.a as f32 / 255.0) * nw_b;
                        let out_alpha = aa + ba;
                        if out_alpha <= 1e-6 {
                            Color::TRANSPARENT
                        } else {
                            let channel = |ca: u8, cb: u8| {
                                ((ca as f32 * aa + cb as f32 * ba) / out_alpha).round() as u8
                            };
                            Color::rgba(
                                channel(a.r, b.r),
                                channel(a.g, b.g),
                                channel(a.b, b.b),
                                ((out_alpha * alpha_multiplier).clamp(0.0, 1.0) * 255.0).round() as u8,
                            )
                        }
                    }
                });
            }
            let (name, args) = s.split_once('(')?;
            let args = args.strip_suffix(')')?;
            let args = args.replace([',', '/'], " ");
            let words: Vec<_> = args.split_whitespace().collect();
            if words.len() < 3 {
                return None;
            }
            let alpha = words.get(3).map_or(Some(1.), |v| {
                if let Some(n) = v.strip_suffix('%') {
                    n.parse::<f32>().ok().map(|v| v / 100.)
                } else {
                    v.parse().ok()
                }
            })?;
            if matches!(name, "rgb" | "rgba") {
                let channel = |v: &str| {
                    if let Some(n) = v.strip_suffix('%') {
                        n.parse::<f32>().ok().map(|v| v * 2.55)
                    } else {
                        v.parse().ok()
                    }
                };
                return Some(Color::rgba(
                    channel(words[0])?.round() as u8,
                    channel(words[1])?.round() as u8,
                    channel(words[2])?.round() as u8,
                    (alpha.clamp(0., 1.) * 255.).round() as u8,
                ));
            }
            if matches!(name, "hsl" | "hsla") {
                let h = words[0]
                    .trim_end_matches("deg")
                    .parse::<f32>()
                    .ok()?
                    .rem_euclid(360.)
                    / 60.;
                let sat = words[1].strip_suffix('%')?.parse::<f32>().ok()? / 100.;
                let l = words[2].strip_suffix('%')?.parse::<f32>().ok()? / 100.;
                let c = (1. - (2. * l - 1.).abs()) * sat;
                let x = c * (1. - (h % 2. - 1.).abs());
                let (r, g, b) = match h as u32 {
                    0 => (c, x, 0.),
                    1 => (x, c, 0.),
                    2 => (0., c, x),
                    3 => (0., x, c),
                    4 => (x, 0., c),
                    _ => (c, 0., x),
                };
                let m = l - c / 2.;
                return Some(Color::rgba(
                    ((r + m) * 255.).round() as u8,
                    ((g + m) * 255.).round() as u8,
                    ((b + m) * 255.).round() as u8,
                    (alpha * 255.).round() as u8,
                ));
            }
            if name == "oklab" {
                let l = if let Some(n) = words[0].strip_suffix('%') {
                    n.parse::<f32>().ok()? / 100.0
                } else {
                    words[0].parse::<f32>().ok()?
                };
                let a = if let Some(n) = words[1].strip_suffix('%') {
                    n.parse::<f32>().ok()? * 0.004
                } else {
                    words[1].parse::<f32>().ok()?
                };
                let b = if let Some(n) = words[2].strip_suffix('%') {
                    n.parse::<f32>().ok()? * 0.004
                } else {
                    words[2].parse::<f32>().ok()?
                };
                return Some(Color::from_oklab(l, a, b, alpha));
            }
            if name == "oklch" {
                let l = if let Some(n) = words[0].strip_suffix('%') {
                    n.parse::<f32>().ok()? / 100.0
                } else {
                    words[0].parse::<f32>().ok()?
                };
                let c = if let Some(n) = words[1].strip_suffix('%') {
                    n.parse::<f32>().ok()? * 0.004
                } else {
                    words[1].parse::<f32>().ok()?
                };
                let h = parse_angle_deg(words[2])?;
                return Some(Color::from_oklch(l, c, h, alpha));
            }
            return None;
        }
    };
    Some(named)
}

fn parse_angle_deg(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(n) = s.strip_suffix("deg") {
        n.parse::<f32>().ok()
    } else if let Some(n) = s.strip_suffix("rad") {
        n.parse::<f32>().ok().map(f32::to_degrees)
    } else if let Some(n) = s.strip_suffix("turn") {
        n.parse::<f32>().ok().map(|v| v * 360.0)
    } else if let Some(n) = s.strip_suffix("grad") {
        n.parse::<f32>().ok().map(|v| v * 0.9)
    } else {
        s.parse::<f32>().ok()
    }
}

/// Parse CSS `linear-gradient(...)` or `radial-gradient(...)` into a multi-stop [`Gradient`].
pub fn parse_gradient(raw: &str, current: Color) -> Option<Gradient> {
    let v = raw.trim();
    let lower = v.to_ascii_lowercase();
    let is_linear = lower.starts_with("linear-gradient(") || lower.starts_with("repeating-linear-gradient(");
    let is_radial = lower.starts_with("radial-gradient(") || lower.starts_with("repeating-radial-gradient(");
    if !is_linear && !is_radial {
        return None;
    }
    let start = v.find('(')?;
    let end = v.rfind(')')?;
    if end <= start {
        return None;
    }
    let args = &v[start + 1..end];
    let parts = split(args, ',');
    if parts.len() < 2 {
        return None;
    }
    if is_linear {
        let mut angle_deg = 180.0_f32;
        let mut stop_start_idx = 0usize;
        let first = parts[0].trim();
        let first_lower = first.to_ascii_lowercase();
        if let Some(dir) = first_lower.strip_prefix("to ") {
            let words: Vec<&str> = dir.split_whitespace().collect();
            angle_deg = match words.as_slice() {
                ["top"] => 0.0,
                ["right"] => 90.0,
                ["bottom"] => 180.0,
                ["left"] => 270.0,
                ["top", "right"] | ["right", "top"] => 45.0,
                ["bottom", "right"] | ["right", "bottom"] => 135.0,
                ["bottom", "left"] | ["left", "bottom"] => 225.0,
                ["top", "left"] | ["left", "top"] => 315.0,
                _ => 180.0,
            };
            stop_start_idx = 1;
        } else if (first_lower.ends_with("deg")
            || first_lower.ends_with("rad")
            || first_lower.ends_with("turn")
            || first_lower.ends_with("grad"))
            && color(first, current).is_none()
        {
            if let Some(a) = parse_angle_deg(&first_lower) {
                angle_deg = a;
                stop_start_idx = 1;
            }
        }
        let stops = parse_gradient_stops(&parts[stop_start_idx..], current)?;
        Some(Gradient::Linear { angle_deg, stops })
    } else {
        let mut cx = 0.5_f32;
        let mut cy = 0.5_f32;
        let mut stop_start_idx = 0usize;
        let first = parts[0].trim();
        let first_lower = first.to_ascii_lowercase();
        if color(first, current).is_none() && parse_single_gradient_stop(first, current).is_none() {
            if let Some((_, pos)) = first_lower.split_once("at ") {
                let pos_tokens: Vec<&str> = pos.split_whitespace().collect();
                let parse_pos = |tok: &str, is_y: bool| -> Option<f32> {
                    match tok {
                        "left" => Some(0.0),
                        "right" => Some(1.0),
                        "top" => Some(0.0),
                        "bottom" => Some(1.0),
                        "center" => Some(0.5),
                        _ => tok
                            .strip_suffix('%')
                            .and_then(|n| n.parse::<f32>().ok())
                            .map(|p| p / 100.0)
                            .or(if is_y { Some(0.5) } else { None }),
                    }
                };
                if let Some(first_tok) = pos_tokens.first() {
                    if matches!(*first_tok, "top" | "bottom") && pos_tokens.len() == 1 {
                        cy = if *first_tok == "top" { 0.0 } else { 1.0 };
                    } else if let Some(x) = parse_pos(first_tok, false) {
                        cx = x;
                    }
                }
                if let Some(second_tok) = pos_tokens.get(1) {
                    if let Some(y) = parse_pos(second_tok, true) {
                        cy = y;
                    }
                }
            }
            stop_start_idx = 1;
        }
        let stops = parse_gradient_stops(&parts[stop_start_idx..], current)?;
        Some(Gradient::Radial { cx, cy, stops })
    }
}

fn parse_single_gradient_stop(raw: &str, current: Color) -> Option<(Color, Option<f32>)> {
    let raw = raw.trim();
    if let Some(c) = color(raw, current) {
        return Some((c, None));
    }
    let words = split(raw, ' ');
    if words.len() < 2 {
        return None;
    }
    let offset = words
        .last()
        .and_then(|w| w.strip_suffix('%'))
        .and_then(|n| n.parse::<f32>().ok())
        .map(|p| (p / 100.0).clamp(0.0, 1.0));
    if offset.is_some() {
        let color_part = words[..words.len() - 1].join(" ");
        let c = color(&color_part, current)?;
        Some((c, offset))
    } else {
        let c = color(words[0], current)?;
        Some((c, None))
    }
}

fn parse_gradient_stops(parts: &[&str], current: Color) -> Option<Vec<GradientStop>> {
    let mut raw_stops: Vec<(Color, Option<f32>)> = Vec::with_capacity(parts.len());
    for part in parts {
        if let Some(stop) = parse_single_gradient_stop(part, current) {
            raw_stops.push(stop);
        }
    }
    if raw_stops.len() < 2 {
        return None;
    }
    let n = raw_stops.len();
    if raw_stops[0].1.is_none() {
        raw_stops[0].1 = Some(0.0);
    }
    if raw_stops[n - 1].1.is_none() {
        raw_stops[n - 1].1 = Some(1.0);
    }
    // Fill unspecified intermediate stop offsets evenly between known anchors.
    let mut i = 0;
    while i < n {
        if raw_stops[i].1.is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let mut end = i;
        while end < n && raw_stops[end].1.is_none() {
            end += 1;
        }
        let start_off = raw_stops[start].1.unwrap_or(0.0);
        let end_off = raw_stops[end].1.unwrap_or(1.0);
        let span = (end - start) as f32;
        for (k, item) in raw_stops.iter_mut().enumerate().take(end).skip(start + 1) {
            item.1 = Some(start_off + (end_off - start_off) * ((k - start) as f32 / span));
        }
        i = end;
    }
    let mut stops = Vec::with_capacity(n);
    let mut prev = 0.0_f32;
    for (c, off) in raw_stops {
        let o = off.unwrap_or(prev).max(prev).clamp(0.0, 1.0);
        prev = o;
        stops.push(GradientStop { offset: o, color: c });
    }
    Some(stops)
}

fn parse_time_ms(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(n) = s.strip_suffix("ms") {
        n.parse::<f32>().ok().map(|v| v.max(0.0))
    } else if let Some(n) = s.strip_suffix('s') {
        n.parse::<f32>().ok().map(|v| (v * 1000.0).max(0.0))
    } else if s == "0" {
        Some(0.0)
    } else {
        None
    }
}

fn parse_timing_function(raw: &str) -> Option<TimingFunction> {
    let s = raw.trim().to_ascii_lowercase();
    match s.as_str() {
        "linear" => Some(TimingFunction::Linear),
        "ease" => Some(TimingFunction::Ease),
        "ease-in" => Some(TimingFunction::EaseIn),
        "ease-out" => Some(TimingFunction::EaseOut),
        "ease-in-out" => Some(TimingFunction::EaseInOut),
        _ => {
            let args = s.strip_prefix("cubic-bezier(")?.strip_suffix(')')?;
            let p: Vec<f32> = split(args, ',')
                .into_iter()
                .filter_map(|x| x.trim().parse::<f32>().ok())
                .collect();
            if p.len() == 4 {
                Some(TimingFunction::CubicBezier(p[0], p[1], p[2], p[3]))
            } else {
                None
            }
        }
    }
}

fn parse_transition_property(raw: &str) -> Option<TransitionProperty> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Some(TransitionProperty::None),
        "all" => Some(TransitionProperty::All),
        "colors" => Some(TransitionProperty::Colors),
        "opacity" => Some(TransitionProperty::Opacity),
        "background" | "background-color" => Some(TransitionProperty::Background),
        "color" => Some(TransitionProperty::Color),
        "border-color" | "border" => Some(TransitionProperty::BorderColor),
        "transform" => Some(TransitionProperty::Transform),
        "box-shadow" => Some(TransitionProperty::BoxShadow),
        "border-radius" => Some(TransitionProperty::BorderRadius),
        _ => None,
    }
}
fn track(v: &str, env: Environment, font: f32) -> Option<taffy::TrackSizingFunction> {
    use taffy::style_helpers::*;
    if let Some(args) = v.strip_prefix("minmax(").and_then(|v| v.strip_suffix(')')) {
        let p = split(args, ',');
        if p.len() != 2 {
            return None;
        }
        let min = match super::values::length(p[0], env, font)? {
            Length::Auto => auto(),
            Length::Px(n) => length(n),
            Length::Percent(n) => percent(n / 100.),
            Length::Calc { percent: pct, px } => length(pct * env.width / 100. + px),
        };
        let max = if let Some(n) = p[1].strip_suffix("fr") {
            fr(n.trim().parse::<f32>().ok()?)
        } else {
            match super::values::length(p[1], env, font)? {
                Length::Auto => auto(),
                Length::Px(n) => length(n),
                Length::Percent(n) => percent(n / 100.),
                Length::Calc { percent: pct, px } => length(pct * env.width / 100. + px),
            }
        };
        return Some(minmax(min, max));
    }
    if let Some(n) = v.strip_suffix("fr") {
        return n.parse::<f32>().ok().map(fr);
    }
    Some(match super::values::length(v, env, font)? {
        Length::Auto => auto(),
        Length::Px(n) => length(n),
        Length::Percent(n) => percent(n / 100.),
        Length::Calc { percent: pct, px } => length(pct * env.width / 100. + px),
    })
}
fn tracks(
    v: &str,
    env: Environment,
    font: f32,
) -> Option<Vec<taffy::GridTemplateComponent<String>>> {
    use taffy::style_helpers::repeat;
    if v == "none" {
        return Some(vec![]);
    }
    split(v, ' ')
        .into_iter()
        .map(|v| {
            if let Some(args) = v.strip_prefix("repeat(").and_then(|v| v.strip_suffix(')')) {
                let p = split(args, ',');
                if p.len() != 2 {
                    return None;
                }
                let count = match p[0] {
                    "auto-fill" => taffy::RepetitionCount::AutoFill,
                    "auto-fit" => taffy::RepetitionCount::AutoFit,
                    n => taffy::RepetitionCount::Count(n.parse::<u16>().ok()?.clamp(1, 1024)),
                };
                let ts: Option<Vec<_>> = split(p[1], ' ')
                    .iter()
                    .map(|v| track(v, env, font))
                    .collect();
                Some(repeat(count, ts?))
            } else {
                track(v, env, font).map(taffy::GridTemplateComponent::Single)
            }
        })
        .collect()
}
fn placement(v: &str) -> taffy::GridPlacement<String> {
    use taffy::style_helpers::line;
    if v == "auto" {
        taffy::GridPlacement::Auto
    } else if let Some(n) = v.strip_prefix("span ") {
        taffy::GridPlacement::Span(n.trim().parse().unwrap_or(1))
    } else if let Ok(n) = v.parse::<i16>() {
        line(n)
    } else {
        taffy::GridPlacement::NamedLine(v.to_owned(), 1)
    }
}
fn align(v: &str) -> Option<AlignItems> {
    Some(match v {
        "stretch" => AlignItems::Stretch,
        "start" | "flex-start" | "left" => AlignItems::Start,
        "end" | "flex-end" | "right" => AlignItems::End,
        "center" => AlignItems::Center,
        "baseline" => AlignItems::Baseline,
        _ => return None,
    })
}
fn justify(v: &str) -> Option<JustifyContent> {
    Some(match v {
        "stretch" => JustifyContent::Stretch,
        "start" | "flex-start" => JustifyContent::Start,
        "end" | "flex-end" => JustifyContent::End,
        "center" => JustifyContent::Center,
        "space-between" => JustifyContent::SpaceBetween,
        "space-around" => JustifyContent::SpaceAround,
        "space-evenly" => JustifyContent::SpaceEvenly,
        _ => return None,
    })
}

/// Tracks cascade-local state across declarations on one element so synthetic
/// bounds from `width: min(...)` do not stick after overrides and author-styled
/// buttons do not keep the native centered fallback when given flex/grid/alignment.
#[derive(Default)]
pub(crate) struct CascadeState {
    pub synth_min_w: bool,
    pub synth_max_w: bool,
    pub synth_min_h: bool,
    pub synth_max_h: bool,
    pub explicit_display: bool,
    pub explicit_justify_content: bool,
    pub explicit_text_align: bool,
}

/// Returns false for unsupported or invalid values; no panic and no partial replacement.
pub fn apply(s: &mut Style, name: &str, raw: &str, env: Environment) -> bool {
    apply_with_state(s, name, raw, env, &mut CascadeState::default())
}

pub(crate) fn apply_with_state(
    s: &mut Style,
    name: &str,
    raw: &str,
    env: Environment,
    state: &mut CascadeState,
) -> bool {
    let v = raw.trim();
    if v.is_empty() {
        return false;
    }
    let font = s.font_size;
    let px = |v: &str| scalar(v, env, font);
    let len = |v: &str| length(v, env, font);
    let current = s.text_color.unwrap_or(Color::BLACK);
    macro_rules! set {
        ($field:ident,$value:expr) => {
            if let Some(value) = $value {
                s.$field = value;
            } else {
                return false;
            }
        };
    }
    match name {
        "display" => {
            set!(
                display,
                Some(match v {
                    "flex" | "inline-flex" => Display::Flex,
                    "grid" | "inline-grid" => Display::Grid,
                    "block" | "inline" | "inline-block" => Display::Block,
                    "contents" => Display::Contents,
                    "none" => Display::None,
                    _ => return false,
                })
            );
            state.explicit_display = true;
        }
        "color" => set!(text_color, color(v, current).map(Some)),
        "background" | "background-color" => {
            if v == "none" {
                s.background = None;
                if name == "background" {
                    s.background_gradient = None;
                }
            } else if let Some(c) = color(v, current) {
                s.background = Some(c);
                if name == "background" {
                    s.background_gradient = None;
                }
            } else if let Some(grad) = parse_gradient(v, current) {
                s.background_gradient = Some(grad);
            } else {
                return false;
            }
        }
        "background-image" => {
            if v == "none" {
                s.background_gradient = None;
            } else if let Some(grad) = parse_gradient(v, current) {
                s.background_gradient = Some(grad);
            } else {
                return false;
            }
        }
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            if v == "none" {
                s.backdrop_blur = 0.0;
                s.backdrop_saturate = None;
            } else {
                let mut matched = false;
                for func in v.split(')').filter(|part| !part.trim().is_empty()) {
                    let Some((fname, fargs)) = func.trim().split_once('(') else {
                        continue;
                    };
                    match fname.trim().to_ascii_lowercase().as_str() {
                        "blur" => {
                            if let Some(radius) = px(fargs.trim()) {
                                s.backdrop_blur = radius.max(0.0);
                                matched = true;
                            }
                        }
                        "saturate" => {
                            let arg = fargs.trim();
                            let sat = if let Some(pct) = arg.strip_suffix('%') {
                                pct.parse::<f32>().ok().map(|p| p / 100.0)
                            } else {
                                arg.parse::<f32>().ok()
                            };
                            if let Some(sat) = sat {
                                s.backdrop_saturate = Some(sat.max(0.0));
                                matched = true;
                            }
                        }
                        _ => {}
                    }
                }
                if !matched {
                    return false;
                }
            }
        }
        "transition" => {
            if v == "none" {
                s.transition = None;
            } else {
                let first_layer = split(v, ',').into_iter().next().unwrap_or(v);
                let mut spec = TransitionSpec::default();
                let mut times_seen = 0usize;
                let mut matched = false;
                for token in split(first_layer, ' ') {
                    if let Some(ms) = parse_time_ms(token) {
                        if times_seen == 0 {
                            spec.duration_ms = ms;
                        } else {
                            spec.delay_ms = ms;
                        }
                        times_seen += 1;
                        matched = true;
                    } else if let Some(tf) = parse_timing_function(token) {
                        spec.timing = tf;
                        matched = true;
                    } else if let Some(prop) = parse_transition_property(token) {
                        spec.property = prop;
                        matched = true;
                    }
                }
                if !matched {
                    return false;
                }
                if spec.property == TransitionProperty::None || spec.duration_ms <= 0.0 {
                    s.transition = None;
                } else {
                    s.transition = Some(spec);
                }
            }
        }
        "transition-property" => {
            let Some(prop) = parse_transition_property(v) else {
                return false;
            };
            if prop == TransitionProperty::None {
                s.transition = None;
            } else {
                s.transition.get_or_insert_with(TransitionSpec::default).property = prop;
            }
        }
        "transition-duration" => {
            let Some(ms) = parse_time_ms(v) else {
                return false;
            };
            if ms <= 0.0 {
                s.transition = None;
            } else {
                s.transition.get_or_insert_with(TransitionSpec::default).duration_ms = ms;
            }
        }
        "transition-delay" => {
            let Some(ms) = parse_time_ms(v) else {
                return false;
            };
            s.transition.get_or_insert_with(TransitionSpec::default).delay_ms = ms;
        }
        "transition-timing-function" => {
            let Some(tf) = parse_timing_function(v) else {
                return false;
            };
            s.transition.get_or_insert_with(TransitionSpec::default).timing = tf;
        }
        "animation" => {
            if v == "none" {
                s.animation = None;
            } else {
                let mut spec = AnimationSpec {
                    infinite: false,
                    iterations: 1.0,
                    ..AnimationSpec::default()
                };
                let mut times_seen = 0usize;
                let mut matched = false;
                for token in split(v, ' ') {
                    let low = token.to_ascii_lowercase();
                    if let Some(ms) = parse_time_ms(&low) {
                        if times_seen == 0 {
                            spec.duration_ms = ms;
                        } else {
                            spec.delay_ms = ms;
                        }
                        times_seen += 1;
                        matched = true;
                    } else if let Some(tf) = parse_timing_function(&low) {
                        spec.timing = tf;
                        matched = true;
                    } else if low == "infinite" {
                        spec.infinite = true;
                        matched = true;
                    } else if let Ok(count) = low.parse::<f32>() {
                        if count.is_finite() && count >= 0.0 {
                            spec.infinite = false;
                            spec.iterations = count;
                            matched = true;
                        }
                    } else if matches!(low.as_str(), "normal" | "reverse" | "alternate" | "alternate-reverse") {
                        spec.direction = match low.as_str() {
                            "reverse" => crate::style::AnimationDirection::Reverse,
                            "alternate" => crate::style::AnimationDirection::Alternate,
                            "alternate-reverse" => crate::style::AnimationDirection::AlternateReverse,
                            _ => crate::style::AnimationDirection::Normal,
                        };
                        matched = true;
                    } else if matches!(low.as_str(), "forwards" | "backwards" | "both") {
                        spec.fill_mode = match low.as_str() {
                            "forwards" => crate::style::AnimationFillMode::Forwards,
                            "backwards" => crate::style::AnimationFillMode::Backwards,
                            "both" => crate::style::AnimationFillMode::Both,
                            _ => crate::style::AnimationFillMode::None,
                        };
                        matched = true;
                    } else if low == "paused" {
                        spec.paused = true;
                        matched = true;
                    } else if low == "running" {
                        spec.paused = false;
                        matched = true;
                    } else {
                        let kind = match low.as_str() {
                            "pulse" | "aeon-pulse" => AnimationKind::Pulse,
                            "spin" | "aeon-spin" => AnimationKind::Spin,
                            "bounce" | "aeon-bounce" => AnimationKind::Bounce,
                            "ping" | "aeon-ping" => AnimationKind::Ping,
                            "shimmer" | "aeon-shimmer" => AnimationKind::Shimmer,
                            "none" => AnimationKind::None,
                            _ => {
                                let clean = token.trim_matches(|c: char| c == '"' || c as u32 == 39);
                                spec.name = Some(clean.into());
                                AnimationKind::Custom
                            }
                        };
                        spec.kind = kind;
                        matched = true;
                    }
                }
                if !matched || spec.kind == AnimationKind::None {
                    s.animation = None;
                } else {
                    s.animation = Some(spec);
                }
            }
        }
        "animation-name" => {
            let low = v.to_ascii_lowercase();
            if low == "none" {
                s.animation = None;
            } else {
                let spec = s.animation.get_or_insert_with(|| AnimationSpec {
                    infinite: false,
                    iterations: 1.0,
                    ..AnimationSpec::default()
                });
                spec.keyframes = None;
                spec.kind = match low.as_str() {
                    "pulse" | "aeon-pulse" => AnimationKind::Pulse,
                    "spin" | "aeon-spin" => AnimationKind::Spin,
                    "bounce" | "aeon-bounce" => AnimationKind::Bounce,
                    "ping" | "aeon-ping" => AnimationKind::Ping,
                    "shimmer" | "aeon-shimmer" => AnimationKind::Shimmer,
                    _ => {
                        let clean = v.trim_matches(|c: char| c == '"' || c as u32 == 39);
                        spec.name = Some(clean.into());
                        AnimationKind::Custom
                    }
                };
            }
        }
        "animation-duration" => {
            let Some(ms) = parse_time_ms(&v.to_ascii_lowercase()) else {
                return false;
            };
            s.animation.get_or_insert_with(|| AnimationSpec {
                infinite: false,
                iterations: 1.0,
                ..AnimationSpec::default()
            }).duration_ms = ms;
        }
        "animation-delay" => {
            let Some(ms) = parse_time_ms(&v.to_ascii_lowercase()) else {
                return false;
            };
            s.animation.get_or_insert_with(|| AnimationSpec {
                infinite: false,
                iterations: 1.0,
                ..AnimationSpec::default()
            }).delay_ms = ms;
        }
        "animation-timing-function" => {
            let Some(tf) = parse_timing_function(&v.to_ascii_lowercase()) else {
                return false;
            };
            s.animation.get_or_insert_with(|| AnimationSpec {
                infinite: false,
                iterations: 1.0,
                ..AnimationSpec::default()
            }).timing = tf;
        }
        "animation-iteration-count" => {
            let low = v.to_ascii_lowercase();
            let spec = s.animation.get_or_insert_with(|| AnimationSpec {
                infinite: false,
                iterations: 1.0,
                ..AnimationSpec::default()
            });
            if low == "infinite" {
                spec.infinite = true;
            } else if let Ok(n) = low.parse::<f32>() {
                if n.is_finite() && n >= 0.0 {
                    spec.infinite = false;
                    spec.iterations = n;
                } else {
                    return false;
                }
            } else {
                return false;
            }
        }
        "animation-direction" => {
            let dir = match v.to_ascii_lowercase().as_str() {
                "normal" => crate::style::AnimationDirection::Normal,
                "reverse" => crate::style::AnimationDirection::Reverse,
                "alternate" => crate::style::AnimationDirection::Alternate,
                "alternate-reverse" => crate::style::AnimationDirection::AlternateReverse,
                _ => return false,
            };
            s.animation.get_or_insert_with(|| AnimationSpec {
                infinite: false,
                iterations: 1.0,
                ..AnimationSpec::default()
            }).direction = dir;
        }
        "animation-fill-mode" => {
            let fill = match v.to_ascii_lowercase().as_str() {
                "none" => crate::style::AnimationFillMode::None,
                "forwards" => crate::style::AnimationFillMode::Forwards,
                "backwards" => crate::style::AnimationFillMode::Backwards,
                "both" => crate::style::AnimationFillMode::Both,
                _ => return false,
            };
            s.animation.get_or_insert_with(|| AnimationSpec {
                infinite: false,
                iterations: 1.0,
                ..AnimationSpec::default()
            }).fill_mode = fill;
        }
        "animation-play-state" => {
            let paused = match v.to_ascii_lowercase().as_str() {
                "paused" => true,
                "running" => false,
                _ => return false,
            };
            s.animation.get_or_insert_with(|| AnimationSpec {
                infinite: false,
                iterations: 1.0,
                ..AnimationSpec::default()
            }).paused = paused;
        }
        "width" | "inline-size" | "height" | "block-size" => {
            let horizontal = matches!(name, "width" | "inline-size");
            if horizontal {
                s.width_max_content = v.eq_ignore_ascii_case("max-content");
            }
            let (main, lo, hi) = match percent_bounds(v, env, font) {
                Some(bounds) => bounds,
                None => match len(v) {
                    Some(l) => (l, None, None),
                    None => return false,
                },
            };
            let (size, min, max, synth_min, synth_max) = if horizontal {
                (
                    &mut s.width,
                    &mut s.min_width,
                    &mut s.max_width,
                    &mut state.synth_min_w,
                    &mut state.synth_max_w,
                )
            } else {
                (
                    &mut s.height,
                    &mut s.min_height,
                    &mut s.max_height,
                    &mut state.synth_min_h,
                    &mut state.synth_max_h,
                )
            };
            *size = main;
            if *synth_min {
                *min = Length::Auto;
                *synth_min = false;
            }
            if *synth_max {
                *max = Length::Auto;
                *synth_max = false;
            }
            if let Some(n) = lo.filter(|_| matches!(min, Length::Auto)) {
                *min = Length::Px(n);
                *synth_min = true;
            }
            if let Some(n) = hi.filter(|_| matches!(max, Length::Auto)) {
                *max = Length::Px(n);
                *synth_max = true;
            }
        }
        "min-width" | "min-inline-size" => {
            set!(min_width, bound_len(v, env, font));
            state.synth_min_w = false;
        }
        "min-height" | "min-block-size" => {
            set!(min_height, bound_len(v, env, font));
            state.synth_min_h = false;
        }
        "max-width" | "max-inline-size" => {
            set!(max_width, bound_len(v, env, font));
            state.synth_max_w = false;
        }
        "max-height" | "max-block-size" => {
            set!(max_height, bound_len(v, env, font));
            state.synth_max_h = false;
        }
        "font-size" => set!(
            font_size,
            if let Some(p) = v.strip_suffix('%') {
                p.parse::<f32>().ok().map(|n| n * font / 100.)
            } else {
                px(v)
            }
        ),
        "font-weight" => set!(
            font_weight,
            match v {
                "normal" => Some(FontWeight::Normal),
                "bold" | "bolder" => Some(FontWeight::Bold),
                _ => v.parse::<f32>().ok().map(FontWeight::from_numeric),
            }
        ),
        "font-family" => {
            s.font_family = Some(v.into());
            s.monospace = v.contains("monospace");
        }
        "font-style" => s.italic = v == "italic" || v == "oblique",
        "font-variant-caps" => s.all_small_caps = v == "all-small-caps",
        "font-variant-numeric" => {
            let mut tabular = false;
            for tok in v.split_whitespace() {
                match tok {
                    "tabular-nums" => tabular = true,
                    "normal" | "proportional-nums" => tabular = false,
                    _ => {}
                }
            }
            s.tabular_nums = tabular;
        }
        "letter-spacing" => set!(letter_spacing, if v == "normal" { Some(0.) } else { px(v) }),
        "line-height" => {
            if let Ok(n) = v.parse::<f32>() {
                s.line_height = n;
                s.line_height_px = None;
            } else {
                set!(line_height_px, px(v).map(Some));
            }
        }
        "text-transform" => set!(
            text_transform,
            Some(match v {
                "none" => TextTransform::None,
                "uppercase" => TextTransform::Uppercase,
                "lowercase" => TextTransform::Lowercase,
                "capitalize" => TextTransform::Capitalize,
                _ => return false,
            })
        ),
        "text-align" => {
            if v == "inherit" {
                return true;
            }
            s.text_align = match v {
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::End,
                "justify" => TextAlign::Justify,
                "left" | "start" => TextAlign::Start,
                _ => return false,
            };
            state.explicit_text_align = true;
        }
        "white-space" => s.white_space_nowrap = matches!(v, "nowrap" | "pre"),
        "overflow-wrap" | "word-wrap" => {
            s.overflow_wrap_anywhere = v == "anywhere";
            s.overflow_wrap_break_word = v == "break-word";
        }
        "word-break" => {
            s.word_break_all = v == "break-all";
            if v == "break-word" {
                s.overflow_wrap_break_word = true;
            }
        }
        "text-overflow" => {
            if v.eq_ignore_ascii_case("carousel") {
                s.text_overflow_mode = Some(aeon_core::TextOverflowMode::Carousel);
                s.text_overflow_ellipsis = false;
                s.white_space_nowrap = true;
            } else if v.eq_ignore_ascii_case("ellipsis") {
                s.text_overflow_ellipsis = true;
                s.text_overflow_mode = Some(aeon_core::TextOverflowMode::Truncate);
            } else {
                s.text_overflow_ellipsis = false;
                s.text_overflow_mode = None;
            }
        }
        "opacity" => set!(opacity, v.parse::<f32>().ok().map(|n| n.clamp(0., 1.))),
        "z-index" => set!(z_index, px(v).map(|n| n.round() as i32)),
        "order" => set!(order, v.parse().ok()),
        "flex-grow" => set!(flex_grow, v.parse().ok()),
        "flex-shrink" => set!(flex_shrink, v.parse().ok()),
        "flex-basis" => set!(flex_basis, len(v)),
        "flex-direction" => set!(
            flex_direction,
            Some(match v {
                "row" => FlexDirection::Row,
                "column" => FlexDirection::Column,
                "row-reverse" => FlexDirection::RowReverse,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => return false,
            })
        ),
        "flex-wrap" => set!(
            flex_wrap,
            Some(match v {
                "nowrap" => FlexWrap::NoWrap,
                "wrap" => FlexWrap::Wrap,
                "wrap-reverse" => FlexWrap::WrapReverse,
                _ => return false,
            })
        ),
        "flex-flow" => {
            let parts = split(v, ' ');
            if parts.is_empty() || parts.len() > 2 {
                return false;
            }
            let mut dir = None;
            let mut wrap = None;
            for p in parts {
                match p {
                    "row" => dir = Some(FlexDirection::Row),
                    "column" => dir = Some(FlexDirection::Column),
                    "row-reverse" => dir = Some(FlexDirection::RowReverse),
                    "column-reverse" => dir = Some(FlexDirection::ColumnReverse),
                    "nowrap" => wrap = Some(FlexWrap::NoWrap),
                    "wrap" => wrap = Some(FlexWrap::Wrap),
                    "wrap-reverse" => wrap = Some(FlexWrap::WrapReverse),
                    _ => return false,
                }
            }
            if let Some(d) = dir {
                s.flex_direction = d;
            }
            if let Some(w) = wrap {
                s.flex_wrap = w;
            }
        }
        "flex" => {
            let parts = split(v, ' ');
            if v == "none" {
                s.flex_grow = 0.;
                s.flex_shrink = 0.;
                s.flex_basis = Length::Auto;
            } else if v == "auto" {
                s.flex_grow = 1.;
                s.flex_shrink = 1.;
                s.flex_basis = Length::Auto;
            } else if v == "initial" {
                s.flex_grow = 0.;
                s.flex_shrink = 1.;
                s.flex_basis = Length::Auto;
            } else if parts.len() == 1 {
                if let Ok(grow) = parts[0].parse::<f32>() {
                    s.flex_grow = grow;
                    s.flex_shrink = 1.;
                    s.flex_basis = Length::Percent(0.);
                } else if let Some(basis) = len(parts[0]) {
                    s.flex_grow = 1.;
                    s.flex_shrink = 1.;
                    s.flex_basis = basis;
                } else {
                    return false;
                }
            } else if parts.len() <= 3 {
                let Some(grow) = parts.first().and_then(|v| v.parse::<f32>().ok()) else {
                    return false;
                };
                if let Some(shrink) = parts.get(1).and_then(|v| v.parse::<f32>().ok()) {
                    let basis = if let Some(raw_basis) = parts.get(2) {
                        let Some(b) = len(raw_basis) else {
                            return false;
                        };
                        b
                    } else {
                        Length::Percent(0.)
                    };
                    s.flex_grow = grow;
                    s.flex_shrink = shrink;
                    s.flex_basis = basis;
                } else if parts.len() == 2 {
                    let Some(basis) = parts.get(1).and_then(|v| len(v)) else {
                        return false;
                    };
                    s.flex_grow = grow;
                    s.flex_shrink = 1.;
                    s.flex_basis = basis;
                } else {
                    return false;
                }
            } else {
                return false;
            }
        }
        "align-items" => set!(align_items, align(v)),
        "align-self" => set!(align_self, align(v).map(Some)),
        "justify-items" => set!(justify_items, align(v).map(Some)),
        "justify-self" => set!(justify_self, align(v).map(Some)),
        "justify-content" => {
            set!(justify_content, justify(v));
            state.explicit_justify_content = true;
        }
        "align-content" => set!(align_content, justify(v).map(Some)),
        "gap" => {
            let parts = split(v, ' ');
            set!(gap_y, parts.first().and_then(|v| px(v)));
            s.gap_x = parts.get(1).and_then(|v| px(v)).unwrap_or(s.gap_y);
        }
        "row-gap" => set!(gap_y, px(v)),
        "column-gap" => set!(gap_x, px(v)),
        "position" => set!(
            position,
            Some(match v {
                "static" | "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => return false,
            })
        ),
        "top" => set!(inset_top, len(v)),
        "right" => set!(inset_right, len(v)),
        "bottom" => set!(inset_bottom, len(v)),
        "left" => set!(inset_left, len(v)),
        "overflow" | "overflow-x" | "overflow-y" => {
            let parse = |v| match v {
                "visible" => Some(Overflow::Visible),
                "clip" | "hidden" => Some(Overflow::Hidden),
                "auto" | "scroll" => Some(Overflow::Scroll),
                _ => None,
            };
            let parts = split(v, ' ');
            let Some(first) = parts.first().and_then(|v| parse(v)) else {
                return false;
            };
            if name != "overflow-y" {
                s.overflow_x = first;
            }
            if name != "overflow-x" {
                s.overflow_y = parts.get(1).and_then(|v| parse(v)).unwrap_or(first);
            }
        }
        "visibility" => s.visibility_hidden = matches!(v, "hidden" | "collapse"),
        "pointer-events" => s.pointer_events_none = v == "none",
        "user-select" | "-webkit-user-select" => match v {
            "none" => s.user_select = UserSelect::None,
            "text" => s.user_select = UserSelect::Text,
            "all" => s.user_select = UserSelect::All,
            "auto" | "contain" => s.user_select = UserSelect::Auto,
            _ => return false,
        },
        "cursor" => s.cursor = Some(v.into()),
        "box-sizing" => match v {
            "content-box" => s.content_box = true,
            "border-box" => s.content_box = false,
            _ => return false,
        },
        "aspect-ratio" => {
            let parts = split(v, '/');
            set!(
                aspect_ratio,
                parts
                    .first()
                    .and_then(|v| v.parse::<f32>().ok())
                    .map(|a| Some(
                        a / parts
                            .get(1)
                            .and_then(|v| v.parse::<f32>().ok())
                            .unwrap_or(1.)
                    ))
            );
        }
        "transform" => {
            if v == "none" {
                s.transform = None;
            } else {
                let mut tr = Transform::default();
                for function in v.split(')').filter(|v| !v.trim().is_empty()) {
                    let Some((name, args)) = function.trim().split_once('(') else {
                        return false;
                    };
                    let args = args.replace(',', " ");
                    let p = split(&args, ' ');
                    let Some(first) = p.first() else {
                        return false;
                    };
                    match name {
                        "translate" | "translateX" | "translateY" => {
                            let Some(a) = len(first) else {
                                return false;
                            };
                            if name == "translateY" {
                                tr.translate_y = a;
                            } else {
                                tr.translate_x = a;
                                if name == "translate" {
                                    tr.translate_y =
                                        p.get(1).and_then(|v| len(v)).unwrap_or(Length::Px(0.));
                                }
                            }
                        }
                        "scale" | "scaleX" | "scaleY" => {
                            let Ok(a) = first.parse::<f32>() else {
                                return false;
                            };
                            if name == "scaleY" {
                                tr.scale_y = a;
                            } else {
                                tr.scale_x = a;
                                if name == "scale" {
                                    tr.scale_y = p.get(1).and_then(|v| v.parse().ok()).unwrap_or(a);
                                }
                            }
                        }
                        "rotate" => {
                            let angle = if let Some(n) = first.strip_suffix("deg") {
                                n.parse().ok()
                            } else if let Some(n) = first.strip_suffix("rad") {
                                n.parse::<f32>().ok().map(f32::to_degrees)
                            } else if let Some(n) = first.strip_suffix("turn") {
                                n.parse::<f32>().ok().map(|n| n * 360.)
                            } else {
                                None
                            };
                            let Some(angle) = angle else {
                                return false;
                            };
                            tr.rotate_deg = angle;
                        }
                        _ => return false,
                    }
                }
                s.transform = Some(tr);
            }
        }
        "grid-template-columns" | "grid-template-rows" => {
            let Some(ts) = tracks(v, env, font) else {
                return false;
            };
            let grid = s.grid.get_or_insert_with(Default::default);
            if name.ends_with("columns") {
                grid.template_columns = ts;
            } else {
                grid.template_rows = ts;
            }
        }
        "grid-auto-columns" | "grid-auto-rows" => {
            let ts: Option<Vec<_>> = split(v, ' ')
                .into_iter()
                .map(|part| track(part, env, font))
                .collect();
            let Some(ts) = ts else {
                return false;
            };
            let grid = s.grid.get_or_insert_with(Default::default);
            if name.ends_with("columns") {
                grid.auto_columns = ts;
            } else {
                grid.auto_rows = ts;
            }
        }
        "grid-auto-flow" => {
            let parts = split(v, ' ');
            let flow = match parts.as_slice() {
                ["row"] => taffy::GridAutoFlow::Row,
                ["column"] => taffy::GridAutoFlow::Column,
                ["dense"] | ["row", "dense"] | ["dense", "row"] => taffy::GridAutoFlow::RowDense,
                ["column", "dense"] | ["dense", "column"] => taffy::GridAutoFlow::ColumnDense,
                _ => return false,
            };
            s.grid.get_or_insert_with(Default::default).auto_flow = flow;
        }
        "grid-column-start" | "grid-column-end" | "grid-row-start" | "grid-row-end" => {
            let p = placement(v);
            let grid = s.grid.get_or_insert_with(Default::default);
            match name {
                "grid-column-start" => {
                    let line = grid.column.get_or_insert_with(Default::default);
                    line.start = p;
                }
                "grid-column-end" => {
                    let line = grid.column.get_or_insert_with(Default::default);
                    line.end = p;
                }
                "grid-row-start" => {
                    let line = grid.row.get_or_insert_with(Default::default);
                    line.start = p;
                }
                _ => {
                    let line = grid.row.get_or_insert_with(Default::default);
                    line.end = p;
                }
            }
        }
        "grid-column" | "grid-row" => {
            let p = split(v, '/');
            let start = placement(p[0]);
            let end = p
                .get(1)
                .map_or(taffy::GridPlacement::Auto, |v| placement(v));
            let grid = s.grid.get_or_insert_with(Default::default);
            if name == "grid-column" {
                grid.column = Some(taffy::Line { start, end });
            } else {
                grid.row = Some(taffy::Line { start, end });
            }
        }
        "grid-area" => {
            let grid = s.grid.get_or_insert_with(Default::default);
            let p = split(v, '/');
            if p.len() == 1 {
                grid.column = Some(taffy::Line {
                    start: placement(v),
                    end: placement(v),
                });
                grid.row = Some(taffy::Line {
                    start: placement(v),
                    end: placement(v),
                });
            } else if p.len() == 4 {
                grid.row = Some(taffy::Line {
                    start: placement(p[0]),
                    end: placement(p[2]),
                });
                grid.column = Some(taffy::Line {
                    start: placement(p[1]),
                    end: placement(p[3]),
                });
            } else {
                return false;
            }
        }
        "grid-template-areas" => {
            let mut areas: HashMap<String, taffy::GridTemplateArea<String>> = HashMap::new();
            let rows = split(v, ' ');
            for (row, source) in rows.iter().enumerate() {
                for (col, name) in source
                    .trim_matches(['"', '\''])
                    .split_whitespace()
                    .enumerate()
                {
                    if name == "." {
                        continue;
                    }
                    let r = row as u16 + 1;
                    let c = col as u16 + 1;
                    let area = areas
                        .entry(name.to_owned())
                        .or_insert(taffy::GridTemplateArea {
                            name: name.to_owned(),
                            row_start: r,
                            row_end: r + 1,
                            column_start: c,
                            column_end: c + 1,
                        });
                    area.row_end = area.row_end.max(r + 1);
                    area.column_end = area.column_end.max(c + 1);
                }
            }
            s.grid.get_or_insert_with(Default::default).template_areas =
                areas.into_values().collect();
        }
        "box-shadow" => {
            if v == "none" {
                s.box_shadows.clear();
            } else {
                let mut shadows = vec![];
                for shadow in split(v, ',') {
                    let words = split(shadow, ' ');
                    let nums: Vec<_> = words.iter().filter_map(|v| px(v)).collect();
                    if nums.len() < 2 {
                        return false;
                    }
                    let col = words
                        .iter()
                        .find_map(|v| color(v, current))
                        .unwrap_or(current);
                    shadows.push(BoxShadow {
                        offset_x: nums[0],
                        offset_y: nums[1],
                        blur: *nums.get(2).unwrap_or(&0.),
                        spread: *nums.get(3).unwrap_or(&0.),
                        color: col,
                        inset: words.contains(&"inset"),
                    });
                }
                s.box_shadows = shadows;
            }
        }
        "place-items" | "place-content" | "place-self" => {
            let p = split(v, ' ');
            let a = p[0];
            let b = *p.get(1).unwrap_or(&a);
            if name == "place-content" {
                set!(align_content, justify(a).map(Some));
                set!(justify_content, justify(b));
                state.explicit_justify_content = true;
            } else if name == "place-self" {
                set!(align_self, align(a).map(Some));
                set!(justify_self, align(b).map(Some));
            } else {
                set!(align_items, align(a));
                set!(justify_items, align(b).map(Some));
            }
        }
        "object-fit" => {
            s.object_fit = Some(match v {
                "contain" => crate::media::ImageFit::Contain,
                "cover" => crate::media::ImageFit::Cover,
                _ => crate::media::ImageFit::Fill,
            })
        }
        "border-radius" => {
            let p = split(v, ' ');
            let Some(a) = p.first().and_then(|v| len(v)) else {
                return false;
            };
            let b = p.get(1).and_then(|v| len(v)).unwrap_or(a);
            let c = p.get(2).and_then(|v| len(v)).unwrap_or(a);
            let d = p.get(3).and_then(|v| len(v)).unwrap_or(b);
            s.corner_radii = Some([a, b, c, d]);
            s.border_radius = match a {
                Length::Px(n) => n,
                _ => 0.,
            };
        }
        "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-right-radius"
        | "border-bottom-left-radius" => {
            let i = match name {
                "border-top-left-radius" => 0,
                "border-top-right-radius" => 1,
                "border-bottom-right-radius" => 2,
                _ => 3,
            };
            let Some(n) = len(v) else {
                return false;
            };
            let mut radii = s.corner_radii.unwrap_or([Length::Px(s.border_radius); 4]);
            radii[i] = n;
            s.corner_radii = Some(radii);
        }
        _ if name.starts_with("border-")
            && name != "border-width"
            && name != "border-color"
            && (name.ends_with("-width") || name.ends_with("-color")) =>
        {
            let i = if name.contains("-top-") {
                0
            } else if name.contains("-right-") {
                1
            } else if name.contains("-bottom-") {
                2
            } else if name.contains("-left-") {
                3
            } else {
                return false;
            };
            if name.ends_with("-width") {
                let Some(n) = px(v) else {
                    return false;
                };
                let mut e = s.border_edges();
                match i {
                    0 => e.top = n,
                    1 => e.right = n,
                    2 => e.bottom = n,
                    _ => e.left = n,
                };
                s.border_widths = Some(e);
            } else {
                let Some(c) = color(v, current) else {
                    return false;
                };
                let mut cs = s.border_colors.unwrap_or([s.border_color; 4]);
                cs[i] = Some(c);
                s.border_colors = Some(cs);
            }
        }
        "outline" | "outline-width" | "outline-color" | "outline-style" => {
            let parts = split(v, ' ');
            let has_none = parts.iter().any(|p| matches!(*p, "none" | "hidden"));
            if has_none {
                s.outline_width = 0.0;
                s.outline_color = None;
            } else {
                if let Some(w) = parts.iter().find_map(|p| px(p)) {
                    s.outline_width = w;
                } else if name == "outline" && s.outline_width == 0.0 && parts.iter().any(|p| matches!(*p, "solid" | "dashed" | "dotted" | "double" | "auto")) {
                    s.outline_width = 1.0;
                }
                if let Some(c) = parts.iter().find_map(|p| color(p, current)) {
                    s.outline_color = Some(c);
                }
            }
        }
        "outline-offset" => set!(outline_offset, px(v)),
        "text-decoration" | "text-decoration-line" => {
            let parts = split(v, ' ');
            if parts.contains(&"none") {
                s.text_underline = false;
                s.text_strikethrough = false;
            } else {
                s.text_underline = parts.contains(&"underline");
                s.text_strikethrough = parts.contains(&"line-through");
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
        | "border-block-start" | "border-inline-end" | "border-block-end"
        | "border-inline-start" | "border-width" | "border-color" | "border-style" => {
            let parts = split(v, ' ');
            let has_none = parts.iter().any(|p| matches!(*p, "none" | "hidden"));
            let width = if has_none {
                Some(0.)
            } else {
                parts.iter().find_map(|v| px(v))
            };
            let col = parts.iter().find_map(|v| color(v, current));
            let side = match name {
                "border-top" | "border-block-start" => Some(0),
                "border-right" | "border-inline-end" => Some(1),
                "border-bottom" | "border-block-end" => Some(2),
                "border-left" | "border-inline-start" => Some(3),
                _ => None,
            };
            if let Some(i) = side {
                let mut edges = s.border_edges();
                if let Some(w) = width {
                    match i {
                        0 => edges.top = w,
                        1 => edges.right = w,
                        2 => edges.bottom = w,
                        _ => edges.left = w,
                    };
                    s.border_widths = Some(edges);
                }
                if let Some(c) = col {
                    let mut cs = s.border_colors.unwrap_or([s.border_color; 4]);
                    cs[i] = Some(c);
                    s.border_colors = Some(cs);
                }
            } else {
                if let Some(w) = width {
                    s.border_width = w;
                    s.border_widths = None;
                }
                if let Some(c) = col {
                    s.border_color = Some(c);
                    s.border_colors = None;
                }
            }
        }
        _ if name.starts_with("padding")
            || name.starts_with("margin")
            || name == "inset"
            || name.starts_with("inset-") => {
            let parts = split(v, ' ');
            if parts.is_empty() || parts.len() > 4 {
                return false;
            }
            let mut vals = Vec::new();
            for p in &parts {
                let Some(l) = len(p) else {
                    return false;
                };
                vals.push(l);
            }
            let a = vals[0];
            let b = *vals.get(1).unwrap_or(&a);
            let c = *vals.get(2).unwrap_or(&a);
            let d = *vals.get(3).unwrap_or(&b);
            let values = [a, b, c, d];
            let sides: Vec<usize> = if name.ends_with("-top") {
                vec![0]
            } else if name.ends_with("-right") {
                vec![1]
            } else if name.ends_with("-bottom") {
                vec![2]
            } else if name.ends_with("-left") {
                vec![3]
            } else if name.ends_with("-inline") {
                vec![3, 1]
            } else if name.ends_with("-block") {
                vec![0, 2]
            } else if name.ends_with("-inline-start") {
                vec![3]
            } else if name.ends_with("-inline-end") {
                vec![1]
            } else if name.ends_with("-block-start") {
                vec![0]
            } else if name.ends_with("-block-end") {
                vec![2]
            } else {
                vec![0, 1, 2, 3]
            };
            for (j, i) in sides.iter().enumerate() {
                let l = if sides.len() == 4 {
                    values[*i]
                } else {
                    *vals.get(j).unwrap_or(&a)
                };
                if name == "inset" || name.starts_with("inset-") {
                    match i {
                        0 => s.inset_top = l,
                        1 => s.inset_right = l,
                        2 => s.inset_bottom = l,
                        _ => s.inset_left = l,
                    };
                    continue;
                }
                let (edges, pcts) = if name.starts_with("padding") {
                    (&mut s.padding, &mut s.padding_pct)
                } else {
                    (&mut s.margin, &mut s.margin_pct)
                };
                let n = match l {
                    Length::Px(n) => n,
                    _ => 0.,
                };
                match i {
                    0 => edges.top = n,
                    1 => edges.right = n,
                    2 => edges.bottom = n,
                    _ => edges.left = n,
                };
                pcts[*i] = match l {
                    Length::Percent(p) => Some(p),
                    _ => None,
                };
                if name.starts_with("margin") {
                    s.margin_auto[*i] = matches!(l, Length::Auto);
                }
            }
        }
        "container-type" => {
            s.container_type = match v.to_ascii_lowercase().as_str() {
                "inline-size" => crate::style::ContainerType::InlineSize,
                "size" => crate::style::ContainerType::Size,
                "normal" => crate::style::ContainerType::Normal,
                _ => return false,
            };
        }
        "container-name" => {
            let trimmed = v.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
                s.container_name = None;
            } else {
                s.container_name = Some(trimmed.split_whitespace().next().unwrap_or(trimmed).into());
            }
        }
        "container" => {
            if let Some((cname, ctype)) = v.split_once('/') {
                let cname = cname.trim();
                s.container_name = if cname.is_empty() || cname.eq_ignore_ascii_case("none") {
                    None
                } else {
                    Some(cname.split_whitespace().next().unwrap_or(cname).into())
                };
                s.container_type = match ctype.trim().to_ascii_lowercase().as_str() {
                    "inline-size" => crate::style::ContainerType::InlineSize,
                    "size" => crate::style::ContainerType::Size,
                    "normal" => crate::style::ContainerType::Normal,
                    _ => return false,
                };
            } else {
                let trimmed = v.trim();
                if trimmed.eq_ignore_ascii_case("inline-size") {
                    s.container_type = crate::style::ContainerType::InlineSize;
                } else if trimmed.eq_ignore_ascii_case("size") {
                    s.container_type = crate::style::ContainerType::Size;
                } else if trimmed.eq_ignore_ascii_case("normal") {
                    s.container_type = crate::style::ContainerType::Normal;
                } else {
                    s.container_name = Some(trimmed.split_whitespace().next().unwrap_or(trimmed).into());
                }
            }
        }
        "scrollbar-width" => {
            match v.to_ascii_lowercase().as_str() {
                "none" => s.scrollbar_hidden = true,
                "auto" | "thin" => s.scrollbar_hidden = false,
                _ => return false,
            }
        }
        "scrollbar-color" | "overscroll-behavior" | "overscroll-behavior-x" | "overscroll-behavior-y"
        | "scroll-snap-type" | "scroll-snap-align" | "scroll-snap-stop" => {}
        "clip-path" => {
            let low = v.trim();
            if low.eq_ignore_ascii_case("none") {
                s.clip_path = None;
            } else if let Some(cp) = parse_clip_path(low, env, font) {
                s.clip_path = Some(cp);
            } else {
                return false;
            }
        }
        _ => return false,
    }
    true
}

fn parse_clip_path(raw: &str, env: Environment, font: f32) -> Option<crate::style::ClipPath> {
    let s = raw.trim();
    let (func, rest) = s.split_once('(')?;
    let args = rest.strip_suffix(')')?.trim();
    match func.trim().to_ascii_lowercase().as_str() {
        "inset" => {
            let (box_part, radius) = if let Some((b, r)) = args.split_once("round") {
                (b.trim(), scalar(r.split_whitespace().next()?, env, font).unwrap_or(0.0).max(0.0))
            } else {
                (args, 0.0)
            };
            let vals: Vec<Length> = box_part
                .split_whitespace()
                .filter_map(|t| length(t, env, font))
                .collect();
            let (top, right, bottom, left) = match vals.as_slice() {
                [a] => (*a, *a, *a, *a),
                [v, h] => (*v, *h, *v, *h),
                [t, h, b] => (*t, *h, *b, *h),
                [t, r, b, l] => (*t, *r, *b, *l),
                _ => return None,
            };
            Some(crate::style::ClipPath::Inset { top, right, bottom, left, radius })
        }
        "circle" => {
            let (r_part, pos_part) = args.split_once("at").map_or((args, ""), |(a, b)| (a.trim(), b.trim()));
            let radius = if r_part.is_empty() || matches!(r_part, "closest-side" | "farthest-side") {
                None
            } else {
                Some(length(r_part, env, font)?)
            };
            let (cx, cy) = parse_clip_pos(pos_part, env, font);
            Some(crate::style::ClipPath::Circle { radius, cx, cy })
        }
        "ellipse" => {
            let (r_part, pos_part) = args.split_once("at").map_or((args, ""), |(a, b)| (a.trim(), b.trim()));
            let mut r_toks = r_part.split_whitespace();
            let rx = r_toks.next().and_then(|t| length(t, env, font));
            let ry = r_toks.next().and_then(|t| length(t, env, font));
            let (cx, cy) = parse_clip_pos(pos_part, env, font);
            Some(crate::style::ClipPath::Ellipse { rx, ry, cx, cy })
        }
        "polygon" => {
            let mut pts = Vec::new();
            for item in split(args, ',') {
                let t = item.trim();
                if matches!(t, "nonzero" | "evenodd") {
                    continue;
                }
                let mut parts = t.split_whitespace();
                let x = length(parts.next()?, env, font)?;
                let y = length(parts.next()?, env, font)?;
                pts.push((x, y));
            }
            if pts.len() >= 3 {
                Some(crate::style::ClipPath::Polygon(pts))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_clip_pos(raw: &str, env: Environment, font: f32) -> (Length, Length) {
    let toks: Vec<&str> = raw.split_whitespace().collect();
    let map_tok = |t: &str| match t {
        "left" | "top" => Some(Length::Percent(0.0)),
        "center" => Some(Length::Percent(50.0)),
        "right" | "bottom" => Some(Length::Percent(100.0)),
        _ => length(t, env, font),
    };
    match toks.as_slice() {
        [] => (Length::Percent(50.0), Length::Percent(50.0)),
        [a] => (map_tok(a).unwrap_or(Length::Percent(50.0)), Length::Percent(50.0)),
        [a, b, ..] => (
            map_tok(a).unwrap_or(Length::Percent(50.0)),
            map_tok(b).unwrap_or(Length::Percent(50.0)),
        ),
    }
}

/// Split optional leading container name from a `@container` condition prelude.
/// Example: `"card (min-width: 400px)"` -> `(Some("card"), "(min-width: 400px)")`.
pub fn split_container_query(raw: &str) -> (Option<&str>, &str) {
    let s = raw.trim();
    if s.starts_with('(') {
        return (None, s);
    }
    if let Some(paren) = s.find('(') {
        let head = s[..paren].trim();
        if !head.is_empty() && !matches!(head, "not" | "and" | "or") && !head.contains(char::is_whitespace) {
            return (Some(head), s[paren..].trim());
        }
    }
    (None, s)
}

fn eval_range_clause(expr: &str, env: Environment) -> Option<bool> {
    // Support CSS Media/Container Level 4 range syntax:
    //   `width >= 400px`, `400px <= width <= 800px`, `inline-size < 500px`, `block-size >= 200px`
    let mut tokens: Vec<&str> = Vec::new();
    let bytes = expr.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if i + 1 < bytes.len() && matches!(&expr[i..i + 2], "<=" | ">=") {
            tokens.push(&expr[i..i + 2]);
            i += 2;
        } else if matches!(bytes[i], b'<' | b'>' | b'=') {
            tokens.push(&expr[i..i + 1]);
            i += 1;
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'<' | b'>' | b'=')
            {
                i += 1;
            }
            tokens.push(&expr[start..i]);
        }
    }
    let dim_val = |tok: &str| -> Option<f32> {
        match tok {
            "width" | "inline-size" => Some(env.width),
            "height" | "block-size" => Some(env.height),
            _ => scalar(tok, env, 16.0),
        }
    };
    let cmp = |lhs: f32, op: &str, rhs: f32| -> Option<bool> {
        match op {
            "<" => Some(lhs < rhs),
            "<=" => Some(lhs <= rhs),
            ">" => Some(lhs > rhs),
            ">=" => Some(lhs >= rhs),
            "=" => Some((lhs - rhs).abs() < 0.5),
            _ => None,
        }
    };
    if tokens.len() == 3 {
        return cmp(dim_val(tokens[0])?, tokens[1], dim_val(tokens[2])?);
    }
    if tokens.len() == 5 {
        let a = dim_val(tokens[0])?;
        let b = dim_val(tokens[2])?;
        let c = dim_val(tokens[4])?;
        return Some(cmp(a, tokens[1], b)? && cmp(b, tokens[3], c)?);
    }
    None
}

pub fn condition(name: &str, raw: &str, env: Environment) -> bool {
    if name == "supports" {
        let v = raw.trim().trim_start_matches('(').trim_end_matches(')');
        return v
            .split_once(':')
            .is_some_and(|(n, v)| apply(&mut Style::default(), n.trim(), v.trim(), env));
    }
    split(raw, ',').iter().any(|query| {
        let q = query.trim();
        if q.starts_with("not ") || q == "print" {
            return false;
        }
        q.split(" and ").all(|part| {
            let part = part.trim();
            if matches!(part, "screen" | "all" | "") {
                return true;
            }
            let inner = part.trim_matches(['(', ')']).trim();
            if let Some(res) = eval_range_clause(inner, env) {
                return res;
            }
            let Some((n, v)) = inner.split_once(':') else {
                return false;
            };
            let v = v.trim();
            match n.trim() {
                "min-width" | "min-inline-size" => scalar(v, env, 16.).is_some_and(|n| env.width >= n),
                "max-width" | "max-inline-size" => scalar(v, env, 16.).is_some_and(|n| env.width <= n),
                "min-height" | "min-block-size" => scalar(v, env, 16.).is_some_and(|n| env.height >= n),
                "max-height" | "max-block-size" => scalar(v, env, 16.).is_some_and(|n| env.height <= n),
                "prefers-reduced-motion" => {
                    if v == "reduce" {
                        env.reduced_motion
                    } else {
                        !env.reduced_motion
                    }
                }
                "hover" | "any-hover" => {
                    if v == "hover" {
                        env.hover
                    } else {
                        !env.hover
                    }
                }
                "pointer" | "any-pointer" => {
                    if v == "fine" {
                        env.hover
                    } else {
                        !env.hover
                    }
                }
                _ => false,
            }
        })
    })
}
