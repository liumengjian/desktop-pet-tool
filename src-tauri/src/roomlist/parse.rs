// 分房表的规则解析（纯函数，不依赖 Tauri / Windows API / 任何外部 crate）。

use std::collections::HashMap;
//
// 单独拆成文件有两个原因：
// 1. 规则本身值得单独读、单独测，跟「选文件、出表、发事件」这些外壳无关；
// 2. 这台机器上 tauri 的测试进程起不来（0xc0000139），把纯逻辑放在这里就能用
//    rustc 直接编一个 harness 指到本文件，拿真实分房表跑回归。

/// 证件列优先取台胞证；分房表里只有护照号（9 位）时按护照出，不把 9 位裁成 8 位。
pub(crate) const DOC_TYPE: &str = "台胞证";
pub(crate) const DOC_TYPE_PASSPORT: &str = "护照";

/// 输出表头
pub(crate) const HEADER: &[&str] = &[
    "游客姓名",
    "性别",
    "出生日期",
    "证件类型",
    "证件号码",
    "年岁",
    "备注",
];

pub(crate) type DepDate = (i32, i32, u32);

/// 分房表里的一位客人
#[derive(Default, Clone, Debug)]
pub(crate) struct Guest {
    pub name: String,
    pub gender: String,
    pub birth: String,
    /// 证件类型：台胞证 / 护照（按表里实际能给到的号码定）
    pub doc_type: String,
    pub doc_no: String,
    pub remark: String,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

/// 在 s 里找所有 YYYY/MM/DD、YYYY-MM-DD、YYYY.MM.DD 以及 14-Sep-76 这类英文月份日期，
/// 返回 (起点字节, 终点字节, ISO 日期)
fn dates_in(s: &str) -> Vec<(usize, usize, String)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            if let Some((y, m, d)) = date_at(b, i) {
                out.push((i, i + 10, format!("{:04}-{:02}-{:02}", y, m, d)));
                i += 10;
                continue;
            }
            if let Some((y, m, d, len)) = dmy_text_date_at(b, i) {
                out.push((i, i + len, format!("{:04}-{:02}-{:02}", y, m, d)));
                i += len;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// 英文月份日期：DD-MMM-YY（14-Sep-76）或 DD-MMM-YYYY（14-Sep-1976）
fn dmy_text_date_at(b: &[u8], i: usize) -> Option<(i32, i32, i32, usize)> {
    if i + 9 > b.len() || !b[i].is_ascii_digit() || !b[i + 1].is_ascii_digit() {
        return None;
    }
    let sep = b[i + 2];
    if sep != b'-' && sep != b'/' && sep != b' ' {
        return None;
    }
    let mon_start = i + 3;
    let mut mon_end = mon_start;
    while mon_end < b.len() && b[mon_end].is_ascii_alphabetic() && mon_end - mon_start < 9 {
        mon_end += 1;
    }
    let mon_len = mon_end - mon_start;
    if !(3..=4).contains(&mon_len) || mon_end >= b.len() {
        return None;
    }
    if b[mon_end] != sep {
        return None;
    }
    let m = month_from_name(&b[mon_start..mon_end])?;
    let d: i32 = std::str::from_utf8(&b[i..i + 2]).ok()?.parse().ok()?;
    let y_start = mon_end + 1;
    let y_len = [4usize, 2]
        .into_iter()
        .find(|n| {
            y_start + n <= b.len()
                && b[y_start..y_start + n].iter().all(|c| c.is_ascii_digit())
                && b
                    .get(y_start + n)
                    .map(|c| !c.is_ascii_digit())
                    .unwrap_or(true)
        })?;
    let mut y: i32 = std::str::from_utf8(&b[y_start..y_start + y_len])
        .ok()?
        .parse()
        .ok()?;
    if y_len == 2 {
        // 分房表里出生年集中在 19xx、证件有效期在 20xx
        y += if y >= 40 { 1900 } else { 2000 };
    }
    if !(1900..=2200).contains(&y) || !(1..=31).contains(&d) {
        return None;
    }
    Some((y, m, d, y_start + y_len - i))
}

fn month_from_name(raw: &[u8]) -> Option<i32> {
    let s = std::str::from_utf8(raw).ok()?.to_ascii_lowercase();
    let m = match s.as_str() {
        "jan" | "january" => 1,
        "feb" | "february" => 2,
        "mar" | "march" => 3,
        "apr" | "april" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" | "august" => 8,
        "sep" | "sept" | "september" => 9,
        "oct" | "october" => 10,
        "nov" | "november" => 11,
        "dec" | "december" => 12,
        _ => return None,
    };
    Some(m)
}

fn date_at(b: &[u8], i: usize) -> Option<(i32, i32, i32)> {
    if i + 10 > b.len() {
        return None;
    }
    let seg = &b[i..i + 10];
    if !seg[0..4].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    for sep in [seg[4], seg[7]] {
        // 各社写法不同：2026/12/04、2026-12-04、2026.12.04
        if sep != b'/' && sep != b'-' && sep != b'.' {
            return None;
        }
    }
    if !seg[5..7].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if !seg[8..10].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let y: i32 = std::str::from_utf8(&seg[0..4]).ok()?.parse().ok()?;
    let m: i32 = std::str::from_utf8(&seg[5..7]).ok()?.parse().ok()?;
    let d: i32 = std::str::from_utf8(&seg[8..10]).ok()?.parse().ok()?;
    if !(1900..=2200).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

/// 台湾身份证字号：1 位大写字母 + 1 或 2 + 8 位数字（如 J120128679）
/// 目前只用于自检，没有出列
#[cfg(test)]
fn id_no_in(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut i = 0usize;
    while i + 10 <= b.len() {
        if b[i].is_ascii_uppercase()
            && (b[i + 1] == b'1' || b[i + 1] == b'2')
            && b[i + 2..i + 10].iter().all(|c| c.is_ascii_digit())
        {
            // 后面紧跟字母数字说明只是更长的串的一部分，不算
            let tail_ok = match b.get(i + 10) {
                Some(c) => !c.is_ascii_alphanumeric(),
                None => true,
            };
            if tail_ok {
                return Some(s[i..i + 10].to_string());
            }
        }
        i += 1;
    }
    None
}

/// 姓名行：「賴 莊勝　男」（可能带全角空格 / NBSP），姓名取到性别之前的连续中文块
fn name_and_gender(cell: &str) -> (String, String) {
    for line in cell.lines() {
        let mut parts: Vec<&str> = Vec::new();
        let mut gender = String::new();
        for tok in line.split_whitespace() {
            if tok == "男" || tok == "女" {
                if gender.is_empty() {
                    gender = tok.to_string();
                }
            } else if !tok.is_empty() && tok.chars().all(is_cjk) {
                parts.push(tok);
            }
        }
        if !parts.is_empty() {
            return (parts.join(" "), gender);
        }
    }
    (String::new(), String::new())
}

/// 格子里有没有成段的拉丁字母（英文人名 / MR. 这类），用来认出「中英同格」的姓名格。
fn has_latin_word(cell: &str) -> bool {
    cell.split(|c: char| !c.is_ascii_alphabetic())
        .any(|w| w.len() >= 3)
}

/// 从一格文本里抽中文姓名。
///
/// 各社的姓名格写法差别很大：
///   `MS. PU/HUI CHU` ⏎ `卜 惠珠　女`
///   `胡 尹力(領隊)` ⏎ `MS. HU/YIN LEE`
///   `MR. HUANG/CHIH CHING 黃 志清`
///   `鄭惠霞` ⏎ `CHENG/HUI HSIA`
/// 所以按「中文块」取：去掉括号里的标记（領隊 / 蛋奶素），丢掉单独的性别字，
/// 其余连续汉字按原空格拼起来，2–5 个汉字才当姓名。
fn chinese_name_in(cell: &str) -> Option<String> {
    for line in cell.lines() {
        let mut runs: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut depth = 0usize;
        for ch in line.chars() {
            match ch {
                '(' | '（' => {
                    depth += 1;
                    if !cur.is_empty() {
                        runs.push(std::mem::take(&mut cur));
                    }
                }
                ')' | '）' => depth = depth.saturating_sub(1),
                _ if depth > 0 => {}
                c if is_cjk(c) => cur.push(c),
                _ => {
                    if !cur.is_empty() {
                        runs.push(std::mem::take(&mut cur));
                    }
                }
            }
        }
        if !cur.is_empty() {
            runs.push(cur);
        }
        // 「卜 惠珠　女」里的女是性别，不是名字的一部分；「陳英男」这种整段的名字不受影响
        let name = runs
            .into_iter()
            .filter(|r| r != "男" && r != "女")
            .collect::<Vec<String>>()
            .join(" ");
        let n = name.chars().filter(|c| is_cjk(*c)).count();
        if (2..=5).contains(&n) {
            return Some(name);
        }
    }
    None
}

/// 一格内某行开头的连续数字（台胞证号 / 护照号都靠它）
fn leading_digits(line: &str) -> String {
    line.trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect()
}

/// 证件号：优先 8 位台胞证，退而取 9 位护照（有的社的分房表没有台胞证列）。
///
/// 一格里的行首数字长度就是判断依据：
///   8 位           台胞证号
///   9 位           护照号
///   10 位          台胞证号 + 2 位签注码
///   12 / 13 位     号码与效期年份连写（12=台胞证+年、13=护照+年）
/// 返回 (号码, 证件类型, 所在列)。
/// 字母+数字的护照号（如 A56539086、K61516597）：至少 6 位数字、总长 7–12 位。
fn passport_token(line: &str) -> Option<String> {
    let tok = line.trim().split_whitespace().next()?;
    let n = tok.len();
    if !(7..=12).contains(&n) {
        return None;
    }
    let b = tok.as_bytes();
    if !b[0].is_ascii_uppercase() || !b.iter().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let digits = b.iter().filter(|c| c.is_ascii_digit()).count();
    let letters = n - digits;
    // 台湾身份证字号（1 位字母 + 1/2 + 8 位数字，如 S121878880）不是护照号，别把备注列误当证件
    let is_tw_id = n == 10
        && (b[1] == b'1' || b[1] == b'2')
        && b[2..10].iter().all(|c| c.is_ascii_digit());
    if !is_tw_id && digits >= 6 && letters >= 1 {
        Some(tok.to_string())
    } else {
        None
    }
}

fn permit_of_row(row: &[String]) -> (String, &'static str, usize) {
    let mut taibao: Option<(String, usize)> = None;
    let mut passport: Option<(String, usize)> = None;
    for (i, cell) in row.iter().enumerate() {
        for line in cell.lines() {
            let digits = leading_digits(line);
            let n = digits.chars().count();
            // 手机号（台湾 09xxxxxxxx / 大陆 1xxxxxxxxxx）不是台胞证号；
            // 备注列里的「0919495826 - TOUR LEADER」不能把 8 位前导数字当成台胞证。
            let phone_like = (n == 10 && digits.starts_with("09"))
                || (n == 11 && digits.starts_with('1'));
            if phone_like {
                continue;
            }
            if n == 9 || n == 13 {
                if passport.is_none() {
                    passport = Some((digits.chars().take(9).collect(), i));
                }
                continue;
            }
            if taibao.is_none() && n >= 6 {
                taibao = Some((digits.chars().take(8).collect(), i));
                continue;
            }
            if passport.is_none() {
                if let Some(no) = passport_token(line) {
                    passport = Some((no, i));
                }
            }
        }
    }
    if let Some((no, at)) = taibao {
        return (no, DOC_TYPE, at);
    }
    match passport {
        Some((no, at)) => (no, DOC_TYPE_PASSPORT, at),
        None => (String::new(), DOC_TYPE, 0),
    }
}

/// 出生日期：优先「同一格里还有台湾身份证字号」的那一格——生日和证号本来就是同一列；
/// 没有证号的模板才退回「行内第一个 1920–2022 年的日期」。
/// 护照/台胞证的签发日、有效期都在 2018 年以后，挤在一行里也不会认错。
fn birth_of_row(row: &[String]) -> Option<(usize, String)> {
    for (i, cell) in row.iter().enumerate() {
        if tw_id_gender(cell).is_some() {
            for (_, _, iso) in dates_in(cell) {
                if let Some((y, _, _)) = iso_to_ymd(&iso) {
                    if (1920..=2022).contains(&y) {
                        return Some((i, iso));
                    }
                }
            }
        }
    }
    for (i, cell) in row.iter().enumerate() {
        for (_, _, iso) in dates_in(cell) {
            if let Some((y, _, _)) = iso_to_ymd(&iso) {
                if (1920..=2022).contains(&y) {
                    return Some((i, iso));
                }
            }
        }
    }
    None
}

/// 称谓里的性别：MR / MS / MRS 可能带点也可能不带点（Excel 导出的 PDF 常是 MR、MS），
/// 也兼容旧模板里 `MR.CHEN` 这种点和姓名之间没有空格的写法。
fn gender_from_title(cell: &str) -> Option<&'static str> {
    for tok in cell.split_whitespace() {
        let up = tok
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.')
            .to_ascii_uppercase();
        if up == "MR" || up == "MISTER" || up == "MASTER" || up.starts_with("MR.") {
            return Some("男");
        }
        if up == "MS" || up == "MRS" || up == "MISS" || up.starts_with("MS.") || up.starts_with("MRS.") {
            return Some("女");
        }
    }
    None
}

/// 一格纯英文姓名：去掉 MR./MS. 称谓后，整格只由字母（可带 - ' /）组成才算。
/// 单独一格的 F/M（性别列）只有一个字母，不算姓名。
fn name_like_tokens(cell: &str) -> Option<Vec<String>> {
    let mut parts: Vec<String> = Vec::new();
    for line in cell.lines() {
        for tok in line.split_whitespace() {
            let cleaned = tok.trim_matches(|c: char| {
                !c.is_ascii_alphanumeric() && c != '-' && c != '\'' && c != '/'
            });
            if cleaned.is_empty() {
                continue;
            }
            if cleaned.chars().any(|c| c.is_ascii_digit()) {
                return None;
            }
            let up = cleaned.to_ascii_uppercase();
            if matches!(
                up.as_str(),
                "MR" | "MS" | "MRS" | "MISS" | "DR" | "MISTER" | "MASTER"
            ) {
                continue;
            }
            if !cleaned
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '-' || c == '\'' || c == '/')
            {
                return None;
            }
            parts.push(cleaned.to_string());
        }
    }
    let letters: usize = parts
        .iter()
        .map(|p| p.chars().filter(|c| c.is_ascii_alphabetic()).count())
        .sum();
    if letters >= 2 {
        Some(parts)
    } else {
        None
    }
}

/// 英文姓名：Excel 分房表常把 Lastname / Firstname 拆成两列（LUU | THUY UYEN VY），
/// 生日列之前的姓名格按顺序拼起来，称谓列（MR/MS）和性别列（F/M）自动跳过。
fn combined_english_name(row: &[String], birth_at: usize) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for cell in row.iter().take(birth_at) {
        if let Some(tokens) = name_like_tokens(cell) {
            parts.extend(tokens);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// 姓名：先找带 MR./MS. 的格子（中英文挤在一格最常见）；再找「中文 + 英文人名」同格
/// 但没称谓的（PDF 导出的名单）；再找整格就是 2–5 个汉字的独立姓名列；
/// 最后退到纯英文姓名（MR/MS 单独一列的英文分房表）。
/// 生日列及之前的格才算姓名候选，备注列里「兩小床」「早齋」这类词不会被当成名字。
fn name_of_row(row: &[String], birth_at: usize) -> String {
    for cell in row {
        let up = cell.to_ascii_uppercase();
        if up.contains("MR.") || up.contains("MS.") || up.contains("MRS.") {
            if let Some(name) = chinese_name_in(cell) {
                return name;
            }
        }
    }
    for cell in row {
        if has_latin_word(cell) {
            if let Some(name) = chinese_name_in(cell) {
                return name;
            }
        }
    }
    for cell in row.iter().take(birth_at + 1) {
        let flat: String = cell.chars().filter(|c| !c.is_whitespace()).collect();
        let n = flat.chars().count();
        // 2–5 个汉字就是姓名；单字（男/女）在长度这一步就被排除了。
        // 注意别看字面排除「男/女」——「陳英男」这种真名字会被误伤。
        if (2..=5).contains(&n) && flat.chars().all(is_cjk) {
            return flat;
        }
    }
    if let Some(name) = combined_english_name(row, birth_at) {
        return name;
    }
    let cell = row.get(birth_at).cloned().unwrap_or_default();
    name_and_gender(&cell).0
}

/// 性别：先看有没有「男 / 女」字（有的社写在序号格里：01⏎男）；
/// 没有就看英文名的 MR / MS（带不带点都认，金驛、Excel 导出的分房表常用）。
fn gender_of_row(row: &[String]) -> String {
    for cell in row {
        for line in cell.lines() {
            for tok in line.split_whitespace() {
                if tok == "男" || tok == "女" {
                    return tok.to_string();
                }
            }
        }
    }
    for cell in row {
        if let Some(g) = gender_from_title(cell) {
            return g.to_string();
        }
    }
    // 单独一列的 F / M（Excel 英文分房表，表头常写 Gender (F/M)）
    for cell in row {
        let t = cell.trim();
        if t.eq_ignore_ascii_case("F") || t.eq_ignore_ascii_case("FEMALE") {
            return "女".to_string();
        }
        if t.eq_ignore_ascii_case("M") || t.eq_ignore_ascii_case("MALE") {
            return "男".to_string();
        }
    }
    String::new()
}

/// 性别从台湾身份证字号兜底：字母 + 1/2 + 8 位数字，第二位 1=男、2=女。
/// PDF 导出的名单常常没有性别列、也没有 MR./MS.，但身份证字号都在。
fn tw_id_gender(cell: &str) -> Option<String> {
    let b = cell.as_bytes();
    let mut i = 0usize;
    while i + 10 <= b.len() {
        if b[i].is_ascii_uppercase()
            && (b[i + 1] == b'1' || b[i + 1] == b'2')
            && b[i + 2..i + 10].iter().all(|c| c.is_ascii_digit())
        {
            let tail_ok = match b.get(i + 10) {
                Some(c) => !c.is_ascii_alphanumeric(),
                None => true,
            };
            if tail_ok {
                return Some(if b[i + 1] == b'1' { "男" } else { "女" }.to_string());
            }
        }
        i += 1;
    }
    None
}

/// 剥掉台湾身份证字号（1 大写字母 + 1/2 + 8 位数字，如 S121878880）
fn strip_tw_id(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < b.len() {
        if b[i].is_ascii_uppercase()
            && i + 9 < b.len()
            && (b[i + 1] == b'1' || b[i + 1] == b'2')
            && b[i + 2..i + 10].iter().all(|c| c.is_ascii_digit())
        {
            let tail_ok = match b.get(i + 10) {
                Some(c) => !c.is_ascii_alphanumeric(),
                None => true,
            };
            if tail_ok {
                i += 10;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out.trim().to_string()
}

/// 备注：证件格右边、既不是日期也不是证件号的格子（「不吃羊」这类）。
/// 备註列里常写的台湾身份证字号先剥掉，剩下的才是真备注。
fn remark_of_row(row: &[String], permit_at: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for cell in row.iter().skip(permit_at + 1) {
        let cleaned = strip_tw_id(cell);
        if cleaned.is_empty() || !dates_in(&cleaned).is_empty() {
            continue;
        }
        // 又一个证件号/护照号的格子（行首就是六七位数字，后面没有别的内容）当备注没意义，跳过；
        // 但「0919495826 - TOUR LEADER」这种手机号后面还跟着文字的备注要保留。
        let looks_like_doc_no = cleaned
            .lines()
            .next()
            .map(|l| {
                let digits = leading_digits(l);
                if digits.chars().count() < 6 {
                    return false;
                }
                let rest = l.trim().strip_prefix(digits.as_str()).unwrap_or("").trim();
                rest.chars()
                    .all(|c| c.is_ascii_digit() || c == '/' || c == '.' || c == '-')
            })
            .unwrap_or(false);
        if looks_like_doc_no {
            continue;
        }
        let text = cleaned
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<&str>>()
            .join(" ");
        // 证件列右边的年龄（50）、国籍代码（MY）、保险是否（YES/NO）不是备注
        let up = text.to_ascii_uppercase();
        let is_age = text.chars().all(|c| c.is_ascii_digit()) && text.len() <= 3;
        let is_flag = up == "YES" || up == "NO";
        let is_country = text.len() == 2 && text.chars().all(|c| c.is_ascii_uppercase());
        if text.is_empty() || is_age || is_flag || is_country {
            continue;
        }
        // Excel 表尾偶尔多出一列单字标记（瑋 / 玉 / 笙…），不是客人备注
        if text.chars().count() == 1 && text.chars().all(is_cjk) {
            continue;
        }
        // 纯大写字母数字的预订编号（PNR，如 JN0G42）不是备注
        let is_pnr = (5..=8).contains(&text.len())
            && text.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && text.chars().any(|c| c.is_ascii_digit())
            && text.chars().any(|c| c.is_ascii_alphabetic());
        if is_pnr {
            continue;
        }
        out.push(text);
    }
    out.join(" ")
}

/// 出发日：优先「期間 / 出發日期」后面那个日期；
/// 没有就找航班表（表头有「日期」「班機」）的第一行——金驛那家的分房表只在航班表里写出发日。
/// 都不能直接取全文第一个日期：表头还有「日期:2026/11/11」这种打印日期。
fn departure_of(tables: &[Vec<Vec<String>>]) -> Option<DepDate> {
    for table in tables {
        for row in table {
            for cell in row {
                for kw in [
                    "期間", "期间", "間", "间", "PERIOD", "Period", "出發", "出发", "去程",
                ] {
                    if let Some(at) = cell.find(kw) {
                        if let Some((_, _, iso)) = dates_in(&cell[at..]).into_iter().next() {
                            return iso_to_ymd(&iso);
                        }
                    }
                }
            }
        }
    }
    for table in tables {
        let mut after_header = false;
        for row in table {
            let has_date = row.iter().any(|c| c.contains("日期"));
            let has_flight = row.iter().any(|c| c.contains("班機") || c.contains("航班"));
            if has_date && has_flight {
                after_header = true;
                continue;
            }
            if after_header {
                for cell in row {
                    if let Some((_, _, iso)) = dates_in(cell).into_iter().next() {
                        return iso_to_ymd(&iso);
                    }
                }
            }
        }
    }
    tour_date_of(tables)
}

/// 团号里的出发日：`261116CKG08DNX` → 26/11/16，`CKG08CA261213HA` → 26/12/13，
/// `CCT10261031A` → 26/10/31。整段里找第一组能当 YYMMDD 的 6 位数字。
/// 只有在表头和航班表都取不到日期时才用，避免把别的 6 位数认成日期。
fn tour_date_of(tables: &[Vec<Vec<String>>]) -> Option<DepDate> {
    for table in tables {
        for row in table {
            for cell in row {
                let up = cell.to_ascii_uppercase();
                if !(up.contains("團號")
                    || up.contains("团号")
                    || up.contains("TOUR:")
                    || up.contains("TOUR：")
                    || up.contains("TOUR "))
                {
                    continue;
                }
                let bytes = cell.as_bytes();
                let mut i = 0usize;
                while i + 6 <= bytes.len() {
                    if bytes[i].is_ascii_digit() {
                        let seg = &bytes[i..i + 6];
                        if seg.iter().all(|c| c.is_ascii_digit()) {
                            let yy: i32 = std::str::from_utf8(&seg[0..2]).ok()?.parse().ok()?;
                            let m: i32 = std::str::from_utf8(&seg[2..4]).ok()?.parse().ok()?;
                            let d: i32 = std::str::from_utf8(&seg[4..6]).ok()?.parse().ok()?;
                            let y = 2000 + yy;
                            if (2000..=2099).contains(&y)
                                && (1..=12).contains(&m)
                                && (1..=31).contains(&d)
                            {
                                return Some((y, m, d as u32));
                            }
                        }
                    }
                    i += 1;
                }
            }
        }
    }
    None
}

fn iso_to_ymd(iso: &str) -> Option<DepDate> {
    let mut it = iso.split('-');
    let y = it.next()?.parse::<i32>().ok()?;
    let m = it.next()?.parse::<i32>().ok()?;
    let d = it.next()?.parse::<u32>().ok()?;
    Some((y, m, d))
}

/// 「58岁5个月」：按出发日的周岁 + 整月
pub(crate) fn age_text(birth: &str, at: DepDate) -> String {
    let Some((by, bm, bd)) = iso_to_ymd(birth) else {
        return String::new();
    };
    let mut months = (at.0 - by) * 12 + (at.1 - bm);
    if at.2 < bd {
        months -= 1;
    }
    if months < 0 {
        return String::new();
    }
    let years = months / 12;
    let rest = months % 12;
    if rest == 0 {
        format!("{}岁", years)
    } else {
        format!("{}岁{}个月", years, rest)
    }
}

/// 有的 .doc 其实是网页：Word「另存为 Web 頁面」或订位系统直接导出的 HTML，
/// 认文件头比看扩展名靠谱。
pub(crate) fn looks_html(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    if text.contains("<html") || text.contains("<!doctype") || text.contains("<table") {
        return true;
    }
    // UTF-16 BOM（Word「另存为 Web 頁面」或订位系统直接导出的伪 .doc 常见）：
    // ASCII 标签在 UTF-16LE 里是「字符 + 00」，按纯 UTF-8 丢标签后再判会漏判，
    // 从而落到 OLE 解析并报 "Invalid CFB file"。
    if head.starts_with(b"\xff\xfe") || head.starts_with(b"\xfe\xff") {
        return true;
    }
    false
}

#[allow(dead_code)]
fn close_cell(row: &mut Vec<String>, cell: &mut Option<String>) {
    if let Some(c) = cell.take() {
        row.push(c);
    }
}

fn close_row<T>(table: &mut Vec<Vec<T>>, row: &mut Vec<T>) {
    if !row.is_empty() {
        table.push(std::mem::take(row));
    }
}

fn close_cell_html(row: &mut Vec<HtmlCell>, cell: &mut Option<(String, usize, usize)>) {
    if let Some((text, rs, cs)) = cell.take() {
        row.push(HtmlCell { text, rs, cs });
    }
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while let Some(at) = s[i..].find('&') {
        out.push_str(&s[i..i + at]);
        let rest = &s[i + at..];
        let Some(end) = rest.find(';') else {
            out.push_str(rest);
            i = s.len();
            break;
        };
        let ent = &rest[1..end];
        let rep = match ent {
            "nbsp" => Some(' '),
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent.strip_prefix('#').and_then(|num| {
                let code = match num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => num.parse::<u32>().ok(),
                };
                code.and_then(char::from_u32)
            }),
        };
        match rep {
            Some(c) => out.push(c),
            None => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        i += at + end + 1;
    }
    out.push_str(&s[i..]);
    out
}

/// 解析标签属性里的整数（rowspan / colspan），缺省为 1。
fn attr_int(tag: &str, key: &str) -> usize {
    let lower = tag.to_ascii_lowercase();
    let Some(at) = lower.find(key) else { return 1 };
    let rest = &lower[at + key.len()..];
    let rest = rest.trim_start_matches(|c: char| c == '=' || c.is_whitespace());
    let rest = rest.trim_start_matches(|c: char| c == '"' || c == '\'');
    rest.chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse::<usize>()
        .unwrap_or(1)
}

/// 把一行的原始格按 rowspan / colspan 铺成完整网格，向下延续的合并格从左列占位。
fn expand_row(row: &[HtmlCell], occupied: &mut Vec<(usize, usize, String)>) -> Vec<String> {
    let mut grid: Vec<String> = Vec::new();
    let mut col = 0usize;
    let mut src = 0usize;
    while src < row.len() {
        // 跳过被上一行 rowspan 占住的列，补上空格
        while occupied.iter().any(|(c, _, _)| *c == col) {
            let Some(idx) = occupied.iter().position(|(c, _, _)| *c == col) else { break };
            let (_, _, v) = occupied[idx].clone();
            grid.push(v);
            occupied[idx].1 -= 1;
            if occupied[idx].1 == 0 {
                occupied.remove(idx);
            }
            col += 1;
        }
        let HtmlCell { text, rs, cs } = row[src].clone();
        src += 1;
        for k in 0..cs {
            if k == 0 {
                grid.push(text.clone());
            } else {
                grid.push(String::new());
            }
            if rs > 1 {
                occupied.push((col + k, rs - 1, text.clone()));
            }
        }
        col += cs;
    }
    // 行尾剩余的 rowspan 占位
    let mut c = col;
    while let Some(idx) = occupied.iter().position(|(x, _, _)| *x == c) {
        let (_, _, v) = occupied[idx].clone();
        grid.push(v);
        occupied[idx].1 -= 1;
        if occupied[idx].1 == 0 {
            occupied.remove(idx);
        }
        c += 1;
    }
    grid
}

#[derive(Clone)]
struct HtmlCell {
    text: String,
    rs: usize,
    cs: usize,
}

/// HTML 伪装的 .doc（另存为「Web 頁面」的分房表）→ 表格。
/// 只认 table / tr / td / th / br，其它标签跳过；单元格里的 <br> 当换行；
/// rowspan / colspan 合并格会向下、向右补全，避免缺列导致整行错位。
pub(crate) fn tables_from_html(html: &str) -> Vec<Vec<Vec<String>>> {
    let bytes = html.as_bytes();
    let mut tables: Vec<Vec<Vec<HtmlCell>>> = Vec::new();
    let mut table: Vec<Vec<HtmlCell>> = Vec::new();
    let mut row: Vec<HtmlCell> = Vec::new();
    let mut cell: Option<(String, usize, usize)> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel) = html[i..].find('>') else { break };
            let tag = &html[i + 1..i + rel];
            i += rel + 1;
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '/')
                .collect::<String>()
                .to_ascii_lowercase();
            match name.as_str() {
                "table" => {
                    if closing {
                        close_cell_html(&mut row, &mut cell);
                        close_row(&mut table, &mut row);
                        if !table.is_empty() {
                            tables.push(std::mem::take(&mut table));
                        }
                    }
                }
                "tr" => {
                    close_cell_html(&mut row, &mut cell);
                    close_row(&mut table, &mut row);
                }
                "td" | "th" => {
                    close_cell_html(&mut row, &mut cell);
                    if !closing {
                        let rs = attr_int(tag, "rowspan");
                        let cs = attr_int(tag, "colspan");
                        cell = Some((String::new(), rs, cs));
                    }
                }
                "br" | "p" | "div" => {
                    if let Some(c) = cell.as_mut() {
                        c.0.push('\n');
                    }
                }
                _ => {}
            }
        } else {
            let next = html[i..].find('<').map(|k| i + k).unwrap_or(html.len());
            if let Some(c) = cell.as_mut() {
                c.0.push_str(&html[i..next]);
            }
            i = next;
        }
    }
    close_cell_html(&mut row, &mut cell);
    close_row(&mut table, &mut row);
    if !table.is_empty() {
        tables.push(table);
    }

    let mut out: Vec<Vec<Vec<String>>> = Vec::new();
    for table in tables {
        let mut occupied: Vec<(usize, usize, String)> = Vec::new();
        let mut rows: Vec<Vec<String>> = Vec::new();
        for raw in table {
            let grid = expand_row(&raw, &mut occupied);
            let cells: Vec<String> = grid
                .into_iter()
                .map(|c| {
                    decode_entities(&c)
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect::<Vec<String>>()
                        .join("\n")
                })
                .collect();
            if cells.iter().any(|c| !c.is_empty()) {
                rows.push(cells);
            }
        }
        if !rows.is_empty() {
            out.push(rows);
        }
    }
    out
}

/// .doc（Word 97-2003）的正文原始字符流 → 表格。
///
/// .doc 里没有 XML 表格，靠控制字符表达结构：单个 0x07 是单元格结束，
/// 连续的 0x07 0x07 是行结束，0x0D / 0x0B 是格内换行。
/// 所以先把「格内换行」单独标出来（\u{0B}），再把 0x07 切成行列，
/// 最后把行内的 \u{0B} 还原成换行——每个单元格里的多行文字（英文名 ⏎ 中文名 ⏎ 证件号）
/// 就跟 docx 里读出来的一模一样了。
#[allow(dead_code)]
pub(crate) fn tables_from_doc_stream(raw: &str) -> Vec<Vec<Vec<String>>> {
    const LINE: char = '\u{0B}';
    let mut text = String::with_capacity(raw.len());
    let mut fields: Vec<bool> = Vec::new(); // false=域指令, true=域结果
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{13}' => {
                fields.push(false);
                continue;
            }
            '\u{14}' => {
                if let Some(last) = fields.last_mut() {
                    *last = true;
                }
                continue;
            }
            '\u{15}' => {
                fields.pop();
                continue;
            }
            _ => {}
        }
        if fields.iter().any(|in_result| !*in_result) {
            continue; // 域指令内容不输出
        }
        match c {
            '\r' | '\u{0B}' => text.push(LINE),
            '\u{07}' => {
                if chars.peek() == Some(&'\u{07}') {
                    chars.next();
                    text.push('\n'); // 行结束
                } else {
                    text.push('\t'); // 单元格结束
                }
            }
            '\u{A0}' => text.push(' '),
            '\u{1E}' => text.push('-'),
            '\t' | '\n' => text.push(c),
            c if (c as u32) < 0x20 => {}
            c => text.push(c),
        }
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let cells: Vec<String> = line
            .split('\t')
            .map(|cell| {
                cell.split(LINE)
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<&str>>()
                    .join("\n")
            })
            .collect();
        if cells.iter().any(|c| !c.is_empty()) {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        Vec::new()
    } else {
        // 整体当成一张表：分房表的表头行只有一格，规则层会自己跳过
        vec![rows]
    }
}

