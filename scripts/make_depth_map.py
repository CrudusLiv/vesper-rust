"""Bake ui/face/vesper_depth.png, the depth map the ASCII render mode uses for 3D.

Runs Depth Anything V2 (monocular depth) over the face PNG once, offline, so the
app itself needs no ML at runtime. White = near, black = far; same size as the art.

    python scripts/make_depth_map.py [ui/face/vesper.png]
"""
import sys
from pathlib import Path

import numpy as np
from PIL import Image
from transformers import pipeline

src = Path(sys.argv[1] if len(sys.argv) > 1 else "ui/face/vesper.png")
art = Image.open(src).convert("RGBA")
# the model expects a backdrop, not alpha: composite onto black like the app shows her
rgb = Image.new("RGB", art.size)
rgb.paste(art, mask=art.split()[3])

depth = pipeline("depth-estimation", model="depth-anything/Depth-Anything-V2-Small-hf", device=0)(rgb)["depth"]
d = np.asarray(depth.resize(art.size, Image.BICUBIC), dtype=np.float32)
alpha = np.asarray(art.split()[3]) > 40
lo, hi = np.percentile(d[alpha], [2, 99.5])
d = np.clip((d - lo) / (hi - lo), 0, 1) * alpha
out = src.with_name(src.stem + "_depth.png")
Image.fromarray((d * 255).astype(np.uint8), "L").save(out)
print("wrote", out)
