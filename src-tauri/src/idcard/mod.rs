// 批量证件照信息提取：图片 / PDF / Word → 本机 OCR → 整理成 Excel。
//
// 识别全部在随包 Python sidecar 里完成（PP-OCRv4 ONNX，模型首用下载缓存），
// 证件信息不出本机。Rust 侧只负责：选文件、校验、拉起 sidecar、逐行转进度、
// 汇总字段并复用 docs/office_write 的 rows_to_xlsx 出表。
//
// 表头固定七列：游客姓名 性别 出生日期 证件类型 证件号码 国籍 年岁。
// 证件类型只允许七类：身份证 / 护照 / 赴台证 / 港澳通行证 / 军官证 / 台胞证 / 回乡证。

pub mod models;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

const TIMEOUT_SECS: u64 = 1200;

/// 进度分段：模型下载/加载 0~15%，OCR 识别 15~95%，出表 95~100%。
/// 早前是 20 / 20+0.75，两处弊病：20% 恰好是「模型就绪」的终点，看起来像卡死；
/// 而 95~100 从来没被上报，最后一格永远到不了。
const MODEL_END: f32 = 15.0;
const OCR_START: f32 = 15.0;
const OCR_END: f32 = 95.0;
const SHEET_START: f32 = 95.0;
/// 轮询 sidecar 进度的间隔；150ms 会让细粒度 tick 被吞掉一半。
const POLL_MS: u64 = 100;

pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "gif",
];
pub const DOC_EXTS: &[&str] = &["pdf", "docx"];

