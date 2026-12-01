#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clipboard_rs::common::RustImage;
use clipboard_rs::{Clipboard, ClipboardContext};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::menu::{
    CheckMenuItem, CheckMenuItemBuilder, Menu, MenuBuilder, MenuItem, MenuItemBuilder, Submenu,
};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;
use percent_encoding::percent_decode_str;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DeleteObject, GetMonitorInfoW, HGDIOBJ, MonitorFromPoint, SetWindowRgn,
    MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SystemParametersInfoW, SYSTEM_METRICS_INDEX,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SPI_GETMENUSHOWDELAY, SPI_SETMENUSHOWDELAY,
};

const DRAG_DEAD_ZONE: i32 = 6;
const POLL_MS: u64 = 33;
const SETTINGS_W: f64 = 540.0;
/// settings.html 的内容实测 409px（540 宽下 body scrollHeight，含语言行），
/// 窗口内高按内容给足余量，避免按钮下方出现空白或出现滚动条。
const SETTINGS_H: f64 = 412.0;
/// 主窗口逻辑尺寸。窗口本身透明且用 SetWindowRgn 裁出可见区域，
/// 尺寸给足是为了让文档气泡（列表 / 按钮 / 结果）有足够的可视空间。
const MAIN_W: f64 = 500.0;
const MAIN_H: f64 = 620.0;

mod album;
mod idcard;
mod license;
mod note;
mod cleanup;
mod display;
mod docs;
mod drop_target;
mod face;
mod filesearch;
mod i18n;
mod paths;
mod proc;
mod reveal;
mod shred;
mod single;
mod watermark;

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Config {
    temp_dir: String,
    always_on_top: bool,
    auto_start: bool,
    close_to_tray: bool,
    /// 界面语言：zh（默认）| en。旧配置文件没有这个字段时按默认值补齐。
    #[serde(default = "default_lang")]
    lang: String,
    /// 上一次从右键菜单打开的工具菜单项 id（paste / docs …）。
    /// 左键点悬浮主体时会再次打开它；空串表示还没用过任何工具。
    #[serde(default)]
    last_tool: String,
    /// 图片排版上次选用的布局：每页列数 / 行数 / 排列方向。
    #[serde(default = "default_album_cols")]
    album_cols: usize,
    #[serde(default = "default_album_rows")]
    album_rows: usize,
    #[serde(default = "default_album_dir")]
    album_dir: String,
    /// 桌面便签全局快捷键，形如 ["Ctrl","Shift","K"]；空数组表示未设置。
    #[serde(default)]
    note_hotkey: Vec<String>,
    /// 屏幕亮度 / 色温：按显示器设备名记住上次的设定，启动时补回。
    #[serde(default)]
    screen_levels: Vec<display::ScreenLevel>,
    /// 激活服务地址；留空用 license 模块里的默认值。
    #[serde(default)]
    api_base: String,
}

fn default_lang() -> String {
    "zh".to_string()
}

fn default_album_cols() -> usize {
    2
}

fn default_album_rows() -> usize {
    2
}

fn default_album_dir() -> String {
    "horizontal".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            temp_dir: std::env::temp_dir()
                .join("desktop-pet-tool")
                .to_string_lossy()
                .into_owned(),
            always_on_top: true,
            // 全新安装默认开启开机自启；setup 中会据此调用 autolaunch().enable() 注册启动项
            auto_start: true,
            // 点击悬浮球右上角关闭按钮时，默认最小化到系统托盘（而非直接退出）
            close_to_tray: true,
            lang: default_lang(),
            last_tool: String::new(),
            album_cols: default_album_cols(),
            album_rows: default_album_rows(),
            album_dir: default_album_dir(),
            note_hotkey: Vec::new(),
            screen_levels: Vec::new(),
            api_base: String::new(),
        }
    }
}

#[derive(Serialize)]
struct DownloadResult {
    ok: bool,
    file_path: String,
    filename: String,
    size: u64,
    copied_to_clipboard: bool,
}

struct AppState {
    config: Mutex<Config>,
    dragging: AtomicBool,
    visible_width: AtomicI32,
    visible_height: AtomicI32,
    /// 最近一次请求的裁剪尺寸（CSS px）。窗口尺寸重新对齐后要用它重算可见区域。
    last_region_req: Mutex<Option<(f64, f64)>>,
    drag_origin: Mutex<Option<(i32, i32, i32, i32)>>, // (start_cursor_x, start_cursor_y, win_x, win_y)
    menu: Mutex<Option<Menu<tauri::Wry>>>,
    /// 托盘菜单里各项的句柄。切换语言时只改文字（set_text），不重建菜单：
    /// Windows 上运行时 `tray.set_menu()` 会让主线程等消息泵，实测会把界面卡死。
    menu_items: Mutex<Option<MenuHandles>>,
    tray: Mutex<Option<TrayIcon<tauri::Wry>>>,
}

/// 托盘菜单各项的句柄，用于就地改文案
struct MenuHandles {
    paste: MenuItem<tauri::Wry>,
    docs: MenuItem<tauri::Wry>,
    face: MenuItem<tauri::Wry>,
    watermark: MenuItem<tauri::Wry>,
    album: MenuItem<tauri::Wry>,
    idcard: MenuItem<tauri::Wry>,
    note: MenuItem<tauri::Wry>,
    system: Submenu<tauri::Wry>,
    daily: Submenu<tauri::Wry>,
    business: Submenu<tauri::Wry>,
    junk: MenuItem<tauri::Wry>,
    large: MenuItem<tauri::Wry>,
    cdrive: MenuItem<tauri::Wry>,
    display: MenuItem<tauri::Wry>,
    open: MenuItem<tauri::Wry>,
    clean: MenuItem<tauri::Wry>,
    autostart: CheckMenuItem<tauri::Wry>,
    settings: MenuItem<tauri::Wry>,
    /// 只有右键悬浮球的菜单会构建这两项（托盘菜单没有），所以是 Option
    admin_login: Option<MenuItem<tauri::Wry>>,
    admin_codes: Option<MenuItem<tauri::Wry>>,
    quit: MenuItem<tauri::Wry>,
}

impl MenuHandles {
    /// 按当前语言刷新各项文案。只调用 Win32 的菜单项文本更新，不触碰托盘宿主。
    fn apply_lang(&self) {
        let _ = self.paste.set_text(i18n::t("文档复制", "Copy documents"));
        let _ = self.docs.set_text(i18n::t("文档工具", "Document tools"));
        let _ = self.face.set_text(i18n::t("人脸比对", "Face matching"));
        let _ = self.watermark.set_text(i18n::t("水印去除", "Remove watermark"));
        let _ = self.album.set_text(i18n::t("图片排版", "Image Layout"));
        let _ = self.idcard.set_text(i18n::t("证件信息提取", "Extract card info"));
        let _ = self.note.set_text(i18n::t("桌面便签", "Desktop note"));
        let _ = self.system.set_text(i18n::t("系统工具", "System tools"));
        let _ = self.daily.set_text(i18n::t("日常工具", "Daily tools"));
        let _ = self.business.set_text(i18n::t("业务工具", "Business tools"));
        let _ = self.junk.set_text(i18n::t("垃圾清理", "Junk cleanup"));
        let _ = self.large.set_text(i18n::t("大文件清理", "Large files"));
        let _ = self.cdrive.set_text(i18n::t("C 盘专清", "C: drive cleanup"));
        let _ = self.display.set_text(i18n::t("屏幕亮度", "Screen brightness"));
        let _ = self.open.set_text(i18n::t("打开临时文件夹", "Open temp folder"));
        let _ = self.clean.set_text(i18n::t("清理临时文件夹", "Clean temp folder"));
        let _ = self.autostart.set_text(i18n::t("开机自启动", "Launch at login"));
        let _ = self.settings.set_text(i18n::t("设置", "Settings"));
        if let Some(l) = &self.admin_login {
            let _ = l.set_text(i18n::t("管理员登录", "Admin sign in"));
        }
        if let Some(c) = &self.admin_codes {
            let _ = c.set_text(i18n::t("激活码管理", "Activation codes"));
        }
        let _ = self.quit.set_text(i18n::t("退出", "Quit"));
    }

    /// 激活成功后就地打开被置灰的工具项（不重建菜单，避免托盘卡死）
    fn set_licensed(&self, on: bool) {
        for item in [
            &self.paste, &self.docs, &self.watermark, &self.note, &self.face, &self.album,
            &self.idcard, &self.junk, &self.large, &self.cdrive, &self.display, &self.open,
            &self.clean, &self.settings,
        ] {
            let _ = item.set_enabled(on);
        }
    }
}

