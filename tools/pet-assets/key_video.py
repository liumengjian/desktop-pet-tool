"""Key a green-screen pet action video and encode it to VP9 alpha WebM.

Usage:
  python key_video.py <input.mp4> <output.webm> [options]

Options:
  --size 512            Output canvas size (square)
  --crf 32              VP9 CRF
  --fps 24              Output frame rate
  --start S --end S     Trim by source seconds
  --reverse             Reverse the clip (e.g. wake = reverse of sleep)
  --pingpong            Play forward then backward (seamless loop)
  --eat-shadow          Optional shadow eating (off by default; can eat dark noses)
  --align-from IMG      Green-screen reference still used to normalise scale and
                        ground anchor so the video lines up with rest.webp
  --ground-y 952        Ground anchor Y in 1024-design coordinates (default 952)
  --no-encode           Debug: only key frames (writes nothing)
"""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys

import cv2
import numpy as np
from PIL import Image

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from key_common import bbox_of_alpha, key_rgba  # noqa: E402

DEFAULT_FFMPEG = r"E:\project\overseas-social-tool\node_modules\ffmpeg-static\ffmpeg.exe"


def find_ffmpeg() -> str:
    env = os.environ.get("FFMPEG")
    if env and os.path.isfile(env):
        return env
    if os.path.isfile(DEFAULT_FFMPEG):
        return DEFAULT_FFMPEG
    w = shutil.which("ffmpeg")
    if w:
        return w
    raise FileNotFoundError("ffmpeg not found; pass --ffmpeg or set FFMPEG")


def compute_placement(ref_path: str, video_w: int, video_h: int, out_size: int, ground_y_1024: int):
    img = np.array(Image.open(ref_path).convert("RGB"))
    ref_rgba = key_rgba(img, eat_shadow=False)
    box = bbox_of_alpha(ref_rgba, 20)
    if box is None:
        raise RuntimeError(f"no foreground in reference {ref_path}")
    rx0, ry0, rx1, ry1 = box
    ref_w = img.shape[1]
    ref_h = img.shape[0]
    ref_cx = (rx0 + rx1 + 1) / 2.0
    ref_bottom = float(ry1 + 1)
    target_h_out = out_size * 800.0 / 1024.0
    ref_h_px = float(ry1 - ry0 + 1)
    F = target_h_out / ref_h_px
    sx = F * ref_w / float(video_w)
    sy = F * ref_h / float(video_h)
    anchor_x = out_size * 512.0 / 1024.0
    ground_out = out_size * ground_y_1024 / 1024.0
    tx = anchor_x - ref_cx * F
    ty = ground_out - ref_bottom * F
    return sx, sy, tx, ty, box


