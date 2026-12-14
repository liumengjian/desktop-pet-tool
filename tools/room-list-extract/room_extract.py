# -*- coding: utf-8 -*-
"""
通用分房表客人信息提取器（零第三方依赖，可独立运行）。

设计目标
--------
无论文件由 Word / WPS / 网页导出 / 扫描件还是其它途径生成，都尽量把客人信息
结构化提取出来；遇到不规范、加密、扫描件时给出明确原因，而不是笼统报错。

判型原则
--------
先读文件头（magic bytes）判断真实格式，扩展名仅作兜底，避免「假 doc / 假 pdf」
被错误的解析器打开。

支持的输入
----------
- OOXML（.docx，本质 ZIP）
- 旧版 OLE 复合文档（.doc）
- 伪装成 .doc 的 HTML / UTF-16 网页（本次 1213 分房表即此类）
- RTF
- 标准 PDF（.pdf，PyMuPDF/fitz 可用时）
- 纯文本 / Markdown / 制表符表格

输出（JSON）
------------
{
  "file": 文件名,
  "kind": 判型后的真实格式,
  "encoding": 解码编码（仅文本/HTML 类）,
  "encrypted": 是否加密,
  "scanned": 是否判定为扫描件（无文字层）,
  "fallback": 实际走的兜底路径,
  "headers": 表头数组,
  "rows": 二维字符串数组（合并单元格已向下/向右补全）,
  "guests": 结构化客人数组（字段按各表列位归并，缺失为空串）,
  "notes": 提取过程中的提示/降级说明,
  "errors": 致命错误信息数组
}

用法
----
    python room_extract.py --src <文件> [--json out.json] [--csv out.csv]
    也可作为模块导入：from room_extract import extract_file
"""

import argparse
import csv
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from collections import OrderedDict

# ============================================================================
# 1. 文件头判型
# ============================================================================

OLE_MAGIC = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"
ZIP_MAGIC = b"PK\x03\x04"
PDF_MAGIC = b"%PDF-"
RTF_MAGIC = b"{\\rtf"


def _head(data: bytes, n: int = 16) -> bytes:
    return data[:n]


def detect_kind(data: bytes, ext: str) -> str:
    """按文件头判型，返回 ooxml / ole / pdf / rtf / html / text。"""
    head = _head(data)

    if data.startswith(OLE_MAGIC):
        return "ole"
    if data.startswith(ZIP_MAGIC):
        # ZIP 里可能是 docx / xlsx / pptx / odf，统一交给 ooxml 解包分支
        return "ooxml"
    if data.startswith(PDF_MAGIC):
        return "pdf"
    if data.startswith(RTF_MAGIC):
        return "rtf"

    # UTF-16 BOM（伪装成 doc 的网页常见）
    if data[:2] == b"\xff\xfe" or data[:2] == b"\xfe\xff":
        return "html"
    if data[:3] == b"\xef\xbb\xbf":
        return "text"

    head_text = head.lower()
    if b"<!doc" in head_text or b"<html" in head_text or b"<table" in head_text or b"<body" in head_text:
        return "html"
    if b"<w:document" in head.lower():
        return "ooxml"

    # 其余按纯文本处理（尝试多种编码解码）
    return "text"


# ============================================================================
# 2. 编码解码兜底
# ============================================================================

def decode_text(data: bytes):
    """依次尝试常见编码，返回 (文本, 编码名)。无法解码则用 latin1 兜底。"""
    for enc in ("utf-8", "utf-16-le", "utf-16-be", "gb18030", "big5", "cp1252"):
        try:
            return data.decode(enc), enc
        except (UnicodeDecodeError, LookupError):
            continue
    return data.decode("latin1", errors="replace"), "latin1"


# ============================================================================
# 3. HTML / UTF-16 网页表格提取
# ============================================================================

_TAG_RE = re.compile(r"<[^>]+>")
_WS_RE = re.compile(r"\s+")


def _strip_html(fragment: str) -> str:
    x = _TAG_RE.sub(" ", fragment)
    for a, b in (("&nbsp;", " "), ("&amp;", "&"), ("&lt;", "<"),
                 ("&gt;", ">"), ("&quot;", '"'), ("&#39;", "'")):
        x = x.replace(a, b)
    return _WS_RE.sub(" ", x).strip()


