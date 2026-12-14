//! 文档日期格式统一：把 Word / Excel 里出现的日期改成同一种写法。
//!
//! 只动日期文字本身，其余内容原样保留：
//!   - docx：改写 w:t 里的日期文本。同一段里被拆成多个 run 的日期会先拼回去，
//!     改完再写回原来的 run，不动样式、不动域代码；
//!   - xlsx：改写共享字符串 / 内联字符串里的日期文本，并把日期单元格的数字格式
//!     换成目标格式（只动日期单元格自己的样式索引，不影响共用同一 xf 的其它单元格）；
//!   - doc / xls：先用随包的文档转换组件转成 docx / xlsx，再走上面的链路
//!     （旧版二进制格式没法原地改文本，输出只能是新格式）。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use tauri::AppHandle;

use super::zip_min::{read_zip, write_zip, OutEntry};

fn tr(zh: &str, en: &str) -> String {
    crate::i18n::t(zh, en)
}

// ---------------- 目标格式 ----------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateFormat {
    Dash,     // 2024-01-05
    Slash,    // 2024/01/05
    Dot,      // 2024.01.05
    CnShort,  // 2024年1月5日
    CnPadded, // 2024年01月05日
}

/// 前端展示与传参用的格式串见 `parse_format`；这里不重复维护一份常量。
pub fn parse_format(s: &str) -> Option<DateFormat> {
    match s {
        "yyyy-MM-dd" => Some(DateFormat::Dash),
        "yyyy/MM/dd" => Some(DateFormat::Slash),
        "yyyy.MM.dd" => Some(DateFormat::Dot),
        "yyyy年M月d日" => Some(DateFormat::CnShort),
        "yyyy年MM月dd日" => Some(DateFormat::CnPadded),
        _ => None,
    }
}

impl DateFormat {
    fn render(self, y: u32, m: u32, d: u32) -> String {
        match self {
            DateFormat::Dash => format!("{:04}-{:02}-{:02}", y, m, d),
            DateFormat::Slash => format!("{:04}/{:02}/{:02}", y, m, d),
            DateFormat::Dot => format!("{:04}.{:02}.{:02}", y, m, d),
            DateFormat::CnShort => format!("{}年{}月{}日", y, m, d),
            DateFormat::CnPadded => format!("{:02}年{:02}月{:02}日", y, m, d),
        }
    }

    /// Excel 数字格式代码。中文单位必须加引号，否则会被当成占位符。
    fn excel_code(self) -> &'static str {
        match self {
            DateFormat::Dash => "yyyy-mm-dd",
            DateFormat::Slash => "yyyy/mm/dd",
            DateFormat::Dot => "yyyy.mm.dd",
            DateFormat::CnShort => "yyyy\"年\"m\"月\"d\"日\"",
            DateFormat::CnPadded => "yyyy\"年\"mm\"月\"dd\"日\"",
        }
    }
}

// ---------------- 日期识别 ----------------

#[derive(Debug, PartialEq, Eq)]
struct Hit {
    start: usize, // 字符下标
    end: usize,
    y: u32,
    m: u32,
    d: u32,
}

fn digit_val(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        '０'..='９' => Some(c as u32 - '０' as u32),
        _ => None,
    }
}

// 日期里夹的空格：半角、全角、制表符，以及 Word / 网页导出常见的各种不换行空格
fn is_date_space(c: char) -> bool {
    matches!(
        c,
        ' ' | '\u{3000}' | '\t' | '\u{00A0}' | '\u{2007}' | '\u{2009}' | '\u{202F}'
    )
}

fn skip_space(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && is_date_space(chars[i]) {
        i += 1;
    }
    i
}

fn read_digits(chars: &[char], start: usize, min: usize, max: usize) -> Option<(u32, usize)> {
    let mut i = start;
    let mut val = 0u32;
    let mut n = 0usize;
    while n < max {
        match chars.get(i).and_then(|c| digit_val(*c)) {
            Some(d) => {
                val = val * 10 + d;
                i += 1;
                n += 1;
            }
            None => break,
        }
    }
    if n < min {
        None
    } else {
        Some((val, i))
    }
}

