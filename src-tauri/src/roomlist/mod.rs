// 台湾分房表 → 客人信息表：读分房表里的表格（docx 的 w:tbl / Excel 工作表 / doc 的控制字符流
// 或网页版 HTML / pdf 的表格线还原）→ 规则解析 → 写 xlsx。
//
// 全程零模型、零联网：分房表是 Word 真表格（w:tbl），字段在模板里的位置固定，
// 按「单元格 → 拆行 → 取段」就能稳拿（规则都在 parse.rs）。唯一需要「理解」的一步是
// 繁体转简体，走系统 NLS（zh-CN + LCMAP_SIMPLIFIED_CHINESE），不引词库、不引 OCR。
//
// 表结构（台湾社的分房表模板）：
//   房號 | 序號 | 英文姓名 ⏎ 中文姓名　性別 ⏎ 身份證字號　出生日期 | 台胞證號 ⏎ 發證日 ⏎ 有效期 | 備註
// 房号是纵向合并的，只有第一个人那一行有值。
//
// 输出固定七列，与业务在用的客人信息表一致：
//   游客姓名 性别 出生日期 证件类型 证件号码 年岁 备注

mod parse;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::docs::zip_min::read_zip;
use parse::{build_table, collect_guests, DepDate};

/// 实际支持解析的格式：docx（OOXML 表格）、xlsx（Excel 工作表）、pdf（表格线还原单元格）。
/// 旧版 .doc / .xls 不再直接解析，选到时提示用户先另存为新格式。
pub const DOC_EXTS: &[&str] = &["docx", "xlsx", "pdf"];
/// 文件选择框里仍保留 .doc / .xls：用户点到旧格式时要能给出明确提示，而不是文件选不了/选了没反应。
const PICK_EXTS: &[&str] = &["docx", "doc", "xlsx", "xls", "pdf"];

#[derive(Default)]
pub struct RoomListState {
    pub cancel: AtomicBool,
    pub running: AtomicBool,
}

