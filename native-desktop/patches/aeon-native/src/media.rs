//! Typed, predecoded media. Fetching, policy, decoding and cache ownership stay
//! outside the renderer and must run off the UI thread. Never attach encoded
//! untrusted bytes or opaque external payloads to the scene tree.

use std::sync::{Arc, OnceLock};
use peniko::{Blob, ImageAlphaType, ImageData, ImageFormat, ImageQuality};

/// Per-image ceiling, not a cache budget. The caller must bound total live media.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE_EDGE: u32 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    InvalidDimensions,
    InvalidByteLength,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageFit {
    #[default]
    Contain,
    Cover,
    Fill,
}

/// Immutable pixels shared by Dioxus, the arena and Vello without byte copies.
/// Debug intentionally excludes pixels.
#[derive(Clone)]
pub struct ImagePixels {
    base: ImageData,
    mips: Arc<OnceLock<Vec<ImageData>>>,
}

impl PartialEq for ImagePixels {
    fn eq(&self, other: &Self) -> bool {
        self.base == other.base
    }
}

impl std::fmt::Debug for ImagePixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePixels")
            .field("width", &self.width()).field("height", &self.height()).finish()
    }
}

impl ImagePixels {
    /// Straight-alpha sRGB RGBA8. Validate dimensions before decoding/allocating
    /// at the source as well; this boundary validates only the final resource.
    pub fn rgba8(width: u32, height: u32, bytes: Vec<u8>) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > MAX_IMAGE_EDGE || height > MAX_IMAGE_EDGE {
            return Err(ImageError::InvalidDimensions);
        }
        let len = ImageFormat::Rgba8.size_in_bytes(width, height)
            .filter(|&len| len <= MAX_IMAGE_BYTES)
            .ok_or(ImageError::InvalidDimensions)?;
        if bytes.len() != len {
            return Err(ImageError::InvalidByteLength);
        }
        Ok(Self {
            base: ImageData {
                data: Blob::new(Arc::new(bytes)),
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::Alpha,
                width,
                height,
            },
            mips: Arc::new(OnceLock::new()),
        })
    }

    pub fn width(&self) -> u32 { self.base.width }
    pub fn height(&self) -> u32 { self.base.height }
    pub(crate) fn blob_id(&self) -> u64 { self.base.data.id() }

    /// Choose a cached mip level so Vello's 2x2 bilinear filter stays within the
    /// Nyquist limit (downscale ratio <= 2x) without blurring `ImageQuality::Low`.
    pub(crate) fn mip_for_size(&self, target_width: f64, target_height: f64, quality: ImageQuality) -> &ImageData {
        if quality == ImageQuality::Low
            || !target_width.is_finite()
            || !target_height.is_finite()
            || target_width <= 0.0
            || target_height <= 0.0
            || (self.base.width <= 1 && self.base.height <= 1)
        {
            return &self.base;
        }
        let next_w = (self.base.width / 2).max(1);
        let next_h = (self.base.height / 2).max(1);
        if f64::from(next_w) < target_width || f64::from(next_h) < target_height {
            return &self.base;
        }
        let mips = self.mips.get_or_init(|| build_mip_chain(&self.base));
        let mut best = &self.base;
        for mip in mips {
            if f64::from(mip.width) >= target_width && f64::from(mip.height) >= target_height {
                best = mip;
            } else {
                break;
            }
        }
        best
    }
}

fn srgb_to_linear_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let s = i as f32 / 255.0;
            if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        })
    })
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let c = v.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

