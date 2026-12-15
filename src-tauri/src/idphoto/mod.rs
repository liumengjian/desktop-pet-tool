// 寸照压缩转换（业务工具）：任意格式照片 → 指定的目标格式，并压到指定体积上限以内。
//
// 与「日常工具 → 文档工具」里的图片压缩不同：那边是按档位（更小 / 标准 / 更清晰）估一个
// 长边与质量，体积是顺带的；这边是硬指标——报名、政务、考试系统上传照片通常卡死
// 「不超过 80KB 且必须是 jpg」，超一点就传不上去。所以这里的做法是：
//   固定尺寸二分质量 → 质量到底还超就按体积反推缩放比例再压一档 → 直到落进上限。
// 尺寸下限给到 80px：再小就不是照片了，宁可如实告诉用户压不到。
//
// 批量：一次可以选多张，逐张压完后打成一个「寸照压缩结果.zip」放进临时文件夹，
// 单张则直接留原文件（一张也打 zip 反而多一步解压）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use image::{DynamicImage, ImageFormat};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// 可读的输入格式（image crate 已开的解码器：png / jpeg / bmp / gif / tiff / webp）
pub const IN_EXTS: [&str; 9] = [
    "jpg", "jpeg", "jfif", "png", "bmp", "gif", "tif", "tiff", "webp",
];
/// 体积上限的可选范围（KB）：下限挡住误传 0，上限 4GB 级的大图也够用
const MIN_KB: u32 = 5;
const MAX_KB: u32 = 4096;
/// 尺寸下限：再缩就认不出是张照片了，此时如实返回「压不到」
const MIN_EDGE: u32 = 80;
/// 无损格式（png / webp / bmp / tiff / gif）没有质量旋钮，只能靠缩尺寸；
/// 但缩到这个长边以下已经没法当寸照用，所以到此为止，如实告诉用户「换 JPEG」
const LOSSLESS_MIN_EDGE: u32 = 240;
/// 超大原图先降到这个长边再开始试压，避免拿 4000px 的图一轮轮反复编码（很吃 CPU）
const START_EDGE: u32 = 3000;

#[derive(Default)]
pub struct IdPhotoState {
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
        .unwrap_or_else(|| "照片".to_string())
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

/// 目标格式归一：对外只认这几种，别名统一到同一个 id
fn norm_format(format: &str) -> Option<&'static str> {
    match format.trim().to_lowercase().as_str() {
        "jpeg" | "jpg" => Some("jpeg"),
        "png" => Some("png"),
        "webp" => Some("webp"),
        "bmp" => Some("bmp"),
        "tiff" | "tif" => Some("tiff"),
        "gif" => Some("gif"),
        _ => None,
    }
}

