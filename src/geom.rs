//! The crop quadrilateral. Perspective maps come from `imageproc::geometric_transformations::Projection`.

use imageproc::geometric_transformations::Projection;

pub type P = [f64; 2];

/// Crop corners in the order they appear in the *output*: top-left, top-right,
/// bottom-right, bottom-left. Coordinates are normalised to the photo (0..1).
pub type Quad = [P; 4];

pub const FULL: Quad = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

pub fn dist(a: P, b: P) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

pub fn to_px(q: &Quad, w: f64, h: f64) -> Quad {
    q.map(|[x, y]| [x * w, y * h])
}

/// The projective map taking each `from[i]` onto `to[i]`.
pub fn projection(from: &[P; 4], to: &[P; 4]) -> Option<Projection> {
    let f = |q: &[P; 4]| q.map(|[x, y]| (x as f32, y as f32));
    Projection::from_control_points(f(from), f(to))
}

/// Output size (width, height) of a quad given in pixel coordinates:
/// the average lengths of opposite edges.
pub fn output_size(q_px: &Quad) -> (f64, f64) {
    let w = (dist(q_px[0], q_px[1]) + dist(q_px[3], q_px[2])) / 2.0;
    let h = (dist(q_px[0], q_px[3]) + dist(q_px[1], q_px[2])) / 2.0;
    (w.max(1.0), h.max(1.0))
}

/// True if the quad is convex, non-degenerate and in clockwise (screen) order.
pub fn is_valid(q: &Quad) -> bool {
    let mut area = 0.0;
    for i in 0..4 {
        let (a, b, c) = (q[i], q[(i + 1) % 4], q[(i + 2) % 4]);
        let cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
        if cross <= 0.0 {
            return false;
        }
        area += a[0] * b[1] - b[0] * a[1];
    }
    area.abs() / 2.0 > 1e-4
}

/// Orders four points as top-left, top-right, bottom-right, bottom-left.
pub fn order_corners(mut pts: [P; 4]) -> Quad {
    let cx = pts.iter().map(|p| p[0]).sum::<f64>() / 4.0;
    let cy = pts.iter().map(|p| p[1]).sum::<f64>() / 4.0;
    // Increasing angle with y pointing down = clockwise on screen.
    pts.sort_by(|a, b| (a[1] - cy).atan2(a[0] - cx).total_cmp(&(b[1] - cy).atan2(b[0] - cx)));
    let start = (0..4).min_by(|&i, &j| (pts[i][0] + pts[i][1]).total_cmp(&(pts[j][0] + pts[j][1]))).unwrap();
    [0, 1, 2, 3].map(|k| pts[(start + k) % 4])
}

/// Rotate the output by 90°: clockwise when `cw`.
pub fn rotate(q: &Quad, cw: bool) -> Quad {
    if cw { [q[3], q[0], q[1], q[2]] } else { [q[1], q[2], q[3], q[0]] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_and_rotation() {
        let q = order_corners([[1.0, 1.0], [0.0, 0.0], [0.0, 1.0], [1.0, 0.0]]);
        assert_eq!(q, FULL);
        assert!(is_valid(&q));
        let r = rotate(&q, true);
        assert!(is_valid(&r));
        assert_eq!(rotate(&r, false), q);
    }
}
