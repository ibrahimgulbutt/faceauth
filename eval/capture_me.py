"""Record IR frames of the person in front of the laptop, the way FaceAuth sees them.

usage: python3 capture_me.py <out_dir> <seconds> [label]
Saves every 3rd frame as PNG (grey, 640x360) after a short warm-up.
"""
import os
import subprocess
import sys
import tempfile

import cv2
import numpy as np

DEV, W, H = "/dev/video2", 640, 360
out, secs = sys.argv[1], float(sys.argv[2])
label = sys.argv[3] if len(sys.argv) > 3 else "me"
os.makedirs(out, exist_ok=True)
n = int(secs * 30) + 15
with tempfile.NamedTemporaryFile(suffix=".raw") as raw:
    subprocess.run(["v4l2-ctl", "-d", DEV, f"--set-fmt-video=width={W},height={H},pixelformat=GREY",
                    "--stream-mmap", f"--stream-count={n}", f"--stream-to={raw.name}"],
                   check=True, capture_output=True)
    data = np.fromfile(raw.name, np.uint8)
frames = data[: len(data) // (W * H) * W * H].reshape(-1, H, W)
saved = 0
for i, f in enumerate(frames[15:]):  # skip warm-up while exposure settles
    if i % 3 == 0:
        cv2.imwrite(os.path.join(out, f"{label}_{saved:04d}.png"), f)
        saved += 1
print(f"saved {saved} frames to {out}; mean brightness {frames[15:].mean():.0f}")