def _parse_html_table(html: str):
    """把 HTML 里的所有 <table> 解析成二维单元格，处理 rowspan / colspan。

    返回 list[list[str]]；合并的格沿列向下、沿行向右补全。
    """
    tables = re.findall(r"<table[^>]*>(.*?)</table>", html, re.S | re.I)
    if not tables:
        # 没有表格标签：按 <br>/<p>/<div> 切成行
        lines = [_strip_html(x) for x in re.split(r"<br\s*/?>|<p[^>]*>|<div[^>]*>", html, re.I)]
        lines = [x for x in lines if x]
        return [lines] if lines else []

    out = []
    for table in tables:
        # 逐行提取单元格及其属性（rowspan / colspan）
        rows_html = re.findall(r"<tr[^>]*>(.*?)</tr>", table, re.S | re.I)
        grid = []
        pending = {}  # col_index -> (remaining_rows, value)
        for tr in rows_html:
            cell_parts = re.findall(
                r"<t[dh]([^>]*)>(.*?)</t[dh]>", tr, re.S | re.I
            )
            row = []
            col = 0
            for attrs, cell in cell_parts:
                # 先填纵向合并占用的列
                while col in pending and pending[col][0] > 0:
                    row.append(pending[col][1])
                    pending[col] = (pending[col][0] - 1, pending[col][1])
                    col += 1
                m_span = re.search(r"rowspan\s*=\s*[\"']?(\d+)", attrs)
                m_col = re.search(r"colspan\s*=\s*[\"']?(\d+)", attrs)
                rowspan = int(m_span.group(1)) if m_span else 1
                colspan = int(m_col.group(1)) if m_col else 1
                val = _strip_html(cell)
                row.append(val)
                if colspan > 1:
                    for _ in range(colspan - 1):
                        col += 1
                        row.append(val)
                if rowspan > 1:
                    pending[col] = (rowspan - 1, val)
                col += 1
            # 行尾仍有纵向合并格时向下补全
            c = 0
            while c < len(row) or any(v[0] > 0 for v in pending.values()):
                if c >= len(row) and c in pending and pending[c][0] > 0:
                    row.append(pending[c][1])
                    pending[c] = (pending[c][0] - 1, pending[c][1])
                c += 1
                if c > len(row) + 8:
                    break
            grid.append(row)
        # 补齐每行到最大列数
        width = max((len(r) for r in grid), default=0)
        for r in grid:
            r.extend([""] * (width - len(r)))
        out.extend(grid)
    return out


# ============================================================================
# 4. OOXML（docx）表格提取
# ============================================================================

_W_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"


def _local(tag: str) -> str:
    """取元素标签的本地名（去掉命名空间前缀），兼容不同命名空间写法。"""
    return tag.split("}", 1)[-1]


def _cell_text(tc) -> str:
    parts = [t.text or "" for t in tc.iter() if _local(t.tag) == "t"]
    return _WS_RE.sub(" ", "".join(parts)).strip()


def _parse_ooxml(data: bytes):
    """从 docx 字节流读取所有表格，返回 (rows, notes)。

    只取第一个主表：分房表正文通常是第一张表，包内后续的段落/名录表
    （WPS 常把重复人名另存一份）不再并入，避免重复客人记录。
    """
    notes = []
    try:
        zf = zipfile.ZipFile(io.BytesIO(data))
    except zipfile.BadZipFile as e:
        return [], [f"OOXML 不是合法 ZIP: {e}"]

    xml_name = "word/document.xml" if "word/document.xml" in zf.namelist() else None
    if xml_name is None:
        for cand in ("content.xml", "word/document2.xml"):
            if cand in zf.namelist():
                xml_name = cand
                break
    if xml_name is None:
        return [], ["OOXML 包内找不到 document.xml"]

    raw = zf.read(xml_name)
    try:
        import xml.etree.ElementTree as ET
        root = ET.fromstring(raw)
    except Exception as e:
        return [], [f"document.xml 解析失败: {e}"]

    def children(node, name):
        return [c for c in node if _local(c.tag) == name]

    body = next((c for c in root if _local(c.tag) == "body"), root)
    rows = []
    # 主表是列数最多的那张：表头/客人表通常 7~8 列，封面与名录附表多为 1 列
    all_tables = [e for e in body.iter() if _local(e.tag) == "tbl"]
    main = None
    best_cols = 0
    for tbl in all_tables:
        trs = children(tbl, "tr")
        cols = max((len(children(tr, "tc")) for tr in trs), default=0)
        if cols > best_cols:
            best_cols, main = cols, tbl
    if main is not None:
        for tr in children(main, "tr"):
            cells = [_cell_text(tc) for tc in children(tr, "tc")]
            rows.append(cells)
    if not rows:
        notes.append("OOXML 未解析到表格，仅提取段落文本")
        for p in body.iter():
            if _local(p.tag) != "p":
                continue
            txt = _cell_text(p)
            if txt:
                rows.append([txt])
    return rows, notes


