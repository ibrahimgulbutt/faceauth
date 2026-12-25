"""Stranger test: how close do thousands of public faces get to the enrolled user?

usage: python3 stranger_test.py <me_enroll_dir> <me_probe_dir> <lfw_dir> <out_dir>

* "Me" templates: 10 frames spread across <me_enroll_dir> (like FaceAuth's 10 samples).
* Genuine probes: every frame in <me_probe_dir>, scored against the templates.
* Strangers: every LFW photo, turned grey (the IR camera has no colour),
  scored against the templates the way the daemon scores a frame
  (best cosine similarity over the templates).
* Also: LFW stranger-vs-stranger pairs (one photo per person), for the
  model's general false-match rate at each pass mark.
"""
import glob
import json
import os
import sys

import cv2
import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fa  # noqa: E402

enroll_dir, probe_dir, lfw_dir, out = sys.argv[1:5]
os.makedirs(out, exist_ok=True)
p = fa.Pipeline()


def grey_rgb(path):
    g = cv2.imread(path, cv2.IMREAD_GRAYSCALE)
    return cv2.cvtColor(g, cv2.COLOR_GRAY2RGB)


def embed_dir(files):
    embs, kept = [], []
    for f in files:
        e, _ = p.embed_image(grey_rgb(f))
        if e is not None:
            embs.append(e)
            kept.append(f)
    return np.array(embs, np.float32), kept


# --- me -------------------------------------------------------------------
ef = sorted(glob.glob(f"{enroll_dir}/*.png"))
templates, tf = embed_dir([ef[i] for i in np.linspace(0, len(ef) - 1, 10).astype(int)])
probes, pf = embed_dir(sorted(glob.glob(f"{probe_dir}/*.png")))
genuine = (probes @ templates.T).max(1) if len(probes) else np.array([])
print(f"me: {len(templates)} templates, {len(probes)} probes, genuine min {genuine.min():.3f} "
      f"median {np.median(genuine):.3f}" if len(genuine) else "me: no probes")

# --- strangers (cached: the slow part) -----------------------------------
cache = os.path.join(out, "lfw_embeddings.npz")
if os.path.exists(cache):
    z = np.load(cache, allow_pickle=True)
    lfw, lfw_files = z["emb"], list(z["files"])
else:
    files = sorted(glob.glob(f"{lfw_dir}/*/*.jpg"))
    embs, lfw_files = [], []
    for i, f in enumerate(files):
        e, _ = p.embed_image(grey_rgb(f))
        if e is not None:
            embs.append(e)
            lfw_files.append(f)
        if i % 500 == 0:
            print(f"  strangers: {i}/{len(files)}", flush=True)
    lfw = np.array(embs, np.float32)
    np.savez(cache, emb=lfw, files=np.array(lfw_files))
people = np.array([f.split("/")[-2] for f in lfw_files])
vs_me = (lfw @ templates.T).max(1)

# --- stranger vs stranger (one photo per person) --------------------------
_, first = np.unique(people, return_index=True)
one = lfw[first]
sim = one @ one.T
iu = np.triu_indices(len(one), 1)
pairs = sim[iu]

# same person, different photos (shows the model separates people at all)
same = []
for name in np.unique(people):
    idx = np.nonzero(people == name)[0]
    if len(idx) > 1:
        s = lfw[idx] @ lfw[idx].T
        same.extend(s[np.triu_indices(len(idx), 1)].tolist())
same = np.array(same)

marks = [0.40, 0.45, 0.50, 0.55, 0.60, 0.65]
top = np.argsort(-vs_me)[:12]
report = {
    "templates": len(templates),
    "genuine": {"n": int(len(genuine)), "min": float(genuine.min()) if len(genuine) else None,
                "median": float(np.median(genuine)) if len(genuine) else None,
                "pass_at": {str(m): float((genuine > m).mean()) for m in marks} if len(genuine) else None},
    "strangers_vs_me": {"n_photos": int(len(vs_me)), "n_people": int(len(np.unique(people))),
                        "max": float(vs_me.max()), "p99_9": float(np.quantile(vs_me, 0.999)),
                        "above": {str(m): int((vs_me > m).sum()) for m in marks},
                        "closest": [{"file": lfw_files[i].split("/")[-1], "score": float(vs_me[i])} for i in top]},
    "stranger_pairs": {"n": int(len(pairs)), "max": float(pairs.max()),
                       "rate_above": {str(m): float((pairs > m).mean()) for m in marks}},
    "same_person_pairs": {"n": int(len(same)), "median": float(np.median(same)),
                          "rate_above": {str(m): float((same > m).mean()) for m in marks}},
}
json.dump(report, open(os.path.join(out, "report.json"), "w"), indent=2)
np.savez(os.path.join(out, "scores.npz"), genuine=genuine, vs_me=vs_me, pairs=pairs, same=same)

# contact sheet of the closest lookalikes (aligned, as the model saw them)
tiles = []
for i in top[:8]:
    rgb = grey_rgb(lfw_files[i])
    f = p.primary(p.detect(rgb))
    t = p.align(rgb, f[2])
    cv2.putText(t, f"{vs_me[i]:.2f}", (3, 108), cv2.FONT_HERSHEY_SIMPLEX, 0.4, (255, 255, 0), 1)
    tiles.append(t)
cv2.imwrite(os.path.join(out, "closest_strangers.png"), cv2.resize(np.hstack(tiles), None, fx=2, fy=2))
print(json.dumps(report, indent=2))