fn tr(zh: &str, en: &str) -> String {
    crate::i18n::t(zh, en)
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PickItem {
    path: String,
    name: String,
    size_label: String,
    ok: bool,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RoomJob {
    files: Vec<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProgressPayload {
    percent: f32,
    label: String,
    name: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct OutputItem {
    path: String,
    name: String,
    note: String,
}

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct DonePayload {
    ok: bool,
    message: String,
    outdir: String,
    outputs: Vec<OutputItem>,
    rows: usize,
}

// ============== 小工具 ==============

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn supported(ext: &str) -> bool {
    DOC_EXTS.contains(&ext)
}

fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let b = bytes as f64;
    if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", (b / KB).max(1.0))
    }
}

fn emit_progress(app: &AppHandle, percent: f32, label: &str, name: &str) {
    let _ = app.emit_to(
        "main",
        "room-progress",
        ProgressPayload {
            percent: percent.clamp(0.0, 100.0),
            label: label.to_string(),
            name: name.to_string(),
        },
    );
}

fn inspect_paths(paths: Vec<String>) -> Vec<PickItem> {
    paths
        .into_iter()
        .filter_map(|path| {
            let p = Path::new(&path);
            if !p.is_file() {
                return None;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            let ok = supported(&ext_of(p));
            Some(PickItem {
                path,
                name,
                size_label: human_size(size),
                ok,
            })
        })
        .collect()
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{}{}", stem, ext));
    let mut n = 1;
    while candidate.exists() {
        candidate = dir.join(format!("{}({}){}", stem, n, ext));
        n += 1;
    }
    candidate
}

/// 繁体 → 简体：走系统 NLS（zh-CN + LCMAP_SIMPLIFIED_CHINESE），零依赖、零联网。
/// 台湾社给的分房表是繁体，客人信息表要简体（賴 莊勝 → 赖 庄胜）。
fn to_simplified(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let src: Vec<u16> = s.encode_utf16().collect();
    let locale: Vec<u16> = "zh-CN\0".encode_utf16().collect();
    // 繁→简是一对一映射，长度不会变长，多留几个字符的余量即可
    let mut dst = vec![0u16; src.len() + 16];
    let n = unsafe {
        windows::Win32::Globalization::LCMapStringEx(
            windows::core::PCWSTR(locale.as_ptr()),
            windows::Win32::Globalization::LCMAP_SIMPLIFIED_CHINESE,
            &src,
            Some(&mut dst),
            None,
            None,
            windows::Win32::Foundation::LPARAM(0),
        )
    };
    if n <= 0 {
        // 系统没给结果（语言包缺失等）时退回原文，不阻断出表
        return s.to_string();
    }
    String::from_utf16_lossy(&dst[..(n as usize).min(dst.len())])
}

// ============== Word 文档 → 客人行 ==============

fn docx_xml(path: &Path) -> Result<String, String> {
    let entries = read_zip(path)?;
    let entry = entries
        .iter()
        .find(|e| e.name == "word/document.xml")
        .ok_or_else(|| tr("不是有效的 docx（缺少 word/document.xml）", "Not a valid docx"))?;
    Ok(String::from_utf8_lossy(&entry.bytes()?).to_string())
}

/// Excel（xlsx）→ 表格：按 workbook.xml 里工作表顺序读每个 worksheet，
/// 共享字符串、日期序列号、合并单元格都在 parse::xlsx_sheet_table 里处理成与 docx 相同的二维表。
fn xlsx_tables(path: &Path) -> Result<Vec<Vec<Vec<String>>>, String> {
    let entries = read_zip(path)?;
    let part = |name: &str| -> Option<String> {
        entries
            .iter()
            .find(|e| e.name == name)
            .and_then(|e| e.bytes().ok())
            .map(|b| String::from_utf8_lossy(&b).to_string())
    };
    let shared = part("xl/sharedStrings.xml")
        .map(|x| parse::parse_shared_strings(&x))
        .unwrap_or_default();
    let date_xfs = part("xl/styles.xml")
        .map(|x| parse::parse_date_styles(&x))
        .unwrap_or_default();
    let wb = part("xl/workbook.xml").ok_or_else(|| {
        tr(
            "不是有效的 xlsx（缺少 xl/workbook.xml）",
            "Not a valid xlsx (missing xl/workbook.xml)",
        )
    })?;

    let mut rel_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(rels) = part("xl/_rels/workbook.xml.rels") {
        for tag in parse::xml_tags(&rels, "Relationship") {
            if let (Some(id), Some(target)) = (
                parse::xml_attr(&tag, "Id"),
                parse::xml_attr(&tag, "Target"),
            ) {
                rel_map.insert(id, target);
            }
        }
    }
    let mut sheet_parts: Vec<String> = Vec::new();
    for tag in parse::xml_tags(&wb, "sheet") {
        if let Some(rid) = parse::xml_attr(&tag, "r:id") {
            if let Some(target) = rel_map.get(&rid) {
                let t = target.trim_start_matches('/');
                let name = if t.starts_with("xl/") {
                    t.to_string()
                } else {
                    format!("xl/{}", t)
                };
                if !sheet_parts.contains(&name) {
                    sheet_parts.push(name);
                }
            }
        }
    }
    if sheet_parts.is_empty() {
        // 关系表缺失或写法不标准时，退回按文件名顺序读所有 worksheet
        let mut fallback: Vec<String> = entries
            .iter()
            .filter(|e| e.name.starts_with("xl/worksheets/") && e.name.ends_with(".xml"))
            .map(|e| e.name.clone())
            .collect();
        fallback.sort();
        sheet_parts = fallback;
    }

    let mut tables = Vec::new();
    for name in sheet_parts {
        let Some(xml) = part(&name) else { continue };
        let table = parse::xlsx_sheet_table(&xml, &shared, &date_xfs);
        if table.iter().any(|row| row.iter().any(|c| !c.is_empty())) {
            tables.push(table);
        }
    }
    if tables.is_empty() {
        return Err(tr(
            "Excel 里没有可提取的文字",
            "No readable text in the Excel file",
        ));
    }
    Ok(tables)
}

/// 网页版 .doc 的编码：先按 UTF-8 读，不行再按声明的代码页（台湾社多是 Big5）。
fn decode_html(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.trim_start_matches('\u{feff}').to_string();
    }
    // UTF-16 LE/BE BOM：去掉 BOM 后直接按 UTF-16 解，不能走 MultiByteToWideChar（那是单字节代码页）。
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
    let cp: u32 = if head.contains("gb2312") || head.contains("gbk") || head.contains("gb18030") {
        936
    } else {
        950
    };
    let wide = |buf: Option<&mut [u16]>| unsafe {
        windows::Win32::Globalization::MultiByteToWideChar(
            cp,
            windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            buf,
        )
    };
    let need = wide(None);
    if need <= 0 {
        return String::from_utf8_lossy(bytes).to_string();
    }
    let mut out = vec![0u16; need as usize];
    let got = wide(Some(&mut out));
    if got <= 0 {
        return String::from_utf8_lossy(bytes).to_string();
    }
    String::from_utf16_lossy(&out[..got as usize])
}

/// 取文档里的表格：docx（OOXML）、doc（OLE 文本流）、网页版 doc（HTML）、PDF 四种都归到
/// 「表 → 行 → 单元格（格内换行用 \n）」，后面的规则层不用关心来源格式。
fn document_tables(path: &Path) -> Result<Vec<Vec<Vec<String>>>, String> {
    let head = {
        use std::io::Read as _;
        let mut f = std::fs::File::open(path).map_err(|e| format!("打开失败: {}", e))?;
        let mut buf = Vec::new();
        f.by_ref()
            .take(1024)
            .read_to_end(&mut buf)
            .map_err(|e| format!("读取失败: {}", e))?;
        buf
    };
    if head.is_empty() {
        return Err(tr("文件是空的", "Empty file"));
    }
    let ext = ext_of(path);
    if ext == "doc" {
        return Err(tr(
            "不支持 .doc 文件，请先转换成 .docx 后再提取",
            "Legacy .doc is not supported; convert it to .docx first",
        ));
    }
    if ext == "xls" {
        return Err(tr(
            "不支持 .xls 文件，请先另存为 .xlsx 后再提取",
            "Legacy .xls is not supported; save it as .xlsx first",
        ));
    }
    if ext == "xlsx" || ext == "xlsm" {
        return xlsx_tables(path);
    }
    if head.starts_with(b"%PDF") {
        return pdf_tables(path);
    }
    if head.starts_with(b"PK\x03\x04") {
        // 扩展名被改过的 xlsx 也按内容认出来（xlsx 同样以 word/document.xml 之外的工作表存放）
        if let Ok(entries) = read_zip(path) {
            if entries.iter().any(|e| e.name == "xl/workbook.xml") {
                return xlsx_tables(path);
            }
        }
        let xml = docx_xml(path)?;
        let tables = crate::docs::text_ops::docx_table_cells(&xml);
        if !tables.is_empty() {
            return Ok(tables);
        }
        // 老版本「文件格式转换」把 .doc 表格拍平成 “a | b | c” 的普通段落，没有 w:tbl；
        // 按段落还原行列，避免这类 docx 直接报「没读到客人信息」。
        let lines = crate::docs::text_ops::docx_paragraph_lines(&xml);
        return Ok(parse::tables_from_flat_paragraphs(&lines));
    }
    if head.starts_with(b"{\\rtf") {
        return Err(tr(
            "这是 RTF 文档，请用 Word/WPS 另存为 .docx 后再提取",
            "This is an RTF file; save it as .docx first",
        ));
    }
    if parse::looks_html(&head) {
        let bytes = std::fs::read(path).map_err(|e| format!("读取失败: {}", e))?;
        return Ok(parse::tables_from_html(&decode_html(&bytes)));
    }
    let raw = crate::docs::doc_binary::doc_raw_text(path)?;
    Ok(parse::tables_from_doc_stream(&raw))
}

/// PDF → 表格。pdf_extract 会顺着页面里的横竖线还原出单元格（合并格带 span），
/// 没有表格线的页退化成「一行一格」，交给规则层按内容认。
fn pdf_tables(path: &Path) -> Result<Vec<Vec<Vec<String>>>, String> {
    use crate::docs::pdf_extract::{self, PageItem};
    let pages = pdf_extract::extract(path, &|| false)?;
    let mut tables: Vec<Vec<Vec<String>>> = Vec::new();
    let mut loose: Vec<Vec<String>> = Vec::new();
    for page in pages.iter() {
        for item in page.items.iter() {
            match item {
                PageItem::Table(t) => {
                    let rows: Vec<Vec<String>> = t
                        .rows
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|c| {
                                    c.text
                                        .lines()
                                        .map(|l| l.trim())
                                        .filter(|l| !l.is_empty())
                                        .collect::<Vec<&str>>()
                                        .join("\n")
                                })
                                .collect::<Vec<String>>()
                        })
                        .collect();
                    if rows.len() > 1 {
                        tables.push(rows);
                    }
                }
                PageItem::Line(line) => {
                    let text = line.text.trim();
                    if !text.is_empty() {
                        loose.push(vec![text.to_string()]);
                    }
                }
                PageItem::Image(_) => {}
            }
        }
    }
    if !tables.is_empty() {
        // 表格外的抬头（團號 / PERIOD / 出發日期）对「出发日」有用，补到最后一张表后面
        if !loose.is_empty() {
            tables.push(loose);
        }
        return Ok(tables);
    }
    if loose.is_empty() {
        return Err(tr(
            "PDF 里没有可提取的文字（可能是扫描件），请先转成 Word 或 Excel 再提取",
            "No text in this PDF (probably a scan); convert it to Word/Excel first",
        ));
    }
    // 没有表格线：把整页文字按行塞进一列表格，至少能给出可读的错误而不是空表
    Ok(vec![loose])
}