# ============================================================================
# 5. PDF 表格提取（依赖随包 PyMuPDF；缺失则降级纯文本）
# ============================================================================

def _parse_pdf(data: bytes):
    """返回 (rows, notes, meta)。meta 含 encrypted / scanned。"""
    notes, meta = [], {"encrypted": False, "scanned": False}
    try:
        import fitz  # PyMuPDF
    except Exception as e:
        notes.append(f"未找到 PyMuPDF({e})，降级为原始文本提取")
        return _pdf_fallback_text(data), notes, meta

    try:
        doc = fitz.open(stream=data, filetype="pdf")
    except Exception as e:
        notes.append(f"PDF 打开失败: {e}")
        return [], notes, meta

    if doc.is_encrypted:
        meta["encrypted"] = True
        # 无密码直接返回，交给上层提示
        if doc.needs_pass:
            notes.append("PDF 已加密且需要密码，无法提取文字")
            return [], notes, meta

    rows = []
    total_text = 0
    for page in doc:
        tabs = page.find_tables()
        if tabs.tables:
            for t in tabs.tables:
                for r in t.extract():
                    rows.append([(c or "").replace("\n", " ").strip() for c in r])
        else:
            text = page.get_text()
            total_text += len(text.strip())
            for line in text.splitlines():
                line = line.strip()
                if line:
                    rows.append([line])

    has_images = any(page.get_images() for page in doc)
    if total_text == 0 and not rows and has_images:
        meta["scanned"] = True
        notes.append("PDF 为扫描图片、无文字层，需要 OCR（当前链路未内置 OCR）")
    doc.close()
    return rows, notes, meta


def _pdf_fallback_text(data: bytes):
    """无 fitz 时的极简兜底：去掉内容流运算符，尽量保留可见文本。"""
    text = data.decode("latin1", errors="replace")
    # 抽取括号内 Tj/TJ 文本，粗略清理
    chunks = re.findall(r"\((?:[^()\\]|\\.)*\)", text)
    rows = []
    for ch in chunks:
        s = ch[1:-1].replace("\\(", "(").replace("\\)", ")").strip()
        if s:
            rows.append([s])
    return rows


# ============================================================================
# 6. RTF 极简提取（去控制字，保留段落/单元格分隔）
# ============================================================================

# ============================================================================
# 5b. 旧版 OLE .doc：先 headless 转临时 docx，再走 OOXML 解析
# ============================================================================

# 工程内 LibreOffice 运行时可能的位置（相对本脚本 / 随包目录 / 工程数据目录）。
# 运行时由主工程 word_runtime 按需解压到 <data>/word-runtime/<tag>/runtime。
def _candidate_soffice():
    """按优先级查找 soffice 可执行文件；找不到返回 None。"""
    here = os.path.dirname(os.path.abspath(__file__))
    repo = os.path.abspath(os.path.join(here, "..", ".."))
    probes = [
        # 主工程安装数据根：exe 同级 data/word-runtime/<tag>/runtime
        os.path.join(repo, "data", "word-runtime"),
        os.path.join(repo, "src-tauri", "binaries", "word-runtime"),
        # 本机开发预览：.preview/word-runtime/admin/program（MSI 管理映像）
        os.path.join(repo, ".preview", "word-runtime", "admin"),
    ]
    app_data = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA")
    if app_data:
        probes.append(os.path.join(app_data, "com.desktop-pet-tool.float", "data", "word-runtime"))
    # 系统已安装的 LibreOffice
    probes += [
        r"C:\Program Files\LibreOffice\program",
        r"C:\Program Files (x86)\LibreOffice\program",
    ]
    for base in probes:
        if not base:
            continue
        base = os.path.abspath(base)
        if not os.path.isdir(base):
            continue
        # 常见嵌套层级先直接试 program 子目录，避免整树遍历
        direct = os.path.join(base, "program")
        if os.path.isdir(direct):
            for name in ("soffice.com", "soffice.exe", "soffice.bin"):
                cand = os.path.join(direct, name)
                if os.path.isfile(cand):
                    return cand
        for root, _dirs, files in os.walk(base):
            for name in ("soffice.com", "soffice.exe", "soffice.bin"):
                if name in files:
                    return os.path.join(root, name)
    # PATH 兜底
    found = shutil.which("soffice") or shutil.which("soffice.com")
    return found


