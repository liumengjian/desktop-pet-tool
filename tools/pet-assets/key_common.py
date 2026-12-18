"""Shared chroma-key helpers for desktop pet stills and videos.

Colour-distance chroma key (hue-based, brightness tolerant), border-connected
background removal, largest-foreground cleanup, soft edges, edge colour
decontamination and global green despill.
"""
from __future__ import annotations

import numpy as np
import cv2

CD_MAX = 0.17
CD_LO = 0.085
CD_HI = 0.17


def key_rgba(rgb: np.ndarray, eat_shadow: bool = False, blur_sigma: float = 0.7) -> np.ndarray:
    """Key an RGB uint8 image against a chroma-green background.

    Returns RGBA uint8 with decontaminated foreground colours and soft alpha.
    """
    rgb = np.ascontiguousarray(rgb[..., :3])
    h, w = rgb.shape[:2]
    rgb_f = rgb.astype(np.float32)
    s = rgb_f.sum(axis=2, keepdims=True) + 1e-6
    chroma = rgb_f / s

    # Background chroma reference from four corner patches.
    k = max(16, min(h, w) // 20)
    patches = [
        chroma[:k, :k].reshape(-1, 3),
        chroma[:k, -k:].reshape(-1, 3),
        chroma[-k:, :k].reshape(-1, 3),
        chroma[-k:, -k:].reshape(-1, 3),
    ]
    bg_chroma = np.median(np.concatenate(patches, axis=0), axis=0)
    cd = np.linalg.norm(chroma - bg_chroma, axis=2)

    # Tight dark-green rule (very dark shadow / green reflection at the edge).
    # Only allow it near the obvious green background so a dark nose can never
    # be mistaken for background.
    r = rgb[..., 0].astype(np.int16)
    g = rgb[..., 1].astype(np.int16)
    b = rgb[..., 2].astype(np.int16)
    mx = np.maximum(np.maximum(r, g), b)
    dark_green = (g > r + 10) & (g > b + 10) & (mx < 100)
    rad = max(3, min(h, w) // 160)
    near_bg = cv2.dilate((cd < 0.145).astype(np.uint8), np.ones((rad, rad), np.uint8)) > 0
    cand = (cd < CD_MAX) | (dark_green & near_bg)

    if eat_shadow:
        # Optional: let background grow into adjacent dark pixels for 16 rounds.
        m = cand.astype(np.uint8)
        dark = (mx < 120).astype(np.uint8)
        for _ in range(16):
            grown = cv2.dilate(m, np.ones((3, 3), np.uint8))
            m = ((grown > 0) & (m > 0)) | ((grown > 0) & (dark > 0) & ((cd < 0.25) | dark_green))
            m = m.astype(np.uint8)
        cand = m > 0

    ks = max(3, int(round(min(h, w) / 420.0)) | 1)
    kernel = np.ones((ks, ks), np.uint8)
    m = cand.astype(np.uint8)
    m = cv2.morphologyEx(m, cv2.MORPH_OPEN, kernel)
    m = cv2.morphologyEx(m, cv2.MORPH_CLOSE, kernel)

    # Keep only background components connected to the four canvas borders.
    num, labels = cv2.connectedComponents((m > 0).astype(np.uint8), connectivity=8)
    border_labels = set(np.unique(np.concatenate([labels[0, :], labels[-1, :], labels[:, 0], labels[:, -1]])))
    border_labels.discard(0)
    if border_labels:
        bg_connected = np.isin(labels, list(border_labels))
    else:
        bg_connected = m > 0

    fg = ~bg_connected
    # Keep only the largest foreground connected component.
    num_fg, labels_fg, stats, _ = cv2.connectedComponentsWithStats(fg.astype(np.uint8), connectivity=8)
    if num_fg > 1:
        areas = stats[1:, cv2.CC_STAT_AREA]
        best = 1 + int(np.argmax(areas))
        fg = labels_fg == best

    fg_u8 = fg.astype(np.uint8)
    fg_u8 = cv2.morphologyEx(fg_u8, cv2.MORPH_CLOSE, kernel)
    fg = fg_u8 > 0

    # Distance fields for soft edge + decontamination.
    dist_in = cv2.distanceTransform(fg.astype(np.uint8), cv2.DIST_L2, 3)
    dist_out = cv2.distanceTransform((~fg).astype(np.uint8), cv2.DIST_L2, 3)

    # Base alpha with soft edge band.
    alpha = fg.astype(np.float32)
    soft = np.clip((cd - CD_LO) / max(CD_HI - CD_LO, 1e-6), 0.0, 1.0)
    band_in = fg & (dist_in <= 1.5)
    alpha[band_in] = soft[band_in] * 0.70
    alpha = cv2.GaussianBlur(alpha, (0, 0), blur_sigma)
    alpha = np.clip(alpha, 0.0, 1.0)

    # Edge colour decontamination: spread solid interior colours outward 5 rounds.
    solid = fg & (dist_in > 2.5)
    spread = rgb_f.copy()
    known = solid.astype(np.float32)
    for _ in range(5):
        num_c = cv2.boxFilter(spread * known[..., None], -1, (5, 5), normalize=False)
        den = cv2.boxFilter(known, -1, (5, 5), normalize=False)
        fill = num_c / np.maximum(den[..., None], 1e-6)
        new = (known <= 0.0) & (den > 0.0)
        if not np.any(new):
            break
        spread[new] = fill[new]
        known[new] = 1.0

    edge = (alpha < 0.999) | (fg & (dist_in <= 2.0))
    clean = rgb_f.copy()
    clean[edge] = spread[edge]
    # Any remaining fully unknown edge pixels fall back to original colour.
    clean[edge & (known <= 0.0)] = rgb_f[edge & (known <= 0.0)]

    # Global green despill: g never exceeds max(r, b) + 1.
    clean[..., 1] = np.minimum(clean[..., 1], np.maximum(clean[..., 0], clean[..., 2]) + 1.0)
    # Stronger neutralisation on the thin rim where green bounce light is worst.
    edge_strong = (alpha < 0.999) | (fg & (dist_in <= 3.0))
    avg_rb = 0.5 * (clean[..., 0] + clean[..., 2]) + 2.0
    clean[..., 1] = np.where(edge_strong, np.minimum(clean[..., 1], avg_rb), clean[..., 1])
    clean = np.clip(clean, 0.0, 255.0)

    out = np.empty((h, w, 4), np.uint8)
    out[..., :3] = np.round(clean).astype(np.uint8)
    out[..., 3] = np.round(alpha * 255.0).astype(np.uint8)
    return out


def bbox_of_alpha(rgba: np.ndarray, threshold: int = 20):
    a = rgba[..., 3]
    ys, xs = np.where(a > threshold)
    if len(xs) == 0:
        return None
    return int(xs.min()), int(ys.min()), int(xs.max()), int(ys.max())