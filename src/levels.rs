use std::fs::File;
use std::io::{BufWriter, Read};
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::metadata::Orientation;
use image::{
    DynamicImage, GrayAlphaImage, GrayImage, ImageBuffer, ImageDecoder, ImageReader, Luma, LumaA,
    Rgb, RgbImage, Rgba, RgbaImage,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    LinkedRgb,
    PerChannel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelRange {
    pub black: u8,
    pub white: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelsTransform {
    pub luma: ChannelRange,
    pub r: ChannelRange,
    pub g: ChannelRange,
    pub b: ChannelRange,
    pub lut_luma: [u8; 256],
    pub lut_r: [u8; 256],
    pub lut_g: [u8; 256],
    pub lut_b: [u8; 256],
    pub degenerate: bool,
}

impl LevelsTransform {
    pub fn from_range(range: ChannelRange) -> Self {
        let (lut, degenerate) = build_lut(range);
        Self {
            luma: range,
            r: range,
            g: range,
            b: range,
            lut_luma: lut,
            lut_r: lut,
            lut_g: lut,
            lut_b: lut,
            degenerate,
        }
    }
}

fn is_indexed_png(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 26];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    header[0..8] == *b"\x89PNG\r\n\x1a\n" && header[12..16] == *b"IHDR" && header[25] == 3
}

pub fn decode_image_with_orientation(path: &Path) -> Result<DynamicImage, String> {
    let reader = ImageReader::open(path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("failed to guess format of {}: {e}", path.display()))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("failed to create decoder for {}: {e}", path.display()))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("failed to decode {}: {e}", path.display()))?;
    img.apply_orientation(orientation);

    // PngDecoder expands 8 bpp indexed PNGs to RGB8; recover Luma8 when all palette pixels are grayscale.
    if is_indexed_png(path)
        && let DynamicImage::ImageRgb8(ref rgb) = img
        && rgb.pixels().all(|p| p.0[0] == p.0[1] && p.0[1] == p.0[2])
    {
        let (w, h) = rgb.dimensions();
        let mut gray = GrayImage::new(w, h);
        for (dst, src) in gray.pixels_mut().zip(rgb.pixels()) {
            dst.0[0] = src.0[0];
        }
        return Ok(DynamicImage::ImageLuma8(gray));
    }

    Ok(img)
}

#[inline]
fn u16_to_u8(v: u16) -> u8 {
    ((v as u32 * 255 + 32767) / 65535) as u8
}

#[inline]
fn composite_over_white_u8(c: u8, a: u8) -> u8 {
    let a16 = a as u16;
    let inv = 255 - a16;
    ((c as u16 * a16 + 255 * inv + 127) / 255) as u8
}

#[inline]
fn composite_over_white_u16(c: u16, a: u16) -> u16 {
    let a64 = a as u64;
    let inv = 65535 - a64;
    ((c as u64 * a64 + 65535 * inv + 32767) / 65535) as u16
}

#[inline]
fn composite_over_white(r: u8, g: u8, b: u8, a: u8) -> [u8; 3] {
    [
        composite_over_white_u8(r, a),
        composite_over_white_u8(g, a),
        composite_over_white_u8(b, a),
    ]
}

#[inline]
fn map_u16(v: u16, range: ChannelRange) -> u16 {
    if range.white <= range.black {
        return v;
    }
    let black = range.black as u32 * 257;
    let white = range.white as u32 * 257;
    let vu = v as u32;
    if vu <= black {
        0
    } else if vu >= white {
        65535
    } else {
        (((vu - black) as f64 / (white - black) as f64) * 65535.0)
            .round()
            .clamp(0.0, 65535.0) as u16
    }
}

pub fn to_rgb8_composited(img: &DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);
    for (dst, src) in rgb.pixels_mut().zip(rgba.pixels()) {
        let [r, g, b, a] = src.0;
        *dst = Rgb(composite_over_white(r, g, b, a));
    }
    rgb
}

