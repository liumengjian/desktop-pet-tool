#!/usr/bin/env python3
"""Create a synthetic DOCX fixture for Word-to-PDF layout fidelity tests.

Only Python's standard library is used. The script hand-builds an OOXML package
with zipfile and embeds a small, generated PNG. It never reads user documents.
"""

from __future__ import annotations

import argparse
import struct
import zlib
import zipfile
from pathlib import Path
from xml.etree import ElementTree as ET
from xml.sax.saxutils import escape

W_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
R_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
WP_NS = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
A_NS = "http://schemas.openxmlformats.org/drawingml/2006/main"
PIC_NS = "http://schemas.openxmlformats.org/drawingml/2006/picture"
PKG_REL_NS = "http://schemas.openxmlformats.org/package/2006/relationships"
CT_NS = "http://schemas.openxmlformats.org/package/2006/content-types"
CP_NS = "http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
DC_NS = "http://purl.org/dc/elements/1.1/"
DCTERMS_NS = "http://purl.org/dc/terms/"
XSI_NS = "http://www.w3.org/2001/XMLSchema-instance"
EP_NS = "http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"

XML_DECL = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
DEFAULT_OUTPUT = ".codex/tasks/word-pdf/layout-fixture.docx"

PAGE_WIDTH_TWIPS = 11906       # A4, 210 mm
PAGE_HEIGHT_TWIPS = 16838      # A4, 297 mm
MARGIN_TWIPS = 1440            # 1 inch on all sides
HEADER_FOOTER_TWIPS = 720      # 0.5 inch
IMAGE_WIDTH_EMU = 1828800      # 2.0 inches
IMAGE_HEIGHT_EMU = 914400      # 1.0 inch


def _qn(namespace: str, tag: str) -> str:
    return f"{{{namespace}}}{tag}"


def _xml(body: str) -> str:
    return XML_DECL + "\n" + body


def _rfonts(font: str) -> str:
    if font == "SimSun":
        return (
            '<w:rFonts w:ascii="SimSun" w:hAnsi="SimSun" '
            'w:eastAsia="宋体" w:cs="SimSun"/>'
        )
    return (
        f'<w:rFonts w:ascii="{font}" w:hAnsi="{font}" '
        f'w:eastAsia="宋体" w:cs="{font}"/>'
    )


def run(
    text: str,
    *,
    font: str | None = None,
    size: int = 22,
    bold: bool = False,
    italic: bool = False,
    underline: bool = False,
    color: str | None = None,
) -> str:
    properties: list[str] = []
    if font:
        properties.append(_rfonts(font))
    if bold:
        properties.append("<w:b/>")
        properties.append("<w:bCs/>")
    if italic:
        properties.append("<w:i/>")
        properties.append("<w:iCs/>")
    if color:
        properties.append(f'<w:color w:val="{color}"/>')
    properties.append(f'<w:sz w:val="{size}"/>')
    properties.append(f'<w:szCs w:val="{size}"/>')
    if underline:
        properties.append('<w:u w:val="single"/>')

    return (
        "<w:r><w:rPr>"
        + "".join(properties)
        + f'</w:rPr><w:t xml:space="preserve">{escape(text)}</w:t></w:r>'
    )


def paragraph(
    runs: str = "",
    *,
    align: str | None = None,
    style: str | None = None,
    keep_next: bool = False,
    keep_lines: bool = False,
    before: int = 0,
    after: int = 0,
    line: int = 240,
    line_rule: str = "auto",
    left: int = 0,
    right: int = 0,
    first_line: int = 0,
) -> str:
    properties: list[str] = []
    if style:
        properties.append(f'<w:pStyle w:val="{style}"/>')
    if keep_next:
        properties.append("<w:keepNext/>")
    if keep_lines:
        properties.append("<w:keepLines/>")
    properties.append(
        f'<w:spacing w:before="{before}" w:after="{after}" '
        f'w:line="{line}" w:lineRule="{line_rule}"/>'
    )

    indent_attributes: list[str] = []
    if left:
        indent_attributes.append(f'w:left="{left}"')
    if right:
        indent_attributes.append(f'w:right="{right}"')
    if first_line:
        indent_attributes.append(f'w:firstLine="{first_line}"')
    if indent_attributes:
        properties.append("<w:ind " + " ".join(indent_attributes) + "/>")
    if align:
        properties.append(f'<w:jc w:val="{align}"/>')

    return "<w:p><w:pPr>" + "".join(properties) + "</w:pPr>" + runs + "</w:p>"