/// 「点激活码管理 → 未登录 → 走气泡登录 → 登录成功自动打开管理窗口」
static ADMIN_LOGIN_THEN_CODES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn config_path(app: &AppHandle) -> std::path::PathBuf {
    let dir = app.path().app_config_dir().unwrap_or_default();
    dir.join("config.json")
}

fn load_config(app: &AppHandle) -> Config {
    if let Ok(s) = std::fs::read_to_string(config_path(app)) {
        if let Ok(c) = serde_json::from_str::<Config>(&s) {
            return c;
        }
    }
    // 全新安装（或配置损坏）：按这台电脑的系统语言定一次默认界面语言，然后落盘。
    // 只在「没有配置文件」时探测，之后一律以 config.json 里的 lang 为准，
    // 否则用户在设置里改成英文，下次启动又会被系统语言改回去。
    let mut cfg = Config::default();
    cfg.lang = detect_system_lang();
    save_config(app, &cfg);
    cfg
}

/// 判断系统语言：先看当前用户的 UI 语言，再看区域格式，都没命中才给英文。
/// 「英文系统 + 中文区域」的国内装机很常见，只看 UI 语言会判错。
fn detect_system_lang() -> String {
    use windows::Win32::Globalization::{GetUserDefaultLocaleName, GetUserDefaultUILanguage};

    let ui_lang = unsafe { GetUserDefaultUILanguage() };
    // LANGID 低 10 位是主语言：0x04 = 中文（简/繁都算）
    let primary = ui_lang & 0x03FF;
    let is_zh_ui = primary == 0x04;

    let mut buf = [0u16; 128];
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    let locale = if n > 0 {
        String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)])
    } else {
        String::new()
    };
    let is_zh_locale = locale.to_ascii_lowercase().starts_with("zh");

    let lang = if is_zh_ui || is_zh_locale { "zh" } else { "en" };
    eprintln!(
        "[dpt] 语言探测 ui_lang=0x{:04X} locale={} -> {}",
        ui_lang, locale, lang
    );
    lang.to_string()
}

pub(crate) fn save_config(app: &AppHandle, cfg: &Config) {
    if let Some(dir) = config_path(app).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(config_path(app), serde_json::to_string_pretty(cfg).unwrap());
}

fn ensure_temp_dir(cfg: &Config) -> std::io::Result<()> {
    std::fs::create_dir_all(&cfg.temp_dir)
}

// ============== 全局鼠标轮询 + 手动拖动（16ms 拖动 / 33ms 事件） ==============
fn start_global_tracking(app: AppHandle) {
    std::thread::spawn(move || {
        // 左键按下状态（上一轮），用于检测按下沿
        let mut was_down = false;
        // 便签快捷键上一轮是否按下，用于按下沿触发
        let mut prev_combo = false;
        loop {
            let state = app.state::<AppState>();
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            let (mx, my) = (pt.x, pt.y);
            let win = app.get_webview_window("main");
            let (wx, wy) = match &win {
                Some(w) => match w.outer_position() {
                    Ok(p) => (p.x, p.y),
                    Err(_) => (0, 0),
                },
                None => (0, 0),
            };
            let (ww, wh) = match &win {
                Some(w) => match w.outer_size() {
                    Ok(s) => (s.width as i32, s.height as i32),
                    Err(_) => (0, 0),
                },
                None => (0, 0),
            };

            // 左键按下沿检测（VK_LBUTTON = 0x01，返回值 MSB 置位表示按下）。
            // 按下点位于主窗口矩形之外时，通知前端收起输入气泡（点击空白处消失）。
            let down = unsafe { GetAsyncKeyState(0x01) } < 0;
            let visible_w = state.visible_width.load(Ordering::SeqCst);
            let visible_h = state.visible_height.load(Ordering::SeqCst);
            if down && !was_down && !(mx >= wx + ww - visible_w && mx < wx + ww
                && my >= wy + wh - visible_h && my < wy + wh) {
                let _ = app.emit_to("main", "mouse-outside-click", ());
            }
            was_down = down;

            // 桌面便签全局快捷键：按下沿进入截屏
            let hotkey = state.config.lock().unwrap().note_hotkey.clone();
            let combo = note::hotkey_active(&hotkey);
            let snip_open = app.get_webview_window("snip")
                .is_some_and(|window| window.is_visible().unwrap_or(false));
            if note::hotkey_trigger(combo, prev_combo, snip_open, note::hotkey_recording(&app)) {
                let app_h = app.clone();
                let _ = tauri::async_runtime::spawn(async move {
                    note::enter_snip(&app_h);
                });
            }
            prev_combo = combo;

            if state.dragging.load(Ordering::SeqCst) {
                if let Some((sx, sy, w0x, w0y)) = *state.drag_origin.lock().unwrap() {
                    let dist = ((mx - sx).pow(2) + (my - sy).pow(2)) as f64;
                    if dist.sqrt() >= DRAG_DEAD_ZONE as f64 {
                        if let Some(w) = &win {
                            let nx = mx - (sx - w0x);
                            let ny = my - (sy - w0y);
                            let _ = w.set_position(tauri::PhysicalPosition::new(nx, ny));
                        }
                    }
                }
            }

            let _ = app.emit_to(
                "main",
                "mouse-global",
                serde_json::json!({ "mx": mx, "my": my, "wx": wx, "wy": wy }),
            );
            drop(state);
            std::thread::sleep(Duration::from_millis(POLL_MS));
        }
    });
}

// ============== 屏幕工具 ==============
fn monitor_from_point() -> (i32, i32, i32, i32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let h = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(h, &mut info).as_bool() {
            let r = info.rcWork;
            return (r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
    }
    (0, 0, 800, 600)
}

fn primary_work_area() -> (i32, i32) {
    unsafe {
        let sw = GetSystemMetrics(SYSTEM_METRICS_INDEX(0)); // SM_CXSCREEN
        let sh = GetSystemMetrics(SYSTEM_METRICS_INDEX(1)); // SM_CYSCREEN
        if sw > 100 && sh > 100 {
            return (sw, sh);
        }
        let sw = GetSystemMetrics(SYSTEM_METRICS_INDEX(78)); // SM_CXVIRTUALSCREEN
        let sh = GetSystemMetrics(SYSTEM_METRICS_INDEX(79)); // SM_CYVIRTUALSCREEN
        (sw, sh)
    }
}

// ============== 诊断日志 ==============
// 拖放链路跑在 SysWOW/OLE 的回调里，出问题时 release 包没有控制台可看，
// 所以把关键节点追加到 %TEMP%\desktop-pet-docs.log，方便现场定位。
pub fn diag(message: &str) {
    let path = std::env::temp_dir().join("desktop-pet-docs.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(file, "{} {}", ms, message);
    }
}

// ============== 配置命令 ==============
#[tauri::command]
fn config_get(state: State<AppState>) -> Config {
    state.config.lock().unwrap().clone()
}

#[tauri::command]
fn config_set(
    app: AppHandle,
    state: State<AppState>,
    new_cfg: serde_json::Value,
) -> Result<Config, String> {
    // 配置锁只在读写这一段持有：后面刷新菜单/托盘时如果还握着它，
    // 而那段代码又需要配置，就会在同一线程上把不可重入的 Mutex 锁死。
    let cfg = {
        let mut guard = state.config.lock().unwrap();
        let mut merged = serde_json::to_value(&*guard).map_err(|e| e.to_string())?;
        if let (Some(m), Some(n)) = (merged.as_object_mut(), new_cfg.as_object()) {
            for (k, v) in n {
                m.insert(k.clone(), v.clone());
            }
        }
        *guard = serde_json::from_value(merged).map_err(|e| e.to_string())?;
        save_config(&app, &guard);
        guard.clone()
    }; // 锁在这里释放

    // 语言：主进程侧（菜单/托盘/对话框）与前端同时切换
    let lang_changed = {
        let current = i18n::is_en();
        i18n::set_from_code(&cfg.lang);
        current != i18n::is_en()
    };
    if lang_changed {
        // 托盘菜单只就地改文案，绝不重建/替换：Windows 上运行时 tray.set_menu()
        // 会让主线程等消息泵，实测直接把应用卡死（右键菜单是点击时新建的，不受影响）。
        if let Some(items) = state.menu_items.lock().unwrap().as_ref() {
            items.apply_lang();
        }
        // 资源管理器里的「文件粉碎」跟着切换中英文
        shred::ensure_shell_menu();
        for label in ["main", "settings"] {
            if let Some(w) = app.get_webview_window(label) {
                let _ = w.emit("config-changed", serde_json::json!({ "lang": cfg.lang }));
            }
        }
    }

    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_always_on_top(cfg.always_on_top);
    }
    if let Some(tray) = state.tray.lock().unwrap().as_ref() {
        let _ = tray.set_visible(cfg.close_to_tray);
    }
    Ok(cfg)
}

