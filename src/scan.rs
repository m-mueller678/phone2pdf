//! A scanned page: the photo (at reduced sizes for display), its crop and preset,
//! and full-resolution export.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::{RgbImage, imageops};

use crate::geom::{FULL, Quad, output_size, to_px};
use crate::process::{self, Preset};
use crate::{detect, net, pdf};

const PREVIEW_SIZE: u32 = 2048;
const SMALL_SIZE: u32 = 640;
/// A4 at 300 dpi.
const EXPORT_MAX: f64 = 3508.0;

/// The expensive, GUI-independent part of loading a photo.
pub struct Prepared {
    pub preview: RgbImage,
    pub small: RgbImage,
    pub full_size: [u32; 2],
    pub auto_quad: Option<Quad>,
}

fn shrink(img: &RgbImage, max: u32) -> RgbImage {
    let long = img.width().max(img.height());
    if long <= max {
        return img.clone();
    }
    let s = max as f64 / long as f64;
    let (w, h) = ((img.width() as f64 * s).round() as u32, (img.height() as f64 * s).round() as u32);
    imageops::resize(img, w.max(1), h.max(1), imageops::FilterType::Triangle)
}

pub fn prepare(full: &RgbImage) -> Prepared {
    let preview = shrink(full, PREVIEW_SIZE);
    let small = shrink(&preview, SMALL_SIZE);
    let auto_quad = detect::detect(&preview);
    Prepared { full_size: [full.width(), full.height()], preview, small, auto_quad }
}

pub fn load_file(path: &Path) -> Result<Prepared> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(prepare(&net::decode(&bytes).with_context(|| format!("decoding {}", path.display()))?))
}

pub struct Scan {
    pub id: u32,
    pub name: String,
    pub path: PathBuf,
    pub preview: RgbImage,
    pub small: RgbImage,
    pub auto_quad: Option<Quad>,
    pub quad: Quad,
    pub preset: Preset,
}

impl Scan {
    pub fn new(id: u32, name: String, path: PathBuf, p: Prepared, preset: Preset) -> Self {
        Self {
            id,
            name,
            path,
            quad: p.auto_quad.unwrap_or(FULL),
            auto_quad: p.auto_quad,
            preview: p.preview,
            small: p.small,
            preset,
        }
    }

    /// Render from `src` (any of the stored sizes) so the result is at most `max_long` px on its long side.
    pub fn render_from(&self, src: &RgbImage, max_long: f64) -> RgbImage {
        let q = to_px(&self.quad, src.width() as f64, src.height() as f64);
        let (w, h) = output_size(&q);
        let s = (max_long / w.max(h)).min(1.0);
        process::render(src, &q, (w * s).round() as u32, (h * s).round() as u32, self.preset)
    }
}

pub struct ExportItem {
    pub path: PathBuf,
    pub quad: Quad,
    pub preset: Preset,
}

impl From<&Scan> for ExportItem {
    fn from(s: &Scan) -> Self {
        Self { path: s.path.clone(), quad: s.quad, preset: s.preset }
    }
}

/// Full-resolution export of all pages into one PDF.
pub fn export_pdf(items: &[ExportItem], out: &Path, progress: impl Fn(usize)) -> Result<()> {
    let mut pages = Vec::new();
    for (n, item) in items.iter().enumerate() {
        progress(n);
        let bytes = std::fs::read(&item.path).with_context(|| format!("reading {}", item.path.display()))?;
        let full = net::decode(&bytes)?;
        let q = to_px(&item.quad, full.width() as f64, full.height() as f64);
        let (w, h) = output_size(&q);
        let s = (EXPORT_MAX / w.max(h)).min(1.0);
        let (ow, oh) = ((w * s).round() as u32, (h * s).round() as u32);
        let img = process::render(&full, &q, ow, oh, item.preset);
        let mut jpeg = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(&mut jpeg, 85);
        if item.preset.is_gray() {
            enc.encode_image(&process::to_gray(&img))?;
        } else {
            enc.encode_image(&img)?;
        }
        pages.push(pdf::PdfPage { jpeg, width_px: ow, height_px: oh, gray: item.preset.is_gray() });
    }
    std::fs::write(out, pdf::write(pages)?).with_context(|| format!("writing {}", out.display()))?;
    Ok(())
}