fn find_range(hist: &[u64; 256], clip_percent: f64) -> ChannelRange {
    let total: u64 = hist.iter().sum();
    if total == 0 {
        return ChannelRange {
            black: 0,
            white: 255,
        };
    }
    let threshold = ((total as f64) * (clip_percent / 100.0)).floor() as u64;

    let mut cum = 0u64;
    let mut black = 0u8;
    for (i, &count) in hist.iter().enumerate() {
        cum += count;
        if cum > threshold {
            black = i as u8;
            break;
        }
    }

    let mut cum = 0u64;
    let mut white = 255u8;
    for (i, &count) in hist.iter().enumerate().rev() {
        cum += count;
        if cum > threshold {
            white = i as u8;
            break;
        }
    }

    ChannelRange { black, white }
}

fn build_lut(range: ChannelRange) -> ([u8; 256], bool) {
    let mut lut = [0u8; 256];
    if range.white <= range.black {
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = i as u8;
        }
        return (lut, true);
    }

    let span = (range.white - range.black) as f64;
    for v in 0..=255u8 {
        lut[v as usize] = if v <= range.black {
            0
        } else if v >= range.white {
            255
        } else {
            (((v - range.black) as f64 / span) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8
        };
    }
    (lut, false)
}

pub fn analyze_levels(img: &DynamicImage, mode: Mode, clip_percent: f64) -> LevelsTransform {
    let mut hist_r = [0u64; 256];
    let mut hist_g = [0u64; 256];
    let mut hist_b = [0u64; 256];
    let mut is_gray = false;

    match img {
        DynamicImage::ImageLuma8(gray) => {
            is_gray = true;
            for p in gray.pixels() {
                hist_r[p.0[0] as usize] += 1;
            }
        }
        DynamicImage::ImageLumaA8(la) => {
            is_gray = true;
            for p in la.pixels() {
                let [l, a] = p.0;
                if a == 0 {
                    continue;
                }
                let cl = composite_over_white_u8(l, a);
                hist_r[cl as usize] += 1;
            }
        }
        DynamicImage::ImageLuma16(gray16) => {
            is_gray = true;
            for p in gray16.pixels() {
                hist_r[u16_to_u8(p.0[0]) as usize] += 1;
            }
        }
        DynamicImage::ImageLumaA16(la16) => {
            is_gray = true;
            for p in la16.pixels() {
                let [l, a] = p.0;
                if a == 0 {
                    continue;
                }
                let cl = composite_over_white_u16(l, a);
                hist_r[u16_to_u8(cl) as usize] += 1;
            }
        }
        DynamicImage::ImageRgb8(rgb) => {
            for p in rgb.pixels() {
                let [r, g, b] = p.0;
                hist_r[r as usize] += 1;
                hist_g[g as usize] += 1;
                hist_b[b as usize] += 1;
            }
        }
        DynamicImage::ImageRgba8(rgba) => {
            for p in rgba.pixels() {
                let [r, g, b, a] = p.0;
                if a == 0 {
                    continue;
                }
                let [cr, cg, cb] = composite_over_white(r, g, b, a);
                hist_r[cr as usize] += 1;
                hist_g[cg as usize] += 1;
                hist_b[cb as usize] += 1;
            }
        }
        DynamicImage::ImageRgb16(rgb16) => {
            for p in rgb16.pixels() {
                let [r, g, b] = p.0;
                hist_r[u16_to_u8(r) as usize] += 1;
                hist_g[u16_to_u8(g) as usize] += 1;
                hist_b[u16_to_u8(b) as usize] += 1;
            }
        }
        DynamicImage::ImageRgba16(rgba16) => {
            for p in rgba16.pixels() {
                let [r, g, b, a] = p.0;
                if a == 0 {
                    continue;
                }
                hist_r[u16_to_u8(composite_over_white_u16(r, a)) as usize] += 1;
                hist_g[u16_to_u8(composite_over_white_u16(g, a)) as usize] += 1;
                hist_b[u16_to_u8(composite_over_white_u16(b, a)) as usize] += 1;
            }
        }
        _ => {
            if img.color().has_alpha() {
                let rgba = img.to_rgba8();
                for p in rgba.pixels() {
                    let [r, g, b, a] = p.0;
                    if a == 0 {
                        continue;
                    }
                    let [cr, cg, cb] = composite_over_white(r, g, b, a);
                    hist_r[cr as usize] += 1;
                    hist_g[cg as usize] += 1;
                    hist_b[cb as usize] += 1;
                }
            } else {
                let rgb = img.to_rgb8();
                for p in rgb.pixels() {
                    let [r, g, b] = p.0;
                    hist_r[r as usize] += 1;
                    hist_g[g as usize] += 1;
                    hist_b[b as usize] += 1;
                }
            }
        }
    }

    let luma = if is_gray {
        find_range(&hist_r, clip_percent)
    } else {
        let mut combined = [0u64; 256];
        for i in 0..256 {
            combined[i] = hist_r[i] + hist_g[i] + hist_b[i];
        }
        find_range(&combined, clip_percent)
    };

    let (r, g, b) = if is_gray || mode == Mode::LinkedRgb {
        (luma, luma, luma)
    } else {
        (
            find_range(&hist_r, clip_percent),
            find_range(&hist_g, clip_percent),
            find_range(&hist_b, clip_percent),
        )
    };

    let (lut_luma, deg_luma) = build_lut(luma);
    let (lut_r, deg_r) = build_lut(r);
    let (lut_g, deg_g) = build_lut(g);
    let (lut_b, deg_b) = build_lut(b);
    let degenerate = match mode {
        Mode::LinkedRgb => deg_luma,
        Mode::PerChannel => deg_r || deg_g || deg_b,
    };

    LevelsTransform {
        luma,
        r,
        g,
        b,
        lut_luma,
        lut_r,
        lut_g,
        lut_b,
        degenerate,
    }
}