def _ole_to_docx(src_path: str):
    """用 LibreOffice 把旧版 .doc 转成临时 docx，返回 (docx_path, notes)。

    转换产物落在独立临时目录，结束后由调用方清理；引擎不可用或转换失败时
    抛出带原因的异常。
    """
    soffice = _candidate_soffice()
    if not soffice:
        raise RuntimeError(
            "未找到文档转换引擎（LibreOffice 运行时），无法把旧版 .doc 转为 .docx；"
            "请经 Word/WPS 另存为 .docx 后再提取"
        )

    work = tempfile.mkdtemp(prefix="dpt-room-docx-")
    profile = os.path.join(work, "profile")
    out = os.path.join(work, "output")
    os.makedirs(profile, exist_ok=True)
    os.makedirs(out, exist_ok=True)

    cmd = [
        soffice,
        f"-env:UserInstallation=file://{profile}",
        "--headless", "--nologo", "--nodefault", "--nofirststartwizard",
        "--norestore", "--convert-to", "docx:MS Word 2007 XML",
        "--outdir", out, src_path,
    ]
    try:
        proc = subprocess.run(
            cmd, capture_output=True, text=True, timeout=300,
            stdin=subprocess.DEVNULL,
        )
    except subprocess.TimeoutExpired:
        raise RuntimeError("旧版 .doc 转换超过 5 分钟，已终止")
    except OSError as e:
        raise RuntimeError(f"启动文档转换引擎失败: {e}")

    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "").strip()
        raise RuntimeError(f"文档转换引擎失败: {detail[:300]}")

    produced = None
    for fn in os.listdir(out):
        if fn.lower().endswith(".docx"):
            produced = os.path.join(out, fn)
            break
    if not produced or not os.path.isfile(produced):
        raise RuntimeError("转换引擎未生成 docx 产物")
    return produced, work


def _parse_rtf(data: bytes):
    text = data.decode("latin1", errors="replace")
    out = []
    line = []
    i = 0
    depth = 0
    skip = 0
    while i < len(text):
        ch = text[i]
        if ch == "{":
            depth += 1
            i += 1
            continue
        if ch == "}":
            depth -= 1
            i += 1
            continue
        if ch == "\\":
            m = re.match(r"\\([a-zA-Z]+)(-?\d+)? ?", text[i:])
            if m:
                word, num = m.group(1), m.group(2)
                if word in ("par", "line", "row"):
                    if line:
                        out.append([" ".join(line)])
                        line = []
                elif word in ("tab", "cell"):
                    line.append(" ")
                elif word in ("fonttbl", "colortbl", "stylesheet", "pict", "object", "info"):
                    skip += 1
                i += m.end()
                continue
            i += 1
            continue
        if ch in "\r\n":
            if line:
                out.append([" ".join(line)])
                line = []
        else:
            line.append(ch)
        i += 1
    if line:
        out.append([" ".join(line)])
    return out


# ============================================================================
# 7. 字段规范化与客人归并
# ============================================================================

# 证件号规则
ID_RE = re.compile(r"[A-Z]\d{9}")          # 身份证 / 台胞证类型：字母+9
PASS_RE = re.compile(r"\d{9}")             # 护照号：9 位
TAIBAO_RE = re.compile(r"\d{8}")           # 台胞证号：8 位 + 可能签注码
DATE_RE = re.compile(r"\d{4}[/\-.年]\d{1,2}[/\-.月]\d{1,2}")
# 护照号/台胞号与效期年份连写：证号紧跟 4 位年份（如 352503488 2029/06/24、
# 02797112 2029/04/14）。用「年份+月/日」锚点把日期整体剥出，剩下的才是证号，
# 避免按定长截取把年份首字吃进证号。
PASS_DATE_RE = re.compile(r"\d{4}[/\-.年]\d{1,2}[/\-.月]\d{1,2}")