fn days_in_month(y: u32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// 从 i 开始匹配一个日期，返回 (结束位置, 年, 月, 日)
fn date_at(chars: &[char], i: usize) -> Option<Hit> {
    if i > 0 && digit_val(chars[i - 1]).is_some() {
        return None;
    }
    let (y, p) = read_digits(chars, i, 4, 4)?;
    if !(1800..=2100).contains(&y) {
        return None;
    }
    let p = skip_space(chars, p);
    let sep = *chars.get(p)?;

    let (m, q) = match sep {
        '年' => {
            let (m, q) = read_digits(chars, skip_space(chars, p + 1), 1, 2)?;
            let q = skip_space(chars, q);
            if chars.get(q) != Some(&'月') {
                return None;
            }
            (m, q + 1)
        }
        '-' | '－' | '/' | '／' | '.' | '．' => {
            let (m, q) = read_digits(chars, skip_space(chars, p + 1), 1, 2)?;
            let q = skip_space(chars, q);
            if chars.get(q) != Some(&sep) {
                return None;
            }
            (m, q + 1)
        }
        _ => return None,
    };

    let (d, mut r) = read_digits(chars, skip_space(chars, q), 1, 2)?;
    if sep == '年' {
        let unit = skip_space(chars, r);
        match chars.get(unit) {
            Some('日') | Some('号') => r = unit + 1,
            _ => return None,
        }
    }
    // 后面还跟着数字说明是更长的数字串（编号、电话等），不是日期
    if digit_val(*chars.get(r).unwrap_or(&' ')).is_some() {
        return None;
    }
    if m == 0 || m > 12 || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    Some(Hit {
        start: i,
        end: r,
        y,
        m,
        d,
    })
}

/// 日在前的写法：`16/05/1994`、`03.01.1996`、`05-16-1994`（年在最后四位）。
///
/// 真实文档里很常见（护照、出入境名单多为 日/月/年），必须认，否则整列日期都会被跳过。
/// 两项都 ≤12 时按 日/月 理解：中文与东南亚文档基本不用月/日；
/// 只要有一项 >12 就是无歧义的，按大小自动判定日与月。
fn date_at_day_first(chars: &[char], i: usize) -> Option<Hit> {
    if i > 0 && digit_val(chars[i - 1]).is_some() {
        return None;
    }
    let (a, p) = read_digits(chars, i, 1, 2)?;
    let p = skip_space(chars, p);
    let sep = *chars.get(p)?;
    if !matches!(sep, '-' | '－' | '/' | '／' | '.' | '．') {
        return None;
    }
    let (b, q) = read_digits(chars, skip_space(chars, p + 1), 1, 2)?;
    let q = skip_space(chars, q);
    if chars.get(q) != Some(&sep) {
        return None;
    }
    let (y, r) = read_digits(chars, skip_space(chars, q + 1), 4, 4)?;
    if !(1800..=2100).contains(&y) {
        return None;
    }
    // 后面还跟着数字说明是更长的数字串，不是日期
    if digit_val(*chars.get(r).unwrap_or(&' ')).is_some() {
        return None;
    }
    // 前两项里只要有一个大于 12，谁是月就确定了；都不大于 12 时按 日/月
    let (d, m) = if a > 12 && b <= 12 {
        (a, b)
    } else if b > 12 && a <= 12 {
        (b, a)
    } else {
        (a, b)
    };
    if m == 0 || m > 12 || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    Some(Hit {
        start: i,
        end: r,
        y,
        m,
        d,
    })
}

fn scan_dates(chars: &[char]) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        match date_at(chars, i).or_else(|| date_at_day_first(chars, i)) {
            Some(hit) => {
                i = hit.end;
                hits.push(hit);
            }
            None => i += 1,
        }
    }
    hits
}

// ---------------- XML 文本节点处理 ----------------

/// 一个 XML 文本节点的内文：解码后的字符串 + 每个字符对应的原始字节区间
struct TextNode {
    text: String,
    map: Vec<(usize, usize)>,
}

fn parse_entity(s: &str) -> Option<(char, usize)> {
    let mut semi = None;
    for (idx, c) in s.char_indices().take(12) {
        if c == ';' {
            semi = Some(idx);
            break;
        }
        if idx > 0 && !c.is_ascii() {
            return None;
        }
    }
    let semi = semi?;
    let body = &s[1..semi];
    let ch = match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
                char::from_u32(u32::from_str_radix(hex, 16).ok()?)?
            } else if let Some(dec) = body.strip_prefix('#') {
                char::from_u32(dec.parse::<u32>().ok()?)?
            } else {
                return None;
            }
        }
    };
    Some((ch, semi + 1))
}

/// 把 w:t / t 的原始内文解码成字符，并记录每个字符在原文里的字节位置
fn decode_span(raw: &str, base: usize) -> (String, Vec<(usize, usize)>) {
    let mut out = String::with_capacity(raw.len());
    let mut map = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        if let Some((ch, len)) = raw[i..].starts_with('&').then(|| parse_entity(&raw[i..])).flatten() {
            out.push(ch);
            map.push((base + i, base + i + len));
            i += len;
            continue;
        }
        let c = raw[i..].chars().next().unwrap();
        let n = c.len_utf8();
        out.push(c);
        map.push((base + i, base + i + n));
        i += n;
    }
    (out, map)
}

/// 把一组连续文本节点当一个整体找日期：命中后第一段放新日期，其余段删掉命中的字符。
fn flush_group(
    nodes: &mut Vec<TextNode>,
    fmt: DateFormat,
    edits: &mut Vec<(usize, usize, String)>,
    count: &mut usize,
) {
    if nodes.is_empty() {
        return;
    }
    let mut combined = String::new();
    let mut offsets = Vec::with_capacity(nodes.len());
    for node in nodes.iter() {
        offsets.push(combined.chars().count());
        combined.push_str(&node.text);
    }
    let chars: Vec<char> = combined.chars().collect();
    for hit in scan_dates(&chars) {
        let rendered = fmt.render(hit.y, hit.m, hit.d);
        let mut first = true;
        for (idx, node) in nodes.iter().enumerate() {
            let node_start = offsets[idx];
            let node_end = node_start + node.text.chars().count();
            let a = hit.start.max(node_start);
            let b = hit.end.min(node_end);
            if a >= b {
                continue;
            }
            let (raw_start, _) = node.map[a - node_start];
            let (_, raw_end) = node.map[b - node_start - 1];
            let rep = if first { rendered.clone() } else { String::new() };
            first = false;
            edits.push((raw_start, raw_end, rep));
        }
        *count += 1;
    }
    nodes.clear();
}

