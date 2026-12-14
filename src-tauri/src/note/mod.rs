mod hotkey;
pub use hotkey::trigger_on_edge as hotkey_trigger;

// 桌面便签：截屏选区 → 置顶钉窗（纯净截图，无标题栏）→ 同时写入剪贴板。
//
// 截屏走既有 windows crate 的 GDI BitBlt，不新增截屏依赖；钉窗为无边框、置顶、
// 不入任务栏的 WebView 窗口。全局快捷键在主进程轮询线程里做按下沿检测。
//
// 图片先用 State 暂存，页面加载时再 invoke 取数，避开 WebView 开窗瞬间
// emit 早于前端监听器挂载的竞态。

use clipboard_rs::common::RustImage;
use clipboard_rs::{Clipboard, ClipboardContext, RustImageData};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DeleteDC, DeleteObject, GetDC, GetDIBits, HGDIOBJ, ReleaseDC, SelectObject, SRCCOPY,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SnipPayload {
    image: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

#[derive(Default)]
pub struct NoteState {
    /// 选区背景整屏截图，供 snip.html 加载时取用。
    snip: Mutex<Option<SnipPayload>>,
    /// 已钉便签：窗口标签 → 截图 data URL。
    notes: Mutex<HashMap<String, String>>,
    seq: Mutex<u32>,
    frozen: Mutex<Option<image::RgbaImage>>,
    confirming: AtomicBool,
    pending: Mutex<Option<(String, std::sync::mpsc::Sender<Result<(), String>>)>>,
    entering: AtomicBool,
    hotkey_recording: AtomicBool,
    screen_bytes: Mutex<Vec<u8>>,
    started: Mutex<Option<std::time::Instant>>,
}

// ---------------- 截屏 ----------------

/// 截取指定区域，返回 (BMP 字节, 原生 BGRA 缓冲)。
/// 使用负高度的 top-down DIB；返回 BMP 与原生 BGRA 像素，避免整屏转换和压缩。
fn capture_region(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<(Vec<u8>, image::RgbaImage), String> {
    if w <= 0 || h <= 0 {
        return Err("截取区域无效".to_string());
    }
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(None);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, HGDIOBJ(bmp.0 as *mut _));
        let copied = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY);
        // GetDIBits requires the bitmap to be deselected from the memory DC.
        SelectObject(mem, old);
        if let Err(error) = copied {
            let _ = DeleteObject(HGDIOBJ(bmp.0 as *mut _));
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return Err(format!("抓取桌面失败: {error}"));
        }

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let buf_size = (w * h * 4) as usize;
        let mut buf = vec![0u8; buf_size];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bmi,
            windows::Win32::Graphics::Gdi::DIB_RGB_COLORS,
        );

        let _ = DeleteObject(HGDIOBJ(bmp.0 as *mut _));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if lines != h { return Err("读取桌面像素失败".into()); }

        // Keep the native top-down BGRA pixels. Only the selected crop is converted
        // on confirmation; the full desktop needs neither per-pixel work nor PNG compression.
        let out = desktop_bitmap(w, h, &buf);
        let image = image::RgbaImage::from_vec(w as u32, h as u32, buf)
            .ok_or("图像缓冲构建失败")?;
        Ok((out, image))
    }
}

// Native BMP serialization is kept separate for decoder round-trip verification.
fn desktop_bitmap(w: i32, h: i32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(54 + pixels.len());
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&(-h).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    out.extend_from_slice(pixels);
    out
}

/// 把截图写入系统剪贴板（与读取端同源的 clipboard-rs，同时写 PNG 与 BMP 格式）。
fn copy_image_to_clipboard(image: image::RgbaImage) -> Result<(), String> {
    let ctx = ClipboardContext::new().map_err(|e| format!("打开剪贴板失败: {e}"))?;
    let dynimg = image::DynamicImage::ImageRgba8(image);
    let rust_img = RustImageData::from_dynamic_image(dynimg);
    ctx.set_image(rust_img)
        .map_err(|e| format!("写入剪贴板图片失败: {e}"))?;
    Ok(())
}

fn b64(data: &[u8]) -> String {
    const ALPH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        s.push(ALPH[((n >> 18) & 63) as usize] as char);
        s.push(ALPH[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            s.push(ALPH[((n >> 6) & 63) as usize] as char);
        } else {
            s.push('=');
        }
        if chunk.len() > 2 {
            s.push(ALPH[(n & 63) as usize] as char);
        } else {
            s.push('=');
        }
    }
    s
}

fn close_window(app: &AppHandle, label: &str) {
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.close();
    }
}

fn desktop_bounds() -> (i32, i32, i32, i32) {
    unsafe {
        let sw = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX(78),
        );
        let sh = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX(79),
        );
        let x = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX(76));
        let y = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_METRICS_INDEX(77));
        (x, y, sw, sh)
    }
}