def _norm_no(no: str) -> str:
    """编号标准化：去前后空白，数字补零到 3 位；非数字原样返回。"""
    no = (no or "").strip()
    if re.fullmatch(r"\d+", no):
        return str(int(no)).zfill(3)
    return no


def _split_birth_id(cell: str):
    """「生日 + 身份证号」混排格 → (生日, 身份证号)。

    身份证号形如 F222873809；生日形如 1974/06/17；括号内年龄并入备注由上层处理。
    返回顺序固定为 (生日, 身份证号)，与函数名一致。
    """
    cell = (cell or "").strip()
    if not cell:
        return "", ""
    m = ID_RE.search(cell)
    id_no = m.group(0) if m else ""
    birth = DATE_RE.search(cell)
    birth = birth.group(0) if birth else ""
    return birth, id_no


def _split_taibao(cell: str):
    """台胞证格 → (8 位证号, 签注码+效期)。

    三种写法：
      - 证号 + 签注码 + 日期：06766931 02 2029.11.12（证号 8 位，后跟两位签注码）
      - 证号与效期连写：02797112 2029/04/14（8 位证号紧跟 4 位年份）
      - 纯证号
    """
    cell = (cell or "").strip()
    if not cell:
        return "", ""
    # 先按「证号 + 两位签注码 + 日期」定位，避免签注码被并进证号
    m = re.match(r"^(\d{8})\s+(\d{2})\b", cell)
    if m:
        return m.group(1), cell[m.end(1):].strip()
    # 连写：先把日期整体剥出，前面数字即证号
    dm = PASS_DATE_RE.search(cell)
    if dm:
        no = cell[:dm.start()].strip()
        rest = cell[dm.start():].strip()
        if re.fullmatch(r"\d{8}", no):
            return no, rest
    m = TAIBAO_RE.search(cell)
    if not m:
        return cell, ""
    no = m.group(0)
    rest = cell[m.end():].strip()
    return no, rest


def split_identity(cell: str):
    """从混排格里拆出 (号码, 日期/备注)。按规则优先匹配。

    证件号后可能紧跟效期日期（连写，如 352503488 2029/06/24）；
    先用日期锚点把日期整体剥出，剩余数字按护照号长度归位。
    """
    cell = (cell or "").strip()
    if not cell:
        return "", ""
    m = ID_RE.search(cell)
    if m:
        return m.group(0), cell[m.end():].strip()
    dm = PASS_DATE_RE.search(cell)
    if dm:
        no = cell[:dm.start()].strip()
        rest = cell[dm.start():].strip()
        if re.fullmatch(r"\d{9}", no):
            return no, rest
        if re.fullmatch(r"\d{8}", no):
            return no, rest
    m = PASS_RE.search(cell)
    if m:
        return m.group(0), cell[m.end():].strip()
    return cell, ""


def looks_like_guest_row(row: list) -> bool:
    """粗判一行是否为客人数据行：含编号、姓名或任一证件号。"""
    joined = " ".join(c for c in row if c)
    if not joined:
        return False
    if ID_RE.search(joined) or PASS_RE.search(joined) or TAIBAO_RE.search(joined):
        return True
    # 编号 + 非空姓名
    for c in row:
        if re.fullmatch(r"\d{1,3}", c.strip()):
            return True
    return False


# 表头里的典型关键字（任一命中即视为表头行）
_HEADER_KEYWORDS = (
    "room no", "no.", "name", "english", "chinese", "passport", "pp no", "birth",
    "id no", "taibao", "台胞", "備註", "备注", "remark", "issue", "效期", "證",
    "房號", "房号", "編號", "编号", "姓名", "出生", "護照", "护照", "身份",
)


def _header_score(row: list) -> int:
    """表头得分：先按「命中关键字的单元格数」比，并列时再按命中关键字总数。

    标题行（如 ROOMING LIST FOR GOLF TOUR）会把多个英文关键字塞进同一格，
    若只按关键字计数会压过真正逐列排版的表头，因此以单元格数为主键。
    """
    hits = [c for c in row if any(k in c.lower() for k in _HEADER_KEYWORDS)]
    cells = len(hits)
    kws = sum(1 for c in hits for k in _HEADER_KEYWORDS if k in c.lower())
    return cells * 1000 + kws


