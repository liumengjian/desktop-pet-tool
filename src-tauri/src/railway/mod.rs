// 铁路订车单信息提取：行程信息提示 PDF / 图片 → 本机 OCR → 按旅客透视成 Excel。
//
// 一页 PDF 通常是「十几张票平铺」的扫描件，版式固定（12306 行程信息提示）。
// 识别全部在随包 Python sidecar 里用 PP-OCR + 规则完成，不依赖大模型，
// 票面信息不出本机。Rust 侧沿用证件提取那一套：选文件 → 拉起 sidecar →
// 逐行转进度 → 汇总字段 → rows_to_xlsx 出表。
//
// 证件号在票面上本来就是打码的（7754616**），按原样写进表，不做补全。

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

/// 6 页 57 张票约 30 秒；给到 20 分钟足够应对几十页的团单。
const TIMEOUT_SECS: u64 = 1200;
const MODEL_END: f32 = 12.0;
const OCR_START: f32 = 12.0;
const OCR_END: f32 = 95.0;
const SHEET_START: f32 = 95.0;
const POLL_MS: u64 = 100;

pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp"];
pub const DOC_EXTS: &[&str] = &["pdf"];

#[derive(Default)]
pub struct RailState {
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
pub struct RailJob {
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

/// sidecar 回传的一名旅客（已按人透视，cells 是「区段 → 座位」）。
#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
struct TicketRow {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "docNo")]
    doc_no: String,
    #[serde(default, rename = "docType")]
    doc_type: String,
    #[serde(default)]
    cells: HashMap<String, String>,
    #[serde(default, rename = "seatCount")]
    _seat_count: usize,
    #[serde(default)]
    note: String,
}

/// 一段行程的班次信息（表尾行程行用）。
#[derive(Deserialize, Default, Clone)]
struct Leg {
    #[serde(default)]
    segment: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    train: String,
    #[serde(default)]
    time: String,
}

#[derive(Deserialize, Default)]
struct LineMsg {
    #[serde(default)]
    t: String,
    #[serde(default)]
    pct: f32,
    #[serde(default)]
    label: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    segments: Vec<String>,
    #[serde(default)]
    legs: Vec<Leg>,
    #[serde(default)]
    rows: Vec<TicketRow>,
    #[serde(default)]
    warnings: Vec<String>,
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn supported(ext: &str) -> bool {
    IMAGE_EXTS.contains(&ext) || DOC_EXTS.contains(&ext)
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
        "rail-progress",
        ProgressPayload {
            percent: percent.clamp(0.0, 100.0),
            label: label.to_string(),
            name: name.to_string(),
        },
    );
}

/// 「重庆西-成都东」→「重庆-成都」：分团表的行程列表头不写东/西/南/北。
fn short_segment(seg: &str) -> String {
    seg.split('-')
        .map(|s| {
            let mut chars: Vec<char> = s.chars().collect();
            if chars.len() > 2 {
                if let Some(last) = chars.last() {
                    if "东西南北".contains(*last) {
                        chars.pop();
                    }
                }
            }
            chars.into_iter().collect::<String>()
        })
        .collect::<Vec<String>>()
        .join("-")
}

/// 从文件名里取团号：「…成都B团林学顺.pdf」→「B团」；没有就返回「」。
/// 票面本身不打印团号，表尾那行「A团导游：xxx」只能这样定前缀。
fn group_prefix(files: &[String]) -> String {
    for f in files {
        let name = Path::new(f)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let chars: Vec<char> = name.chars().collect();
        for i in 1..chars.len() {
            if chars[i] == '团' && chars[i - 1].is_ascii_uppercase() {
                return format!("{}团", chars[i - 1]);
            }
        }
    }
    String::new()
}