def table_cell(
    text: str,
    *,
    width: int = 3000,
    grid_span: int = 1,
    v_merge: str | None = None,
    fill: str | None = None,
    bold: bool = False,
) -> str:
    properties = [f'<w:tcW w:w="{width}" w:type="dxa"/>']
    if grid_span > 1:
        properties.append(f'<w:gridSpan w:val="{grid_span}"/>')
    if v_merge == "restart":
        properties.append('<w:vMerge w:val="restart"/>')
    elif v_merge == "continue":
        properties.append("<w:vMerge/>")
    if fill:
        properties.append(f'<w:shd w:val="clear" w:color="auto" w:fill="{fill}"/>')
    properties.append('<w:vAlign w:val="center"/>')

    cell_paragraph = paragraph(
        run(text, font="Arial", size=18, bold=bold) if text else "",
        keep_next=True,
        line=240,
    )
    return (
        "<w:tc><w:tcPr>"
        + "".join(properties)
        + "</w:tcPr>"
        + cell_paragraph
        + "</w:tc>"
    )


def table_row(cells: str) -> str:
    return "<w:tr><w:trPr><w:cantSplit/></w:trPr>" + cells + "</w:tr>"


def _png_bytes() -> bytes:
    """Generate a 160 x 80 PNG with a border and a diagonal stripe."""
    width, height = 160, 80
    rows = bytearray()
    for y in range(height):
        rows.append(0)  # PNG filter type: None
        for x in range(width):
            border = x < 4 or x >= width - 4 or y < 4 or y >= height - 4
            diagonal = abs(x * (height - 1) - y * (width - 1)) < 600
            if border:
                rows.extend((31, 78, 121))
            elif diagonal:
                rows.extend((241, 140, 52))
            else:
                rows.extend((246, 248, 251))

    def chunk(tag: bytes, payload: bytes) -> bytes:
        return (
            struct.pack(">I", len(payload))
            + tag
            + payload
            + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(rows), 9))
        + chunk(b"IEND", b"")
    )


