// 文档日期格式调整（业务工具）：doc / docx / xls / xlsx → 统一成选定的日期写法。
//
// 真正的改写引擎在 `docs::date_fix`：那里按 ZIP 部件处理 docx / xlsx，旧版 doc / xls
// 先经文档转换组件转成新格式再改。这一层只负责「选文件 → 入队 → 逐文件转进度 → 汇总产物」，
// 与铁路订车单、分房表那些业务工具保持同一套前端交互（气泡内完成）。
//
// 文档其它内容一律不动：只有日期文字与日期单元格的显示格式会变。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

/// 支持的扩展名（大小写不敏感）
pub const EXTS: [&str; 4] = ["doc", "docx", "xls", "xlsx"];

#[derive(Default)]
pub struct DocDateState {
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
    reason: String,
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
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn file_stem_of(path: &Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "文档".to_string())
}

fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{} B", bytes)
    } else if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{:.1} MB", b / (KB * KB))
    }
}

/// doc / xls 没法原地改文本，产物一律落到新格式
fn target_ext(ext: &str) -> &'static str {
    match ext {
        "doc" => "docx",
        "xls" => "xlsx",
        "docx" => "docx",
        _ => "xlsx",
    }
}

fn unique_path(dir: &Path, stem: &str, suffix: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{}{}{}", stem, suffix, ext));
    let mut n = 1;
    while candidate.exists() {
        candidate = dir.join(format!("{}{}({}){}", stem, suffix, n, ext));
        n += 1;
    }
    candidate
}

fn inspect_one(path: &Path) -> PickItem {
    let name = file_name_of(path);
    let ext = ext_of(path);
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let (ok, reason) = if !EXTS.contains(&ext.as_str()) {
        (
            false,
            tr(
                "只支持 doc / docx / xls / xlsx",
                "Only doc/docx/xls/xlsx are supported",
            ),
        )
    } else if size == 0 {
        (false, tr("文件是空的", "The file is empty"))
    } else if size > crate::docs::MAX_FILE_BYTES {
        (
            false,
            tr("文件超过 2GB，无法处理", "Larger than 2GB, cannot process"),
        )
    } else {
        (true, String::new())
    };
    PickItem {
        path: path.to_string_lossy().to_string(),
        name,
        size_label: human_size(size),
        ok,
        reason,
    }
}

fn inspect_paths(paths: Vec<String>) -> Vec<PickItem> {
    let mut out: Vec<PickItem> = Vec::new();
    for p in paths {
        let item = inspect_one(Path::new(&p));
        if out.iter().any(|x| x.path == item.path) {
            continue;
        }
        out.push(item);
    }
    out
}

// ---------------- 命令 ----------------

#[tauri::command]
pub async fn docdate_pick(app: AppHandle) -> Result<Vec<PickItem>, String> {
    crate::license::gate()?;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let label = tr("Word / Excel 文档", "Word / Excel documents");
        app.dialog()
            .file()
            .add_filter(label.as_str(), &EXTS)
            .set_title(tr(
                "选择要统一日期格式的文档",
                "Choose documents to adjust dates",
            ))
            .blocking_pick_files()
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(list) = picked else {
        return Ok(Vec::new());
    };
    let mut paths = Vec::with_capacity(list.len());
    for f in list {
        paths.push(f.to_string());
    }
    Ok(inspect_paths(paths))
}

#[tauri::command]
pub fn docdate_inspect(paths: Vec<String>) -> Vec<PickItem> {
    inspect_paths(paths)
}

#[tauri::command]
pub fn docdate_cancel(state: State<'_, DocDateState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub async fn docdate_open_outdir(
    app: AppHandle,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    crate::license::gate()?;
    let dir = crate::docs::resolve_output_dir(&app);
    crate::reveal::open_folder_selecting(&dir, paths.as_deref().unwrap_or(&[]))
}