/// 按文本节点分组改写：遇到段落/换行/单元格等边界就把上一组结算掉，
/// 保证日期不会跨段、跨单元格拼接。
fn rewrite_text_groups(
    xml: &str,
    text_tag: &str,
    flush_tags: &[&str],
    skip_tag: Option<&str>,
    fmt: DateFormat,
) -> (String, usize) {
    let close_tag = format!("</{}>", text_tag);
    let skip_close = skip_tag.map(|s| format!("/{}", s));
    let mut nodes: Vec<TextNode> = Vec::new();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut count = 0usize;
    let mut skip_depth = 0i32;
    let mut pos = 0usize;

    while pos < xml.len() {
        let Some(rel) = xml[pos..].find('<') else {
            break;
        };
        let tag_start = pos + rel;
        let Some(gt) = xml[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + gt + 1;
        let raw_tag = &xml[tag_start + 1..tag_end - 1];
        let self_closing = raw_tag.ends_with('/');
        let body = raw_tag.trim_end_matches('/');
        let name = body.split_whitespace().next().unwrap_or("");

        if let Some(skip) = skip_tag {
            if name == skip && !self_closing {
                flush_group(&mut nodes, fmt, &mut edits, &mut count);
                skip_depth += 1;
                pos = tag_end;
                continue;
            }
            if skip_close.as_deref() == Some(name) {
                skip_depth = (skip_depth - 1).max(0);
                pos = tag_end;
                continue;
            }
        }
        if skip_depth > 0 {
            pos = tag_end;
            continue;
        }
        if flush_tags.contains(&name) {
            flush_group(&mut nodes, fmt, &mut edits, &mut count);
            pos = tag_end;
            continue;
        }
        if name == text_tag && !self_closing {
            if let Some(end_rel) = xml[tag_end..].find(&close_tag) {
                let inner_end = tag_end + end_rel;
                let (text, map) = decode_span(&xml[tag_end..inner_end], tag_end);
                nodes.push(TextNode { text, map });
                pos = inner_end + close_tag.len();
                continue;
            }
        }
        pos = tag_end;
    }
    flush_group(&mut nodes, fmt, &mut edits, &mut count);

    if edits.is_empty() {
        return (xml.to_string(), count);
    }
    edits.sort_by_key(|(start, _, _)| *start);
    let mut out = xml.to_string();
    for (start, end, rep) in edits.into_iter().rev() {
        out.replace_range(start..end, &rep);
    }
    (out, count)
}

// ---------------- docx ----------------

/// 可能带正文的部件（页眉页脚、脚注、批注都算）
fn is_word_text_part(name: &str) -> bool {
    if !name.starts_with("word/") || !name.ends_with(".xml") {
        return false;
    }
    let file = name.rsplit('/').next().unwrap_or("");
    matches!(
        file,
        "document.xml" | "footnotes.xml" | "endnotes.xml" | "comments.xml"
    ) || file.starts_with("header")
        || file.starts_with("footer")
        || name == "word/glossary/document.xml"
}

const DOCX_BOUNDARIES: [&str; 12] = [
    "w:p",
    "/w:p",
    "w:br",
    "w:cr",
    "w:tab",
    "w:tc",
    "/w:tc",
    "w:tr",
    "/w:tr",
    "w:txbxContent",
    "/w:txbxContent",
    "w:tbl",
];

fn rewrite_docx(
    src: &Path,
    dst: &Path,
    fmt: DateFormat,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32, &str),
) -> Result<usize, String> {
    let entries = read_zip(src)?;
    let total = entries.len().max(1);
    let mut packed = Vec::with_capacity(entries.len());
    let mut count = 0usize;

    for (i, entry) in entries.iter().enumerate() {
        if cancelled() {
            return Err("已取消".to_string());
        }
        progress(
            (95.0 * i as f32 / total as f32).min(95.0),
            &format!("{}/{}", i, total),
        );
        let data = if entry.is_dir() {
            Vec::new()
        } else {
            entry.bytes()?
        };
        // 非 UTF-8 的部件一律原样保留，避免解码出错把文档写坏
        let data = if is_word_text_part(&entry.name) {
            match std::str::from_utf8(&data) {
                Ok(xml) => {
                    let (new_xml, n) =
                        rewrite_text_groups(xml, "w:t", &DOCX_BOUNDARIES, None, fmt);
                    count += n;
                    new_xml.into_bytes()
                }
                Err(_) => data,
            }
        } else {
            data
        };
        packed.push(OutEntry {
            name: entry.name.clone(),
            data,
        });
    }

    write_zip(packed, dst)?;
    Ok(count)
}

// ---------------- xlsx ----------------

/// styles.xml 里的日期数字格式：内建 id + 自定义格式串
fn is_date_numfmt(id: u32, custom: &HashMap<u32, String>) -> bool {
    const BUILTIN_DATE: [u32; 15] = [14, 15, 16, 17, 22, 27, 28, 29, 30, 31, 36, 50, 51, 52, 53];
    if BUILTIN_DATE.contains(&id) {
        return true;
    }
    custom.get(&id).map(|c| code_is_date(c)).unwrap_or(false)
}

/// 格式串里同时出现 年/日 与 月 才当成日期（纯时间 h:mm 不算）
fn code_is_date(code: &str) -> bool {
    let cleaned = clean_code(code);
    let has = |ch: char| cleaned.contains(ch);
    (has('y') || has('d')) && has('m')
}

/// 去掉引号字面量、转义、`[...]` 段落后的纯格式串（小写）
fn clean_code(code: &str) -> String {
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

/// 原格式带时间（时/分/秒）时，追加到目标格式后面，避免把 09:30 显示成 00:00
fn code_time_part(code: &str) -> Option<&'static str> {
    let cleaned = clean_code(code);
    if !cleaned.contains('h') && !cleaned.contains('s') {
        return None;
    }
    let ampm = cleaned.contains('a');
    Some(match (cleaned.contains('s'), ampm) {
        (true, true) => " h:mm:ss AM/PM",
        (true, false) => " h:mm:ss",
        (false, true) => " h:mm AM/PM",
        (false, false) => " h:mm",
    })
}

fn attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{}=\"", key);
    let mut from = 0usize;
    while let Some(rel) = tag[from..].find(&needle) {
        let start = from + rel;
        // 必须是独立属性名（前一个字符是空白或 <tag）
        if start == 0 || !tag.as_bytes()[start - 1].is_ascii_alphanumeric() {
            let vstart = start + needle.len();
            let vend = vstart + tag[vstart..].find('"')?;
            return Some(&tag[vstart..vend]);
        }
        from = start + needle.len();
    }
    None
}