fn downsample_half_rgba8(src: &[u8], src_w: u32, src_h: u32) -> (u32, u32, Vec<u8>) {
    let dst_w = (src_w / 2).max(1);
    let dst_h = (src_h / 2).max(1);
    let lut = srgb_to_linear_lut();
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let even = src_w == dst_w * 2 && src_h == dst_h * 2;
    if even {
        for dy in 0..dst_h {
            let sy0 = (dy * 2) as usize;
            for dx in 0..dst_w {
                let sx0 = (dx * 2) as usize;
                let mut r = 0.0f32;
                let mut g = 0.0f32;
                let mut b = 0.0f32;
                let mut a = 0.0f32;
                for oy in 0..2 {
                    let row = (sy0 + oy) * src_w as usize;
                    for ox in 0..2 {
                        let i = (row + sx0 + ox) * 4;
                        let alpha = src[i + 3] as f32 / 255.0;
                        if alpha > 0.0 {
                            r += lut[src[i] as usize] * alpha;
                            g += lut[src[i + 1] as usize] * alpha;
                            b += lut[src[i + 2] as usize] * alpha;
                            a += alpha;
                        }
                    }
                }
                let o = ((dy * dst_w + dx) as usize) * 4;
                if a > 0.0 {
                    out[o] = linear_to_srgb_u8(r / a);
                    out[o + 1] = linear_to_srgb_u8(g / a);
                    out[o + 2] = linear_to_srgb_u8(b / a);
                    out[o + 3] = ((a * 0.25) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
        }
    } else {
        let scale_x = src_w as f32 / dst_w as f32;
        let scale_y = src_h as f32 / dst_h as f32;
        let inv_area = 1.0 / (scale_x * scale_y);
        for dy in 0..dst_h {
            let y0 = dy as f32 * scale_y;
            let y1 = (dy + 1) as f32 * scale_y;
            let sy_start = y0.floor() as u32;
            let sy_end = (y1.ceil() as u32).min(src_h);
            for dx in 0..dst_w {
                let x0 = dx as f32 * scale_x;
                let x1 = (dx + 1) as f32 * scale_x;
                let sx_start = x0.floor() as u32;
                let sx_end = (x1.ceil() as u32).min(src_w);
                let mut r = 0.0f32;
                let mut g = 0.0f32;
                let mut b = 0.0f32;
                let mut a = 0.0f32;
                for sy in sy_start..sy_end {
                    let wy = ((sy + 1) as f32).min(y1) - (sy as f32).max(y0);
                    if wy <= 0.0 { continue; }
                    let row = sy as usize * src_w as usize;
                    for sx in sx_start..sx_end {
                        let wx = ((sx + 1) as f32).min(x1) - (sx as f32).max(x0);
                        if wx <= 0.0 { continue; }
                        let w = wx * wy;
                        let i = (row + sx as usize) * 4;
                        let alpha = src[i + 3] as f32 / 255.0;
                        if alpha > 0.0 {
                            let wa = w * alpha;
                            r += lut[src[i] as usize] * wa;
                            g += lut[src[i + 1] as usize] * wa;
                            b += lut[src[i + 2] as usize] * wa;
                            a += wa;
                        }
                    }
                }
                let o = ((dy * dst_w + dx) as usize) * 4;
                if a > 0.0 {
                    out[o] = linear_to_srgb_u8(r / a);
                    out[o + 1] = linear_to_srgb_u8(g / a);
                    out[o + 2] = linear_to_srgb_u8(b / a);
                    out[o + 3] = ((a * inv_area) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    (dst_w, dst_h, out)
}

fn build_mip_chain(base: &ImageData) -> Vec<ImageData> {
    let mut chain = Vec::new();
    let mut w = base.width;
    let mut h = base.height;
    let mut bytes: &[u8] = base.data.as_ref();
    let mut owned: Vec<u8>;
    while w > 1 || h > 1 {
        let (nw, nh, next) = downsample_half_rgba8(bytes, w, h);
        if nw == w && nh == h { break; }
        owned = next;
        chain.push(ImageData {
            data: Blob::new(Arc::new(owned.clone())),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: nw,
            height: nh,
        });
        w = nw;
        h = nh;
        bytes = &owned;
    }
    chain
}

/// Attach as `"aeon-image": ImageAttr { ... }.into_attr_value()`.
/// Layout comes from typed Style; missing axes use the intrinsic aspect ratio.
/// Use Low quality for QR pixels so sampling never blurs module boundaries.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageAttr {
    pub pixels: ImagePixels,
    pub fit: ImageFit,
    pub quality: ImageQuality,
}

impl ImageAttr {
    pub fn new(pixels: ImagePixels) -> Self {
        Self { pixels, fit: ImageFit::Contain, quality: ImageQuality::Medium }
    }

    #[cfg(feature = "dioxus")]
    pub fn into_attr_value(self) -> dioxus_core::AttributeValue {
        dioxus_core::AttributeValue::any_value(self)
    }

    fn fitted_box(&self, rect: crate::Rect) -> (f64, f64, f64, f64) {
        let src_w = f64::from(self.pixels.width());
        let src_h = f64::from(self.pixels.height());
        let sx = f64::from(rect.width) / src_w;
        let sy = f64::from(rect.height) / src_h;
        let (sx, sy) = match self.fit {
            ImageFit::Contain => (sx.min(sy), sx.min(sy)),
            ImageFit::Cover => (sx.max(sy), sx.max(sy)),
            ImageFit::Fill => (sx, sy),
        };
        let dst_w = src_w * sx;
        let dst_h = src_h * sy;
        let x = f64::from(rect.x) + (f64::from(rect.width) - dst_w) * 0.5;
        let y = f64::from(rect.y) + (f64::from(rect.height) - dst_h) * 0.5;
        (x, y, dst_w, dst_h)
    }

    #[cfg(test)]
    pub(crate) fn transform(&self, rect: crate::Rect) -> kurbo::Affine {
        let (x, y, dst_w, dst_h) = self.fitted_box(rect);
        let sx = dst_w / f64::from(self.pixels.width());
        let sy = dst_h / f64::from(self.pixels.height());
        kurbo::Affine::translate((x, y)) * kurbo::Affine::scale_non_uniform(sx, sy)
    }

    pub(crate) fn sample_for_rect(&self, rect: crate::Rect, scale_factor: f32) -> (&ImageData, kurbo::Affine) {
        let (x, y, dst_w, dst_h) = self.fitted_box(rect);
        let sf = if scale_factor.is_finite() && scale_factor > 0.0 { f64::from(scale_factor) } else { 1.0 };
        let mip = self.pixels.mip_for_size(dst_w * sf, dst_h * sf, self.quality);
        let sx = dst_w / f64::from(mip.width);
        let sy = dst_h / f64::from(mip.height);
        (mip, kurbo::Affine::translate((x, y)) * kurbo::Affine::scale_non_uniform(sx, sy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_geometry_centers_contain_crops_cover_and_stretches_fill() {
        let mut image = ImageAttr::new(ImagePixels::rgba8(4, 2, vec![255; 32]).unwrap());
        let rect = crate::Rect::new(10.0, 20.0, 100.0, 100.0);
        assert_eq!(image.transform(rect).as_coeffs(), [25.0, 0.0, 0.0, 25.0, 10.0, 45.0]);
        image.fit = ImageFit::Cover;
        assert_eq!(image.transform(rect).as_coeffs(), [50.0, 0.0, 0.0, 50.0, -40.0, 20.0]);
        image.fit = ImageFit::Fill;
        assert_eq!(image.transform(rect).as_coeffs(), [25.0, 0.0, 0.0, 50.0, 10.0, 20.0]);
    }

    #[test]
    fn mip_selection_matches_physical_size_and_keeps_low_quality_crisp() {
        let pixels = ImagePixels::rgba8(144, 144, vec![255; 144 * 144 * 4]).unwrap();
        let image = ImageAttr::new(pixels.clone());
        let rect_28 = crate::Rect::new(0.0, 0.0, 28.0, 28.0);
        let (mip_1x, t_1x) = image.sample_for_rect(rect_28, 1.0);
        assert_eq!((mip_1x.width, mip_1x.height), (36, 36));
        assert!((t_1x.as_coeffs()[0] * 36.0 - 28.0).abs() < 1e-6);

        let (mip_125x, _) = image.sample_for_rect(rect_28, 1.25);
        assert_eq!((mip_125x.width, mip_125x.height), (36, 36));

        let (mip_2x, _) = image.sample_for_rect(rect_28, 2.0);
        assert_eq!((mip_2x.width, mip_2x.height), (72, 72));

        let rect_48 = crate::Rect::new(0.0, 0.0, 48.0, 48.0);
        let (mip_48, _) = image.sample_for_rect(rect_48, 1.25);
        assert_eq!((mip_48.width, mip_48.height), (72, 72));

        let mut low = ImageAttr::new(pixels);
        low.quality = ImageQuality::Low;
        let (mip_low, _) = low.sample_for_rect(rect_28, 1.0);
        assert_eq!((mip_low.width, mip_low.height), (144, 144));
    }

    #[test]
    fn premultiplied_mip_downscale_avoids_dark_edge_fringe() {
        // 2x2 block: two opaque emerald-green pixels and two transparent black pixels.
        let bytes = vec![
            87, 255, 151, 255,   87, 255, 151, 255,
             0,   0,   0,   0,    0,   0,   0,   0,
        ];
        let pixels = ImagePixels::rgba8(2, 2, bytes).unwrap();
        let mip = pixels.mip_for_size(1.0, 1.0, ImageQuality::Medium);
        assert_eq!((mip.width, mip.height), (1, 1));
        let px = mip.data.as_ref();
        assert_eq!((px[0], px[1], px[2]), (87, 255, 151));
        assert!((px[3] as i32 - 128).abs() <= 1);
    }

    #[test]
    fn odd_dimensions_downsample_cleanly() {
        let pixels = ImagePixels::rgba8(5, 3, [87, 255, 151, 255].repeat(15)).unwrap();
        let mip = pixels.mip_for_size(2.0, 1.0, ImageQuality::Medium);
        assert_eq!((mip.width, mip.height), (2, 1));
        assert_eq!(mip.data.as_ref(), &[87, 255, 151, 255, 87, 255, 151, 255]);
    }
}