#[tauri::command]
async fn config_pick_temp_dir(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let current = state.config.lock().unwrap().temp_dir.clone();
    let picked = app
        .dialog()
        .file()
        .set_title(i18n::t("选择临时文件存放目录", "Choose a temp folder"))
        .set_directory(&current)
        .blocking_pick_folder();
    if let Some(p) = picked {
        if let tauri_plugin_dialog::FilePath::Path(path) = p {
            let mut cfg = state.config.lock().unwrap();
            cfg.temp_dir = path.to_string_lossy().into_owned();
            save_config(&app, &cfg);
            return Ok(Some(cfg.temp_dir.clone()));
        }
    }
    Ok(None)
}

// ============== 窗口命令 ==============
/// 推断「1 CSS 像素 = 多少物理像素」。
///
/// 前端每次都会带上当前 innerWidth，拿它和窗口物理宽度反推真实比例，
/// 比 window.scale_factor() 可靠：后者在 DPI 虚拟化 / 页面缩放场景下
/// 会报告 1.0，而 WebView2 实际按 1.25 渲染，比例偏小就会把可见区域算窄。
fn resolve_px_per_css(window: &tauri::WebviewWindow, css_w: Option<f64>) -> f64 {
    let fallback = window.scale_factor().unwrap_or(1.0);
    let css_w = match css_w {
        Some(v) if v.is_finite() && v >= 1.0 => v,
        _ => return fallback,
    };
    match window.outer_size() {
        Ok(size) => {
            let ratio = size.width as f64 / css_w;
            if ratio.is_finite() && (0.5..=4.0).contains(&ratio) {
                ratio
            } else {
                fallback
            }
        }
        Err(_) => fallback,
    }
}

/// 按 CSS 尺寸裁剪窗口可见区域（右下角对齐）。
/// w / h 是 CSS 像素；css_w 是前端上报的实际 CSS 视口宽度，用于换算比例。
fn apply_visible_region(window: &tauri::WebviewWindow, w: f64, h: f64, css_w: Option<f64>) {
    let state = window.app_handle().state::<AppState>();
    *state.last_region_req.lock().unwrap() = Some((w, h));
    let ratio = resolve_px_per_css(window, css_w);

    if let (Ok(size), Ok(hwnd)) = (window.outer_size(), window.hwnd()) {
        let width = size.width as i32;
        let height = size.height as i32;
        let need_w = (w * ratio).round() as i32;
        let need_h = (h * ratio).round() as i32;
        // 夹到窗口本身：窗口比内容小时只可能裁不会扩，这种情况说明窗口物理尺寸
        // 没跟着渲染比例放大（见 window_fit），记一行日志方便现场排查。
        let visible_w = need_w.clamp(0, width);
        let visible_h = need_h.clamp(0, height);
        if need_w > width || need_h > height {
            diag(&format!(
                "window_resize clamp: w={w} h={h} css_w={css_w:?} ratio={ratio:.3} outer={width}x{height} need={need_w}x{need_h}"
            ));
        }
        // 只改变窗口可见且可点击的区域。WebView2 的实际尺寸保持不变，
        // 球体的绘制表面不会因弹出/收起气泡而重新创建或闪白。
        let region = unsafe {
            CreateRectRgn(
                (width - visible_w).max(0),
                (height - visible_h).max(0),
                width,
                height,
            )
        };
        if !region.0.is_null() {
            // Tauri 的 HWND 来自另一个 windows crate 版本，转换原始句柄即可。
            let result = unsafe { SetWindowRgn(HWND(hwnd.0 as *mut _), Some(region), false) };
            if result == 0 {
                unsafe { let _ = DeleteObject(HGDIOBJ(region.0)); }
            } else {
                state.visible_width.store(visible_w, Ordering::SeqCst);
                state.visible_height.store(visible_h, Ordering::SeqCst);
            }
        }
    }
}

#[tauri::command]
fn window_resize(window: tauri::WebviewWindow, w: f64, h: f64, css_w: Option<f64>) {
    apply_visible_region(&window, w, h, css_w);
}

/// 把窗口物理尺寸对齐到「设计 CSS 尺寸」。
///
/// tauri.conf.json 里主窗口是 420×620 逻辑像素：系统缩放 125% 时窗口应为
/// 525×775 物理像素、CSS 视口仍是 420×620。但有的机器（DPI 虚拟化、兼容性
/// 设置里的「替代高 DPI 缩放行为」、WebView2 页面缩放叠加）窗口物理尺寸没跟着
/// 放大，而 WebView2 按真实渲染比例绘制，CSS 视口就被压到 300 出头 —— 固定宽度、
/// 右侧贴边的气泡于是溢出左边界，被 body 的 overflow:hidden 裁掉。
///
/// 这里不猜比例，直接用实测的两个数做比例修正：
///   目标物理宽 = 当前物理宽 × 设计CSS宽 ÷ 当前CSS宽
/// 当前 CSS 宽由前端 innerWidth 传入。不用 devicePixelRatio：它可能只反映系统
/// 缩放（125%），而实际渲染比例还叠加了页面缩放，拿它换算会越改越偏。
#[tauri::command]
fn window_fit(
    window: tauri::WebviewWindow,
    w: f64,
    h: f64,
    css_w: f64,
    css_h: f64,
) -> Result<serde_json::Value, String> {
    if !(css_w.is_finite() && css_w >= 100.0 && css_w <= 2000.0)
        || !(css_h.is_finite() && css_h >= 100.0 && css_h <= 2000.0)
    {
        return Err(format!("意外的 CSS 视口尺寸：{css_w}×{css_h}"));
    }
    let size = window.outer_size().map_err(|e| e.to_string())?;
    let cur_w = size.width as f64;
    let cur_h = size.height as f64;
    // 比例修正，单步即可收敛；上限 2 倍防止比例异常时把窗口撑爆
    let target_w = (cur_w * w / css_w).round().min(cur_w * 2.0).max(200.0) as u32;
    let target_h = (cur_h * h / css_h).round().min(cur_h * 2.0).max(200.0) as u32;
    if (cur_w - target_w as f64).abs() > 1.0 || (cur_h - target_h as f64).abs() > 1.0 {
        // 保持右下角不动：窗口向左上扩展，悬浮球在屏幕上的位置不发生偏移。
        let pos = window.outer_position().ok();
        window
            .set_size(tauri::PhysicalSize::new(target_w, target_h))
            .map_err(|e| e.to_string())?;
        if let Some(p) = pos {
            let _ = window.set_position(tauri::PhysicalPosition::new(
                p.x + cur_w as i32 - target_w as i32,
                p.y + cur_h as i32 - target_h as i32,
            ));
        }
        diag(&format!(
            "window_fit: 物理 {cur_w}x{cur_h} -> {target_w}x{target_h} (css {css_w}x{css_h}, 设计 {w}x{h})"
        ));
    }
    // 窗口尺寸变了，之前按旧窗口算的可见/可点击区域要立刻按新尺寸重算。
    // 比例用「新物理宽 ÷ 设计 CSS 宽」推算：校正成功后二者就是一一对应关系。
    let last = *window
        .app_handle()
        .state::<AppState>()
        .last_region_req
        .lock()
        .unwrap();
    if let Some((rw, rh)) = last {
        apply_visible_region(&window, rw, rh, Some(w));
    }
    let now = window.outer_size().map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "width": now.width,
        "height": now.height,
        "ratio": resolve_px_per_css(&window, Some(w)),
    }))
}

#[tauri::command]
fn drag_start(state: State<AppState>, window: tauri::WebviewWindow) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let pos = window
        .outer_position()
        .unwrap_or(tauri::PhysicalPosition::new(0, 0));
    *state.drag_origin.lock().unwrap() = Some((pt.x, pt.y, pos.x, pos.y));
    state.dragging.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn drag_end(state: State<AppState>) {
    state.dragging.store(false, Ordering::SeqCst);
    *state.drag_origin.lock().unwrap() = None;
}

#[tauri::command]
fn request_close(app: AppHandle, state: State<AppState>) {
    let cfg = state.config.lock().unwrap().clone();
    if cfg.close_to_tray {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.hide();
        }
    } else {
        app.exit(0);
    }
}

/// 子菜单展开延迟（SPI_GETMENUSHOWDELAY）的临时改写：
/// Win32 原生菜单的「悬停后展开子菜单」时间只有系统参数一个开关（默认 400ms），
/// 菜单本身没有按菜单配置的接口。这里在菜单弹出期间把系统值置 0，菜单关闭后
/// 立刻还原：fWinIni 传 0 表示只改当前会话、不写注册表，所以用户的「菜单显示延迟」
/// 设置不会被改动，其它程序也只在菜单打开的这一小段时间里受影响。
struct MenuDelayGuard {
    previous: u32,
    applied: bool,
}