// ---------------- 内部流程 ----------------

/// 进入截屏模式：先抓整屏作为选区背景暂存，再打开全屏无边框选区窗。
pub fn enter_snip(app: &AppHandle) {
    // 未激活：快捷键/右键都进不了截图便签
    if !crate::license::is_licensed(&app.state::<crate::license::LicenseState>()) {
        crate::license::notify_unlicensed(app);
        return;
    }
    let state = app.state::<NoteState>();
    if state.entering.swap(true, Ordering::SeqCst) { return; }
    if let Some(window) = app.get_webview_window("snip") {
        if window.is_visible().unwrap_or(false) {
            state.entering.store(false, Ordering::SeqCst);
            let _ = window.set_focus();
            return;
        }
    }
    *state.started.lock().unwrap() = Some(std::time::Instant::now());
    let app = app.clone();
    // Desktop capture and encoding must never block the UI/message loop.
    std::thread::spawn(move || prepare_snip(&app));
}

fn prepare_snip(app: &AppHandle) {
    let state = app.state::<NoteState>();
    unsafe { let _ = windows::Win32::Graphics::Dwm::DwmFlush(); }
    let (sx, sy, sw, sh) = desktop_bounds();
    let (bitmap, frozen) = match capture_region(sx, sy, sw, sh) {
        Ok(result) => result,
        Err(e) => {
            state.entering.store(false, Ordering::SeqCst);
            eprintln!("截屏背景抓取失败: {e}");
            return;
        }
    };
    *state.screen_bytes.lock().unwrap() = bitmap;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let data_url = format!("http://snipimage.localhost/frame?v={stamp}");
    if let Some(state) = app.try_state::<NoteState>() {
        *state.frozen.lock().unwrap() = Some(frozen);
        *state.snip.lock().unwrap() = Some(SnipPayload {
            image: data_url,
            x: sx,
            y: sy,
            w: sw,
            h: sh,
        });
    }
    let app_t = app.clone();
    let scheduled = app.run_on_main_thread(move || {
        match warmup(&app_t) {
            Ok(window) => {
                let _ = window.set_position(tauri::PhysicalPosition::new(sx, sy));
                let _ = window.set_size(tauri::PhysicalSize::new(sw as u32, sh as u32));
                let _ = window.emit("snip-refresh", ());
            }
            Err(error) => {
                eprintln!("截图窗口准备失败: {error}");
                let state = app_t.state::<NoteState>();
                state.entering.store(false, Ordering::SeqCst);
                *state.snip.lock().unwrap() = None;
                *state.frozen.lock().unwrap() = None;
                state.screen_bytes.lock().unwrap().clear();
            }
        }
    });
    if scheduled.is_err() { state.entering.store(false, Ordering::SeqCst); }
}

/// Build once at application startup; subsequent sessions reuse this hidden WebView.
pub fn warmup(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    if let Some(window) = app.get_webview_window("snip") { return Ok(window); }
    WebviewWindowBuilder::new(app, "snip", WebviewUrl::App("snip.html".into()))
        .devtools(false)
        .title("").decorations(false).resizable(false).inner_size(1.0, 1.0)
        .focused(false).shadow(false).always_on_top(true).visible(false)
        .skip_taskbar(true).build()
}

/// Memory-only bitmap transport avoids base64 expansion and large JSON IPC payloads.
pub fn frame_response(app: &AppHandle) -> tauri::http::Response<Vec<u8>> {
    let bytes = app.state::<NoteState>().screen_bytes.lock().unwrap().clone();
    tauri::http::Response::builder()
        .status(if bytes.is_empty() { 404 } else { 200 })
        .header("Content-Type", "image/bmp")
        .header("Cache-Control", "no-store")
        .body(bytes).unwrap()
}

fn retire_snip(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("snip") {
        let _ = window.hide();
    }
    app.state::<NoteState>().screen_bytes.lock().unwrap().clear();
}

// ---------------- 命令 ----------------

/// snip.html 加载时取整屏背景图与尺寸。
#[tauri::command]
pub async fn note_get_snip(
    state: State<'_, NoteState>,
) -> Result<Option<SnipPayload>, String> {
    crate::license::gate()?;
    Ok(state.snip.lock().unwrap().clone())
}

/// Reveal only a prepared compositor surface, never the initial blank WebView.
#[tauri::command]
pub fn note_snip_ready(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    crate::license::gate()?;
    if window.label() != "snip" { return Err("无效截图窗口".into()); }
    let state = app.state::<NoteState>();
    if state.snip.lock().unwrap().is_none() { return Err("截图会话已结束".into()); }
    window.show().map_err(|e| e.to_string())?;
    window.set_focus().map_err(|e| e.to_string())?;
    state.entering.store(false, Ordering::SeqCst);
    if let Some(started) = state.started.lock().unwrap().take() {
        eprintln!("snip ready: {} ms", started.elapsed().as_millis());
    }
    Ok(())
}