/// 没有 w:tbl 表格的 docx：老版本「文件格式转换」把 .doc 表格拍平成了
/// `a | b | c`（或制表符分隔）的普通段落。按段落还原成行：
/// - 含出生年份的段落就是一位客人所在行；
/// - 紧跟着的效期 / 备注续行（没有 MR./MS.、不是序号开头）并回上一位客人那一行，
///   这样备註列里的 T/L 等信息不会丢。
pub(crate) fn tables_from_flat_paragraphs(lines: &[String]) -> Vec<Vec<Vec<String>>> {
    let is_birth_year = |iso: &str| {
        iso_to_ymd(iso)
            .map(|(y, _, _)| (1920..=2022).contains(&y))
            .unwrap_or(false)
    };
    let has_birth = |cells: &[String]| {
        cells.iter().any(|c| {
            dates_in(c)
                .iter()
                .any(|(_, _, iso)| is_birth_year(iso))
        })
    };
    let starts_new_row = |cells: &[String]| {
        cells.iter().any(|c| {
            let up = c.to_ascii_uppercase();
            if up.contains("MR.") || up.contains("MS.") || up.contains("MRS.") {
                return true;
            }
            let t = c.trim();
            !t.is_empty() && t.chars().count() <= 4 && t.chars().all(|ch| ch.is_ascii_digit())
        })
    };

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut guest_row: Option<usize> = None;
    for line in lines {
        let sep = if line.contains('|') {
            '|'
        } else if line.contains('\t') {
            '\t'
        } else {
            '\0'
        };
        let cells: Vec<String> = if sep == '\0' {
            vec![line.trim().to_string()]
        } else {
            line.split(sep).map(|c| c.trim().to_string()).collect()
        };
        if !cells.iter().any(|c| !c.is_empty()) {
            continue;
        }
        if has_birth(&cells) {
            guest_row = Some(rows.len());
            rows.push(cells);
            continue;
        }
        let can_append = match guest_row {
            Some(pi) => rows.len() == pi + 1 && !starts_new_row(&cells),
            None => false,
        };
        if can_append {
            if let Some(pi) = guest_row {
                rows[pi].extend(cells);
            }
        } else {
            guest_row = None;
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        Vec::new()
    } else {
        vec![rows]
    }
}

/// 把一个分房表文档里的全部表格（按出现顺序）解析成客人列表。
/// 不按列号取字段，而是按内容认：中文姓名格、像生日的日期、8 位台胞证号、男/女或 MR./MS.。
/// 各社模板列数、列序、是否省略空单元格都不一样，按内容认才不会一换模板就空表。
pub(crate) fn collect_guests(tables: &[Vec<Vec<String>>]) -> (Vec<Guest>, Option<DepDate>) {
    let at = departure_of(tables);

    let mut guests = Vec::new();
    for table in tables {
        for row in table {
            // 表头行、标题行、航班表都没有「像生日」的日期，靠这一步挡掉
            let Some((birth_at, birth)) = birth_of_row(row) else {
                continue;
            };
            let name = name_of_row(row, birth_at);
            if name.is_empty() {
                continue;
            }
            let (doc_no, doc_type, permit_at) = permit_of_row(row);
            let mut gender = gender_of_row(row);
            if gender.is_empty() {
                gender = row.iter().find_map(|c| tw_id_gender(c)).unwrap_or_default();
            }
            guests.push(Guest {
                name,
                gender,
                birth,
                doc_type: doc_type.to_string(),
                doc_no,
                remark: remark_of_row(row, permit_at),
            });
        }
    }
    (guests, at)
}

pub(crate) fn build_table(guests: &[Guest], at: DepDate) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(guests.len() + 1);
    rows.push(HEADER.iter().map(|s| s.to_string()).collect());
    for g in guests {
        rows.push(vec![
            g.name.clone(),
            g.gender.clone(),
            g.birth.clone(),
            if g.doc_type.is_empty() {
                DOC_TYPE.to_string()
            } else {
                g.doc_type.clone()
            },
            g.doc_no.clone(),
            age_text(&g.birth, at),
            g.remark.clone(),
        ]);
    }
    rows
}