impl MenuDelayGuard {
    fn instant() -> Self {
        let mut previous = 400u32;
        let flags = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
        let read = unsafe {
            SystemParametersInfoW(
                SPI_GETMENUSHOWDELAY,
                0,
                Some(&mut previous as *mut u32 as *mut core::ffi::c_void),
                flags,
            )
        }
        .is_ok();
        // 读不到就别乱改；本来就是 0 也不用改。
        let applied = read && previous > 0;
        if applied {
            unsafe {
                let _ = SystemParametersInfoW(SPI_SETMENUSHOWDELAY, 0, None, flags);
            }
        }
        Self { previous, applied }
    }
}

impl Drop for MenuDelayGuard {
    fn drop(&mut self) {
        if !self.applied {
            return;
        }
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_SETMENUSHOWDELAY,
                self.previous,
                None,
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
    }
}

#[tauri::command]
fn open_context_menu(window: tauri::WebviewWindow) {
    // 不要复用托盘菜单实例：Windows 上一个原生菜单只能属于一个宿主，
    // 托盘菜单与窗口弹出菜单共用同一个 Menu 会导致托盘右键菜单异常。
    let app = window.app_handle().clone();
    let cfg = app.state::<AppState>().config.lock().unwrap().clone();
    // 未激活时右键球不弹菜单，只出「请输入激活码」提示
    if !license::is_licensed(&app.state::<license::LicenseState>()) {
        license::notify_unlicensed(&app);
        return;
    }
    if let Ok((menu, _)) = build_menu(&app, &cfg, true) {
        // popup_menu 在 Windows 上是阻塞调用，退出时菜单已关闭。
        let guard = MenuDelayGuard::instant();
        let _ = window.popup_menu(&menu);
        drop(guard);
        // 原生菜单关闭后重置小球 hover，避免 WebView2 把菜单打开时的
        // :hover 状态保留下来，导致右上角关闭按钮一直显示。
        let _ = window.emit("ball-hover-clear", ());
    }
}

#[tauri::command]
fn notify_blur() {}

// ============== 设置窗口 ==============
// 在 Windows 上，从同步命令中调用 WebviewWindowBuilder::build() 会死锁
// （WebView2 控制器创建是异步的，需要主线程消息泵，而同步命令阻塞了主线程），
// 表现为窗口空白、应用卡死或闪退。因此必须使用 async 命令 + run_on_main_thread。
//
// 标题栏颜色：默认跟随 Windows 系统强调色（本项目可能是青色系），
// 这里用 DWM 属性强制覆盖为中性米白背景 + 深灰文字，与设置页配色一致。
pub(crate) fn set_neutral_titlebar(hwnd: isize) {
    unsafe {
        // COLORREF 格式 0x00BBGGRR
        // 背景 #F7F6FA（页面底色）→ B=FA G=F6 R=F7
        let bg: u32 = 0x00FAF6F7;
        // 文字 #333333
        let fg: u32 = 0x00333333;
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_CAPTION_COLOR,
            &bg as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_TEXT_COLOR,
            &fg as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[tauri::command]
fn settings_fit(app: AppHandle, height: f64) {
    // 前端量出 document.documentElement.scrollHeight 后调这里。
    // 只调高度不动位置：内容比窗口高才长高，永远不会出现竖向滚动条。
    let Some(w) = app.get_webview_window("settings") else {
        return;
    };
    let (_sx, _sy, _sw, sh) = monitor_from_point();
    let max_h = (sh as f64 - 48.0).max(320.0);
    let h = height.clamp(320.0, max_h);
    let _ = w.set_size(tauri::LogicalSize::new(SETTINGS_W, h));
}

#[tauri::command]
async fn open_settings_command(app: AppHandle) {    // 未激活不给进设置：语言已在首次启动时按系统自动判定，用户不需要进来改
    if !license::is_licensed(&app.state::<license::LicenseState>()) {
        license::notify_unlicensed(&app);
        return;
    }
    if let Some(w) = app.get_webview_window("settings") {
        #[cfg(target_os = "windows")]
        if let Ok(h) = w.hwnd() {
            set_neutral_titlebar(h.0 as isize);
        }
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let (sx, sy, sw, sh) = monitor_from_point();
    let x = sx + ((sw as f64 - SETTINGS_W) / 2.0) as i32;
    let y = sy + ((sh as f64 - SETTINGS_H) / 2.0) as i32;
    let app_thread = app.clone();
    let _ = app.run_on_main_thread(move || {
        match tauri::WebviewWindowBuilder::new(
            &app_thread,
            "settings",
            tauri::WebviewUrl::App("settings.html".into()),
        )
        .title("设置")
        .inner_size(SETTINGS_W, SETTINGS_H)
        .resizable(false)
        .position(x as f64, y as f64)
        .visible(true)
        .focused(true)
        .build()
        {
            Ok(win) => {
                #[cfg(target_os = "windows")]
                if let Ok(h) = win.hwnd() {
                    set_neutral_titlebar(h.0 as isize);
                }
                let _ = win.set_focus();
            }
            Err(e) => {
                // 不要 panic（release 配置了 panic=abort，panic 会导致整个应用闪退）
                eprintln!("创建设置窗口失败: {e}");
            }
        }
    });
}

// 关闭设置窗口。WebView2 下原生 window.close() 对非脚本创建的窗口无效，
// 必须由后端关闭，否则点“保存/关闭”后窗口不会消失。
#[tauri::command]
fn close_settings(app: AppHandle) {
    note::stop_hotkey_recording(&app);
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.close();
    }
}

// ============== 授权窗口（激活 / 管理员登录 / 激活码管理） ==============
// 三个视图共用一个 license.html，靠 ?mode= 切换，少建页面也少维护资源。
pub(crate) fn open_license_window(app: AppHandle, mode: &'static str) {
    const LABEL: &str = "license";
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.close();
    }
    let (w, h) = match mode {
        "codes" => (940.0_f64, 640.0_f64),
        _ => (432.0_f64, 300.0_f64),
    };
    let lang = if i18n::is_en() { "en" } else { "zh" };
    let title = match mode {
        "codes" => i18n::t("激活码管理", "Activation codes"),
        "login" => i18n::t("管理员登录", "Admin sign in"),
        _ => i18n::t("激活", "Activate"),
    };
    let (sx, sy, sw, sh) = monitor_from_point();
    let x = sx + ((sw as f64 - w) / 2.0).max(0.0) as i32;
    let y = sy + ((sh as f64 - h) / 2.0).max(0.0) as i32;
    let app_thread = app.clone();
    // 参数不放进 URL query：Windows 上带 ? 的资源路径会解析失败，窗口只会剩一个白页。
    // 改由初始化脚本注入，页面脚本优先读这两个全局变量。
    let init = format!(
        "window.__DPT_LICENSE_MODE__={};window.__DPT_LICENSE_LANG__={};",
        serde_json::to_string(mode).unwrap_or_else(|_| "\"activate\"".to_string()),
        serde_json::to_string(lang).unwrap_or_else(|_| "\"zh\"".to_string()),
    );
    let _ = app.run_on_main_thread(move || {
        match tauri::WebviewWindowBuilder::new(
            &app_thread,
            LABEL,
            tauri::WebviewUrl::App("license.html".into()),
        )
        .title(title)
        .inner_size(w, h)
        .resizable(mode == "codes")
        .position(x as f64, y as f64)
        .visible(true)
        .focused(true)
        .always_on_top(mode != "codes")
        .initialization_script(init)
        .build()
        {
            Ok(win) => {
                #[cfg(target_os = "windows")]
                if let Ok(hwnd) = win.hwnd() {
                    set_neutral_titlebar(hwnd.0 as isize);
                }
                let _ = win.set_focus();
            }
            Err(e) => eprintln!("创建授权窗口失败: {e}"),
        }
    });
}

#[tauri::command]
fn license_open(app: AppHandle) {
    open_license_window(app, "activate");
}

#[tauri::command]
fn license_prompt_take(app: AppHandle) -> Option<String> {
    license::take_pending_prompt(&app)
}

#[tauri::command]
fn close_window(app: AppHandle, label: String) {
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.close();
    }
}

#[tauri::command]
fn license_status(app: AppHandle) -> serde_json::Value {
    let info = license::current(&app.state::<license::LicenseState>());
    serde_json::json!({
        "licensed": info.is_some(),
        "fingerprint": license::fingerprint(),
        "code": info.as_ref().map(|i| i.code.clone()).unwrap_or_default(),
        "licenseId": info.as_ref().map(|i| i.license_id).unwrap_or(0),
        "maxMajor": info.as_ref().map(|i| i.max_major).unwrap_or(0),
        "activatedAt": info.as_ref().map(|i| i.activated_at).unwrap_or(0),
        "admin": license::admin_name(&app),
        "lang": if i18n::is_en() { "en" } else { "zh" },
    })
}