def build_document_xml() -> str:
    body: list[str] = []

    body.append(
        paragraph(
            run("BODY-PAGE-ONE", font="Arial", size=32, bold=True, color="1F4E79"),
            align="center",
            keep_next=True,
            keep_lines=True,
            after=180,
        )
    )

    body.append(
        paragraph(
            run("Arial: The quick brown fox jumps over the lazy dog. ", font="Arial")
            + run("字体 Arial 已生效。", font="Arial"),
            keep_next=True,
            keep_lines=True,
            after=100,
        )
    )

    body.append(
        paragraph(
            run("Times New Roman: ", font="Times New Roman")
            + run("BOLD", font="Times New Roman", bold=True)
            + run(" / ", font="Times New Roman")
            + run("ITALIC", font="Times New Roman", italic=True)
            + run(" / ", font="Times New Roman")
            + run("UNDERLINE", font="Times New Roman", underline=True)
            + run(" / ", font="Times New Roman")
            + run("COLOR-RED", font="Times New Roman", color="C00000")
            + run(" / ", font="Times New Roman")
            + run(
                "ALL-FORMATS",
                font="Times New Roman",
                bold=True,
                italic=True,
                underline=True,
                color="2E75B6",
            ),
            keep_next=True,
            keep_lines=True,
            after=100,
        )
    )

    body.append(
        paragraph(
            run("宋体：中文段落字体测试。", font="SimSun")
            + run("粗体", font="SimSun", bold=True)
            + run("、", font="SimSun")
            + run("斜体", font="SimSun", italic=True)
            + run("、", font="SimSun")
            + run("下划线", font="SimSun", underline=True)
            + run("和颜色均用于版式保真检查。", font="SimSun"),
            keep_next=True,
            keep_lines=True,
            after=140,
        )
    )

    body.append(
        paragraph(
            run(
                "左对齐 / LEFT：左缩进 0.5 英寸，首行缩进 0.25 英寸，1.5 倍行距。",
                font="SimSun",
            ),
            align="left",
            keep_next=True,
            keep_lines=True,
            left=720,
            first_line=360,
            line=360,
            after=100,
        )
    )
    body.append(
        paragraph(
            run("居中对齐 / CENTER", font="Arial"),
            align="center",
            keep_next=True,
            keep_lines=True,
            after=100,
        )
    )
    body.append(
        paragraph(
            run("右对齐 / RIGHT：右缩进 0.25 英寸。", font="SimSun"),
            align="right",
            keep_next=True,
            keep_lines=True,
            right=360,
            after=140,
        )
    )

    table = (
        "<w:tbl>"
        "<w:tblPr>"
        '<w:tblW w:w="9000" w:type="dxa"/>'
        '<w:jc w:val="center"/>'
        "<w:tblBorders>"
        '<w:top w:val="single" w:sz="8" w:space="0" w:color="7F7F7F"/>'
        '<w:left w:val="single" w:sz="8" w:space="0" w:color="7F7F7F"/>'
        '<w:bottom w:val="single" w:sz="8" w:space="0" w:color="7F7F7F"/>'
        '<w:right w:val="single" w:sz="8" w:space="0" w:color="7F7F7F"/>'
        '<w:insideH w:val="single" w:sz="4" w:space="0" w:color="A6A6A6"/>'
        '<w:insideV w:val="single" w:sz="4" w:space="0" w:color="A6A6A6"/>'
        "</w:tblBorders>"
        '<w:tblLayout w:type="fixed"/>'
        "<w:tblCellMar>"
        '<w:top w:w="80" w:type="dxa"/>'
        '<w:left w:w="120" w:type="dxa"/>'
        '<w:bottom w:w="80" w:type="dxa"/>'
        '<w:right w:w="120" w:type="dxa"/>'
        "</w:tblCellMar>"
        '<w:tblLook w:val="04A0" w:firstRow="1" w:lastRow="0" '
        'w:firstColumn="0" w:lastColumn="0" w:noHBand="0" w:noVBand="1"/>'
        "</w:tblPr>"
        '<w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/>'
        '<w:gridCol w:w="3000"/></w:tblGrid>'
        + table_row(
            table_cell("横向合并：gridSpan=2", grid_span=2, width=6000, fill="D9EAF7", bold=True)
            + table_cell("右列", fill="D9EAF7", bold=True)
        )
        + table_row(
            table_cell("纵向合并起点", v_merge="restart", fill="E2F0D9", bold=True)
            + table_cell("第二列")
            + table_cell("第三列")
        )
        + table_row(
            table_cell("", v_merge="continue", fill="E2F0D9")
            + table_cell("第二列末行")
            + table_cell("第三列末行")
        )
        + "</w:tbl>"
    )
    body.append(table)

    image_paragraph = (
        "<w:p><w:pPr>"
        "<w:keepNext/>"
        '<w:spacing w:before="120" w:after="60" w:line="240" w:lineRule="auto"/>'
        '<w:jc w:val="center"/>'
        "</w:pPr><w:r><w:drawing>"
        '<wp:inline distT="0" distB="0" distL="0" distR="0">'
        f'<wp:extent cx="{IMAGE_WIDTH_EMU}" cy="{IMAGE_HEIGHT_EMU}"/>'
        '<wp:effectExtent l="0" t="0" r="0" b="0"/>'
        '<wp:docPr id="1" name="LayoutFixtureImage" descr="Synthetic PNG layout marker"/>'
        '<wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr>'
        "<a:graphic><a:graphicData "
        'uri="http://schemas.openxmlformats.org/drawingml/2006/picture">'
        "<pic:pic>"
        '<pic:nvPicPr><pic:cNvPr id="0" name="layout-fixture.png"/><pic:cNvPicPr/></pic:nvPicPr>'
        '<pic:blipFill><a:blip r:embed="rId5"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>'
        "<pic:spPr>"
        '<a:xfrm><a:off x="0" y="0"/>'
        f'<a:ext cx="{IMAGE_WIDTH_EMU}" cy="{IMAGE_HEIGHT_EMU}"/></a:xfrm>'
        '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom>'
        "</pic:spPr></pic:pic></a:graphicData></a:graphic>"
        "</wp:inline></w:drawing></w:r></w:p>"
    )
    body.append(image_paragraph)
    body.append(
        paragraph(
            run("内嵌 PNG，显示尺寸 2.0 × 1.0 英寸", font="Arial", size=18, color="595959"),
            align="center",
            keep_next=True,
            after=120,
        )
    )

    body.append(
        "<w:p><w:pPr>"
        '<w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/>'
        '</w:pPr><w:r><w:br w:type="page"/></w:r></w:p>'
    )

    body.append(
        paragraph(
            run("BODY-PAGE-TWO", font="Arial", size=32, bold=True, color="1F4E79"),
            align="center",
            keep_next=True,
            keep_lines=True,
            after=180,
        )
    )
    body.append(
        paragraph(
            run(
                "显式分页后的第二页：用于验证 A4 页面、页眉、页脚和 PAGE 域在 PDF 提取中的连续性。",
                font="SimSun",
            ),
            keep_next=True,
            keep_lines=True,
            line=360,
            after=120,
        )
    )
    body.append(
        paragraph(
            run("第二页正文结束。", font="SimSun", color="404040"),
            align="right",
            after=0,
        )
    )

    body.append(
        "<w:sectPr>"
        '<w:headerReference w:type="default" r:id="rId3"/>'
        '<w:footerReference w:type="default" r:id="rId4"/>'
        f'<w:pgSz w:w="{PAGE_WIDTH_TWIPS}" w:h="{PAGE_HEIGHT_TWIPS}"/>'
        f'<w:pgMar w:top="{MARGIN_TWIPS}" w:right="{MARGIN_TWIPS}" '
        f'w:bottom="{MARGIN_TWIPS}" w:left="{MARGIN_TWIPS}" '
        f'w:header="{HEADER_FOOTER_TWIPS}" w:footer="{HEADER_FOOTER_TWIPS}" w:gutter="0"/>'
        '<w:cols w:space="708"/>'
        '<w:docGrid w:linePitch="312"/>'
        "</w:sectPr>"
    )

    return _xml(
        f'<w:document xmlns:w="{W_NS}" xmlns:r="{R_NS}" xmlns:wp="{WP_NS}" '
        f'xmlns:a="{A_NS}" xmlns:pic="{PIC_NS}">'
        "<w:body>" + "".join(body) + "</w:body></w:document>"
    )


