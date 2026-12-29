//! Crisp physical-pixel text rasterization for `aeon-native`.
//!
//! Solves four compounding causes of soft/fuzzy text in default Vello + Parley rendering:
//! 1. Vello's built-in `draw_glyphs` hardcodes `SmoothMode::Lcd` + `preserve_linear_metrics: true`
//!    (disabling horizontal stem grid-fitting despite grayscale analytical AA). We hint directly
//!    with `skrifa` using `SmoothMode::Normal` + `preserve_linear_metrics: false` (`FT_LOAD_TARGET_NORMAL`).
//! 2. Vello only snaps glyph Y translation, leaving glyph X at arbitrary subpixel offsets. We snap
//!    both origin/baseline Y and every glyph X to exact physical device pixels.
//! 3. Vello composites analytical glyph coverage directly in sRGB space (`Rgba8Unorm`), which
//!    starves light-on-dark stems by >50% physical luminance at 50% coverage. We apply an
//!    asymmetric Skia/DirectWrite-style luminance-aware gamma curve to glyph coverage.
//! 4. Rasterized physical-pixel text strips are placed at exact 1:1 physical coordinates with
//!    `ImageQuality::Low` (nearest-neighbor `textureLoad`), eliminating resampling blur.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{
    DrawSettings, Engine, HintingInstance, HintingOptions, OutlineGlyphFormat, OutlinePen,
    SmoothMode, Target,
};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use vello::kurbo::{Affine, Rect as KurboRect};
use vello::peniko::{
    Blob, Color as PenikoColor, Fill, ImageAlphaType, ImageBrush, ImageData, ImageFormat,
    ImageQuality,
};
use vello::{Glyph, Scene};

const MAX_HINT_INSTANCES: usize = 16;
const MAX_CACHED_GLYPHS: usize = 4096;
const MAX_RASTER_PPEM: f32 = 72.0;
const SINGLE_STRIP_MAX_W: i32 = 1024;
const SINGLE_STRIP_MAX_H: i32 = 256;
const LINE_STRIP_MAX_W: i32 = 2048;
const LINE_STRIP_MAX_H: i32 = 512;

/// FreeType `FT_LOAD_TARGET_NORMAL` equivalent: grid-fits both vertical and horizontal stems.
const CRISP_HINTING_OPTIONS: HintingOptions = HintingOptions {
    engine: Engine::AutoFallback,
    target: Target::Smooth {
        mode: SmoothMode::Normal,
        symmetric_rendering: false,
        preserve_linear_metrics: false,
    },
};

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct GlyphMaskKey {
    font_id: u64,
    font_index: u32,
    glyph_id: u32,
    ppem_q: u32,
    skew_q: i16,
    embolden: bool,
    coords_hash: u64,
}

struct CachedGlyphMask {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    data: Vec<u8>,
    last_used: u64,
}

struct HintEntry {
    font_id: u64,
    font_index: u32,
    ppem_bits: u32,
    coords_hash: u64,
    instance: HintingInstance,
    last_used: u64,
}

#[derive(Default)]
struct TextRasterCache {
    serial: u64,
    glyf_hints: Vec<HintEntry>,
    cff_hints: Vec<HintEntry>,
    glyphs: HashMap<GlyphMaskKey, CachedGlyphMask>,
    scratch: zeno::Scratch,
    cmd_buf: Vec<zeno::Command>,
}

struct ZenoPen<'a> {
    cmds: &'a mut Vec<zeno::Command>,
    skew_tan: f32,
}

impl<'a> ZenoPen<'a> {
    #[inline]
    fn pt(&self, x: f32, y: f32) -> zeno::Vector {
        let sx = if self.skew_tan != 0.0 {
            x + y * self.skew_tan
        } else {
            x
        };
        zeno::Vector::new(sx, -y)
    }
}

