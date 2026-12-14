// 文件提取：选一个或多个文件夹，把里面（含各级子文件夹）的文件挖出来，
// 平铺后打成一个压缩包「文件提取结果.zip」，统一放在临时文件夹。
//
// 约束（与项目既有工具一致）：
//   - 压缩用依赖树里现成的 zip（只开 deflate），不额外引入压缩后端；
//   - 后台线程里跑，随时可取消，进度节流推给前端；
//   - 不跟随符号链接 / 目录联接，避免目录环，也不会把别的磁盘整盘搬进来；
//   - 压缩包内同名文件自动改成「名字 (2)」这种形式，并回报改名数量；
//   - 移动模式只在压缩包成功写完后才删源文件，打包失败不动原文件；
//   - 文件数量设上限，避免一次性把几十万条路径压进内存。

use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, State};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn tr(zh: &str, en: &str) -> String {
    crate::i18n::t(zh, en)
}

/// 压缩包固定名字（中英文界面都一样，和「证件信息表.xlsx」同类产物）。
const ZIP_STEM: &str = "文件提取结果";
/// 单次最多处理这么多个文件；到上限就停，避免内存被撑爆。
const MAX_FILES: usize = 200_000;
/// 回传给前端的错误最多几条，剩下的只计数。
const MAX_ERRORS: usize = 12;
/// 进度事件节流间隔。
const EMIT_MS: u128 = 120;

#[derive(Default)]
pub struct ExtractState {
    pub running: AtomicBool,
    /// 当前任务的取消标记；`ex_cancel` 把它置位。
    pub cancel: Mutex<Option<Arc<AtomicBool>>>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExtractJob {
    pub folders: Vec<String>,
    /// 只提取这些扩展名，逗号 / 空格分隔；留空 = 全部
    #[serde(default)]
    pub exts: String,
    /// true = 压缩包写完后再删除源文件
    #[serde(default)]
    pub move_files: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProgressPayload {
    /// scan（还在挖文件夹） / pack（正在写压缩包）
    phase: String,
    percent: f32,
    dirs: u64,
    found: u64,
    done: u64,
    total: u64,
    name: String,
}

#[derive(Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct DonePayload {
    ok: bool,
    canceled: bool,
    message: String,
    /// 产出的压缩包完整路径；取消或失败时为空
    zip: String,
    /// 压缩包所在的临时文件夹
    dir: String,
    dirs: u64,
    files: u64,
    renamed: u64,
    filtered: u64,
    failed: u64,
    bytes: u64,
    zip_bytes: u64,
    elapsed_ms: u64,
    truncated: bool,
    errors: Vec<String>,
}

fn normalize(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// 「jpg, .png；pdf」→ {"jpg", "png", "pdf"}
fn parse_exts(raw: &str) -> HashSet<String> {
    raw.split(|c: char| c == ',' || c == '，' || c == ';' || c == '；' || c.is_whitespace())
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn emit_progress(
    app: &AppHandle,
    phase: &str,
    percent: f32,
    dirs: u64,
    found: u64,
    done: u64,
    total: u64,
    name: &str,
) {
    let _ = app.emit_to(
        "main",
        "ex-progress",
        ProgressPayload {
            phase: phase.to_string(),
            percent: percent.clamp(0.0, 100.0),
            dirs,
            found,
            done,
            total,
            name: name.to_string(),
        },
    );
}

/// 压缩包里的重名：`报告.pdf` → `报告 (2).pdf`。只跟本批次已用过的名字比。
fn unique_entry_name(taken: &mut HashSet<String>, name: &str) -> (String, bool) {
    let as_path = Path::new(name);
    let stem = as_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_string());
    let ext = as_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    let mut candidate = name.to_string();
    let mut renamed = false;
    let mut n = 1;
    // Windows 文件名不区分大小写，这里统一按小写判重
    while taken.contains(&candidate.to_lowercase()) {
        n += 1;
        candidate = format!("{} ({}){}", stem, n, ext);
        renamed = true;
        if n > 9999 {
            break;
        }
    }
    taken.insert(candidate.to_lowercase());
    (candidate, renamed)
}

/// 临时文件夹里不覆盖已有产物：`文件提取结果.zip` → `文件提取结果 (2).zip`
fn unique_output(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{stem}.{ext}"));
    let mut n = 1;
    while candidate.exists() {
        n += 1;
        candidate = dir.join(format!("{stem} ({n}).{ext}"));
        if n > 9999 {
            break;
        }
    }
    candidate
}

struct ScanResult {
    files: Vec<PathBuf>,
    dirs: u64,
    filtered: u64,
    truncated: bool,
    errors: Vec<String>,
}

/// 广度优先把每个来源文件夹挖到底：目录进队列，文件进结果。
fn scan(
    app: &AppHandle,
    roots: &[PathBuf],
    exts: &HashSet<String>,
    cancel: &AtomicBool,
) -> ScanResult {
    let mut queue: VecDeque<PathBuf> = roots.iter().cloned().collect();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut dirs: u64 = 0;
    let mut filtered: u64 = 0;
    let mut truncated = false;
    let mut errors: Vec<String> = Vec::new();
    let mut last_emit = Instant::now();

    while let Some(dir) = queue.pop_front() {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        dirs += 1;
        let entries = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) => {
                if errors.len() < MAX_ERRORS {
                    errors.push(format!("{}: {}", dir.display(), e));
                }
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    if errors.len() < MAX_ERRORS {
                        errors.push(format!("{}: {}", dir.display(), e));
                    }
                    continue;
                }
            };
            let path = entry.path();
            // 符号链接 / 目录联接只跳过，不顺着走：既防目录环，也防把整盘搬进来
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                queue.push_back(path);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            if !exts.is_empty() {
                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if !exts.contains(&ext) {
                    filtered += 1;
                    continue;
                }
            }
            if files.len() >= MAX_FILES {
                truncated = true;
                break;
            }
            files.push(path);
        }

