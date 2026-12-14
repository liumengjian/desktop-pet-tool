# -*- coding: utf-8 -*-
"""
分房表提取器离线自检（零第三方依赖）。

用内存里构造的 OOXML / HTML / PDF-like 文本样例覆盖核心解析与字段归位，
不依赖外部夹具文件；也可对真实样本跑一次断言：

    python test_extract.py --check <样本1> [样本2 ...]

退出码：全部通过 0；有失败 1。
"""

import argparse
import io
import os
import sys
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import room_extract as R  # noqa: E402

FAILURES = []


def check(label: str, cond: bool, detail: str = ""):
    mark = "PASS" if cond else "FAIL"
    print(f"[{mark}] {label}" + (f"  -- {detail}" if detail else ""))
    if not cond:
        FAILURES.append(label)


# ---------------------------------------------------------------------------
# 内置样例构造
# ---------------------------------------------------------------------------

def _docx_bytes(rows):
    """用最简 OOXML 包构造一张表，rows 为二维字符串数组。"""
    def esc(s):
        return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")

    trs = []
    for row in rows:
        tcs = "".join(
            f"<w:tc><w:p><w:r><w:t>{esc(c)}</w:t></w:r></w:p></w:tc>"
            for c in row
        )
        trs.append(f"<w:tr>{tcs}</w:tr>")
    document = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        f"<w:body><w:tbl>{''.join(trs)}</w:tbl></w:body></w:document>"
    )
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        zf.writestr("word/document.xml", document)
    return buf.getvalue()


def run_in_memory(name: str, data: bytes):
    """对内存字节流跑提取，返回结果字典。"""
    kind = R.detect_kind(data, "")
    notes, meta = [], {"encrypted": False, "scanned": False}
    rows = []
    if kind == "ooxml":
        rows, notes = R._parse_ooxml(data)
    elif kind == "html":
        text, _ = R.decode_text(data)
        rows = R._parse_html_table(text)
    elif kind == "pdf":
        rows, notes, meta = R._parse_pdf(data)
    else:
        text, _ = R.decode_text(data)
        for line in text.splitlines():
            if line.strip():
                rows.append(line.split())
    rows = R.normalize_rows(rows)
    guests, headers = R.build_guests(rows)
    return {"kind": kind, "headers": headers, "guests": guests,
            "notes": notes, "rows": rows}


# ---------------------------------------------------------------------------
# 内置样例一：OOXML（顺序 A：房号/编号/姓名/英文名/生日·身份证/护照·效期/台胞·效期/备注）
# ---------------------------------------------------------------------------

def test_ooxml():
    rows = [
        ["業務", "房號", "NO", "姓名", "身分證字號生日(年齡)", "護照號碼有效日期", "台胞號碼有效日期", "備註"],
        ["", "TL", "001", "胡 尹力(領隊)MS. HU/YIN LEE", "F2228738091974/06/17(52)", "3525034882029/06/24", "027971122029/04/14", "TPE 0910951575"],
        ["", "TWN", "002", "黎 莉英MS. LI/LI YING", "Q2200369951966/07/07(60)", "3605896612032/11/08", "044641212028/11/09", ""],
    ]
    res = run_in_memory("ooxml", _docx_bytes(rows))
    g = res["guests"]
    check("ooxml 人数 = 2", len(g) == 2, f"实际 {len(g)}")
    if not g:
        return
    a, b = g[0], g[1]
    check("ooxml 编号补零", a["no"] == "001" and b["no"] == "002")
    check("ooxml 中文姓名", a["name"] == "胡 尹力(領隊)" and b["name"] == "黎 莉英",
          f"{a['name']} / {b['name']}")
    check("ooxml 英文姓名", a["english"] == "MS. HU/YIN LEE" and b["english"] == "MS. LI/LI YING",
          f"{a['english']} / {b['english']}")
    check("ooxml 生日", a["birth_id"] == "1974/06/17" and b["birth_id"] == "1966/07/07",
          f"{a['birth_id']} / {b['birth_id']}")
    check("ooxml 身份证号", a["id_no"] == "F222873809" and b["id_no"] == "Q220036995",
          f"{a['id_no']} / {b['id_no']}")
    check("ooxml 护照号(9位)", a["passport"] == "352503488" and b["passport"] == "360589661",
          f"{a['passport']} / {b['passport']}")
    check("ooxml 台胞号(8位)", a["taibao"] == "02797112" and b["taibao"] == "04464121",
          f"{a['taibao']} / {b['taibao']}")
    check("ooxml 电话/备注留存", "0910951575" in a["remark"])


# ---------------------------------------------------------------------------
# 内置样例二：伪装成 .doc 的 HTML（UTF-16 LE）
# ---------------------------------------------------------------------------