/// 改写一个元素开标签的属性值；没有该属性时插在标签名后面
fn set_attr(tag: &str, key: &str, val: &str) -> String {
    let head_end = tag.find('>').unwrap_or(tag.len());
    let (head, rest) = tag.split_at(head_end);
    let head = if attr(head, key).is_some() {
        let needle = format!("{}=\"", key);
        match head.find(&needle) {
            Some(p) => {
                let vstart = p + needle.len();
                let vend = vstart + head[vstart..].find('"').unwrap_or(0);
                format!("{}{}{}", &head[..vstart], val, &head[vend..])
            }
            None => head.to_string(),
        }
    } else {
        let name_end = head
            .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .unwrap_or(head.len());
        format!("{} {}=\"{}\"{}", &head[..name_end], key, val, &head[name_end..])
    };
    format!("{}{}", head, rest)
}

struct StyleCtx {
    /// 每个 cellXfs 下标是否为日期格式
    date_xfs: Vec<bool>,
    /// 每个 cellXfs 下标原有格式是否带时间（需要保留时分秒）
    time_xfs: Vec<Option<&'static str>>,
    /// 原始 cellXfs 元素（用于复制出新 xf）
    xfs_raw: Vec<String>,
    /// 旧下标 → 新下标
    remap: HashMap<usize, usize>,
    /// 新追加的 xf 元素
    appended: Vec<String>,
    /// 目标日期格式串（不含时间部分）
    base_code: String,
    /// 格式串 → numFmtId（文档原有 + 本次分配的）
    codes: HashMap<String, u32>,
    /// 下一个可用的 numFmtId
    next_id: u32,
    /// 需要新写进 numFmts 的格式（id, code）
    new_numfmts: Vec<(u32, String)>,
    styles: String,
}

fn parse_styles(xml: &str, fmt: DateFormat) -> Result<StyleCtx, String> {
    let mut custom: HashMap<u32, String> = HashMap::new();
    if let Some(p) = xml.find("<numFmts") {
        let end = xml[p..].find("</numFmts>").map(|r| p + r).unwrap_or(xml.len());
        let block = &xml[p..end];
        let mut from = 0usize;
        while let Some(rel) = block[from..].find("<numFmt") {
            let s = from + rel;
            let Some(gt) = block[s..].find('>') else { break };
            let elem = &block[s..s + gt + 1];
            if let (Some(id), Some(code)) = (attr(elem, "numFmtId"), attr(elem, "formatCode")) {
                if let Ok(id) = id.parse::<u32>() {
                    custom.insert(id, unescape_attr(code));
                }
            }
            from = s + gt + 1;
        }
    }

    let open = xml
        .find("<cellXfs")
        .ok_or_else(|| "xlsx 缺少 cellXfs".to_string())?;
    let tag_end = xml[open..]
        .find('>')
        .map(|r| open + r + 1)
        .ok_or_else(|| "cellXfs 标签损坏".to_string())?;
    let open_tag = &xml[open..tag_end];
    let close = xml[tag_end..]
        .find("</cellXfs>")
        .map(|r| tag_end + r)
        .ok_or_else(|| "cellXfs 未闭合".to_string())?;

    let mut xfs_raw = Vec::new();
    if !open_tag.ends_with("/>") {
        let content = &xml[tag_end..close];
        let mut pos = 0usize;
        while let Some(rel) = content[pos..].find("<xf") {
            let s = pos + rel;
            let after = content.as_bytes().get(s + 3).copied();
            if !matches!(after, Some(b' ') | Some(b'>') | Some(b'/') | Some(b'\t') | Some(b'\r') | Some(b'\n')) {
                pos = s + 3;
                continue;
            }
            let Some(gt) = content[s..].find('>') else { break };
            let head = &content[s..s + gt + 1];
            let end = if head.ends_with("/>") {
                s + gt + 1
            } else {
                match content[s..].find("</xf>") {
                    Some(r) => s + r + 5,
                    None => break,
                }
            };
            xfs_raw.push(content[s..end].to_string());
            pos = end;
        }
    }

    let date_xfs: Vec<bool> = xfs_raw
        .iter()
        .map(|xf| {
            let id = attr(xf, "numFmtId")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            is_date_numfmt(id, &custom)
        })
        .collect();

    let time_xfs: Vec<Option<&'static str>> = xfs_raw
        .iter()
        .map(|xf| {
            let id = attr(xf, "numFmtId")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            match custom.get(&id) {
                Some(c) => code_time_part(c),
                // 内建日期格式里只有 22 带时间
                None if id == 22 => Some(" h:mm"),
                None => None,
            }
        })
        .collect();

    let codes: HashMap<String, u32> = custom.into_iter().map(|(id, c)| (c, id)).collect();
    let next_id = codes.values().copied().max().unwrap_or(163).max(163) + 1;

    Ok(StyleCtx {
        date_xfs,
        time_xfs,
        xfs_raw,
        remap: HashMap::new(),
        appended: Vec::new(),
        base_code: fmt.excel_code().to_string(),
        codes,
        next_id,
        new_numfmts: Vec::new(),
        styles: xml.to_string(),
    })
}

