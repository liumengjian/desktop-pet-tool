// 图片集合转 Word：批量图片 → 按 R×C 网格排版的 docx。
//
// 纯 Rust 拼最小 OOXML 包（复用 docs/zip_min 的 deflate 打包），不依赖 Office 组件，
// 也不拉起 Python sidecar。布局（行列 / 排列方向）由前端选择，本次选择会写回配置，
// 下次打开沿用。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use super::docs::zip_min::{write_zip_ex, OutEntry};

mod cell;
use cell::*;

pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "gif",
];

/// 网格上限：每页最多 10×10。
const MAX_GRID: usize = 10;

#[derive(Default)]
pub struct AlbumState {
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
pub struct AlbumJob {
    paths: Vec<String>,
    cols: usize,
    rows: usize,
    /// horizontal = 先行后列（横向）；vertical = 先列后行（纵向）。
    direction: String,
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

#[derive(Serialize, Clone)]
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
        "album-progress",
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
            let ok = IMAGE_EXTS.contains(&ext_of(p).as_str());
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
pub async fn album_pick(app: AppHandle) -> Result<Vec<PickItem>, String> {
    crate::license::gate()?;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        app.dialog()
            .file()
            .add_filter(
                tr("图片", "Images").as_str(),
                &["png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "gif"],
            )
            .set_title(tr("选择图片", "Choose images"))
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
pub fn album_inspect(paths: Vec<String>) -> Vec<PickItem> {
    inspect_paths(paths)
}

#[tauri::command]
pub fn album_cancel(state: State<'_, AlbumState>) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub async fn album_open_outdir(
    app: AppHandle,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    crate::license::gate()?;
    let dir = crate::docs::resolve_output_dir(&app);
    crate::reveal::open_folder_selecting(&dir, paths.as_deref().unwrap_or(&[]))
}

#[tauri::command]
pub async fn album_start(
    app: AppHandle,
    state: State<'_, AlbumState>,
    job: AlbumJob,
) -> Result<(), String> {
    crate::license::gate()?;
    if state.running.swap(true, Ordering::SeqCst) {
        return Err(tr("已有排版任务在进行中", "A layout task is already running"));
    }
    let cols = job.cols.clamp(1, MAX_GRID);
    let rows = job.rows.clamp(1, MAX_GRID);
    let direction = if job.direction == "vertical" {
        "vertical"
    } else {
        "horizontal"
    };
    let valid: Vec<String> = job
        .paths
        .into_iter()
        .filter(|p| {
            let pp = Path::new(p);
            pp.is_file() && IMAGE_EXTS.contains(&ext_of(pp).as_str())
        })
        .collect();
    if valid.is_empty() {
        state.running.store(false, Ordering::SeqCst);
        return Err(tr("请先选择至少一张图片", "Add at least one image"));
    }
    state.cancel.store(false, Ordering::SeqCst);

    let outdir = crate::docs::resolve_output_dir(&app);
    let app_handle = app.clone();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_job(&app_handle, &valid, cols, rows, direction, &outdir)
        }));
        let payload = match outcome {
            Ok(Ok(p)) => p,
            Ok(Err(message)) => DonePayload {
                ok: false,
                message,
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
            },
            Err(_) => DonePayload {
                ok: false,
                message: tr("排版失败：处理图片时出现异常", "Failed: image processing threw an error"),
                outdir: outdir.to_string_lossy().to_string(),
                outputs: Vec::new(),
            },
        };
        let st = app_handle.state::<AlbumState>();
        st.running.store(false, Ordering::SeqCst);
        let _ = app_handle.emit_to("main", "album-done", payload);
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

fn run_job(
    app: &AppHandle,
    paths: &[String],
    cols: usize,
    rows: usize,
    direction: &str,
    outdir: &Path,
) -> Result<DonePayload, String> {
    emit_progress(app, 0.0, &tr("准备中", "Preparing"), "");

    let out = unique_path(outdir, &tr("图片集合", "Photo collection"), ".docx");
    let on_progress = |pct: f32, label: &str, name: &str| {
        emit_progress(app, pct, label, name);
    };
    let (count, skipped) = write_docx(
        paths,
        cols,
        rows,
        direction,
        &out,
        || app.state::<AlbumState>().cancel.load(Ordering::SeqCst),
        on_progress,
    )?;

    if count == 0 {
        return Err(tr("没有可排版的图片", "No image could be laid out"));
    }
    if !out.exists() {
        return Err(tr("排版产物缺失", "Output file is missing").to_string());
    }

    let note = format!(
        "{} × {} · {}{}",
        cols,
        rows,
        if direction == "vertical" {
            tr("纵向", "vertical")
        } else {
            tr("横向", "horizontal")
        },
        if skipped > 0 {
            format!(" · {} {}", skipped, tr("张跳过", "skipped"))
        } else {
            String::new()
        }
    );
    let outputs = vec![OutputItem {
        path: out.to_string_lossy().to_string(),
        name: out
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        note,
    }];

    let message = format!(
        "{} {} {}",
        tr("完成：共排版", "Done:"),
        count,
        tr("张图片", "images")
    );
    Ok(DonePayload {
        ok: true,
        message,
        outdir: outdir.to_string_lossy().to_string(),
        outputs,
    })
}

// ---------------- DOCX 写出 ----------------

/// 把图片按网格写进 docx。返回 (成功张数, 跳过张数)。
fn write_docx(
    paths: &[String],
    cols: usize,
    rows: usize,
    direction: &str,
    dst: &Path,
    cancelled: impl Fn() -> bool,
    on_progress: impl Fn(f32, &str, &str),
) -> Result<(usize, usize), String> {
    // 每页固定 cols 列 × rows 行；超出部分另起一页。
    let cols = cols.max(1);
    let rows = rows.max(1);

    let col_w_tw = (CONTENT_W_TW / cols as f64).floor() as usize;
    let row_h_tw = (CONTENT_H_TW / rows as f64).floor() as usize;
    // 原图不缩放、不重编码直接进包，这里只算格子能给的显示尺寸上限（EMU）。
    let cell_w_emu = col_w_tw as f64 * EMU_PER_TWIP;
    let cell_h_emu = row_h_tw as f64 * EMU_PER_TWIP;

    let mut media: Vec<(&'static str, Vec<u8>)> = Vec::new();
    let mut media_kinds: Vec<(&'static str, &'static str)> = Vec::new();
    let mut rels: Vec<String> = Vec::new();
    let mut ok_count = 0usize;
    let mut skipped = 0usize;

    // 仅对成功解码的图片分配格子，跳过的文件不占用页容量。
    let mut slots: Vec<(usize, u64, u64)> = Vec::with_capacity(paths.len());
    for (i, p) in paths.iter().enumerate() {
        if cancelled() {
            return Err(tr("已取消", "Cancelled"));
        }
        let fname = Path::new(p)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        on_progress(
            (i as f32 / paths.len() as f32) * 80.0,
            &tr("处理图片", "Processing"),
            &fname,
        );
        match prepare_cell_image(p) {
            Ok((bytes, ext, mime, w_px, h_px)) => {
                let n = media.len() + 1;
                media.push((ext, bytes));
                if !media_kinds.iter().any(|(e, _)| *e == ext) {
                    media_kinds.push((ext, mime));
                }
                rels.push(format!(
                    "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/image{}.{}\"/>",
                    n, n, ext
                ));
                let (cx, cy) = fit_display_emu(w_px, h_px, cell_w_emu, cell_h_emu);
                slots.push((n, cx, cy));
                ok_count += 1;
            }
            Err(_) => {
                skipped += 1;
            }
        }
    }

    let body_images = page_images_xml(&slots, cols, rows, direction);

    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
         xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" \
         xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" \
         xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><w:body>\
         {}\
         <w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/>\
         <w:pgMar w:top=\"900\" w:right=\"720\" w:bottom=\"1080\" w:left=\"720\" \
         w:header=\"283\" w:footer=\"425\"/></w:sectPr>\
         </w:body></w:document>",
        body_images
    );

    let mut content_types = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>",
    );
    for (ext, mime) in &media_kinds {
        content_types.push_str(&format!(
            "<Default Extension=\"{}\" ContentType=\"{}\"/>",
            ext, mime
        ));
    }
    content_types.push_str(
        "<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
         </Types>",
    );
    let rels_root = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
         </Relationships>";
    let doc_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{}</Relationships>",
        rels.join("")
    );