#[tauri::command]
async fn license_activate(app: AppHandle, code: String) -> Result<serde_json::Value, String> {
    let info = license::activate(&app, code).await?;
    // 激活成功：就地放开托盘菜单里被置灰的项，不用重启
    if let Some(items) = app.state::<AppState>().menu_items.lock().unwrap().as_ref() {
        items.set_licensed(true);
    }
    let _ = app.emit("license-changed", ());
    Ok(serde_json::json!({
        "code": info.code,
        "licenseId": info.license_id,
        "maxMajor": info.max_major,
    }))
}

#[tauri::command]
async fn admin_login_cmd(
    app: AppHandle,
    username: String,
    password: String,
) -> Result<String, String> {
    let name = license::admin_login(&app, username, password).await?;
    if ADMIN_LOGIN_THEN_CODES.swap(false, std::sync::atomic::Ordering::SeqCst) {
        open_license_window(app.clone(), "codes");
    }
    Ok(name)
}

#[tauri::command]
fn admin_logout_cmd(app: AppHandle) {
    license::admin_logout(&app);
}

#[tauri::command]
async fn admin_codes(app: AppHandle, q: String, status: String) -> Result<serde_json::Value, String> {
    license::admin_list(&app, q, status).await
}

#[tauri::command]
async fn admin_create_codes(
    app: AppHandle,
    count: u32,
    holder: String,
    dept: String,
    note: String,
    max_major: u32,
) -> Result<serde_json::Value, String> {
    license::admin_create(&app, count, holder, dept, note, max_major).await
}

#[tauri::command]
async fn admin_code_action(app: AppHandle, action: String, id: u64) -> Result<(), String> {
    license::admin_action(&app, action, id).await
}

// ============== 文档工具（悬浮球内联） ==============
// 不再单独建窗口：拖进来的文件只入队，然后让悬浮球弹出对话气泡，
// 由气泡完成「转换 / 压缩 → 开始 → 进度 → 完成」整条交互。

/// 判断拖入的单个路径是不是水印工具支持的图片。
pub(crate) fn is_image_path(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    watermark::IMAGE_EXTS.contains(&ext.as_str())
}

/// 拖放接收器专用入口：图片交给水印气泡，走「打开气泡 + 带路径」的轻量通道。
/// 与文档入口一样，必须等 OLE Drop 回调返回后再驱动前端，避免模态循环卡死。
pub fn stage_and_open_watermark(app: &AppHandle, paths: Vec<String>) {
    diag(&format!(
        "drop staged {} 张图片，通知水印气泡",
        paths.len()
    ));
    let app_handle = app.clone();
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        while crate::drop_target::drop_in_flight() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(100));
        open_watermark_paths(&app_handle, Some(paths));
    });
}

/// 拖放接收器专用入口：入队后通知悬浮球弹出文档气泡。
///
/// 注意：这里**不建窗口**。早先在 `IDropTarget::Drop` 回调里建 WebView2 窗口会
/// 因为拖放模态循环仍在运行而拿不到主线程消息泵，导致整个应用卡死退出。
/// 现在只做入队 + 事件通知，回调和事件循环都能正常返回。
pub fn stage_and_open_docs(app: &AppHandle, paths: Vec<String>) {
    {
        let state = app.state::<docs::DocsState>();
        let mut pending = state.pending.lock().unwrap();
        for p in paths.iter() {
            if !pending.contains(p) {
                pending.push(p.clone());
            }
        }
    }
    diag(&format!("drop staged {} 个文件，通知悬浮球", paths.len()));
    let app_handle = app.clone();
    std::thread::spawn(move || {
        // 等 Drop 回调真正返回（DoDragDrop 的模态循环随之退出）再通知前端，
        // 避免在 OLE 模态循环里同步驱动 webview。直接轮询标记，最多等 2 秒兜底。
        let start = std::time::Instant::now();
        while crate::drop_target::drop_in_flight() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(100));
        open_docs(&app_handle, None);
    });
}

/// 入队 + 让悬浮球把文档气泡弹出来（菜单「文档工具」与拖放共用）。
fn open_docs(app: &AppHandle, paths: Option<Vec<String>>) {
    if let Some(list) = paths {
        let state = app.state::<docs::DocsState>();
        let mut pending = state.pending.lock().unwrap();
        for p in list {
            if !pending.contains(&p) {
                pending.push(p);
            }
        }
    }
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("docs-staged", ());
    }
}

/// 让悬浮球把「人脸比对」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_face(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("face-open", ());
    }
}

/// 让悬浮球把「图片水印去除」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_watermark(app: &AppHandle) {
    open_watermark_paths(app, None);
}

/// 水印气泡统一入口；拖放图片时把路径一起带给前端，打开后直接载入。
fn open_watermark_paths(app: &AppHandle, paths: Option<Vec<String>>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("wm-open", serde_json::json!({ "paths": paths }));
    }
}

/// 让悬浮球把「图片排版」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_album(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("album-open", ());
    }
}

/// 让悬浮球把「证件信息提取」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_idcard(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("idcard-open", ());
    }
}

/// 让悬浮球把「文件查找」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_filesearch(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("fs-open", ());
    }
}

/// 让悬浮球把「屏幕亮度」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_display(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("disp-open", ());
    }
}

// ============== 菜单 ==============
/// 右键菜单里属于「工具」的条目 id。
///
/// 打开过其中任意一项后，左键点悬浮主体会再次打开同一项。以后新增工具类菜单项，
/// 只要把 id 加进这张表、并在 `run_tool_menu_item` 里补一条执行分支，左键行为就自动
/// 生效，不需要再改点击逻辑。
const TOOL_MENU_IDS: &[&str] = &[
    "paste",
    "docs",
    "filefind",
    "face",
    "watermark",
    "album",
    "idcard",
    "junk",
    "large",
    "cdrive",
    "display",
];

fn is_tool_menu_item(id: &str) -> bool {
    TOOL_MENU_IDS.contains(&id)
}

/// 执行一个工具类菜单项；不是工具类返回 false
fn run_tool_menu_item(app: &AppHandle, id: &str) -> bool {
    // 所有工具入口的唯一闸门：未激活一律拦下并提示激活
    if !license::is_licensed(&app.state::<license::LicenseState>()) {
        license::notify_unlicensed(app);
        return true;
    }
    match id {
        "paste" => {
            let _ = app.emit_to("main", "float-activate-input", ());
            true
        }
        "docs" => {
            open_docs(app, None);
            true
        }
        "filefind" => {
            open_filesearch(app);
            true
        }
        "face" => {
            open_face(app);
            true
        }
        "watermark" => {
            open_watermark(app);
            true
        }
        "album" => {
            open_album(app);
            true
        }
        "idcard" => {
            open_idcard(app);
            true
        }
        "display" => {
            open_display(app);
            true
        }
        "junk" | "large" | "cdrive" => {
            let app_owned = app.clone();
            let tab = id.to_string();
            let _ = tauri::async_runtime::spawn(async move {
                let _ = cleanup::cleanup_open(app_owned, Some(tab)).await;
            });
            true
        }
        _ => false,
    }
}

/// 记住这次打开的工具，供左键点主体时复用
fn remember_tool(app: &AppHandle, id: &str) {
    let state = app.state::<AppState>();
    let mut cfg = state.config.lock().unwrap();
    if cfg.last_tool == id {
        return;
    }
    cfg.last_tool = id.to_string();
    save_config(app, &cfg);
}

/// 左键点悬浮主体：打开上次从右键菜单用过的工具。
/// 没有记录（或记录已失效）时返回 false，由前端回落到原本的收起行为。
#[tauri::command]
fn open_last_tool(app: AppHandle) -> bool {
    // 未激活：左键点球也应该直接出「输入激活码」气泡（新装机器还没有 last_tool 记录）
    if !license::is_licensed(&app.state::<license::LicenseState>()) {
        license::notify_unlicensed(&app);
        return true;
    }
    let id = app.state::<AppState>().config.lock().unwrap().last_tool.clone();
    if !is_tool_menu_item(&id) {
        return false;
    }
    run_tool_menu_item(&app, &id)
}

