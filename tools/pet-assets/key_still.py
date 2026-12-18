"""Key a green-screen pet still into a transparent rest pose.

Usage:
  python key_still.py <green-screen image> <output dir> [--eat-shadow] [--name rest]

Outputs:
  <output dir>/<name>.png   1024x1024 transparent canvas, subject height 800,
                            foot anchor centred at (512, 952)
  <output dir>/<name>.webp  512x512 transparent runtime still
"""
from __future__ import annotations

import argparse
import os
import sys

import cv2
import numpy as np
from PIL import Image

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from key_common import bbox_of_alpha, key_rgba  # noqa: E402

CANVAS = 1024
TARGET_H = 800
ANCHOR_X = 512
ANCHOR_BOTTOM = 952
MAX_W = 960


def resize_rgba(rgba: np.ndarray, new_w: int, new_h: int) -> np.ndarray:
    """Resize RGBA with premultiplied alpha to avoid dark/green fringes."""
    f = rgba.astype(np.float32)
    a = f[..., 3:4] / 255.0
    pm = np.concatenate([f[..., :3] * a, f[..., 3:4]], axis=2)
    pm_r = cv2.resize(pm, (new_w, new_h), interpolation=cv2.INTER_AREA)
    ar = pm_r[..., 3:4]
    rgb = pm_r[..., :3] / np.maximum(ar / 255.0, 1e-4)
    out = np.empty((new_h, new_w, 4), np.uint8)
    out[..., :3] = np.clip(np.round(rgb), 0, 255).astype(np.uint8)
    out[..., 3] = np.clip(np.round(ar[..., 0]), 0, 255).astype(np.uint8)
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("input")
    ap.add_argument("out_dir")
    ap.add_argument("--eat-shadow", action="store_true")
    ap.add_argument("--name", default="rest")
    args = ap.parse_args()

    img = Image.open(args.input).convert("RGB")
    rgb = np.array(img)
    rgba = key_rgba(rgb, eat_shadow=args.eat_shadow)
    box = bbox_of_alpha(rgba, threshold=20)
    if box is None:
        print("ERROR: no foreground found", file=sys.stderr)
        return 1
    x0, y0, x1, y1 = box
    bw, bh = x1 - x0 + 1, y1 - y0 + 1
    crop = rgba[y0:y1 + 1, x0:x1 + 1]

    scale = min(TARGET_H / float(bh), MAX_W / float(bw))
    new_w = max(1, int(round(bw * scale)))
    new_h = max(1, int(round(bh * scale)))
    resized = resize_rgba(crop, new_w, new_h)

    canvas = np.zeros((CANVAS, CANVAS, 4), np.uint8)
    left = int(round(ANCHOR_X - new_w / 2.0))
    top = int(round(ANCHOR_BOTTOM - new_h))
    left = max(0, min(CANVAS - new_w, left))
    top = max(0, min(CANVAS - new_h, top))
    canvas[top:top + new_h, left:left + new_w] = resized

    os.makedirs(args.out_dir, exist_ok=True)
    png_path = os.path.join(args.out_dir, args.name + ".png")
    webp_path = os.path.join(args.out_dir, args.name + ".webp")
    Image.fromarray(canvas, "RGBA").save(png_path)
    small = resize_rgba(canvas, 512, 512)
    Image.fromarray(small, "RGBA").save(webp_path, "WEBP", quality=90, method=6, alpha_quality=100)
    print(f"keyed bbox=({x0},{y0})-({x1},{y1}) h={bh} -> canvas h={new_h} w={new_w} at ({left},{top})")
    print(f"wrote {png_path}")
    print(f"wrote {webp_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())