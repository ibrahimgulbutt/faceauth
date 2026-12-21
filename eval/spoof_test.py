"""Record what the IR camera sees during a photo/screen attack and simulate unlocks.

usage: python3 spoof_test.py <name> [seconds]
Each simulated unlock = 3 consecutive frames, like the daemon: face on frame 0,
liveness (avg frame diff 0.002-0.15), and at least 2 of 3 frames above 0.55.
"""
import glob
import os
import subprocess
import sys
import tempfile

import cv2
import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fa  # noqa: E402

name = sys.argv[1]
secs = float(sys.argv[2]) if len(sys.argv) > 2 else 8
HOME = os.path.expanduser("~")
W, H = 640, 360
out = f"{HOME}/.cache/faceauth-eval/spoof/{name}"
os.makedirs(out, exist_ok=True)
n = int(secs * 30) + 15
with tempfile.NamedTemporaryFile(suffix=".raw") as r:
    subprocess.run(["v4l2-ctl", "-d", "/dev/video2", "--set-fmt-video=width=640,height=360,pixelformat=GREY",
                    "--stream-mmap", f"--stream-count={n}", "--stream-to=" + r.name], check=True, capture_output=True)
    d = np.fromfile(r.name, np.uint8)
G = d[: len(d) // (W * H) * W * H].reshape(-1, H, W)[15:]
for i, f in enumerate(G):
    cv2.imwrite(f"{out}/f_{i:04d}.png", f)

p = fa.Pipeline()
ef = sorted(glob.glob(f"{HOME}/.cache/faceauth-eval/me/enroll/*.png"))
T = np.array([p.embed_image(cv2.cvtColor(cv2.imread(ef[i], 0), cv2.COLOR_GRAY2RGB))[0]
              for i in np.linspace(0, len(ef) - 1, 10).astype(int)])
attempts = found = unlocks = 0
scores, live, crops = [], [], []
for i in range(0, len(G) - 2, 3):
    tri = [cv2.cvtColor(g, cv2.COLOR_GRAY2RGB) for g in G[i:i + 3]]
    attempts += 1
    diff = np.mean([np.abs(tri[k].astype(int) - tri[k + 1].astype(int)).mean() / 255 for k in range(2)])
    live.append(diff)
    fc = p.primary(p.detect(tri[0]))
    if fc is None:
        continue
    found += 1
    ss = [(T @ p.embed(p.align(t, fc[2]))).max() for t in tri]
    scores.append(max(ss))
    if 0.002 < diff < 0.15 and sum(s > 0.55 for s in ss) >= 2:
        unlocks += 1
    if len(crops) < 6:
        crops.append(fa.brighten_if_dark(p.align(tri[0], fc[2]), 70))
print(f"{name}: {attempts} simulated unlocks, face found in {found}, UNLOCKED {unlocks}")
if scores:
    print("match scores: min %.3f median %.3f max %.3f" % (min(scores), np.median(scores), max(scores)))
print("liveness: passed %d of %d" % (sum(0.002 < x < 0.15 for x in live), len(live)))
idx = np.linspace(0, len(G) - 1, 6).astype(int)
cv2.imwrite(f"{out}/../{name}_raw.png", np.hstack([cv2.resize(cv2.convertScaleAbs(G[i], alpha=3), (320, 180)) for i in idx]))
if crops:
    cv2.imwrite(f"{out}/../{name}_faces.png", np.hstack(crops))
