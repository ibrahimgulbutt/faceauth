//! Face verification and the benchmark. Everything here blocks and expects
//! the caller to hold the camera lock.

use crate::camera::{mean_brightness, CameraManager};
use crate::config::{Config, FlatnessMode};
use crate::detection::{self, FaceDetector};
use crate::flatness;
use crate::liveness;
use crate::recognition::{best_similarity, FaceEngine};
use faceauth_core::{AuthOutcome, BenchmarkReport};
use image::RgbImage;
use log::{error, info, warn};
use std::time::Instant;

pub struct Pipeline<'a> {
    pub config: &'a Config,
    pub detector: &'a FaceDetector,
    pub engine: &'a FaceEngine,
    /// The camera is infrared.
    pub infrared: bool,
}

pub struct Verdict {
    pub outcome: AuthOutcome,
    pub best_score: f32,
}

impl Verdict {
    fn of(outcome: AuthOutcome) -> Self {
        Self { outcome, best_score: 0.0 }
    }
}

/// Capture a short frame sequence and compare it with `enrolled`.
///
/// A match needs a majority of frames above the threshold (one lucky frame is
/// not enough) and, when enabled, a liveness pass over the sequence.
pub fn verify(camera: &CameraManager, p: &Pipeline, enrolled: &[Vec<f32>]) -> Verdict {
    let started = Instant::now();
    let captured = match capture(camera, p) {
        Ok(c) => c,
        Err(e) => {
            error!("Camera error: {e:#}");
            return Verdict::of(AuthOutcome::CameraUnavailable);
        }
    };
    let Captured { frames, faces_first, first_embedding, .. } = captured;

    // Use frame 0's landmarks; if the sensor had not settled yet (common right
    // after resume), give the last frame a chance.
    let mut found = detection::primary(&faces_first).cloned().map(|f| (0, f));
    // Frame 0 was already recognised during capture, with these landmarks.
    let mut first_embedding = if found.is_some() { first_embedding } else { None };
    if found.is_none() && frames.len() > 1 {
        if let Ok(faces_last) = p.detector.detect(frames.last().expect("non-empty")) {
            found = detection::primary(&faces_last).cloned().map(|f| (frames.len() - 1, f));
        }
    }
    let Some((face_frame, face)) = found else {
        let brightness = mean_brightness(&frames[0]);
        info!("No face found (frame brightness {brightness:.0})");
        return Verdict::of(if !(20.0..=235.0).contains(&brightness) { AuthOutcome::BadLighting } else { AuthOutcome::NoFace });
    };

    let kpts = face.kpts;
    if flat_face(p, &frames[face_frame], &face) {
        return Verdict::of(AuthOutcome::NotLive);
    }

    if p.config.security.require_liveness && !liveness::check_liveness(&frames) {
        return Verdict::of(AuthOutcome::NotLive);
    }

    let threshold = p.config.recognition.match_threshold;
    let required = frames.len() / 2 + 1;
    let mut best = -1.0f32;
    let mut votes = 0;
    for (i, frame) in frames.iter().enumerate() {
        let embedding = match (i, first_embedding.take()) {
            (0, Some(precomputed)) => precomputed,
            _ => p.engine.embed(&detection::align(frame, &kpts)),
        };
        match embedding {
            Ok(emb) => {
                let score = best_similarity(&emb, enrolled);
                best = best.max(score);
                if score > threshold {
                    votes += 1;
                }
            }
            Err(e) => error!("Embedding failed: {e:#}"),
        }
        // Stop as soon as the vote is decided either way.
        let remaining = frames.len() - i - 1;
        if votes >= required || votes + remaining < required {
            break;
        }
    }
    info!(
        "Verification: {votes}/{} frames above {threshold:.2} (need {required}), best {best:.3}, {} ms",
        frames.len(),
        started.elapsed().as_millis()
    );
    Verdict {
        outcome: if votes >= required { AuthOutcome::Matched } else { AuthOutcome::NotMatched },
        best_score: best,
    }
}

