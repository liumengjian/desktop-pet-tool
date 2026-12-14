#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""铁路订车单（行程信息提示）批量提取 sidecar。

用法（由 Rust 侧拉起，路径均由参数传入）：
  python railway_ocr.py --list <路径清单json> --det <onnx> --rec <onnx> --dict <txt>

输入支持：图片（png/jpg/jpeg/bmp/tif/tiff/webp/gif）、PDF、docx。
识别全部在本机 ONNX 推理完成，票面信息不出本机。

一张照片/一页 PDF 里通常平铺多张「行程信息提示」，所以流程是：
  1) 用墨迹投影找内容外框，再按格子切分（格子数按票面长宽比自动判定）；
  2) 逐个格子做一次轻量纠偏，单独 OCR（整页送检测会因缩放过狠而认不出小字）；
  3) 每张票按固定版式抽字段：日期时间 / 车次 / 上下车站 / 座位 / 姓名 / 证件 / 票号；
  4) 按「姓名 + 证件号」把人归并，按区段透视成一行。

stdout 只输出 JSON 行：
  {"t":"p","pct":0..1,"label":..,"name":..}
  {"t":"rows","segments":[..],"rows":[{name,docNo,docType,seats:[..],note}], "warnings":[..]}
  {"t":"done","status":"ok|fail","message":..}