/// 「2026-11-09」→「11.9」，与分团表表尾的写法一致。
fn md_of(date: &str) -> Option<String> {
    let parts: Vec<&str> = date.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let m: u32 = parts[1].parse().ok()?;
    let d: u32 = parts[2].parse().ok()?;
    Some(format!("{}.{}", m, d))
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

#[tauri::command]
pub async fn rail_pick(app: AppHandle) -> Result<Vec<PickItem>, String> {
    crate::license::gate()?;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let mut exts: Vec<&str> = DOC_EXTS.to_vec();
        exts.extend_from_slice(IMAGE_EXTS);
        let label = tr("订车单 PDF 或图片", "Ticket PDFs / images");
        app.dialog()
            .file()
            .add_filter(label.as_str(), &exts)
            .set_title(tr("选择行程信息提示 PDF 或图片", "Choose ticket PDFs or images"))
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
pub fn rail_inspect(paths: Vec<String>) -> Vec<PickItem> {
    inspect_paths(paths)
}

#[tauri::command]
pub fn rail_status(app: AppHandle) -> (bool, String) {
    crate::idcard::models::status(&app)
}

#[tauri::command]
pub fn rail_cancel(state: State<'_, RailState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub async fn rail_open_outdir(
    app: AppHandle,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    crate::license::gate()?;
    let dir = crate::docs::resolve_output_dir(&app);
    crate::reveal::open_folder_selecting(&dir, paths.as_deref().unwrap_or(&[]))
}

#[tauri::command]
pub async fn rail_start(
    app: AppHandle,
    state: State<'_, RailState>,
    job: RailJob,
) -> Result<(), String> {
    crate::license::gate()?;
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(tr("已有提取任务在进行中", "An extraction task is already running"));
    }
    let valid: Vec<String> = job
        .files
        .into_iter()
        .filter(|p| {
            let pp = Path::new(p);
            pp.is_file() && supported(&ext_of(pp))
        })
        .collect();
    if valid.is_empty() {
        state.running.store(false, Ordering::SeqCst);
        return Err(tr("请先选择至少一个订车单文件", "Add at least one ticket file"));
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
                message: tr("提取失败：处理订车单时出现异常", "Failed: processing threw an error"),
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
                rows: 0,
            },
        };
        let st = app_handle.state::<RailState>();
        st.running.store(false, Ordering::SeqCst);
        let _ = app_handle.emit_to("main", "rail-done", payload);
    });

    Ok(())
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

fn write_list(dir: &Path, tag: &str, paths: &[String]) -> Result<PathBuf, String> {
    let path = dir.join(format!("railway-{}.json", tag));
    std::fs::write(
        &path,
        serde_json::to_vec(paths).map_err(|e| format!("序列化路径失败: {}", e))?,
    )
    .map_err(|e| format!("写临时文件失败: {}", e))?;
    Ok(path)
}

