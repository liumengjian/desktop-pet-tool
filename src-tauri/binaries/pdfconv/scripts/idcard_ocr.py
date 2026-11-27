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


# ---- 模型 -----------------------------------------------------------------
DET_IMG_H = 960
REC_IMG_H = 48
REC_MAX_W = 320
DET_THRESH = 0.3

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
        _DICT = [line.strip() for line in f if line.strip()]


def _session(model_path):
    ort = _import_ort()
    opts = ort.SessionOptions()
    opts.intra_op_num_threads = 2
    opts.inter_op_num_threads = 1
    opts.log_severity_level = 3
    return ort.InferenceSession(
        model_path, sess_options=opts, providers=["CPUExecutionProvider"]
    )


def _det_preprocess(img):
    h, w = img.shape[:2]
    scale = min(1.0, DET_IMG_H / max(h, w))
    nh, nw = max(32, round(h * scale / 32) * 32), max(32, round(w * scale / 32) * 32)
    resized = cv2.resize(img, (nw, nh))
    arr = resized.astype(np.float32) / 255.0
    mean = np.array([0.485, 0.456, 0.406], dtype=np.float32)
    std = np.array([0.229, 0.224, 0.225], dtype=np.float32)
    arr = (arr - mean) / std
    arr = arr.transpose(2, 0, 1)[None, ...]
    return arr, (h, w, nh, nw)


