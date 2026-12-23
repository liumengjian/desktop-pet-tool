// 旧版 Word 97-2003（.doc）：OLE 复合文档（CFB）容器取字。
//
// .doc 不是 XML，正文在 WordDocument 流的“文本流”里，靠 0Table/1Table 里的
// CLX 分片表（PlcPcd）定位：每个分片给出字符区间与文件偏移，并标记该段是
// 单字节（cp1252）还是 UTF-16LE。这里只取正文，不带样式；表格用制表符/换行恢复。

use std::io::Read;
use std::path::Path;

use super::text_ops::Block;

/// Word 的“压缩”分片按 cp1252 解释，0x80-0x9F 不是 Latin-1 原值
fn cp1252_char(b: u8) -> char {
    match b {
        0x80 => '€',
        0x82 => '‚',
        0x83 => 'ƒ',
        0x84 => '„',
        0x85 => '…',
        0x86 => '†',
        0x87 => '‡',
        0x88 => 'ˆ',
        0x89 => '‰',
        0x8A => 'Š',
        0x8B => '‹',
        0x8C => 'Œ',
        0x8E => 'Ž',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x98 => '˜',
        0x99 => '™',
        0x9A => 'š',
        0x9B => '›',
        0x9C => 'œ',
        0x9E => 'ž',
        0x9F => 'Ÿ',
        _ => b as char,
    }
}

fn le_u16(data: &[u8], at: usize) -> Result<u16, String> {
    data.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| "文件被截断（读取 16 位字段越界）".to_string())
}

fn le_u32(data: &[u8], at: usize) -> Result<u32, String> {
    data.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "文件被截断（读取 32 位字段越界）".to_string())
}

/// 从 0Table/1Table 的 CLX 里拆出所有文本分片，拼成原始字符流
fn raw_text(word_doc: &[u8], table: &[u8]) -> Result<String, String> {
    let fc_clx = le_u32(word_doc, 0x01A2)? as usize;
    let lcb_clx = le_u32(word_doc, 0x01A6)? as usize;
    if lcb_clx == 0 || fc_clx + lcb_clx > table.len() {
        return Err("找不到正文索引（CLX 为空或越界），请用 Word/WPS 另存为 .docx".to_string());
    }
    let clx = &table[fc_clx..fc_clx + lcb_clx];

    // CLX = 若干 Prc(0x01) + 一个 Pcdt(0x02)
    let mut pos = 0usize;
    let mut plc: Option<&[u8]> = None;
    while pos < clx.len() {
        match clx[pos] {
            0x01 => {
                let cb = le_u16(clx, pos + 1)? as usize;
                pos += 3 + cb;
            }
            0x02 => {
                let lcb = le_u32(clx, pos + 1)? as usize;
                let start = pos + 5;
                if start + lcb > clx.len() {
                    return Err("正文索引长度异常".to_string());
                }
                plc = Some(&clx[start..start + lcb]);
                break;
            }
            other => return Err(format!("正文索引类型异常（0x{:02X}）", other)),
        }
    }
    let plc = plc.ok_or_else(|| "找不到正文分片表（Pcdt）".to_string())?;

    // PlcPcd = (n+1) 个 CP + n 个 8 字节 PCD
    if plc.len() < 4 || (plc.len() - 4) % 12 != 0 {
        return Err("正文分片表长度异常".to_string());
    }
    let n = (plc.len() - 4) / 12;
    let mut out = String::new();
    for i in 0..n {
        let cp_start = le_u32(plc, 4 * i)? as usize;
        let cp_end = le_u32(plc, 4 * (i + 1))? as usize;
        if cp_end <= cp_start {
            continue;
        }
        let count = cp_end - cp_start;
        let pcd_at = 4 * (n + 1) + 8 * i;
        let fc_raw = le_u32(plc, pcd_at + 2)?;
        if fc_raw & 0x4000_0000 != 0 {
            // 单字节分片：偏移是“字符偏移 / 2”
            let off = (fc_raw & 0x3FFF_FFFF) as usize / 2;
            let end = off.saturating_add(count);
            if end > word_doc.len() {
                return Err("正文字符流越界".to_string());
            }
            out.extend(word_doc[off..end].iter().map(|b| cp1252_char(*b)));
        } else {
            let off = (fc_raw & 0x3FFF_FFFF) as usize;
            let end = off.saturating_add(count * 2);
            if end > word_doc.len() {
                return Err("正文字符流越界".to_string());
            }
            let units: Vec<u16> = word_doc[off..end]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            out.push_str(&String::from_utf16_lossy(&units));
        }
    }
    Ok(out)
}