        let now = Instant::now();
        if now.duration_since(last_emit).as_millis() >= EMIT_MS {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| dir.to_string_lossy().to_string());
            emit_progress(app, "scan", 0.0, dirs, files.len() as u64, 0, 0, &name);
            last_emit = now;
        }
        if truncated {
            break;
        }
    }

    ScanResult {
        files,
        dirs,
        filtered,
        truncated,
        errors,
    }
}

fn run_job(
    app: &AppHandle,
    roots: Vec<PathBuf>,
    exts: HashSet<String>,
    move_files: bool,
    cancel: Arc<AtomicBool>,
) -> DonePayload {
    let started = Instant::now();
    let out_dir = crate::docs::resolve_output_dir(app);
    let mut payload = DonePayload {
        ok: true,
        dir: out_dir.to_string_lossy().to_string(),
        ..Default::default()
    };

    let scanned = scan(app, &roots, &exts, &cancel);
    payload.dirs = scanned.dirs;
    payload.filtered = scanned.filtered;
    payload.truncated = scanned.truncated;
    payload.errors.extend(scanned.errors);

    if cancel.load(Ordering::SeqCst) {
        payload.canceled = true;
        payload.elapsed_ms = started.elapsed().as_millis() as u64;
        return payload;
    }
    if scanned.files.is_empty() {
        payload.elapsed_ms = started.elapsed().as_millis() as u64;
        return payload;
    }

    let zip_path = unique_output(&out_dir, ZIP_STEM, "zip");
    let file = match fs::File::create(&zip_path) {
        Ok(f) => f,
        Err(e) => {
            payload.ok = false;
            payload.message = format!(
                "{}{}：{}",
                tr("无法创建压缩包 ", "Cannot create the archive "),
                zip_path.display(),
                e
            );
            payload.elapsed_ms = started.elapsed().as_millis() as u64;
            return payload;
        }
    };

    let mut writer = ZipWriter::new(std::io::BufWriter::new(file));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let total = scanned.files.len();
    let mut taken: HashSet<String> = HashSet::new();
    let mut to_delete: Vec<PathBuf> = Vec::new();
    let mut last_emit = Instant::now();

    for (idx, src) in scanned.files.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            payload.canceled = true;
            break;
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let (entry_name, renamed) = unique_entry_name(&mut taken, &name);
        if renamed {
            payload.renamed += 1;
        }

        // 先打开源文件：打不开就不要在压缩包里留半条记录
        let mut source = match fs::File::open(src) {
            Ok(f) => f,
            Err(e) => {
                payload.failed += 1;
                if payload.errors.len() < MAX_ERRORS {
                    payload.errors.push(format!("{}: {}", name, e));
                }
                continue;
            }
        };

        match writer.start_file(entry_name, options) {
            Ok(()) => match std::io::copy(&mut source, &mut writer) {
                Ok(bytes) => {
                    payload.files += 1;
                    payload.bytes += bytes;
                    if move_files {
                        to_delete.push(src.clone());
                    }
                }
                Err(e) => {
                    payload.failed += 1;
                    if payload.errors.len() < MAX_ERRORS {
                        payload.errors.push(format!("{}: {}", name, e));
                    }
                }
            },
            Err(e) => {
                payload.failed += 1;
                if payload.errors.len() < MAX_ERRORS {
                    payload.errors.push(format!("{}: {}", name, e));
                }
            }
        }

        let now = Instant::now();
        if now.duration_since(last_emit).as_millis() >= EMIT_MS {
            let pct = 10.0 + (idx as f32 + 1.0) / total as f32 * 90.0;
            emit_progress(
                app,
                "pack",
                pct,
                payload.dirs,
                total as u64,
                idx as u64 + 1,
                total as u64,
                &name,
            );
            last_emit = now;
        }
    }

    if payload.canceled {
        drop(writer);
        let _ = fs::remove_file(&zip_path);
        payload.files = 0;
        payload.bytes = 0;
        payload.elapsed_ms = started.elapsed().as_millis() as u64;
        return payload;
    }

    // 收尾：finish 会把中央目录写出去，这里必须显式 flush，否则 BufWriter 的报错会被吞
    match writer.finish() {
        Ok(mut buffered) => {
            if let Err(e) = buffered.flush() {
                let msg = format!(
                    "{}{}",
                    tr("写入压缩包失败：", "Failed to write the archive: "),
                    e
                );
                // Windows 上必须先关掉文件句柄，remove_file 才删得掉
                drop(buffered);
                let _ = fs::remove_file(&zip_path);
                payload.ok = false;
                payload.message = msg;
                payload.elapsed_ms = started.elapsed().as_millis() as u64;
                return payload;
            }
        }
        Err(e) => {
            let _ = fs::remove_file(&zip_path);
            payload.ok = false;
            payload.message = format!(
                "{}{}",
                tr("打包失败：", "Failed to build the archive: "),
                e
            );
            payload.elapsed_ms = started.elapsed().as_millis() as u64;
            return payload;
        }
    }

    // 一个文件都没写进去就不留空包
    if payload.files == 0 {
        let _ = fs::remove_file(&zip_path);
        payload.elapsed_ms = started.elapsed().as_millis() as u64;
        return payload;
    }

    payload.zip_bytes = fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0);
    payload.zip = zip_path.to_string_lossy().to_string();

    // 移动模式：压缩包已经落盘，才删源文件
    if move_files {
        for src in &to_delete {
            if let Err(e) = fs::remove_file(src) {
                if payload.errors.len() < MAX_ERRORS {
                    payload.errors.push(format!(
                        "{}: {}",
                        src.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| src.display().to_string()),
                        e
                    ));
                }
            }
        }
    }

    payload.elapsed_ms = started.elapsed().as_millis() as u64;
    payload
}