def test_html():
    html = """
    <table>
      <tr><td>ROOM</td><td>NO</td><td>ENGLISH NAME CHINESE NAME</td><td>PASSPORT NO</td><td>ISSUE DATE</td><td>BIRTHDAY ID. NO.</td><td>REMARK</td></tr>
      <tr><td>01</td><td>001</td><td>MR. HUANG/CHIH CHING 黃 志清</td><td>369493521</td><td>2025/09/22 2035/09/22</td><td>1981/04/11 H122680706</td><td></td></tr>
      <tr><td>01</td><td>002</td><td>MS. LO/HSIU WEN 羅 秀雯</td><td>369493517</td><td>2025/09/22 2035/09/22</td><td>1982/09/10 J222072396</td><td>T/L</td></tr>
    </table>
    """.strip()
    data = b"\xff\xfe" + html.encode("utf-16-le")
    res = run_in_memory("html", data)
    g = res["guests"]
    check("html 判型", res["kind"] == "html", res["kind"])
    check("html 人数 = 2", len(g) == 2, f"实际 {len(g)}")
    if not g:
        return
    a, b = g[0], g[1]
    check("html 中文/英文拆分", a["name"] == "黃 志清" and a["english"] == "MR. HUANG/CHIH CHING",
          f"[{a['name']}] [{a['english']}]")
    check("html 身份证号", a["id_no"] == "H122680706" and b["id_no"] == "J222072396",
          f"{a['id_no']} / {b['id_no']}")
    check("html 护照号", a["passport"] == "369493521" and b["passport"] == "369493517",
          f"{a['passport']} / {b['passport']}")
    check("html 备注 T/L", b["remark"].strip() == "T/L")


# ---------------------------------------------------------------------------
# 内置样例三：表头列序 B（备注在最左，PDF 常见）
# ---------------------------------------------------------------------------

def test_pdf_order_b():
    rows = [
        ["備註", "編 號", "中文姓名", "英 文 姓 名", "出生年月日 ID NO", "PP NO 效期", "台胞證 效期"],
        ["", "01", "鄭惠霞", "CHENG/HUI HSIA", "1979.10.26 S222786061", "367101690 2034.11.08", "06766931 02 2029.11.12"],
        ["", "003", "林景河", "LIN/CHING HO", "1968.05.20 D121140254", "365561741 2034.04.18", "01617298 07 2028.02.20"],
    ]
    # 直接走二维表归并路径，避免纯文本按空格切列破坏单元格结构
    cleaned = R.normalize_rows([list(r) for r in rows])
    guests, headers = R.build_guests(cleaned)
    res = {"guests": guests, "headers": headers}
    g = res["guests"]
    check("顺序B 人数 = 2", len(g) == 2, f"实际 {len(g)}")
    if not g:
        return
    a, b = g[0], g[1]
    check("顺序B 编号标准化", a["no"] == "001" and b["no"] == "003", f"{a['no']} / {b['no']}")
    check("顺序B 中文名", a["name"] == "鄭惠霞" and b["name"] == "林景河")
    check("顺序B 英文名", a["english"] == "CHENG/HUI HSIA" and b["english"] == "LIN/CHING HO")
    check("顺序B 台胞号+签注码分离", a["taibao"] == "06766931" and b["taibao"] == "01617298",
          f"{a['taibao']} / {b['taibao']}")
    check("顺序B 签注码/效期在备注", "02" in a["remark"] and "2029.11.12" in a["remark"],
          a["remark"])


# ---------------------------------------------------------------------------
# 对真实样本跑断言（可选，路径由命令行传入）
# ---------------------------------------------------------------------------

EXPECT = {
    "docx": 25,
    "html": 18,
    "pdf": 10,
}


def check_real(path: str):
    result = R.extract_file(path)
    g = result["guests"]
    kind = result["kind"]
    exp = EXPECT.get(kind)
    label = f"样本 {os.path.basename(path)}"
    if exp is not None:
        check(label + f" 人数 = {exp}", len(g) == exp, f"实际 {len(g)} / {kind}")
    else:
        check(label + " 可解析", len(g) > 0, f"人数 {len(g)} / {kind}")
    miss = [x["no"] for x in g if not x["name"]]
    check(label + " 无缺名", not miss, f"缺名 {miss}")
    return result


def main(argv=None):
    ap = argparse.ArgumentParser(description="分房表提取器自检")
    ap.add_argument("--check", nargs="*", help="真实样本路径，逐个跑断言")
    args = ap.parse_args(argv)

    test_ooxml()
    test_html()
    test_pdf_order_b()

    if args.check:
        for p in args.check:
            check_real(p)

    print("\n" + ("ALL PASS" if not FAILURES else f"FAILURES: {FAILURES}"))
    return 0 if not FAILURES else 1


if __name__ == "__main__":
    sys.exit(main())