/// 构建右键菜单 / 托盘菜单，并把各项句柄一起返回（句柄用于切语言时就地改文字）。
/// 刻意把配置作为参数传入而不是在这里 `state.config.lock()`：切换语言会从 `config_set`
/// 触发菜单文案刷新，若这里再去取同一把不可重入的 `Mutex`，就会自锁。
fn build_menu(
    app: &AppHandle,
    cfg: &Config,
    with_admin: bool,
) -> tauri::Result<(Menu<tauri::Wry>, MenuHandles)> {
    let licensed = license::is_licensed(&app.state::<license::LicenseState>());
    // 主菜单一：系统工具（磁盘清理三项）
    let junk = MenuItemBuilder::with_id("junk", i18n::t("垃圾清理", "Junk cleanup")).build(app)?;
    let large =
        MenuItemBuilder::with_id("large", i18n::t("大文件清理", "Large files")).build(app)?;
    let cdrive =
        MenuItemBuilder::with_id("cdrive", i18n::t("C 盘专清", "C: drive cleanup")).build(app)?;
    let display =
        MenuItemBuilder::with_id("display", i18n::t("屏幕亮度", "Screen brightness")).build(app)?;
    let system = Submenu::with_items(
        app,
        i18n::t("系统工具", "System tools"),
        true,
        &[&junk, &large, &cdrive, &display],
    )?;
    // 主菜单二：日常工具（文档与图片的日常处理）
    let paste = MenuItemBuilder::with_id("paste", i18n::t("文档复制", "Copy documents")).build(app)?;
    let docs = MenuItemBuilder::with_id("docs", i18n::t("文档工具", "Document tools")).build(app)?;
    let watermark = MenuItemBuilder::with_id(
        "watermark",
        i18n::t("水印去除", "Remove watermark"),
    )
    .build(app)?;
    let note = MenuItemBuilder::with_id(
        "note",
        i18n::t("桌面便签", "Desktop note"),
    )
    .build(app)?;
    let daily = Submenu::with_items(
        app,
        i18n::t("日常工具", "Daily tools"),
        true,
        &[&paste, &docs, &watermark, &note],
    )?;
    // 主菜单三：业务工具（业务场景的人脸比对、图片排版、证件提取）
    let face = MenuItemBuilder::with_id("face", i18n::t("人脸比对", "Face matching")).build(app)?;
    let album = MenuItemBuilder::with_id(
        "album",
        i18n::t("图片排版", "Image Layout"),
    )
    .build(app)?;
    let idcard = MenuItemBuilder::with_id(
        "idcard",
        i18n::t("证件信息提取", "Extract card info"),
    )
    .build(app)?;
    let business = Submenu::with_items(
        app,
        i18n::t("业务工具", "Business tools"),
        true,
        &[&face, &album, &idcard],
    )?;
    // 末尾：临时文件夹与程序设置
    let open = MenuItemBuilder::with_id("open", i18n::t("打开临时文件夹", "Open temp folder")).build(app)?;
    let clean =
        MenuItemBuilder::with_id("clean", i18n::t("清理临时文件夹", "Clean temp folder")).build(app)?;
    let autostart = CheckMenuItemBuilder::with_id("autostart", i18n::t("开机自启动", "Launch at login"))
        .checked(cfg.auto_start)
        .build(app)?;
    let settings = MenuItemBuilder::with_id("settings", i18n::t("设置", "Settings")).build(app)?;
    let quit = MenuItemBuilder::with_id("quit", i18n::t("退出", "Quit")).build(app)?;

    // 管理员入口只在「右键悬浮球」的菜单里出现：托盘菜单在 Windows 上无法运行时重建，
    // 而管理员登录状态会变（登录/退出），放托盘里会一直显示旧文案。
    let admin_logged = with_admin.then(|| license::admin_name(app)).flatten();
    let (admin_login, admin_codes) = if with_admin {
        let label = if admin_logged.is_some() {
            i18n::t("退出登录", "Sign out")
        } else {
            i18n::t("管理员登录", "Admin sign in")
        };
        let login = MenuItemBuilder::with_id("adminlogin", label).build(app)?;
        // 右键菜单每次弹出都会重建，所以这里按「当前是否已登录」直接决定挂不挂这一项
        let codes = if admin_logged.is_some() {
            Some(
                MenuItemBuilder::with_id("admincodes", i18n::t("激活码管理", "Activation codes"))
                    .build(app)?,
            )
        } else {
            None
        };
        (Some(login), codes)
    } else {
        (None, None)
    };

    let mut tail: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
        vec![&open, &clean, &autostart];
    if let Some(login) = &admin_login {
        tail.push(login);
    }
    if let Some(codes) = &admin_codes {
        tail.push(codes);
    }
    tail.push(&settings);
    tail.push(&quit);

    // 未激活：菜单里只有「退出」——其它项照常建出来（句柄留给激活后启用），
    // 但不挂进菜单，所以用户右键根本看不到那些工具项，而不是看到一片灰。
    let menu = if licensed {
        MenuBuilder::new(app)
            .items(&[&system, &daily, &business])
            .separator()
            .items(&tail)
            .build()?
    } else {
        MenuBuilder::new(app).items(&[&quit]).build()?
    };

    let handles = MenuHandles {
        paste,
        docs,
        face,
        watermark,
        album,
        idcard,
        note,
        system,
        daily,
        business,
        junk,
        large,
        cdrive,
        display,
        open,
        clean,
        autostart,
        settings,
        admin_login,
        admin_codes,
        quit,
    };
    Ok((menu, handles))
}

fn handle_menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let id = event.id().as_ref().to_string();
    // 工具类条目：先记下它是「上次用过的工具」，再按同一份实现执行
    if is_tool_menu_item(&id) {
        remember_tool(app, &id);
        run_tool_menu_item(app, &id);
        return;
    }
    match id.as_str() {
        "adminlogin" => {
            if license::admin_name(app).is_some() {
                license::admin_logout(app);
                let _ = app.emit_to("main", "float-toast", i18n::t("已退出管理员登录", "Signed out"));
            } else if license::is_licensed(&app.state::<license::LicenseState>()) {
                // 不再开授权窗口：直接在悬浮球边弹气泡输入账号密码，样式与其它气泡一致
                license::prompt_admin_login(app);
            } else {
                license::notify_unlicensed(app);
            }
        }
        "admincodes" => {
            if license::admin_name(app).is_some() {
                open_license_window(app.clone(), "codes");
            } else if license::is_licensed(&app.state::<license::LicenseState>()) {
                // 未登录时先弹气泡登录，登录成功由后端自动打开激活码管理窗口
                ADMIN_LOGIN_THEN_CODES.store(true, std::sync::atomic::Ordering::SeqCst);
                license::prompt_admin_login(app);
            } else {
                license::notify_unlicensed(app);
            }
        }
        "note" => {
            if !license::is_licensed(&app.state::<license::LicenseState>()) {
                license::notify_unlicensed(app);
                return;
            }
            let app_owned = app.to_owned();
            let _ = tauri::async_runtime::spawn(async move {
                note::enter_snip(&app_owned);
            });
        }
        "settings" => {
            let app_owned = app.to_owned();
            let _ = tauri::async_runtime::spawn(async move {
                open_settings_command(app_owned).await;
            });
        }
        "open" => {
            let cfg = app.state::<AppState>().config.lock().unwrap().clone();
            let _ = ensure_temp_dir(&cfg);
            let _ = std::process::Command::new("explorer").arg(&cfg.temp_dir).spawn();
        }
        "clean" => {
            let cfg = app.state::<AppState>().config.lock().unwrap().clone();
            let result = (|| -> std::io::Result<()> {
                if std::path::Path::new(&cfg.temp_dir).exists() {
                    std::fs::remove_dir_all(&cfg.temp_dir)?;
                }
                std::fs::create_dir_all(&cfg.temp_dir)
            })();
            match result {
                Ok(_) => {
                    let _ = app.emit_to("main", "float-toast", i18n::t("临时文件夹已清理", "Temp folder cleaned"));
                }
                Err(e) => {
                    let _ = app.emit_to(
                        "main",
                        "float-toast",
                        format!("{}{}", i18n::t("清理失败: ", "Clean failed: "), e),
                    );
                }
            }
        }
        "autostart" => {
            let state = app.state::<AppState>();
            let mut cfg = state.config.lock().unwrap();
            cfg.auto_start = !cfg.auto_start;
            let val = cfg.auto_start;
            save_config(app, &cfg);
            drop(cfg);
            if val {
                let _ = app.autolaunch().enable();
            } else {
                let _ = app.autolaunch().disable();
            }
        }
        "quit" => app.exit(0),
        _ => {}
    }
}