/// Reveal the decoded note before retiring the screenshot surface.
#[tauri::command]
pub fn note_window_ready(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    crate::license::gate()?;
    let state = app.state::<NoteState>();
    if !state.notes.lock().unwrap().contains_key(window.label()) {
        return Err("便签不存在".into());
    }
    let result = window.show().map_err(|e| e.to_string());
    if result.is_ok() { let _ = window.set_focus(); }
    let mut pending = state.pending.lock().unwrap();
    if pending.as_ref().is_some_and(|(label, _)| label == window.label()) {
        if let Some((_, sender)) = pending.take() { let _ = sender.send(result.clone()); }
    }
    result?;
    Ok(())
}

/// 选区确认：抓选区 → 写剪贴板 → 暂存截图 → 打开置顶钉窗 → 关闭选区窗。
#[tauri::command]
pub async fn note_confirm(
    app: AppHandle,
    state: State<'_, NoteState>,
    rect: Rect,
) -> Result<(), String> {
    crate::license::gate()?;
    if state.confirming.swap(true, Ordering::SeqCst) { return Err("截图正在完成".into()); }
    struct ConfirmGuard<'a>(&'a AtomicBool);
    impl Drop for ConfirmGuard<'_> {
        fn drop(&mut self) { self.0.store(false, Ordering::SeqCst); }
    }
    let _guard = ConfirmGuard(&state.confirming);
    // Crop the frozen background: capturing again would include the selection overlay.
    let payload = state.snip.lock().unwrap().clone().ok_or("截图会话已结束")?;
    let x = rect.x.checked_sub(payload.x).ok_or("选区无效")?;
    let y = rect.y.checked_sub(payload.y).ok_or("选区无效")?;
    if x < 0 || y < 0 || rect.w <= 0 || rect.h <= 0
        || i64::from(x) + i64::from(rect.w) > i64::from(payload.w)
        || i64::from(y) + i64::from(rect.h) > i64::from(payload.h) {
        return Err("选区超出截图范围".into());
    }
    let mut image = {
        let frozen = state.frozen.lock().unwrap();
        let source = frozen.as_ref().ok_or("截图背景已释放")?;
        image::imageops::crop_imm(source, x as u32, y as u32, rect.w as u32, rect.h as u32).to_image()
    };
    for pixel in image.as_mut().chunks_exact_mut(4) { pixel.swap(0, 2); pixel[3] = 255; }
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image.clone()).write_to(
        &mut std::io::Cursor::new(&mut png), image::ImageFormat::Png
    ).map_err(|e| format!("PNG 编码失败: {e}"))?;
    let data_url = format!("data:image/png;base64,{}", b64(&png));
    copy_image_to_clipboard(image)?;

    let label = {
        let mut seq = state.seq.lock().unwrap();
        *seq += 1;
        format!("note-{}", seq)
    };
    state
        .notes
        .lock()
        .unwrap()
        .insert(label.clone(), data_url);


    let (x, y, w, h) = (
        rect.x as f64,
        rect.y as f64,
        rect.w as f64,
        rect.h as f64,
    );
    let app_t = app.clone();
    let label_t = label.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    *state.pending.lock().unwrap() = Some((label.clone(), ready_tx));
    let (tx, rx) = std::sync::mpsc::channel();
    let scheduled = app.run_on_main_thread(move || {
        match WebviewWindowBuilder::new(&app_t, &label_t, WebviewUrl::App("note.html".into()))
            .devtools(false)
            .title("")
            .decorations(false)
            .resizable(false)
            .position(x, y)
            .inner_size(w, h)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible(false)
            .shadow(false)
            .focused(false)
            .build()
        {
            Ok(win) => {
                let result = (|| -> Result<(), String> {
                    win.set_position(tauri::PhysicalPosition::new(x as i32, y as i32)).map_err(|e| e.to_string())?;
                    win.set_size(tauri::PhysicalSize::new(w as u32, h as u32)).map_err(|e| e.to_string())?;
                    Ok(())
                })();
                if result.is_err() { let _ = win.close(); }
                let _ = tx.send(result);
            }
            Err(e) => { let _ = tx.send(Err(format!("创建便签窗口失败: {e}"))); },
        }
    });
    let result = match scheduled {
        Err(e) => Err(e.to_string()),
        Ok(()) => tauri::async_runtime::spawn_blocking(move || rx.recv())
            .await.map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?,
    };
    let result = match result {
        Err(error) => Err(error),
        Ok(()) => tauri::async_runtime::spawn_blocking(move || {
            ready_rx.recv_timeout(std::time::Duration::from_secs(10))
                .map_err(|_| "便签画面加载超时，请重试".to_string())?
        }).await.map_err(|e| e.to_string())?,
    };
    if let Err(error) = result {
        state.pending.lock().unwrap().take();
        state.notes.lock().unwrap().remove(&label);
        close_window(&app, &label);
        return Err(error);
    }
    *state.snip.lock().unwrap() = None;
    *state.frozen.lock().unwrap() = None;
    retire_snip(&app);
    Ok(())
}