/// 解析一个分房表文档：出发日优先取表头「期間：2026/12/04～2026/12/11」，
/// 取不到才按系统当天算年岁。姓名与备注在这里繁转简。
fn parse_document(path: &Path) -> Result<(Vec<parse::Guest>, DepDate), String> {
    let tables = document_tables(path)?;
    let (mut guests, at) = collect_guests(&tables);
    if guests.is_empty() {
        return Err(tr(
            "没读到客人信息（表格模板不符，或文档里没有文字）",
            "No guests found (unexpected table layout or no text)",
        ));
    }
    let at = at.unwrap_or_else(|| {
        let (y, m, d) = crate::idcard::chrono_like_now();
        (y, m, d as u32)
    });
    for g in guests.iter_mut() {
        g.name = to_simplified(&g.name);
        g.remark = to_simplified(&g.remark);
    }
    Ok((guests, at))
}

// ============== 命令 ==============

#[tauri::command]
pub async fn room_pick(app: AppHandle) -> Result<Vec<PickItem>, String> {
    crate::license::gate()?;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let label = tr(
            "分房表（Word .docx / Excel .xlsx / PDF）",
            "Rooming list (.docx / .xlsx / PDF)",
        );
        app.dialog()
            .file()
            .add_filter(label.as_str(), PICK_EXTS)
            .set_title(tr("选择分房表文档", "Choose rooming list"))
            .blocking_pick_files()
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(list) = picked else {
        return Ok(Vec::new());
    };
    Ok(inspect_paths(list.into_iter().map(|f| f.to_string()).collect()))
}

