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

    def test_taiwan_compat_no_leading_zero_kept(self):
        # 台胞证号前导零必须在解析层原样保留（丢零发生在 xlsx 数值化写出环节）
        row = parse('台湾居民来往大陆通行证', '07035248', '郭淑慧')
        self.assertEqual(row['docType'], '台胞证')
        self.assertEqual(row['docNo'], '07035248')

    def test_chinese_name_beats_english(self):
        # 护照同时印有中文与英文姓名时，优先中文，不被英文行覆盖。
        row = parse('Passport', '姓名 Name (Surname, Given names)', '郭淑慧',
                    'KUO, SHU-HUI', 'A12345678', '14 SEP 1960')
        self.assertEqual(row['name'], '郭淑慧')

    def test_mrz_single_letter_fragment_not_adopted(self):
        # MRZ 劣化后只剩单字母残片（S），不能当成姓名。
        row = parse('Passport', 'P<TNU<<S<<<<<<<<<<<<<<<<<<<<<<<<<<<',
                    'A123456789TWN6009148F3001019<<<<<<<<<<<<<<04')
        self.assertNotEqual(row['name'], 'S')
        self.assertLessEqual(len(row['name'].replace(' ', '')), 2)

    def test_printed_sex_female(self):
        row = parse('Passport', 'Sex', 'F', 'A12345678', '14 SEP 1960')
        self.assertEqual(row['gender'], '女')

    def test_printed_sex_male(self):
        row = parse('Passport', 'Sex', 'M', 'A12345678', '14 SEP 1960')
        self.assertEqual(row['gender'], '男')

    def test_indonesian_passport_no_letter_plus_seven_digits(self):
        # 印尼护照号为「1 字母 + 7 位数字」，不能按 8 位/9 位正则漏掉。
        row = parse('Passport', 'NAMA LENGKAP', 'ANNICE', 'NO. PASSPORT',
                    'E2632181', '14 SEP 1991')
        self.assertEqual(row['docNo'], 'E2632181')

    def test_sex_combo_l_slash_m_is_male(self):
        row = parse('Passport', 'KELAMIN/SEX', 'L/M', 'E3651892', '10 JUL 1957')
        self.assertEqual(row['gender'], '男')

    def test_sex_combo_p_slash_f_is_female(self):
        row = parse('Passport', 'KELAMIN/SEX', 'P/F', 'E2632181', '23 AUG 1991')
        self.assertEqual(row['gender'], '女')

    def test_isolated_p_is_not_female(self):
        # 孤立 P 是证件类型（Passport）残片，不能当成女性别。
        row = parse('Passport', 'Type', 'P', 'A12345678', '14 SEP 1960')
        self.assertEqual(row['gender'], '')

    def test_child_birth_year_kept(self):
        # 随团儿童生日（2006/2008）不能被年份上限丢弃。
        row = parse('Passport', 'Date of birth', '29 AUG 2008', 'E7672912')
        self.assertEqual(row['birth'], '2008-08-29')

    def test_republic_of_indonesia_not_taiwan(self):
        # REPUBLIC OF INDONESIA 是印尼，不能被笼统的 REPUBLIC 判成中国台湾。
        row = parse('Passport', 'REPUBLIC OF INDONESIA', 'E2632181', '23 AUG 1991')
        self.assertEqual(row['nationality'], '印度尼西亚')

    def test_dedup_same_passport_no(self):
        a = {'name': '张伟', 'gender': '男', 'birth': '1990-01-01',
             'docType': '护照', 'docNo': 'A12345678', 'nationality': '中国',
             'source': 'a.jpg'}
        b = {'name': '', 'gender': '', 'birth': '', 'docType': '护照',
             'docNo': 'A12345678', 'nationality': '', 'source': 'b.jpg'}
        out = ocr._dedup_rows([a, b])
        self.assertEqual(len(out), 1)
        self.assertEqual(out[0]['name'], '张伟')
        self.assertEqual(out[0]['gender'], '男')
        self.assertEqual(out[0]['birth'], '1990-01-01')

    def test_dedup_same_name_birth_without_number(self):
        a = {'name': '郭淑慧', 'gender': '女', 'birth': '1960-09-14',
             'docType': '护照', 'docNo': '', 'nationality': '中国台湾',
             'source': 'a.jpg'}
        b = {'name': 'KUO SHU HUI', 'gender': '', 'birth': '1960-09-14',
             'docType': '护照', 'docNo': '', 'nationality': '',
             'source': 'b.jpg'}
        out = ocr._dedup_rows([a, b])
        self.assertEqual(len(out), 1)
        # 合并后保留中文名。
        self.assertEqual(out[0]['name'], '郭淑慧')

    def test_dedup_keeps_different_people(self):
        a = {'name': '张伟', 'gender': '男', 'birth': '1990-01-01',
             'docType': '身份证', 'docNo': '110101199001011234',
             'nationality': '中国', 'source': 'a.jpg'}
        b = {'name': '张伟', 'gender': '女', 'birth': '1992-03-05',
             'docType': '身份证', 'docNo': '', 'nationality': '中国',
             'source': 'b.jpg'}
        out = ocr._dedup_rows([a, b])
        self.assertEqual(len(out), 2)

    def test_approval_date_is_not_birth(self):
        # 核准/发卡日期为 20xx，不能被当成生日；生日取出生日期标签邻近的 19xx。
        row = parse('核准日期 Approval date', '2016/03/15',
                    '出生日期 Date of birth', '1963/10/25', 'A12345678')
        self.assertEqual(row['birth'], '1963-10-25')

    def test_issue_date_fallback_not_birth(self):
        # 无生日标签时，兜底也不采信 20xx 签发日期。
        row = parse('签发日期 Issue date', '2023/08/14', 'A12345678')
        self.assertEqual(row['birth'], '')

    def test_mrz_elderly_year_maps_to_1900s(self):
        # MRZ 两位年份 58 属 1958，不是 2058。
        row = parse('Passport', 'P<TNU<<KUO<<<<SHU-HUI<<<<<<<<<<<<<<<<<<<',
                    'A123456789TWN6009148F3001019<<<<<<<<<<<<<<04')
        self.assertEqual(row['birth'], '1960-09-14')

    def test_shell_row_rejected(self):
        shell = {'name': 'TAYS', 'gender': '', 'birth': '',
                 'docType': '', 'docNo': '', 'nationality': ''}
        self.assertFalse(ocr._valid_row(shell))
        good = {'name': '郭淑慧', 'gender': '女', 'birth': '1960-09-14',
                'docType': '护照', 'docNo': '365340692', 'nationality': '中国台湾'}
        self.assertTrue(ocr._valid_row(good))


    def test_signature_glyph_not_taken_as_name(self):
        # 手写签名紧邻 SIGNATURE OF BEARER 标签，不能当成印刷体姓名；
        # 标签下方的印刷姓名行才保留。
        import numpy as np
        def box(y):
            return np.array([[400, y], [500, y + 30], [500, y + 50], [400, y + 50]], dtype=float)
        lines = [
            ("像秉逸", box(80)),          # 手写签名（误识成像）
            ("特票人名(SIGNATUREOFHEARE", box(110)),  # 签名标签
            ("名/Name (Surname, Given names)", box(300)),
            ("陈秉逸", box(330)),          # 印刷姓名
            ("CHEN, PING-YI", box(360)),
        ]
        zone = ocr._signature_zone(lines)
        self.assertIn(0, zone)
        self.assertNotIn(3, zone)
        self.assertEqual(ocr._cn_name(lines, [t for t, _ in lines]), "陈秉逸")

    def test_name_anchored_below_label_above_stray(self):
        # 标签上方存在 OCR 残片汉字行（非签名区），应锚定标签正下方的印刷姓名，
        # 而不是取位置更靠上的残片。
        import numpy as np
        def box(y):
            return np.array([[400, y], [500, y + 30], [500, y + 50], [400, y + 50]], dtype=float)
        lines = [
            ("诚集店", box(40)),          # 上方背景残片
            ("名/Name (Surname, Given names)", box(300)),
            ("何芝羚", box(330)),          # 印刷姓名
            ("HE, ZHI-LING", box(360)),
        ]
        self.assertEqual(ocr._cn_name(lines, [t for t, _ in lines]), "何芝羚")

    def test_name_gap_split_fallback_without_image(self):
        # 投影分词依赖姓名行图像块；无图/无框时无法分析间隙，一律原样返回，不硬切
        f = ocr.split_name_by_gap
        self.assertEqual(f(None, None, "郭淑慧"), "郭淑慧")
        self.assertEqual(f(None, None, "A12345678"), "A12345678")
        self.assertEqual(f(None, None, "XYZQWV"), "XYZQWV")
        self.assertEqual(f(None, None, "KUO SHU-HUI"), "KUO SHU-HUI")
        self.assertEqual(f(None, None, "YAPKOKMUN"), "YAPKOKMUN")

    def test_label_row_not_taken_as_name(self):
        # 双语身份号标签行（No.Pengenalan/IdentityNo.）不能抢占姓名
        row = parse("Passport", "Nama/Name", "YAPKOKMUN",
                    "No.Pengenalan/IdentityNo.", "A59388882", "MALAYSIA")
        self.assertEqual(row["name"], "YAPKOKMUN")
        self.assertNotIn("PENGENALAN", row["name"].upper())

    def test_fallback_nationality(self):
        # 标签匹配失败时，全图兜底命中独立国名 MALAYSIA
        row = parse("Passport", "MALAYSIA", "A12345678", "17 SEP 1961")
        self.assertEqual(row["nationality"], "马来西亚")


if __name__ == '__main__':
    unittest.main()