def build_styles_xml() -> str:
    return _xml(
        f'<w:styles xmlns:w="{W_NS}">'
        "<w:docDefaults>"
        "<w:rPrDefault><w:rPr>"
        '<w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:eastAsia="宋体" w:cs="Times New Roman"/>'
        '<w:sz w:val="22"/><w:szCs w:val="22"/>'
        '<w:lang w:val="en-US" w:eastAsia="zh-CN"/>'
        "</w:rPr></w:rPrDefault>"
        "<w:pPrDefault><w:pPr>"
        '<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>'
        "</w:pPr></w:pPrDefault>"
        "</w:docDefaults>"
        '<w:style w:type="paragraph" w:default="1" w:styleId="Normal">'
        '<w:name w:val="Normal"/><w:qFormat/>'
        "<w:pPr>"
        '<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>'
        "</w:pPr>"
        "<w:rPr>"
        '<w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:eastAsia="宋体" w:cs="Times New Roman"/>'
        '<w:sz w:val="22"/><w:szCs w:val="22"/>'
        '<w:lang w:val="en-US" w:eastAsia="zh-CN"/>'
        "</w:rPr></w:style>"
        '<w:style w:type="paragraph" w:styleId="Header">'
        '<w:name w:val="header"/><w:basedOn w:val="Normal"/><w:qFormat/>'
        "<w:pPr>"
        '<w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/>'
        "</w:pPr>"
        "<w:rPr>"
        '<w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:eastAsia="宋体"/>'
        '<w:color w:val="595959"/><w:sz w:val="18"/><w:szCs w:val="18"/>'
        "</w:rPr></w:style>"
        '<w:style w:type="paragraph" w:styleId="Footer">'
        '<w:name w:val="footer"/><w:basedOn w:val="Normal"/><w:qFormat/>'
        "<w:pPr>"
        '<w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/>'
        "</w:pPr>"
        "<w:rPr>"
        '<w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:eastAsia="宋体"/>'
        '<w:color w:val="595959"/><w:sz w:val="18"/><w:szCs w:val="18"/>'
        "</w:rPr></w:style>"
        "</w:styles>"
    )


