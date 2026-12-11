//! Dewarping the crop and the post-processing presets.
//!
//! Everything is resolution independent, so the live preview (small) and the
//! export (full resolution) go through the same code and look the same.

use image::{GrayImage, Rgb, RgbImage};
use rayon::prelude::*;

use imageproc::geometric_transformations::{Border, Interpolation, warp_into};

use crate::geom::{self, Quad};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Original,
    Color,
    Gray,
    BlackWhite,
}

impl Preset {
    pub const ALL: [Preset; 4] = [Preset::Original, Preset::Color, Preset::Gray, Preset::BlackWhite];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Original => "Original",
            Preset::Color => "Color",
            Preset::Gray => "Gray",
            Preset::BlackWhite => "B/W",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "original" => Some(Preset::Original),
            "color" | "colour" => Some(Preset::Color),
            "gray" | "grey" => Some(Preset::Gray),
            "bw" | "b/w" | "blackwhite" => Some(Preset::BlackWhite),
            _ => None,
        }
    }

    pub fn is_gray(self) -> bool {
        matches!(self, Preset::Gray | Preset::BlackWhite)
    }
}

/// Dewarp `quad_px` (pixel coordinates in `src`) into an `ow`×`oh` image.
pub fn warp(src: &RgbImage, quad_px: &Quad, ow: u32, oh: u32) -> RgbImage {
    let (ow, oh) = (ow.max(1), oh.max(1));
    let mut out = RgbImage::new(ow, oh);
    let rect = [[0.0, 0.0], [ow as f64, 0.0], [ow as f64, oh as f64], [0.0, oh as f64]];
    if let Some(proj) = geom::projection(quad_px, &rect) {
        warp_into(src, proj, Interpolation::Bilinear, Border::Replicate, &mut out);
    }
    out
}

/// Estimate the paper brightness under each pixel: the per-block maximum
/// (which removes text), spread and smoothed, upsampled bilinearly.
fn background(ch: &[u8], w: usize, h: usize) -> Vec<f32> {
    let block = (w.max(h) / 48).max(1);
    let (bw, bh) = (w.div_ceil(block), h.div_ceil(block));
    let mut small = vec![0f32; bw * bh];
    for y in 0..h {
        let row = &ch[y * w..(y + 1) * w];
        let by = y / block;
        for (x, &v) in row.iter().enumerate() {
            let s = &mut small[by * bw + x / block];
            *s = s.max(v as f32);
        }
    }
    // Dilate (blocks fully covered by dark ink take a neighbour's paper value), then blur.
    let get = |s: &[f32], x: isize, y: isize| s[(y.clamp(0, bh as isize - 1) as usize) * bw + x.clamp(0, bw as isize - 1) as usize];
    let mut dil = small.clone();
    for y in 0..bh as isize {
        for x in 0..bw as isize {
            let mut m = 0f32;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    m = m.max(get(&small, x + dx, y + dy));
                }
            }
            dil[y as usize * bw + x as usize] = m;
        }
    }
    let mut blur = dil.clone();
    for _ in 0..2 {
        let src = blur.clone();
        for y in 0..bh as isize {
            for x in 0..bw as isize {
                let mut s = 0f32;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        s += get(&src, x + dx, y + dy);
                    }
                }
                blur[y as usize * bw + x as usize] = s / 9.0;
            }
        }
    }
    // Bilinear upsample with block centres as sample points.
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let fy = ((y as f32 + 0.5) / block as f32 - 0.5).clamp(0.0, (bh - 1) as f32);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        let y1 = (y0 + 1).min(bh - 1);
        for (x, o) in row.iter_mut().enumerate() {
            let fx = ((x as f32 + 0.5) / block as f32 - 0.5).clamp(0.0, (bw - 1) as f32);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let x1 = (x0 + 1).min(bw - 1);
            let top = blur[y0 * bw + x0] * (1.0 - tx) + blur[y0 * bw + x1] * tx;
            let bot = blur[y1 * bw + x0] * (1.0 - tx) + blur[y1 * bw + x1] * tx;
            *o = (top * (1.0 - ty) + bot * ty).max(16.0);
        }
    });
    out
}

/// Flattened brightness ratio (pixel / paper) per channel.
fn flatten(ch: &[u8], w: usize, h: usize) -> Vec<f32> {
    let bg = background(ch, w, h);
    ch.par_iter().zip(bg.par_iter()).map(|(&v, &b)| v as f32 / b).collect()
}

fn luminance(img: &RgbImage) -> Vec<u8> {
    img.pixels().map(|p| (0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32).round() as u8).collect()
}

/// Approximate percentile (0..1) of values in 0..~2 via a histogram.
fn percentile(values: impl Iterator<Item = f32>, q: f32) -> f32 {
    const BINS: usize = 512;
    let mut hist = [0u32; BINS];
    let mut n = 0u32;
    for v in values {
        hist[((v / 2.0 * BINS as f32) as usize).min(BINS - 1)] += 1;
        n += 1;
    }
    let target = (n as f32 * q) as u32;
    let mut acc = 0;
    for (i, &c) in hist.iter().enumerate() {
        acc += c;
        if acc > target {
            return (i as f32 + 0.5) / BINS as f32 * 2.0;
        }
    }
    1.0
}

fn levels(r: f32, black: f32, white: f32) -> u8 {
    (((r - black) / (white - black)).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Apply a preset. Gray presets return an RGB image with equal channels.
pub fn apply(img: RgbImage, preset: Preset) -> RgbImage {
    let (w, h) = (img.width() as usize, img.height() as usize);
    match preset {
        Preset::Original => img,
        Preset::Color => {
            // One gain per pixel from the brightness (keeps colours, ignores chroma fringing),
            // then a global white balance on the paper colour.
            let lum = luminance(&img);
            let bg = background(&lum, w, h);
            let mut flat: Vec<[f32; 3]> = img
                .pixels()
                .zip(bg.iter())
                .map(|(p, &b)| [p[0] as f32 / b, p[1] as f32 / b, p[2] as f32 / b])
                .collect();
            let paper = [0, 1, 2].map(|c| percentile(flat.iter().map(|v| v[c]), 0.9).max(0.2));
            flat.iter_mut().for_each(|v| (0..3).for_each(|c| v[c] /= paper[c]));
            let mut out = RgbImage::new(w as u32, h as u32);
            for (p, v) in out.pixels_mut().zip(&flat) {
                *p = Rgb(v.map(|x| levels(x, 0.12, 0.92)));
            }
            out
        }
        Preset::Gray | Preset::BlackWhite => {
            let r = flatten(&luminance(&img), w, h);
            let mut out = RgbImage::new(w as u32, h as u32);
            for (i, p) in out.pixels_mut().enumerate() {
                let v = if preset == Preset::Gray { levels(r[i], 0.15, 0.90) } else if r[i] < 0.72 { 0 } else { 255 };
                *p = Rgb([v, v, v]);
            }
            out
        }
    }
}

pub fn to_gray(img: &RgbImage) -> GrayImage {
    GrayImage::from_fn(img.width(), img.height(), |x, y| image::Luma([img.get_pixel(x, y)[0]]))
}

/// Dewarp + preset in one go.
pub fn render(src: &RgbImage, quad_px: &Quad, ow: u32, oh: u32, preset: Preset) -> RgbImage {
    apply(warp(src, quad_px, ow, oh), preset)
}