// ============== xlsx（OOXML 工作表）→ 二维表 ==============
//
// 分房表的 Excel 模板与 Word 一样，最终都归到「表 → 行 → 单元格（格内换行用 \n）」。
// 这里只做 OOXML 的搬运：共享字符串（含富文本多 run）、内联字符串、公式缓存值、
// 日期序列号（按 styles.xml 的 cellXfs 判断是否日期格式）、合并单元格向下补全。

/// 取标签属性 `key="value"`（要求 key 前是空白或 `<`，避免 `r` 误命中别的属性）
pub(crate) fn xml_attr(tag: &str, key: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let pat = format!("{}=\"", key);
    let mut from = 0usize;
    while let Some(rel) = tag[from..].find(&pat) {
        let pos = from + rel;
        let boundary = pos == 0
            || matches!(
                bytes[pos - 1],
                b' ' | b'\t' | b'\r' | b'\n' | b'<' | b'/'
            );
        if boundary {
            let start = pos + pat.len();
            let end = tag[start..].find('"')? + start;
            return Some(decode_entities(&tag[start..end]));
        }
        from = pos + pat.len();
    }
    None
}

/// 收集 XML 中所有 `<name ...>` 的起始标签字符串（按出现顺序）
pub(crate) fn xml_tags(xml: &str, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let pat = format!("<{}", name);
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find(&pat) {
        let s = pos + rel;
        let after = xml.as_bytes().get(s + pat.len()).copied().unwrap_or(b'>');
        if !matches!(after, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
            pos = s + pat.len();
            continue;
        }
        let Some(k) = xml[s..].find('>') else { break };
        let end = s + k + 1;
        out.push(xml[s..end].to_string());
        pos = end;
    }
    out
}

