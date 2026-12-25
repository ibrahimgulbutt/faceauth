//! Flatness check: is the face in front of an infrared camera a real 3D head,
//! or a flat picture (phone screen, printout) held up to it?
//!
//! An IR camera lights the scene itself, and that light falls off fast with
//! distance. Two signals follow from that:
//!
//! * **surround**: brightness of the inner face ÷ brightness just beside the
//!   face. Behind a real head is the far room, so it is dark (≈ 4–11× darker
//!   in tests). Around a face in a picture is the paper or phone, as close to
//!   the light as the face (≈ 1.3–3.5×). The darker of the two sides is used:
//!   a hand or shoulder next to a real face lights one side, a picture lights both.
//!   Logged, but off by default (`flat_min_surround = 0`): a wall about a metre
//!   behind a real user also gives ≈ 2, the same as a phone.
//! * **sharpness**: high-frequency energy of the inner face, relative to its
//!   brightness. Real skin is smooth (≈ 0.06–0.18); a screen's pixel grid and
//!   glare add fine patterns (≈ 0.16–0.45).
//!
//! It also notes faces smaller than `detection.min_face_size`, which enrollment
//! already refuses but login did not check.
//!
//! Only meaningful on an infrared camera: with a colour webcam the room light,
//! not the camera, lights the scene, so `check` returns `None` there.
//! Numbers measured on a ThinkPad T14s Gen 2i IR camera (eval/flatness.py).

use crate::detection::Face;
use image::RgbImage;

#[derive(Debug, Clone, Copy)]
pub struct Flatness {
    pub surround: f32,
    pub sharpness: f32,
    pub face_px: f32,
    pub reason: Option<&'static str>,
}

impl Flatness {
    pub fn is_flat(&self) -> bool {
        self.reason.is_some()
    }
}

pub struct Limits {
    pub min_surround: f32,
    pub max_sharpness: f32,
    pub min_face_px: f32,
}

/// Flatness signals for `face` in `frame` (an IR frame: all channels equal).
/// `None` when the face is too close to the frame edge to measure beside it.
pub fn measure(frame: &RgbImage, face: &Face, limits: &Limits) -> Option<Flatness> {
    let [x1, y1, x2, y2] = face.bbox;
    let (w, h) = (x2 - x1, y2 - y1);
    let [le, re, _, lm, rm] = face.kpts;

    let inner = region_mean(frame, le[0], le[1], re[0], (lm[1] + rm[1]) / 2.0)?;

    let band = 0.35 * w;
    let (yt, yb) = (y1 + 0.25 * h, y1 + 0.75 * h);
    let left = region_median(frame, x1 - band - 0.05 * w, yt, x1 - 0.05 * w, yb);
    let right = region_median(frame, x2 + 0.05 * w, yt, x2 + band + 0.05 * w, yb);
    let side = match (left, right) {
        (Some(l), Some(r)) => l.min(r),
        (Some(s), None) | (None, Some(s)) => s,
        (None, None) => return None,
    };
    let surround = inner / side.max(1.0);
    let sharpness = laplacian_energy(frame, le[0], le[1], re[0], (lm[1] + rm[1]) / 2.0)? / inner.max(1.0);

    let reason = if w < limits.min_face_px {
        Some("face too small")
    } else if surround < limits.min_surround {
        Some("evenly lit around the face")
    } else if sharpness > limits.max_sharpness {
        Some("screen-like texture")
    } else {
        None
    };
    Some(Flatness { surround, sharpness, face_px: w, reason })
}

/// Integer pixel bounds clamped to the image, or None if under 3×3.
fn bounds(img: &RgbImage, x1: f32, y1: f32, x2: f32, y2: f32) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let (x1, x2) = (x1.clamp(0.0, w) as u32, x2.clamp(0.0, w) as u32);
    let (y1, y2) = (y1.clamp(0.0, h) as u32, y2.clamp(0.0, h) as u32);
    (x2 >= x1 + 3 && y2 >= y1 + 3).then_some((x1, y1, x2, y2))
}