// ============== 命令 ==============

/// 选择来源文件夹（支持一次选多个）
#[tauri::command]
pub async fn ex_pick_folders(app: AppHandle) -> Result<Vec<String>, String> {
    crate::license::gate()?;
    #[cfg(target_os = "windows")]
    {
        let _ = app;
        let title = tr(
            "选择要提取的文件夹（可多选）",
            "Choose folders to extract (multi-select)",
        );
        tauri::async_runtime::spawn_blocking(move || pick_folders_win(&title, true))
            .await
            .map_err(|e| e.to_string())?
    }

    #[cfg(not(target_os = "windows"))]
    {
        let picked = tauri::async_runtime::spawn_blocking(move || {
            use tauri_plugin_dialog::DialogExt;
            app.dialog()
                .file()
                .set_title(tr("选择要提取的文件夹", "Choose a folder to extract").as_str())
                .blocking_pick_folder()
        })
        .await
        .map_err(|e| e.to_string())?;
        Ok(picked
            .and_then(|p| p.into_path().ok())
            .map(|p| vec![p.to_string_lossy().to_string()])
            .unwrap_or_default())
    }
}

/// Windows 文件夹选择框。
///
/// 与「文件查找」同一套实现：不设 `FOS_FORCEFILESYSTEM`（否则 `\\服务器` 这种
/// Shell 命名空间里的服务器根选不中），路径优先取文件系统路径，取不到再退到
/// 解析名。多选靠 `FOS_ALLOWMULTISELECT` + `GetResults()`。
#[cfg(target_os = "windows")]
fn pick_folders_win(title: &str, multi: bool) -> Result<Vec<String>, String> {
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        IFileOpenDialog, IShellItem, FOS_ALLOWMULTISELECT, FOS_PICKFOLDERS,
        SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
    };

    // CLSID_FileOpenDialog
    const CLSID_FILE_OPEN_DIALOG: GUID = GUID::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);

    unsafe fn item_path(item: &IShellItem) -> Option<String> {
        let name = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .or_else(|_| item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING))
            .ok()?;
        let text = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.as_ptr() as *const _));
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    unsafe {
        // IFileOpenDialog 要求 STA；阻塞线程池里的线程通常还没初始化 COM
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let com_owned = hr == windows::Win32::Foundation::S_OK;
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(format!("{}: {hr:?}", tr("COM 初始化失败", "COM init failed")));
        }

        let result = (|| -> Result<Vec<String>, String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&CLSID_FILE_OPEN_DIALOG, None, CLSCTX_INPROC_SERVER).map_err(
                    |e| format!("{}{e}", tr("创建选择框失败: ", "Failed to create dialog: ")),
                )?;

            let mut opts = dialog.GetOptions().map_err(|e| e.to_string())?;
            opts |= FOS_PICKFOLDERS;
            opts &= !FOS_ALLOWMULTISELECT;
            if multi {
                opts |= FOS_ALLOWMULTISELECT;
            }
            dialog.SetOptions(opts).map_err(|e| e.to_string())?;

            let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            dialog
                .SetTitle(PCWSTR(wide.as_ptr()))
                .map_err(|e| e.to_string())?;

            if let Err(err) = dialog.Show(None) {
                // 用户取消是 0x800704C7，当作没选，不报错
                if err.code().0 == 0x8007_04C7u32 as i32 {
                    return Ok(Vec::new());
                }
                return Err(format!(
                    "{}{err}",
                    tr("打开选择框失败: ", "Failed to open dialog: ")
                ));
            }

            let mut out = Vec::new();
            if multi {
                let results = dialog.GetResults().map_err(|e| {
                    format!("{}{e}", tr("读取选择结果失败: ", "Failed to read result: "))
                })?;
                let count = results.GetCount().unwrap_or(0);
                for i in 0..count {
                    if let Ok(item) = results.GetItemAt(i) {
                        if let Some(path) = item_path(&item) {
                            out.push(path);
                        }
                    }
                }
            } else {
                let item = dialog.GetResult().map_err(|e| {
                    format!("{}{e}", tr("读取选择结果失败: ", "Failed to read result: "))
                })?;
                if let Some(path) = item_path(&item) {
                    out.push(path);
                }
            }
            Ok(out)
        })();

        if com_owned {
            CoUninitialize();
        }
        result
    }
}