/// Run the flatness check (infrared cameras only) and log what it found.
/// True only when it is enforced and the face looks like a flat picture.
fn flat_face(p: &Pipeline, frame: &RgbImage, face: &detection::Face) -> bool {
    let sec = &p.config.security;
    if sec.flatness == FlatnessMode::Off || !p.infrared {
        return false;
    }
    let limits = flatness::Limits {
        min_surround: sec.flat_min_surround,
        max_sharpness: sec.flat_max_sharpness,
        min_face_px: p.config.detection.min_face_size as f32,
    };
    let enforce = sec.flatness == FlatnessMode::Enforce;
    let Some(f) = flatness::measure(frame, face, &limits) else {
        info!(target: "audit", "FLATNESS verdict=unmeasured mode={:?} (face at the frame edge)", sec.flatness);
        return false;
    };
    let line = format!(
        "FLATNESS verdict={} surround={:.2} sharpness={:.3} face_px={:.0} mode={:?}{}",
        if f.is_flat() { "flat" } else { "real" },
        f.surround,
        f.sharpness,
        f.face_px,
        sec.flatness,
        f.reason.map(|r| format!(" reason={r:?}")).unwrap_or_default()
    );
    if f.is_flat() {
        warn!(target: "audit", "{line}");
    } else {
        info!(target: "audit", "{line}");
    }
    enforce && f.is_flat()
}

/// Time each stage of the pipeline without comparing against anyone.
pub fn benchmark(camera: &CameraManager, p: &Pipeline) -> anyhow::Result<BenchmarkReport> {
    let total = Instant::now();
    let captured = capture(camera, p)?;
    let primary = detection::primary(&captured.faces_first);
    match primary {
        Some(f) => info!(
            "Benchmark: face {:.0} px wide, brightness {:.0}, detector score {:.2}",
            f.width(),
            detection::face_brightness(&captured.frames[0], f),
            f.score
        ),
        None => info!("Benchmark: no face in view"),
    }
    let face = primary.map(|f| f.kpts);
    let rec_start = Instant::now();
    if let Some(kpts) = face {
        // Frame 0 was recognised during capture; time the rest here.
        for frame in captured.frames.iter().skip(1) {
            p.engine.embed(&detection::align(frame, &kpts))?;
        }
    }
    let recognition_ms = captured.first_embed_ms + ms(rec_start);
    let (w, h) = captured.frames[0].dimensions();
    Ok(BenchmarkReport {
        camera: camera.describe().unwrap_or_else(|| "unknown".into()),
        recognizer: p.config.recognition.model.describe().to_string(),
        resolution: format!("{w}×{h}"),
        capture_ms: captured.capture_ms,
        detection_ms: captured.detection_ms,
        recognition_ms,
        total_ms: ms(total),
        face_brightness: primary.map(|f| detection::face_brightness(&captured.frames[0], f)),
        infrared: p.infrared,
    })
}

struct Captured {
    frames: Vec<RgbImage>,
    faces_first: Vec<detection::Face>,
    /// Embedding of frame 0 (aligned with its own primary face), computed
    /// while the camera was still capturing.
    first_embedding: Option<anyhow::Result<Vec<f32>>>,
    capture_ms: f32,
    detection_ms: f32,
    first_embed_ms: f32,
}

/// Open the camera and grab the sequence. While the remaining frames are being
/// captured, frame 0 is detected and recognised on another thread, which hides
/// most of that work behind the camera. The camera is closed before returning
/// so the LED goes off as early as possible.
fn capture(camera: &CameraManager, p: &Pipeline) -> anyhow::Result<Captured> {
    let cap_start = Instant::now();
    let mut session = camera.start_session(p.config.camera.warmup_frames)?;
    let first = session.capture_frame()?;
    let cam = &p.config.camera;
    let (analysed, rest) = std::thread::scope(|s| {
        let worker = s.spawn(|| {
            let t = Instant::now();
            let faces = p.detector.detect(&first);
            let detection_ms = ms(t);
            let t = Instant::now();
            let embedding = faces
                .as_ref()
                .ok()
                .and_then(|f| detection::primary(f))
                .map(|face| p.engine.embed(&detection::align(&first, &face.kpts)));
            (faces, detection_ms, embedding, ms(t))
        });
        let rest = session.capture_sequence(cam.sequence_length.saturating_sub(1), cam.sequence_interval_ms);
        (worker.join(), rest)
    });
    drop(session);
    let capture_ms = ms(cap_start);
    let (faces_first, detection_ms, first_embedding, first_embed_ms) = match analysed {
        Ok((Ok(faces), det_ms, emb, emb_ms)) => (faces, det_ms, emb, emb_ms),
        Ok((Err(e), ..)) => return Err(e),
        Err(_) => anyhow::bail!("Analysis thread panicked"),
    };
    let mut frames = vec![first];
    // A failure capturing the tail is not fatal: fewer frames just make the
    // vote stricter.
    frames.extend(rest.unwrap_or_default());
    Ok(Captured { frames, faces_first, first_embedding, capture_ms, detection_ms, first_embed_ms })
}

fn ms(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}