def normalize_rows(rows: list):
    """清理空白单元格、标准化编号、去纯表头重复行。返回干净二维表。"""
    cleaned = []
    for row in rows:
        cells = [_WS_RE.sub(" ", (c or "").strip()) for c in row]
        if any(cells):
            cleaned.append(cells)
    # 统一列宽
    width = max((len(r) for r in cleaned), default=0)
    for r in cleaned:
        r.extend([""] * (width - len(r)))
    return cleaned


# 表头关键字 → 标准字段
HEADER_ALIASES = OrderedDict([
    ("room", ["room", "房號", "房号", "房间", "房"]),
    ("no", ["編 號", "编号", "編號", "序号", "序號", "#", "no"]),
    ("name", ["中文姓名", "姓名", "name", "客人", "姓名/英文名", "旅客", "中文姓名 / 性別"]),
    ("english", ["英 文 姓 名", "英文姓名", "英文名", "english", "英文名/拼音", "en name", "英文姓名 中文姓名", "英文姓名 中文姓名 / 性別", "英 文 姓 名 中文姓名"]),
    ("birth_id", ["出生年月日", "出生日期", "生日", "出生", "birth", "出生/身份证", "出生/身份", "id. no", "id no", "身份證字號 / 出生日期", "身份证字號 / 出生日期"]),
    ("id_no", ["身份证", "证件号", "身份證", "id"]),
    ("passport", ["pp no", "passport", "护照", "护照号", "護照", "護照號碼", "passport no", "護 照 號 碼", "護照號"]),
    ("taibao", ["台胞證", "台胞证", "台胞", "通行证", "签注", "台 胞 證 號"]),
    ("remark", ["備註", "备注", "remark", "备注/说明", "note", "t/l", "领队"]),
    ("date", ["issue", "issue/expire", "签发", "效期", "有效期", "有效日期"]),
])


# 字段匹配优先级：证件/业务列先占列，通用日期/备注列最后，避免宽泛别名（日期/id/no）
# 抢了护照、台胞等证件列。
_FIELD_PRIORITY = ["room", "no", "name", "english", "birth_id", "id_no",
                   "passport", "taibao", "remark", "date"]


def match_header(headers: list) -> dict:
    """把各列表头映射到标准字段名，返回 {field: col_index}。

    一列只归属一个字段；按优先级从左到右匹配，宽泛词（id/no/name）
    不会覆盖已经命中的姓名/英文名列。
    """
    mapping = {}
    used = set()
    # 别名可能带全角/半角空格（如「房 號」「台 胞 證 號」），归一后再做包含匹配。
    low = [re.sub(r"\s+", "", h.lower()) for h in headers]
    aliases = {f: [re.sub(r"\s+", "", a) for a in HEADER_ALIASES[f]]
               for f in HEADER_ALIASES}
    for field in _FIELD_PRIORITY:
        for idx, h in enumerate(low):
            if idx in used:
                continue
            if any(a in h for a in aliases[field]):
                mapping[field] = idx
                used.add(idx)
                break
    return mapping


def _split_name(cell: str):
    """把「中文名 + 英文名」混排格拆成 (中文, 英文)。

    英文以 MR./MS./MRS. 开头；中文取称谓之后的汉字片段。
    若整格只有拉丁字母，视为英文名；只有汉字则视为中文名。
    """
    cell = (cell or "").strip()
    if not cell:
        return "", ""
    m = re.search(r"(MR\.?|MS\.?|MRS\.?)\s*[\s\S]*$", cell, re.I)
    if m:
        head = cell[:m.start()].strip()
        en_full = m.group(0).strip()
        # 英文段尾部粘连的中文片段（含其间空格）整体裁到中文名
        cn_tail = re.search(r"[\u4e00-\u9fff·()（）].*$", en_full)
        if cn_tail:
            en = en_full[:cn_tail.start()].strip()
            cn = " ".join([head, cn_tail.group(0).strip()]).strip()
        else:
            en, cn = en_full, head
        cn = " ".join(re.findall(r"[\u4e00-\u9fff·()（）]+", cn))
        return cn, en
    # 无称谓：按是否含汉字区分中/英文
    if re.search(r"[\u4e00-\u9fff]", cell):
        return cell, ""
    return "", cell


