//! Automatic page detection (doc-quad).

use image::RgbImage;

use crate::geom::{P, Quad, is_valid, order_corners};

/// Returns the detected page as a normalised quad, or `None` if nothing convincing was found.
pub fn detect(img: &RgbImage) -> Option<Quad> {
    let (w, h) = (img.width(), img.height());
    let gray = image::imageops::grayscale(img);
    let buf = doc_quad::DocBuffer::new(gray.as_raw(), w, h, w).ok()?;
    let found = doc_quad::find_document(&buf).ok()??;
    let pts: [P; 4] = found.points.map(|p| [p.x as f64 / w as f64, p.y as f64 / h as f64]);
    let quad = order_corners(pts);
    is_valid(&quad).then_some(quad)
}
