// 分房表的规则解析（纯函数，不依赖 Tauri / Windows API / 任何外部 crate）。
//
// 单独拆成文件有两个原因：
// 1. 规则本身值得单独读、单独测，跟「选文件、出表、发事件」这些外壳无关；
// 2. 这台机器上 tauri 的测试进程起不来（0xc0000139），把纯逻辑放在这里就能用
//    rustc 直接编一个 harness 指到本文件，拿真实分房表跑回归。

/// 证件以台胞证为准：类型写「台胞证」，号码取 8 位台胞证号（护照列 9 位不取）。
/// 要改回「护照」或换成别的口径，改这一处即可。
pub(crate) const DOC_TYPE: &str = "台胞证";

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
    pub doc_no: String,
    pub remark: String,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

/// 在 s 里找所有 YYYY/MM/DD、YYYY-MM-DD，返回 (起点字节, 终点字节, ISO 日期)
fn dates_in(s: &str) -> Vec<(usize, usize, String)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 10 <= b.len() {
        if b[i].is_ascii_digit() {
            if let Some((y, m, d)) = date_at(b, i) {
                out.push((i, i + 10, format!("{:04}-{:02}-{:02}", y, m, d)));
                i += 10;
                continue;
            }
        }
        i += 1;
    }
    out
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

/// 一格内某行开头的连续数字（台胞证号 / 护照号都靠它）
fn leading_digits(line: &str) -> String {
    line.trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect()
}

/// 台胞证号：优先取 8 位那一段（分房表里 8 位是台胞证，9 位是护照，10 位是加了检查位的写法）；
/// 没有 8 位时取第一个 ≥6 位的数字并截前 8 位（有的社把号码和有效期挤成一行）。
fn permit_of_row(row: &[String]) -> (String, usize) {
    let mut weak: Option<(String, usize)> = None;
    for (i, cell) in row.iter().enumerate() {
        for line in cell.lines() {
            let digits = leading_digits(line);
            let n = digits.chars().count();
            if n == 8 {
                return (digits, i);
            }
            if weak.is_none() && n >= 6 {
                weak = Some((digits.chars().take(8).collect(), i));
            }
        }
    }
    weak.unwrap_or_default()
}

/// 出生日期：行内第一个「年份像生日」的日期（1920–2022）。
/// 出发日、护照/台胞证有效期都在 2023 年以后，挤在一起也不会认错。
fn birth_of_row(row: &[String]) -> Option<(usize, String)> {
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

/// 姓名：先找「整格就是一个中文姓名」的格子（各社常见的独立姓名列）；
/// 找不到再回老模板——一格多行「英文名 ⏎ 中文姓名　性别 ⏎ 身份证字号 生日」，从生日那一格里取。
fn name_of_row(row: &[String], birth_at: usize) -> String {
    for cell in row {
        if cell.contains('\n') {
            continue;
        }
        let flat: String = cell.chars().filter(|c| !c.is_whitespace()).collect();
        let n = flat.chars().count();
        // 2–5 个汉字就是姓名；单字（男/女）在长度这一步就被排除了。
        // 注意别看字面排除「男/女」——「陳英男」这种真名字会被误伤。
        if (2..=5).contains(&n) && flat.chars().all(is_cjk) {
            return flat;
        }
    }
    let cell = row.get(birth_at).cloned().unwrap_or_default();
    name_and_gender(&cell).0
}

/// 性别：先看有没有「男 / 女」字（有的社写在序号格里：01⏎男）；
/// 没有就看英文名的 MR. / MS.（金驛那家的分房表没有性别列）。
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
        let up = cell.to_ascii_uppercase();
        if up.contains("MS.") || up.contains("MRS.") {
            return "女".to_string();
        }
        if up.contains("MR.") {
            return "男".to_string();
        }
    }
    String::new()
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
        // 又一个证件号/护照号的格子（行首就是六七位数字）当备注没意义，跳过
        if cleaned
            .lines()
            .next()
            .map(|l| leading_digits(l).chars().count() >= 6)
            .unwrap_or(false)
        {
            continue;
        }
        let text = cleaned
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<&str>>()
            .join(" ");
        if !text.is_empty() {
            out.push(text);
        }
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
                for kw in ["期間", "期间", "間", "间", "出發", "出发", "去程"] {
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
    text.contains("<html") || text.contains("<!doctype") || text.contains("<table")
}

fn close_cell(row: &mut Vec<String>, cell: &mut Option<String>) {
    if let Some(c) = cell.take() {
        row.push(c);
    }
}

fn close_row(table: &mut Vec<Vec<String>>, row: &mut Vec<String>) {
    if !row.is_empty() {
        table.push(std::mem::take(row));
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

/// HTML 伪装的 .doc（另存为「Web 頁面」的分房表）→ 表格。
/// 只认 table / tr / td / th / br，其它标签跳过；单元格里的 <br> 当换行。
pub(crate) fn tables_from_html(html: &str) -> Vec<Vec<Vec<String>>> {
    let bytes = html.as_bytes();
    let mut tables: Vec<Vec<Vec<String>>> = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell: Option<String> = None;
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
                        close_cell(&mut row, &mut cell);
                        close_row(&mut table, &mut row);
                        if !table.is_empty() {
                            tables.push(std::mem::take(&mut table));
                        }
                    }
                }
                "tr" => {
                    close_cell(&mut row, &mut cell);
                    close_row(&mut table, &mut row);
                }
                "td" | "th" => {
                    close_cell(&mut row, &mut cell);
                    if !closing {
                        cell = Some(String::new());
                    }
                }
                "br" | "p" | "div" => {
                    if let Some(c) = cell.as_mut() {
                        c.push('\n');
                    }
                }
                _ => {}
            }
        } else {
            let next = html[i..].find('<').map(|k| i + k).unwrap_or(html.len());
            if let Some(c) = cell.as_mut() {
                c.push_str(&html[i..next]);
            }
            i = next;
        }
    }
    close_cell(&mut row, &mut cell);
    close_row(&mut table, &mut row);
    if !table.is_empty() {
        tables.push(table);
    }

    let mut out: Vec<Vec<Vec<String>>> = Vec::new();
    for table in tables {
        let rows: Vec<Vec<String>> = table
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|c| {
                        decode_entities(&c)
                            .lines()
                            .map(|l| l.trim().to_string())
                            .filter(|l| !l.is_empty())
                            .collect::<Vec<String>>()
                            .join("\n")
                    })
                    .collect::<Vec<String>>()
            })
            .filter(|row: &Vec<String>| row.iter().any(|c| !c.is_empty()))
            .collect();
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
            let (doc_no, permit_at) = permit_of_row(row);
            guests.push(Guest {
                name,
                gender: gender_of_row(row),
                birth,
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
            DOC_TYPE.to_string(),
            g.doc_no.clone(),
            age_text(&g.birth, at),
            g.remark.clone(),
        ]);
    }
    rows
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
        let (no, at) = permit_of_row(&[cell, permit]);
        assert_eq!(no, "08053830");
        assert_eq!(at, 1);
    }

    #[test]
    fn concatenated_permit_takes_first_eight() {
        // 有的社把号码和日期挤成一行，还有写成 10 位的
        assert_eq!(permit_of_row(&["067164992024/03/152029/03/14".to_string()]).0, "06716499");
        assert_eq!(permit_of_row(&["0335786802\n2030.07.03".to_string()]).0, "03357868");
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
}