#[tauri::command]
pub async fn docdate_start(
    app: AppHandle,
    state: State<'_, DocDateState>,
    files: Vec<String>,
    format: String,
) -> Result<(), String> {
    crate::license::gate()?;
    if crate::docs::date_fix::parse_format(&format).is_none() {
        return Err(tr("未知的日期格式，请重新选择", "Unknown date format"));
    }
    if files.is_empty() {
        return Err(tr("没有要处理的文件", "No files to process"));
    }
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(tr("已有任务在进行中", "A task is already running"));
    }
    state.cancel.store(false, Ordering::SeqCst);

    let outdir = crate::docs::resolve_output_dir(&app);
    let app_handle = app.clone();
    std::thread::spawn(move || {
        // 与文档工具一致：解析/转换里万一 panic 也要把结束事件发出去，
        // 否则前端会一直停在进度页。
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&app_handle, &files, &format, &outdir)
        }));

        let payload = match outcome {
            Ok(payload) => payload,
            Err(_) => DonePayload {
                ok: false,
                message: tr("处理失败：解析文件时出现异常", "Failed: the parser threw an error"),
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
            },
        };

        let state = app_handle.state::<DocDateState>();
        state.running.store(false, Ordering::SeqCst);
        if let Some(w) = app_handle.get_webview_window("main") {
            let _ = w.emit("docdate-done", payload);
        }
    });
    Ok(())
}

fn cancelled(app: &AppHandle) -> bool {
    app.state::<DocDateState>().cancel.load(Ordering::SeqCst)
}

fn run(app: &AppHandle, files: &[String], format: &str, outdir: &Path) -> DonePayload {
    let total = files.len().max(1);
    let suffix = tr("_日期格式", "_dates");
    let mut outputs: Vec<OutputItem> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for (i, file) in files.iter().enumerate() {
        if cancelled(app) {
            failures.push(tr("任务已取消", "Task cancelled"));
            break;
        }
        let src = PathBuf::from(file);
        let name = file_name_of(&src);
        let ext = ext_of(&src);
        if !EXTS.contains(&ext.as_str()) {
            failures.push(format!(
                "{}：{}",
                name,
                tr(
                    "只支持 doc / docx / xls / xlsx",
                    "only doc/docx/xls/xlsx are supported"
                )
            ));
            continue;
        }

        let out_ext = target_ext(&ext);
        let dst = unique_path(
            outdir,
            &file_stem_of(&src),
            &suffix,
            &format!(".{}", out_ext),
        );
        let progress = |p: f32, label: &str| {
            let overall = (i as f32 + p.clamp(0.0, 100.0) / 100.0) / total as f32 * 100.0;
            let _ = app.emit_to(
                "main",
                "docdate-progress",
                ProgressPayload {
                    percent: overall.min(99.0),
                    label: label.to_string(),
                    name: name.clone(),
                },
            );
        };

        match crate::docs::date_fix::apply(app, &src, &dst, format, &|| cancelled(app), &progress) {
            Ok(note) => outputs.push(OutputItem {
                path: dst.to_string_lossy().to_string(),
                name: file_name_of(&dst),
                note,
            }),
            Err(err) => {
                let _ = std::fs::remove_file(&dst);
                if err == "已取消" {
                    failures.push(tr("任务已取消", "Task cancelled"));
                    break;
                }
                failures.push(format!("{}：{}", name, err));
            }
        }
    }

    let ok = !outputs.is_empty();
    let message = if ok {
        if failures.is_empty() {
            format!(
                "{} {} {}",
                tr("完成", "Finished"),
                outputs.len(),
                tr("个文件", "files")
            )
        } else {
            format!(
                "{} {} {} {}",
                tr("完成", "Finished"),
                outputs.len(),
                tr("个文件，未处理", "files, skipped"),
                failures.len()
            )
        }
    } else if failures.is_empty() {
        tr("没有可处理的文件", "Nothing to process")
    } else {
        failures.join("\n")
    };

    DonePayload {
        ok,
        message,
        outdir: outdir.to_string_lossy().to_string(),
        outputs,
    }
}