def _det_boxes(img):
    global _det_session
    if _det_session is None:
        _det_session = _session(DET_PATH)
    arr, (h, w, nh, nw) = _det_preprocess(img)
    inp = _det_session.get_inputs()[0].name
    out = _det_session.run(None, {inp: arr})[0]
    prob = out[0, 0]
    prob = cv2.resize(prob, (w, h))
    binary = (prob > DET_THRESH).astype(np.uint8) * 255
    contours, _ = cv2.findContours(binary, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
    boxes = []
    for c in contours:
        area = cv2.contourArea(c)
        if area < 12:
            continue
        rect = cv2.minAreaRect(c)
        bw, bh = rect[1]
        if min(bw, bh) < 6:
            continue
        # DB output marks the inner text region; expand before recognition.
        distance = area * 1.5 / max(cv2.arcLength(c, True), 1)
        rect = (rect[0], (bw + 2 * distance, bh + 2 * distance), rect[2])
        box = cv2.boxPoints(rect)
        box = np.intp(box)
        boxes.append(box)
    # 从上到下、从左到右排序
    boxes.sort(key=lambda b: (int(b[:, 1].mean() // 10), int(b[:, 0].mean())))
    return boxes


def _rec_crop(img, box):
    h, w = img.shape[:2]
    box = np.clip(box, 0, [w - 1, h - 1])
    xs, ys = box[:, 0], box[:, 1]
    x1, x2, y1, y2 = xs.min(), xs.max(), ys.min(), ys.max()
    x1, y1 = max(0, x1), max(0, y1)
    x2, y2 = min(w - 1, x2), min(h - 1, y2)
    if x2 - x1 < 4 or y2 - y1 < 4:
        return None
    points = box.astype(np.float32)
    sums, diffs = points.sum(axis=1), np.diff(points, axis=1).ravel()
    ordered = np.array([points[sums.argmin()], points[diffs.argmin()],
                        points[sums.argmax()], points[diffs.argmax()]], dtype=np.float32)
    width = max(4, round(max(np.linalg.norm(ordered[1]-ordered[0]), np.linalg.norm(ordered[2]-ordered[3]))))
    height = max(4, round(max(np.linalg.norm(ordered[3]-ordered[0]), np.linalg.norm(ordered[2]-ordered[1]))))
    target = np.float32([[0,0],[width-1,0],[width-1,height-1],[0,height-1]])
    crop = cv2.warpPerspective(img, cv2.getPerspectiveTransform(ordered, target), (width,height))
    return cv2.rotate(crop, cv2.ROTATE_90_CLOCKWISE) if height > width * 1.5 else crop


def _rec_text(crop):
    global _rec_session
    if _rec_session is None:
        _rec_session = _session(REC_PATH)
    ch, cw = crop.shape[:2]
    nw = max(8, round(cw * REC_IMG_H / max(ch, 1)))
    resized = cv2.resize(crop, (nw, REC_IMG_H))
    arr = resized.astype(np.float32) / 255.0
    arr = (arr - 0.5) / 0.5
    # Dynamic width preserves long passport MRZ lines.
    shape = _rec_session.get_inputs()[0].shape
    if isinstance(shape[3], int):
        arr = cv2.resize(arr, (shape[3], REC_IMG_H))
    arr = arr.transpose(2, 0, 1)[None, ...]
    inp = _rec_session.get_inputs()[0].name
    out = _rec_session.run(None, {inp: arr})[0]
    # CTC 解码
    idx = out[0].argmax(axis=1)
    chars = []
    prev = -1
    for i in idx:
        if i != prev and i != 0 and i - 1 < len(_DICT):
            chars.append(_DICT[i - 1])
        prev = i
    return "".join(chars).strip()


def ocr_image(img):
    """返回 [(text, box), ...]。"""
    if img is None or img.size == 0:
        return []
    if img.ndim == 2:
        img = cv2.cvtColor(img, cv2.COLOR_GRAY2BGR)
    boxes = _det_boxes(img)
    lines = []
    for box in boxes:
        crop = _rec_crop(img, box)
        if crop is None:
            continue
        text = _rec_text(crop)
        if text:
            lines.append((text, box))
    return lines


# ---- 文档读取 -------------------------------------------------------------
def read_images(path):
    """把一个输入文件展开成若干张 BGR 图。"""
    ext = os.path.splitext(path)[1].lower().lstrip(".")
    images = []
    if ext in ("png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "gif"):
        data = np.fromfile(path, dtype=np.uint8)
        img = cv2.imdecode(data, cv2.IMREAD_COLOR)
        if img is not None:
            images.append(img)
    elif ext == "pdf":
        import fitz  # noqa: E402
        doc = fitz.open(path)
        for page in doc:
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
        doc.close()
    elif ext == "docx":
        with zipfile.ZipFile(path) as z:
            for name in z.namelist():
                if name.startswith("word/media/"):
                    data = z.read(name)
                    arr = np.frombuffer(data, dtype=np.uint8)
                    img = cv2.imdecode(arr, cv2.IMREAD_COLOR)
                    if img is not None:
                        images.append(img)
    return images


# ---- 字段解析 -------------------------------------------------------------
ID_RE = re.compile(r"\b\d{17}[\dXx]\b")
PASSPORT_RE = re.compile(r"\b[A-Za-z]\d{8}\b|\b\d{9}\b")
HK_MC_RE = re.compile(r"\b[CHMWchmw]\d{7,8}\b")
TW_BAO_RE = re.compile(r"\b\d{8}\b")
RETURN_RE = re.compile(r"\b[HMhm]\d{8,10}\b")
OFFICER_RE = re.compile(r"军字第\s*([0-9A-Za-z]+)\s*号")
DATE_RE = re.compile(
    r"(\d{4})\s*[年/\-]\s*(\d{1,2})\s*[月/\-]\s*(\d{1,2})\s*日?"
)
CN_NAME_RE = re.compile(r"[\u4e00-\u9fa5]{2,4}")


def _norm(s):
    return re.sub(r"\s+", "", s or "")


def _find_label_value(lines, label):
    for text, _ in lines:
        n = _norm(text)
        if label in n:
            val = n.split(label, 1)[1].lstrip("：: ")
            if val:
                return val
    return ""


def _parse_birth(texts):
    for t in texts:
        m = DATE_RE.search(t)
        if m:
            y, mo, d = m.group(1), int(m.group(2)), int(m.group(3))
            return f"{y}-{mo:02d}-{d:02d}"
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

    # 护照
    if "护照" in flat or "Passport" in flat or "Passeport" in flat or "国籍" in flat:
        m = PASSPORT_RE.search(flat)
        return "护照", m.group(0) if m else ""

    # 兜底：仍有 18 位号码按身份证
    if id_no:
        return "身份证", id_no
    return "", ""


COUNTRIES = {"MYS": "马来西亚", "MALAYSIA": "马来西亚", "CHN": "中国",
             "CHINA": "中国", "SGP": "新加坡", "SINGAPORE": "新加坡",
             "USA": "美国", "GBR": "英国", "IND": "印度", "IDN": "印度尼西亚",
             "THA": "泰国", "PHL": "菲律宾", "JPN": "日本", "KOR": "韩国"}


def passport_fields(lines):
    from datetime import date
    texts = [t.upper().strip() for t, _ in lines]
    result = {}
    # ICAO TD3: keep line boundaries; compacting all text destroys number boundaries.
    mrz = [re.sub(r"[^A-Z0-9<]", "", t) for t in texts]
    first = next((t for t in mrz if t.startswith("P<") and len(t) >= 20), "")
    second = next((t for t in mrz if len(t) >= 40 and re.match(r"[A-Z0-9<]{9}[0-9][A-Z<]{3}[0-9]{6}", t)), "")
    if first:
        result["name"] = " ".join(first[5:].replace("<", " ").split())
        result["docType"] = "护照"
    if second:
        result.update(docType="护照", docNo=second[:9].replace("<", ""),
                      nationality=COUNTRIES.get(second[10:13], second[10:13]))
        dob = second[13:19]
        year = 2000 + int(dob[:2])
        if year > date.today().year:
            year -= 100
        try:
            result["birth"] = date(year, int(dob[2:4]), int(dob[4:6])).isoformat()
        except ValueError:
            pass
        result["gender"] = {"M": "男", "F": "女"}.get(second[20:21], "")
    passport = first or any("PASSPORT" in t or "PASSEPORT" in t for t in texts)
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
        result["name"] = below(r"(?:NAMA\s*/\s*)?NAME")
    if not result.get("docNo"):
        for t in texts:
            match = re.search(r"(?<![A-Z0-9])[A-Z][0-9]{8}(?![0-9])", t)
            if match:
                result["docNo"] = match[0]
                break
    if not result.get("nationality"):
        value = below(r"NATIONALI?TY")
        result["nationality"] = COUNTRIES.get(value, value)
    if not result.get("birth"):
        value = below(r"DATE\s*OF\s*BIRTH")
        match = re.search(r"(\d{1,2})\s*([A-Z]{3})\s*(\d{4})", value)
        if match:
            try:
                month = ["JAN","FEB","MAR","APR","MAY","JUN","JUL","AUG","SEP","OCT","NOV","DEC"].index(match[2])+1
                result["birth"] = date(int(match[3]), month, int(match[1])).isoformat()
            except ValueError:
                pass
    if not result.get("gender"):
        value = below(r"(?:JANTINA\s*/\s*)?SEX")
        result["gender"] = "男" if re.search(r"(?:^|[- /])M(?:$|[- /])", value) else "女" if re.search(r"(?:^|[- /])F(?:$|[- /])", value) else ""
    return result


def parse_card(lines, source):
    texts = [t for t, _ in lines]
    flat = " ".join(texts)

    doc_type, doc_no = _classify(lines, flat)

    # 姓名
    name = _find_label_value(lines, "姓名")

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
    birth = _parse_birth(texts)

    # 身份证可从号码反推生日 / 性别
    if doc_type == "身份证" and doc_no:
        if not birth and len(doc_no) >= 14:
            birth = "{}-{}-{}".format(
                doc_no[6:10], doc_no[10:12], doc_no[12:14]
            )
        if not gender and len(doc_no) >= 17:
            gender = "男" if int(doc_no[16]) % 2 == 1 else "女"

    # 国籍
    nationality = _find_label_value(lines, "国籍")
    if not nationality:
        if "CHN" in flat or "中国" in flat:
            nationality = "中国"
        elif "香港" in flat:
            nationality = "中国香港"
        elif "澳门" in flat:
            nationality = "中国澳门"
        elif "台湾" in flat:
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
    result.update({k: v for k, v in passport_fields(lines).items() if v})
    if result["docType"] == "身份证" and not result["nationality"]:
        result["nationality"] = "中国"
    return result


DET_PATH = ""
REC_PATH = ""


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

    with open(args.list, "r", encoding="utf-8") as f:
        files = json.load(f)

    rows = []
    errors = []
    total = max(1, len(files))
    for i, path in enumerate(files):
        if not os.path.isfile(path):
            continue
        fname = os.path.basename(path)
        emit({"t": "p", "pct": i / total, "label": "识别中", "name": fname})
        try:
            images = read_images(path)
            for page_index, img in enumerate(images):
                lines = ocr_image(img)
                cand = parse_card(lines, fname)
                if cand["docNo"] or cand["name"]:
                    rows.append(cand)
                else:
                    errors.append(f"{fname} 第{page_index + 1}页：未识别到证件姓名或号码")
            if not images:
                errors.append(f"{fname}：没有可读取的图片")
        except Exception as e:
            errors.append(f"{fname}：{e}")

    emit({"t": "rows", "rows": rows})
    emit({"t": "done", "status": "ok" if rows else "fail",
          "message": "；".join(errors) if errors else ("" if rows else "未识别到有效证件信息")})


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        emit({"t": "done", "status": "fail", "message": str(e)})
        sys.exit(2)
