# -*- coding: utf-8 -*-
"""临时造一个 docx 夹具，仅用于本机验证 .doc→docx 转换链路；不入库。"""
import io
import os
import zipfile

here = os.path.dirname(os.path.abspath(__file__))
rows = [
    ["NO", "NAME", "ID", "PP"],
    ["001", "张三 A123456789", "B223456789", "369493521"],
]


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


trs = []
for r in rows:
    tcs = "".join(
        f'<w:tc><w:p><w:r><w:t>{esc(c)}</w:t></w:r></w:p></w:tc>' for c in r
    )
    trs.append(f"<w:tr>{tcs}</w:tr>")
tbl = "".join(trs)
doc = (
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
    '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
    f"<w:body><w:tbl>{tbl}</w:tbl></w:body></w:document>"
)
buf = io.BytesIO()
with zipfile.ZipFile(buf, "w") as zf:
    zf.writestr("word/document.xml", doc)
out = os.path.join(here, "fixture.docx")
open(out, "wb").write(buf.getvalue())
print("written", out)