fn region_mean(img: &RgbImage, x1: f32, y1: f32, x2: f32, y2: f32) -> Option<f32> {
    let (x1, y1, x2, y2) = bounds(img, x1, y1, x2, y2)?;
    let mut sum = 0u64;
    for y in y1..y2 {
        for x in x1..x2 {
            sum += img.get_pixel(x, y).0[0] as u64;
        }
    }
    Some(sum as f32 / ((x2 - x1) * (y2 - y1)) as f32)
}

fn region_median(img: &RgbImage, x1: f32, y1: f32, x2: f32, y2: f32) -> Option<f32> {
    let (x1, y1, x2, y2) = bounds(img, x1, y1, x2, y2)?;
    if (x2 - x1) * (y2 - y1) <= 20 {
        return None;
    }
    let mut hist = [0u32; 256];
    for y in y1..y2 {
        for x in x1..x2 {
            hist[img.get_pixel(x, y).0[0] as usize] += 1;
        }
    }
    let half = ((x2 - x1) * (y2 - y1) + 1) / 2;
    let mut seen = 0;
    for (v, &n) in hist.iter().enumerate() {
        seen += n;
        if seen >= half {
            return Some(v as f32);
        }
    }
    None
}

/// Mean |4-neighbour Laplacian| over the region's interior.
fn laplacian_energy(img: &RgbImage, x1: f32, y1: f32, x2: f32, y2: f32) -> Option<f32> {
    let (x1, y1, x2, y2) = bounds(img, x1, y1, x2, y2)?;
    if x2 - x1 < 5 || y2 - y1 < 5 {
        return None;
    }
    let px = |x: u32, y: u32| img.get_pixel(x, y).0[0] as f32;
    let (mut sum, mut n) = (0f32, 0u32);
    for y in y1 + 1..y2 - 1 {
        for x in x1 + 1..x2 - 1 {
            let lap = 4.0 * px(x, y) - px(x - 1, y) - px(x + 1, y) - px(x, y - 1) - px(x, y + 1);
            sum += lap.abs();
            n += 1;
        }
    }
    Some(sum / n as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { min_surround: 3.0, max_sharpness: 0.22, min_face_px: 80.0 };

    fn face(x1: f32, y1: f32, x2: f32, y2: f32) -> Face {
        let (w, h) = (x2 - x1, y2 - y1);
        Face {
            score: 0.9,
            bbox: [x1, y1, x2, y2],
            kpts: [
                [x1 + 0.3 * w, y1 + 0.4 * h],
                [x1 + 0.7 * w, y1 + 0.4 * h],
                [x1 + 0.5 * w, y1 + 0.6 * h],
                [x1 + 0.35 * w, y1 + 0.8 * h],
                [x1 + 0.65 * w, y1 + 0.8 * h],
            ],
        }
    }

    /// Bright smooth face on a dark background: a real head under IR.
    #[test]
    fn lit_face_on_dark_room_is_real() {
        let img = RgbImage::from_fn(640, 360, |x, y| {
            let v = if (250..370).contains(&x) && (100..240).contains(&y) { 150 } else { 20 };
            image::Rgb([v, v, v])
        });
        let f = measure(&img, &face(250.0, 100.0, 370.0, 240.0), &LIMITS).unwrap();
        assert!(!f.is_flat(), "{f:?}");
        assert!(f.surround > 5.0);
    }

    /// The same face with equally bright surroundings: a picture on paper.
    #[test]
    fn evenly_lit_surroundings_are_flat() {
        let img = RgbImage::from_fn(640, 360, |x, y| {
            let v = if (250..370).contains(&x) && (100..240).contains(&y) { 150 } else { 120 };
            image::Rgb([v, v, v])
        });
        let f = measure(&img, &face(250.0, 100.0, 370.0, 240.0), &LIMITS).unwrap();
        assert_eq!(f.reason, Some("evenly lit around the face"));
    }

    /// A hand beside a real face lights one side only; the dark side decides.
    #[test]
    fn one_bright_side_is_still_real() {
        let img = RgbImage::from_fn(640, 360, |x, y| {
            let v = if (250..370).contains(&x) && (100..240).contains(&y) {
                150
            } else if (190..250).contains(&x) {
                140
            } else {
                20
            };
            image::Rgb([v, v, v])
        });
        let f = measure(&img, &face(250.0, 100.0, 370.0, 240.0), &LIMITS).unwrap();
        assert!(!f.is_flat(), "{f:?}");
    }

    /// A fine checkerboard on the face: a screen's pixel grid.
    #[test]
    fn pixel_grid_is_flat() {
        let img = RgbImage::from_fn(640, 360, |x, y| {
            let v = if (250..370).contains(&x) && (100..240).contains(&y) {
                if (x + y) % 2 == 0 { 180 } else { 120 }
            } else {
                20
            };
            image::Rgb([v, v, v])
        });
        let f = measure(&img, &face(250.0, 100.0, 370.0, 240.0), &LIMITS).unwrap();
        assert_eq!(f.reason, Some("screen-like texture"));
    }

    /// Same numbers as the Python prototype (eval/flatness.py) on real IR frames.
    /// `FACEAUTH_FLAT_PARITY=~/.cache/faceauth-eval/flat_parity.json cargo test -p faceauthd parity -- --ignored`
    #[test]
    #[ignore = "needs frames exported by the eval scripts"]
    fn parity_with_python() {
        let path = std::env::var("FACEAUTH_FLAT_PARITY").expect("set FACEAUTH_FLAT_PARITY");
        let cases: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let limits = Limits { min_surround: 0.0, max_sharpness: 2.0, min_face_px: 0.0 };
        let mut worst = (0f32, 0f32);
        for c in &cases {
            let f = |v: &serde_json::Value| v.as_f64().unwrap() as f32;
            let (w, h) = (c["w"].as_u64().unwrap() as u32, c["h"].as_u64().unwrap() as u32);
            let grey = std::fs::read(c["raw"].as_str().unwrap()).unwrap();
            let img = RgbImage::from_fn(w, h, |x, y| {
                let v = grey[(y * w + x) as usize];
                image::Rgb([v, v, v])
            });
            let b: Vec<f32> = c["bbox"].as_array().unwrap().iter().map(f).collect();
            let k: Vec<[f32; 2]> = c["kpts"].as_array().unwrap().iter().map(|p| [f(&p[0]), f(&p[1])]).collect();
            let face = Face { score: 1.0, bbox: [b[0], b[1], b[2], b[3]], kpts: [k[0], k[1], k[2], k[3], k[4]] };
            let m = measure(&img, &face, &limits).unwrap();
            let ds = (m.surround - f(&c["surround"])).abs() / f(&c["surround"]);
            let dt = (m.sharpness - f(&c["sharpness"])).abs() / f(&c["sharpness"]);
            worst = (worst.0.max(ds), worst.1.max(dt));
        }
        println!("PARITY {} cases, worst relative difference: surround {:.3}, sharpness {:.3}", cases.len(), worst.0, worst.1);
        assert!(worst.0 < 0.05 && worst.1 < 0.05);
    }

    #[test]
    fn small_face_is_noted() {
        let img = RgbImage::from_fn(640, 360, |x, y| {
            let v = if (300..350).contains(&x) && (150..200).contains(&y) { 150 } else { 20 };
            image::Rgb([v, v, v])
        });
        let f = measure(&img, &face(300.0, 150.0, 350.0, 200.0), &LIMITS).unwrap();
        assert_eq!(f.reason, Some("face too small"));
    }
}