#[tauri::command]
pub fn room_inspect(paths: Vec<String>) -> Vec<PickItem> {
    inspect_paths(paths)
}

#[tauri::command]
pub fn room_cancel(state: State<'_, RoomListState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub async fn room_open_outdir(
    app: AppHandle,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    crate::license::gate()?;
    let dir = crate::docs::resolve_output_dir(&app);
    crate::reveal::open_folder_selecting(&dir, paths.as_deref().unwrap_or(&[]))
}

#[tauri::command]
pub async fn room_start(
    app: AppHandle,
    state: State<'_, RoomListState>,
    job: RoomJob,
) -> Result<(), String> {
    crate::license::gate()?;
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(tr(
            "已有提取任务在进行中",
            "An extraction task is already running",
        ));
    }
    let mut legacy_docs: Vec<String> = Vec::new();
    let mut legacy_xls: Vec<String> = Vec::new();
    let mut valid: Vec<String> = Vec::new();
    for file in job.files {
        let pp = Path::new(&file);
        if !pp.is_file() {
            continue;
        }
        let ext = ext_of(pp);
        if ext == "doc" {
            legacy_docs.push(
                pp.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
            );
            continue;
        }
        if ext == "xls" {
            legacy_xls.push(
                pp.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
            );
            continue;
        }
        if supported(&ext) {
            valid.push(file);
        }
    }
    if !legacy_docs.is_empty() {
        state.running.store(false, Ordering::SeqCst);
        return Err(format!(
            "{}：{}",
            legacy_docs.join("、"),
            tr(
                "不支持 .doc 文件，请先转换成 .docx 后再提取",
                "Legacy .doc is not supported; convert it to .docx first"
            )
        ));
    }
    if !legacy_xls.is_empty() {
        state.running.store(false, Ordering::SeqCst);
        return Err(format!(
            "{}：{}",
            legacy_xls.join("、"),
            tr(
                "不支持 .xls 文件，请先另存为 .xlsx 后再提取",
                "Legacy .xls is not supported; save it as .xlsx first"
            )
        ));
    }
    if valid.is_empty() {
        state.running.store(false, Ordering::SeqCst);
        return Err(tr(
            "请先选择至少一个分房表文档",
            "Add at least one rooming list",
        ));
    }
    state.cancel.store(false, Ordering::SeqCst);

    let outdir = crate::docs::resolve_output_dir(&app);
    let app_handle = app.clone();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_job(&app_handle, &valid, &outdir)
        }));
        let payload = match outcome {
            Ok(Ok(p)) => p,
            Ok(Err(message)) => DonePayload {
                ok: false,
                message,
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
                rows: 0,
            },
            Err(_) => DonePayload {
                ok: false,
                message: tr(
                    "提取失败：解析分房表时出现异常",
                    "Failed: the rooming list could not be parsed",
                ),
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
                rows: 0,
            },
        };
        let st = app_handle.state::<RoomListState>();
        st.running.store(false, Ordering::SeqCst);
        let _ = app_handle.emit_to("main", "room-done", payload);
    });

    Ok(())
}