fn run_job(app: &AppHandle, files: &[String], outdir: &Path) -> Result<DonePayload, String> {
    emit_progress(app, 0.0, &tr("准备中", "Preparing"), "");

    let ready = crate::idcard::models::ensure(app, &|pct, label| {
        emit_progress(app, pct * MODEL_END / 100.0, label, "");
    })?;

    let root = crate::docs::sidecar_pdf::resolve_root(app)
        .ok_or_else(|| tr("内置识别引擎未随包安装", "The OCR engine is not installed"))?;
    let site = crate::docs::sidecar_deps::ensure(app)
        .map_err(|e| format!("{}: {}", tr("图像依赖未就绪", "Image deps not ready"), e))?;

    let py = root.join("python").join("python.exe");
    let script = root.join("scripts").join("railway_ocr.py");
    if !script.exists() {
        return Err(tr("缺少提取脚本 railway_ocr.py", "Missing railway_ocr.py").to_string());
    }

    let tmp = std::env::temp_dir();
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let list = write_list(&tmp, &stamp, files)?;

    let out = unique_path(outdir, &tr("铁路订车单信息表", "Railway tickets"), ".xlsx");

    let state = app.state::<RailState>();
    if state.cancel.load(Ordering::SeqCst) {
        let _ = std::fs::remove_file(&list);
        return Err(tr("已取消", "Cancelled"));
    }

    let mut cmd = Command::new(&py);
    cmd.current_dir(root.join("python"));
    cmd.arg(&script)
        .arg("--list")
        .arg(&list)
        .arg("--det")
        .arg(&ready.det)
        .arg("--rec")
        .arg(&ready.rec)
        .arg("--dict")
        .arg(&ready.dict);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("PYTHONUNBUFFERED", "1");
    cmd.env("PDFCONV_SITE_PACKAGES", &site);
    cmd.env("FACE_DEPS", &ready.deps);
    cmd.env_remove("PYTHONPATH");
    crate::proc::hide_console_low_priority(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}: {}", tr("启动识别引擎失败", "Failed to start engine"), e))?;

    let stdout = child.stdout.take();
    // 读取线程只把最新进度写进共享状态，由主工作线程轮询转发，避免子线程直接 emit。
    let latest = Arc::new(Mutex::<Option<(f32, String, String)>>::new(None));
    let latest_reader = latest.clone();
    let reader = std::thread::spawn(move || {
        let mut final_msg: Option<LineMsg> = None;
        let mut segments: Vec<String> = Vec::new();
        let mut legs: Vec<Leg> = Vec::new();
        let mut rows: Vec<TicketRow> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                let Ok(msg) = serde_json::from_str::<LineMsg>(&line) else {
                    continue;
                };
                if msg.t == "p" {
                    let pct = OCR_START + msg.pct.clamp(0.0, 1.0) * (OCR_END - OCR_START);
                    *latest_reader.lock().unwrap() =
                        Some((pct, msg.label.clone(), msg.name.clone()));
                } else if msg.t == "rows" {
                    segments = msg.segments;
                    legs = msg.legs;
                    rows = msg.rows;
                    warnings = msg.warnings;
                } else if msg.t == "done" {
                    final_msg = Some(msg);
                }
            }
        }
        (final_msg, segments, legs, rows, warnings)
    });

    let stderr = child.stderr.take();
    let err_buf = Arc::new(Mutex::new(String::new()));
    let err_sink = err_buf.clone();
    let err_thread = std::thread::spawn(move || {
        if let Some(err) = stderr {
            for line in BufReader::new(err).lines() {
                let Ok(line) = line else { break };
                let mut buf = err_sink.lock().unwrap();
                buf.push_str(&line);
                buf.push('\n');
                if buf.len() > 4000 {
                    let cut = buf.len() - 2000;
                    buf.drain(..cut);
                }
            }
        }
    });

    let start = Instant::now();
    let mut cancelled = false;
    loop {
        let st = app.state::<RailState>();
        if st.cancel.load(Ordering::SeqCst) {
            cancelled = true;
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        if let Some((pct, label, name)) = latest.lock().unwrap().take() {
            emit_progress(app, pct, &label, &name);
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > Duration::from_secs(TIMEOUT_SECS) {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(POLL_MS));
            }
            Err(e) => return Err(format!("等待识别进程失败: {}", e)),
        }
    }

    let (final_msg, segments, legs, rows, warnings) =
        reader
            .join()
            .unwrap_or((None, Vec::new(), Vec::new(), Vec::new(), Vec::new()));
    let _ = err_thread.join();
    if let Some((pct, label, name)) = latest.lock().unwrap().take() {
        emit_progress(app, pct, &label, &name);
    }
    let _ = std::fs::remove_file(&list);

    if cancelled {
        let _ = std::fs::remove_file(&out);
        return Err(tr("已取消", "Cancelled"));
    }

    let msg = final_msg.unwrap_or_default();
    if msg.status != "ok" || rows.is_empty() {
        let detail = msg.message.clone();
        let stderr_tail = err_buf.lock().unwrap().clone();
        let reason = if !detail.is_empty() {
            detail
        } else if !stderr_tail.trim().is_empty() {
            stderr_tail.trim().lines().last().unwrap_or("").to_string()
        } else {
            tr("识别未产出结果", "No result produced").to_string()
        };
        return Err(reason);
    }

    // 表头对齐旅行社分团表：序号 / 收客姓名 / 护照号码 / 各区段座位 / 备注 / 备注 / 电话
    let mut header = vec![
        "序号".to_string(),
        "收客姓名".to_string(),
        "护照号码".to_string(),
    ];
    header.extend(segments.iter().map(|s| short_segment(s)));
    header.push("备注".to_string());
    header.push("备注".to_string());
    header.push("电话".to_string());

    // 证件类型不是护照的（居民户口簿 / 身份证）通常是全陪或导游，票上有票但不进客人行，
    // 归到表尾的「导游」行；只有当整份都是护照时才不区分，避免国内团被清空。
    let has_passport = rows
        .iter()
        .any(|r| r.doc_type.contains("护照") || r.doc_type.contains("通行证"));
    let (guests, guides): (Vec<&TicketRow>, Vec<&TicketRow>) = if has_passport {
        rows.iter()
            .partition(|r| r.doc_type.contains("护照") || r.doc_type.contains("通行证"))
    } else {
        (rows.iter().collect(), Vec::new())
    };

    let mut table: Vec<Vec<String>> = vec![header];
    for (i, r) in guests.iter().enumerate() {
        let mut line = vec![(i + 1).to_string(), r.name.clone(), r.doc_no.clone()];
        for seg in segments.iter() {
            line.push(r.cells.get(seg).cloned().unwrap_or_default());
        }
        line.push(r.note.clone());
        line.push(String::new());
        line.push(String::new());
        table.push(line);
    }

    // 表尾：紧接客人行，一整块合并单元格（A 列起跨到最后一列），
    // 里面按行写「11.9 G8614 重庆西-成都东 10:40开」和导游，行高按行数撑开。
    let mut footer_lines: Vec<String> = Vec::new();
    for leg in legs.iter() {
        let mut text = String::new();
        if let Some(d) = md_of(&leg.date) {
            text.push_str(&d);
            text.push(' ');
        }
        if !leg.train.is_empty() {
            text.push_str(&leg.train);
            text.push(' ');
        }
        if !leg.segment.is_empty() {
            text.push_str(&leg.segment);
            text.push(' ');
        }
        if !leg.time.is_empty() {
            text.push_str(&leg.time);
            text.push_str("开");
        }
        let text = text.trim().to_string();
        if !text.is_empty() {
            footer_lines.push(text);
        }
    }
    if !guides.is_empty() {
        let names: Vec<String> = guides.iter().map(|g| g.name.clone()).collect();
        // 文件名里常写「A团」「B团」，票面上没有团号，就借文件名定这个前缀
        let prefix = group_prefix(files);
        footer_lines.push(format!("{}导游：{}", prefix, names.join("、")));
    }

    let total_cols = 3 + segments.len() + 3;
    let table_rows = table.len(); // 表头 + 客人行
    let mut footer_row = None;
    if !footer_lines.is_empty() {
        let mut block = vec![String::new(); total_cols];
        block[0] = footer_lines.join("\n");
        table.push(block);
        footer_row = Some(table.len() - 1);
    }

    // 列宽：序号窄，姓名 / 护照号够长，区段列按「05车02A」留够，备注与电话常规。
    let mut widths: Vec<f64> = vec![6.0, 22.0, 18.0];
    for _ in segments.iter() {
        widths.push(14.0);
    }
    widths.push(18.0);
    widths.push(14.0);
    widths.push(14.0);

    let opts = crate::docs::office_write::GridOpts {
        widths,
        table_rows,
        body_height: 22.0,
        footer_merge: footer_row.map(|r| {
            // 一行字约 15pt，外加一点上下的余量
            let height = 15.0 * footer_lines.len() as f64 + 8.0;
            (r, 0, height)
        }),
    };

    emit_progress(app, SHEET_START, &tr("生成表格", "Writing sheet"), "");
    crate::docs::office_write::rows_to_xlsx_grid(
        &table,
        tr("铁路订车单", "Railway tickets").as_str(),
        &out,
        &opts,
    )?;
    if !out.exists() {
        return Err(tr("提取产物缺失", "Output file is missing").to_string());
    }
    emit_progress(app, 100.0, &tr("完成", "Done"), "");

    let count = rows.len();
    let guest_count = guests.len();
    let outputs = vec![OutputItem {
        path: out.to_string_lossy().to_string(),
        name: out
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        note: format!(
            "{} {} · {} {}",
            guest_count,
            tr("位客人", "guests"),
            segments.len(),
            tr("个区段", "legs")
        ),
    }];

    let mut message = format!(
        "{} {} {}，{} {}",
        tr("完成：共", "Done:"),
        guest_count,
        tr("位客人", "guests"),
        segments.len(),
        tr("个区段", "legs")
    );
    if !guides.is_empty() {
        let names: Vec<String> = guides.iter().map(|g| g.name.clone()).collect();
        message.push_str(&format!("；{}", tr("导游", "guide")));
        message.push(' ');
        message.push_str(&names.join("、"));
    }
    if !warnings.is_empty() {
        message.push_str(&format!("；{}：{}", tr("提示", "note"), warnings.join("；")));
    }
    if !msg.message.is_empty() {
        message.push_str(&format!("；{}", msg.message));
    }
    Ok(DonePayload {
        ok: true,
        message,
        outdir: outdir.to_string_lossy().to_string(),
        outputs,
        rows: count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rows_line() {
        let line = r#"{"t":"rows","segments":["重庆西-成都东"],"rows":[{"name":"SAIKO OKSANA","docNo":"6672371**","docType":"外国人护照","cells":{"重庆西-成都东":"05车02F"},"seatCount":1,"note":""}],"warnings":[]}"#;
        let m: LineMsg = serde_json::from_str(line).unwrap();
        assert_eq!(m.segments.len(), 1);
        assert_eq!(m.rows.len(), 1);
        assert_eq!(m.rows[0].cells.get("重庆西-成都东").unwrap(), "05车02F");
    }

    #[test]
    fn accepts_ticket_and_image_exts() {
        assert!(supported("pdf"));
        assert!(supported("jpg"));
        assert!(!supported("docx"));
    }

    #[test]
    fn shortens_station_names() {
        assert_eq!(short_segment("重庆西-成都东"), "重庆-成都");
        assert_eq!(short_segment("成都东-张家界西"), "成都-张家界");
        assert_eq!(short_segment("张家界西-重庆东"), "张家界-重庆");
        // 北京南 / 广州白云南 这类名字只去掉最后一位方位字
        assert_eq!(short_segment("北京南-上海虹桥"), "北京-上海虹桥");
    }

    #[test]
    fn formats_month_day() {
        assert_eq!(md_of("2026-11-09").as_deref(), Some("11.9"));
        assert_eq!(md_of("2026-11-12").as_deref(), Some("11.12"));
        assert!(md_of("").is_none());
    }
}