/// 控制字符 → 纯文本：段落/换行变 \n，单元格 \t，行尾 \t\t 变 \n，
/// 域代码（PAGE / NUMPAGES 等）只保留域结果。
fn sanitize(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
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
            '\r' | '\u{0C}' | '\u{0E}' => out.push('\n'),
            // 格内手动换行先原样留着：要是也变成 \n，含换行的单元格会把整行表格拦腰
            // 截成两行（行尾的 \t 也没了），转 docx 后表格行就全乱了。text_to_blocks 里再还原。
            '\u{0B}' => out.push('\u{0B}'),
            '\u{07}' => {
                // 单元格结束是单个 0x07，行结束是连续两个
                if chars.peek() == Some(&'\u{07}') {
                    chars.next();
                    out.push('\n');
                } else {
                    out.push('\t');
                }
            }
            '\u{A0}' => out.push(' '),
            '\u{1E}' => out.push('-'),
            '\t' | '\n' => out.push(c),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// 纯文本 → 结构块；连续带制表符的行合成表格
fn text_to_blocks(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();

    let flush = |table: &mut Vec<Vec<String>>, blocks: &mut Vec<Block>| {
        if !table.is_empty() {
            blocks.push(Block::Table(std::mem::take(table)));
        }
    };

    for line in text.split('\n') {
        let line = line.trim_end();
        if line.contains('\t') {
            let cells: Vec<String> = line
                .split('\t')
                .map(|c| c.trim().replace('\u{0B}', "\n"))
                .collect();
            if cells.iter().any(|c| !c.is_empty()) {
                table.push(cells);
                continue;
            }
        }
        flush(&mut table, &mut blocks);
        let trimmed = line.trim().replace('\u{0B}', "\n");
        if trimmed.is_empty() {
            continue;
        }
        blocks.push(Block::Para(trimmed));
    }
    flush(&mut table, &mut blocks);
    blocks
}

fn open_stream(name: &str, src: &Path) -> Result<Vec<u8>, String> {
    let mut ole = cfb::open(src).map_err(|e| format!("不是有效的 .doc 文件: {}", e))?;
    if !ole.exists(name) {
        return Err(format!("缺少 {} 流", name));
    }
    let mut stream = ole
        .open_stream(name)
        .map_err(|e| format!("读取 {} 流失败: {}", name, e))?;
    let mut buf = Vec::new();
    stream
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取 {} 流失败: {}", name, e))?;
    Ok(buf)
}

fn blocks_from_doc(src: &Path) -> Result<Vec<Block>, String> {
    let raw = doc_raw_text(src)?;
    let text = sanitize(&raw);
    let blocks = text_to_blocks(&text);
    if blocks.is_empty() {
        return Err("没有抽取到正文（可能是纯图片扫描件）".to_string());
    }
    Ok(blocks)
}

/// .doc 的正文原始字符流（还没解释控制字符）。
/// 给需要保留表格结构的调用方用：单元格 0x07、行尾 0x07 0x07、段落 0x0D 都还在。
pub fn doc_raw_text(src: &Path) -> Result<String, String> {
    let word_doc = open_stream("WordDocument", src)?;
    if word_doc.len() < 0x01AA {
        return Err("WordDocument 流过短，不是有效的 .doc".to_string());
    }
    let ident = le_u16(&word_doc, 0)?;
    if ident != 0xA5EC {
        return Err("不是 Word 97-2003 文档（FIB 标识不匹配）".to_string());
    }
    let n_fib = le_u16(&word_doc, 2)?;
    if n_fib < 0x00C1 {
        return Err("这是 Word 6.0/95 旧格式，请用 Word/WPS 另存为 .docx".to_string());
    }
    let flags = le_u16(&word_doc, 0x0A)?;
    let preferred = if flags & 0x0200 != 0 { "1Table" } else { "0Table" };
    let fallback = if preferred == "1Table" { "0Table" } else { "1Table" };
    let table = open_stream(preferred, src).or_else(|_| open_stream(fallback, src))?;
    raw_text(&word_doc, &table)
}

/// 网页/邮件格式伪装的 .doc：订位系统或 Word「另存为 Web 页面」导出的
/// HTML，外面还可能套一层 MIME multipart（以 MIME-Version 开头，正文是 text/html）。
fn looks_html_doc(head: &[u8]) -> bool {
    if head.starts_with(b"\xff\xfe") || head.starts_with(b"\xfe\xff") {
        return true;
    }
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("mime-version")
        || trimmed.starts_with("content-type:")
        || text.contains("<html")
        || text.contains("<!doctype")
        || text.contains("<table")
}

fn decode_html_bytes(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.trim_start_matches('\u{feff}').to_string();
    }
    if bytes.starts_with(b"\xff\xfe") {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(b"\xfe\xff") {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).to_ascii_lowercase();
    let enc = if head.contains("big5") {
        encoding_rs::BIG5
    } else {
        encoding_rs::GBK
    };
    let (text, _, _) = enc.decode(bytes);
    text.to_string()
}

fn find_header(headers: &str, key: &str) -> Option<String> {
    for line in headers.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case(key) {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn split_header_body(text: &str) -> Option<(&str, &str)> {
    if let Some(i) = text.find("\r\n\r\n") {
        return Some((&text[..i], &text[i + 4..]));
    }
    if let Some(i) = text.find("\n\n") {
        return Some((&text[..i], &text[i + 2..]));
    }
    None
}

fn boundary_of(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    let at = lower.find("boundary=")?;
    let rest = content_type[at + 9..].trim_start();
    let rest = rest.trim_start_matches('"');
    let end = rest.find('"').or_else(|| rest.find(';')).unwrap_or(rest.len());
    let value = rest[..end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn decode_quoted_printable(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
                continue;
            }
            if i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn decode_mime_part(headers: &str, body: &str) -> String {
    let cte = find_header(headers, "content-transfer-encoding")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if cte.contains("base64") {
        use base64::Engine as _;
        let cleaned: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(cleaned) {
            return decode_html_bytes(&bytes);
        }
    }
    if cte.contains("quoted-printable") {
        return decode_html_bytes(&decode_quoted_printable(body));
    }
    body.to_string()
}

/// MIME multipart 里取出 text/html 段；不是 MIME 就返回 None
fn html_from_mime(raw: &str) -> Option<String> {
    let text = raw.trim_start_matches('\u{feff}');
    let trimmed = text.trim_start();
    let lower = trimmed
        .chars()
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase();
    if !(lower.starts_with("mime-version") || lower.starts_with("content-type:")) {
        return None;
    }
    // 订位系统导出的 mime 头后面经常没有空行，直接跟 --boundary，不能只认空行分隔
    let top_headers = match split_header_body(trimmed) {
        Some((h, _)) => h,
        None => trimmed,
    };
    let ctype = find_header(top_headers, "content-type").unwrap_or_default();
    if let Some(boundary) = boundary_of(&ctype) {
        let delim = format!("--{}", boundary);
        let body_start = trimmed.find(&delim)?;
        let body = &trimmed[body_start..];
        for part in body.split(&delim).skip(1) {
            let part = part.trim_start_matches(['\r', '\n']);
            if part.starts_with("--") {
                continue;
            }
            let Some((ph, pb)) = split_header_body(part) else {
                continue;
            };
            let pct = find_header(ph, "content-type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if pct.contains("text/html") || pct.contains("application/xhtml") {
                return Some(decode_mime_part(ph, pb));
            }
            if pct.starts_with("multipart/") {
                if let Some(inner) = html_from_mime(part) {
                    return Some(inner);
                }
            }
        }
        return None;
    }
    let (headers, body) = split_header_body(trimmed)?;
    if ctype.to_ascii_lowercase().contains("text/html") {
        return Some(decode_mime_part(headers, body));
    }
    None
}

#[derive(Clone)]
enum HtmlNode {
    Text(String),
    Elem {
        tag: String,
        attrs: String,
        children: Vec<HtmlNode>,
    },
}

fn push_child(parent: &mut HtmlNode, child: HtmlNode) {
    if let HtmlNode::Elem { children, .. } = parent {
        children.push(child);
    }
}

fn parse_html(html: &str) -> HtmlNode {
    const VOID: &[&str] = &[
        "br", "hr", "img", "meta", "input", "link", "col", "area", "base", "source", "wbr",
    ];
    let root = HtmlNode::Elem {
        tag: "#root".to_string(),
        attrs: String::new(),
        children: Vec::new(),
    };
    let mut stack: Vec<HtmlNode> = vec![root];
    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut text_start = 0usize;

    let flush_text = |stack: &mut Vec<HtmlNode>, from: usize, to: usize| {
        if to > from {
            let raw = &html[from..to];
            if !raw.is_empty() {
                if let Some(parent) = stack.last_mut() {
                    push_child(parent, HtmlNode::Text(raw.to_string()));
                }
            }
        }
    };

    while i < bytes.len() {
        if bytes[i] == b'<' {
            flush_text(&mut stack, text_start, i);
            let rest = &html[i..];
            if rest.starts_with("<!--") {
                if let Some(end) = rest[4..].find("-->") {
                    i += 4 + end + 3;
                    text_start = i;
                    continue;
                }
                break;
            }
            let Some(rel) = rest.find('>') else { break };
            let inner = &rest[1..rel];
            i += rel + 1;
            text_start = i;
            let inner_trim = inner.trim();
            if inner_trim.is_empty()
                || inner_trim.starts_with('!')
                || inner_trim.starts_with('?')
            {
                continue;
            }
            if let Some(close_name) = inner_trim.strip_prefix('/') {
                let name = close_name
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if let Some(pos) = stack.iter().rposition(|n| {
                    matches!(n, HtmlNode::Elem { tag, .. } if *tag == name)
                }) {
                    while stack.len() > pos {
                        let node = stack.pop().unwrap();
                        if let Some(parent) = stack.last_mut() {
                            push_child(parent, node);
                        }
                    }
                }
                continue;
            }
            let self_closing = inner_trim.ends_with('/');
            let body = inner_trim.trim_end_matches('/').trim_end();
            let mut split = body.splitn(2, |c: char| c.is_whitespace());
            let tag = split.next().unwrap_or("").to_ascii_lowercase();
            let attrs = split.next().unwrap_or("").trim().to_string();
            if tag == "script" || tag == "style" {
                let close = format!("</{}", tag);
                let lower_rest = html[i..].to_ascii_lowercase();
                if let Some(end) = lower_rest.find(&close) {
                    if let Some(gt) = html[i + end..].find('>') {
                        i += end + gt + 1;
                        text_start = i;
                    }
                }
                continue;
            }
            let node = HtmlNode::Elem {
                tag: tag.clone(),
                attrs,
                children: Vec::new(),
            };
            if VOID.contains(&tag.as_str()) || self_closing {
                if let Some(parent) = stack.last_mut() {
                    push_child(parent, node);
                }
            } else {
                stack.push(node);
            }
            continue;
        }
        i += 1;
    }
    flush_text(&mut stack, text_start, html.len());
    while stack.len() > 1 {
        let node = stack.pop().unwrap();
        if let Some(parent) = stack.last_mut() {
            push_child(parent, node);
        }
    }
    stack.pop().unwrap_or(HtmlNode::Elem {
        tag: "#root".to_string(),
        attrs: String::new(),
        children: Vec::new(),
    })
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

fn push_html_text(raw: &str, out: &mut String) {
    let decoded = decode_entities(raw);
    for ch in decoded.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
}

fn attr_int(attrs: &str, key: &str) -> usize {
    let lower = attrs.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(key) {
        let at = from + rel;
        let boundary = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        if boundary {
            let rest = lower[at + key.len()..].trim_start();
            let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
            let rest = rest.trim_start_matches(['"', '\'']);
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            return digits.parse::<usize>().ok().filter(|v| *v > 0).unwrap_or(1);
        }
        from = at + key.len();
    }
    1
}

struct HtmlCell {
    text: String,
    rs: usize,
    cs: usize,
}

fn inline_text(node: &HtmlNode, out: &mut String) {
    match node {
        HtmlNode::Text(t) => push_html_text(t, out),
        HtmlNode::Elem { tag, children, .. } => match tag.as_str() {
            "br" => out.push('\n'),
            "p" | "div" | "li" => {
                inline_text_children(children, out);
                out.push('\n');
            }
            "td" | "th" | "tr" => {
                inline_text_children(children, out);
                out.push('\n');
            }
            "table" => {
                // 单元格里再嵌套表格：把嵌套表格的每一行拼成文本行
                inline_text_children(children, out);
                out.push('\n');
            }
            _ => inline_text_children(children, out),
        },
    }
}

fn inline_text_children(children: &[HtmlNode], out: &mut String) {
    for child in children {
        inline_text(child, out);
    }
}

fn node_text(node: &HtmlNode) -> String {
    let mut raw = String::new();
    inline_text(node, &mut raw);
    raw.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<&str>>()
        .join("\n")
}

fn has_table_descendant(node: &HtmlNode) -> bool {
    if let HtmlNode::Elem { tag, children, .. } = node {
        if tag == "table" {
            return true;
        }
        return children.iter().any(has_table_descendant);
    }
    false
}

fn child_elements<'a>(node: &'a HtmlNode, tags: &[&str]) -> Vec<&'a HtmlNode> {
    let mut out = Vec::new();
    if let HtmlNode::Elem { children, .. } = node {
        for c in children {
            if let HtmlNode::Elem { tag, .. } = c {
                if tags.contains(&tag.as_str()) {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// 取表格的直属行：tr，或 tbody/thead/tfoot 里的 tr
fn table_rows(table: &HtmlNode) -> Vec<&HtmlNode> {
    let mut rows = Vec::new();
    if let HtmlNode::Elem { children, .. } = table {
        for child in children {
            if let HtmlNode::Elem { tag, children: cc, .. } = child {
                match tag.as_str() {
                    "tr" => rows.push(child),
                    "tbody" | "thead" | "tfoot" => {
                        for r in cc {
                            if matches!(r, HtmlNode::Elem { tag, .. } if tag == "tr") {
                                rows.push(r);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    rows
}

fn expand_row(row: &[HtmlCell], occupied: &mut Vec<(usize, usize, String)>) -> Vec<String> {
    let mut grid: Vec<String> = Vec::new();
    let mut col = 0usize;
    let mut src = 0usize;
    let take_occupied = |col: usize, occupied: &mut Vec<(usize, usize, String)>| -> Option<String> {
        let idx = occupied.iter().position(|(c, _, _)| *c == col)?;
        let (_, left, val) = occupied[idx].clone();
        if left <= 1 {
            occupied.remove(idx);
        } else {
            occupied[idx].1 -= 1;
        }
        Some(val)
    };
    while src < row.len() {
        while let Some(v) = take_occupied(col, occupied) {
            grid.push(v);
            col += 1;
        }
        let cell = &row[src];
        src += 1;
        for k in 0..cell.cs.max(1) {
            grid.push(if k == 0 { cell.text.clone() } else { String::new() });
            if cell.rs > 1 {
                occupied.push((col + k, cell.rs - 1, cell.text.clone()));
            }
        }
        col += cell.cs.max(1);
    }
    while let Some(v) = take_occupied(col, occupied) {
        grid.push(v);
        col += 1;
    }
    grid
}

fn table_to_rows(table: &HtmlNode) -> Vec<Vec<String>> {
    let mut raw_rows: Vec<Vec<HtmlCell>> = Vec::new();
    for tr in table_rows(table) {
        let mut row = Vec::new();
        for cell in child_elements(tr, &["td", "th"]) {
            let attrs = match cell {
                HtmlNode::Elem { attrs, .. } => attrs.as_str(),
                _ => "",
            };
            let text = node_text(cell);
            let rs = attr_int(attrs, "rowspan");
            let cs = attr_int(attrs, "colspan");
            // 空的 td 也要占位，否则后面的列会整体左移、和表头对不上
            row.push(HtmlCell { text, rs, cs });
        }
        if !row.is_empty() {
            raw_rows.push(row);
        }
    }
    let mut occupied: Vec<(usize, usize, String)> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for raw in raw_rows {
        let grid = expand_row(&raw, &mut occupied);
        if grid.iter().any(|c| !c.is_empty()) {
            rows.push(grid);
        }
    }
    rows
}

fn flush_html_para(para: &mut String, blocks: &mut Vec<Block>) {
    let text = std::mem::take(para);
    for line in text.split('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            blocks.push(Block::Para(trimmed.to_string()));
        }
    }
}

fn walk_html_nodes(nodes: &[HtmlNode], blocks: &mut Vec<Block>, para: &mut String) {
    for node in nodes {
        match node {
            HtmlNode::Text(t) => push_html_text(t, para),
            HtmlNode::Elem { tag, children, .. } => match tag.as_str() {
                "head" | "style" | "script" | "title" | "meta" | "link" | "noscript" => {}
                "br" => para.push('\n'),
                "table" => {
                    flush_html_para(para, blocks);
                    // 外层只包了一层单元格、里面全是子表格的“套娃”表：拆掉外壳，按子表格顺序输出
                    if is_wrapper_table(node) {
                        if let Some(HtmlNode::Elem { children: cell_children, .. }) =
                            single_cell(node)
                        {
                            walk_html_nodes(cell_children, blocks, para);
                        }
                    } else {
                        let rows = table_to_rows(node);
                        if !rows.is_empty() {
                            blocks.push(Block::Table(rows));
                        }
                    }
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    flush_html_para(para, blocks);
                    let text = node_text(node);
                    if !text.is_empty() {
                        let level = tag[1..].parse::<u8>().unwrap_or(1).clamp(1, 6);
                        blocks.push(Block::Heading(level, text));
                    }
                }
                "li" => {
                    flush_html_para(para, blocks);
                    let text = node_text(node);
                    if !text.is_empty() {
                        blocks.push(Block::Item(text));
                    }
                }
                "p" | "div" | "section" | "article" | "header" | "footer" => {
                    walk_html_nodes(children, blocks, para);
                    para.push('\n');
                }
                _ => walk_html_nodes(children, blocks, para),
            },
        }
    }
}

fn single_cell(table: &HtmlNode) -> Option<&HtmlNode> {
    let rows = table_rows(table);
    if rows.len() != 1 {
        return None;
    }
    let cells = child_elements(rows[0], &["td", "th"]);
    if cells.len() == 1 {
        Some(cells[0])
    } else {
        None
    }
}

fn is_wrapper_table(table: &HtmlNode) -> bool {
    let Some(cell) = single_cell(table) else {
        return false;
    };
    if !has_table_descendant(cell) {
        return false;
    }
    // 单元格里除了嵌套表格和自己的文字外，没有其他实质直接内容
    // （本表只有一行一格；若直接文字非空仍当普通表，避免把混排内容吞掉）
    let direct_text = {
        let mut s = String::new();
        if let HtmlNode::Elem { children, .. } = cell {
            for c in children {
                if let HtmlNode::Text(t) = c {
                    push_html_text(t, &mut s);
                }
            }
        }
        s
    };
    direct_text.trim().is_empty()
}

fn html_to_blocks(html: &str) -> Vec<Block> {
    let root = parse_html(html);
    let mut blocks = Vec::new();
    let mut para = String::new();
    if let HtmlNode::Elem { children, .. } = root {
        walk_html_nodes(&children, &mut blocks, &mut para);
    }
    flush_html_para(&mut para, &mut blocks);
    blocks
}

fn blocks_from_html_doc(src: &Path) -> Result<Vec<Block>, String> {
    let bytes = std::fs::read(src).map_err(|e| format!("读取失败: {}", e))?;
    let text = decode_html_bytes(&bytes);
    let html = html_from_mime(&text).unwrap_or(text);
    let blocks = html_to_blocks(&html);
    if blocks.is_empty() {
        return Err("没有抽取到正文（可能是纯图片扫描件）".to_string());
    }
    Ok(blocks)
}

/// 按内容判别：有的 .doc 其实是 RTF、改了扩展名的 docx，或是 MIME/HTML 网页
pub fn doc_blocks(src: &Path) -> Result<Vec<Block>, String> {
    let mut head = vec![0u8; 4096];
    let n = {
        use std::io::Read as _;
        let mut f = std::fs::File::open(src).map_err(|e| format!("打开失败: {}", e))?;
        f.read(&mut head).map_err(|e| format!("读取失败: {}", e))?
    };
    if n == 0 {
        return Err("文件为空".to_string());
    }
    let head = &head[..n];
    if head.starts_with(b"{\\rtf") {
        return super::legacy::blocks_for(src, "rtf");
    }
    if head.starts_with(b"PK\x03\x04") {
        // 实际是 docx，只是扩展名写成 .doc
        return super::text_ops::docx_items(src);
    }
    if looks_html_doc(head) {
        return blocks_from_html_doc(src);
    }
    blocks_from_doc(src)
}

pub fn convert(
    src: &Path,
    dst: &Path,
    target: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    if cancelled() {
        return Err("已取消".to_string());
    }
    let blocks = doc_blocks(src)?;
    super::legacy::convert_blocks(src, &blocks, dst, target, cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_wrapper_extracts_html_part() {
        let mime = "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"myRegion\"\r\n\r\n--myRegion\r\nContent-Type: text/html\r\n\r\n<html><body><p>hello</p></body></html>\r\n--myRegion--\r\n";
        let html = html_from_mime(mime).expect("should find html part");
        assert!(html.contains("<p>hello</p>"));
    }

    #[test]
    fn html_nested_tables_and_rowspan_to_blocks() {
        let html = r#"<html><body><div>
            <table id="outer"><tr><td>
                <table><tr><td colspan="2">Title</td></tr></table>
                <table><tr><td rowspan="2">A</td><td>B<br>C</td></tr><tr><td>D</td></tr></table>
            </td></tr></table>
        </div></body></html>"#;
        let blocks = html_to_blocks(html);
        assert_eq!(blocks.len(), 2, "wrapper table should be unwrapped");
        match &blocks[0] {
            Block::Table(rows) => assert_eq!(rows[0][0], "Title"),
            other => panic!("expected table, got {:?}", std::mem::discriminant(other)),
        }
        match &blocks[1] {
            Block::Table(rows) => {
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0][0], "A");
                assert_eq!(rows[0][1], "B\nC");
                assert_eq!(rows[1][0], "A");
                assert_eq!(rows[1][1], "D");
            }
            _ => panic!("expected table"),
        }
    }

    #[test]
    fn real_html_doc_sample_when_set() {
        if let Ok(p) = std::env::var("DOC_HTML_SAMPLE") {
            let blocks = doc_blocks(Path::new(&p)).expect("convert blocks");
            let tables = blocks
                .iter()
                .filter(|b| matches!(b, Block::Table(_)))
                .count();
            assert!(tables >= 3, "expected several tables, got blocks={}", blocks.len());
            assert!(blocks.iter().any(|b| matches!(b, Block::Table(rows) if rows.iter().any(|r| r.iter().any(|c| c.contains("KDB102008CZ6K"))))));
        }
    }
}