证件号按票面原样保留：票面上本来就是打码的（如 7755113**），不做补全、不做猜测。
"""

import argparse
import difflib
import json
import os
import re
import sys
import time
import zipfile
from io import BytesIO

# ---- 依赖目录叠加：必须在 import 之前完成 -----------------------------------
def _add_dll_dir(path):
    if not path or not os.path.isdir(path):
        return
    try:
        os.add_dll_directory(path)
    except (OSError, AttributeError):
        pass
    old = os.environ.get("PATH", "")
    os.environ["PATH"] = path + os.pathsep + old if old else path


def _prepend(env_key):
    raw = os.environ.get(env_key)
    if not raw:
        return
    for part in raw.split(os.pathsep):
        part = part.strip()
        if part and os.path.isdir(part):
            if part not in sys.path:
                sys.path.insert(0, part)
            _add_dll_dir(part)
            _add_dll_dir(os.path.join(part, "capi"))


_add_dll_dir(os.path.dirname(sys.executable))
_prepend("PDFCONV_SITE_PACKAGES")
_prepend("FACE_DEPS")

import numpy as np  # noqa: E402
import cv2  # noqa: E402


def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=True) + "\n")
    sys.stdout.flush()


class Progress:
    """按「工作单元」上报总进度（0..1）。一个单元 = 一页图。"""

    def __init__(self):
        self.total = 1
        self._last_at = 0.0
        self._last_pct = -1.0

    def begin(self, total):
        self.total = max(1, int(total))
        self._last_at = 0.0
        self._last_pct = -1.0

    def emit(self, frac, label, name, force=False):
        frac = 0.0 if frac < 0 else 1.0 if frac > 1 else frac
        now = time.monotonic()
        if (
            not force
            and self._last_pct >= 0
            and now - self._last_at < 0.12
            and frac - self._last_pct < 0.02
        ):
            return
        self._last_at = now
        self._last_pct = frac
        emit({"t": "p", "pct": frac, "label": label, "name": name})

    def within(self, unit_index, sub, label, name, force=False):
        self.emit((unit_index + sub) / self.total, label, name, force)


PROGRESS = Progress()


# ---- 识别模型 -------------------------------------------------------------
# 票面是「一页十张小票」，整页送检测会被缩到长边 960，小字直接糊掉；
# 所以这里先切格子，单格约 750×1400，长边 1280 时基本不缩放，字段最完整。
DET_MAX_SIDE = 1280
REC_IMG_H = 48
REC_MAX_W = 320
DET_THRESH = 0.2
DET_BOX_THRESH = 0.45
DET_UNCLIP = 1.4
DET_MAX_CAND = 3000
UPSCALE_MIN_LONG_SIDE = 500
UPSCALE_FACTOR = 2

# 单张「行程信息提示」的长宽比（高/宽）。纸型固定，用来判定一页里切几行几列。
SLIP_AR = 1.88
# 切格子后各方向内缩比例，先裁掉邻票残边，再按墨迹外框凑紧。
CELL_INSET = 0.015

_ort = None
_det_session = None
_rec_session = None
_DICT = []


def _import_ort():
    global _ort
    if _ort is None:
        import onnxruntime as ort  # noqa: E402
        _ort = ort
    return _ort


def _load_dict(path):
    global _DICT
    with open(path, "r", encoding="utf-8") as f:
        _DICT = [line.rstrip("\r\n") for line in f]


def _session(model_path):
    ort = _import_ort()
    opts = ort.SessionOptions()
    cores = os.cpu_count() or 2
    opts.intra_op_num_threads = max(1, min(2, cores))
    opts.inter_op_num_threads = 1
    opts.log_severity_level = 3
    opts.enable_cpu_mem_arena = False
    return ort.InferenceSession(
        model_path, sess_options=opts, providers=["CPUExecutionProvider"]
    )


def _det_preprocess(img):
    h, w = img.shape[:2]
    ratio = DET_MAX_SIDE / max(h, w) if max(h, w) > DET_MAX_SIDE else 1.0
    rh = int(round(h * ratio / 32) * 32)
    rw = int(round(w * ratio / 32) * 32)
    resized = cv2.resize(img, (rw, rh))
    arr = resized.astype(np.float32) / 255.0
    arr = (arr - 0.5) / 0.5
    return arr.transpose(2, 0, 1)[None, ...], (h, w)


def _box_score(bitmap, box):
    h, w = bitmap.shape[:2]
    xmin = int(np.clip(np.floor(box[:, 0].min()), 0, w - 1))
    xmax = int(np.clip(np.ceil(box[:, 0].max()), 0, w - 1))
    ymin = int(np.clip(np.floor(box[:, 1].min()), 0, h - 1))
    ymax = int(np.clip(np.ceil(box[:, 1].max()), 0, h - 1))
    mask = np.zeros((ymax - ymin + 1, xmax - xmin + 1), np.uint8)
    b = box.copy()
    b[:, 0] -= xmin
    b[:, 1] -= ymin
    cv2.fillPoly(mask, b.reshape(1, -1, 2).astype(np.int32), 1)
    return cv2.mean(bitmap[ymin:ymax + 1, xmin:xmax + 1], mask)[0]


def _order_clockwise(pts):
    xs = pts[np.argsort(pts[:, 0])]
    left, right = xs[:2], xs[2:]
    left = left[np.argsort(left[:, 1])]
    right = right[np.argsort(right[:, 1])]
    tl, bl = left[0], left[1]
    tr, br = right[0], right[1]
    return np.array([tl, tr, br, bl], dtype=np.float32)


def _det_boxes(img):
    global _det_session
    if _det_session is None:
        _det_session = _session(DET_PATH)
    arr, (h, w) = _det_preprocess(img)
    inp = _det_session.get_inputs()[0].name
    out = _det_session.run(None, {inp: arr})[0]
    prob = cv2.resize(out[0, 0], (w, h))
    mask = (prob > DET_THRESH).astype(np.uint8) * 255
    contours, _ = cv2.findContours(mask, cv2.RETR_LIST, cv2.CHAIN_APPROX_SIMPLE)
    boxes = []
    for c in contours[:DET_MAX_CAND]:
        rect = cv2.minAreaRect(c)
        pts = cv2.boxPoints(rect)
        if _box_score(prob, pts) < DET_BOX_THRESH:
            continue
        area = cv2.contourArea(c)
        peri = cv2.arcLength(c, True)
        dist = area * DET_UNCLIP / max(peri, 1)
        bw, bh = rect[1]
        rect = (rect[0], (bw + 2 * dist, bh + 2 * dist), rect[2])
        pts = cv2.boxPoints(rect)
        edge_w = np.linalg.norm(pts[0] - pts[1])
        edge_h = np.linalg.norm(pts[0] - pts[3])
        if edge_w <= 3 or edge_h <= 3:
            continue
        boxes.append(_order_clockwise(pts))
    boxes.sort(key=lambda b: (int(b[:, 1].mean() // 10), int(b[:, 0].mean())))
    return boxes


def _rec_crop(img, box):
    h, w = img.shape[:2]
    box = np.clip(box, 0, [w - 1, h - 1]).astype(np.float32)
    crop_w = int(max(np.linalg.norm(box[0] - box[1]),
                     np.linalg.norm(box[2] - box[3])))
    crop_h = int(max(np.linalg.norm(box[0] - box[3]),
                     np.linalg.norm(box[1] - box[2])))
    if crop_w < 4 or crop_h < 4:
        return None
    std = np.float32([[0, 0], [crop_w - 1, 0],
                      [crop_w - 1, crop_h - 1], [0, crop_h - 1]])
    M = cv2.getPerspectiveTransform(box, std)
    dst = cv2.warpPerspective(
        img, M, (crop_w, crop_h),
        borderMode=cv2.BORDER_REPLICATE, flags=cv2.INTER_CUBIC,
    )
    if dst.shape[0] / dst.shape[1] >= 1.5:
        dst = np.rot90(dst)
    return dst


def _rec_text(crop):
    global _rec_session
    if _rec_session is None:
        _rec_session = _session(REC_PATH)
    h, w = crop.shape[:2]
    img_h = REC_IMG_H
    img_w = min(REC_MAX_W, max(8, int(img_h * (w / max(h, 1)))))
    resized = cv2.resize(crop, (img_w, img_h))
    arr = resized.astype("float32").transpose(2, 0, 1) / 255.0
    arr -= 0.5
    arr /= 0.5
    pad = np.zeros((3, img_h, img_w), dtype=np.float32)
    pad[:, :, :img_w] = arr
    out = _rec_session.run(None, {_rec_session.get_inputs()[0].name: pad[None]})[0]
    idx = out[0].argmax(axis=1)
    chars = []
    prev = -1
    for i in idx:
        if i != prev and i != 0 and i - 1 < len(_DICT):
            chars.append(_DICT[i - 1])
        prev = i
    return "".join(chars).strip()


def ocr_image(img, tick=None):
    """返回 [(text, box), ...]。"""
    if img is None or img.size == 0:
        return []
    if img.ndim == 2:
        img = cv2.cvtColor(img, cv2.COLOR_GRAY2BGR)
    h, w = img.shape[:2]
    if max(h, w) < UPSCALE_MIN_LONG_SIDE:
        img = cv2.resize(
            img, (w * UPSCALE_FACTOR, h * UPSCALE_FACTOR),
            interpolation=cv2.INTER_CUBIC,
        )
    boxes = _det_boxes(img)
    total = len(boxes)
    if tick:
        tick(0, total)
    lines = []
    for i, box in enumerate(boxes):
        crop = _rec_crop(img, box)
        if crop is not None:
            text = _rec_text(crop)
            if text:
                lines.append((text, box))
        if tick:
            tick(i + 1, total)
    return lines


# ---- 文档读取 -------------------------------------------------------------
IMG_EXTS = ("png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "gif")


def _pdf_page_images(path, on_page=None):
    """PDF → 每页一张图。

    整页只有一张内嵌图时直接取原始像素：重新渲染等于二次采样，
    这些票面照片本来字就小，掉一次清晰度识别率就掉一截。
    """
    import pymupdf  # noqa: E402

    images = []
    with pymupdf.open(path) as doc:
        pages = max(1, doc.page_count)
        for index, page in enumerate(doc):
            img = None
            try:
                infos = page.get_images(full=True)
            except Exception:
                infos = []
            if len(infos) == 1:
                try:
                    pm = pymupdf.Pixmap(doc, infos[0][0])
                    if pm.alpha or pm.n not in (1, 3, 4):
                        pm = pymupdf.Pixmap(pymupdf.csRGB, pm)
                    arr = np.frombuffer(pm.samples, dtype=np.uint8).reshape(
                        pm.height, pm.width, pm.n
                    )
                    if pm.n == 4:
                        img = cv2.cvtColor(arr, cv2.COLOR_RGBA2BGR)
                    elif pm.n == 3:
                        img = cv2.cvtColor(arr, cv2.COLOR_RGB2BGR)
                    else:
                        img = arr[:, :, 0]
                except Exception:
                    img = None
            if img is None:
                pix = page.get_pixmap(dpi=300)
                arr = np.frombuffer(pix.samples, dtype=np.uint8)
                img = arr.reshape(pix.height, pix.width, pix.n)
                if pix.n == 4:
                    img = cv2.cvtColor(img, cv2.COLOR_RGBA2BGR)
                elif pix.n == 1:
                    img = cv2.cvtColor(img, cv2.COLOR_GRAY2BGR)
                else:
                    img = cv2.cvtColor(img, cv2.COLOR_RGB2BGR)
            images.append(img)
            if on_page:
                on_page(index + 1, pages)
    return images


def read_images(path, on_page=None):
    ext = os.path.splitext(path)[1].lower().lstrip(".")
    if ext in IMG_EXTS:
        data = np.fromfile(path, dtype=np.uint8)
        img = cv2.imdecode(data, cv2.IMREAD_COLOR)
        if on_page:
            on_page(1, 1)
        return [img] if img is not None else []
    if ext == "pdf":
        return _pdf_page_images(path, on_page)
    if ext == "docx":
        images = []
        with zipfile.ZipFile(path) as z:
            media = [n for n in z.namelist() if n.startswith("word/media/")]
            for index, name in enumerate(media):
                data = z.read(name)
                arr = np.frombuffer(data, dtype=np.uint8)
                img = cv2.imdecode(arr, cv2.IMREAD_COLOR)
                if img is not None:
                    images.append(img)
                if on_page:
                    on_page(index + 1, max(1, len(media)))
        return images
    return []


def unit_count(path):
    ext = os.path.splitext(path)[1].lower().lstrip(".")
    if ext == "pdf":
        try:
            import pymupdf  # noqa: E402
            with pymupdf.open(path) as doc:
                return max(1, doc.page_count)
        except Exception:
            return 1
    if ext == "docx":
        try:
            with zipfile.ZipFile(path) as z:
                return max(1, sum(1 for n in z.namelist() if n.startswith("word/media/")))
        except Exception:
            return 1
    return 1


# ---- 切分：一页多张票 ------------------------------------------------------
def _ink_mask(gray):
    """纸是本子里最亮的一层，票面文字/条码是最暗的，Otsu 反相即得墨迹。"""
    _, ink = cv2.threshold(gray, 0, 255, cv2.THRESH_BINARY_INV + cv2.THRESH_OTSU)
    return ink > 0


def _content_box(ink):
    h, w = ink.shape
    cols = np.where(ink.sum(axis=0) > h * 0.01)[0]
    rows = np.where(ink.sum(axis=1) > w * 0.01)[0]
    if len(cols) == 0 or len(rows) == 0:
        return 0, 0, w, h
    return int(cols[0]), int(rows[0]), int(cols[-1]) + 1, int(rows[-1]) + 1


def _autocorr_pitch(profile, dim):
    """用自相关估「一张票占多宽」。票是等距重复的，重复周期在自相关上是一个明显的峰。

    不用「找白缝」来判断：十张票版式完全一致，票内部那些空白带（标题与车身之间）
    在整页上一对齐，看起来也是一条贯穿的白带，跟票与票之间的缝分不开。
    """
    x = profile.astype(np.float64)
    x = x - x.mean()
    if not np.any(x):
        return 0
    ac = np.correlate(x, x, "full")[len(x) - 1:]
    if ac[0] <= 0:
        return 0
    ac = ac / ac[0]
    lo, hi = int(dim * 0.15), int(dim * 0.55)
    if hi - lo < 4:
        return 0
    return int(np.argmax(ac[lo:hi])) + lo


def _refine_cuts(profile, cuts, half_window):
    """把等分出来的分割线挪到附近墨迹最少的位置。

    等分只是「大概在这儿」，票不一定刚好铺满；偏几十像素就会把边上的站名切掉。
    真缝隙处墨迹接近 0，所以在预估位置附近找最小值即可，代价极小。
    """
    out = []
    n = len(profile)
    for c in cuts:
        lo = max(1, int(c - half_window))
        hi = min(n - 1, int(c + half_window) + 1)
        if hi - lo < 4:
            out.append(int(c))
            continue
        seg = profile[lo:hi]
        # 5 点平滑，避免挑中单像素的凹点
        if len(seg) >= 5:
            kernel = np.ones(5, np.float64) / 5.0
            seg = np.convolve(seg, kernel, mode="same")
            seg[:2] = seg[2]
            seg[-2:] = seg[-3]
        out.append(int(lo + int(np.argmin(seg))))
    return out


def _grid_from_pitch(ink, box, pitch=0):
    """内容区 → (列分割线, 行分割线)。列宽靠周期，行数靠单票长宽比。

    pitch 可由外部传入：同一份 PDF 里各页票面大小一致，取全篇周期的中位数最稳。
    某页票没铺满（比如末排少一张）时，单页自相关容易落到 2 倍周期上。
    """
    x0, y0, x1, y1 = box
    w, h = max(1, x1 - x0), max(1, y1 - y0)
    colp = ink[y0:y1, :].sum(axis=0) / float(h)
    if not pitch:
        pitch = _autocorr_pitch(colp[x0:x1], w)

    cols = 0
    if pitch > 0:
        cols = int(round(w / float(pitch)))
    if not (1 <= cols <= 8) or w / float(cols) < 120:
        # 周期不可信：按「票高/票宽 = SLIP_AR」反推最贴合的行列组合
        best = None
        for rows in range(1, 4):
            cand = int(round((w / float(h)) * rows * SLIP_AR))
            if not (1 <= cand <= 8):
                continue
            cw = w / float(cand)
            ch = h / float(rows)
            if cw < 120 or ch < 120:
                continue
            err = abs((ch / cw) - SLIP_AR)
            if best is None or err < best[0]:
                best = (err, cand, rows)
        if best is None:
            cols = 1
        else:
            cols = best[1]

    cw = w / float(cols)
    rows = max(1, int(round(h / (cw * SLIP_AR))))
    while rows > 1 and h / float(rows) < 120:
        rows -= 1

    xs = [x0 + w * i / float(cols) for i in range(cols + 1)]
    ys = [y0 + h * i / float(rows) for i in range(rows + 1)]
    rowp = ink[:, x0:x1].sum(axis=1) / float(w)
    xs = [xs[0]] + _refine_cuts(colp, xs[1:-1], cw * 0.10) + [xs[-1]]
    ys = [ys[0]] + _refine_cuts(rowp, ys[1:-1], (h / float(rows)) * 0.06) + [ys[-1]]
    return xs, ys


def _cells_from_cuts(ink, xs, ys):
    """按分割线切格子，并把每格收窄到自己的墨迹外框；空格子留 None。"""
    cells = []
    h, w = ink.shape
    for r in range(len(ys) - 1):
        for c in range(len(xs) - 1):
            ax0, ax1 = int(xs[c]), int(xs[c + 1])
            ay0, ay1 = int(ys[r]), int(ys[r + 1])
            ix = int((ax1 - ax0) * CELL_INSET)
            iy = int((ay1 - ay0) * CELL_INSET)
            ax0, ax1 = max(0, ax0 + ix), min(w, ax1 - ix)
            ay0, ay1 = max(0, ay0 + iy), min(h, ay1 - iy)
            if ax1 - ax0 < 100 or ay1 - ay0 < 100:
                cells.append(None)
                continue
            sub = ink[ay0:ay1, ax0:ax1]
            ys_i, xs_i = np.where(sub)
            if len(xs_i) < 50:
                cells.append(None)
                continue
            bx0 = ax0 + int(xs_i.min())
            bx1 = ax0 + int(xs_i.max()) + 1
            by0 = ay0 + int(ys_i.min())
            by1 = ay0 + int(ys_i.max()) + 1
            # 票是竖的；扁长条的墨迹多半是页面边缘的残影/阴影，直接丢掉
            if (by1 - by0) < (bx1 - bx0) * 0.8:
                cells.append(None)
                continue
            cells.append((bx0, by0, bx1, by1))
    return cells


def page_pitch(img):
    """单页的票宽周期（像素）。用于先扫一遍全篇，再取中位数。"""
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    ink = _ink_mask(gray)
    box = _content_box(ink)
    x0, y0, x1, y1 = box
    w, h = max(1, x1 - x0), max(1, y1 - y0)
    colp = ink[y0:y1, :].sum(axis=0) / float(h)
    return _autocorr_pitch(colp[x0:x1], w)


def doc_pitch(images):
    """一份文件里各页周期的中位数，用来纠正某一页估成 2 倍/3 倍周期的情况。"""
    vals = sorted(p for p in (page_pitch(im) for im in images) if p > 0)
    if not vals:
        return 0
    return vals[len(vals) // 2]


def segment_page(img, pitch=0):
    """把一页图切成若干单票，返回 ([(crop, (cols, rows))], (cols, rows))。"""
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    ink = _ink_mask(gray)
    box = _content_box(ink)
    xs, ys = _grid_from_pitch(ink, box, pitch)
    cells = _cells_from_cuts(ink, xs, ys)

    out = []
    pad = 10
    h, w = img.shape[:2]
    for cell in cells:
        if cell is None:
            continue
        bx0, by0, bx1, by1 = cell
        crop = img[max(0, by0 - pad):min(h, by1 + pad),
                   max(0, bx0 - pad):min(w, bx1 + pad)]
        if crop.size == 0:
            continue
        out.append((deskew(crop), (len(xs) - 1, len(ys) - 1)))
    return out, (len(xs) - 1, len(ys) - 1)


def _row_profile_sharpness(gray):
    """行投影的方差：字行越平、行间越空，方差越大。用来挑纠偏方向。"""
    prof = (gray < 160).astype(np.float32).sum(axis=1)
    if prof.size == 0:
        return 0.0
    return float(np.var(prof))


def deskew(img):
    """轻量纠偏：票面明显歪了才转，且只在「转完行投影更锐」时采用。"""
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    ink = _ink_mask(gray)
    ys, xs = np.where(ink)
    if len(xs) < 50:
        return img
    pts = np.column_stack((xs, ys)).astype(np.float32)
    ang = cv2.minAreaRect(pts)[2]
    if ang < -45:
        ang += 90
    if abs(ang) < 0.6 or abs(ang) > 12:
        return img
    h, w = img.shape[:2]
    center = (w / 2.0, h / 2.0)
    best, best_img = _row_profile_sharpness(gray), img
    for a in (ang, -ang):
        M = cv2.getRotationMatrix2D(center, a, 1.0)
        rot = cv2.warpAffine(
            img, M, (w, h),
            flags=cv2.INTER_CUBIC, borderMode=cv2.BORDER_REPLICATE,
        )
        sharp = _row_profile_sharpness(cv2.cvtColor(rot, cv2.COLOR_BGR2GRAY))
        if sharp > best * 1.02:
            best, best_img = sharp, rot
    return best_img


# ---- 字段抽取 -------------------------------------------------------------
DATE_RE = re.compile(r"(\d{4})\s*年\s*(\d{1,2})\s*月\s*(\d{1,2})\s*日")
TIME_RE = re.compile(r"\b(\d{1,2})\s*[:：]\s*(\d{2})\b")
TRAIN_RE = re.compile(r"\b([GDCZTKY])\s*([0-9OoIl]{1,4})\b")
SEAT_RE = re.compile(r"(\d{1,2})\s*车\s*(\d{1,3})\s*([A-F])?\s*号")
SEAT_CLASS_RE = re.compile(r"(商务座|一等座|二等座|无座|硬座|软座|硬卧|软卧|动卧)")
STATION_RE = re.compile(r"([\u4e00-\u9fa5]{2,6}站)")
# 票尾「温馨提示」里也有「…持购票证件进站检票乘车」这样的句子，末尾带「站」，
# 不排除会切出一个假站名（真出现过「持购票证件进-成都东」这种行程）。
STATION_NOISE = (
    "证件",
    "购票",
    "检票",
    "乘车",
    "凭条",
    "使用",
    "提示",
    "须知",
    "发票",
    "铁路",
    "扫码",
)
TICKET_RE = re.compile(r"电子票号\s*[:：]?\s*([0-9]{15,26})")
ORDER_RE = re.compile(r"订单号\s*[:：]?\s*([A-Z0-9]{6,12})")
PRICE_RE = re.compile(r"票价\s*[:：]?\s*([0-9]+(?:\.[0-9]+)?)")
GATE_RE = re.compile(r"检票口\s*[:：]?\s*([0-9A-Z]{1,4})")
# 姓名：整行大写拉丁字母（可带空格/点/连字符）
NAME_ROW_RE = re.compile(r"^[A-Z][A-Z .'\-/]{3,}$")
# 证件号：票面本来就是打码的，前半截数字 + 若干星号（可能保留后几位，身份证尾位是 X）
DOC_MASK_RE = re.compile(r"([0-9]{4,}[0-9A-Za-z]*?)([*xX×※+]{2,})([0-9X]*)")
DOC_TYPE_WORDS = (
    "外国人永久居留身份证",
    "港澳居民来往内地通行证",
    "台湾居民来往大陆通行证",
    "居民户口簿",
    "户口簿",
    "外国人护照",
    "居民身份证",
    "护照",
    "军官证",
    "台胞证",
    "回乡证",
)
NAME_STOP_WORDS = (
    "CHINA", "RAILWAY", "TRIP", "INFORMATION", "REMINDERS",
    "APP", "WH", "CH", "ID",
)
NAME_STOP_GLUED = ("CHINARAILWAY", "TRIPINFORMATION")


def _is_name_text(text):
    """判断一行能不能当姓名用。

    停用词必须按「整词」比：早先按子串比，MARKEVICH 里含 CH 就被当成票据抬头丢掉了。
    """
    if not NAME_ROW_RE.match(text):
        return False
    up = text.upper()
    if len(_norm(up)) < 5:
        return False
    if set(re.findall(r"[A-Z]+", up)) & set(NAME_STOP_WORDS):
        return False
    glued = up.replace(" ", "")
    if any(w in glued for w in NAME_STOP_GLUED):
        return False
    return True


def _norm(s):
    return re.sub(r"\s+", "", s or "")


def _merge_rows(lines):
    """把检测框按视觉行合并，返回 [(text, yc, height)]，按从上到下排序。"""
    items = []
    for text, box in lines:
        ys = box[:, 1]
        xs = box[:, 0]
        items.append(
            {
                "text": text,
                "yc": float(ys.mean()),
                "h": float(ys.max() - ys.min()),
                "cx": float(xs.min()),
            }
        )
    items.sort(key=lambda d: d["yc"])
    rows = []
    for it in items:
        hit = None
        for r in rows:
            if abs(r["yc"] - it["yc"]) <= max(6.0, 0.5 * min(r["h"], it["h"])):
                hit = r
                break
        if hit is None:
            rows.append(
                {"yc": it["yc"], "h": it["h"], "parts": [(it["cx"], it["text"])]}
            )
        else:
            hit["parts"].append((it["cx"], it["text"]))
            n = len(hit["parts"])
            hit["yc"] = (hit["yc"] * (n - 1) + it["yc"]) / n
            hit["h"] = max(hit["h"], it["h"])
    out = []
    for r in rows:
        text = " ".join(p[1] for p in sorted(r["parts"], key=lambda p: p[0]))
        out.append((text, r["yc"], r["h"], r["parts"]))
    out.sort(key=lambda t: t[1])
    return out


def _split_by_gap(img, box, text):
    """姓名行常被检测框整段读出（GERASIMOVANDREI），按像素空隙把空格补回来。

    票面姓名只有「姓 名」两段，所以只认最宽的那一道缝：
    字母之间的缝比词间缝窄得多，取最宽一道再要求它明显宽于其余缝，
    就不会把 MARIIA 拆成 MARII A、PRIKHODKO 拆成 PR IKHODKO。
    """
    if " " in text:
        return text
    h, w = img.shape[:2]
    x0 = max(0, int(box[:, 0].min()))
    x1 = min(w, int(box[:, 0].max()) + 1)
    y0 = max(0, int(box[:, 1].min()))
    y1 = min(h, int(box[:, 1].max()) + 1)
    if x1 - x0 < 20 or y1 - y0 < 8:
        return text
    gray = cv2.cvtColor(img[y0:y1, x0:x1], cv2.COLOR_BGR2GRAY)
    ink = _ink_mask(gray)
    prof = ink.sum(axis=0)
    if prof.max() == 0:
        return text
    empty = prof <= max(1, int(prof.max() * 0.02))
    char_w = (x1 - x0) / float(max(len(text), 1))
    gaps = []
    start = None
    for i, e in enumerate(empty):
        if e and start is None:
            start = i
        elif not e and start is not None:
            gaps.append((i - start, (start + i) // 2))
            start = None
    if start is not None:
        gaps.append((len(empty) - start, (start + len(empty)) // 2))
    if not gaps:
        return text
    gaps.sort(reverse=True)
    widest, mid = gaps[0]
    second = gaps[1][0] if len(gaps) > 1 else 0
    if widest < max(3.0, char_w * 0.5):
        return text
    if second and widest < second * 1.25:
        return text          # 没有明显更宽的缝，说明这里是字母间距
    idx = int(round(mid / float(x1 - x0) * len(text)))
    if not 0 < idx < len(text):
        return text
    return (text[:idx] + " " + text[idx:]).strip()


def _find_doc_row(rows):
    for i, (text, _y, _h, _parts) in enumerate(rows):
        if DOC_MASK_RE.search(text) or any(w in text for w in DOC_TYPE_WORDS):
            return i
    return -1


def _fix_seat_no(s):
    """座位号纠偏：二等座一排就 20 个座，号数不会超过 30。

    票面上「05D」被认成「65D」是最常见的一类错（0/6、0/8 混淆），
    号数明显超出范围时，把首位当噪声还原成 0。
    """
    m = re.match(r"^(\d{1,3})([A-F]?)$", (s or "").upper())
    if not m:
        return s
    num, tail = m.group(1), m.group(2)
    if len(num) >= 2 and int(num) > 30 and num[0] in "689":
        num = "0" + num[1:]
    if len(num) == 1:
        num = "0" + num
    return num + tail


def parse_slip(lines, img):
    """一张票 → 一条记录；认不出车次/站名就返回 None。"""
    rows = _merge_rows(lines)
    texts = [r[0] for r in rows]
    flat = _norm(" ".join(texts))

    rec = {
        "date": "",
        "time": "",
        "train": "",
        "fromStation": "",
        "toStation": "",
        "seat": "",
        "coach": "",
        "seatNo": "",
        "seatClass": "",
        "name": "",
        "docNo": "",
        "docType": "",
        "ticketNo": "",
        "orderNo": "",
        "price": "",
        "gate": "",
    }

    # 日期 / 时间：只认「开车时间」那一行，避免把出单时间当发车时间
    for text, _y, _h, _p in rows:
        if "开车时间" in text or "開車時間" in text:
            m = DATE_RE.search(text)
            if m:
                rec["date"] = "%04d-%02d-%02d" % (int(m.group(1)), int(m.group(2)), int(m.group(3)))
            m = TIME_RE.search(text)
            if m:
                rec["time"] = "%02d:%02d" % (int(m.group(1)), int(m.group(2)))
            break
    if not rec["date"]:
        m = DATE_RE.search(flat)
        if m:
            rec["date"] = "%04d-%02d-%02d" % (int(m.group(1)), int(m.group(2)), int(m.group(3)))

    # 车次
    for text in texts:
        m = TRAIN_RE.search(text.upper())
        if m:
            num = m.group(2).replace("O", "0").replace("I", "1").replace("L", "1")
            rec["train"] = (m.group(1) + num).replace(" ", "")
            break

    # 上下车站：票面上左右各一个站名，按横坐标定先后。
    # 不能按行序取：两个站名的基线常差十几像素，会被拆成两行，先后就反了。
    # 只看票面上半部分，并排除「温馨提示」里的「…证件进站」之类的伪站名。
    def _station_hits(top_only):
        limit = img.shape[0] * 0.60 if (top_only and getattr(img, "shape", None)) else None
        found = []
        for text, yc, _h, parts in rows:
            if limit is not None and yc > limit:
                continue
            for cx, txt in sorted(parts, key=lambda p: p[0]):
                for m in STATION_RE.finditer(txt):
                    name = m.group(1)
                    if any(w in name for w in STATION_NOISE):
                        continue
                    found.append((cx, yc, name))
        return found

    hits = _station_hits(True) or _station_hits(False)
    seen = {}
    for cx, yc, name in hits:
        if name not in seen:
            seen[name] = (cx, yc)
    if len(seen) >= 2:
        ordered = sorted(seen.items(), key=lambda kv: kv[1][0])
        rec["fromStation"] = ordered[0][0].rstrip("站")
        rec["toStation"] = ordered[-1][0].rstrip("站")
    elif len(seen) == 1:
        rec["fromStation"] = list(seen)[0].rstrip("站")

    # 座位
    for text in texts:
        m = SEAT_RE.search(_norm(text))
        if m:
            rec["coach"] = "%02d" % int(m.group(1))
            rec["seatNo"] = _fix_seat_no(m.group(2) + (m.group(3) or ""))
            rec["seat"] = "%s车%s" % (rec["coach"], rec["seatNo"])
            break
    for text in texts:
        m = SEAT_CLASS_RE.search(text)
        if m:
            rec["seatClass"] = m.group(1)
            break

    # 姓名：证件行上方最近的一行大写拉丁字母
    doc_idx = _find_doc_row(rows)
    name_idx = -1
    if doc_idx >= 0:
        for i in range(doc_idx - 1, -1, -1):
            cand = rows[i][0]
            if _is_name_text(cand):
                name_idx = i
                break
    else:
        for i, (text, _y, _h, _p) in enumerate(rows):
            if _is_name_text(text):
                name_idx = i
    if name_idx >= 0:
        text, _y, _h, parts = rows[name_idx]
        name = text
        # 姓名可能是多个检测框拼起来的，取第一个框做空隙补空
        if len(parts) == 1:
            for t2, b2 in lines:
                if t2 == parts[0][1]:
                    name = _split_by_gap(img, b2, text)
                    break
        rec["name"] = re.sub(r"\s+", " ", name).strip()
    else:
        # 中国大陆身份证的票面姓名是汉字，不是拉丁字母，单独认一次
        lo = max(0, doc_idx - 3) if doc_idx >= 0 else 0
        hi = doc_idx if doc_idx > 0 else len(rows)
        for i in range(hi - 1, lo - 1, -1):
            cand = rows[i][0].strip()
            if re.match(r"^[\u4e00-\u9fa5]{2,4}$", cand):
                rec["name"] = cand
                break

    # 证件号 + 证件类型（证件号保持票面原样，星号就是星号）
    for text in texts:
        m = DOC_MASK_RE.search(text)
        if m and not rec["docNo"]:
            rec["docNo"] = _norm_doc(m.group(1) + m.group(2) + m.group(3))
        if not rec["docType"]:
            for w in DOC_TYPE_WORDS:
                if w in text:
                    rec["docType"] = w
                    break
    if not rec["docNo"]:
        # 落到整页文本里再找一次（有时被拆成两段）
        m = DOC_MASK_RE.search(re.sub(r"\s+", "", flat))
        if m:
            rec["docNo"] = _norm_doc(m.group(1) + m.group(2) + m.group(3))

    m = TICKET_RE.search(_norm(flat))
    if m:
        rec["ticketNo"] = m.group(1)
    m = ORDER_RE.search(_norm(flat).upper())
    if m:
        rec["orderNo"] = m.group(1)
    m = PRICE_RE.search(_norm(flat))
    if m:
        rec["price"] = m.group(1)
    m = GATE_RE.search(_norm(flat))
    if m:
        rec["gate"] = m.group(1)

    if not rec["train"] and not (rec["fromStation"] and rec["toStation"]):
        return None
    return rec


def _segment_label(rec):
    if rec["fromStation"] and rec["toStation"]:
        return "%s-%s" % (rec["fromStation"], rec["toStation"])
    return ""


def _dedup_key(rec):
    """同一张票被重复拍到/重复放进来的情况用这个键收掉。"""
    return (
        _norm(rec["name"]).upper(),
        rec["docNo"],
        rec["train"],
        rec["seat"],
        rec["date"],
    )


def _norm_doc(s):
    """打码号归一：星号个数在 OCR 里不稳定（2/3/4 个都有），统一折成两个。"""
    s = re.sub(r"\s+", "", s or "").upper()
    return re.sub(r"[*X×※+]{2,}", "**", s)


def _person_key(rec):
    """按姓名归并。

    不拿证件号当主键：票面证件号是打码的，OCR 一个数字认错就会把同一个人
    拆成两个；而同团内重名极少，姓名（去掉空格后）反而更稳。
    姓名没认出来时才退回用证件号。
    """
    name = re.sub(r"[^A-Z\u4e00-\u9fa5]", "", (rec["name"] or "").upper())
    if name:
        return ("N", name)
    return ("D", rec["docNo"])


def _name_like(a, b):
    """两个姓名的相似度，0~1。票面姓名常被 OCR 漏一两个字母。"""
    a = re.sub(r"\s+", "", (a or "")).upper()
    b = re.sub(r"\s+", "", (b or "")).upper()
    if not a or not b:
        return 0.0
    if a == b:
        return 1.0
    return difflib.SequenceMatcher(None, a, b).ratio()


def _merge_split_people(people, order, segments):
    """同一人被切成两行时合回一行。

    两种来源：①OCR 把姓名读错一个字母（SHCHIPANOV / SHCHLPANOV），两行证件号相同；
    ②某张票站名没认出来，独立成行。合并的前提是两行的区段不重叠，否则可能真是两个人。
    """
    def segs_of(p):
        return {s["segment"] for s in p["seats"] if s["segment"]}

    def absorb(dst, src):
        dst["seats"].extend(src["seats"])
        for d, c in src["docVotes"].items():
            dst["docVotes"][d] = dst["docVotes"].get(d, 0) + c
        if not dst["name"]:
            dst["name"] = src["name"]
        if not dst["docType"]:
            dst["docType"] = src["docType"]

    for _ in range(3):
        changed = False
        for seg in segments:
            alive = [k for k in order if k in people]
            missing = [k for k in alive if seg not in segs_of(people[k])]
            orphans = [
                k
                for k in alive
                if segs_of(people[k]) == {seg} and len(people[k]["seats"]) == 1
            ]
            if not missing or not orphans:
                continue
            pairs = []
            for m in missing:
                for o in orphans:
                    if m == o:
                        continue
                    score = _name_like(people[m]["name"], people[o]["name"])
                    if people[m]["docNo"] and people[m]["docNo"] == people[o]["docNo"]:
                        score += 0.5
                    if score >= 0.75:
                        pairs.append((score, m, o))
            pairs.sort(reverse=True)
            used = set()
            for _score, m, o in pairs:
                if m in used or o in used or m not in people or o not in people:
                    continue
                if segs_of(people[m]) & segs_of(people[o]):
                    continue
                absorb(people[m], people[o])
                people.pop(o)
                used.update((m, o))
                changed = True
            # 一段只缺一个人、也只多出一张孤儿票：一对一直接补上
            left_m = [k for k in missing if k in people]
            left_o = [k for k in orphans if k in people]
            if len(left_m) == 1 and len(left_o) == 1:
                absorb(people[left_m[0]], people[left_o[0]])
                people.pop(left_o[0])
                changed = True
        if not changed:
            break
    order[:] = [k for k in order if k in people]


def main():
    global DET_PATH, REC_PATH
    ap = argparse.ArgumentParser()
    ap.add_argument("--list", required=True)
    ap.add_argument("--det", required=True)
    ap.add_argument("--rec", required=True)
    ap.add_argument("--dict", required=True)
    args = ap.parse_args()

    DET_PATH = args.det
    REC_PATH = args.rec
    _load_dict(args.dict)

    with open(args.list, "r", encoding="utf-8-sig") as f:
        files = json.load(f)
    files = [p for p in files if os.path.isfile(p)]

    units = sum(unit_count(p) for p in files) if files else 1
    PROGRESS.begin(units)

    tickets = []
    warnings = []
    done_units = 0
    for path in files:
        fname = os.path.basename(path)
        PROGRESS.within(done_units, 0.0, "读取文件", fname, force=True)

        def on_page(k, n, _base=done_units, _name=fname):
            PROGRESS.within(_base, 0.04 * (k / max(n, 1)), "读取页面 %d/%d" % (k, n), _name)

        try:
            images = read_images(path, on_page)
            # 同一份文件各页票面大小一致：先用全篇中位周期，纠正个别页估成 2 倍周期
            pitch = doc_pitch([im for im in images if im is not None and im.size])
            for page_index, img in enumerate(images):
                unit = done_units + page_index
                if img is None or img.size == 0:
                    warnings.append("%s 第%d页：图像无法读取" % (fname, page_index + 1))
                    continue
                PROGRESS.within(unit, 0.06, "切分票面", fname, force=True)
                page_p = pitch
                own = page_pitch(img)
                # 本页周期是中位数的 2~3 倍（末排少一张票时很常见）就用中位数
                if own and pitch:
                    k = own / float(pitch)
                    page_p = pitch if (own > pitch * 1.5 and abs(k - round(k)) < 0.35) else own
                else:
                    page_p = own or pitch
                cells, grid = segment_page(img, page_p)
                if not cells:
                    warnings.append("%s 第%d页：没有找到票面" % (fname, page_index + 1))
                    continue
                for ci, (crop, _st) in enumerate(cells):

                    def tick(done, total, _u=unit, _i=ci, _n=len(cells), _name=fname):
                        inner = (done / total) if total else 1.0
                        sub = 0.10 + 0.85 * ((_i + inner) / max(_n, 1))
                        label = "识别第 %d/%d 张" % (_i + 1, _n)
                        PROGRESS.within(_u, min(sub, 0.97), label, _name)

                    lines = ocr_image(crop, tick)
                    rec = parse_slip(lines, crop)
                    if rec is None:
                        # 页面留白（某排少一张票）也会切出一格，里面本来就没字，
                        # 这种不提示；真有字却读不出车次/座位才算异常。
                        text_len = sum(len((l[0] or "").strip()) for l in lines)
                        if text_len >= 6:
                            warnings.append(
                                "%s 第%d页第%d张：字段不足已跳过" % (fname, page_index + 1, ci + 1)
                            )
                        continue
                    rec["source"] = "%s#%d-%d" % (fname, page_index + 1, ci + 1)
                    tickets.append(rec)
                PROGRESS.within(unit, 1.0, "整理字段", fname, force=True)
            if not images:
                warnings.append("%s：没有可读取的图片" % fname)
            done_units += max(1, len(images))
        except Exception as e:
            warnings.append("%s：%s" % (fname, e))
            done_units += 1

    PROGRESS.emit(0.99, "合并同一旅客", "", force=True)

    # 去重（同一张票被重复添加）
    seen = set()
    uniq = []
    for rec in tickets:
        k = _dedup_key(rec)
        if k in seen:
            continue
        seen.add(k)
        uniq.append(rec)

    # 区段列：按每段最早发车时间排，天然就是行程先后
    seg_first = {}
    for rec in uniq:
        seg = _segment_label(rec)
        if not seg:
            continue
        stamp = (rec["date"] or "9999-99-99", rec["time"] or "99:99")
        if seg not in seg_first or stamp < seg_first[seg]:
            seg_first[seg] = stamp
    segments = [s for s, _ in sorted(seg_first.items(), key=lambda kv: kv[1])]

    # 每一段的班次信息（表尾那几行「11.9 G8614 重庆西-成都东 10:40」要用）
    legs = []
    for seg in segments:
        cands = [r for r in uniq if _segment_label(r) == seg]
        cands.sort(key=lambda r: (r["date"] or "9999-99-99", r["time"] or "99:99"))
        head = cands[0] if cands else None
        legs.append(
            {
                "segment": seg,
                "date": head["date"] if head else "",
                "train": head["train"] if head else "",
                "time": head["time"] if head else "",
                "fromStation": head["fromStation"] if head else "",
                "toStation": head["toStation"] if head else "",
                "count": len(cands),
            }
        )

    # 站名没认出来的票：用它自己的车次 + 日期回填区段，别让它变成一行孤儿数据
    for rec in uniq:
        if _segment_label(rec):
            continue
        hit = [
            lg
            for lg in legs
            if lg["train"] and lg["train"] == rec["train"]
            and (not rec["date"] or not lg["date"] or lg["date"] == rec["date"])
        ]
        if len(hit) == 1:
            rec["fromStation"] = hit[0]["fromStation"]
            rec["toStation"] = hit[0]["toStation"]

    # 按人归并
    order = []
    people = {}
    for rec in uniq:
        key = _person_key(rec)
        if key not in people:
            people[key] = {
                "name": rec["name"],
                "docNo": rec["docNo"],
                "docType": rec["docType"],
                "docVotes": {},
                "seats": [],
                "note": "",
                "first": len(order),
            }
            order.append(key)
        person = people[key]
        if rec["docNo"]:
            person["docVotes"][rec["docNo"]] = person["docVotes"].get(rec["docNo"], 0) + 1
        if not person["name"] and rec["name"]:
            person["name"] = rec["name"]
        seg = _segment_label(rec)
        person["seats"].append(
            {
                "segment": seg,
                "seat": rec["seat"],
                "seatClass": rec["seatClass"],
                "train": rec["train"],
                "date": rec["date"],
                "time": rec["time"],
                "price": rec["price"],
            }
        )
        if not person["docType"] and rec["docType"]:
            person["docType"] = rec["docType"]

    rows = []
    # 先修「同一人被拆成两行」：姓名高度相似或证件号相同，且没有重复区段
    _merge_split_people(people, order, segments)
    for key in order:
        person = people[key]
        notes = []
        # 同一人几张票上的打码号取出现次数最多的那个；
        # 认得不一样只写进提示（气泡里看得到），不往表格备注里塞，
        # 免得对账时把正常数据看成一堆异常。
        votes = person["docVotes"]
        doc_no = person["docNo"]
        if votes:
            ranked = sorted(votes.items(), key=lambda kv: (-kv[1], len(kv[0])))
            doc_no = ranked[0][0]
            if len(ranked) > 1:
                warnings.append(
                    "%s 的票面证件号不一致（%s），已取出现较多的 %s"
                    % (person["name"] or "某位客人", " / ".join([d for d, _ in ranked[:2]]), doc_no)
                )
        by_seg = {}
        for s in person["seats"]:
            by_seg.setdefault(s["segment"], []).append(s["seat"])
        missing = [s for s in segments if s not in by_seg]
        if missing:
            notes.append("缺" + "、".join(missing))
        dup = [s for s, v in by_seg.items() if len(v) > 1]
        if dup:
            notes.append("同区段多张：" + "、".join(dup))
        if not doc_no:
            notes.append("证件号未识别")
        if not person["name"]:
            notes.append("姓名未识别")
        cells = {}
        for seg in segments:
            v = by_seg.get(seg)
            if v:
                cells[seg] = "、".join([x for x in v if x]) or "已订"
            else:
                cells[seg] = ""
        rows.append(
            {
                "name": person["name"],
                "docNo": doc_no,
                "docType": person["docType"],
                "cells": cells,
                "seatCount": len(person["seats"]),
                "note": "；".join(notes),
            }
        )

    PROGRESS.emit(1.0, "完成", "", force=True)
    emit({"t": "rows", "segments": segments, "legs": legs, "rows": rows,
          "warnings": warnings[:20]})
    ok = bool(rows)
    emit({
        "t": "done",
        "status": "ok" if ok else "fail",
        "message": "；".join(warnings[:3]) if warnings and not ok else (
            "" if ok else "未识别到有效票面信息"
        ),
    })


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        emit({"t": "done", "status": "fail", "message": str(e)})
        sys.exit(2)