    let mut entries = vec![
        OutEntry {
            name: "[Content_Types].xml".to_string(),
            data: content_types.as_bytes().to_vec(),
        },
        OutEntry {
            name: "_rels/.rels".to_string(),
            data: rels_root.as_bytes().to_vec(),
        },
        OutEntry {
            name: "word/document.xml".to_string(),
            data: document.into_bytes(),
        },
        OutEntry {
            name: "word/_rels/document.xml.rels".to_string(),
            data: doc_rels.into_bytes(),
        },
    ];
    for (i, (ext, img)) in media.into_iter().enumerate() {
        entries.push(OutEntry {
            name: format!("word/media/image{}.{}", i + 1, ext),
            data: img,
        });
    }
    // 媒体文件已是压缩格式（JPEG/PNG 等），原样存储，不再白跑一遍 deflate
    write_zip_ex(entries, dst, |name| name.starts_with("word/media/"))?;
    Ok((ok_count, skipped))
}

/// 每页只使用一个承载浮动图片的段落；不使用表格，避免边框和表格尾段溢出。
fn page_images_xml(slots: &[(usize, u64, u64)], cols: usize, rows: usize, direction: &str) -> String {
    let mut body = String::new();
    let cell_w = CONTENT_W_TW * EMU_PER_TWIP / cols as f64;
    let cell_h = CONTENT_H_TW * EMU_PER_TWIP / rows as f64;
    for (page, images) in slots.chunks(cols * rows).enumerate() {
        body.push_str("<w:p><w:pPr>");
        if page > 0 {
            body.push_str("<w:pageBreakBefore/>");
        }
        body.push_str("<w:spacing w:before=\"0\" w:after=\"0\" w:line=\"1\" w:lineRule=\"exact\"/><w:rPr><w:sz w:val=\"2\"/></w:rPr></w:pPr>");
        for (index, &(id, cx, cy)) in images.iter().enumerate() {
            let (row, col) = if direction == "vertical" {
                (index % rows, index / rows)
            } else {
                (index / cols, index % cols)
            };
            let x = (720.0 * EMU_PER_TWIP + col as f64 * cell_w
                + (cell_w - cx as f64) / 2.0).round() as u64;
            let y = (900.0 * EMU_PER_TWIP + row as f64 * cell_h
                + (cell_h - cy as f64) / 2.0).round() as u64;
            body.push_str(&image_run(id, cx, cy, x, y));
        }
        body.push_str("</w:p>");
    }
    body
}