pub fn apply_levels(img: &mut RgbImage, transform: &LevelsTransform) {
    for p in img.pixels_mut() {
        p.0[0] = transform.lut_r[p.0[0] as usize];
        p.0[1] = transform.lut_g[p.0[1] as usize];
        p.0[2] = transform.lut_b[p.0[2] as usize];
    }
}

pub fn apply_levels_rgba(img: &mut RgbaImage, transform: &LevelsTransform) {
    for p in img.pixels_mut() {
        p.0[0] = transform.lut_r[p.0[0] as usize];
        p.0[1] = transform.lut_g[p.0[1] as usize];
        p.0[2] = transform.lut_b[p.0[2] as usize];
    }
}

pub fn transform_for_jpeg(img: &DynamicImage, transform: &LevelsTransform) -> DynamicImage {
    match img {
        DynamicImage::ImageLuma8(gray) => {
            let mut out = gray.clone();
            for p in out.pixels_mut() {
                p.0[0] = transform.lut_luma[p.0[0] as usize];
            }
            DynamicImage::ImageLuma8(out)
        }
        DynamicImage::ImageLumaA8(la) => {
            let (w, h) = la.dimensions();
            let mut out = GrayImage::new(w, h);
            for (dst, src) in out.pixels_mut().zip(la.pixels()) {
                let cl = composite_over_white_u8(src.0[0], src.0[1]);
                dst.0[0] = transform.lut_luma[cl as usize];
            }
            DynamicImage::ImageLuma8(out)
        }
        DynamicImage::ImageLuma16(gray16) => {
            let (w, h) = gray16.dimensions();
            let mut out = GrayImage::new(w, h);
            for (dst, src) in out.pixels_mut().zip(gray16.pixels()) {
                dst.0[0] = u16_to_u8(map_u16(src.0[0], transform.luma));
            }
            DynamicImage::ImageLuma8(out)
        }
        DynamicImage::ImageLumaA16(la16) => {
            let (w, h) = la16.dimensions();
            let mut out = GrayImage::new(w, h);
            for (dst, src) in out.pixels_mut().zip(la16.pixels()) {
                let cl = composite_over_white_u16(src.0[0], src.0[1]);
                dst.0[0] = u16_to_u8(map_u16(cl, transform.luma));
            }
            DynamicImage::ImageLuma8(out)
        }
        DynamicImage::ImageRgb8(rgb) => {
            let mut out = rgb.clone();
            apply_levels(&mut out, transform);
            DynamicImage::ImageRgb8(out)
        }
        DynamicImage::ImageRgba8(rgba) => {
            let (w, h) = rgba.dimensions();
            let mut out = RgbImage::new(w, h);
            for (dst, src) in out.pixels_mut().zip(rgba.pixels()) {
                let [r, g, b, a] = src.0;
                let [cr, cg, cb] = composite_over_white(r, g, b, a);
                *dst = Rgb([
                    transform.lut_r[cr as usize],
                    transform.lut_g[cg as usize],
                    transform.lut_b[cb as usize],
                ]);
            }
            DynamicImage::ImageRgb8(out)
        }
        DynamicImage::ImageRgb16(rgb16) => {
            let (w, h) = rgb16.dimensions();
            let mut out = RgbImage::new(w, h);
            for (dst, src) in out.pixels_mut().zip(rgb16.pixels()) {
                let [r, g, b] = src.0;
                *dst = Rgb([
                    u16_to_u8(map_u16(r, transform.r)),
                    u16_to_u8(map_u16(g, transform.g)),
                    u16_to_u8(map_u16(b, transform.b)),
                ]);
            }
            DynamicImage::ImageRgb8(out)
        }
        DynamicImage::ImageRgba16(rgba16) => {
            let (w, h) = rgba16.dimensions();
            let mut out = RgbImage::new(w, h);
            for (dst, src) in out.pixels_mut().zip(rgba16.pixels()) {
                let [r, g, b, a] = src.0;
                *dst = Rgb([
                    u16_to_u8(map_u16(composite_over_white_u16(r, a), transform.r)),
                    u16_to_u8(map_u16(composite_over_white_u16(g, a), transform.g)),
                    u16_to_u8(map_u16(composite_over_white_u16(b, a), transform.b)),
                ]);
            }
            DynamicImage::ImageRgb8(out)
        }
        _ => {
            let mut rgb = to_rgb8_composited(img);
            apply_levels(&mut rgb, transform);
            DynamicImage::ImageRgb8(rgb)
        }
    }
}