def build_guests(rows: list):
    """从干净二维表归并客人记录。先识别表头定位列，识别不了则按内容兜底。"""
    guests = []
    if not rows:
        return guests, []

    # 找表头行：在整张表里取含表头关键字最多的一行（表头可能在第 6 行前后）
    header_idx = 0
    best = -1
    for i, row in enumerate(rows):
        score = _header_score(row)
        if score > best:
            best, header_idx = score, i
    headers = rows[header_idx]
    mapping = match_header(headers)

    # 表头未命中时，按常见列顺序兜底：
    # 顺序 A：房号 / 编号 / 姓名 / 英文名 / 生日·身份证 / 护照·效期 / 台胞·效期 / 备注
    # 顺序 B（PDF 常见）：备注 / 编号 / 中文名 / 英文名 / 生日·身份证 / 护照·效期 / 台胞·效期
    fallback = {}
    width = max(len(r) for r in rows)
    if width >= 7 and not mapping:
        head_join = " ".join(headers).lower()
        if any(k in head_join for k in ("備註", "备注", "remark", "備 註")):
            fallback = {"remark": 0, "no": 1, "name": 2, "english": 3,
                        "birth_id": 4, "id_no": 5, "passport": 6, "taibao": 7}
        else:
            fallback = {"room": 0, "no": 1, "name": 2, "english": 3,
                        "birth_id": 4, "id_no": 5, "passport": 6, "taibao": 7}
    col_of = lambda f: mapping.get(f, fallback.get(f, -1))

    def cell(row, field):
        c = col_of(field)
        return row[c].strip() if 0 <= c < len(row) else ""

    for row in rows[header_idx + 1:]:
        if not looks_like_guest_row(row):
            continue
        room = cell(row, "room")
        no = _norm_no(cell(row, "no"))
        name_cell = cell(row, "name")
        english = cell(row, "english")
        cn, en = _split_name(name_cell)
        if english and not en:
            en = english
        elif cn and not english:
            english = en
        birth_cell = cell(row, "birth_id")
        passport_cell = cell(row, "passport")
        taibao_cell = cell(row, "taibao")
        # 生日/证件号同格：先拆日期，剩余字母+9 位作为身份证号
        birth, id_no = _split_birth_id(birth_cell)
        passport, p_exp = split_identity(passport_cell)
        taibao, t_exp = _split_taibao(taibao_cell)
        # 证件号可能被填错格：台胞格应是 8 位台胞号，护照格应是 9 位护照号；
        # 若台胞格吃到 9 位护照号、护照格反而是 8 位，按长度归位换回。
        if re.fullmatch(r"\d{9}", taibao) and re.fullmatch(r"\d{8}", passport):
            taibao, passport = passport, taibao
        # 老模板把「英文名 中文姓名 性别 年龄 身份证号 生日」挤在同一格（1127 型）：
        # 表头只归到姓名列时，从这一格里把身份证号/生日/性别/年龄兜底捞回来。
        if not id_no or not birth:
            merged = " ".join(x for x in (name_cell, english) if x)
            mbirth, mid = _split_birth_id(merged)
            id_no = id_no or mid
            birth = birth or mbirth
        remark = cell(row, "remark")
        if p_exp:
            remark = (remark + " " + p_exp).strip()
        if t_exp:
            remark = (remark + " " + t_exp).strip()
        # 备注格内若还残留一个 9 位护照号（1127 型护照号单独占一列的情形），
        # 先摘出，避免和护照格判重时互相覆盖。
        if not passport:
            rm = PASS_RE.search(remark)
            if rm:
                passport = rm.group(0)
                remark = (remark[:rm.start()] + remark[rm.end():]).strip()
        # 若护照格与台胞格是同一个 8 位台胞号、9 位护照号仍在备注格残留，摘出归位。
        elif re.fullmatch(r"\d{8}", taibao) and re.fullmatch(r"\d{8}", passport):
            rm = PASS_RE.search(remark)
            if rm:
                passport = rm.group(0)
                remark = (remark[:rm.start()] + remark[rm.end():]).strip()
        guest = {
            "room": room,
            "no": no,
            "name": cn or en,
            "english": en,
            "birth_id": birth,
            "id_no": id_no,
            "passport": passport,
            "taibao": taibao,
            "remark": remark,
        }
        # 证件混排兜底：身份证号缺失时从护照/台胞格里再取一次
        if not guest["id_no"]:
            for f in ("passport", "taibao"):
                n, extra = split_identity(guest[f])
                if n and not guest["id_no"]:
                    guest["id_no"] = n
                    if extra:
                        guest["remark"] = (guest["remark"] + " " + extra).strip()
        guests.append(guest)
    return guests, headers