/// 取 XML 片段里所有 `<t>` 文本（富文本多个 run 直接拼起来；跳过 `<rPh>` 注音）
fn collect_t_text(body: &str) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    let mut in_rph = false;
    while i < body.len() {
        let Some(rel) = body[i..].find('<') else { break };
        let s = i + rel;
        let Some(k) = body[s..].find('>') else { break };
        let end = s + k + 1;
        let raw = &body[s + 1..end - 1];
        let closing = raw.starts_with('/');
        let name_part = raw.trim_start_matches('/');
        let self_closing = name_part.trim_end().ends_with('/');
        let name = name_part
            .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or("");
        if name == "rPh" {
            in_rph = !closing && !self_closing;
            i = end;
            continue;
        }
        if !closing && !self_closing && !in_rph && name == "t" {
            let Some(rel_end) = body[end..].find("</t>") else {
                i = end;
                continue;
            };
            let text_end = end + rel_end;
            out.push_str(&decode_entities(&body[end..text_end]));
            i = text_end + 4;
            continue;
        }
        i = end;
    }
    out
}

/// 取第一个 `<name>...</name>` 的内部文本
fn first_tag_text(body: &str, name: &str) -> Option<String> {
    let pat = format!("<{}", name);
    let mut pos = 0usize;
    while let Some(rel) = body[pos..].find(&pat) {
        let s = pos + rel;
        let after = body.as_bytes().get(s + pat.len()).copied().unwrap_or(b'>');
        if !matches!(after, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
            pos = s + pat.len();
            continue;
        }
        let end = body[s..].find('>')? + s + 1;
        if body[s..end].ends_with("/>") {
            return Some(String::new());
        }
        let close_pat = format!("</{}>", name);
        let close = body[end..].find(&close_pat)? + end;
        return Some(decode_entities(&body[end..close]));
    }
    None
}