fn image_format_of(format: &str) -> ImageFormat {
    match format {
        "png" => ImageFormat::Png,
        "webp" => ImageFormat::WebP,
        "bmp" => ImageFormat::Bmp,
        "tiff" => ImageFormat::Tiff,
        "gif" => ImageFormat::Gif,
        _ => ImageFormat::Jpeg,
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
    let (ok, reason) = if !IN_EXTS.contains(&ext.as_str()) {
        (
            false,
            tr(
                "只支持 jpg / png / bmp / gif / tif / webp",
                "Only jpg/png/bmp/gif/tif/webp are supported",
            ),
        )
    } else if size == 0 {
        (false, tr("文件是空的", "The file is empty"))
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

/// 透明图转 JPEG：先把 alpha 复合到白底上，否则透明区域会被当成黑色或脏色
fn flatten_on_white(img: DynamicImage) -> DynamicImage {
    if !img.color().has_alpha() {
        return img;
    }
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let mut out = image::RgbImage::new(w, h);
    for (x, y, p) in rgba.enumerate_pixels() {
        let a = p[3] as u32;
        let blend = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        out.put_pixel(x, y, image::Rgb([blend(p[0]), blend(p[1]), blend(p[2])]));
    }
    DynamicImage::ImageRgb8(out)
}

/// 编码成字节。只有 JPEG 能调质量，其余格式交给 image 自己的编码器。
fn encode(img: &DynamicImage, format: &str, quality: u8) -> Result<Vec<u8>, String> {
    match format {
        "jpeg" => crate::docs::image_ops::encode_jpeg_bytes(img, quality),
        "png" => crate::docs::image_ops::encode_png_bytes(img),
        _ => {
            let mut cur = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cur, image_format_of(format))
                .map_err(|e| format!("{}: {}", tr("编码失败", "Encoding failed"), e))?;
            Ok(cur.into_inner())
        }
    }
}

struct Encoded {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

impl Encoded {
    fn new(bytes: Vec<u8>, img: &DynamicImage) -> Self {
        Encoded {
            bytes,
            width: img.width(),
            height: img.height(),
        }
    }

    fn size(&self) -> u64 {
        self.bytes.len() as u64
    }
}

/// 压到 target 字节以内。返回的图可能被缩过，宽高一并带回去给前端显示。
fn compress_to_target(
    mut img: DynamicImage,
    format: &str,
    target: u64,
    report: &dyn Fn(f32, &str),
    cancelled: &dyn Fn() -> bool,
) -> Result<Encoded, String> {
    if img.width().max(img.height()) > START_EDGE {
        img = img.resize(
            START_EDGE,
            START_EDGE,
            image::imageops::FilterType::Lanczos3,
        );
    }
    // 透明图转 JPEG 先复合到白底：放在降采样之后做，省一次全尺寸拷贝
    let mut img = if format == "jpeg" {
        flatten_on_white(img)
    } else {
        img
    };
    // 实在压不到时兜底用的「最小那一版」
    let mut fallback: Option<Encoded> = None;
    let mut round = 0u32;
    let lossy = format == "jpeg";
    let floor = if lossy { MIN_EDGE } else { LOSSLESS_MIN_EDGE };

    loop {
        if cancelled() {
            return Err(tr("已取消", "Cancelled"));
        }
        round += 1;
        let pct = (45.0 + round as f32 * 10.0).min(92.0);

        if !lossy {
            // 无损格式没有质量旋钮，只能靠尺寸；PNG 用 Best 压缩已经是最小体积
            report(pct, &tr("正在压缩…", "Compressing…"));
            let bytes = encode(&img, format, 100)?;
            let item = Encoded::new(bytes, &img);
            if item.size() <= target {
                return Ok(item);
            }
            let keep = fallback.as_ref().map_or(true, |f| item.size() < f.size());
            if keep {
                fallback = Some(item);
            }
        } else {
            // 体积随质量单调上升：二分出「还装得下」的最高质量
            let mut lo: u8 = 20;
            let mut hi: u8 = 95;
            let mut fit: Option<Encoded> = None;
            let mut smallest: Option<Encoded> = None;
            while lo <= hi {
                if cancelled() {
                    return Err(tr("已取消", "Cancelled"));
                }
                let mid = lo + (hi - lo) / 2;
                report(pct, &tr("正在压缩…", "Compressing…"));
                let bytes = encode(&img, format, mid)?;
                let item = Encoded::new(bytes, &img);
                if item.size() <= target {
                    fit = Some(item);
                    lo = mid + 1;
                } else {
                    // 同一尺寸下质量越低体积越小，这里记下最小的那版
                    let keep = smallest.as_ref().map_or(true, |s| item.size() < s.size());
                    if keep {
                        smallest = Some(item);
                    }
                    hi = mid - 1;
                }
            }
            if let Some(item) = fit {
                return Ok(item);
            }
            let Some(smallest) = smallest else {
                return Err(tr("图片解码结果为空", "The image is empty"));
            };
            let keep = fallback.as_ref().map_or(true, |f| smallest.size() < f.size());
            if keep {
                fallback = Some(smallest);
            }
        }

        // 这一档尺寸怎么压都超：按体积反推下一档尺寸（体积约等于像素数 × 每像素成本）
        let cur_edge = img.width().max(img.height()).max(1);
        let cur_size = fallback.as_ref().map(|f| f.size()).unwrap_or(target + 1) as f64;
        let ratio = (target as f64 * 0.9 / cur_size).clamp(0.01, 0.9);
        let factor = ratio.sqrt().clamp(0.35, 0.9);
        let mut next_edge = ((cur_edge as f64 * factor).round() as u32).max(1);
        if next_edge < floor {
            if cur_edge <= floor {
                break;
            }
            next_edge = floor;
        }
        if next_edge >= cur_edge {
            break;
        }
        img = img.resize(next_edge, next_edge, image::imageops::FilterType::Lanczos3);
    }

    // 试到底也压不进目标：把最小那一版交出去，由上层如实说明「没压到」
    fallback.ok_or_else(|| tr("无法压缩这张图片", "Cannot compress this image"))
}

// ---------------- 命令 ----------------

#[tauri::command]
pub async fn idphoto_pick(app: AppHandle) -> Result<Vec<PickItem>, String> {
    crate::license::gate()?;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let label = tr("图片", "Images");
        app.dialog()
            .file()
            .add_filter(label.as_str(), &IN_EXTS)
            .set_title(tr("选择要压缩的照片（可多选）", "Choose photos to compress"))
            .blocking_pick_files()
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(list) = picked else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for f in list {
        let item = inspect_one(Path::new(&f.to_string()));
        if out.iter().any(|x: &PickItem| x.path == item.path) {
            continue;
        }
        out.push(item);
    }
    Ok(out)
}

#[tauri::command]
pub fn idphoto_inspect(paths: Vec<String>) -> Vec<PickItem> {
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

#[tauri::command]
pub fn idphoto_cancel(state: State<'_, IdPhotoState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub async fn idphoto_open_outdir(
    app: AppHandle,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    crate::license::gate()?;
    let dir = crate::docs::resolve_output_dir(&app);
    crate::reveal::open_folder_selecting(&dir, paths.as_deref().unwrap_or(&[]))
}

#[tauri::command]
pub async fn idphoto_start(
    app: AppHandle,
    state: State<'_, IdPhotoState>,
    files: Vec<String>,
    format: String,
    max_kb: u32,
) -> Result<(), String> {
    crate::license::gate()?;
    let Some(fmt) = norm_format(&format) else {
        return Err(tr("不支持的输出格式", "Unsupported output format"));
    };
    if !(MIN_KB..=MAX_KB).contains(&max_kb) {
        return Err(format!(
            "{}{}~{}KB",
            tr("体积上限超出范围：", "Size limit out of range: "),
            MIN_KB,
            MAX_KB
        ));
    }
    if files.is_empty() {
        return Err(tr("没有要处理的照片", "No photo to process"));
    }
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(tr("已有任务在进行中", "A task is already running"));
    }
    state.cancel.store(false, Ordering::SeqCst);

    let outdir = crate::docs::resolve_output_dir(&app);
    let app_handle = app.clone();
    std::thread::spawn(move || {
        // 解码/编码万一 panic 也要把结束事件发出去，否则前端一直停在进度页
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&app_handle, &files, fmt, max_kb, &outdir)
        }));

        let payload = match outcome {
            Ok(payload) => payload,
            Err(_) => DonePayload {
                ok: false,
                message: tr("处理失败：图片解码时出现异常", "Failed: decoding the image panicked"),
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
            },
        };

        let state = app_handle.state::<IdPhotoState>();
        state.running.store(false, Ordering::SeqCst);
        if let Some(w) = app_handle.get_webview_window("main") {
            let _ = w.emit("idphoto-done", payload);
        }
    });
    Ok(())
}