fn unescape_attr(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// 复制一份日期 xf，把数字格式换成目标格式（原有时间部分保留）
fn remap_xf(ctx: &mut StyleCtx, old: usize) -> usize {
    if let Some(new) = ctx.remap.get(&old) {
        return *new;
    }
    let code = match ctx.time_xfs.get(old).copied().flatten() {
        Some(time) => format!("{}{}", ctx.base_code, time),
        None => ctx.base_code.clone(),
    };
    let id = match ctx.codes.get(&code) {
        Some(id) => *id,
        None => {
            let id = ctx.next_id;
            ctx.next_id += 1;
            ctx.codes.insert(code.clone(), id);
            ctx.new_numfmts.push((id, code));
            id
        }
    };
    let base = ctx.xfs_raw[old].clone();
    let mut xf = set_attr(&base, "numFmtId", &id.to_string());
    xf = set_attr(&xf, "applyNumberFormat", "1");
    // 与已生成的 xf 完全一致就直接复用，避免样式表里堆一堆重复项
    if let Some(pos) = ctx.appended.iter().position(|a| *a == xf) {
        let index = ctx.xfs_raw.len() + pos;
        ctx.remap.insert(old, index);
        return index;
    }
    let new_index = ctx.xfs_raw.len() + ctx.appended.len();
    ctx.appended.push(xf);
    ctx.remap.insert(old, new_index);
    new_index
}

/// 只改「有值的日期单元格」自己的 s 索引，共用该 xf 的其它单元格不动
fn remap_sheet(ctx: &mut StyleCtx, xml: &str) -> (String, usize) {
    let mut out = String::with_capacity(xml.len());
    let mut i = 0usize;
    let mut count = 0usize;
    while let Some(rel) = xml[i..].find("<c") {
        let start = i + rel;
        let after = xml.as_bytes().get(start + 2).copied();
        if !matches!(after, Some(b' ') | Some(b'>') | Some(b'/') | Some(b'\t') | Some(b'\r') | Some(b'\n')) {
            out.push_str(&xml[i..start + 2]);
            i = start + 2;
            continue;
        }
        let Some(gt) = xml[start..].find('>') else { break };
        let tag_end = start + gt + 1;
        let open_tag = &xml[start..tag_end];
        out.push_str(&xml[i..start]);

        if open_tag.ends_with("/>") {
            out.push_str(open_tag);
            i = tag_end;
            continue;
        }
        let body_end = match xml[tag_end..].find("</c>") {
            Some(r) => tag_end + r,
            None => {
                out.push_str(&xml[start..]);
                return (out, count);
            }
        };
        let body = &xml[tag_end..body_end];
        let style = attr(open_tag, "s").and_then(|v| v.parse::<usize>().ok());
        let kind = attr(open_tag, "t").unwrap_or("");
        let numeric = kind.is_empty() || kind == "n" || kind == "d";
        let has_value = body.contains("<v>") || body.contains("<v ");

        let mut new_open = open_tag.to_string();
        if let Some(old) = style {
            if numeric && has_value && ctx.date_xfs.get(old).copied().unwrap_or(false) {
                let new_index = remap_xf(ctx, old);
                new_open = replace_attr_value(open_tag, "s", &new_index.to_string());
                count += 1;
            }
        }
        out.push_str(&new_open);
        out.push_str(&xml[tag_end..body_end]);
        out.push_str("</c>");
        i = body_end + 4;
    }
    out.push_str(&xml[i..]);
    (out, count)
}

fn replace_attr_value(tag: &str, key: &str, val: &str) -> String {
    let needle = format!("{}=\"", key);
    let Some(p) = tag.find(&needle) else {
        return tag.to_string();
    };
    let vstart = p + needle.len();
    let Some(vend) = tag[vstart..].find('"').map(|r| vstart + r) else {
        return tag.to_string();
    };
    format!("{}{}{}", &tag[..vstart], val, &tag[vend..])
}

fn update_styles(ctx: &StyleCtx) -> Result<String, String> {
    if ctx.appended.is_empty() && ctx.new_numfmts.is_empty() {
        return Ok(ctx.styles.clone());
    }
    let mut xml = ctx.styles.clone();

    if !ctx.new_numfmts.is_empty() {
        let elems: String = ctx
            .new_numfmts
            .iter()
            .map(|(id, code)| {
                format!(
                    "<numFmt numFmtId=\"{}\" formatCode=\"{}\"/>",
                    id,
                    escape_attr(code)
                )
            })
            .collect();
        match xml.find("<numFmts") {
            Some(p) => {
                let tag_end = xml[p..]
                    .find('>')
                    .map(|r| p + r + 1)
                    .ok_or_else(|| "numFmts 标签损坏".to_string())?;
                let open_tag = &xml[p..tag_end];
                if open_tag.ends_with("/>") {
                    // 自闭合的 numFmts 没有子元素，直接换成带新项的新块
                    let replacement = format!(
                        "<numFmts count=\"{}\">{}</numFmts>",
                        ctx.new_numfmts.len(),
                        elems
                    );
                    xml.replace_range(p..tag_end, &replacement);
                } else {
                    if xml[tag_end..].find("</numFmts>").is_none() {
                        return Err("numFmts 未闭合".to_string());
                    }
                    let old_count = attr(open_tag, "count")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    let new_open = set_attr(
                        open_tag,
                        "count",
                        &(old_count + ctx.new_numfmts.len()).to_string(),
                    );
                    xml.replace_range(p..tag_end, &new_open);
                    let close = xml[tag_end..]
                        .find("</numFmts>")
                        .map(|r| tag_end + r)
                        .ok_or_else(|| "numFmts 未闭合".to_string())?;
                    xml.insert_str(close, &elems);
                }
            }
            None => {
                let sheet = xml
                    .find("<styleSheet")
                    .ok_or_else(|| "styles.xml 缺少 styleSheet".to_string())?;
                let tag_end = xml[sheet..]
                    .find('>')
                    .map(|r| sheet + r + 1)
                    .ok_or_else(|| "styleSheet 标签损坏".to_string())?;
                xml.insert_str(
                    tag_end,
                    &format!(
                        "<numFmts count=\"{}\">{}</numFmts>",
                        ctx.new_numfmts.len(),
                        elems
                    ),
                );
            }
        }
    }

    if !ctx.appended.is_empty() {
        let p = xml
            .find("<cellXfs")
            .ok_or_else(|| "xlsx 缺少 cellXfs".to_string())?;
        let tag_end = xml[p..]
            .find('>')
            .map(|r| p + r + 1)
            .ok_or_else(|| "cellXfs 标签损坏".to_string())?;
        let open_tag = &xml[p..tag_end];
        let additions = ctx.appended.join("");
        if open_tag.ends_with("/>") {
            let attrs = &open_tag["<cellXfs".len()..open_tag.len() - 2];
            let new_open = format!("<cellXfs{} count=\"{}\">", attrs, ctx.appended.len());
            xml.replace_range(p..tag_end, &format!("{}{}</cellXfs>", new_open, additions));
        } else {
            if xml[tag_end..].find("</cellXfs>").is_none() {
                return Err("cellXfs 未闭合".to_string());
            }
            let old_count = attr(open_tag, "count")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(ctx.xfs_raw.len());
            let new_open = set_attr(open_tag, "count", &(old_count + ctx.appended.len()).to_string());
            xml.replace_range(p..tag_end, &new_open);
            let close = xml[tag_end..]
                .find("</cellXfs>")
                .map(|r| tag_end + r)
                .ok_or_else(|| "cellXfs 未闭合".to_string())?;
            xml.insert_str(close, &additions);
        }
    }

    Ok(xml)
}

fn rewrite_xlsx(
    src: &Path,
    dst: &Path,
    fmt: DateFormat,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32, &str),
) -> Result<usize, String> {
    let entries = read_zip(src)?;
    let total = entries.len().max(1);

    let styles_xml = entries
        .iter()
        .find(|e| e.name == "xl/styles.xml")
        .and_then(|e| e.bytes().ok())
        .and_then(|b| String::from_utf8(b).ok());
    let mut ctx = match styles_xml.as_deref() {
        Some(xml) => Some(parse_styles(xml, fmt)?),
        None => None,
    };

    let mut packed = Vec::with_capacity(entries.len());
    let mut count = 0usize;

    for (i, entry) in entries.iter().enumerate() {
        if cancelled() {
            return Err("已取消".to_string());
        }
        progress(
            (95.0 * i as f32 / total as f32).min(95.0),
            &format!("{}/{}", i, total),
        );
        let data = if entry.is_dir() {
            Vec::new()
        } else {
            entry.bytes()?
        };
        let is_sheet = entry.name.starts_with("xl/worksheets/") && entry.name.ends_with(".xml");
        let is_shared = entry.name == "xl/sharedStrings.xml";
        let data = if is_sheet || is_shared {
            match std::str::from_utf8(&data) {
                Ok(xml) => {
                    let mut new_xml = xml.to_string();
                    if is_shared {
                        let (x, n) =
                            rewrite_text_groups(&new_xml, "t", &["si", "/si"], Some("rPh"), fmt);
                        new_xml = x;
                        count += n;
                    } else {
                        let (x, n) = rewrite_text_groups(&new_xml, "t", &["is", "/is"], None, fmt);
                        new_xml = x;
                        count += n;
                        if let Some(ctx) = ctx.as_mut() {
                            let (y, cells) = remap_sheet(ctx, &new_xml);
                            new_xml = y;
                            count += cells;
                        }
                    }
                    new_xml.into_bytes()
                }
                Err(_) => data,
            }
        } else {
            data
        };
        packed.push(OutEntry {
            name: entry.name.clone(),
            data,
        });
    }

    if let Some(ctx) = ctx.as_ref() {
        if !ctx.appended.is_empty() || !ctx.new_numfmts.is_empty() {
            let new_styles = update_styles(ctx)?;
            if let Some(entry) = packed.iter_mut().find(|e| e.name == "xl/styles.xml") {
                entry.data = new_styles.into_bytes();
            }
        }
    }

    write_zip(packed, dst)?;
    Ok(count)
}