impl OutlinePen for ZenoPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.cmds.push(zeno::Command::MoveTo(p));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.cmds.push(zeno::Command::LineTo(p));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let c = self.pt(cx0, cy0);
        let p = self.pt(x, y);
        self.cmds.push(zeno::Command::QuadTo(c, p));
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let c0 = self.pt(cx0, cy0);
        let c1 = self.pt(cx1, cy1);
        let p = self.pt(x, y);
        self.cmds.push(zeno::Command::CurveTo(c0, c1, p));
    }

    fn close(&mut self) {
        self.cmds.push(zeno::Command::Close);
    }
}

#[derive(Copy, Clone)]
struct PendingGlyph {
    key: GlyphMaskKey,
    gx: i32,
    gy: i32,
    fg: [u8; 4],
}

thread_local! {
    static RASTER_CACHE: RefCell<TextRasterCache> = RefCell::new(TextRasterCache::default());
}

#[inline]
fn hash_coords(coords: &[i16]) -> u64 {
    if coords.is_empty() {
        return 0;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    coords.hash(&mut h);
    h.finish()
}

#[inline]
fn apply_opacity_rgba(rgba: [u8; 4], opacity: f32) -> [u8; 4] {
    let a = ((rgba[3] as f32) * opacity.clamp(0.0, 1.0)).round() as u8;
    [rgba[0], rgba[1], rgba[2], a]
}

/// Build a 256-entry luminance-aware gamma-corrected alpha lookup table for `fg`.
///
/// Light text on dark surfaces suffers severe sRGB luminance loss at partial coverage
/// (`0.5^2.2 = 0.218`); boosting coverage with `gamma = 1.75` restores balanced perceptual
/// weight. Dark text on light surfaces gets a gentle `gamma = 1.15` de-bloat so stems stay
/// full-weight without muddy halos.
fn build_gamma_lut(fg: [u8; 4]) -> [u8; 256] {
    let mut lut = [0u8; 256];
    if fg[3] == 0 {
        return lut;
    }
    let luma = (0.2126 * fg[0] as f32 + 0.7152 * fg[1] as f32 + 0.0722 * fg[2] as f32) / 255.0;
    // Only boost coverage for truly light foregrounds (intended for dark surfaces).
    // Mid-grey text on light surfaces (e.g. #6b7280, luma ~0.44) must stay on the
    // crisp dark curve instead of picking up the light-on-dark bloat boost.
    let t = ((luma - 0.55) / (0.85 - 0.55)).clamp(0.0, 1.0);
    let light_weight = t * t * (3.0 - 2.0 * t);
    let fg_alpha = fg[3] as f32 / 255.0;
    let inv_light = 1.0 / 1.75_f32;
    let inv_dark = 1.0 / 1.15_f32;
    lut[255] = fg[3];
    for (cov_u8, slot) in lut.iter_mut().enumerate().take(255).skip(1) {
        let cov = cov_u8 as f32 / 255.0;
        let a_light = cov.powf(inv_light);
        let a_dark = 1.0 - (1.0 - cov).powf(inv_dark);
        let adjusted = a_dark * (1.0 - light_weight) + a_light * light_weight;
        *slot = ((adjusted * fg_alpha).clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    lut
}

impl TextRasterCache {
    fn get_or_rasterize(
        &mut self,
        key: GlyphMaskKey,
        font_ref: &FontRef<'_>,
        outlines: &skrifa::outline::OutlineGlyphCollection<'_>,
        ppem: f32,
        skew_deg: f32,
        coords: &[NormalizedCoord],
    ) -> Option<(i32, i32, u32, u32)> {
        self.serial = self.serial.wrapping_add(1);
        let serial = self.serial;
        if let Some(entry) = self.glyphs.get_mut(&key) {
            entry.last_used = serial;
            return Some((entry.left, entry.top, entry.width, entry.height));
        }

        let outline = outlines.get(GlyphId::new(key.glyph_id))?;
        let size = Size::new(ppem);
        let location = LocationRef::new(coords);
        let ppem_bits = ppem.to_bits();

        let hinter_idx = if let Some(format) = outlines.format() {
            let pool = match format {
                OutlineGlyphFormat::Glyf => &mut self.glyf_hints,
                OutlineGlyphFormat::Cff | OutlineGlyphFormat::Cff2 => &mut self.cff_hints,
            };
            if let Some(pos) = pool.iter().position(|e| {
                e.font_id == key.font_id
                    && e.font_index == key.font_index
                    && e.ppem_bits == ppem_bits
                    && e.coords_hash == key.coords_hash
            }) {
                pool[pos].last_used = serial;
                Some((format, pos))
            } else if pool.len() < MAX_HINT_INSTANCES {
                if let Ok(instance) =
                    HintingInstance::new(outlines, size, location, CRISP_HINTING_OPTIONS)
                {
                    let pos = pool.len();
                    pool.push(HintEntry {
                        font_id: key.font_id,
                        font_index: key.font_index,
                        ppem_bits,
                        coords_hash: key.coords_hash,
                        instance,
                        last_used: serial,
                    });
                    Some((format, pos))
                } else {
                    None
                }
            } else if let Some((pos, _)) =
                pool.iter().enumerate().min_by_key(|(_, e)| e.last_used)
            {
                if pool[pos]
                    .instance
                    .reconfigure(outlines, size, location, CRISP_HINTING_OPTIONS)
                    .is_ok()
                {
                    pool[pos].font_id = key.font_id;
                    pool[pos].font_index = key.font_index;
                    pool[pos].ppem_bits = ppem_bits;
                    pool[pos].coords_hash = key.coords_hash;
                    pool[pos].last_used = serial;
                    Some((format, pos))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let _ = font_ref;
        self.cmd_buf.clear();
        let skew_tan = if skew_deg.abs() > 0.01 {
            skew_deg.to_radians().tan()
        } else {
            0.0
        };
        let draw_ok = {
            let mut pen = ZenoPen {
                cmds: &mut self.cmd_buf,
                skew_tan,
            };
            let draw_settings = match hinter_idx {
                Some((OutlineGlyphFormat::Glyf, pos)) => {
                    DrawSettings::hinted(&self.glyf_hints[pos].instance, false)
                }
                Some((OutlineGlyphFormat::Cff | OutlineGlyphFormat::Cff2, pos)) => {
                    DrawSettings::hinted(&self.cff_hints[pos].instance, false)
                }
                None => DrawSettings::unhinted(size, location),
            };
            outline.draw(draw_settings, &mut pen).is_ok()
        };
        if !draw_ok {
            return None;
        }

        let (left, top, width, height, data) = if self.cmd_buf.is_empty() {
            (0, 0, 0, 0, Vec::new())
        } else {
            let (mut mask, pl) = zeno::Mask::with_scratch(&self.cmd_buf, &mut self.scratch)
                .format(zeno::Format::Alpha)
                .render();
            if key.embolden && pl.width > 0 && pl.height > 0 {
                // Lightweight horizontal faux-bold: smear coverage 1px right at 65% strength.
                let w = pl.width as usize;
                let h = pl.height as usize;
                let new_w = w + 1;
                let mut bold = vec![0u8; new_w * h];
                for row in 0..h {
                    for col in 0..w {
                        let c = mask[row * w + col];
                        let dst0 = row * new_w + col;
                        bold[dst0] = bold[dst0].max(c);
                        let shifted = ((c as u16 * 166) / 255) as u8;
                        bold[dst0 + 1] = bold[dst0 + 1].max(shifted);
                    }
                }
                mask = bold;
                (pl.left, pl.top, pl.width + 1, pl.height, mask)
            } else {
                (pl.left, pl.top, pl.width, pl.height, mask)
            }
        };

        if self.glyphs.len() >= MAX_CACHED_GLYPHS {
            // Evict oldest 25% of entries in O(N) to keep cache bounded and amortized O(1).
            let cutoff_rank = self.glyphs.len() / 4;
            let mut ages: Vec<u64> = self.glyphs.values().map(|e| e.last_used).collect();
            ages.select_nth_unstable(cutoff_rank);
            let threshold = ages[cutoff_rank];
            self.glyphs.retain(|_, e| e.last_used > threshold);
        }

        self.glyphs.insert(
            key,
            CachedGlyphMask {
                left,
                top,
                width,
                height,
                data,
                last_used: serial,
            },
        );
        Some((left, top, width, height))
    }
}

#[inline]
fn blend_pixel(dst: &mut [u8], fg: [u8; 4], alpha: u8) {
    if alpha == 0 {
        return;
    }
    let dst_a = dst[3];
    if dst_a == 0 {
        dst[0] = fg[0];
        dst[1] = fg[1];
        dst[2] = fg[2];
        dst[3] = alpha;
    } else if dst[0] == fg[0] && dst[1] == fg[1] && dst[2] == fg[2] {
        if alpha > dst_a {
            dst[3] = alpha;
        }
    } else {
        let sa = alpha as f32 / 255.0;
        let da = dst_a as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a > 0.0 {
            let inv = 1.0 / out_a;
            let da_rem = da * (1.0 - sa);
            dst[0] = ((fg[0] as f32 * sa + dst[0] as f32 * da_rem) * inv).round() as u8;
            dst[1] = ((fg[1] as f32 * sa + dst[1] as f32 * da_rem) * inv).round() as u8;
            dst[2] = ((fg[2] as f32 * sa + dst[2] as f32 * da_rem) * inv).round() as u8;
            dst[3] = (out_a * 255.0).round().min(255.0) as u8;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_vector_run(
    scene: &mut Scene,
    font: &vello::peniko::FontData,
    brush: PenikoColor,
    font_size: f32,
    glyph_xform: Option<Affine>,
    coords: &[i16],
    origin_x: f64,
    origin_y: f64,
    sf: f32,
    snap_physical: bool,
    glyphs: impl Iterator<Item = Glyph>,
) {
    let base_transform = if snap_physical {
        let inv_sf = 1.0 / f64::from(sf);
        Affine::translate((
            (origin_x * f64::from(sf)).round() * inv_sf,
            (origin_y * f64::from(sf)).round() * inv_sf,
        ))
    } else {
        Affine::translate((origin_x, origin_y))
    };
    scene
        .draw_glyphs(font)
        .brush(brush)
        .hint(true)
        .transform(base_transform)
        .glyph_transform(glyph_xform)
        .font_size(font_size)
        .normalized_coords(coords)
        .draw(Fill::NonZero, glyphs);
}

#[allow(clippy::too_many_arguments)]
fn paint_decorations(
    scene: &mut Scene,
    brush: PenikoColor,
    origin_x: f64,
    origin_y: f64,
    start_x: f32,
    end_x: f32,
    baseline: f32,
    font_size: f32,
    sf: f32,
    underline: bool,
    strikethrough: bool,
) {
    if !(underline || strikethrough) || end_x <= start_x {
        return;
    }
    let sf64 = f64::from(sf);
    let inv_sf = 1.0 / sf64;
    let thickness_phys = (f64::from(font_size) * 0.075 * sf64).round().max(1.0);
    let thickness = thickness_phys * inv_sf;
    let x0 = ((origin_x + f64::from(start_x)) * sf64).round() * inv_sf;
    let x1 = ((origin_x + f64::from(end_x)) * sf64).round() * inv_sf;
    let base_y_phys = ((origin_y + f64::from(baseline)) * sf64).round();
    if underline {
        let uy_phys = base_y_phys + (f64::from(font_size) * 0.14 * sf64).round().max(1.5 * sf64).round();
        let uy = uy_phys * inv_sf;
        let line_rect = KurboRect::new(x0, uy, x1, uy + thickness);
        scene.fill(Fill::NonZero, Affine::IDENTITY, brush, None, &line_rect);
    }
    if strikethrough {
        let sy_phys = base_y_phys - (f64::from(font_size) * 0.30 * sf64).round();
        let sy = sy_phys * inv_sf;
        let line_rect = KurboRect::new(x0, sy, x1, sy + thickness);
        scene.fill(Fill::NonZero, Affine::IDENTITY, brush, None, &line_rect);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_raster_strip(
    scene: &mut Scene,
    cache: &TextRasterCache,
    pending: &[PendingGlyph],
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
    sf: f32,
) {
    if pending.is_empty() || max_x <= min_x || max_y <= min_y {
        return;
    }
    let bw = (max_x - min_x) as u32;
    let bh = (max_y - min_y) as u32;
    let mut buf = vec![0u8; (bw as usize) * (bh as usize) * 4];

    let mut last_fg: Option<[u8; 4]> = None;
    let mut lut = [0u8; 256];

    for pg in pending {
        let Some(mask) = cache.glyphs.get(&pg.key) else {
            continue;
        };
        if mask.width == 0 || mask.height == 0 {
            continue;
        }
        if last_fg != Some(pg.fg) {
            lut = build_gamma_lut(pg.fg);
            last_fg = Some(pg.fg);
        }
        let base_x = pg.gx + mask.left - min_x;
        let base_y = pg.gy + mask.top - min_y;
        let mw = mask.width as usize;
        let mh = mask.height as usize;
        for my in 0..mh {
            let dy = base_y + my as i32;
            if dy < 0 || dy >= bh as i32 {
                continue;
            }
            let dst_row = (dy as usize) * (bw as usize);
            let src_row = my * mw;
            for mx in 0..mw {
                let dx = base_x + mx as i32;
                if dx < 0 || dx >= bw as i32 {
                    continue;
                }
                let cov = mask.data[src_row + mx];
                if cov == 0 {
                    continue;
                }
                let a = lut[cov as usize];
                if a == 0 {
                    continue;
                }
                let idx = (dst_row + dx as usize) * 4;
                blend_pixel(&mut buf[idx..idx + 4], pg.fg, a);
            }
        }
    }

    let img = ImageData {
        data: Blob::new(Arc::new(buf)),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width: bw,
        height: bh,
    };
    let brush = ImageBrush::new(img).with_quality(ImageQuality::Low);
    let inv_sf = 1.0 / f64::from(sf);
    let transform = Affine::translate((f64::from(min_x) * inv_sf, f64::from(min_y) * inv_sf))
        * Affine::scale(inv_sf);
    scene.draw_image(&brush, transform);
}

#[allow(clippy::too_many_arguments)]
fn paint_lines_raster(
    scene: &mut Scene,
    text_layout: &parley::Layout<[u8; 4]>,
    origin_x: f64,
    origin_y: f64,
    opacity: f32,
    sf: f32,
    clip: Option<KurboRect>,
    single_strip: bool,
    underline: bool,
    strikethrough: bool,
) {
    let sf64 = f64::from(sf);
    let inv_sf = 1.0 / sf64;
    let ox_phys = (origin_x * sf64).round() as i32;
    let oy_phys = (origin_y * sf64).round() as i32;

    RASTER_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let mut pending: Vec<PendingGlyph> = Vec::new();
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut coords_buf: Vec<NormalizedCoord> = Vec::new();
        let mut fallback_glyphs: Vec<Glyph> = Vec::new();

        for line in text_layout.lines() {
            if let Some(c) = clip {
                let metrics = line.metrics();
                let line_top = origin_y + f64::from(metrics.min_coord);
                let line_bot = origin_y + f64::from(metrics.max_coord);
                if line_bot < c.y0 - 4.0 || line_top > c.y1 + 4.0 {
                    continue;
                }
            }

            if !single_strip {
                pending.clear();
                min_x = i32::MAX;
                min_y = i32::MAX;
                max_x = i32::MIN;
                max_y = i32::MIN;
            }

            for item in line.items() {
                let parley::PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                    continue;
                };
                let brush_rgba = apply_opacity_rgba(glyph_run.style().brush, opacity);
                if brush_rgba[3] == 0 {
                    continue;
                }
                let brush = PenikoColor::from_rgba8(
                    brush_rgba[0],
                    brush_rgba[1],
                    brush_rgba[2],
                    brush_rgba[3],
                );

                let run = glyph_run.run();
                let font = run.font();
                let font_size = run.font_size();
                let ppem = font_size * sf;
                let synthesis = run.synthesis();
                let skew_deg = synthesis.skew().unwrap_or(0.0);
                let embolden = synthesis.embolden();
                let glyph_xform = synthesis
                    .skew()
                    .map(|angle| Affine::skew(angle.to_radians().tan() as f64, 0.0));
                let raw_coords = run.normalized_coords();

                let mut x = glyph_run.offset();
                let y = glyph_run.baseline();
                let start_x = x;
                let baseline_phys = oy_phys + (f64::from(y) * sf64).round() as i32;

                let font_ref_opt = if ppem <= MAX_RASTER_PPEM && ppem > 0.0 {
                    FontRef::from_index(font.data.as_ref(), font.index).ok()
                } else {
                    None
                };

                if let Some(font_ref) = font_ref_opt {
                    let outlines = font_ref.outline_glyphs();
                    let color_glyphs = font_ref.color_glyphs();
                    let font_id = font.data.id();
                    let font_index = font.index;
                    let ppem_q = (ppem * 16.0).round() as u32;
                    let ppem_eff = ppem_q as f32 / 16.0;
                    let skew_q = (skew_deg * 100.0).round() as i16;
                    let coords_hash = hash_coords(raw_coords);
                    coords_buf.clear();
                    coords_buf.extend(
                        raw_coords
                            .iter()
                            .map(|&v| NormalizedCoord::from_bits(v)),
                    );
                    fallback_glyphs.clear();

                    for glyph in glyph_run.glyphs() {
                        let gx_phys = ox_phys + (f64::from(x + glyph.x) * sf64).round() as i32;
                        let gy_phys = baseline_phys - (f64::from(glyph.y) * sf64).round() as i32;
                        x += glyph.advance;

                        let gid = GlyphId::new(glyph.id);
                        if color_glyphs.get(gid).is_some() || outlines.get(gid).is_none() {
                            fallback_glyphs.push(Glyph {
                                id: glyph.id,
                                x: ((gx_phys - ox_phys) as f64 * inv_sf) as f32,
                                y: ((gy_phys - oy_phys) as f64 * inv_sf) as f32,
                            });
                            continue;
                        }

                        let key = GlyphMaskKey {
                            font_id,
                            font_index,
                            glyph_id: glyph.id,
                            ppem_q,
                            skew_q,
                            embolden,
                            coords_hash,
                        };
                        if let Some((left, top, w, h)) = cache.get_or_rasterize(
                            key,
                            &font_ref,
                            &outlines,
                            ppem_eff,
                            skew_deg,
                            &coords_buf,
                        ) {
                            if w > 0 && h > 0 {
                                let x0 = gx_phys + left;
                                let y0 = gy_phys + top;
                                min_x = min_x.min(x0);
                                min_y = min_y.min(y0);
                                max_x = max_x.max(x0 + w as i32);
                                max_y = max_y.max(y0 + h as i32);
                                pending.push(PendingGlyph {
                                    key,
                                    gx: gx_phys,
                                    gy: gy_phys,
                                    fg: brush_rgba,
                                });
                            }
                        } else {
                            fallback_glyphs.push(Glyph {
                                id: glyph.id,
                                x: ((gx_phys - ox_phys) as f64 * inv_sf) as f32,
                                y: ((gy_phys - oy_phys) as f64 * inv_sf) as f32,
                            });
                        }
                    }

                    if !fallback_glyphs.is_empty() {
                        paint_vector_run(
                            scene,
                            font,
                            brush,
                            font_size,
                            glyph_xform,
                            raw_coords,
                            origin_x,
                            origin_y,
                            sf,
                            true,
                            fallback_glyphs.iter().copied(),
                        );
                    }
                } else {
                    // Very large display text (>72px physical) uses crisp vector paths.
                    paint_vector_run(
                        scene,
                        font,
                        brush,
                        font_size,
                        glyph_xform,
                        raw_coords,
                        origin_x,
                        origin_y,
                        sf,
                        true,
                        glyph_run.glyphs().map(|glyph| {
                            let gx = ((f64::from(x + glyph.x) * sf64).round() * inv_sf) as f32;
                            let gy = ((f64::from(y - glyph.y) * sf64).round() * inv_sf) as f32;
                            x += glyph.advance;
                            Glyph {
                                id: glyph.id,
                                x: gx,
                                y: gy,
                            }
                        }),
                    );
                }

                paint_decorations(
                    scene,
                    brush,
                    origin_x,
                    origin_y,
                    start_x,
                    x,
                    y,
                    font_size,
                    sf,
                    underline,
                    strikethrough,
                );
            }

            if !single_strip && !pending.is_empty() {
                let strip_w = max_x.saturating_sub(min_x);
                let strip_h = max_y.saturating_sub(min_y);
                if strip_w > 0 && strip_h > 0 && strip_w <= LINE_STRIP_MAX_W && strip_h <= LINE_STRIP_MAX_H {
                    emit_raster_strip(scene, &cache, &pending, min_x, min_y, max_x, max_y, sf);
                } else {
                    // Oversized single line fallback: emit vector runs for this line.
                    paint_single_line_vector(scene, &line, origin_x, origin_y, opacity, sf, true);
                }
            }
        }

        if single_strip && !pending.is_empty() {
            let strip_w = max_x.saturating_sub(min_x);
            let strip_h = max_y.saturating_sub(min_y);
            if strip_w > 0 && strip_h > 0 && strip_w <= LINE_STRIP_MAX_W && strip_h <= LINE_STRIP_MAX_H {
                emit_raster_strip(scene, &cache, &pending, min_x, min_y, max_x, max_y, sf);
            } else {
                for line in text_layout.lines() {
                    paint_single_line_vector(scene, &line, origin_x, origin_y, opacity, sf, true);
                }
            }
        }
    });
}

fn paint_single_line_vector(
    scene: &mut Scene,
    line: &parley::Line<'_, [u8; 4]>,
    origin_x: f64,
    origin_y: f64,
    opacity: f32,
    sf: f32,
    snap_physical: bool,
) {
    let sf64 = f64::from(sf);
    let inv_sf = 1.0 / sf64;
    for item in line.items() {
        let parley::PositionedLayoutItem::GlyphRun(glyph_run) = item else {
            continue;
        };
        let brush_rgba = apply_opacity_rgba(glyph_run.style().brush, opacity);
        if brush_rgba[3] == 0 {
            continue;
        }
        let brush = PenikoColor::from_rgba8(
            brush_rgba[0],
            brush_rgba[1],
            brush_rgba[2],
            brush_rgba[3],
        );
        let run = glyph_run.run();
        let font = run.font();
        let font_size = run.font_size();
        let glyph_xform = run
            .synthesis()
            .skew()
            .map(|angle| Affine::skew(angle.to_radians().tan() as f64, 0.0));
        let coords = run.normalized_coords();
        let mut x = glyph_run.offset();
        let y = glyph_run.baseline();
        paint_vector_run(
            scene,
            font,
            brush,
            font_size,
            glyph_xform,
            coords,
            origin_x,
            origin_y,
            sf,
            snap_physical,
            glyph_run.glyphs().map(|glyph| {
                let gx = if snap_physical {
                    ((f64::from(x + glyph.x) * sf64).round() * inv_sf) as f32
                } else {
                    x + glyph.x
                };
                let gy = if snap_physical {
                    ((f64::from(y - glyph.y) * sf64).round() * inv_sf) as f32
                } else {
                    y - glyph.y
                };
                x += glyph.advance;
                Glyph {
                    id: glyph.id,
                    x: gx,
                    y: gy,
                }
            }),
        );
    }
}

/// Paint a shaped Parley text layout with physical-pixel stem hinting and gamma-corrected alpha.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_crisp_text_layout(
    scene: &mut Scene,
    text_layout: &parley::Layout<[u8; 4]>,
    origin_x: f64,
    origin_y: f64,
    opacity: f32,
    scale_factor: f32,
    clip: Option<KurboRect>,
    transformed: bool,
    underline: bool,
    strikethrough: bool,
) {
    let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };

    if transformed {
        for line in text_layout.lines() {
            paint_single_line_vector(scene, &line, origin_x, origin_y, opacity, sf, false);
            if underline || strikethrough {
                for item in line.items() {
                    if let parley::PositionedLayoutItem::GlyphRun(gr) = item {
                        let brush_rgba = apply_opacity_rgba(gr.style().brush, opacity);
                        if brush_rgba[3] == 0 {
                            continue;
                        }
                        let brush = PenikoColor::from_rgba8(
                            brush_rgba[0],
                            brush_rgba[1],
                            brush_rgba[2],
                            brush_rgba[3],
                        );
                        let mut x = gr.offset();
                        let start_x = x;
                        for g in gr.glyphs() {
                            x += g.advance;
                        }
                        paint_decorations(
                            scene,
                            brush,
                            origin_x,
                            origin_y,
                            start_x,
                            x,
                            gr.baseline(),
                            gr.run().font_size(),
                            sf,
                            underline,
                            strikethrough,
                        );
                    }
                }
            }
        }
        return;
    }

    let w_phys = (text_layout.width() * sf).ceil() as i32;
    let h_phys = (text_layout.height() * sf).ceil() as i32;
    let single_strip = w_phys <= SINGLE_STRIP_MAX_W && h_phys <= SINGLE_STRIP_MAX_H;
    paint_lines_raster(
        scene,
        text_layout,
        origin_x,
        origin_y,
        opacity,
        sf,
        clip,
        single_strip,
        underline,
        strikethrough,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamma_lut_boosts_light_text_and_stays_monotonic() {
        let white_lut = build_gamma_lut([244, 246, 250, 255]);
        let grey_lut = build_gamma_lut([107, 114, 128, 255]);
        let black_lut = build_gamma_lut([17, 24, 39, 255]);
        assert_eq!(white_lut[0], 0);
        assert_eq!(white_lut[255], 255);
        assert_eq!(grey_lut[0], 0);
        assert_eq!(grey_lut[255], 255);
        assert_eq!(black_lut[0], 0);
        assert_eq!(black_lut[255], 255);
        // 50% coverage light text is boosted above 128 to counter sRGB gamma darkening.
        assert!(white_lut[128] > 160, "expected light text boost, got {}", white_lut[128]);
        // Mid-grey subtitles on light backgrounds stay on the crisp dark curve.
        assert_eq!(grey_lut[128], black_lut[128], "expected mid-grey text to match dark de-bloat");
        // 50% coverage dark text is gently reduced below 128 to prevent muddy halos.
        assert!(black_lut[128] < 128 && black_lut[128] > 100, "expected gentle dark de-bloat, got {}", black_lut[128]);
        for i in 1..256 {
            assert!(white_lut[i] >= white_lut[i - 1]);
            assert!(grey_lut[i] >= grey_lut[i - 1]);
            assert!(black_lut[i] >= black_lut[i - 1]);
        }
    }

    #[test]
    fn transformed_text_falls_back_to_vector_glyph_runs() {
        let mut font_cx = parley::FontContext::new();
        let mut layout_cx: parley::LayoutContext<[u8; 4]> = parley::LayoutContext::new();
        let mut builder = layout_cx.ranged_builder(&mut font_cx, "Aeon", 1.0, true);
        builder.push_default(parley::StyleProperty::FontSize(14.0));
        builder.push_default(parley::StyleProperty::Brush([240, 240, 240, 255]));
        let mut tl = builder.build("Aeon");
        tl.break_all_lines(Some(200.0));
        tl.align(Some(200.0), parley::Alignment::Start, parley::AlignmentOptions::default());

        let mut scene = Scene::new();
        paint_crisp_text_layout(&mut scene, &tl, 10.0, 10.0, 1.0, 1.25, None, true, false, false);
        assert!(!scene.encoding().resources.glyph_runs.is_empty());
    }
}
