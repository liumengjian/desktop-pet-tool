"""Synthetic parser regressions; never stores real passport data."""
import importlib.util
import unittest
from pathlib import Path

script = Path(__file__).resolve().parents[2] / 'src-tauri/binaries/pdfconv/scripts/idcard_ocr.py'
spec = importlib.util.spec_from_file_location('idcard_ocr', script)
ocr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ocr)

def parse(*texts):
    return ocr.parse_card([(t, None) for t in texts], 'synthetic')

class PassportTests(unittest.TestCase):
    def test_foreign_mrz(self):
        row = parse('Passport', 'P<MYSDOE<<JANE<<<<<<<<<<<<<<<<<<<<<<<<<<<<<<<',
                    'A123456789MYS9001011F3001019<<<<<<<<<<<<<<04')
        self.assertEqual(row['name'], 'DOE JANE')
        self.assertEqual(row['docNo'], 'A12345678')
        self.assertEqual(row['birth'], '1990-01-01')
        self.assertEqual(row['gender'], '女')
        self.assertEqual(row['nationality'], '马来西亚')

    def test_unknown_is_not_chinese(self):
        self.assertEqual(parse('Passport', 'A12345678')['nationality'], '')

    def test_no_fake_name(self):
        self.assertEqual(parse('中华人民共和国', '护照')['name'], '')

    def test_number_boundaries_preserved(self):
        self.assertEqual(parse('Passport', 'Passport No.', 'A12345678', 'Nationality')['docNo'], 'A12345678')

    def test_chinese_id(self):
        row = parse('公民身份号码', '110101199001011234')
        self.assertEqual(row['birth'], '1990-01-01')
        self.assertEqual(row['nationality'], '中国')

if __name__ == '__main__':
    unittest.main()