#[tauri::command]
pub async fn ex_start(
    app: AppHandle,
    state: State<'_, ExtractState>,
    job: ExtractJob,
) -> Result<(), String> {
    crate::license::gate()?;
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(tr(
            "已有提取任务在进行中",
            "An extraction is already running",
        ));
    }
    state.cancel.lock().unwrap().take();

    let raw: Vec<PathBuf> = job
        .folders
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .collect();
    if raw.is_empty() {
        state.running.store(false, Ordering::SeqCst);
        return Err(tr("请先选择至少一个文件夹", "Choose at least one folder"));
    }

    // 去重 + 去掉嵌套：同时选了 A 和 A\B 时只走 A，避免同一批文件被提两遍
    let mut roots: Vec<PathBuf> = Vec::new();
    for p in raw.iter().map(|p| normalize(p)) {
        if roots
            .iter()
            .any(|kept| p.as_path() == kept.as_path() || p.starts_with(kept.as_path()))
        {
            continue;
        }
        roots.push(p);
    }

    let exts = parse_exts(&job.exts);
    let move_files = job.move_files;
    let cancel = Arc::new(AtomicBool::new(false));
    *state.cancel.lock().unwrap() = Some(cancel.clone());

    let app_handle = app.clone();
    std::thread::spawn(move || {
        emit_progress(&app_handle, "scan", 0.0, 0, 0, 0, 0, "");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_job(&app_handle, roots, exts, move_files, cancel)
        }));
        let payload = match outcome {
            Ok(p) => p,
            Err(_) => DonePayload {
                ok: false,
                message: tr(
                    "提取失败：处理文件夹时出现异常",
                    "Failed: unexpected error while extracting",
                ),
                ..Default::default()
            },
        };
        app_handle
            .state::<ExtractState>()
            .running
            .store(false, Ordering::SeqCst);
        let _ = app_handle.emit_to("main", "ex-done", payload);
    });

    Ok(())
}