pub fn transform_for_png(img: &DynamicImage, transform: &LevelsTransform) -> DynamicImage {
    match img {
        DynamicImage::ImageLuma8(gray) => {
            let mut out = gray.clone();
            for p in out.pixels_mut() {
                p.0[0] = transform.lut_luma[p.0[0] as usize];
            }
            DynamicImage::ImageLuma8(out)
        }
        DynamicImage::ImageLumaA8(la) => {
            let mut out: GrayAlphaImage = la.clone();
            for p in out.pixels_mut() {
                p.0[0] = transform.lut_luma[p.0[0] as usize];
            }
            DynamicImage::ImageLumaA8(out)
        }
        DynamicImage::ImageLuma16(gray16) => {
            let mut out: ImageBuffer<Luma<u16>, Vec<u16>> = gray16.clone();
            for p in out.pixels_mut() {
                p.0[0] = map_u16(p.0[0], transform.luma);
            }
            DynamicImage::ImageLuma16(out)
        }
        DynamicImage::ImageLumaA16(la16) => {
            let mut out: ImageBuffer<LumaA<u16>, Vec<u16>> = la16.clone();
            for p in out.pixels_mut() {
                p.0[0] = map_u16(p.0[0], transform.luma);
            }
            DynamicImage::ImageLumaA16(out)
        }
        DynamicImage::ImageRgb8(rgb) => {
            let mut out = rgb.clone();
            apply_levels(&mut out, transform);
            DynamicImage::ImageRgb8(out)
        }
        DynamicImage::ImageRgba8(rgba) => {
            let mut out = rgba.clone();
            apply_levels_rgba(&mut out, transform);
            DynamicImage::ImageRgba8(out)
        }
        DynamicImage::ImageRgb16(rgb16) => {
            let mut out: ImageBuffer<Rgb<u16>, Vec<u16>> = rgb16.clone();
            for p in out.pixels_mut() {
                p.0[0] = map_u16(p.0[0], transform.r);
                p.0[1] = map_u16(p.0[1], transform.g);
                p.0[2] = map_u16(p.0[2], transform.b);
            }
            DynamicImage::ImageRgb16(out)
        }
        DynamicImage::ImageRgba16(rgba16) => {
            let mut out: ImageBuffer<Rgba<u16>, Vec<u16>> = rgba16.clone();
            for p in out.pixels_mut() {
                p.0[0] = map_u16(p.0[0], transform.r);
                p.0[1] = map_u16(p.0[1], transform.g);
                p.0[2] = map_u16(p.0[2], transform.b);
            }
            DynamicImage::ImageRgba16(out)
        }
        _ => {
            if img.color().has_alpha() {
                let mut rgba = img.to_rgba8();
                apply_levels_rgba(&mut rgba, transform);
                DynamicImage::ImageRgba8(rgba)
            } else {
                let mut rgb = img.to_rgb8();
                apply_levels(&mut rgb, transform);
                DynamicImage::ImageRgb8(rgb)
            }
        }
    }
}