fn parse_cell_ref(r: &str) -> Option<(usize, usize)> {
    let mut col = 0usize;
    let mut row = 0usize;
    let mut seen_letter = false;
    let mut seen_digit = false;
    for ch in r.chars() {
        if ch.is_ascii_alphabetic() {
            if seen_digit {
                return None;
            }
            seen_letter = true;
            col = col * 26 + (ch.to_ascii_uppercase() as usize - 'A' as usize + 1);
        } else if ch.is_ascii_digit() {
            seen_digit = true;
            row = row * 10 + (ch as u8 - b'0') as usize;
        } else {
            break;
        }
    }
    if !seen_letter || !seen_digit || col == 0 || row == 0 {
        return None;
    }
    Some((row - 1, col - 1))
}

fn parse_range(r: &str) -> Option<(usize, usize, usize, usize)> {
    let (a, b) = r.split_once(':')?;
    let (r1, c1) = parse_cell_ref(a)?;
    let (r2, c2) = parse_cell_ref(b)?;
    Some((r1.min(r2), c1.min(c2), r1.max(r2), c1.max(c2)))
}

/// xl/sharedStrings.xml → 字符串表（每个 `<si>` 里可能有多个富文本 run）
pub(crate) fn parse_shared_strings(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find("<si") {
        let s = pos + rel;
        let after = xml.as_bytes().get(s + 3).copied().unwrap_or(b'>');
        if !matches!(after, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
            pos = s + 3;
            continue;
        }
        let Some(k) = xml[s..].find('>') else { break };
        let head_end = s + k + 1;
        if xml[s..head_end].ends_with("/>") {
            out.push(String::new());
            pos = head_end;
            continue;
        }
        let Some(rel_close) = xml[head_end..].find("</si>") else { break };
        let close = head_end + rel_close;
        out.push(collect_t_text(&xml[head_end..close]));
        pos = close + 5;
    }
    out
}

fn clean_fmt_code(code: &str) -> String {
    let mut cleaned = String::new();
    let mut quoted = false;
    let mut bracket = false;
    let mut escape = false;
    for c in code.chars() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' => escape = true,
            '"' => quoted = !quoted,
            '[' => bracket = true,
            ']' => bracket = false,
            _ if quoted || bracket => {}
            _ => cleaned.push(c.to_ascii_lowercase()),
        }
    }
    cleaned
}

fn numfmt_is_date(id: u32, custom: &HashMap<u32, String>) -> bool {
    const BUILTIN_DATE: &[u32] = &[
        14, 15, 16, 17, 22, 27, 28, 29, 30, 31, 36, 45, 46, 47, 50, 51, 52, 53, 54, 55, 56, 57,
        58,
    ];
    if BUILTIN_DATE.contains(&id) {
        return true;
    }
    custom
        .get(&id)
        .map(|c| {
            let cleaned = clean_fmt_code(c);
            (cleaned.contains('y') || cleaned.contains('d')) && cleaned.contains('m')
        })
        .unwrap_or(false)
}

/// xl/styles.xml → 每个 cellXfs 下标是否为日期格式
pub(crate) fn parse_date_styles(xml: &str) -> Vec<bool> {
    let mut custom: HashMap<u32, String> = HashMap::new();
    for tag in xml_tags(xml, "numFmt") {
        if let (Some(id), Some(code)) = (xml_attr(&tag, "numFmtId"), xml_attr(&tag, "formatCode"))
        {
            if let Ok(id) = id.parse::<u32>() {
                custom.insert(id, code);
            }
        }
    }
    let mut out = Vec::new();
    let Some(open) = xml.find("<cellXfs") else { return out };
    let after = xml.as_bytes().get(open + 8).copied().unwrap_or(b'>');
    if !matches!(after, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
        return out;
    }
    let Some(k) = xml[open..].find('>') else { return out };
    let tag_end = open + k + 1;
    if xml[open..tag_end].ends_with("/>") {
        return out;
    }
    let Some(rel_close) = xml[tag_end..].find("</cellXfs>") else { return out };
    let close = tag_end + rel_close;
    let content = &xml[tag_end..close];
    let mut pos = 0usize;
    while let Some(rel) = content[pos..].find("<xf") {
        let s = pos + rel;
        let a = content.as_bytes().get(s + 3).copied().unwrap_or(b'>');
        if !matches!(a, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
            pos = s + 3;
            continue;
        }
        let Some(k) = content[s..].find('>') else { break };
        let head_end = s + k + 1;
        let head = &content[s..head_end];
        let id = xml_attr(head, "numFmtId")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);
        out.push(numfmt_is_date(id, &custom));
        if head.ends_with("/>") {
            pos = head_end;
        } else if let Some(rc) = content[head_end..].find("</xf>") {
            pos = head_end + rc + 5;
        } else {
            break;
        }
    }
    out
}

/// 公历日期（自 1970-01-01 起的天数）→ (年, 月, 日)
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Excel 日期序列号 → YYYY-MM-DD（1900 日期系统，1970-01-01 的序列号是 25569）
fn excel_serial_to_iso(serial: f64) -> Option<String> {
    if !serial.is_finite() || serial <= 0.0 {
        return None;
    }
    let days = serial.floor() as i64;
    if days < 61 {
        return None;
    }
    let (y, m, d) = civil_from_days(days - 25_569);
    if !(1900..=2200).contains(&y) {
        return None;
    }
    Some(format!("{:04}-{:02}-{:02}", y, m, d))
}