def build_header_xml() -> str:
    return _xml(
        f'<w:hdr xmlns:w="{W_NS}" xmlns:r="{R_NS}">'
        "<w:p><w:pPr>"
        '<w:pStyle w:val="Header"/>'
        "<w:pBdr>"
        '<w:bottom w:val="single" w:sz="6" w:space="1" w:color="A6A6A6"/>'
        "</w:pBdr>"
        '<w:jc w:val="right"/>'
        "</w:pPr>"
        + run("HEADER-KEEP-001   |   A4 LAYOUT FIXTURE", font="Arial", size=18, color="595959")
        + "</w:p></w:hdr>"
    )


def build_footer_xml() -> str:
    field_begin = "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>"
    field_name = (
        '<w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>'
    )
    field_separate = "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>"
    field_result = "<w:r><w:t>1</w:t></w:r>"
    field_end = "<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
    return _xml(
        f'<w:ftr xmlns:w="{W_NS}" xmlns:r="{R_NS}">'
        "<w:p><w:pPr>"
        '<w:pStyle w:val="Footer"/>'
        '<w:jc w:val="center"/>'
        "</w:pPr>"
        + run("FOOTER-KEEP-001  |  第 ", font="Arial", size=18, color="595959")
        + field_begin
        + field_name
        + field_separate
        + field_result
        + field_end
        + run(" 页", font="Arial", size=18, color="595959")
        + "</w:p></w:ftr>"
    )


def build_content_types_xml() -> str:
    return _xml(
        f'<Types xmlns="{CT_NS}">'
        '<Default Extension="rels" '
        'ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Default Extension="png" ContentType="image/png"/>'
        '<Override PartName="/word/document.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
        '<Override PartName="/word/styles.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
        '<Override PartName="/word/settings.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>'
        '<Override PartName="/word/header1.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>'
        '<Override PartName="/word/footer1.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>'
        '<Override PartName="/docProps/core.xml" '
        'ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>'
        '<Override PartName="/docProps/app.xml" '
        'ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>'
        "</Types>"
    )


def build_package_relationships_xml() -> str:
    return _xml(
        f'<Relationships xmlns="{PKG_REL_NS}">'
        '<Relationship Id="rId1" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" '
        'Target="word/document.xml"/>'
        '<Relationship Id="rId2" '
        'Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" '
        'Target="docProps/core.xml"/>'
        '<Relationship Id="rId3" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" '
        'Target="docProps/app.xml"/>'
        "</Relationships>"
    )


def build_document_relationships_xml() -> str:
    return _xml(
        f'<Relationships xmlns="{PKG_REL_NS}">'
        '<Relationship Id="rId1" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" '
        'Target="styles.xml"/>'
        '<Relationship Id="rId2" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" '
        'Target="settings.xml"/>'
        '<Relationship Id="rId3" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" '
        'Target="header1.xml"/>'
        '<Relationship Id="rId4" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" '
        'Target="footer1.xml"/>'
        '<Relationship Id="rId5" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" '
        'Target="media/image1.png"/>'
        "</Relationships>"
    )