pub fn save_jpeg(img: &DynamicImage, path: &Path, quality: u8) -> Result<(), String> {
    let file =
        File::create(path).map_err(|e| format!("failed to create {}: {e}", path.display()))?;
    let mut writer = BufWriter::new(file);
    let mut encoder = JpegEncoder::new_with_quality(&mut writer, quality);
    let res = match img {
        DynamicImage::ImageLuma8(gray) => encoder.encode_image(gray),
        DynamicImage::ImageRgb8(rgb) => encoder.encode_image(rgb),
        other => {
            let rgb = other.to_rgb8();
            encoder.encode_image(&rgb)
        }
    };
    res.map_err(|e| format!("failed to encode JPEG {}: {e}", path.display()))
}

pub fn save_png(img: &DynamicImage, path: &Path) -> Result<(), String> {
    let file =
        File::create(path).map_err(|e| format!("failed to create {}: {e}", path.display()))?;
    let mut writer = BufWriter::new(file);
    let encoder =
        PngEncoder::new_with_quality(&mut writer, CompressionType::Level(9), FilterType::Adaptive);
    img.write_with_encoder(encoder)
        .map_err(|e| format!("failed to encode PNG {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ColorType;
    use std::fs;

    #[test]
    fn linked_rgb_strict_minmax_and_clamping() {
        let mut ref_img = RgbImage::new(2, 1);
        ref_img.put_pixel(0, 0, Rgb([50, 100, 150]));
        ref_img.put_pixel(1, 0, Rgb([100, 150, 200]));
        let dyn_ref = DynamicImage::ImageRgb8(ref_img);

        let t = analyze_levels(&dyn_ref, Mode::LinkedRgb, 0.0);
        assert!(!t.degenerate);
        assert_eq!(
            t.luma,
            ChannelRange {
                black: 50,
                white: 200
            }
        );
        assert_eq!(t.r, t.luma);
        assert_eq!(t.g, t.luma);
        assert_eq!(t.b, t.luma);

        // Apply the same transform to another image containing out-of-range values
        let mut other = RgbImage::new(3, 1);
        other.put_pixel(0, 0, Rgb([20, 50, 125]));
        other.put_pixel(1, 0, Rgb([200, 230, 255]));
        other.put_pixel(2, 0, Rgb([50, 125, 200]));
        apply_levels(&mut other, &t);

        assert_eq!(other.get_pixel(0, 0).0, [0, 0, 128]);
        assert_eq!(other.get_pixel(1, 0).0, [255, 255, 255]);
        assert_eq!(other.get_pixel(2, 0).0, [0, 128, 255]);
    }

    #[test]
    fn per_channel_independent_ranges() {
        let mut ref_img = RgbImage::new(2, 1);
        ref_img.put_pixel(0, 0, Rgb([20, 60, 100]));
        ref_img.put_pixel(1, 0, Rgb([120, 160, 200]));
        let dyn_ref = DynamicImage::ImageRgb8(ref_img);

        let t = analyze_levels(&dyn_ref, Mode::PerChannel, 0.0);
        assert!(!t.degenerate);
        assert_eq!(
            t.r,
            ChannelRange {
                black: 20,
                white: 120
            }
        );
        assert_eq!(
            t.g,
            ChannelRange {
                black: 60,
                white: 160
            }
        );
        assert_eq!(
            t.b,
            ChannelRange {
                black: 100,
                white: 200
            }
        );

        let mut applied = dyn_ref.to_rgb8();
        apply_levels(&mut applied, &t);
        assert_eq!(applied.get_pixel(0, 0).0, [0, 0, 0]);
        assert_eq!(applied.get_pixel(1, 0).0, [255, 255, 255]);
    }

    #[test]
    fn clip_percent_ignores_outliers() {
        let mut img = RgbImage::new(100, 1);
        img.put_pixel(0, 0, Rgb([0, 0, 0]));
        img.put_pixel(99, 0, Rgb([255, 255, 255]));
        for x in 1..50 {
            img.put_pixel(x, 0, Rgb([50, 50, 50]));
        }
        for x in 50..99 {
            img.put_pixel(x, 0, Rgb([200, 200, 200]));
        }

        let t = analyze_levels(&DynamicImage::ImageRgb8(img), Mode::LinkedRgb, 1.0);
        assert_eq!(
            t.r,
            ChannelRange {
                black: 50,
                white: 200
            }
        );
    }

    #[test]
    fn degenerate_flat_image_returns_identity_lut() {
        let mut img = RgbImage::new(4, 4);
        for p in img.pixels_mut() {
            *p = Rgb([128, 128, 128]);
        }

        let t = analyze_levels(&DynamicImage::ImageRgb8(img.clone()), Mode::LinkedRgb, 0.0);
        assert!(t.degenerate);
        for i in 0..=255u8 {
            assert_eq!(t.lut_luma[i as usize], i);
            assert_eq!(t.lut_r[i as usize], i);
            assert_eq!(t.lut_g[i as usize], i);
            assert_eq!(t.lut_b[i as usize], i);
        }

        apply_levels(&mut img, &t);
        assert_eq!(img.get_pixel(0, 0).0, [128, 128, 128]);
    }

    #[test]
    fn transparent_pixels_ignored_in_detection_and_composited_over_white() {
        let mut rgba = RgbaImage::new(3, 1);
        rgba.put_pixel(0, 0, Rgba([0, 0, 0, 0]));
        rgba.put_pixel(1, 0, Rgba([60, 60, 60, 255]));
        rgba.put_pixel(2, 0, Rgba([180, 180, 180, 255]));
        let dyn_img = DynamicImage::ImageRgba8(rgba);

        let t = analyze_levels(&dyn_img, Mode::LinkedRgb, 0.0);
        assert_eq!(
            t.r,
            ChannelRange {
                black: 60,
                white: 180
            }
        );

        let composited = to_rgb8_composited(&dyn_img);
        assert_eq!(composited.get_pixel(0, 0).0, [255, 255, 255]);
        assert_eq!(composited.get_pixel(1, 0).0, [60, 60, 60]);
        assert_eq!(composited.get_pixel(2, 0).0, [180, 180, 180]);
    }

    #[test]
    fn semi_transparent_pixel_composited_over_white_for_detection() {
        let mut rgba = RgbaImage::new(2, 1);
        rgba.put_pixel(0, 0, Rgba([0, 0, 0, 128]));
        rgba.put_pixel(1, 0, Rgba([200, 200, 200, 255]));
        let dyn_img = DynamicImage::ImageRgba8(rgba);

        let t = analyze_levels(&dyn_img, Mode::LinkedRgb, 0.0);
        assert_eq!(
            t.r,
            ChannelRange {
                black: 127,
                white: 200
            }
        );
    }

    #[test]
    fn apply_levels_rgba_preserves_alpha() {
        let mut ref_img = RgbImage::new(2, 1);
        ref_img.put_pixel(0, 0, Rgb([50, 50, 50]));
        ref_img.put_pixel(1, 0, Rgb([200, 200, 200]));
        let t = analyze_levels(&DynamicImage::ImageRgb8(ref_img), Mode::LinkedRgb, 0.0);

        let mut rgba = RgbaImage::new(3, 1);
        rgba.put_pixel(0, 0, Rgba([50, 125, 200, 0]));
        rgba.put_pixel(1, 0, Rgba([50, 125, 200, 128]));
        rgba.put_pixel(2, 0, Rgba([20, 230, 125, 255]));
        apply_levels_rgba(&mut rgba, &t);

        assert_eq!(rgba.get_pixel(0, 0).0, [0, 128, 255, 0]);
        assert_eq!(rgba.get_pixel(1, 0).0, [0, 128, 255, 128]);
        assert_eq!(rgba.get_pixel(2, 0).0, [0, 255, 128, 255]);
    }

    #[test]
    fn save_png_writes_valid_lossless_rgb_and_rgba() {
        let dir = std::env::temp_dir().join(format!("imglevels_png_unit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let mut rgb = RgbImage::new(2, 2);
        rgb.put_pixel(0, 0, Rgb([0, 64, 128]));
        rgb.put_pixel(1, 0, Rgb([192, 255, 10]));
        rgb.put_pixel(0, 1, Rgb([17, 34, 51]));
        rgb.put_pixel(1, 1, Rgb([200, 150, 100]));
        let rgb_path = dir.join("rgb.png");
        save_png(&DynamicImage::ImageRgb8(rgb.clone()), &rgb_path).expect("save rgb png");

        let rgb_bytes = fs::read(&rgb_path).expect("read rgb png");
        assert!(rgb_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded_rgb = image::open(&rgb_path).expect("open rgb png").to_rgb8();
        assert_eq!(decoded_rgb, rgb);

        let mut rgba = RgbaImage::new(2, 1);
        rgba.put_pixel(0, 0, Rgba([12, 34, 56, 78]));
        rgba.put_pixel(1, 0, Rgba([200, 210, 220, 255]));
        let rgba_path = dir.join("rgba.png");
        save_png(&DynamicImage::ImageRgba8(rgba.clone()), &rgba_path).expect("save rgba png");

        let rgba_bytes = fs::read(&rgba_path).expect("read rgba png");
        assert!(rgba_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded_rgba = image::open(&rgba_path).expect("open rgba png").to_rgba8();
        assert_eq!(decoded_rgba, rgba);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserves_luma8_and_luma_alpha_and_16bit_bpp() {
        let dir = std::env::temp_dir().join(format!("imglevels_bpp_unit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        // 8 bpp grayscale
        let mut gray = GrayImage::new(2, 1);
        gray.put_pixel(0, 0, Luma([50]));
        gray.put_pixel(1, 0, Luma([200]));
        let dyn_gray = DynamicImage::ImageLuma8(gray);
        let t = analyze_levels(&dyn_gray, Mode::LinkedRgb, 0.0);
        assert_eq!(
            t.luma,
            ChannelRange {
                black: 50,
                white: 200
            }
        );

        let jpg_out = transform_for_jpeg(&dyn_gray, &t);
        assert_eq!(jpg_out.color(), ColorType::L8);
        let jpg_path = dir.join("luma.jpg");
        save_jpeg(&jpg_out, &jpg_path, 95).expect("save luma jpg");
        let reopened_jpg = image::open(&jpg_path).expect("open luma jpg");
        assert_eq!(reopened_jpg.color(), ColorType::L8);

        let png_out = transform_for_png(&dyn_gray, &t);
        assert_eq!(png_out.color(), ColorType::L8);
        let png_path = dir.join("luma.png");
        save_png(&png_out, &png_path).expect("save luma png");
        let reopened_png = image::open(&png_path).expect("open luma png");
        assert_eq!(reopened_png.color(), ColorType::L8);
        assert_eq!(reopened_png.to_luma8().get_pixel(0, 0).0[0], 0);
        assert_eq!(reopened_png.to_luma8().get_pixel(1, 0).0[0], 255);

        // GrayAlpha8: La8 for PNG (alpha preserved), L8 for JPEG (composited over white)
        let mut la = GrayAlphaImage::new(2, 1);
        la.put_pixel(0, 0, LumaA([50, 128]));
        la.put_pixel(1, 0, LumaA([200, 0]));
        let dyn_la = DynamicImage::ImageLumaA8(la);
        let la_png = transform_for_png(&dyn_la, &t);
        assert_eq!(la_png.color(), ColorType::La8);
        assert_eq!(la_png.to_luma_alpha8().get_pixel(0, 0).0, [0, 128]);
        assert_eq!(la_png.to_luma_alpha8().get_pixel(1, 0).0, [255, 0]);
        let la_jpg = transform_for_jpeg(&dyn_la, &t);
        assert_eq!(la_jpg.color(), ColorType::L8);
        assert_eq!(la_jpg.to_luma8().get_pixel(1, 0).0[0], 255);

        // Luma16: L16 for PNG, L8 for JPEG
        let mut gray16: ImageBuffer<Luma<u16>, Vec<u16>> = ImageBuffer::new(2, 1);
        gray16.put_pixel(0, 0, Luma([50 * 257]));
        gray16.put_pixel(1, 0, Luma([200 * 257]));
        let dyn_gray16 = DynamicImage::ImageLuma16(gray16);
        let g16_png = transform_for_png(&dyn_gray16, &t);
        assert_eq!(g16_png.color(), ColorType::L16);
        assert_eq!(g16_png.to_luma16().get_pixel(0, 0).0[0], 0);
        assert_eq!(g16_png.to_luma16().get_pixel(1, 0).0[0], 65535);
        let g16_jpg = transform_for_jpeg(&dyn_gray16, &t);
        assert_eq!(g16_jpg.color(), ColorType::L8);

        // Rgb16: Rgb16 for PNG, Rgb8 for JPEG
        let mut rgb16: ImageBuffer<Rgb<u16>, Vec<u16>> = ImageBuffer::new(2, 1);
        rgb16.put_pixel(0, 0, Rgb([50 * 257, 125 * 257, 200 * 257]));
        rgb16.put_pixel(1, 0, Rgb([200 * 257, 50 * 257, 125 * 257]));
        let dyn_rgb16 = DynamicImage::ImageRgb16(rgb16);
        assert_eq!(transform_for_png(&dyn_rgb16, &t).color(), ColorType::Rgb16);
        assert_eq!(transform_for_jpeg(&dyn_rgb16, &t).color(), ColorType::Rgb8);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_range_builds_expected_lut() {
        let t = LevelsTransform::from_range(ChannelRange {
            black: 50,
            white: 200,
        });
        assert!(!t.degenerate);
        for lut in [t.lut_luma, t.lut_r, t.lut_g, t.lut_b] {
            assert_eq!(lut[10], 0);
            assert_eq!(lut[50], 0);
            assert_eq!(lut[125], 128);
            assert_eq!(lut[200], 255);
            assert_eq!(lut[250], 255);
        }
    }
}