// ---------------- 对外入口 ----------------

/// 旧版格式转换用的临时目录，析构时清理
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Result<Self, String> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("dpt-date-{}-{}", std::process::id(), nonce));
        std::fs::create_dir(&path).map_err(|e| format!("创建临时目录失败: {}", e))?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// 看文件头判断真实格式：有些 .doc 其实是 docx，扩展名不可信
fn magic(path: &Path) -> Result<[u8; 4], String> {
    let mut file = File::open(path).map_err(|e| format!("打开失败: {}", e))?;
    let mut head = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        let n = file.read(&mut head[got..]).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(head)
}

/// 把 src 里的日期统一成 format，结果写到 dst。
/// 返回一处都没找到时给用户的说明，成功时返回统计文案。
pub fn apply(
    app: &AppHandle,
    src: &Path,
    dst: &Path,
    format: &str,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32, &str),
) -> Result<String, String> {
    let fmt = parse_format(format).ok_or_else(|| {
        tr(
            "未知的日期格式，请重新选择",
            "Unknown date format, please choose again",
        )
    })?;
    let ext = ext_of(src);
    let head = magic(src)?;
    let is_zip = head == [0x50, 0x4B, 0x03, 0x04];
    // doc / xls 可能是 OLE 二进制，也可能是被改了扩展名的 RTF，统一交给转换组件处理
    if !is_zip && ext != "doc" && ext != "xls" {
        return Err(tr(
            "不是受支持的 Word / Excel 文档（加密文档请先去掉密码）",
            "Not a supported Word/Excel document (remove the password first)",
        ));
    }

    let count = if is_zip && (ext == "docx" || ext == "doc") {
        let scaled = |p: f32, l: &str| progress(p.clamp(0.0, 100.0) * 0.95, l);
        rewrite_docx(src, dst, fmt, cancelled, &scaled)?
    } else if is_zip && (ext == "xlsx" || ext == "xls") {
        let scaled = |p: f32, l: &str| progress(p.clamp(0.0, 100.0) * 0.95, l);
        rewrite_xlsx(src, dst, fmt, cancelled, &scaled)?
    } else if ext == "doc" || ext == "xls" {
        // 旧版二进制格式：先用文档转换组件转成新格式，再走同一条改写链路。
        // 转换占 5%~70%，改写占 70%~99%，进度条不回退。
        let target = if ext == "xls" { "xlsx" } else { "docx" };
        progress(2.0, &tr("正在准备转换组件", "Preparing the converter"));
        let runtime = super::word_runtime::ensure(app, cancelled, &|p, l| {
            progress(2.0 + p.clamp(0.0, 100.0) * 0.03, l)
        })?;
        let work = TempDir::new()?;
        let staged = work.path.join(format!("legacy.{}", target));
        super::word_pdf_process::convert_to_with_runtime(
            &runtime,
            src,
            &staged,
            target,
            cancelled,
            &|p, l| progress(5.0 + p.clamp(0.0, 100.0) * 0.65, l),
        )?;
        let n = if target == "xlsx" {
            rewrite_xlsx(&staged, dst, fmt, cancelled, &|p, l| {
                progress(70.0 + p.clamp(0.0, 100.0) * 0.29, l)
            })?
        } else {
            rewrite_docx(&staged, dst, fmt, cancelled, &|p, l| {
                progress(70.0 + p.clamp(0.0, 100.0) * 0.29, l)
            })?
        };
        if n == 0 {
            return Err(no_date_message());
        }
        progress(100.0, &tr("完成", "Done"));
        return Ok(format!(
            "{} {} {} ({})",
            tr("已统一", "Normalized"),
            n,
            tr("处日期", "dates"),
            tr(
                &format!("旧版文件已转为 .{}", target),
                &format!("legacy file saved as .{}", target)
            )
        ));
    } else {
        return Err(tr(
            "只支持 doc / docx / xls / xlsx",
            "Only doc/docx/xls/xlsx are supported",
        ));
    };

    if count == 0 {
        return Err(no_date_message());
    }
    progress(100.0, &tr("完成", "Done"));
    Ok(format!(
        "{} {} {}",
        tr("已统一", "Normalized"),
        count,
        tr("处日期", "dates")
    ))
}