// ============== 下载 ==============
fn filename_from_response(resp: &reqwest::Response, parsed: &url::Url) -> String {
    let mut name = String::new();
    if let Some(cd) = resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(part) = cd.split(';').find(|s| s.trim_start().starts_with("filename")) {
            let mut v = part
                .splitn(2, '=')
                .nth(1)
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .to_string();
            if let Some(idx) = v.find("''") {
                v = v[idx + 2..].to_string();
            }
            name = percent_decode_str(&v)
                .decode_utf8_lossy()
                .into_owned();
        }
    }
    if name.is_empty() {
        if let Some(seg) = parsed
            .path_segments()
            .and_then(|mut s| s.next_back())
            .map(|s| s.to_string())
        {
            name = percent_decode_str(&seg)
                .decode_utf8_lossy()
                .into_owned();
        }
    }
    if name.is_empty() {
        name = "download".to_string();
    }
    let cleaned: String = name
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        "download".to_string()
    } else {
        cleaned
    }
}

fn copy_file_to_clipboard(path: &std::path::Path) -> bool {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let abs_str = abs.to_string_lossy().into_owned();
    match clipboard_rs::ClipboardContext::new() {
        Ok(ctx) => {
            if ctx.set_files(vec![abs_str.clone()]).is_ok() {
                true
            } else {
                ctx.set_text(abs_str).is_ok()
            }
        }
        Err(_) => false,
    }
}

#[derive(Serialize, Clone)]
struct ClipboardPayload {
    /// 文件路径列表。截图/图片会先落盘成临时 PNG，再作为文件路径返回。
    files: Vec<String>,
    /// files / image / empty，仅用于前端区分提示。
    kind: String,
}

/// 读取剪贴板中的文件或图片。优先使用资源管理器复制出来的文件列表；
/// 没有文件列表时再读图片并落成临时 PNG，避免三个工具各自维护一套图片解码逻辑。
fn clipboard_read_blocking() -> Result<ClipboardPayload, String> {
    let ctx = ClipboardContext::new().map_err(|e| format!("打开剪贴板失败: {}", e))?;

    if let Ok(files) = ctx.get_files() {
        let existing: Vec<String> = files
            .into_iter()
            .filter(|p| std::path::Path::new(p).is_file())
            .collect();
        if !existing.is_empty() {
            return Ok(ClipboardPayload {
                files: existing,
                kind: "files".to_string(),
            });
        }
    }

    let img = match ctx.get_image() {
        Ok(img) => img,
        Err(_) => {
            return Ok(ClipboardPayload {
                files: Vec::new(),
                kind: "empty".to_string(),
            });
        }
    };
    let dir = std::env::temp_dir().join("desktop-pet-tool-paste");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败: {}", e))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut path = dir.join(format!("paste-{}.png", stamp));
    let mut seq = 1;
    while path.exists() {
        path = dir.join(format!("paste-{}-{}.png", stamp, seq));
        seq += 1;
    }
    let path_str = path.to_string_lossy().into_owned();
    img.save_to_path(&path_str)
        .map_err(|e| format!("保存剪贴板图片失败: {}", e))?;

    Ok(ClipboardPayload {
        files: vec![path_str],
        kind: "image".to_string(),
    })
}

/// 气泡内 Ctrl+V：读取剪贴板文件/图片，由前端按当前打开的工具分流。
#[tauri::command]
async fn clipboard_read() -> Result<ClipboardPayload, String> {
    tauri::async_runtime::spawn_blocking(clipboard_read_blocking)
        .await
        .map_err(|e| format!("读取剪贴板任务失败: {}", e))?
}

#[tauri::command]
async fn download_start(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
) -> Result<DownloadResult, String> {
    let parsed = url::Url::parse(&url).map_err(|_| "链接格式不正确".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("仅支持 http/https 链接".to_string());
    }
    let cfg = state.config.lock().unwrap().clone();
    ensure_temp_dir(&cfg).map_err(|e| format!("无法创建临时目录: {}", e))?;

    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 desktop-pet-tool/1.0")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("初始化下载失败: {}", e))?;

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("下载失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("下载失败，HTTP {}", resp.status().as_u16()));
    }

    let filename = filename_from_response(&resp, &parsed);
    let dest = std::path::Path::new(&cfg.temp_dir).join(&filename);
    let total = resp.content_length().unwrap_or(0);

    let mut stream = resp.bytes_stream();
    let mut out = std::fs::File::create(&dest).map_err(|e| format!("创建文件失败: {}", e))?;
    let mut received: u64 = 0;
    let mut last_report = std::time::Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("下载中断: {}", e))?;
        received += chunk.len() as u64;
        out.write_all(&chunk)
            .map_err(|e| format!("写入失败: {}", e))?;
        if last_report.elapsed().as_millis() >= 100 {
            last_report = std::time::Instant::now();
            let _ = app.emit_to(
                "main",
                "download-progress",
                serde_json::json!({
                    "received": received,
                    "total": total,
                    "filename": filename
                }),
            );
        }
    }
    let copied = copy_file_to_clipboard(&dest);
    Ok(DownloadResult {
        ok: true,
        file_path: dest.to_string_lossy().into_owned(),
        filename,
        size: received,
        copied_to_clipboard: copied,
    })
}

