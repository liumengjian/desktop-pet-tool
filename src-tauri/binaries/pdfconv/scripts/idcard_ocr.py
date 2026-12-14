#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""批量证件信息提取 sidecar。

用法（由 Rust 侧拉起，路径均由参数传入）：
  python idcard_ocr.py --list <路径清单json> --det <onnx> --rec <onnx> --dict <txt>

输入支持：图片（png/jpg/jpeg/bmp/tif/tiff/webp/gif）、PDF、docx。
识别全部在本机 ONNX 推理完成，证件信息不出本机。

stdout 只输出 JSON 行：
  {"t":"p","pct":0..1,"label":..,"name":..}
  {"t":"rows","rows":[{name,gender,birth,docType,docNo,nationality,source}, ...]}
  {"t":"done","status":"ok|fail","message":..}

证件类型固定七类：身份证 / 护照 / 赴台证 / 港澳通行证 / 军官证 / 台胞证 / 回乡证。
"""

import argparse
import json
import os
import re
import sys
import time
import zipfile
from datetime import date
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
    """按「工作单元」上报总进度（0..1）。

    一个单元 = 一张图（PDF 的一页、docx 里的一张内嵌图）。单元内部再按
    「读取(0~0.10) -> 检测(0.10~0.25) -> 逐框识别(0.25~0.95) -> 字段解析(0.95~1)」
    细分，这样单张证件照也不会整段停在同一个百分比。

    输出节流：距上次输出 >=0.12s，或累计前进 >=2%，或 force=True 才吐一行；
    逐框 tick 很密，必须节流，否则 stdout 刷屏会拖慢识别本身。
    """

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
        """unit_index = 已完成单元数；sub 为该单元内部的 0..1 位置。"""
        self.emit((unit_index + sub) / self.total, label, name, force)


PROGRESS = Progress()


# ---- 模型 -----------------------------------------------------------------
# 检测缩放：长边不超过 960（超出整体等比缩小），边长对齐 32 倍数。
# 原图直送会把 1100+ 短边的大图原样喂给模型，det 计算量随面积平方放大；
# 实测缩到长边 960 后 det 提速约 2.3 倍，姓名/号码/性别/生日等关键字段不丢。
DET_MAX_SIDE = 960
REC_IMG_H = 48
REC_MAX_W = 320
# DB 后处理参数：二值化阈值、轮廓置信度阈值、文本框膨胀比、最大候选框数。
DET_THRESH = 0.2
DET_BOX_THRESH = 0.45
DET_UNCLIP = 1.4
DET_MAX_CAND = 3000
# 低分辨率截图（长边不足 500）文字过小，识别容易漏字符；检测前先 2 倍放大
# （CUBIC 保边缘）。大图不放大，避免插值产生伪笔画反而干扰识别。
UPSCALE_MIN_LONG_SIDE = 500
UPSCALE_FACTOR = 2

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
    # 保留字典里的全角空格/空行条目：类别索引与模型输出一一对应，
    # 跳过空行会让后续字符整体错位一位（中文被误识成别的汉字）。
    with open(path, "r", encoding="utf-8") as f:
        _DICT = [line.rstrip("\r\n") for line in f]


def _session(model_path):
    ort = _import_ort()
    opts = ort.SessionOptions()
    # 低核机器上不盲目开 2 线程：线程多了反而争抢上下文、切换开销变大。
    cores = os.cpu_count() or 2
    opts.intra_op_num_threads = max(1, min(2, cores))
    opts.inter_op_num_threads = 1
    opts.log_severity_level = 3
    # 关闭 CPU 内存预分配池：不预占一大块峰值缓冲，实测常驻物理内存从约 595MB
    # 降到约 222MB，单张耗时不变（按需分配，复用缓冲仍开启）。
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
    arr = arr.transpose(2, 0, 1)[None, ...]
    return arr, (h, w)


def _box_score(bitmap, box):
    """轮廓多边形内的概率均值（DB box_score_fast），低于阈值的碎框丢弃。"""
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
    """把四点规范成 左上/右上/右下/左下，保证透视矫正方向正确。"""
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
    # 从上到下、从左到右排序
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
    # CTC 解码
    idx = out[0].argmax(axis=1)
    chars = []
    prev = -1
    for i in idx:
        if i != prev and i != 0 and i - 1 < len(_DICT):
            chars.append(_DICT[i - 1])
        prev = i
    return "".join(chars).strip()


def ocr_image(img, tick=None):
    """返回 [(text, box), ...]。tick(done, total) 上报本页识别进度。"""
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
    # 短边放大到 736 的逻辑在检测预处理内部完成，这里不再二次缩放。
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
def read_images(path, on_page=None):
    """把一个输入文件展开成若干张 BGR 图。on_page(done, total) 上报渲染进度。"""
    ext = os.path.splitext(path)[1].lower().lstrip(".")
    images = []
    if ext in ("png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "gif"):
        data = np.fromfile(path, dtype=np.uint8)
        img = cv2.imdecode(data, cv2.IMREAD_COLOR)
        if img is not None:
            images.append(img)
        if on_page:
            on_page(1, 1)
    elif ext == "pdf":
        import fitz  # noqa: E402
        doc = fitz.open(path)
        pages = max(1, doc.page_count)
        for index, page in enumerate(doc):
            pix = page.get_pixmap(dpi=200)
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
        doc.close()
    elif ext == "docx":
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


def unit_count(path):
    """估算一个输入文件会产生多少张图；只读元数据，不做像素渲染。"""
    ext = os.path.splitext(path)[1].lower().lstrip(".")
    if ext == "pdf":
        try:
            import fitz  # noqa: E402
            with fitz.open(path) as doc:
                return max(1, doc.page_count)
        except Exception:
            return 1
    if ext == "docx":
        try:
            with zipfile.ZipFile(path) as z:
                n = sum(1 for name in z.namelist() if name.startswith("word/media/"))
            return max(1, n)
        except Exception:
            return 1
    return 1


# ---- 字段解析 -------------------------------------------------------------
ID_RE = re.compile(r"\b\d{17}[\dXx]\b")
PASSPORT_RE = re.compile(r"\b[A-Za-z]\d{7,8}\b|\b\d{9}\b")
HK_MC_RE = re.compile(r"\b[CHMWchmw]\d{7,8}\b")
TW_BAO_RE = re.compile(r"\b\d{8}\b")
RETURN_RE = re.compile(r"\b[HMhm]\d{8,10}\b")
OFFICER_RE = re.compile(r"军字第\s*([0-9A-Za-z]+)\s*号")
DATE_RE = re.compile(
    r"(?P<y>\d{4})\s*[年/\-./]\s*(?P<m>\d{1,2})\s*[月/\-./]\s*(?P<d>\d{1,2})\s*日?"
    r"|(?P<d2>\d{1,2})\s*[/\-./]\s*(?P<m2>\d{1,2})\s*[/\-./]\s*(?P<y2>\d{4})"
)
CN_NAME_RE = re.compile(r"[\u4e00-\u9fa5]{2,4}")


def _norm(s):
    return re.sub(r"\s+", "", s or "")


def _has_han(s):
    return bool(re.search(r"[\u4e00-\u9fa5]", s or ""))


# 标签行上连读的英文标签词根，不能当成姓名值
_NAME_LABEL_RE = re.compile(r"NAME|SURNAME|GIVEN|NAMA")
# 姓名字段标签（中文 + 英文），用于把姓名锚定到标签行正下方
_NAME_FIELD_RE = re.compile(r"姓名|NAME|SURNAME|GIVEN|NAMA", re.I)


def _find_label_value(lines, label):
    for text, _ in lines:
        n = _norm(text)
        if label in n:
            val = n.split(label, 1)[1].lstrip("：: ")
            if val:
                return val
    return ""


MONTHS = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN",
          "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"]
D_M_Y_RE = re.compile(r"(\d{1,2})\s*([A-Za-z]{3})\s*(\d{4})")

# 生日标签词根（含 OCR 误拼：Debih / Deobih / BITH / BIH 等）
_BIRTH_LABEL_RE = re.compile(r"出生|BIR|BIH|BITH|LAHIR", re.I)
# 非生日日期标签：发卡/签发/截止/核准/有效等，邻近这些标签的日期不当生日
_NON_BIRTH_RE = re.compile(
    r"ISSUE|ISSU|EXPIR|EXPRY|APPROVAL|APPROVE|VALID|"
    r"發卡|发卡|核准|簽發|签发|有效|截止|期止|换领|換領", re.I)


def _date_iso(t):
    """从一行文本提取日期，支持 YYYY-MM-DD、DD/MM/YYYY 与 DD MMM YYYY；取不到返回空串。"""
    m = DATE_RE.search(t)
    if m:
        y = m.group("y") or m.group("y2")
        mo = m.group("m") or m.group("m2")
        d = m.group("d") or m.group("d2")
        return f"{y}-{int(mo):02d}-{int(d):02d}"
    m = D_M_Y_RE.search((t or "").upper())
    if m:
        d, mon, y = m.group(1), m.group(2), m.group(3)
        if mon in MONTHS:
            return f"{y}-{MONTHS.index(mon) + 1:02d}-{int(d):02d}"
    return ""


# 生日年份区间：1900 年至当前年（含随团幼儿/婴儿）；
# 签发/截止/核准日期不靠年份排除，而是就近匹配 ISSUE/EXPIRY 等标签行。
_BIRTH_MIN_YEAR = 1900


def _birth_year_ok(iso):
    if not iso or not iso[:4].isdigit():
        return False
    year = int(iso[:4])
    return _BIRTH_MIN_YEAR <= year <= date.today().year


def _near_non_bith(lines, i):
    """当前行上一行是否是签发/截止/核准等非生日标签（标签总在日期之前）。"""
    return i > 0 and bool(_NON_BIRTH_RE.search(lines[i - 1][0] or ""))


def _parse_birth(lines):
    """提取出生日期：优先生日标签空间邻近的日期；兜底取年份在前的中文日期。
    发卡/签发/截止/核准日期一律不当生日。"""
    if not lines:
        return ""
    texts = [t for t, _ in lines]

    # 1) 生日标签同行或空间邻近（同列、下方小范围内）的日期
    for i, (t, box) in enumerate(lines):
        if not _BIRTH_LABEL_RE.search(t or ""):
            continue
        iso = _date_iso(t)
        if iso and _birth_year_ok(iso) and not _near_non_bith(lines, i):
            return iso
        if box is None:
            if i + 1 < len(lines) and not _near_non_bith(lines, i + 1):
                iso = _date_iso(texts[i + 1])
                if iso and _birth_year_ok(iso):
                    return iso
            continue
        x, y = float(box[:, 0].min()), float(box[:, 1].max())
        height = max(1.0, float(np.ptp(box[:, 1])))
        cands = []
        for j, (ct, cbox) in enumerate(lines):
            if j == i or cbox is None:
                continue
            if _NON_BIRTH_RE.search(ct or "") or _near_non_bith(lines, j):
                continue
            gap = float(cbox[:, 1].min()) - y
            offset = abs(float(cbox[:, 0].min()) - x)
            if -height * 0.3 <= gap <= height * 3 and offset <= height * 3:
                iso = _date_iso(ct)
                if iso and _birth_year_ok(iso):
                    cands.append((max(gap, 0) + offset, iso))
        if cands:
            return min(cands)[1]

    # 2) 兜底：DD/MM/YYYY 或中文日期，跳过非生日标签行与 20xx 日期
    for i, t in enumerate(texts):
        if _NON_BIRTH_RE.search(t or "") or _near_non_bith(lines, i):
            continue
        iso = _date_iso(t)
        if _birth_year_ok(iso):
            return iso
    return ""


def _classify(lines, flat):
    """返回 (证件类型, 证件号码)。"""
    id_no = ""
    m = ID_RE.search(flat)
    if m:
        id_no = m.group(0)

    # 身份证：18 位号码 + 身份相关关键词
    if id_no and ("身份" in flat or "公民" in flat or "住址" in flat):
        return "身份证", id_no

    # 回乡证：港澳居民来往内地通行证
    if "港澳居民来往内地" in flat or "回乡" in flat:
        m = RETURN_RE.search(flat)
        return "回乡证", m.group(0) if m else ""

    # 台胞证：台湾居民来往大陆通行证
    if "台湾居民来往大陆" in flat or "台胞" in flat:
        m = TW_BAO_RE.search(flat)
        return "台胞证", m.group(0) if m else ""

    # 港澳通行证
    if "往来港澳" in flat or "港澳通行证" in flat:
        m = HK_MC_RE.search(flat)
        return "港澳通行证", m.group(0) if m else ""

    # 赴台证：大陆居民往来台湾通行证
    if "往来台湾" in flat or "赴台" in flat:
        m = re.search(r"\b[0-9A-Za-z]{8,9}\b", flat)
        return "赴台证", m.group(0) if m else ""

    # 军官证
    if "军官证" in flat or "军官" in flat or "军字第" in flat:
        m = OFFICER_RE.search(flat)
        if m:
            return "军官证", "军字第{}号".format(m.group(1))
        return "军官证", ""

    # 护照（英文标签 OCR 常全大写，统一转大写再匹配）
    flat_u = flat.upper()
    if "护照" in flat or "PASSPORT" in flat_u or "PASSEPORT" in flat_u or "国籍" in flat:
        m = PASSPORT_RE.search(flat)
        return "护照", m.group(0) if m else ""

    # 兜底：仍有 18 位号码按身份证
    if id_no:
        return "身份证", id_no
    return "", ""


COUNTRIES = {"MYS": "马来西亚", "MALAYSIA": "马来西亚", "CHN": "中国",
             "CHINA": "中国", "IDN": "印度尼西亚", "INDONESIA": "印度尼西亚",
             "SGP": "新加坡", "SINGAPORE": "新加坡",
             "USA": "美国", "GBR": "英国", "IND": "印度", "IDN": "印度尼西亚",
             "THA": "泰国", "PHL": "菲律宾", "JPN": "日本", "KOR": "韩国",
             "VNM": "越南", "VIETNAM": "越南", "VIETNAMESE": "越南",
             "VIETNAM/VIETNAMESE": "越南", "VITNAM/VIETNAMESE": "越南",
             # 台湾地区证件：护照 MRZ 国籍码 TWN / 印刷体 REPUBLIC OF CHINA
             "TWN": "中国台湾", "TAIWAN": "中国台湾", "ROC": "中国台湾",
             "REPUBLICOFCHINA": "中国台湾", "REPUBLICOECHINA": "中国台湾",
             "REPUBLICOE": "中国台湾", "REPUBLIC": "中国台湾"}


def _gender_from_text(t):
    """从一行文本解析性别。

    支持：中文 男/女；英文孤立 M/F；印尼护照组合 L/M（L=laki-laki 男）、
    P/F（P=perempuan 女）；越南护照组合 NAM/M（男）、NU/F（女）——越南写法
    斜杠后才是性别码（M/F），前面 NAM/NU 是越南语男/女词，不按首字母判。
    孤立 L、P 不采信——它们在护照上常是证件类型（Passport）或标签残片。
    拿不到返回空串。
    """
    if not t:
        return ""
    if "男" in t:
        return "男"
    if "女" in t:
        return "女"
    s = re.sub(r"[^A-Z]", "", t.upper())
    if not s:
        return ""
    if "/" in t:
        # 越南：NAM/M、NU/F，斜杠后是单个性别码；印尼：L/M、P/F，取首字母。
        raw_parts = [p for p in re.split(r"[/\-]", t.upper()) if p]
        after = re.sub(r"[^A-Z]", "", raw_parts[-1]) if raw_parts else ""
        if after == "M":
            return "男"
        if after == "F":
            return "女"
        # 斜杠后不是单个 M/F（多为双语标签长行），不按首字母猜，避免误判。
        first = s[0]
        if first in ("L", "M"):
            return "男"
        if first in ("P", "F"):
            return "女"
    if s == "M":
        return "男"
    if s == "F":
        return "女"
    # 印尼/越南证件在 OCR 把斜杠吞掉时，常见三字母残片 PIF（P/F）、LMI（L/M）。
    # 这里只采信能明确归到女/男的残片；P 既可能是 Perempuan 也可能是 Passport，单独出现不判。
    if s == "PIF" or s == "PF":
        return "女"
    if s == "LMI" or s == "LM":
        return "男"
    return ""


# 国籍字段里混进的标签词根，不算国籍值
_COUNTRY_LABEL_RE = re.compile(
    r"NATIO|NATON|NATLON|NAIO|NALIT|PASSPORT|NAME|NAMA|SEX|TYPE|CODE|NEGARA|KEWARGAN"
    r"|BIRTH|BIH|LAHIR|DATE|NGAYSINH|SINH|GENDER|HO|TEN|GIAOTHUONG")


def _country(value):
    """国籍码/国名归一到中文；去掉空格标点后查表，查不到原样返回。"""
    if not value:
        return ""
    raw = str(value).strip()
    key = re.sub(r"[^A-Z0-9]", "", raw.upper())
    if key in COUNTRIES:
        return COUNTRIES[key]
    # 双国籍写法（如 VIETNAM/VIETNAMESE）按斜杠分段逐段查
    for part in re.split(r"[/\-]", raw.upper()):
        part = re.sub(r"[^A-Z0-9]", "", part)
        if part in COUNTRIES:
            return COUNTRIES[part]
    # 标签残留（如 /Naionality）或过短乱码不当作国籍
    if _COUNTRY_LABEL_RE.search(key) or len(key) < 3:
        return ""
    return raw


def _fallback_nationality(lines):
    """标签邻近取值失败时的兜底：全图找对照表可命中的独立国名/码值，
    跳过含国籍/姓名/性别等标签词根的行；只采纳查表命中，不采乱码原样串。"""
    for t, _ in lines:
        if not t:
            continue
        for part in re.split(r"[/\-]", t.upper()):
            key = re.sub(r"[^A-Z0-9]", "", part)
            if _COUNTRY_LABEL_RE.search(key) or len(key) < 3:
                continue
            if key in COUNTRIES:
                return COUNTRIES[key]
    return ""

# 姓名区域里不该当成姓名的词：证件标题、字段标签、国名/国别码
_NAME_STOP = {
    "IDN", "CHN", "MYS", "SGP", "USA", "GBR", "IND", "THA", "PHL", "JPN", "KOR",
    "TWN", "ROC",
    "PASSPORT", "PASPOR", "PASSEPORT", "REPUBLIK", "REPUBLIC", "INDONESIA",
    "MALAYSIA", "SINGAPORE", "CHINA", "NAME", "NAMA", "LENGKAP", "FULL",
    "SURNAME", "GIVEN", "NATIONALITY", "KEWARGANEGARAAN", "SEX", "JANTINA",
    "TYPE", "JENIS", "CODE", "KODE", "NEGARA", "PASSPORTNO", "BIRTH", "LAHIR",
    "DATE", "TARIKH", "PLACE", "TEMPAT", "ISSUE", "KELUAR", "EXPIRY", "HINGGA",
}

# 标签行常被 OCR 连读成一个无空格长串（如 TEMAELAERPLACESBIRTN），整词匹配拦不住，
# 改成包含任一标签词根就跳过。
_NAME_STOP_SUB = (
    "PLACE", "BIRTH", "ISSUE", "EXPIRY", "NAME", "NAMA", "GIVEN", "SURNAME",
    "GENDER", "JANTINA", "KELAMIN", "JENIS", "SEX", "DATE", "COUNTRY", "CODE",
    "NATIONAL", "ADDRESS", "RESIDENCE", "BOOK", "HOLDER", "LAHIR", "TEMPAT",
    "TARIKH", "TGL", "NEGARA", "KODE", "PERHATIAN", "REPUBLIC", "REPUBLIK",
    "PASSPORT", "PASPOR", "INDONESIA", "MALAYSIA", "SINGAPORE",
    "IDENTITY", "PENGENALAN", "IDENTITYNO", "LENGKAP", "FULL", "NOREG",
    "KANTOR", "WILAYAH", "BERLAR", "PANIPAHAN", "BAGANSIAPI", "JAKARTA",
    "DENPASAR", "BARAT",
)





def _gap_word_blocks(crop):
    """列投影把一行矫正后的文字按词间大间隔切成词块 x 范围。

    返回 [(x0, x1), ...]；切不出多词时只返回整行一个块。
    """
    g = cv2.cvtColor(crop, cv2.COLOR_BGR2GRAY) if crop.ndim == 3 else crop
    _, bw = cv2.threshold(g, 0, 255, cv2.THRESH_BINARY_INV + cv2.THRESH_OTSU)
    col = (bw > 0).sum(axis=0)
    on = col > 0
    n = len(on)
    segs, i = [], 0
    while i < n:
        if on[i]:
            j = i
            while j < n and on[j]:
                j += 1
            segs.append((i, j - 1))
            i = j
        else:
            i += 1
    if len(segs) <= 1:
        return [segs[0]] if segs else []
    gaps = [segs[k + 1][0] - segs[k][1] - 1 for k in range(len(segs) - 1)]
    med = float(np.median(gaps))
    thresh = max(med * 2.0, 3.0)
    words, cur = [], [segs[0]]
    for k, gap in enumerate(gaps):
        if gap > thresh:
            words.append(cur)
            cur = [segs[k + 1]]
        else:
            cur.append(segs[k + 1])
    words.append(cur)
    return [(w[0][0], w[-1][1]) for w in words]


def split_name_by_gap(img, box, raw):
    """粘连英文名按行内字母水平空隙分词。

    流程：裁姓名行 → 透视/倾斜校正 → 列投影找词间大间隔 → 分块识别 → 空格连接。
    含中文、已含空格、含数字、无图/无框、切不出多词或识别字母数对不上时，原样返回。
    """
    raw = (raw or "").strip()
    if not raw or _has_han(raw) or " " in raw or re.search(r"[0-9]", raw):
        return raw
    if img is None or box is None:
        return raw
    crop = _rec_crop(img, box)
    if crop is None:
        return raw
    blocks = _gap_word_blocks(crop)
    if len(blocks) <= 1:
        return raw
    h, w = crop.shape[:2]
    pad = max(1, int(h * 0.15))
    words = []
    for x0, x1 in blocks:
        sub = crop[:, max(0, x0 - pad):min(w, x1 + pad + 1)]
        if sub.size == 0:
            continue
        txt = _rec_text(sub)
        if _letters(txt):
            words.append(txt.strip())
    if len(words) <= 1:
        return raw
    joined = "".join(_letters(x) for x in words)
    if abs(len(joined) - len(_letters(raw))) > 2:
        return raw
    # 分块二次识别容易把同一词重切成单字残片（如 DELVIN 被切成 DELVI/N）。
    # 若某块只有 1 个字母，优先把它并入相邻块；合并后仍只是残片时，再退回 OCR 原整行，
    # 避免姓名里出现 “DELVI N” 这类错误空格。
    if any(len(_letters(x)) <= 1 for x in words) and len(words) >= 2:
        merged = []
        i = 0
        while i < len(words):
            if len(_letters(words[i])) <= 1 and merged:
                merged[-1] = _letters(merged[-1]) + _letters(words[i])
            elif len(_letters(words[i])) <= 1 and i + 1 < len(words):
                merged.append(_letters(words[i]) + _letters(words[i + 1]))
                i += 1
            else:
                merged.append(_letters(words[i]))
            i += 1
        if not any(len(x) <= 1 for x in merged):
            return " ".join(merged)
        return raw
    return " ".join(words)


def _letters(s):
    return re.sub(r"[^A-Z]", "", (s or "").upper())


def _canon(s):
    """字母归一：护照 MRZ 里 O/0、I/1 常被 OCR 混认，比较时抹平。"""
    s = (s or "").upper().replace("0", "O").replace("1", "I")
    return re.sub(r"[^A-Z]", "", s)


# 台胞证等中文证件上，不该被当成姓名的标签/机关词根
_CN_NAME_STOP = (
    "通行证", "出入境", "管理局", "出生", "性别", "签发", "有效", "证件",
    "号码", "居留", "地址", "日期", "机关", "地点", "次数", "持照", "签名",
    "居民", "来往", "大陆", "台湾", "华人民共和国", "福建", "广东", "持人",
    "信息", "编号", "编號", "填表", "国内", "住址", "护照", "膚照", "護照",
)


_SIGNATURE_RE = re.compile(
    r"SIGNATURE|簽名|签名|持照人|持票人|持獲人|BEARER", re.I)


def _signature_zone(lines):
    """签名区索引：手写签名紧邻「SIGNATURE OF BEARER / 簽名」标签，
    这些连笔手写行不能当成印刷体姓名。"""
    zone = set()
    caps = []
    for t, box in lines:
        if box is not None and _SIGNATURE_RE.search(t or ""):
            caps.append(box)
    for i, (_, box) in enumerate(lines):
        if box is None:
            continue
        y = float(box[:, 1].mean())
        for cap in caps:
            top = float(cap[:, 1].min())
            bot = float(cap[:, 1].max())
            h = max(1.0, float(np.ptp(cap[:, 1])))
            if top - 4 * h <= y <= bot + h:
                zone.add(i)
                break
    return zone


def _cn_name(lines, texts):
    """取纯中文姓名行（2-4 个汉字）。

    优先锚定在「姓名/Name」标签行正下方邻近的汉字行，避免把签名区或
    背景残片（位置更靠上）误当成姓名；标签缺失时兜底取标题下方最靠前
    的汉字行。签名手写体单独排除。"""
    zone = _signature_zone(lines)

    label_box = None
    for _t, box in lines:
        if box is None:
            continue
        if _NAME_FIELD_RE.search(_norm(_t).upper()):
            label_box = box
            break

    def near_label(box):
        if label_box is None or box is None:
            return False
        ltop = float(label_box[:, 1].min())
        lbot = float(label_box[:, 1].max())
        lh = max(1.0, float(np.ptp(label_box[:, 1])))
        y = float(box[:, 1].mean())
        # 标签行内右侧（同行连读）或标签下方至多两行内
        return ltop - 0.3 * lh <= y <= lbot + 2.2 * lh

    anchored, plain = [], []
    for i, (t, box) in enumerate(lines):
        if i in zone:
            continue
        han = "".join(re.findall(r"[\u4e00-\u9fa5]", t or ""))
        if not (2 <= len(han) <= 4):
            continue
        # 带字母/数字的行是拼音名或标签行，留给护照逻辑处理
        if re.search(r"[A-Za-z0-9]", t or ""):
            continue
        if any(s in han for s in _CN_NAME_STOP):
            continue
        y = float(box[:, 1].mean()) if box is not None else 0.0
        (anchored if near_label(box) else plain).append((y, han))

    pool = anchored or plain
    pool.sort(key=lambda x: x[0])
    return pool[0][1] if pool else ""


def _visual_name(lines, texts, img=None):
    """从「姓名那一行」读印刷体姓名（MRZ 只给姓/名顺序，印刷体才是客人要求的样子）。

    优先取姓名标签（NAMA LENGKAP / FULL NAME / NAME / Surname / Given names）
    正下方邻近的字母行；标签缺失时退回「PASSPOR(T) 标题与出生日期行之间最宽的纯字母行」。
    越南版式把姓、名分两行印刷（Ho/Surname 在上、Chđmvàtên/Given names 在下），
    按两个标签各自定位对应的姓行、名行，再按上下顺序拼回。
    标题/标签/国名/侧边水印碎片一律排除。找不到返回空，交给 MRZ 兜底。
    """
    header_y = None
    header_h = 1.0
    dob_y = None
    label_boxes = []  # (box, label_text)
    for i, (_t, box) in enumerate(lines):
        if box is None:
            continue
        top, bottom = float(box[:, 1].min()), float(box[:, 1].max())
        if re.search(r"PASSEPORT|PASSPORT|PASPOR", texts[i]):
            if header_y is None or top < header_y:
                header_y, header_h = top, max(1.0, bottom - top)
        if re.search(r"\d{1,2}\s*[A-Z]{3}\s*\d{4}", _norm(texts[i])):
            if dob_y is None or top < dob_y:
                dob_y = top
        if _NAME_FIELD_RE.search(_norm(_t).upper()):
            label_boxes.append((box, _norm(_t).upper()))

    def name_candidates():
        """产出 (x_min, y, w, raw, box)，已排除标签/码值/侧边碎片。"""
        out = []
        for i, (_t, box) in enumerate(lines):
            if box is None:
                continue
            raw = texts[i]
            alpha = _letters(raw)
            if len(alpha) < 2 or re.search(r"[0-9]", raw):
                continue
            # 双语字段标签行（如 No.Pengenalan/IdentityNo.）必带 / 或 .，不是姓名
            if "/" in raw or "." in raw:
                continue
            if alpha in _NAME_STOP or alpha in COUNTRIES:
                continue
            words = [w for w in re.split(r"\s+", raw.strip()) if w]
            if any(_letters(w) in _NAME_STOP or _letters(w) in COUNTRIES for w in words):
                continue
            # 单字母词多为 OCR 残片（如把 SHU-HUI 切成 S），整行丢弃；
            # 越南护照的姓常只有一两个字母（LÊ / VŨ），单字母词不在此列。
            if any(len(_letters(w)) < 2 for w in words) and len(alpha) >= 3:
                continue
            if any(s in alpha for s in _NAME_STOP_SUB):
                continue
            top = float(box[:, 1].min())
            bottom = float(box[:, 1].max())
            if header_y is not None and top < header_y + header_h * 0.6:
                continue
            if dob_y is not None and bottom > dob_y:
                continue
            # 姓名行通常横跨证件左侧正文区；上半页说明/批注里的残片宽度明显更小，
            # 且常常落在右侧。先按候选宽度和左缘过滤，避免把说明区残片选成姓名。
            x_min = float(box[:, 0].min())
            w = float(box[:, 0].max() - box[:, 0].min())
            if label_boxes:
                # 有 NAMA/FULL NAME 标签时，只取标签下方邻近、字号相近的候选；
                # 上半页说明批注残片虽然可能左缘接近，但字号更小、位置更高，不能入选。
                lx = min(float(lb[:, 0].min()) for lb, _ in label_boxes)
                lh = max(float(np.ptp(lb[:, 1])) for lb, _ in label_boxes)
                if abs(x_min - lx) > lh * 3:
                    continue
                if w < lh * 1.2:
                    continue
            if len(alpha) < 5 and w < header_h * 1.6:
                continue
            y = float(box[:, 1].mean())
            out.append((x_min, y, w, raw.strip(), box))
        return out

    cands = name_candidates()
    if not cands:
        return ""

    # 只剔除明显落在最左列的碎片（装订孔/水印残片）；不按中位数砍正常姓名行，
    # 避免误伤其它国家证件里缩进排版的姓名。左缘取候选左缘的 1/4 分位作下限。
    if len(cands) >= 2:
        xs = sorted(x[0] for x in cands)
        x_floor = xs[len(xs) // 4]
        cands = [c for c in cands if c[0] >= x_floor - 25]
    if not cands:
        return ""

    # 姓名行通常是标题区到生日行之间最宽的一行；上半页说明/批注里的残片宽度明显更小。
    # 先按宽度砍掉明显碎词，避免把 NEEN 这类 OCR 残片选成姓名。
    cands.sort(key=lambda c: c[2], reverse=True)
    widest = cands[0][2]
    cands = [c for c in cands if c[2] >= widest * 0.45]
    if not cands:
        return ""

    # 按标签锚点分组：姓标签(SURNAME/HO)取其下方邻近，名标签(GIVEN)取其下方邻近。
    # 按标签文本归类，不比较 numpy 数组（数组参与 ==/in 会触发 truth-value 歧义）。
    def _is_surname(t):
        return bool(re.search(r"SURNAME|HO\b|HỌ|HÖ", t))
    surname_boxes = [(b, t) for b, t in label_boxes if _is_surname(t)]
    given_boxes = [(b, t) for b, t in label_boxes if not _is_surname(t)]

    def rows_near(label_boxes, below=True):
        rows = []
        for lb, _lt in label_boxes:
            ltop = float(lb[:, 1].min())
            lbot = float(lb[:, 1].max())
            lh = max(1.0, float(np.ptp(lb[:, 1])))
            lx = float(lb[:, 0].min())
            for x_min, y, w, raw, box in cands:
                if below:
                    ok = lbot - 0.3 * lh <= y <= lbot + 3.2 * lh
                else:
                    ok = ltop - 3.2 * lh <= y <= lbot + 0.3 * lh
                if ok and abs(x_min - lx) <= lh * 3:
                    rows.append((y, raw, box))
        rows.sort(key=lambda r: r[0])
        seen, uniq = set(), []
        for y, raw, box in rows:
            if raw not in seen:
                seen.add(raw)
                uniq.append((y, raw, box))
        return uniq

    surname_rows = rows_near(surname_boxes, below=True) if surname_boxes else []
    given_rows = rows_near(given_boxes, below=True) if given_boxes else []

    # 越南版式：姓一行 + 名一行，按上下顺序拼成「姓 名」
    surname_texts = {r[1] for r in surname_rows}
    name_rows = surname_rows + [r for r in given_rows if r[1] not in surname_texts]
    if len(name_rows) >= 2:
        parts = [split_name_by_gap(img, r[2], r[1]) for r in name_rows]
        parts = [p for p in parts if p and _letters(p)]
        if len(parts) >= 2:
            return " ".join(parts)

    # 单段姓名：取最宽那一行
    cands.sort(key=lambda c: c[2], reverse=True)
    _, _, _, raw, box = cands[0]
    return split_name_by_gap(img, box, raw)


def _reorder_to_visual(tokens, visual):
    """把 MRZ 的 (姓, 名...) 按印刷体顺序拼回去。

    只在「印刷体与 MRZ 字母完全一致（O/0、I/1 归一后）」时才重排，等于用印刷体校验
    过一遍；不一致就原样返回 MRZ 顺序，避免被 OCR 误读带偏。
    """
    if not visual or not tokens:
        return " ".join(tokens)
    vis = _canon(visual)
    if not vis:
        return " ".join(tokens)
    if sorted(vis) != sorted(_canon("".join(tokens))):
        return " ".join(tokens)
    if len(tokens) <= 4:
        import itertools
        for perm in itertools.permutations(tokens):
            if _canon("".join(perm)) == vis:
                # 按 MRZ 各段的长度切印刷体的字母串：既拿到印刷体的顺序，
                # 也用印刷体的正确字母（0→O 之类），并保留原件的空格分段。
                out, pos = [], 0
                for t in perm:
                    out.append(vis[pos:pos + len(t)])
                    pos += len(t)
                return " ".join(w for w in out if w)
    return " ".join(tokens)


def passport_fields(lines, img=None):
    texts = [t.upper().strip() for t, _ in lines]
    result = {}
    # ICAO TD3: keep line boundaries; compacting all text destroys number boundaries.
    mrz = [re.sub(r"[^A-Z0-9<]", "", t) for t in texts]
    first = next((t for t in mrz if t.startswith("P<") and len(t) >= 20), "")
    second = next((t for t in mrz if len(t) >= 40 and re.match(r"[A-Z0-9<]{9}[0-9][A-Z<]{3}[0-9]{6}", t)), "")
    visual = _visual_name(lines, texts, img)
    mrz_name = ""
    if first:
        # MRZ 第 1 行是「姓<<名」，直接拼出来是 SENG ANG HO 这种反序；
        # 客人要的是证件上印的顺序，所以按印刷体那一行重排（严格校验字母一致）。
        tokens = [p for p in re.split(r"<+", first[5:]) if p]
        mrz = _reorder_to_visual(tokens, visual)
        # MRZ 劣化时会只剩填充位/单字母残片（如 P<TNU<<S<<< 解出 S），
        # 归一后字母不足 3 个判为无效，不采纳。
        if len(_canon(mrz)) >= 3:
            mrz_name = mrz
        result["docType"] = "护照"
    # 印刷体英文名优先于 MRZ；印刷体缺失时才退回 MRZ。
    if visual or mrz_name:
        result["name"] = visual or mrz_name
    if second:
        result.update(docType="护照", docNo=second[:9].replace("<", ""),
                      nationality=_country(second[10:13]))
        dob = second[13:19]
        yy = int(dob[:2])
        year = 2000 + yy if yy < 30 else 1900 + yy
        try:
            result["birth"] = date(year, int(dob[2:4]), int(dob[4:6])).isoformat()
        except ValueError:
            pass
        result["gender"] = {"M": "男", "F": "女"}.get(second[20:21], "")
    passport = first or any(
        re.search(r"PASSPORT|PASPOR|PASSEPORT|PASSAPORTE", t) for t in texts
    )
    if not passport:
        return result
    result["docType"] = "护照"
    def below(label):
        for i, t in enumerate(texts):
            if re.search(label, t):
                tail = re.split(label, t, maxsplit=1)[-1].strip(" /:")
                if tail and not re.search(r"NAME|TARIKH|DATE|WARGANEGARA", tail):
                    return tail
                box = lines[i][1]
                if box is not None:
                    x, y = float(box[:, 0].min()), float(box[:, 1].max())
                    candidates = []
                    height = max(1, float(np.ptp(box[:, 1])))
                    for j, (_, candidate_box) in enumerate(lines):
                        if j == i or candidate_box is None:
                            continue
                        gap = float(candidate_box[:, 1].min()) - y
                        offset = abs(float(candidate_box[:, 0].min()) - x)
                        if -height * 0.3 <= gap <= height * 4 and offset <= height * 3:
                            candidates.append((max(gap, 0) + offset, texts[j]))
                    if candidates:
                        return min(candidates)[1]
                elif i + 1 < len(texts):
                    return texts[i+1]
        return ""
    if not result.get("name"):
        # MRZ 第 1 行常因为「只有几个字母 + 一长串填充符」被 OCR 整行漏掉
        # （单名 ANNICE / FRORENCIA 就是这样丢姓名的），此时退回印刷体那一行。
        result["name"] = visual or below(r"(?:NAMA\s*/\s*)?NAME")
    if not result.get("docNo"):
        for t in texts:
            match = re.search(r"(?<![A-Z0-9])[A-Z][0-9]{7,8}(?![0-9])", t)
            if not match:
                # 台湾护照号为纯 9 位数字（藏在 MRZ 残片里时字母前缀粘连）。
                match = re.search(r"(?<![0-9])\d{9}(?![0-9])", t)
            if match:
                result["docNo"] = match[0]
                break
    if not result.get("nationality"):
        value = below(r"NATIONALI?TY")
        result["nationality"] = _country(value)
    if not result.get("birth"):
        value = below(r"BIRTH|BIH|BITH|LAHIR|出生")
        match = re.search(r"(\d{1,2})\s*([A-Z]{3})\s*(\d{4})", value)
        if match and _birth_year_ok(f"{int(match[3]):04d}-01-01"):
            try:
                month = ["JAN","FEB","MAR","APR","MAY","JUN","JUL","AUG","SEP","OCT","NOV","DEC"].index(match[2])+1
                result["birth"] = date(int(match[3]), month, int(match[1])).isoformat()
            except ValueError:
                pass
    if not result.get("birth"):
        # 标签行漏检时，全图扫 DD MMM YYYY；跳过邻近签发/截止/核准标签的行，
        # 年份区间由 _birth_year_ok 把控（含随团儿童）。
        for i, (t, _box) in enumerate(lines):
            if _NON_BIRTH_RE.search(t or "") or _near_non_bith(lines, i):
                continue
            iso = _date_iso(t)
            if _birth_year_ok(iso):
                result["birth"] = iso
                break
    if not result.get("gender"):
        value = below(r"SEX|SCX|GIOITINH|GIOI|TINH|KELAMIN|JANTINA|JENIS")
        result["gender"] = _gender_from_text(value)
    if not result.get("gender"):
        # 第一遍：组合值 L/M、P/F、越南 NAM/M、NU/F（带斜杠的短行），优先级高于孤立字母；
        # 含斜杠的标签长行（号码/类型标签）跳过，避免被首位字母误判。
        for t in texts:
            letters = re.sub(r"[^A-Za-z]", "", t or "")
            if "/" in (t or "") and len(letters) <= 5:
                g = _gender_from_text(t)
                if g:
                    result["gender"] = g
                    break
    if not result.get("gender"):
        # 第二遍：标签行存在，但斜杠被 OCR 吞掉时，采信 PIF/PF、LMI/LM 这类短残片。
        # 整行只有单个 M/F 时仍需有性别标签线索，避免把说明残片里的 M/m 误判成男性。
        has_sex_label = any(re.search(r"SEX|SCX|GIOITINH|GIOI|TINH|KELAMIN|JANTINA|JENIS", t or "")
                            for t in texts)
        for t in texts:
            letters = re.sub(r"[^A-Za-z]", "", t or "")
            if letters in ("PIF", "PF", "LMI", "LM"):
                result["gender"] = _gender_from_text(t)
                break
        if has_sex_label:
            for t in texts:
                letters = re.sub(r"[^A-Za-z]", "", t or "")
                if len(letters) == 1:
                    g = _gender_from_text(t)
                    if g:
                        result["gender"] = g
                        break
    return result


def parse_card(lines, source, img=None):
    texts = [t for t, _ in lines]
    flat = " ".join(texts)

    doc_type, doc_no = _classify(lines, flat)

    # 姓名：优先纯中文姓名行；标签行上连读的英文标签尾巴（Name/Surname/Given）
    # 不是姓名值，丢弃后再交给中文姓名行挑选。
    cn_name = _cn_name(lines, texts)
    label_name = _find_label_value(lines, "姓名")
    if _NAME_LABEL_RE.search(label_name.upper()):
        label_name = ""
    name = cn_name or label_name

    # 排除标签本身混进姓名
    for label in ("性别", "民族", "出生", "住址", "国籍", "号码"):
        name = name.replace(label, "")

    # 性别
    gender = ""
    if "男" in flat:
        gender = "男"
    elif "女" in flat:
        gender = "女"

    # 出生日期
    birth = _parse_birth(lines)

    # 身份证可从号码反推生日 / 性别
    if doc_type == "身份证" and doc_no:
        if not birth and len(doc_no) >= 14:
            birth = "{}-{}-{}".format(
                doc_no[6:10], doc_no[10:12], doc_no[12:14]
            )
        if not gender and len(doc_no) >= 17:
            gender = "男" if int(doc_no[16]) % 2 == 1 else "女"

    # 国籍：CHN 必须是独立码值，避免页脚 CHNA / CHINA 里的子串误匹配
    nationality = _country(_find_label_value(lines, "国籍"))
    flat_u = flat.upper()
    if not nationality:
        if re.search(r"\bCHN\b", flat) or "中国" in flat:
            nationality = "中国"
        elif "INDONESIA" in flat_u or re.search(r"\bIDN\b", flat_u):
            nationality = "印度尼西亚"
        elif "香港" in flat:
            nationality = "中国香港"
        elif "澳门" in flat:
            nationality = "中国澳门"
        elif ("台湾" in flat or "TWN" in flat_u
              or re.search(r"REPUBLIC\s*OF\s*CHINA|\bROC\b", flat_u)):
            nationality = "中国台湾"

    result = {
        "name": name,
        "gender": gender,
        "birth": birth,
        "docType": doc_type,
        "docNo": doc_no,
        "nationality": nationality,
        "source": source,
    }
    # 护照字段只补空：已有中文名绝不被英文/MRZ 姓名覆盖；其余字段缺啥补啥。
    for k, v in {k: v for k, v in passport_fields(lines, img).items() if v}.items():
        if k == "name":
            if not result["name"] or not _has_han(result["name"]):
                result["name"] = v
            continue
        if not result[k]:
            result[k] = v
    if result["docType"] == "台胞证" and not result["nationality"]:
        result["nationality"] = "中国台湾"
    if result["docType"] == "身份证" and not result["nationality"]:
        result["nationality"] = "中国"
    if not result["nationality"]:
        result["nationality"] = _fallback_nationality(lines)
    return result


DET_PATH = ""
REC_PATH = ""


def _split_lines(lines, shape):
    """一张图里并排 / 上下放了两张证时，按文本行的空间位置拆成两组，各自解析，
    避免两张证的姓名、号码、性别互相覆盖。拆不出就整图作为一组。"""
    if len(lines) <= 3:
        return [lines]
    h, w = shape[:2]

    def split(axis, limit):
        order = sorted(
            (float(b[:, axis].mean()), i) for i, (_, b) in enumerate(lines)
        )
        best_gap, best_k = 0.0, -1
        for k in range(len(order) - 1):
            gap = order[k + 1][0] - order[k][0]
            if gap > best_gap:
                best_gap, best_k = gap, k
        if best_k < 0 or best_gap <= limit:
            return None
        a = [lines[order[j][1]] for j in range(best_k + 1)]
        b = [lines[order[j][1]] for j in range(best_k + 1, len(order))]
        if len(a) >= 2 and len(b) >= 2:
            return [a, b]
        return None

    # 先按左右并排找竖直空隙，再试上下叠放的水平空隙
    return split(0, 0.22 * w) or split(1, 0.22 * h) or [lines]


def _dedup_key(row):
    """同人多张照片（同一证件拍了两版）归并键。

    优先按证件号码；无号码时按出生日期。缺号码又缺生日时不合并，
    避免把同名不同人并到一起。返回 None 表示本条不参与归并。
    """
    no = re.sub(r"[^A-Z0-9]", "", (row.get("docNo") or "").upper())
    if no:
        return "no:" + no
    # 无号码时按出生日期归并：同一本证件的两张照片可能一张认出中文姓名、
    # 另一张只认出英文姓名，两种文字无法直接比对，生日是唯一共享标识。
    birth = row.get("birth") or ""
    if not birth:
        return None
    return "birth:" + birth


def _merge_row(a, b):
    """把同一条证件的二次识别结果并进 a：空字段用 b 补；姓名中文优先。"""
    for f in ("gender", "birth", "docType", "docNo", "nationality"):
        if not a.get(f) and b.get(f):
            a[f] = b[f]
    an, bn = a.get("name") or "", b.get("name") or ""
    if _has_han(bn) and not _has_han(an):
        a["name"] = bn
    elif not an and bn:
        a["name"] = bn


def _dedup_rows(rows):
    merged, index = [], {}
    for row in rows:
        key = _dedup_key(row)
        if key is None:
            merged.append(row)
            continue
        if key in index:
            _merge_row(merged[index[key]], row)
        else:
            index[key] = len(merged)
            merged.append(row)
    return merged


def _valid_row(r):
    """剔除只剩残片英文名/标题的空壳行：至少要有姓名或号码，
    且能认出证件类型、生日或性别之一。"""
    if not (r["name"] or r["docNo"]):
        return False
    return bool(r["docType"] or r["birth"] or r["gender"])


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

    # 先按元数据估出总单元数（图片 1 / PDF 页数 / docx 内嵌图数），
    # 让进度分母从一开始就确定，避免「按文件计数」时单文件全程停在同一个值。
    units = sum(unit_count(p) for p in files) if files else 1
    PROGRESS.begin(units)

    rows = []
    errors = []
    done_units = 0
    for path in files:
        fname = os.path.basename(path)
        PROGRESS.within(done_units, 0.0, "读取文件", fname, force=True)

        def on_page(k, n, _base=done_units, _name=fname):
            # 读取阶段占单元内部 0~0.10
            PROGRESS.within(_base, 0.10 * (k / max(n, 1)), "读取页面 %d/%d" % (k, n), _name)

        try:
            images = read_images(path, on_page)
            for page_index, img in enumerate(images):
                unit = done_units + page_index

                def tick(done, total, _unit=unit, _name=fname):
                    if total <= 0:
                        sub, label = 0.25, "未检出文字"
                    elif done <= 0:
                        sub, label = 0.25, "定位文字 %d 处" % total
                    else:
                        sub = 0.25 + 0.70 * done / total
                        label = "识别 %d/%d" % (done, total)
                    PROGRESS.within(_unit, sub, label, _name)

                lines = ocr_image(img, tick)
                subs = _split_lines(lines, img.shape)
                parsed = [parse_card(sub, fname, img) for sub in subs]
                page_rows = [cand for cand in parsed if _valid_row(cand)]
                # 单本证件被左右两列误拆成两组时，有效行缺的字段（号码/生日/性别等）
                # 用整图合并解析结果回补；同页有多张有效证件时不合并，避免串号。
                if len(subs) > 1 and len(page_rows) == 1:
                    merged = parse_card([ln for sub in subs for ln in sub], fname, img)
                    sole = page_rows[0]
                    for k in ("docNo", "birth", "gender", "nationality", "docType"):
                        if not sole.get(k) and merged.get(k):
                            sole[k] = merged[k]
                rows.extend(page_rows)
                if not page_rows:
                    errors.append(f"{fname} 第{page_index + 1}页：未识别到证件姓名或号码")
                PROGRESS.within(unit, 1.0, "整理字段", fname, force=True)
            if not images:
                errors.append(f"{fname}：没有可读取的图片")
            done_units += max(1, len(images))
        except Exception as e:
            errors.append(f"{fname}：{e}")
            done_units += 1

    PROGRESS.emit(0.99, "合并重复", "", force=True)
    rows = _dedup_rows(rows)
    PROGRESS.emit(1.0, "完成", "", force=True)
    emit({"t": "rows", "rows": rows})
    emit({"t": "done", "status": "ok" if rows else "fail",
          "message": "；".join(errors) if errors else ("" if rows else "未识别到有效证件信息")})


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        emit({"t": "done", "status": "fail", "message": str(e)})
        sys.exit(2)