fn run_job(app: &AppHandle, files: &[String], outdir: &Path) -> Result<DonePayload, String> {
    emit_progress(app, 0.0, &tr("准备中", "Preparing"), "");
    let total_files = files.len().max(1);
    let mut outputs: Vec<OutputItem> = Vec::new();
    let mut rows_total = 0usize;

    for (i, file) in files.iter().enumerate() {
        let st = app.state::<RoomListState>();
        if st.cancel.load(Ordering::SeqCst) {
            return Err(tr("已取消", "Cancelled"));
        }
        let p = Path::new(file);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let stem = p
            .file_stem()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "分房表".to_string());

        let base = i as f32 / total_files as f32 * 100.0;
        let span = 100.0 / total_files as f32;

        emit_progress(
            app,
            base + span * 0.1,
            &tr("解析分房表", "Reading rooming list"),
            &name,
        );
        let (guests, at) = parse_document(p).map_err(|e| format!("{}：{}", name, e))?;

        emit_progress(
            app,
            base + span * 0.6,
            &tr("整理客人信息", "Building guest rows"),
            &name,
        );
        let table = build_table(&guests, at);
        let out = unique_path(outdir, &format!("{}-客人信息", stem), ".xlsx");
        crate::docs::office_write::rows_to_xlsx(&table, &tr("客人信息", "Guests"), &out)?;
        if !out.exists() {
            return Err(tr("提取产物缺失", "Output file is missing").to_string());
        }

        rows_total += guests.len();
        outputs.push(OutputItem {
            path: out.to_string_lossy().to_string(),
            name: out
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            note: format!("{} {}", guests.len(), tr("条记录", "records")),
        });
        emit_progress(app, base + span, &tr("完成", "Done"), &name);
    }

    emit_progress(app, 100.0, &tr("完成", "Done"), "");
    Ok(DonePayload {
        ok: true,
        message: format!(
            "{}{} {}",
            tr("完成：共整理", "Done:"),
            rows_total,
            tr("位客人", "guests")
        ),
        outdir: outdir.to_string_lossy().to_string(),
        outputs,
        rows: rows_total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实分房表端到端回归：设了 ROOM_DOCX 才跑（.doc 也指到同一个变量即可）。
    ///   $env:ROOM_DOCX="D:\...\1204 重慶8天--分房表.doc"; cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn parses_real_rooming_list() {
        let Ok(path) = std::env::var("ROOM_DOCX") else {
            return;
        };
        let (guests, at) = parse_document(Path::new(&path)).unwrap();
        assert_eq!(at, (2026, 12, 4), "应从表头「期間」取到出发日");
        for (i, g) in guests.iter().enumerate() {
            println!(
                "{:02}\t{}\t{}\t{}\t{}\t{}\t{}",
                i + 1,
                g.name,
                g.gender,
                g.birth,
                g.doc_no,
                parse::age_text(&g.birth, at),
                g.remark
            );
        }
        assert_eq!(guests.len(), 20);
        assert_eq!(guests[0].name, "卜 惠珠");
        assert_eq!(guests[1].name, "赖 庄胜");
        assert_eq!(guests[0].doc_no, "06716499");
        assert_eq!(parse::age_text(&guests[0].birth, at), "59岁3个月");
        assert_eq!(guests[19].name, "陈 宏康");
        assert_eq!(guests[19].doc_no, "08642828");
        assert!(guests[19].remark.contains("T/L"));
    }
}