"""Flatness signals for IR frames: a real face is a 3D object close to the IR
light, a photo or screen is a flat plane.

Signals (all from the raw grey frame plus the detector's box and landmarks):
  surround   face brightness / brightness just left and right of the face.
             Real: the background is far from the IR light, so it is much darker.
             Photo/screen: the paper or phone around the face is as close as the face.
  falloff    nose-tip brightness / outer-cheek brightness. A curved face turns away
             from the light at the sides; a flat print is lit evenly.
  glint      brightest eye pixel vs the eye's median: the IR light makes a sharp
             reflection in a real cornea.
  sharpness  high-frequency energy of the face (prints and screens blur or add patterns).
"""
import numpy as np


def _box(img, x1, y1, x2, y2):
    h, w = img.shape
    x1, x2 = int(max(0, min(w, x1))), int(max(0, min(w, x2)))
    y1, y2 = int(max(0, min(h, y1))), int(max(0, min(h, y2)))
    if x2 - x1 < 2 or y2 - y1 < 2:
        return None
    return img[y1:y2, x1:x2]


def _mean(a):
    return float(a.mean()) if a is not None and a.size else np.nan


def signals(grey, face):
    """grey: HxW uint8 raw frame; face: (score, bbox, kpts) from fa.Pipeline.detect."""
    g = grey.astype(np.float32)
    _, (x1, y1, x2, y2), k = face
    w, h = x2 - x1, y2 - y1
    le, re, nose, lm, rm = k
    eye_d = np.linalg.norm(re - le)

    # inner face: between the eyes and the mouth
    inner = _box(g, le[0], le[1], re[0], (lm[1] + rm[1]) / 2)
    # side bands just outside the face box, at eye-to-mouth height
    band = 0.35 * w
    yt, yb = y1 + 0.25 * h, y1 + 0.75 * h
    left = _box(g, x1 - band - 0.05 * w, yt, x1 - 0.05 * w, yb)
    right = _box(g, x2 + 0.05 * w, yt, x2 + band + 0.05 * w, yb)
    sides = [s for s in (left, right) if s is not None and s.size > 20]
    # darker side: a hand or shoulder can light one side of a real face, a photo lights both
    side_mean = min(np.median(s) for s in sides) if sides else np.nan
    face_mean = _mean(inner)
    surround = face_mean / max(side_mean, 1.0)

    # nose tip vs outer cheeks (outside the eye line, at nose height)
    r = max(2, int(0.12 * eye_d))
    nose_p = _box(g, nose[0] - r, nose[1] - r, nose[0] + r, nose[1] + r)
    off = 0.95 * eye_d
    cheek_l = _box(g, nose[0] - off - r, nose[1] - r, nose[0] - off + r, nose[1] + r)
    cheek_r = _box(g, nose[0] + off - r, nose[1] - r, nose[0] + off + r, nose[1] + r)
    cheeks = np.nanmean([_mean(cheek_l), _mean(cheek_r)])
    falloff = _mean(nose_p) / max(cheeks, 1.0)

    # corneal glint
    er = max(2, int(0.18 * eye_d))
    glints = []
    for e in (le, re):
        patch = _box(g, e[0] - er, e[1] - er, e[0] + er, e[1] + er)
        if patch is not None:
            glints.append(float(patch.max()) / max(float(np.median(patch)), 1.0))
    glint = max(glints) if glints else np.nan

    # sharpness: Laplacian energy of the inner face, normalised by brightness
    if inner is not None and inner.shape[0] > 4 and inner.shape[1] > 4:
        lap = (inner[1:-1, 1:-1] * 4 - inner[:-2, 1:-1] - inner[2:, 1:-1] - inner[1:-1, :-2] - inner[1:-1, 2:])
        sharp = float(np.abs(lap).mean()) / max(face_mean, 1.0)
    else:
        sharp = np.nan
    return {"surround": surround, "falloff": falloff, "glint": glint, "sharpness": sharp,
            "face_px": float(w), "face_mean": face_mean}