#[tauri::command]
pub fn ex_cancel(state: State<'_, ExtractState>) {
    if let Some(flag) = state.cancel.lock().unwrap().as_ref() {
        flag.store(true, Ordering::SeqCst);
    }
}

#[tauri::command]
pub async fn ex_open_result(app: AppHandle, zip: Option<String>) -> Result<(), String> {
    crate::license::gate()?;
    tauri::async_runtime::spawn_blocking(move || {
        let dir = crate::docs::resolve_output_dir(&app);
        let picked: Vec<String> = zip
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .into_iter()
            .collect();
        let _ = fs::create_dir_all(&dir);
        crate::reveal::open_folder_selecting(&dir, &picked)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_exts_handles_commas_and_dots() {
        let set = parse_exts("jpg, .PNG；pdf  txt");
        assert!(set.contains("jpg"));
        assert!(set.contains("png"));
        assert!(set.contains("pdf"));
        assert!(set.contains("txt"));
        assert_eq!(set.len(), 4);
    }

    #[test]
    fn unique_entry_name_renames_duplicates() {
        let mut taken = HashSet::new();
        let (first, renamed) = unique_entry_name(&mut taken, "a.txt");
        assert_eq!(first, "a.txt");
        assert!(!renamed);
        let (second, renamed) = unique_entry_name(&mut taken, "a.txt");
        assert_eq!(second, "a (2).txt");
        assert!(renamed);
        let (third, _) = unique_entry_name(&mut taken, "a.txt");
        assert_eq!(third, "a (3).txt");
    }

    #[test]
    fn unique_output_avoids_existing_zip() {
        let dir = std::env::temp_dir().join(format!("dpt-ex-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("文件提取结果.zip"), b"x").unwrap();

        let next = unique_output(&dir, ZIP_STEM, "zip");
        assert_eq!(
            next.file_name().unwrap().to_string_lossy(),
            "文件提取结果 (2).zip"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}