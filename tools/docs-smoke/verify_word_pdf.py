"""Check the synthetic Word layout fixture after production PDF conversion."""
import argparse
from pathlib import Path
import pymupdf as fitz

def verify(path):
    with fitz.open(path) as doc:
        assert len(doc)==2, f'Expected two original pages, got {len(doc)}'
        for index,page in enumerate(doc):
            assert abs(page.rect.width-595.3)<1 and abs(page.rect.height-841.9)<1
            text=page.get_text()
            assert 'HEADER-KEEP-001' in text and 'FOOTER-KEEP-001' in text
            assert ('BODY-PAGE-ONE' if index==0 else 'BODY-PAGE-TWO') in text
            assert page.search_for('HEADER-KEEP-001')[0].y1<60
            assert page.search_for('FOOTER-KEEP-001')[0].y0>750
        page=doc[0]
        names=' '.join(font[3] for font in page.get_fonts())
        for family in ('Arial','SimSun','TimesNewRoman','Bold','Italic'):
            assert family in names, f'Missing original font variant: {family}'
        images=page.get_images()
        assert len(images)==1, 'Original picture must survive conversion'
        rect=page.get_image_rects(images[0][0])[0]
        assert abs(rect.width-144)<1 and abs(rect.height-72)<1, 'Original 2 x 1 inch image size changed'
        spans=[span for block in page.get_text('dict')['blocks'] if 'lines' in block for line in block['lines'] for span in line['spans']]
        assert any('COLOR-RED' in span['text'] and span['color']==0xC00000 for span in spans), 'Original red text color lost'
        assert 'gridSpan=2' in page.get_text(), 'Merged table text lost'
    print('PASS: 2 A4 pages, original fonts/styles/color, header/footer, merged table, 2x1 inch picture')
if __name__=='__main__':
    parser=argparse.ArgumentParser();parser.add_argument('pdf',type=Path)
    verify(parser.parse_args().pdf)