/// 取消选区：关闭选区窗并清掉背景。
#[tauri::command]
pub fn note_cancel(app: AppHandle, state: State<'_, NoteState>) {
    if state.confirming.load(Ordering::SeqCst) { return; }
    state.entering.store(false, Ordering::SeqCst);
    *state.snip.lock().unwrap() = None;
    *state.frozen.lock().unwrap() = None;
    retire_snip(&app);
}

/// note.html 加载时取本张便签的截图（标签由 Tauri 注入的窗口提供）。
#[tauri::command]
pub async fn note_get_note(
    state: State<'_, NoteState>,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, String> {
    crate::license::gate()?;
    let label = window.label().to_string();
    Ok(state.notes.lock().unwrap().get(&label).cloned())
}

/// 关闭当前便签窗口。
#[tauri::command]
pub fn note_close(state: State<'_, NoteState>, window: tauri::WebviewWindow) {
    let label = window.label().to_string();
    state.notes.lock().unwrap().remove(&label);
    let _ = window.close();
}

/// 便签窗口等比缩放。
///
/// w / h 是前端按图片比例算好的目标 CSS 尺寸，css_w / css_h 是当前 CSS 视口尺寸，
/// 用 outer/inner 反推「1 CSS 像素 = 多少物理像素」（DPI 缩放、页面缩放都能算对）。
/// anchor 指明拖动时保持不动的角/边（tl/tr/bl/br），位置和尺寸用 SetWindowPos
/// 一次性提交：拆成 set_position + set_size 会让被拖的那条边来回跳一下。
#[tauri::command]
pub fn note_resize(
    window: tauri::WebviewWindow,
    w: f64,
    h: f64,
    css_w: f64,
    css_h: f64,
    anchor: String,
) -> Result<(), String> {
    crate::license::gate()?;
    if !(w.is_finite() && h.is_finite() && css_w.is_finite() && css_h.is_finite())
        || css_w < 1.0
        || css_h < 1.0
        || w < 1.0
        || h < 1.0
    {
        return Err("缩放参数无效".into());
    }
    let outer = window.outer_size().map_err(|e| e.to_string())?;
    let pos = window.outer_position().map_err(|e| e.to_string())?;
    let ratio_x = (outer.width as f64 / css_w).clamp(0.5, 4.0);
    let ratio_y = (outer.height as f64 / css_h).clamp(0.5, 4.0);
    let target_w = (w * ratio_x).round().clamp(48.0, 8192.0) as i32;
    let target_h = (h * ratio_y).round().clamp(48.0, 8192.0) as i32;
    let mut x = pos.x;
    let mut y = pos.y;
    // 右/下边被拖动时，左/上边固定；反之亦然
    if anchor.contains('r') {
        x = pos.x + outer.width as i32 - target_w;
    }
    if anchor.contains('b') {
        y = pos.y + outer.height as i32 - target_h;
    }
    let hwnd = window.hwnd().map_err(|e| e.to_string())?;
    let result = unsafe {
        SetWindowPos(
            HWND(hwnd.0 as *mut _),
            None,
            x,
            y,
            target_w,
            target_h,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    };
    result.map_err(|e| format!("调整便签尺寸失败: {e}"))
}

// ---------------- 全局快捷键 ----------------

/// A chord requires every recorded key to be held at the same time.
pub fn hotkey_active(cfg: &[String]) -> bool {
    hotkey::chord_active(cfg, |vk| unsafe { GetAsyncKeyState(vk) < 0 })
}

#[tauri::command]
pub fn note_set_hotkey_recording(
    window: tauri::WebviewWindow, state: State<'_, NoteState>, active: bool,
) -> Result<(), String> {
    crate::license::gate()?;
    if window.label() != "settings" { return Err("仅设置窗口可录制快捷键".into()); }
    state.hotkey_recording.store(active, Ordering::SeqCst);
    Ok(())
}

pub fn hotkey_recording(app: &AppHandle) -> bool {
    app.state::<NoteState>().hotkey_recording.load(Ordering::SeqCst)
        && app.get_webview_window("settings").is_some_and(|window| window.is_focused().unwrap_or(false))
}

pub fn stop_hotkey_recording(app: &AppHandle) {
    app.state::<NoteState>().hotkey_recording.store(false, Ordering::SeqCst);
}