fn no_date_message() -> String {
    tr(
        "没有找到可识别的日期，文件未生成",
        "No recognizable dates found; nothing was written",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(text: &str) -> Vec<(usize, usize, u32, u32, u32)> {
        let chars: Vec<char> = text.chars().collect();
        scan_dates(&chars)
            .into_iter()
            .map(|h| (h.start, h.end, h.y, h.m, h.d))
            .collect()
    }

    #[test]
    fn matches_common_shapes() {
        for (text, n) in [
            ("会议 2024年1月5日 出发", 1),
            ("2024-01-05", 1),
            ("2024/1/5", 1),
            ("2024.01.05", 1),
            ("2024 年 1 月 5 日", 1),
            ("2024年1月5号", 1),
            ("2024-01-05 10:30", 1),
            ("2024-01-05、2024/1/6", 2),
            // 日在前的写法（护照、出入境名单里的主流写法）
            ("16/05/1994", 1),
            ("03/01/1996", 1),
            ("25.12.1992", 1),
            ("05-16-1994", 1),
            // 日期里夹空格（手抄、导出、排版都常见）
            ("16  /05 /2021", 1),
            ("16 / 05 / 2021", 1),
            ("2024 - 01 - 05", 1),
            ("2024  /  1  /  5", 1),
            ("16　／05　／2021", 1),
            ("16\u{00A0}/05\u{00A0}/2021", 1),
        ] {
            assert_eq!(hits(text).len(), n, "{}", text);
        }
        let h = hits("2024年1月5日");
        assert_eq!((h[0].2, h[0].3, h[0].4), (2024, 1, 5));
        assert_eq!(hits("16/05/1994")[0].3, 5); // 日/月，日 16 超出月份范围 → 判定为 5 月
        assert_eq!(hits("03/01/1996")[0].3, 1); // 两项都 ≤12 → 按 日/月
        assert_eq!(hits("05-16-1994")[0].3, 5); // 第二项 16 超出月份范围 → 判定为 月/日
        for text in ["16  /05 /2021", "16 / 05 / 2021", "16　／05　／2021"] {
            let h = hits(text);
            assert_eq!((h[0].2, h[0].3, h[0].4), (2021, 5, 16), "{}", text);
        }
    }

    #[test]
    fn rejects_invalid_or_unrelated_numbers() {
        for text in [
            "2024-13-01",
            "2024-02-30",
            "13800138000",
            "2024-01-055",
            "12024-01-05",
            "2024-01",
            "3.14",
            "13/13/1996",
            "32/01/1996",
            "00/10/1996",
            "1996-13-05",
            "16/05/19944",
        ] {
            assert!(hits(text).is_empty(), "{}", text);
        }
    }

    #[test]
    fn render_formats() {
        assert_eq!(DateFormat::Dash.render(2024, 1, 5), "2024-01-05");
        assert_eq!(DateFormat::Slash.render(2024, 1, 5), "2024/01/05");
        assert_eq!(DateFormat::Dot.render(2024, 1, 5), "2024.01.05");
        assert_eq!(DateFormat::CnShort.render(2024, 1, 5), "2024年1月5日");
        assert_eq!(DateFormat::CnPadded.render(2024, 1, 5), "2024年01月05日");
    }

    fn temp_path(name: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("dpt-date-test-{}-{}-{}", std::process::id(), nonce, name))
    }

    fn write_entries(path: &Path, files: Vec<(&str, String)>) {
        let out = files
            .into_iter()
            .map(|(n, d)| OutEntry {
                name: n.to_string(),
                data: d.into_bytes(),
            })
            .collect();
        write_zip(out, path).unwrap();
    }

    fn read_part(path: &Path, name: &str) -> String {
        let entries = read_zip(path).unwrap();
        let entry = entries.iter().find(|e| e.name == name).unwrap();
        String::from_utf8(entry.bytes().unwrap()).unwrap()
    }

    #[test]
    fn rewrites_date_split_across_runs() {
        let src = temp_path("in.docx");
        let dst = temp_path("out.docx");
        write_entries(
            &src,
            vec![(
                "word/document.xml",
                r#"<w:document><w:body><w:p><w:r><w:t>出发 2024年1</w:t></w:r><w:r><w:t>月5日 返程</w:t></w:r></w:p></w:body></w:document>"#
                    .to_string(),
            )],
        );
        let n = rewrite_docx(&src, &dst, DateFormat::Dash, &|| false, &|_, _| {}).unwrap();
        assert_eq!(n, 1);
        let xml = read_part(&dst, "word/document.xml");
        // 日期落在第一个 run 里，第二个 run 只留下原来的尾巴，run 结构不变
        assert!(
            xml.contains("<w:t>出发 2024-01-05</w:t></w:r><w:r><w:t> 返程</w:t>"),
            "{}",
            xml
        );
        assert!(!xml.contains("2024年1"));
        let _ = std::fs::remove_file(src);
        let _ = std::fs::remove_file(dst);
    }

    #[test]
    fn rewrites_xlsx_text_and_date_style() {
        let src = temp_path("in.xlsx");
        let dst = temp_path("out.xlsx");
        write_entries(
            &src,
            vec![
                (
                    "xl/styles.xml",
                    r#"<styleSheet><numFmts count="0"/><cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="14" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs></styleSheet>"#
                        .to_string(),
                ),
                (
                    "xl/sharedStrings.xml",
                    r#"<sst><si><t>2024年1月5日</t></si><si><r><t>2024/1/</t></r><r><t>6</t></r></si></sst>"#
                        .to_string(),
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<worksheet><sheetData><row r="1"><c r="A1" s="1"><v>45296</v></c><c r="B1" s="0" t="s"><v>0</v></c></row></sheetData></worksheet>"#
                        .to_string(),
                ),
            ],
        );
        let n = rewrite_xlsx(&src, &dst, DateFormat::Dash, &|| false, &|_, _| {}).unwrap();
        assert_eq!(n, 3);
        let shared = read_part(&dst, "xl/sharedStrings.xml");
        assert!(shared.contains("2024-01-05"), "{}", shared);
        assert!(shared.contains("2024-01-06"), "{}", shared);
        let sheet = read_part(&dst, "xl/worksheets/sheet1.xml");
        assert!(sheet.contains(r#"s="2""#), "{}", sheet);
        assert!(sheet.contains(r#"<c r="B1" s="0""#), "{}", sheet);
        let styles = read_part(&dst, "xl/styles.xml");
        assert!(styles.contains("yyyy-mm-dd"), "{}", styles);
        assert!(styles.contains(r#"count="3""#), "{}", styles);
        let _ = std::fs::remove_file(src);
        let _ = std::fs::remove_file(dst);
    }

    #[test]
    fn keeps_time_in_date_cells() {
        let src = temp_path("in.xlsx");
        let dst = temp_path("out.xlsx");
        write_entries(
            &src,
            vec![
                (
                    "xl/styles.xml",
                    r#"<styleSheet><numFmts count="1"><numFmt numFmtId="176" formatCode="yyyy-mm-dd hh:mm:ss"/></numFmts><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="176" applyNumberFormat="1"/></cellXfs></styleSheet>"#
                        .to_string(),
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<worksheet><sheetData><row r="1"><c r="A1" s="1"><v>45352.39583333334</v></c></row></sheetData></worksheet>"#
                        .to_string(),
                ),
            ],
        );
        rewrite_xlsx(&src, &dst, DateFormat::Slash, &|| false, &|_, _| {}).unwrap();
        let styles = read_part(&dst, "xl/styles.xml");
        // 原来的格式带时分秒，新格式也要带，否则 09:30 会显示成 00:00
        assert!(styles.contains(r#"formatCode="yyyy/mm/dd h:mm:ss""#), "{}", styles);
        let sheet = read_part(&dst, "xl/worksheets/sheet1.xml");
        assert!(sheet.contains(r#"<c r="A1" s="2""#), "{}", sheet);
        let _ = std::fs::remove_file(src);
        let _ = std::fs::remove_file(dst);
    }

    #[test]
    fn keeps_entities_in_untouched_text() {
        let src = temp_path("in.docx");
        let dst = temp_path("out.docx");
        write_entries(
            &src,
            vec![(
                "word/document.xml",
                r#"<w:document><w:body><w:p><w:r><w:t>&#20986;&#21457; 2024&#24180;1&#26376;5&#26085; &amp; 10:00</w:t></w:r></w:p></w:body></w:document>"#
                    .to_string(),
            )],
        );
        rewrite_docx(&src, &dst, DateFormat::Dash, &|| false, &|_, _| {}).unwrap();
        let xml = read_part(&dst, "word/document.xml");
        // 只替换日期本身，周围的实体与 &amp; 原样保留
        assert!(xml.contains("&#20986;&#21457; 2024-01-05 &amp; 10:00"), "{}", xml);
        let _ = std::fs::remove_file(src);
        let _ = std::fs::remove_file(dst);
    }
}