fn cancelled(app: &AppHandle) -> bool {
    app.state::<IdPhotoState>().cancel.load(Ordering::SeqCst)
}

/// 把这一批产物打成压缩包。图片本身已经压不动了，用 Stored 直接存，省一遍 deflate 的 CPU。
fn pack_zip(
    items: &[PathBuf],
    outdir: &Path,
    report: &dyn Fn(f32, &str),
) -> Result<PathBuf, String> {
    let stem = tr("寸照压缩结果", "id_photos");
    let zip_path = unique_path(outdir, &stem, "", ".zip");
    let file = std::fs::File::create(&zip_path).map_err(|e| {
        format!(
            "{}{}：{}",
            tr("无法创建压缩包 ", "Cannot create the archive "),
            zip_path.display(),
            e
        )
    })?;
    let mut writer = ZipWriter::new(std::io::BufWriter::new(file));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    let total = items.len().max(1);
    for (idx, path) in items.iter().enumerate() {
        let name = file_name_of(path);
        report(
            90.0 + (idx as f32 + 0.5) / total as f32 * 9.0,
            &tr("正在打包…", "Packing…"),
        );
        let mut src = std::fs::File::open(path)
            .map_err(|e| format!("{}{}：{}", tr("读取失败 ", "Cannot read "), name, e))?;
        writer
            .start_file(name.as_str(), options)
            .map_err(|e| format!("{}{}", tr("写入压缩包失败：", "Failed to write the archive: "), e))?;
        std::io::copy(&mut src, &mut writer)
            .map_err(|e| format!("{}{}", tr("写入压缩包失败：", "Failed to write the archive: "), e))?;
    }

    // finish 会把中央目录写出去，必须显式 flush，否则 BufWriter 的报错会被吞
    match writer.finish() {
        Ok(mut buffered) => {
            if let Err(e) = buffered.flush() {
                let _ = std::fs::remove_file(&zip_path);
                return Err(format!(
                    "{}{}",
                    tr("写入压缩包失败：", "Failed to write the archive: "),
                    e
                ));
            }
        }
        Err(e) => {
            let _ = std::fs::remove_file(&zip_path);
            return Err(format!(
                "{}{}",
                tr("写入压缩包失败：", "Failed to write the archive: "),
                e
            ));
        }
    }
    Ok(zip_path)
}