# ============================================================================
# 8. 统一入口
# ============================================================================

def extract_file(path: str) -> dict:
    """解析单个文件，返回结果字典（结构见模块说明）。"""
    result = {
        "file": os.path.basename(path),
        "kind": "unknown",
        "encoding": "",
        "encrypted": False,
        "scanned": False,
        "fallback": "",
        "headers": [],
        "rows": [],
        "guests": [],
        "notes": [],
        "errors": [],
    }

    try:
        data = open(path, "rb").read()
    except Exception as e:
        result["errors"].append(f"读取失败: {e}")
        return result

    if not data:
        result["errors"].append("文件为空")
        return result

    ext = os.path.splitext(path)[1].lower().lstrip(".")
    kind = detect_kind(data, ext)
    result["kind"] = kind

    rows = []
    try:
        if kind == "ooxml":
            rows, notes = _parse_ooxml(data)
            result["notes"].extend(notes)
            result["fallback"] = "ooxml-zip"
        elif kind == "ole":
            # 真正的旧版 .doc：先调 LibreOffice 运行时转临时 docx，再走 OOXML 解析；
            # 引擎不可用或转换失败时给出明确原因，避免按 OLE 硬解报错。
            work = None
            try:
                docx_path, work = _ole_to_docx(path)
                with open(docx_path, "rb") as f:
                    docx_data = f.read()
                rows, notes = _parse_ooxml(docx_data)
                result["notes"].extend(notes)
                result["fallback"] = "ole->docx"
            except RuntimeError as e:
                result["errors"].append(str(e))
                result["fallback"] = "ole-unsupported"
            finally:
                if work and os.path.isdir(work):
                    shutil.rmtree(work, ignore_errors=True)
        elif kind == "html":
            text, enc = decode_text(data)
            result["encoding"] = enc
            rows = _parse_html_table(text)
            result["fallback"] = "html-decode-" + enc
        elif kind == "rtf":
            rows = _parse_rtf(data)
            result["fallback"] = "rtf"
        elif kind == "pdf":
            rows, notes, meta = _parse_pdf(data)
            result["notes"].extend(notes)
            result["encrypted"] = meta["encrypted"]
            result["scanned"] = meta["scanned"]
            result["fallback"] = "pymupdf" if not notes else "pdf-fallback"
        else:
            text, enc = decode_text(data)
            result["encoding"] = enc
            # 纯文本：按制表符/多空格切列
            for line in text.splitlines():
                if line.strip():
                    parts = re.split(r"\t+| {2,}", line.strip())
                    rows.append(parts)
            result["fallback"] = "text-" + enc
    except Exception as e:
        result["errors"].append(f"解析异常: {type(e).__name__}: {e}")
        return result

    rows = normalize_rows(rows)
    result["rows"] = rows
    guests, headers = build_guests(rows)
    result["guests"] = guests
    result["headers"] = headers

    if not guests and not result["errors"]:
        result["notes"].append("未识别到客人记录行，原始表格见 rows")
    return result


# ============================================================================
# 9. CLI 输出
# ============================================================================

GUEST_FIELDS = ["room", "no", "name", "english", "birth_id", "id_no", "passport", "taibao", "remark"]


def _write_csv(guests, csv_path: str):
    with open(csv_path, "w", newline="", encoding="utf-8-sig") as f:
        w = csv.writer(f)
        w.writerow(["房号", "编号", "姓名", "英文名", "生日/身份证", "证件号", "护照号", "台胞证", "备注"])
        for g in guests:
            w.writerow([g[k] for k in GUEST_FIELDS])


def main(argv=None):
    ap = argparse.ArgumentParser(description="通用分房表客人信息提取器")
    ap.add_argument("--src", required=True, help="输入文件路径")
    ap.add_argument("--json", help="结果 JSON 输出路径")
    ap.add_argument("--csv", help="客人表 CSV 输出路径")
    args = ap.parse_args(argv)

    result = extract_file(args.src)
    payload = json.dumps(result, ensure_ascii=False, indent=2)

    if args.json:
        with open(args.json, "w", encoding="utf-8") as f:
            f.write(payload)
    else:
        print(payload)

    if args.csv:
        _write_csv(result["guests"], args.csv)

    # 退出码：有致命错误返回 1；加密/扫描件返回 2；成功 0
    if result["errors"]:
        return 1
    if result["encrypted"] or result["scanned"]:
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
