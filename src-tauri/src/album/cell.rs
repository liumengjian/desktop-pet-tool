// 图片排版的单元格侧逻辑：原图字节原样进包，只算显示尺寸。
// 刻意不依赖 tauri，方便脱离应用外壳单独验证（cargo test / 独立烟测）。

/// A4 正文宽度 / 高度（twips）：11906 宽，左右 720 边距；16838 高，上下 900/1080。
pub const CONTENT_W_TW: f64 = 10466.0;
pub const CONTENT_H_TW: f64 = 14858.0;
pub const EMU_PER_TWIP: f64 = 635.0;
pub const EMU_PER_PX: f64 = 9525.0;

/// Word 原生支持的图片格式 → (包内扩展名, MIME)。用实际字节判断格式，
/// 不信任文件后缀（改过后缀的图片也能正确写入）。
pub fn word_media_kind(fmt: image::ImageFormat) -> Option<(&'static str, &'static str)> {
    use image::ImageFormat as F;
    match fmt {
        F::Png => Some(("png", "image/png")),
        F::Jpeg => Some(("jpeg", "image/jpeg")),
        F::Bmp => Some(("bmp", "image/bmp")),
        F::Gif => Some(("gif", "image/gif")),
        F::Tiff => Some(("tiff", "image/tiff")),
        _ => None,
    }
}

/// 读取原图像素尺寸并返回入包字节。Word 能直接显示的格式原图字节原样返回
/// （不缩放、不重编码）；WebP 等 Word/WPS 显示不了的格式无损转 PNG。
pub fn prepare_cell_image(
    path: &str,
) -> Result<(Vec<u8>, &'static str, &'static str, u32, u32), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取失败: {}", e))?;
    let fmt = image::guess_format(&bytes).map_err(|e| format!("无法识别图片格式: {}", e))?;
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| format!("解码失败: {}", e))?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("读取尺寸失败: {}", e))?;
    if w == 0 || h == 0 {
        return Err("空图片".to_string());
    }
    if let Some((ext, mime)) = word_media_kind(fmt) {
        return Ok((bytes, ext, mime, w, h));
    }
    let img = image::load_from_memory_with_format(&bytes, fmt)
        .map_err(|e| format!("解码失败: {}", e))?;
    let mut png: Vec<u8> = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("PNG 编码失败: {}", e))?;
    Ok((png, "png", "image/png", w, h))
}

/// 按格子 contain 计算显示尺寸（EMU）：等比缩到不超出格子，小图保持 96 DPI 原始大小不放大。
pub fn fit_display_emu(w_px: u32, h_px: u32, cell_w_emu: f64, cell_h_emu: f64) -> (u64, u64) {
    let w_emu = w_px as f64 * EMU_PER_PX;
    let h_emu = h_px as f64 * EMU_PER_PX;
    let scale = (cell_w_emu / w_emu).min(cell_h_emu / h_emu).min(1.0);
    ((w_emu * scale).round() as u64, (h_emu * scale).round() as u64)
}