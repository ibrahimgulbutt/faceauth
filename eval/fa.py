"""Python copy of FaceAuth's recognition pipeline (faceauthd/src/detection.rs,
recognition.rs, camera.rs::mean_brightness), for offline accuracy testing.

It uses the installed model files, so its scores should match the daemon's.
"""
import numpy as np
import cv2
import onnxruntime as ort

MODELS = "/usr/share/faceauth/models"
DET_SIZE = 640
STRIDES = (8, 16, 32)
ANCHORS = 2
NMS_IOU = 0.4
DARK_FRAME = 60.0
DARK_FACE = 70.0
BRIGHTEN_TARGET = 110.0
ARCFACE_REF = np.array([
    [38.2946, 51.6963], [73.5318, 51.5014], [56.0252, 71.7366],
    [41.5493, 92.3655], [70.7299, 92.2041]], dtype=np.float32)


def mean_brightness(img):
    flat = img.reshape(-1)
    return float(flat[::7].mean()) if flat.size else 0.0


def brighten_if_dark(img, threshold):
    mean = mean_brightness(img)
    if mean >= threshold or mean <= 0.0:
        return img
    gamma = np.clip(np.log(BRIGHTEN_TARGET / 255.0) / np.log(max(mean, 4.0) / 255.0), 0.4, 1.0)
    lut = np.round(255.0 * (np.arange(256) / 255.0) ** gamma).astype(np.uint8)
    return lut[img]


def _sess(path):
    o = ort.SessionOptions()
    o.intra_op_num_threads = 4
    return ort.InferenceSession(path, o, providers=["CPUExecutionProvider"])


class Pipeline:
    def __init__(self, recognizer="arcface_r50.onnx", det_threshold=0.3):
        self.det = _sess(f"{MODELS}/det_500m.onnx")
        self.rec = _sess(f"{MODELS}/{recognizer}")
        self.det_in = self.det.get_inputs()[0].name
        self.rec_in = self.rec.get_inputs()[0].name
        self.threshold = det_threshold

    # ---- detection (ScrFD) -------------------------------------------------
    def detect(self, rgb):
        h, w = rgb.shape[:2]
        scale = min(DET_SIZE / w, DET_SIZE / h)
        img = brighten_if_dark(rgb, DARK_FRAME)
        nw = int(np.clip(round(w * scale), 1, DET_SIZE))
        nh = int(np.clip(round(h * scale), 1, DET_SIZE))
        resized = cv2.resize(img, (nw, nh), interpolation=cv2.INTER_LINEAR)
        data = np.full((DET_SIZE, DET_SIZE, 3), -127.5 / 128.0, np.float32)
        data[:nh, :nw] = (resized.astype(np.float32) - 127.5) / 128.0
        tensor = data.transpose(2, 0, 1)[None]
        outs = self.det.run(None, {self.det_in: tensor})
        grouped = [[None, None, None] for _ in STRIDES]
        for o in outs:
            o = o.reshape(-1, o.shape[-1])
            n, c = o.shape
            for lvl, s in enumerate(STRIDES):
                g = DET_SIZE // s
                if g * g * ANCHORS == n:
                    idx = {1: 0, 4: 1, 10: 2}.get(c)
                    if idx is not None:
                        grouped[lvl][idx] = o
        cands = []
        for lvl, s in enumerate(STRIDES):
            scores, boxes, kps = grouped[lvl]
            if scores is None or boxes is None:
                continue
            g = DET_SIZE // s
            for i in np.nonzero(scores[:, 0] >= self.threshold)[0]:
                cell = i // ANCHORS
                cx, cy = (cell % g) * s, (cell // g) * s
                d = boxes[i]
                bbox = np.array([cx - d[0] * s, cy - d[1] * s, cx + d[2] * s, cy + d[3] * s]) / scale
                if bbox[2] - bbox[0] < 2 or bbox[3] - bbox[1] < 2:
                    continue
                k = kps[i].reshape(5, 2) * s
                k = (k + [cx, cy]) / scale
                cands.append((float(scores[i, 0]), bbox, k))
        faces = _nms(cands)
        faces.sort(key=lambda f: -_area(f[1]))
        return faces

    @staticmethod
    def primary(faces):
        if not faces:
            return None
        best = max(f[0] for f in faces)
        ok = [f for f in faces if f[0] >= best * 0.6]
        return max(ok, key=lambda f: _area(f[1]))

    # ---- alignment + embedding (ArcFace) -----------------------------------
    @staticmethod
    def align(rgb, kpts):
        a, b, tx, ty = _similarity(kpts, ARCFACE_REF)
        m = np.array([[a, -b, tx], [b, a, ty]], np.float32)
        return cv2.warpAffine(rgb, m, (112, 112), flags=cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE)

    def embed(self, face112):
        face = brighten_if_dark(face112, DARK_FACE)
        x = ((face.astype(np.float32) - 127.5) / 127.5).transpose(2, 0, 1)[None]
        e = self.rec.run(None, {self.rec_in: x})[0][0]
        return e / np.linalg.norm(e)

    def embed_image(self, rgb):
        """Embedding of the primary face in an RGB image, or None if no face."""
        f = self.primary(self.detect(rgb))
        if f is None:
            return None, None
        return self.embed(self.align(rgb, f[2])), f


def _area(b):
    return max(b[2] - b[0], 0) * max(b[3] - b[1], 0)


def _iou(a, b):
    ix = max(min(a[2], b[2]) - max(a[0], b[0]), 0)
    iy = max(min(a[3], b[3]) - max(a[1], b[1]), 0)
    inter = ix * iy
    u = _area(a) + _area(b) - inter
    return inter / u if u > 0 else 0.0


def _containment(a, b):
    ix = max(min(a[2], b[2]) - max(a[0], b[0]), 0)
    iy = max(min(a[3], b[3]) - max(a[1], b[1]), 0)
    s = min(_area(a), _area(b))
    return ix * iy / s if s > 0 else 0.0


def _nms(cands):
    cands = sorted(cands, key=lambda c: -c[0])
    kept = []
    for c in cands:
        if all(_iou(k[1], c[1]) <= NMS_IOU and _containment(k[1], c[1]) <= 0.6 for k in kept):
            kept.append(c)
    return kept


def _similarity(src, dst):
    """Least-squares similarity transform src -> dst, as estimate_similarity in detection.rs."""
    c = src.mean(0)
    cd = dst.mean(0)
    s = src - c
    d = dst - cd
    sx2 = (s ** 2).sum()
    if sx2 < 1e-6:
        return 1.0, 0.0, cd[0] - c[0], cd[1] - c[1]
    a = (s[:, 0] * d[:, 0] + s[:, 1] * d[:, 1]).sum() / sx2
    b = (s[:, 0] * d[:, 1] - s[:, 1] * d[:, 0]).sum() / sx2
    return a, b, cd[0] - a * c[0] + b * c[1], cd[1] - b * c[0] - a * c[1]