def warp_to_canvas(rgba: np.ndarray, out_size: int, placement):
    f = rgba.astype(np.float32)
    a = f[..., 3:4] / 255.0
    pm = np.concatenate([f[..., :3] * a, f[..., 3:4]], axis=2)
    if placement is None:
        h, w = pm.shape[:2]
        M = np.float32([[out_size / float(w), 0, 0], [0, out_size / float(h), 0]])
    else:
        sx, sy, tx, ty = placement
        M = np.float32([[sx, 0, tx], [0, sy, ty]])
    warped = cv2.warpAffine(
        pm, M, (out_size, out_size),
        flags=cv2.INTER_LINEAR,
        borderMode=cv2.BORDER_CONSTANT,
        borderValue=(0, 0, 0, 0),
    )
    ar = warped[..., 3:4]
    rgb = warped[..., :3] / np.maximum(ar / 255.0, 1e-4)
    out = np.empty((out_size, out_size, 4), np.uint8)
    out[..., :3] = np.clip(np.round(rgb), 0, 255).astype(np.uint8)
    out[..., 3] = np.clip(np.round(ar[..., 0]), 0, 255).astype(np.uint8)
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("input")
    ap.add_argument("output")
    ap.add_argument("--size", type=int, default=512)
    ap.add_argument("--crf", type=int, default=32)
    ap.add_argument("--fps", type=float, default=24.0)
    ap.add_argument("--start", type=float, default=None)
    ap.add_argument("--end", type=float, default=None)
    ap.add_argument("--reverse", action="store_true")
    ap.add_argument("--pingpong", action="store_true")
    ap.add_argument("--eat-shadow", action="store_true")
    ap.add_argument("--align-from", default=None)
    ap.add_argument("--anchor-bottom", action="store_true",
                    help="With --align-from: keep its scale, but anchor the FIRST frame's subject bbox bottom/centre to the ground (for clips whose own framing differs, e.g. sleep_loop)")
    ap.add_argument("--anchor-x", type=float, default=None,
                    help="Output X centre for --anchor-bottom (default: canvas centre)")
    ap.add_argument("--ground-y", type=int, default=952)
    ap.add_argument("--ffmpeg", default=None)
    ap.add_argument("--no-encode", action="store_true")
    args = ap.parse_args()

    cap = cv2.VideoCapture(args.input)
    if not cap.isOpened():
        print(f"ERROR: cannot open {args.input}", file=sys.stderr)
        return 1
    src_fps = cap.get(cv2.CAP_PROP_FPS) or args.fps
    src_n = int(cap.get(cv2.CAP_PROP_FRAME_COUNT) or 0)
    w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
    h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
    print(f"source: {w}x{h} fps={src_fps:.3f} frames={src_n}", flush=True)

    placement = None
    first_bgr = None
    if args.align_from:
        sx, sy, tx, ty, _ = compute_placement(args.align_from, w, h, args.size, args.ground_y)
        if args.anchor_bottom:
            ok0, first_bgr = cap.read()
            if not ok0:
                print("ERROR: cannot decode first frame", file=sys.stderr)
                return 1
            rgba0 = key_rgba(cv2.cvtColor(first_bgr, cv2.COLOR_BGR2RGB), blur_sigma=1.2)
            b0 = bbox_of_alpha(rgba0, 20)
            if b0 is None:
                raise RuntimeError("no foreground in first frame")
            anchor_x = args.anchor_x if args.anchor_x is not None else args.size / 2.0
            ground_out = args.size * args.ground_y / 1024.0
            tx = anchor_x - ((b0[0] + b0[2] + 1) / 2.0) * sx
            ty = ground_out - (b0[3] + 1) * sy
        placement = (sx, sy, tx, ty)
        print(f"align-from {os.path.basename(args.align_from)}: sx={placement[0]:.4f} sy={placement[1]:.4f} tx={placement[2]:.2f} ty={placement[3]:.2f}", flush=True)

    frames = []
    idx = 0
    while True:
        if idx == 0 and first_bgr is not None:
            ok, frame = True, first_bgr
        else:
            ok, frame = cap.read()
        if not ok:
            break
        t = idx / src_fps if src_fps > 0 else 0.0
        if args.start is not None and t < args.start - 1e-6:
            idx += 1
            continue
        if args.end is not None and t >= args.end - 1e-6:
            break
        rgba = key_rgba(cv2.cvtColor(frame, cv2.COLOR_BGR2RGB), eat_shadow=args.eat_shadow, blur_sigma=1.2)
        out = warp_to_canvas(rgba, args.size, placement)
        frames.append(out)
        idx += 1
        if idx % 24 == 0:
            print(f"  keyed {idx} frames...", flush=True)
    cap.release()
    if not frames:
        print("ERROR: no frames decoded", file=sys.stderr)
        return 1

    if abs(src_fps - args.fps) > 0.05:
        duration = len(frames) / src_fps
        n_out = max(1, int(round(duration * args.fps)))
        res = []
        for i in range(n_out):
            src_i = min(len(frames) - 1, int(round((i / args.fps) * src_fps)))
            res.append(frames[src_i])
        frames = res
        print(f"resampled to {args.fps}fps -> {len(frames)} frames", flush=True)
    else:
        print(f"frames: {len(frames)} @ {args.fps}fps = {len(frames) / args.fps:.2f}s", flush=True)

    if args.reverse:
        frames = list(reversed(frames))
    if args.pingpong:
        if len(frames) > 2:
            frames = frames + frames[-2:0:-1]
        print(f"pingpong -> {len(frames)} frames", flush=True)

    if args.no_encode:
        print("no-encode: skipped writing")
        return 0

    ffmpeg = args.ffmpeg or find_ffmpeg()
    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    cmd = [
        ffmpeg, "-y", "-loglevel", "error",
        "-f", "rawvideo", "-pix_fmt", "rgba",
        "-s", f"{args.size}x{args.size}", "-r", f"{args.fps}", "-i", "-",
        "-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p",
        "-crf", str(args.crf), "-b:v", "0",
        "-deadline", "good", "-cpu-used", "4",
        "-auto-alt-ref", "0", "-row-mt", "1", "-an",
        args.output,
    ]
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE)
    assert proc.stdin is not None
    for i, fr in enumerate(frames):
        proc.stdin.write(fr.tobytes())
        if i % 24 == 0:
            print(f"  encoded {i}/{len(frames)}", flush=True)
    proc.stdin.close()
    rc = proc.wait()
    if rc != 0:
        print(f"ERROR: ffmpeg exited {rc}", file=sys.stderr)
        return rc
    size_kb = os.path.getsize(args.output) / 1024.0
    print(f"wrote {args.output} ({size_kb:.0f} KB, {len(frames)} frames)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())