// ============== 入口 ==============
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 单实例：资源管理器右键「文件粉碎」在多选时会对每个选中项各拉起一次进程，
    // 后启动的实例只把路径转交给已在运行的主实例，然后自己退出，避免桌面堆出多个悬浮球。
    // --fetch-pdf-deps（安装期预下载）与 --elevated（以管理员重启）必须是独立进程。
    let args: Vec<String> = std::env::args().collect();

    // 命令行自检（不建窗口、不进托盘）：部署后可以一键验证激活链路
    //   dpt.exe --license-fingerprint
    //   dpt.exe --license-activate <激活码> [服务地址]
    //   dpt.exe --license-checkin [服务地址]   （手动跑一次每日复核）
    if args.iter().any(|a| a == "--license-fingerprint") {
        println!("{}", license::fingerprint());
        std::process::exit(0);
    }
    if let Some(pos) = args.iter().position(|a| a == "--license-checkin") {
        let base = args
            .get(pos + 1)
            .cloned()
            .unwrap_or_else(|| license::DEFAULT_API_BASE.to_string());
        match tauri::async_runtime::block_on(license::checkin_at(&base)) {
            Ok(license::CheckResult::Valid) => {
                println!("OK 复核通过");
                std::process::exit(0);
            }
            Ok(license::CheckResult::Invalid(reason)) => {
                eprintln!("INVALID {}", reason);
                std::process::exit(3);
            }
            Err(e) => {
                eprintln!("FAIL {}", e);
                std::process::exit(2);
            }
        }
    }
    if let Some(pos) = args.iter().position(|a| a == "--license-activate") {
        let code = args.get(pos + 1).cloned().unwrap_or_default();
        let base = args
            .get(pos + 2)
            .cloned()
            .unwrap_or_else(|| license::DEFAULT_API_BASE.to_string());
        match tauri::async_runtime::block_on(license::activate_at(&base, &code)) {
            Ok(info) => {
                println!(
                    "OK licenseId={} code={} maxMajor={} fp={}",
                    info.license_id,
                    info.code,
                    info.max_major,
                    info.fp
                );
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("FAIL {}", e);
                std::process::exit(2);
            }
        }
    }

    let standalone = args
        .iter()
        .any(|a| a == "--fetch-pdf-deps" || a == "--elevated");
    if !standalone && !single::claim_primary() {
        let paths = shred::paths_from_args();
        if paths.is_empty() {
            // 没有粉碎路径：多半是用户又点了一次图标，让已在运行的实例把球叫到前台
            single::forward_activate();
        } else {
            single::forward_shred(&paths);
        }
        std::process::exit(0);
    }

    tauri::Builder::default()
        .register_uri_scheme_protocol("snipimage", |ctx, _request| note::frame_response(ctx.app_handle()))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            config: Mutex::new(Config::default()),
            dragging: AtomicBool::new(false),
            visible_width: AtomicI32::new(112),
            visible_height: AtomicI32::new(112),
            last_region_req: Mutex::new(None),
            drag_origin: Mutex::new(None),
            menu: Mutex::new(None),
            menu_items: Mutex::new(None),
            tray: Mutex::new(None),
        })
        .manage(docs::DocsState::default())
        .manage(license::LicenseState::default())
        .manage(face::FaceState::default())
        .manage(watermark::WatermarkState::default())
        .manage(album::AlbumState::default())
        .manage(idcard::IdCardState::default())
        .manage(note::NoteState::default())
        .manage(cleanup::CleanupState::default())
        .manage(filesearch::SearchState::default())
        .manage(shred::ShredState::default())
        .setup(|app| {
            // 安装期预下载：NSIS 钩子以 --fetch-pdf-deps 拉起本程序，只拉取外置依赖后退出，
            // 不建窗口/托盘。退出码 0 = 就绪；非 0 = 失败，安装器跳过、首启再补下载。
            if std::env::args().any(|a| a == "--fetch-pdf-deps") {
                let code = match docs::sidecar_deps::ensure(app.handle()) {
                    Ok(_) => 0,
                    Err(e) => {
                        eprintln!("pdf deps fetch failed: {}", e);
                        1
                    }
                };
                std::process::exit(code);
            }

            let cfg = load_config(app.handle());
            // 主进程侧文案（菜单/托盘/对话框）跟随配置里的语言
            i18n::set_from_code(&cfg.lang);
            {
                let state = app.state::<AppState>();
                *state.config.lock().unwrap() = cfg.clone();
            }
            let _ = ensure_temp_dir(&cfg);
            if cfg.auto_start {
                let _ = app.autolaunch().enable();
            }

            // 文件粉碎：注册资源管理器右键菜单（每次启动都对一遍 exe 路径与文案），
            // 同时启动命名管道服务，接住其它实例转交过来的粉碎请求。
            shred::ensure_shell_menu();
            single::start_server(app.handle().clone());
            // 本次是被右键菜单 / 其它实例直接以 --shred 拉起的：先把路径入队，
            // 前端脚本加载完会主动来取（见 renderer.js 启动段）。
            let initial_shred = shred::paths_from_args();
            if !initial_shred.is_empty() {
                let state = app.state::<shred::ShredState>();
                *state.pending.lock().unwrap() = initial_shred;
            }

            let (menu, menu_items) = build_menu(app.handle(), &cfg, true)?;
            let licensed_at_start = license::is_licensed(&app.state::<license::LicenseState>());
            {
                let state = app.state::<AppState>();
                *state.menu.lock().unwrap() = Some(menu.clone());
                *state.menu_items.lock().unwrap() = Some(menu_items);
            }

            // 托盘
            let tray_icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png")).ok();
            // 托盘菜单一旦挂上就不能在运行时替换（Windows 上 tray.set_menu() 会卡死界面），
            // 所以干脆一律不挂静态菜单：右键时按当前状态现建一份弹出。
            // 未激活只含「退出」，激活后是完整菜单，管理员登录/退出也会立刻反映到文案与条目上。
            let tray_has_static_menu = false;
            let mut tray_builder = TrayIconBuilder::new()
                .icon(tray_icon.unwrap())
                .tooltip("dpt")
                .show_menu_on_left_click(false)
                .on_tray_icon_event(move |tray, event| {
                    // 左键抬起时恢复主窗口；右键由下面分支处理弹出菜单
                    match event {
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } => {
                            if let Some(w) = tray.app_handle().get_webview_window("main") {
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        }
                        TrayIconEvent::Click {
                            button: MouseButton::Right,
                            button_state: MouseButtonState::Up,
                            ..
                        } if !tray_has_static_menu => {
                            let app = tray.app_handle().clone();
                            let cfg = app.state::<AppState>().config.lock().unwrap().clone();
                            // with_admin = true：托盘里也要能看到「管理员登录 / 激活码管理」
                            if let Ok((menu, _)) = build_menu(&app, &cfg, true) {
                                if let Some(w) = app.get_webview_window("main") {
                                    // 主窗口被收进托盘（隐藏）时先亮出来，
                                    // 否则 popup_menu 没有宿主窗口，菜单弹不出来
                                    if !w.is_visible().unwrap_or(true) {
                                        let _ = w.show();
                                    }
                                    if w.popup_menu(&menu).is_err() {
                                        let _ = w.show();
                                        let _ = w.set_focus();
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                });
            if tray_has_static_menu {
                tray_builder = tray_builder.menu(&menu);
            }
            let tray = tray_builder.build(app)?;
            {
                let state = app.state::<AppState>();
                *state.tray.lock().unwrap() = Some(tray.clone());
                // 未激活时右键球不弹菜单，托盘里的「退出」是唯一出口，所以强制显示托盘图标，
                // 否则关掉「最小化到托盘」的用户根本没地方退出。
                let _ = tray.set_visible(cfg.close_to_tray || !licensed_at_start);
            }

            // 主窗口初始位置：右下角偏上
            let main = app.get_webview_window("main").unwrap();
            let (sw, sh) = primary_work_area();
            // 保持悬浮球原来的屏幕位置：窗口右下角固定落在「屏宽-48 / 任务栏上沿-108」，
            // 窗口变大（文档气泡需要更高更宽的可视区域）时只向左上扩展。
            let scale = main.scale_factor().unwrap_or(1.0);
            let win_w = (MAIN_W * scale).round() as i32;
            let win_h = (MAIN_H * scale).round() as i32;
            let margin_r = (48.0 * scale).round() as i32;
            let margin_b = (108.0 * scale).round() as i32;
            let _ = main.set_position(tauri::PhysicalPosition::new(
                sw - margin_r - win_w,
                sh - margin_b - win_h,
            ));
            // 初始按 devicePixelRatio 未知的保守值裁剪；页面加载后前端会调用
            // window_fit 校正窗口物理尺寸，并按上报的 innerWidth 重算这里。
            apply_visible_region(&main, 112.0, 112.0, None);
            let _ = main.show();
            // 窗口显示之后再接管拖放：此时 WebView2 的子窗口都已建出，
            // 能把主窗口和它们的 IDropTarget 一起换成自己的实现（原因见 drop_target.rs 顶部注释）。
            if let Ok(h) = main.hwnd() {
                drop_target::install(
                    AppHandle::clone(app.handle()),
                    HWND(h.0 as *mut _),
                );
            }
            // 注册在 App 级别：既能收到托盘菜单事件，也能收到窗口弹出菜单事件
            // （窗口级 on_menu_event 只处理该窗口自身的菜单，收不到托盘菜单的点击）。
            app.on_menu_event(|app_handle, event| handle_menu_event(app_handle, event));

            let _ = note::warmup(app.handle());
            display::apply_saved(app.handle());
            start_global_tracking(app.handle().clone());
            // 授权每日复核：本地 0 点 + 启动补检，发现码被作废/解绑就回到未激活
            license::start_watch(app.handle().clone());

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            download_start,
            config_get,
            config_set,
            config_pick_temp_dir,
            window_resize,
            window_fit,
            drag_start,
            drag_end,
            request_close,
            open_context_menu,
            open_last_tool,
            notify_blur,
            open_settings_command,
            close_settings,
            settings_fit,
            license_open,
            close_window,
            license_status,
            license_prompt_take,
            license_activate,
            admin_login_cmd,
            admin_logout_cmd,
            admin_codes,
            admin_create_codes,
            admin_code_action,
            clipboard_read,
            docs::docs_pick_files,
            docs::docs_stage,
            docs::docs_take_pending,
            docs::docs_inspect,
            docs::docs_start,
            docs::docs_cancel,
            docs::docs_open_outdir,
            face::face_pick_group,
            face::face_inspect,
            face::face_status,
            face::face_start,
            face::face_cancel,
            face::face_open_outdir,
            watermark::wm_pick,
            watermark::wm_thumbnail,
            watermark::wm_inspect,
            watermark::wm_status,
            watermark::wm_start,
            watermark::wm_cancel,
            watermark::wm_open_outdir,
            album::album_pick,
            album::album_inspect,
            album::album_start,
            album::album_cancel,
            album::album_open_outdir,
            idcard::id_pick,
            idcard::id_inspect,
            idcard::id_status,
            idcard::id_start,
            idcard::id_cancel,
            idcard::id_open_outdir,
            note::note_set_hotkey_recording,
            note::note_get_snip,
            note::note_snip_ready,
            note::note_window_ready,
            note::note_confirm,
            note::note_cancel,
            note::note_get_note,
            note::note_close,
    note::note_resize,
            filesearch::fs_targets,
            filesearch::fs_pick_folder,
            filesearch::fs_search,
            filesearch::fs_cancel,
            filesearch::fs_reveal,
            filesearch::fs_open,
            cleanup::cleanup_open,
            cleanup::cleanup_tab_get,
            cleanup::cleanup_cancel,
            cleanup::cleanup_disks,
            cleanup::cleanup_admin,
            cleanup::cleanup_reveal,
            cleanup::cleanup_elevate,
            cleanup::cleanup_state_clear,
            cleanup::junk_scan,
            cleanup::junk_clean,
            cleanup::large_scan,
            cleanup::large_delete,
            cleanup::cdrive_analyze,
            cleanup::cdrive_system,
            cleanup::cdrive_component_size,
            cleanup::cdrive_action,
            cleanup::cache_scan,
            cleanup::cache_clean,
            cleanup::apps_list,
            cleanup::apps_sizes,
            cleanup::apps_migrate,
            cleanup::apps_uninstall,
            shred::shred_take_pending,
            shred::shred_inspect,
            shred::shred_start,
            shred::shred_cancel,
            display::display_screens,
            display::display_apply,
            display::display_reset
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