def build_settings_xml() -> str:
    return _xml(
        f'<w:settings xmlns:w="{W_NS}">'
        '<w:zoom w:percent="100"/>'
        '<w:defaultTabStop w:val="720"/>'
        '<w:characterSpacingControl w:val="doNotCompress"/>'
        "<w:compat>"
        '<w:compatSetting w:name="compatibilityMode" '
        'w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>'
        "</w:compat>"
        "</w:settings>"
    )


def build_core_properties_xml() -> str:
    return _xml(
        f'<cp:coreProperties xmlns:cp="{CP_NS}" xmlns:dc="{DC_NS}" '
        f'xmlns:dcterms="{DCTERMS_NS}" xmlns:xsi="{XSI_NS}">'
        "<dc:title>Word to PDF layout fidelity fixture</dc:title>"
        "<dc:creator>docs-smoke fixture generator</dc:creator>"
        "<cp:lastModifiedBy>docs-smoke fixture generator</cp:lastModifiedBy>"
        '<dcterms:created xsi:type="dcterms:W3CDTF">2026-11-27T00:00:00Z</dcterms:created>'
        '<dcterms:modified xsi:type="dcterms:W3CDTF">2026-11-27T00:00:00Z</dcterms:modified>'
        "</cp:coreProperties>"
    )


def build_app_properties_xml() -> str:
    return _xml(
        f'<Properties xmlns="{EP_NS}">'
        "<Application>Python stdlib OOXML fixture</Application>"
        "<DocSecurity>0</DocSecurity>"
        "<ScaleCrop>false</ScaleCrop>"
        "<Pages>2</Pages>"
        "<Words>90</Words>"
        "<Characters>520</Characters>"
        "<Lines>32</Lines>"
        "<Paragraphs>18</Paragraphs>"
        "<AppVersion>16.0000</AppVersion>"
        "</Properties>"
    )


def package_parts() -> dict[str, bytes | str]:
    parts: dict[str, bytes | str] = {
        "[Content_Types].xml": build_content_types_xml(),
        "_rels/.rels": build_package_relationships_xml(),
        "docProps/core.xml": build_core_properties_xml(),
        "docProps/app.xml": build_app_properties_xml(),
        "word/document.xml": build_document_xml(),
        "word/_rels/document.xml.rels": build_document_relationships_xml(),
        "word/styles.xml": build_styles_xml(),
        "word/settings.xml": build_settings_xml(),
        "word/header1.xml": build_header_xml(),
        "word/footer1.xml": build_footer_xml(),
        "word/media/image1.png": _png_bytes(),
    }
    return parts


def write_docx(output_path: Path) -> int:
    output_path.parent.mkdir(parents=True, exist_ok=True)
    parts = package_parts()
    with zipfile.ZipFile(output_path, "w", compression=zipfile.ZIP_DEFLATED, allowZip64=True) as archive:
        for name, content in parts.items():
            info = zipfile.ZipInfo(name, date_time=(2026, 11, 27, 0, 0, 0))
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, content)
    return len(parts)