fn image_run(id: usize, cx: u64, cy: u64, x: u64, y: u64) -> String {
    format!(
        "<w:r><w:drawing><wp:anchor distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\" simplePos=\"0\" relativeHeight=\"0\" behindDoc=\"0\" locked=\"0\" layoutInCell=\"0\" allowOverlap=\"1\">\
         <wp:simplePos x=\"0\" y=\"0\"/><wp:positionH relativeFrom=\"page\"><wp:posOffset>{}</wp:posOffset></wp:positionH>\
         <wp:positionV relativeFrom=\"page\"><wp:posOffset>{}</wp:posOffset></wp:positionV>\
         <wp:extent cx=\"{}\" cy=\"{}\"/><wp:wrapNone/><wp:docPr id=\"{}\" name=\"picture {}\"/>\
         <a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
         <pic:pic><pic:nvPicPr><pic:cNvPr id=\"{}\" name=\"picture {}\"/><pic:cNvPicPr/></pic:nvPicPr>\
         <pic:blipFill><a:blip r:embed=\"rId{}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
         <pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{}\" cy=\"{}\"/></a:xfrm>\
         <a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic>\
         </a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>",
        x, y, cx, cy, id, id, id, id, id, cx, cy
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_grid_keeps_exact_page_capacity_without_tables() {
        for cols in 1..=MAX_GRID {
            for rows in 1..=MAX_GRID {
                for direction in ["horizontal", "vertical"] {
                    let capacity = cols * rows;
                    for count in [1, capacity, capacity + 1, capacity * 2] {
                        let slots: Vec<_> = (1..=count).map(|id| (id, 100, 100)).collect();
                        let xml = page_images_xml(&slots, cols, rows, direction);
                        let pages = count.div_ceil(capacity);
                        assert_eq!(xml.matches("<w:p>").count(), pages);
                        assert_eq!(xml.matches("<w:pageBreakBefore/>").count(), pages - 1);
                        assert_eq!(xml.matches("<wp:anchor ").count(), count);
                        assert!(!xml.contains("<w:tbl"));
                        assert!(!xml.contains("<wp:inline"));
                        assert_eq!(xml.matches("<wp:wrapNone/>").count(), count);
                    }
                }
            }
        }
    }

    fn offsets(xml: &str, axis: &str) -> Vec<u64> {
        let prefix = format!("<wp:position{} relativeFrom=\"page\"><wp:posOffset>", axis);
        xml.split(&prefix).skip(1)
            .map(|s| s.split('<').next().unwrap().parse().unwrap()).collect()
    }

    #[test]
    fn selected_direction_controls_picture_positions() {
        let slots: Vec<_> = (1..=6).map(|id| (id, 100, 100)).collect();
        let horizontal = page_images_xml(&slots, 2, 3, "horizontal");
        let vertical = page_images_xml(&slots, 2, 3, "vertical");
        let hx = offsets(&horizontal, "H");
        let hy = offsets(&horizontal, "V");
        let vx = offsets(&vertical, "H");
        let vy = offsets(&vertical, "V");
        assert!(hx[0] < hx[1]);
        assert_eq!(hy[0], hy[1]);
        assert_eq!(hx[0], hx[2]);
        assert!(hy[0] < hy[2]);
        assert_eq!(vx[0], vx[1]);
        assert!(vy[0] < vy[1]);
        assert_eq!(vy[0], vy[3]);
        assert!(vx[0] < vx[3]);
    }

    #[test]
    fn display_size_fits_cell_without_upscaling() {
        // 2×2 格子
        let cw = (CONTENT_W_TW / 2.0).floor() * EMU_PER_TWIP;
        let ch = (CONTENT_H_TW / 2.0).floor() * EMU_PER_TWIP;
        // 大图：等比缩到刚好贴满格子的一条边，像素数不受影响
        let (cx, cy) = fit_display_emu(4000, 3000, cw, ch);
        assert!(cx <= cw as u64 && cy <= ch as u64);
        assert!((cx as f64 - cw).abs() < 1.0);
        assert!((cx as i64 * 3 - cy as i64 * 4).abs() <= 4);
        // 小图：不满格也不放大
        let (sx, sy) = fit_display_emu(64, 32, cw, ch);
        assert_eq!((sx, sy), (64 * 9525, 32 * 9525));
    }

    #[test]
    fn prepare_keeps_original_bytes_and_alpha_png_intact() {
        let img = image::RgbaImage::from_fn(64, 32, |x, y| {
            image::Rgba([(x * 4) as u8, (y * 8) as u8, 200, (x * 4) as u8])
        });
        let path = std::env::temp_dir().join("dpt_album_test_keep_original.png");
        img.save(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        let (bytes, ext, mime, w, h) =
            prepare_cell_image(path.to_string_lossy().as_ref()).unwrap();
        assert_eq!(bytes, original, "入包字节必须与原图逐字节一致");
        assert_eq!((ext, mime, w, h), ("png", "image/png", 64, 32));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn prepare_trusts_real_format_over_extension() {
        // 后缀写成 .jpg 的 PNG：按实际字节判格式，不能当 JPEG 塞进去
        let img = image::RgbImage::from_fn(16, 16, |x, y| {
            image::Rgb([(x * 16) as u8, (y * 16) as u8, 128])
        });
        let path = std::env::temp_dir().join("dpt_album_test_mislabeled.jpg");
        img.save_with_format(&path, image::ImageFormat::Png).unwrap();
        let (_, ext, mime, w, h) = prepare_cell_image(path.to_string_lossy().as_ref()).unwrap();
        assert_eq!((ext, mime, w, h), ("png", "image/png", 16, 16));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn prepare_converts_webp_to_png_losslessly() {
        let img = image::RgbImage::from_fn(24, 12, |x, y| {
            image::Rgb([(x * 10) as u8, (y * 20) as u8, 90])
        });
        let path = std::env::temp_dir().join("dpt_album_test_lossless.webp");
        img.save_with_format(&path, image::ImageFormat::WebP).unwrap();
        let (bytes, ext, mime, w, h) = prepare_cell_image(path.to_string_lossy().as_ref()).unwrap();
        assert_eq!((ext, mime, w, h), ("png", "image/png", 24, 12));
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!(decoded.as_raw(), img.as_raw());
        let _ = std::fs::remove_file(&path);
    }
}