fn run(app: &AppHandle, files: &[String], fmt: &str, max_kb: u32, outdir: &Path) -> DonePayload {
    let total = files.len().max(1);
    let target = max_kb as u64 * 1024;
    let suffix = tr("_寸照", "_id_photo");
    let mut made: Vec<PathBuf> = Vec::new();
    let mut outputs: Vec<OutputItem> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    // 单张时用来写「压到多少」这句话
    let mut single: Option<(u64, bool)> = None;

    let fail = |message: String| DonePayload {
        ok: false,
        message,
        outdir: outdir.to_string_lossy().to_string(),
        outputs: Vec::new(),
    };
    let drop_made = |made: &[PathBuf]| {
        for p in made {
            let _ = std::fs::remove_file(p);
        }
    };

    for (i, file) in files.iter().enumerate() {
        if cancelled(app) {
            drop_made(&made);
            return fail(tr("任务已取消", "Task cancelled"));
        }
        let src = PathBuf::from(file);
        let name = file_name_of(&src);
        let ext = ext_of(&src);
        if !src.exists() {
            failures.push(format!("{}：{}", name, tr("文件不存在", "the file does not exist")));
            continue;
        }
        if !IN_EXTS.contains(&ext.as_str()) {
            failures.push(format!(
                "{}：{}",
                name,
                tr(
                    "只支持 jpg / png / bmp / gif / tif / webp",
                    "only jpg/png/bmp/gif/tif/webp are supported"
                )
            ));
            continue;
        }

        // 单张进度折算到整批：每张占 90% 里的一格，最后 10% 留给打包
        let report = |p: f32, label: &str| {
            let overall = (i as f32 + p.clamp(0.0, 100.0) / 100.0) / total as f32 * 90.0;
            let _ = app.emit_to(
                "main",
                "idphoto-progress",
                ProgressPayload {
                    percent: overall.clamp(0.0, 99.0),
                    label: label.to_string(),
                    name: name.clone(),
                },
            );
        };

        report(6.0, &tr("正在读取照片…", "Reading the photo…"));
        let img = match image::open(&src) {
            Ok(img) => img,
            Err(e) => {
                failures.push(format!(
                    "{}：{}{}",
                    name,
                    tr("无法解码图片：", "cannot decode: "),
                    e
                ));
                continue;
            }
        };
        if img.width() < 16 || img.height() < 16 {
            failures.push(format!("{}：{}", name, tr("图片太小了", "the image is too small")));
            continue;
        }

        report(20.0, &tr("正在压缩…", "Compressing…"));
        let encoded = match compress_to_target(img, fmt, target, &report, &|| cancelled(app)) {
            Ok(v) => v,
            Err(err) => {
                if err == tr("已取消", "Cancelled") {
                    drop_made(&made);
                    return fail(tr("任务已取消", "Task cancelled"));
                }
                failures.push(format!("{}：{}", name, err));
                continue;
            }
        };

        report(94.0, &tr("正在保存…", "Saving…"));
        let dst = unique_path(outdir, &file_stem_of(&src), &suffix, &format!(".{}", fmt));
        let write = (|| -> std::io::Result<()> {
            let mut out = std::fs::File::create(&dst)?;
            out.write_all(&encoded.bytes)?;
            out.flush()
        })();
        if let Err(e) = write {
            let _ = std::fs::remove_file(&dst);
            failures.push(format!("{}：{}{}", name, tr("写入失败：", "write failed: "), e));
            continue;
        }

        let actual = encoded.size();
        let within = actual <= target;
        let note = if within {
            format!("{} · {}×{}", human_size(actual), encoded.width, encoded.height)
        } else {
            format!(
                "{} · {}×{} · {}",
                human_size(actual),
                encoded.width,
                encoded.height,
                tr("超出目标", "over the limit")
            )
        };
        made.push(dst.clone());
        outputs.push(OutputItem {
            path: dst.to_string_lossy().to_string(),
            name: file_name_of(&dst),
            note,
        });
        single = Some((actual, within));
    }

    if outputs.is_empty() {
        let message = if failures.is_empty() {
            tr("没有可处理的文件", "Nothing to process")
        } else {
            failures.join("\n")
        };
        return fail(message);
    }

    // 多张 → 打成一个压缩包；单张直接给文件，省得再解压一次
    if outputs.len() > 1 {
        let report = |p: f32, label: &str| {
            let _ = app.emit_to(
                "main",
                "idphoto-progress",
                ProgressPayload {
                    percent: p.clamp(0.0, 99.0),
                    label: label.to_string(),
                    name: String::new(),
                },
            );
        };
        match pack_zip(&made, outdir, &report) {
            Ok(zip_path) => {
                // 压缩包已经落盘，逐个清掉中间产物，临时文件夹里只留一个 zip
                drop_made(&made);
                let bytes = std::fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0);
                let message = if failures.is_empty() {
                    format!(
                        "{} {} {}",
                        tr("已完成", "Done:"),
                        outputs.len(),
                        tr("张，已打包成压缩包", "photos, packed into a zip")
                    )
                } else {
                    format!(
                        "{} {} {} {} {}",
                        tr("已完成", "Done:"),
                        outputs.len(),
                        tr("张，已打包成压缩包；未处理", "photos, packed into a zip; skipped"),
                        failures.len(),
                        tr("张", "photos")
                    )
                };
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.emit_to(
                        "main",
                        "idphoto-progress",
                        ProgressPayload {
                            percent: 99.0,
                            label: tr("完成", "Done"),
                            name: file_name_of(&zip_path),
                        },
                    );
                }
                return DonePayload {
                    ok: true,
                    message,
                    outdir: outdir.to_string_lossy().to_string(),
                    outputs: vec![OutputItem {
                        path: zip_path.to_string_lossy().to_string(),
                        name: file_name_of(&zip_path),
                        note: format!(
                            "{} {} · {}",
                            made.len(),
                            tr("张", "photos"),
                            human_size(bytes)
                        ),
                    }],
                };
            }
            Err(e) => {
                // 打包失败就保留单张产物，别把已经压好的图弄丢
                failures.push(e);
            }
        }
    }

    // 单张：沿用「压到多少」的说法；多张走到这里说明打包失败了，如实说一声
    let message = if outputs.len() > 1 {
        format!(
            "{} {} {}，{}",
            tr("已完成", "Done:"),
            outputs.len(),
            tr("张", "photos"),
            tr("打包失败，文件已单独保存在临时文件夹", "packing failed, files are kept separately")
        )
    } else if let Some((actual, within)) = single {
        if !within {
            if fmt == "jpeg" {
                format!(
                    "{}{}，{} {}KB",
                    tr("已尽量压缩，实际 ", "Compressed as far as possible: "),
                    human_size(actual),
                    tr("目标", "target"),
                    max_kb
                )
            } else {
                format!(
                    "{}{}，{}",
                    tr("压不到目标体积，实际 ", "Cannot reach the limit: "),
                    human_size(actual),
                    tr("建议换成 JPEG", "try JPEG instead")
                )
            }
        } else if failures.is_empty() {
            format!(
                "{}{} {}",
                tr("已压缩到 ", "Compressed to "),
                human_size(actual),
                tr("（目标以内）", "(within the limit)")
            )
        } else {
            format!(
                "{}{}，{}",
                tr("已压缩到 ", "Compressed to "),
                human_size(actual),
                tr("部分文件未处理", "some files were skipped")
            )
        }
    } else {
        tr("处理完成", "Finished")
    };

    DonePayload {
        ok: true,
        message,
        outdir: outdir.to_string_lossy().to_string(),
        outputs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    /// 造一张逐像素噪声图：纯色 / 渐变图 JPEG 一压就过，测不出真实的压缩行为
    fn noise_image(w: u32, h: u32) -> DynamicImage {
        let mut img = RgbImage::new(w, h);
        let mut seed = 12345u32;
        for (x, y, p) in img.enumerate_pixels_mut() {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let r = ((seed >> 16) & 0xff) as u8;
            let g = ((x * 7 + y * 3) & 0xff) as u8;
            let b = ((seed >> 8) & 0xff) as u8;
            *p = Rgb([r, g, b]);
        }
        DynamicImage::ImageRgb8(img)
    }

    #[test]
    fn jpeg_hits_the_size_limit() {
        let got = compress_to_target(noise_image(1200, 1600), "jpeg", 80 * 1024, &|_, _| {}, &|| false)
            .expect("jpeg");
        assert!(got.size() <= 80 * 1024, "还是大的：{}", got.size());
        assert!(got.width.min(got.height) >= MIN_EDGE);
    }

    #[test]
    fn jpeg_keeps_dimensions_when_quality_is_enough() {
        let got = compress_to_target(noise_image(600, 800), "jpeg", 400 * 1024, &|_, _| {}, &|| false)
            .expect("jpeg");
        assert!(got.size() <= 400 * 1024, "还是大的：{}", got.size());
        assert_eq!((got.width, got.height), (600, 800));
    }

    #[test]
    fn lossless_stops_at_its_floor() {
        // 噪声图 PNG 压不进 80K：要正常返回最小那一版，而不是一路缩到 80px
        let got = compress_to_target(noise_image(1200, 1600), "png", 80 * 1024, &|_, _| {}, &|| false)
            .expect("png");
        assert!(
            got.width.min(got.height) >= LOSSLESS_MIN_EDGE,
            "缩过头了：{}×{}",
            got.width,
            got.height
        );
    }

    #[test]
    fn every_output_format_encodes() {
        let img = noise_image(300, 400);
        // 界面上对外只给这四种
        for fmt in ["jpeg", "png", "webp", "bmp"] {
            let bytes = encode(&img, fmt, 85).unwrap_or_else(|e| panic!("{} 编码失败：{}", fmt, e));
            assert!(!bytes.is_empty(), "{} 输出为空", fmt);
        }
    }

    #[test]
    fn cancel_returns_error() {
        assert!(compress_to_target(noise_image(600, 800), "jpeg", 80 * 1024, &|_, _| {}, &|| true)
            .is_err());
    }

    #[test]
    fn format_names_are_normalised() {
        assert_eq!(norm_format("jpeg"), Some("jpeg"));
        assert_eq!(norm_format("JPG"), Some("jpeg"));
        assert_eq!(norm_format(" png "), Some("png"));
        assert_eq!(norm_format("tif"), Some("tiff"));
        assert_eq!(norm_format("avif"), None);
    }
}