def verify_docx(path: Path) -> int:
    required_parts = {
        "[Content_Types].xml",
        "_rels/.rels",
        "docProps/core.xml",
        "docProps/app.xml",
        "word/document.xml",
        "word/_rels/document.xml.rels",
        "word/styles.xml",
        "word/settings.xml",
        "word/header1.xml",
        "word/footer1.xml",
        "word/media/image1.png",
    }
    xml_parts = [
        "[Content_Types].xml",
        "_rels/.rels",
        "docProps/core.xml",
        "docProps/app.xml",
        "word/document.xml",
        "word/_rels/document.xml.rels",
        "word/styles.xml",
        "word/settings.xml",
        "word/header1.xml",
        "word/footer1.xml",
    ]

    with zipfile.ZipFile(path, "r") as archive:
        corrupt_member = archive.testzip()
        if corrupt_member is not None:
            raise RuntimeError(f"ZIP CRC check failed at {corrupt_member}")
        names = set(archive.namelist())
        missing = required_parts - names
        if missing:
            raise RuntimeError(f"Missing required package parts: {sorted(missing)}")

        for member in xml_parts:
            ET.fromstring(archive.read(member))

        document = ET.fromstring(archive.read("word/document.xml"))
        document_text = "".join(document.itertext())
        if document_text.count("BODY-PAGE-ONE") != 1:
            raise RuntimeError("BODY-PAGE-ONE marker is missing or duplicated")
        if document_text.count("BODY-PAGE-TWO") != 1:
            raise RuntimeError("BODY-PAGE-TWO marker is missing or duplicated")

        header_text = "".join(ET.fromstring(archive.read("word/header1.xml")).itertext())
        footer_text = "".join(ET.fromstring(archive.read("word/footer1.xml")).itertext())
        if "HEADER-KEEP-001" not in header_text:
            raise RuntimeError("Header marker is missing")
        if "FOOTER-KEEP-001" not in footer_text or "PAGE" not in footer_text:
            raise RuntimeError("Footer text or PAGE field is missing")

        page_breaks = [
            element
            for element in document.findall(f".//{_qn(W_NS, 'br')}")
            if element.get(_qn(W_NS, "type")) == "page"
        ]
        if not page_breaks:
            raise RuntimeError("Explicit page break is missing")
        if not document.findall(f".//{_qn(W_NS, 'keepNext')}"):
            raise RuntimeError("keepNext protection is missing")

        grid_spans = [
            element
            for element in document.findall(f".//{_qn(W_NS, 'gridSpan')}")
            if element.get(_qn(W_NS, "val")) == "2"
        ]
        vertical_merges = document.findall(f".//{_qn(W_NS, 'vMerge')}")
        if not grid_spans or not vertical_merges:
            raise RuntimeError("Table merge cells are incomplete")

        section = document.find(f".//{_qn(W_NS, 'sectPr')}")
        if section is None:
            raise RuntimeError("Section properties are missing")
        page_size = section.find(_qn(W_NS, "pgSz"))
        page_margins = section.find(_qn(W_NS, "pgMar"))
        if page_size is None or page_margins is None:
            raise RuntimeError("A4 page size or margins are missing")
        if (
            page_size.get(_qn(W_NS, "w")) != str(PAGE_WIDTH_TWIPS)
            or page_size.get(_qn(W_NS, "h")) != str(PAGE_HEIGHT_TWIPS)
        ):
            raise RuntimeError("A4 page size is incorrect")
        for side in ("top", "right", "bottom", "left"):
            if page_margins.get(_qn(W_NS, side)) != str(MARGIN_TWIPS):
                raise RuntimeError(f"Page margin {side} is incorrect")

        image_extent = document.find(f".//{_qn(WP_NS, 'extent')}")
        if image_extent is None:
            raise RuntimeError("Inline image extent is missing")
        if (
            image_extent.get("cx") != str(IMAGE_WIDTH_EMU)
            or image_extent.get("cy") != str(IMAGE_HEIGHT_EMU)
        ):
            raise RuntimeError("Inline image size is incorrect")

        image = archive.read("word/media/image1.png")
        if not image.startswith(b"\x89PNG\r\n\x1a\n"):
            raise RuntimeError("Embedded image is not a PNG")

        return len(names)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate a synthetic DOCX used to verify Word-to-PDF layout fidelity."
    )
    parser.add_argument(
        "output",
        nargs="?",
        default=DEFAULT_OUTPUT,
        help=f"Output DOCX path (default: {DEFAULT_OUTPUT})",
    )
    args = parser.parse_args()

    output_path = Path(args.output)
    part_count = write_docx(output_path)
    verified_parts = verify_docx(output_path)

    print(f"Generated: {output_path.resolve()}")
    print(
        "Page setup: A4 "
        f"{PAGE_WIDTH_TWIPS}x{PAGE_HEIGHT_TWIPS} twips; "
        f"margins {MARGIN_TWIPS}/{MARGIN_TWIPS}/{MARGIN_TWIPS}/{MARGIN_TWIPS} twips"
    )
    print(
        "Image: 2.0 x 1.0 in "
        f"({IMAGE_WIDTH_EMU}x{IMAGE_HEIGHT_EMU} EMU)"
    )
    print(f"ZIP integrity: OK ({verified_parts} parts; {part_count} written)")


if __name__ == "__main__":
    main()