fn normalize_cell_text(s: &str) -> String {
    let norm = s.replace("\r\n", "\n").replace('\r', "\n");
    norm.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<&str>>()
        .join("\n")
}

fn xlsx_cell_text(
    body: &str,
    kind: &str,
    style: usize,
    shared: &[String],
    date_xfs: &[bool],
) -> String {
    match kind {
        "s" => first_tag_text(body, "v")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .and_then(|i| shared.get(i).cloned())
            .unwrap_or_default(),
        "inlineStr" => collect_t_text(body),
        "str" | "e" => first_tag_text(body, "v").unwrap_or_default(),
        "b" => match first_tag_text(body, "v").unwrap_or_default().trim() {
            "1" => "TRUE".to_string(),
            "0" => "FALSE".to_string(),
            _ => String::new(),
        },
        _ => {
            let raw = first_tag_text(body, "v").unwrap_or_default();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return String::new();
            }
            if date_xfs.get(style).copied().unwrap_or(false) {
                if let Ok(serial) = trimmed.parse::<f64>() {
                    if let Some(iso) = excel_serial_to_iso(serial) {
                        return iso;
                    }
                }
            }
            trimmed.to_string()
        }
    }
}

/// 一张工作表 XML → 行 × 列的二维字符串表（合并单元格向下补全）
pub(crate) fn xlsx_sheet_table(
    sheet_xml: &str,
    shared: &[String],
    date_xfs: &[bool],
) -> Vec<Vec<String>> {
    let mut cells: HashMap<(usize, usize), String> = HashMap::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let bytes = sheet_xml.as_bytes();
    let mut pos = 0usize;
    let mut next_row = 0usize;
    while let Some(rel) = sheet_xml[pos..].find("<row") {
        let s = pos + rel;
        let after = bytes.get(s + 4).copied().unwrap_or(b'>');
        if !matches!(after, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
            pos = s + 4;
            continue;
        }
        let Some(k) = sheet_xml[s..].find('>') else { break };
        let head_end = s + k + 1;
        let head = &sheet_xml[s..head_end];
        if head.ends_with("/>") {
            pos = head_end;
            continue;
        }
        let row_idx = xml_attr(head, "r")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|v| v - 1)
            .unwrap_or(next_row);
        let Some(rel_close) = sheet_xml[head_end..].find("</row>") else { break };
        let close = head_end + rel_close;
        let row_body = &sheet_xml[head_end..close];
        let mut cpos = 0usize;
        let mut last_col: Option<usize> = None;
        while let Some(crel) = row_body[cpos..].find("<c") {
            let cs = cpos + crel;
            let cafter = row_body.as_bytes().get(cs + 2).copied().unwrap_or(b'>');
            if !matches!(cafter, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
                cpos = cs + 2;
                continue;
            }
            let Some(ck) = row_body[cs..].find('>') else { break };
            let ch_end = cs + ck + 1;
            let chead = &row_body[cs..ch_end];
            let self_closing = chead.ends_with("/>");
            let (cend, cbody) = if self_closing {
                (ch_end, "")
            } else {
                match row_body[ch_end..].find("</c>") {
                    Some(x) => {
                        let e = ch_end + x;
                        (e + 4, &row_body[ch_end..e])
                    }
                    None => (row_body.len(), &row_body[ch_end..]),
                }
            };
            let (r_idx, col_idx) = match xml_attr(chead, "r").and_then(|v| parse_cell_ref(&v)) {
                Some((rr, cc)) => (rr, cc),
                None => (
                    row_idx,
                    last_col.map(|c| c + 1).unwrap_or(0),
                ),
            };
            last_col = Some(col_idx);
            if !self_closing {
                let kind = xml_attr(chead, "t").unwrap_or_default();
                let style = xml_attr(chead, "s")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let text = normalize_cell_text(&xlsx_cell_text(
                    cbody, &kind, style, shared, date_xfs,
                ));
                if !text.is_empty() {
                    cells.insert((r_idx, col_idx), text);
                    max_row = max_row.max(r_idx);
                    max_col = max_col.max(col_idx);
                }
            }
            cpos = cend;
        }
        next_row = row_idx + 1;
        pos = close + 6;
    }

    let mut merges: Vec<(usize, usize, usize, usize)> = Vec::new();
    for tag in xml_tags(sheet_xml, "mergeCell") {
        if let Some(r) = xml_attr(&tag, "ref") {
            if let Some(rect) = parse_range(&r) {
                max_row = max_row.max(rect.2);
                max_col = max_col.max(rect.3);
                merges.push(rect);
            }
        }
    }
    if cells.is_empty() && merges.is_empty() {
        return Vec::new();
    }
    let mut grid = vec![vec![String::new(); max_col + 1]; max_row + 1];
    for ((r, c), v) in cells {
        if let Some(row) = grid.get_mut(r) {
            if let Some(cell) = row.get_mut(c) {
                *cell = v;
            }
        }
    }
    // 纵向合并（房号、房型、整组备注）把左上角的值补到下面每一行；
    // 横向合并只在左上角保留一份，避免同一行里重复记成多条备注。
    for (r1, c1, r2, c2) in merges {
        if r2 <= r1 {
            continue;
        }
        let value = grid
            .get(r1)
            .and_then(|row| row.get(c1))
            .cloned()
            .unwrap_or_default();
        if value.is_empty() {
            continue;
        }
        for r in r1..=r2 {
            if let Some(row) = grid.get_mut(r) {
                for c in c1..=c2 {
                    if let Some(cell) = row.get_mut(c) {
                        if cell.is_empty() {
                            *cell = value.clone();
                        }
                    }
                }
            }
        }
    }
    grid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(room: &str, seq: &str, person: &str, permit: &str, remark: &str) -> Vec<String> {
        vec![
            room.to_string(),
            seq.to_string(),
            person.to_string(),
            permit.to_string(),
            remark.to_string(),
        ]
    }

    #[test]
    fn utf16_bom_is_html() {
        // UTF-16 LE 编码的 `<html`：FF FE 3C 00 68 00 74 00 6D 00 6C 00
        let le: Vec<u8> = [0xFF, 0xFE]
            .iter()
            .copied()
            .chain("<html".encode_utf16().flat_map(|u| u.to_le_bytes()))
            .collect();
        assert!(looks_html(&le));
        // UTF-16 BE BOM 同样按网页认
        let be: Vec<u8> = [0xFE, 0xFF]
            .iter()
            .copied()
            .chain("<table".encode_utf16().flat_map(|u| u.to_be_bytes()))
            .collect();
        assert!(looks_html(&be));
    }

    #[test]
    fn html_rowspan_fills_missing_cell() {
        // 第一人格房号 rowspan=2；第二人少一个 td，补全后生日列不能被护照列挤掉。
        let html = concat!(
            "<table>",
            "<tr><td rowspan=2>01</td><td>001</td><td>MR. A 黃 一</td><td>369493521</td>",
            "<td>2025/09/22 2035/09/22</td><td>1981/04/11 H122680706</td><td></td></tr>",
            "<tr><td>002</td><td>MS. B 羅 二</td><td>369493517</td>",
            "<td>2025/09/22 2035/09/22</td><td>1982/09/10 J222072396</td><td></td></tr>",
            "</table>"
        );
        let tables = tables_from_html(html);
        let rows = &tables[0];
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 7);
        assert_eq!(rows[1].len(), 7, "第二人应补齐到 7 列");
        assert_eq!(rows[1][0], "01", "房号格由 rowspan 向下延续");
        assert!(rows[1][5].contains("1982/09/10"), "生日应落在第 6 列，未被护照挤位");
        let (guests, _) = collect_guests(&tables);
        assert_eq!(guests.len(), 2, "两行都应认出客人");
    }

    #[test]
    fn splits_name_and_gender() {
        let cell = "MS. \u{a0}PU/HUI CHU\n卜 惠珠\u{a0}\u{a0}女\u{a0}\u{a0}\nK220949519\u{a0}1967/08/29";
        let (name, gender) = name_and_gender(cell);
        assert_eq!(name, "卜 惠珠");
        assert_eq!(gender, "女");
        assert_eq!(birth_of_row(&[cell.to_string()]).unwrap().1, "1967-08-29");
        assert_eq!(id_no_in(cell).unwrap(), "K220949519");
    }

    #[test]
    fn reads_permit_cell() {
        let cell = "367106945\n2034/11/14".to_string();
        let permit = "08053830\n2031/07/26".to_string();
        // 9 位是护照，8 位才是台胞证
        let (no, kind, at) = permit_of_row(&[cell, permit]);
        assert_eq!(no, "08053830");
        assert_eq!(kind, DOC_TYPE);
        assert_eq!(at, 1);
    }

    /// 只有护照列的分房表（1213 型）：9 位按护照出，不能截成 8 位当台胞证
    #[test]
    fn passport_only_row_stays_nine_digits() {
        let row = vec![
            "01".to_string(),
            "001".to_string(),
            "MR. HUANG/CHIH CHING 黃 志清".to_string(),
            "369493521".to_string(),
            "2025/09/22 2035/09/22".to_string(),
            "1981/04/11 H122680706".to_string(),
        ];
        let (no, kind, _) = permit_of_row(&row);
        assert_eq!(no, "369493521");
        assert_eq!(kind, DOC_TYPE_PASSPORT);
        assert_eq!(birth_of_row(&row).unwrap().1, "1981-04-11");
        assert_eq!(name_of_row(&row, 5), "黃 志清");
    }

    /// 姓名与英文名挤在同一格（CCT / 1213 型），括号里的「領隊」不能进姓名
    #[test]
    fn name_from_merged_cell() {
        let row = vec![
            "".to_string(),
            "TL".to_string(),
            "001".to_string(),
            "胡 尹力(領隊)\nMS. HU/YIN LEE".to_string(),
            "F2228738091974/06/17(52)".to_string(),
            "027971122029/04/14".to_string(),
        ];
        assert_eq!(name_of_row(&row, 4), "胡 尹力");
        assert_eq!(gender_of_row(&row), "女");
        let (no, kind, _) = permit_of_row(&row);
        assert_eq!((no.as_str(), kind), ("02797112", DOC_TYPE));
        assert_eq!(birth_of_row(&row).unwrap().1, "1974-06-17");
    }

    /// PDF 导出的名单没有性别列、也没有 MR./MS.，从身份证字号第二位判性别
    #[test]
    fn gender_from_id_when_no_column() {
        let row = vec![
            "01".to_string(),
            "鄭惠霞".to_string(),
            "1979.10.26 S222786061".to_string(),
            "06766931 02 2029.11.12".to_string(),
        ];
        assert_eq!(gender_of_row(&row), "");
        assert_eq!(row.iter().find_map(|c| tw_id_gender(c)).unwrap(), "女");
        assert_eq!(name_of_row(&row, 2), "鄭惠霞");
        assert_eq!(birth_of_row(&row).unwrap().1, "1979-10-26");
        assert_eq!(permit_of_row(&row).0, "06766931");
    }

    #[test]
    fn concatenated_permit_takes_first_eight() {
        // 有的社把号码和日期挤成一行，还有写成 10 位的
        assert_eq!(permit_of_row(&["067164992024/03/152029/03/14".to_string()]).0, "06716499");
        assert_eq!(permit_of_row(&["0335786802\n2030.07.03".to_string()]).0, "03357868");
    }

    /// 出发日的三种来源：抬头 PERIOD、航班表、团号里的 YYMMDD
    #[test]
    fn departure_from_period_flights_and_tour_code() {
        let period = vec![vec![vec![
            "PAX:18 + 0 PERIOD:2026/12/13 ～ 2026/12/20 TYPE: 標準".to_string(),
        ]]];
        assert_eq!(departure_of(&period), Some((2026, 12, 13)));

        let tour = vec![vec![vec![
            "團號：CCT10261031A".to_string(),
            "10/31  CX495  TPE/HKG  1320/1525".to_string(),
        ]]];
        assert_eq!(departure_of(&tour), Some((2026, 10, 31)), "CCT10261031A → 2026/10/31");

        let pdf = vec![vec![vec!["團號: 261116CKG08DNX".to_string()]]];
        assert_eq!(departure_of(&pdf), Some((2026, 11, 16)));
    }

    #[test]
    fn age_counts_whole_months() {
        assert_eq!(age_text("1967-08-29", (2026, 12, 4)), "59岁3个月");
        // 差一天不满整月时退一个月
        assert_eq!(age_text("1968-01-30", (2026, 12, 4)), "58岁10个月");
        // 正好整年
        assert_eq!(age_text("1959-04-03", (2026, 4, 3)), "67岁");
    }

    #[test]
    fn departure_skips_print_date() {
        let tables = vec![vec![vec![
            "團 號:CKG00261204A | ADH重慶 | 日期:2026/11/11".to_string(),
            "人　數：20 + 0   期　間：2026/12/04～2026/12/11   分房類別：標準".to_string(),
        ]]];
        assert_eq!(departure_of(&tables), Some((2026, 12, 4)));
        // 没有「期間」时退到航班表：表头有 日期/班機，下一行才是出发日
        let flights = vec![vec![
            vec!["日期".to_string(), "班機".to_string(), "出發地".to_string()],
            vec!["2026.11.19".to_string(), "NX657".to_string(), "高雄".to_string()],
        ]];
        assert_eq!(departure_of(&flights), Some((2026, 11, 19)));
    }

    #[test]
    fn skips_title_and_header_rows() {
        let tables = vec![
            vec![vec!["ROOMING LIST FOR 志沂旅遊".to_string()]],
            vec![
                vec![
                    "房號".to_string(),
                    "序號".to_string(),
                    "英 文 姓 名中文姓名 / 性別身份證字號 / 出生日期".to_string(),
                    "台 胞 證 號發 證 日 期有 效 日 期".to_string(),
                    "備 註".to_string(),
                ],
                row(
                    "01",
                    "001",
                    "MS.  PU/HUI CHU\n卜 惠珠  女  \nK220949519 1967/08/29",
                    "06716499\n2024/03/15\n2029/03/14",
                    "",
                ),
            ],
        ];
        let (guests, _) = collect_guests(&tables);
        assert_eq!(guests.len(), 1);
        assert_eq!(guests[0].name, "卜 惠珠");
        assert_eq!(guests[0].doc_no, "06716499");
    }

    /// .doc 的控制字符流：单个 0x07 切格、0x07 0x07 切行、0x0D 是格内换行
    #[test]
    fn reads_doc_control_stream() {
        let raw = concat!(
            "ROOMING LIST FOR 志沂旅遊\r",
            "人　數：20 + 0   期　間：2026/12/04～2026/12/11   分房類別：標準\r",
            "房號\x07序號\x07英 文 姓 名\r中文姓名 / 性別\r身份證字號 / 出生日期\x07",
            "台 胞 證 號\r發 證 日 期\r有 效 日 期\x07備 註\x07\x07",
            "01\x07001\x07MS.  PU/HUI CHU\r卜 惠珠　女\rK220949519 1967/08/29\x07",
            "06716499\r2024/03/15\r2029/03/14\x07\x07",
            "\x07\x07002\x07MR.  CHEN/HUNG KANG\r陳宏康　男\rA123456789 1975/02/28\x07",
            "01234567\r2023/05/06\r2028/05/05\x07T/L 0932-667108\x07\x07",
        );
        let tables = tables_from_doc_stream(raw);
        let (guests, at) = collect_guests(&tables);
        assert_eq!(at, Some((2026, 12, 4)));
        assert_eq!(guests.len(), 2);
        assert_eq!(guests[0].name, "卜 惠珠");
        assert_eq!(guests[0].gender, "女");
        assert_eq!(guests[0].birth, "1967-08-29");
        assert_eq!(guests[0].doc_no, "06716499");
        assert_eq!(guests[1].name, "陳宏康");
        assert_eq!(guests[1].doc_no, "01234567");
        assert_eq!(guests[1].remark, "T/L 0932-667108");
    }

    /// 各家社的模板差别很大：姓名单独一列、性别塞在序号格、日期用点、有没有护照列……
    /// 这些都必须靠内容认，不能靠列号。
    #[test]
    fn reads_split_column_templates() {
        // 雲海：姓名与生日分列，性别在序号格里，左护照（9 位）右台胞证（8 位），备註列是身份证字号
        let yunhai = vec![vec![
            "01".to_string(),
            "01\n男".to_string(),
            "陳福添".to_string(),
            "CHEN\nFU TIEN".to_string(),
            "1961/12/01".to_string(),
            "367106945\n2034/11/14".to_string(),
            "08053830\n2031/07/26".to_string(),
            "S121878880".to_string(),
        ]];
        let (guests, _) = collect_guests(&[yunhai]);
        assert_eq!(guests.len(), 1);
        assert_eq!(guests[0].name, "陳福添");
        assert_eq!(guests[0].gender, "男");
        assert_eq!(guests[0].birth, "1961-12-01");
        assert_eq!(guests[0].doc_no, "08053830");

        // 金驛：没有性别列，靠 MR./MS.；日期用点分隔；号码 10 位；备注「不吃羊」
        let jinyi = vec![vec![
            String::new(),
            "陳英男".to_string(),
            "MR. CHEN/IN NAN".to_string(),
            "1940.12.23".to_string(),
            "0117697305\n2028.07.12".to_string(),
            "不吃羊".to_string(),
        ]];
        let (guests, _) = collect_guests(&[jinyi]);
        assert_eq!(guests.len(), 1);
        assert_eq!(guests[0].name, "陳英男", "名字里带「男」不能被当成性别格");
        assert_eq!(guests[0].gender, "男");
        assert_eq!(guests[0].birth, "1940-12-23");
        assert_eq!(guests[0].doc_no, "01176973");
        assert_eq!(guests[0].remark, "不吃羊");
    }

    /// Excel 导出的英文分房表：称谓单独一列、英文月份日期、字母开头的护照号、
    /// 证件列右边还带年龄 / 国籍 / 保险列，备注只留真正的备注和餐食
    #[test]
    fn reads_english_rooming_row() {
        let table: Vec<Vec<String>> = vec![
            vec!["NO", "TITLE", "NAME", "ROOM\nTYPE", "NO", "PPT NO\nNO", "EXPIRY", "D.O.B", "AGE", "NAL", "INS", "REMARK", "MEAL"],
            vec!["1", "MR", "WONG HOI SIONG", "", "", "A56539086", "01-Aug-27", "14-Sep-76", "50", "MY", "YES", "", "NO BEEF & LAMB"],
            vec!["2", "MS", "FONG SOK CHING", "TRP 01 (3 SGL)", "", "A62046500", "29-Jan-30", "16-Mar-80", "46", "MY", "YES", "COMPANY BOSSES", "NO BEEF & LAMB"],
        ]
        .into_iter()
        .map(|r| r.into_iter().map(String::from).collect())
        .collect();
        let (guests, _) = collect_guests(&[table]);
        assert_eq!(guests.len(), 2);
        assert_eq!(guests[0].name, "WONG HOI SIONG");
        assert_eq!(guests[0].gender, "男");
        assert_eq!(guests[0].birth, "1976-09-14");
        assert_eq!(guests[0].doc_type, DOC_TYPE_PASSPORT);
        assert_eq!(guests[0].doc_no, "A56539086");
        assert_eq!(guests[0].remark, "NO BEEF & LAMB");
        assert_eq!(guests[1].name, "FONG SOK CHING");
        assert_eq!(guests[1].gender, "女");
        assert_eq!(guests[1].birth, "1980-03-16");
        assert_eq!(guests[1].doc_no, "A62046500");
        assert_eq!(guests[1].remark, "COMPANY BOSSES NO BEEF & LAMB");
    }

    /// 真实分房表回归：设了 ROOM_DOCX 环境变量才跑（读 docx 那部分在 mod.rs，这里只验规则）。
    #[test]
    #[ignore]
    fn parses_real_rooming_cells() {
        let Ok(cells_path) = std::env::var("ROOM_CELLS") else {
            return;
        };
        let raw = std::fs::read_to_string(&cells_path).unwrap();
        let mut tables: Vec<Vec<Vec<String>>> = Vec::new();
        for tbl in raw.split("|TBL|") {
            let mut rows: Vec<Vec<String>> = Vec::new();
            for r in tbl.split("|ROW|") {
                if r.trim().is_empty() {
                    continue;
                }
                let cells = r
                    .split("|CELL|")
                    .map(|c| c.replace("\\n", "\n"))
                    .collect::<Vec<String>>();
                rows.push(cells);
            }
            if !rows.is_empty() {
                tables.push(rows);
            }
        }
        let (guests, at) = collect_guests(&tables);
        let at = at.unwrap();
        for (i, g) in guests.iter().enumerate() {
            println!(
                "{:02}\t{}\t{}\t{}\t{}\t{}\t{}",
                i + 1,
                g.name,
                g.gender,
                g.birth,
                g.doc_no,
                age_text(&g.birth, at),
                g.remark
            );
        }
        assert_eq!(guests.len(), 20);
    }

    /// xlsx 工作表：共享字符串多 run 拼接、内联字符串、日期序列号、纵向合并补全
    #[test]
    fn reads_xlsx_sheet_cells() {
        let shared_xml = concat!(
            "<sst><si><t>房號</t></si>",
            "<si><r><t>卜 </t></r><r><t>惠珠</t></r></si>",
            "<si><t>男</t></si></sst>"
        );
        let shared = parse_shared_strings(shared_xml);
        assert_eq!(shared, vec!["房號", "卜 惠珠", "男"]);

        let styles = concat!(
            "<styleSheet><numFmts count=\"1\"><numFmt numFmtId=\"176\" formatCode=\"yyyy\\-mm\\-dd\"/></numFmts>",
            "<cellXfs count=\"3\">",
            "<xf numFmtId=\"0\"/>",
            "<xf numFmtId=\"14\" applyNumberFormat=\"1\"/>",
            "<xf numFmtId=\"176\" applyNumberFormat=\"1\"/>",
            "</cellXfs></styleSheet>"
        );
        assert_eq!(parse_date_styles(styles), vec![false, true, true]);

        let sheet = concat!(
            "<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>",
            "<row r=\"1\"><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\" t=\"s\"><v>1</v></c><c r=\"C1\" t=\"inlineStr\"><is><t>男</t></is></c></row>",
            "<row r=\"2\"><c r=\"A2\" s=\"1\"><v>22630</v></c><c r=\"B2\" s=\"2\"><v>46141</v></c></row>",
            "</sheetData><mergeCells count=\"1\"><mergeCell ref=\"C1:C2\"/></mergeCells></worksheet>"
        );
        let grid = xlsx_sheet_table(sheet, &shared, &[false, true, true]);
        assert_eq!(grid.len(), 2);
        assert_eq!(grid[0][0], "房號");
        assert_eq!(grid[0][1], "卜 惠珠");
        assert_eq!(grid[0][2], "男");
        assert_eq!(grid[1][0], "1961-12-15", "日期格式的数字转成 YYYY-MM-DD");
        assert_eq!(grid[1][1], "2026-04-29");
        assert_eq!(grid[1][2], "男", "纵向合并格向下补全");
    }

    /// 天海模板：中文列 + 数值生日序列号 + 台胞证优先 + 备注过滤（单字标记列 / 手机号）
    #[test]
    fn reads_tianhai_excel_template() {
        let header = vec![
            "12/18-12/25  名 單 分 房 表  ".to_string(),
        ];
        let info = vec![
            "團號:AH261218KWE8C".to_string(),
            "".to_string(),
            "".to_string(),
            "".to_string(),
            "航 班:12/18去程CA410 19:20/23:05& 12/25回程CA409 15:25/18:20".to_string(),
            "".to_string(),
            "".to_string(),
            "".to_string(),
            "".to_string(),
            "".to_string(),
            "接機名稱:多彩貴州  文化交流考察8日".to_string(),
        ];
        let cols = vec![
            "房號", "NO", "性別", "姓名", "英文", "身份證字號", "生日", "護照號碼", "護照效期",
            "台胞證", "臺胞效期", "年齡", "房型 ", "餐食 ", "手機號碼", "",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<String>>();
        let g1 = vec![
            "1", "1", "男", "陳立人", "CHEN/LIH REN", "W100005962", "1961-12-15", "360698340",
            "2026-05-05", "11668195", "2028-08-05", "65", "二小床", "", "0909004770", "瑋",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<String>>();
        let g2 = vec![
            "1", "2", "女", "蔡美雪", "TSAI/MEI HSUEH", "N221883192", "1970-12-08", "363679992",
            "2026-05-05", "10344999", "2028-08-05", "56", "二小床", "", "0966785617", "瑋",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<String>>();
        let tables = vec![vec![header, info, cols, g1, g2]];
        let (guests, at) = collect_guests(&tables);
        assert_eq!(guests.len(), 2);
        assert_eq!(at, Some((2026, 12, 18)), "团号 AH261218KWE8C 里的出发日");
        assert_eq!(guests[0].name, "陳立人");
        assert_eq!(guests[0].gender, "男");
        assert_eq!(guests[0].birth, "1961-12-15");
        assert_eq!(guests[0].doc_type, DOC_TYPE);
        assert_eq!(guests[0].doc_no, "11668195");
        assert_eq!(age_text(&guests[0].birth, at.unwrap()), "65岁");
        assert!(guests[0].remark.contains("二小床"));
        assert!(!guests[0].remark.contains("0909004770"), "手机号列不进备注");
        assert!(!guests[0].remark.contains('瑋'), "表尾单字标记列不能进备注");
        assert_eq!(guests[1].name, "蔡美雪");
        assert_eq!(guests[1].gender, "女");
        assert_eq!(guests[1].doc_no, "10344999");
        assert!(!guests[1].remark.contains('瑋'));
    }

    /// GROUP B 模板：英文名拆成 Lastname / Firstname 两列、F/M 性别、字母开头护照号、
    /// NOTE/ROOM 进备注，PNR 和备注里的手机号不能被当成台胞证
    #[test]
    fn reads_groupb_excel_template() {
        let title = vec!["ROOMING LIST CODE TOUR : 261224-TK-TĐ-CTC-15PAX - GROUP B".to_string()];
        let info = vec!["PAX: 15 ADT + 1 TL".to_string()];
        let cols = vec![
            "No", "Lastname", "Firstname", "Gender (F/M)", "DOB (yyyy-MM-dd)", "Passport Number",
            "IssueDate (yyyy-MM-dd)", "ExpiryDate (yyyy-MM-dd)", "NOTE", "ROOM", "PNR",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<String>>();
        let g1 = vec![
            "1", "LUU", "THUY UYEN VY", "F", "1994-12-04", "P01455874", "2023-02-16",
            "2033-02-16", "0919495826 - TOUR LEADER", "", "JN0NB5",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<String>>();
        let g2 = vec![
            "3", "DOAN", "VIET THANG", "M", "1977-03-07", "C6481618", "2018-12-28",
            "2028-12-28", "3 rooms arranged next to each other", "TRIP 1\n(Kingsize + extra)",
            "JN0G42",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<String>>();
        let tables = vec![vec![title, info, cols, g1, g2]];
        let (guests, at) = collect_guests(&tables);
        assert_eq!(guests.len(), 2);
        assert_eq!(at, Some((2026, 12, 24)));
        assert_eq!(guests[0].name, "LUU THUY UYEN VY");
        assert_eq!(guests[0].gender, "女");
        assert_eq!(guests[0].birth, "1994-12-04");
        assert_eq!(guests[0].doc_type, DOC_TYPE_PASSPORT);
        assert_eq!(guests[0].doc_no, "P01455874");
        assert!(guests[0].remark.contains("TOUR LEADER"), "{}", guests[0].remark);
        assert!(!guests[0].remark.contains("JN0"), "PNR 不进备注");
        assert_eq!(guests[1].name, "DOAN VIET THANG");
        assert_eq!(guests[1].gender, "男");
        assert_eq!(guests[1].doc_no, "C6481618");
        assert!(guests[1].remark.contains("Kingsize + extra"));
        assert!(guests[1].remark.contains("3 rooms arranged"));
        assert!(!guests[1].remark.contains("JN0"));
    }
}