#[derive(Default)]
pub struct IdCardState {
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
pub struct IdCardJob {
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

/// sidecar 回传的单条证件记录。
#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
struct CardRow {
    #[serde(default)]
    name: String,
    #[serde(default)]
    gender: String,
    #[serde(default)]
    birth: String,
    #[serde(default, rename = "docType")]
    doc_type: String,
    #[serde(default, rename = "docNo")]
    doc_no: String,
    #[serde(default)]
    nationality: String,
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
    rows: Vec<CardRow>,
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
        "idcard-progress",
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

#[tauri::command]
pub async fn id_pick(app: AppHandle) -> Result<Vec<PickItem>, String> {
    crate::license::gate()?;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        // 图片与文档合到一个筛选器，避免下拉里出现两个同类选项。
        let mut exts: Vec<&str> = IMAGE_EXTS.to_vec();
        exts.extend_from_slice(DOC_EXTS);
        let label = tr("证件图片或文档", "Card images / documents");
        app.dialog()
            .file()
            .add_filter(label.as_str(), &exts)
            .set_title(tr("选择证件图片或文档", "Choose card images or documents"))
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
pub fn id_inspect(paths: Vec<String>) -> Vec<PickItem> {
    inspect_paths(paths)
}

#[tauri::command]
pub fn id_status(app: AppHandle) -> (bool, String) {
    models::status(&app)
}

#[tauri::command]
pub fn id_cancel(state: State<'_, IdCardState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub async fn id_open_outdir(
    app: AppHandle,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    crate::license::gate()?;
    let dir = crate::docs::resolve_output_dir(&app);
    crate::reveal::open_folder_selecting(&dir, paths.as_deref().unwrap_or(&[]))
}

#[tauri::command]
pub async fn id_start(
    app: AppHandle,
    state: State<'_, IdCardState>,
    job: IdCardJob,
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
        return Err(tr("请先选择至少一个证件文件", "Add at least one card file"));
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
                message: tr("提取失败：处理证件时出现异常", "Failed: processing threw an error"),
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
                rows: 0,
            },
        };
        let st = app_handle.state::<IdCardState>();
        st.running.store(false, Ordering::SeqCst);
        let _ = app_handle.emit_to("main", "idcard-done", payload);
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
    let path = dir.join(format!("idcard-{}.json", tag));
    std::fs::write(
        &path,
        serde_json::to_vec(paths).map_err(|e| format!("序列化路径失败: {}", e))?,
    )
    .map_err(|e| format!("写临时文件失败: {}", e))?;
    Ok(path)
}

/// 按出生日期算周岁；生日未到减一。无法解析返回空串。
fn calc_age(birth: &str) -> String {
    let parts: Vec<&str> = birth.split('-').collect();
    if parts.len() != 3 {
        return String::new();
    }
    let Ok(y) = parts[0].parse::<i32>() else { return String::new() };
    let Ok(mo) = parts[1].parse::<i32>() else { return String::new() };
    let Ok(d) = parts[2].parse::<i32>() else { return String::new() };
    let now = chrono_like_now();
    let mut age = now.0 - y;
    if (now.1, now.2) < (mo, d) {
        age -= 1;
    }
    if age < 0 || age > 130 {
        return String::new();
    }
    age.to_string()
}

/// 系统当天日期（年, 月, 日）。按 UTC 时间戳拆解，不引入 chrono。
/// 分房表也要用（表头里没有「期間」时按当天算年岁），所以开放给 crate 内其它模块。
pub(crate) fn chrono_like_now() -> (i32, i32, i32) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // 不引入 chrono 依赖：用本地时间拆解（与既有项目不新增依赖的偏好一致）。
    let secs = now as i64;
    let days = secs.div_euclid(86400);
    let mut year = 1970i32;
    let mut day_of_year = days;
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let ydays = if leap { 366 } else { 365 };
        if day_of_year < ydays as i64 {
            break;
        }
        day_of_year -= ydays as i64;
        year += 1;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let month_days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 1i32;
    let mut rest = day_of_year;
    for &md in &month_days {
        if rest < md as i64 {
            break;
        }
        rest -= md as i64;
        month += 1;
    }
    (year, month, (rest + 1) as i32)
}

fn run_job(app: &AppHandle, files: &[String], outdir: &Path) -> Result<DonePayload, String> {
    emit_progress(app, 0.0, &tr("准备中", "Preparing"), "");

    let ready = models::ensure(app, &|pct, label| {
        emit_progress(app, pct * MODEL_END / 100.0, label, "");
    })?;

    let root = crate::docs::sidecar_pdf::resolve_root(app)
        .ok_or_else(|| tr("内置识别引擎未随包安装", "The OCR engine is not installed"))?;
    let site = crate::docs::sidecar_deps::ensure(app)
        .map_err(|e| format!("{}: {}", tr("图像依赖未就绪", "Image deps not ready"), e))?;

    let py = root.join("python").join("python.exe");
    let script = root.join("scripts").join("idcard_ocr.py");
    if !script.exists() {
        return Err(tr("缺少提取脚本 idcard_ocr.py", "Missing idcard_ocr.py").to_string());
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

    let out = unique_path(outdir, &tr("证件信息表", "Card info"), ".xlsx");

    let state = app.state::<IdCardState>();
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
    // 读取线程只把最新进度写进共享状态，由主工作线程轮询转发事件，
    // 避免子线程直接 emit 在部分环境下事件不到达前端。
    let latest = Arc::new(Mutex::<Option<(f32, String, String)>>::new(None));
    let latest_reader = latest.clone();
    let reader = std::thread::spawn(move || {
        let mut final_msg: Option<LineMsg> = None;
        let mut rows: Vec<CardRow> = Vec::new();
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
                    rows = msg.rows;
                } else if msg.t == "done" {
                    final_msg = Some(msg);
                }
            }
        }
        (final_msg, rows)
    });

    let stderr = child.stderr.take();
    let err_buf = std::sync::Arc::new(Mutex::new(String::new()));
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
        let st = app.state::<IdCardState>();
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

    let (final_msg, rows) = reader.join().unwrap_or((None, Vec::new()));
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
            stderr_tail
                .trim()
                .lines()
                .last()
                .unwrap_or("")
                .to_string()
        } else {
            tr("识别未产出结果", "No result produced").to_string()
        };
        return Err(reason);
    }

    // 组装表头 + 数据行；年岁由 Rust 按出生日期推算。
    let header = vec![
        "游客姓名".to_string(),
        "性别".to_string(),
        "出生日期".to_string(),
        "证件类型".to_string(),
        "证件号码".to_string(),
        "国籍".to_string(),
        "年岁".to_string(),
    ];
    let mut table: Vec<Vec<String>> = vec![header];
    for r in rows.iter() {
        let age = calc_age(&r.birth);
        table.push(vec![
            r.name.clone(),
            r.gender.clone(),
            r.birth.clone(),
            r.doc_type.clone(),
            r.doc_no.clone(),
            r.nationality.clone(),
            age,
        ]);
    }

    emit_progress(app, SHEET_START, &tr("生成表格", "Writing sheet"), "");
    crate::docs::office_write::rows_to_xlsx(&table, tr("证件信息", "Cards").as_str(), &out)?;
    if !out.exists() {
        return Err(tr("提取产物缺失", "Output file is missing").to_string());
    }
    emit_progress(app, 100.0, &tr("完成", "Done"), "");

    let count = rows.len();
    let outputs = vec![OutputItem {
        path: out.to_string_lossy().to_string(),
        name: out
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        note: format!("{} {}", count, tr("条记录", "records")),
    }];

    let mut message = format!("{} {} {}", tr("完成：共提取", "Done:"), count, tr("条证件信息", "records"));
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
mod progress_parse_tests {
    use super::*;

    #[test]
    fn parses_progress_line() {
        let line = r#"{"t": "p", "pct": 0.16666666666666666, "label": "识别中", "name": "b02.jpg"}"#;
        let m: LineMsg = serde_json::from_str(line).unwrap();
        assert_eq!(m.t, "p");
        assert!((m.pct - 0.1666667).abs() < 1e-5);
        assert_eq!(m.name, "b02.jpg");
        assert!(m.rows.is_empty());
    }

    #[test]
    fn parses_done_line_without_rows() {
        let line = r#"{"t": "done", "status": "ok", "message": ""}"#;
        let m: LineMsg = serde_json::from_str(line).unwrap();
        assert_eq!(m.t, "done");
        assert_eq!(m.status, "ok");
        assert!(m.rows.is_empty());
    }
}
