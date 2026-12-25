#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clipboard_rs::common::RustImage;
use clipboard_rs::{Clipboard, ClipboardContext};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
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
    CombineRgn, CreateEllipticRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject,
    GetMonitorInfoW, HGDIOBJ, MonitorFromPoint, SetWindowRgn, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    RGN_OR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SystemParametersInfoW, SYSTEM_METRICS_INDEX,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SPI_GETMENUSHOWDELAY, SPI_SETMENUSHOWDELAY,
};

const DRAG_DEAD_ZONE: i32 = 6;
const POLL_MS: u64 = 33;
const SETTINGS_W: f64 = 540.0;
/// 只是建窗口时的首帧 / 兜底高度。真实高度由 settings.html 量 scrollHeight 后
/// 通过 settings_fit 反推（540 宽下实测约 900px：四张卡片 + 页头 + 底部操作条）。
/// 窗口在量完之前不显示，所以这个值偏大偏小都不影响观感，别拿它当最终尺寸。
const SETTINGS_H: f64 = 900.0;
/// 用户是否已经请求打开设置窗口（含右键菜单 / 托盘）。
/// 预创建、隐藏复用的窗口在页面加载完调 settings_fit 时不能自己显示出来，
/// 只有置位了这个标记才在尺寸落定后 show，避免启动时偷偷弹窗。
static SETTINGS_SHOW_PENDING: AtomicBool = AtomicBool::new(false);
/// 设置页是否已经完成首次量高（settings_fit 至少回调过一次）。
/// 预创建窗口刚建好、页面还在加载时如果用户就点了设置，要等首次量高完再显示，
/// 避免先按占位高度弹出来再被拉成最终高度。
static SETTINGS_FIT_READY: AtomicBool = AtomicBool::new(false);
/// 主窗口逻辑尺寸。窗口本身透明且用 SetWindowRgn 裁出可见区域，
/// 尺寸给足是为了让文档气泡（列表 / 按钮 / 结果）有足够的可视空间。
const MAIN_W: f64 = 500.0;
const MAIN_H: f64 = 620.0;

mod album;
mod idcard;
mod idphoto;
mod license;
mod note;
mod cleanup;
mod display;
mod docs;
mod docdate;
mod doubao;
mod chat;
mod drop_target;
mod extract;
mod face;
mod filesearch;
mod i18n;
mod paths;
mod proc;
mod railway;
mod reveal;
mod roomlist;
mod shred;
mod update;
mod single;
mod todo;
mod translate;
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
    /// 屏幕截图（原「桌面便签」）全局快捷键，形如 ["Ctrl","Shift","K"]；空数组表示未设置。
    #[serde(default)]
    note_hotkey: Vec<String>,
    /// 今日待办是否悬浮在桌面上（右上角毛玻璃窗）。改它由 todo 模块负责落盘。
    #[serde(default)]
    todo_float: bool,
    /// 每天唤醒悬浮球提醒待办的时间点，形如 "09:30"；空串 = 不提醒。
    #[serde(default = "default_remind_at")]
    todo_remind_at: String,
    /// 每日待办唤醒开关，默认开。
    #[serde(default = "default_remind_on")]
    todo_remind_on: bool,
    /// 屏幕亮度 / 色温：按显示器设备名记住上次的设定，启动时补回。
    #[serde(default)]
    screen_levels: Vec<display::ScreenLevel>,
    /// 激活服务地址；留空用 license 模块里的默认值。
    #[serde(default)]
    api_base: String,
    /// 悬浮球体色，形如 "#F3F0EA"；旧配置没有时用默认米白。
    #[serde(default = "default_ball_color")]
    ball_color: String,
    /// 悬浮球眼睛颜色，形如 "#1A1A1A"；空串 = 自动（按体色明暗配深/浅）。
    #[serde(default)]
    ball_eye_color: String,
    /// 悬浮球直径（CSS px），56~200；旧配置没有时用 64。
    #[serde(default = "default_ball_size")]
    ball_size: u32,
    /// 桌面主体样式："ball"（悬浮球，默认）| "pet"（动态宠物）。
    #[serde(default = "default_pet_style")]
    pet_style: String,
    /// 选中的宠物 id："lihua"（默认，狸花猫）| "bichon" | "jianzhou" | "cowcat" | "orangecat" | "ragdoll" | "bluecat" | "goldcat" | "golden" | "calico" | "corgi" | "silvercat"。
    #[serde(default = "default_pet_id")]
    pet_id: String,
    /// 上次检查更新的 Unix 时间戳（秒），0 = 从未检查过。只用于「启动补查」判断。
    #[serde(default)]
    last_update_check: i64,
    /// 点了更新、等重启自检的版本号；空串表示没有待确认的安装。
    #[serde(default)]
    pending_update_version: String,
}

fn default_ball_color() -> String {
    "#F3F0EA".to_string()
}

fn default_ball_size() -> u32 {
    64
}

fn default_pet_style() -> String {
    "ball".to_string()
}

fn default_pet_id() -> String {
    "lihua".to_string()
}

fn default_lang() -> String {
    "zh".to_string()
}

/// 默认每天 17:30 提醒一次待办
fn default_remind_at() -> String {
    "17:30".to_string()
}

fn default_remind_on() -> bool {
    true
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
            todo_float: false,
            todo_remind_at: default_remind_at(),
            todo_remind_on: true,
            screen_levels: Vec::new(),
            api_base: String::new(),
            ball_color: default_ball_color(),
            ball_eye_color: String::new(),
            ball_size: default_ball_size(),
            pet_style: default_pet_style(),
            pet_id: default_pet_id(),
            last_update_check: 0,
            pending_update_version: String::new(),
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

/// 前端上报的一块「真正有内容」的区域（CSS 像素，相对视口左上角）。
///
/// 窗口本身是个 500×620 的透明矩形，但球是圆的、气泡四周是留白。
/// 主窗口直接按这些形状裁出可见区域（SetWindowRgn）：形状之外既不画、
/// 也不接收鼠标，点击会落到底下的程序上 —— 球多大就只挡多大。
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HitShape {
    /// "rect" | "ellipse"
    #[serde(default)]
    kind: String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    /// rect 的圆角半径（气泡、菜单都是圆角面板）
    #[serde(default)]
    r: f64,
}

fn hit_shape_contains(s: &HitShape, x: f64, y: f64) -> bool {
    if x < s.x || y < s.y || x > s.x + s.w || y > s.y + s.h {
        return false;
    }
    if s.kind == "ellipse" {
        let rx = s.w / 2.0;
        let ry = s.h / 2.0;
        if rx <= 0.0 || ry <= 0.0 {
            return false;
        }
        let dx = (x - (s.x + rx)) / rx;
        let dy = (y - (s.y + ry)) / ry;
        return dx * dx + dy * dy <= 1.0;
    }
    // 圆角矩形：四个角按内切圆判，角外的那点像素属于「透明留白」
    let r = s.r.min(s.w / 2.0).min(s.h / 2.0);
    if r <= 0.0 {
        return true;
    }
    let cx = x.clamp(s.x + r, s.x + s.w - r);
    let cy = y.clamp(s.y + r, s.y + s.h - r);
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= r * r
}

/// 光标是否落在可见区域里（用于「点到球/气泡外面就收起气泡」）。
/// 还没上报形状时按「整窗可点」处理，避免启动瞬间点不动。
fn cursor_inside_hit(state: &AppState, mx: i32, my: i32, wx: i32, wy: i32, ww: i32) -> bool {
    let guard = state.hit_shapes.lock().unwrap();
    let (shapes, css_w) = (&guard.0, guard.1);
    if shapes.is_empty() {
        return true;
    }
    let scale = if css_w >= 1.0 && ww > 0 {
        ww as f64 / css_w
    } else {
        1.0
    };
    let lx = (mx - wx) as f64 / scale;
    let ly = (my - wy) as f64 / scale;
    shapes.iter().any(|s| hit_shape_contains(s, lx, ly))
}

struct AppState {
    config: Mutex<Config>,
    dragging: AtomicBool,
    /// 前端上报的可见形状 + 上报时的 CSS 视口宽（用于把物理像素换算回 CSS）。
    hit_shapes: Mutex<(Vec<HitShape>, f64)>,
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
    translate: MenuItem<tauri::Wry>,
    filefind: MenuItem<tauri::Wry>,
    face: MenuItem<tauri::Wry>,
    watermark: MenuItem<tauri::Wry>,
    album: MenuItem<tauri::Wry>,
    idcard: MenuItem<tauri::Wry>,
    idphoto: MenuItem<tauri::Wry>,
    extract: MenuItem<tauri::Wry>,
    rail: MenuItem<tauri::Wry>,
    room: MenuItem<tauri::Wry>,
    datefix: MenuItem<tauri::Wry>,
    note: MenuItem<tauri::Wry>,
    todo: MenuItem<tauri::Wry>,
    system: Submenu<tauri::Wry>,
    daily: Submenu<tauri::Wry>,
    business: Submenu<tauri::Wry>,
    junk: MenuItem<tauri::Wry>,
    large: MenuItem<tauri::Wry>,
    cdrive: MenuItem<tauri::Wry>,
    startup: MenuItem<tauri::Wry>,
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
        let _ = self.translate.set_text(i18n::t("翻译", "Translate"));
        let _ = self.filefind.set_text(i18n::t("文件查找", "File search"));
        let _ = self.face.set_text(i18n::t("人脸比对", "Face matching"));
        let _ = self.watermark.set_text(i18n::t("水印去除", "Remove watermark"));
        let _ = self.album.set_text(i18n::t("图片排版", "Image Layout"));
        let _ = self.idcard.set_text(i18n::t("证件信息提取", "Extract card info"));
        let _ = self
            .idphoto
            .set_text(i18n::t("寸照压缩转换", "Photos: compress & convert"));
        let _ = self
            .extract
            .set_text(i18n::t("文件提取", "Extract files"));
        let _ = self
            .rail
            .set_text(i18n::t("铁路订车单信息提取", "Extract railway tickets"));
        let _ = self
            .room
            .set_text(i18n::t("台湾分房表信息提取", "Taiwan rooming list"));
        let _ = self
            .datefix
            .set_text(i18n::t("文档日期格式调整", "Adjust document dates"));
        let _ = self.note.set_text(i18n::t("屏幕截图", "Screenshot"));
        let _ = self.todo.set_text(i18n::t("今日待办", "Today's todos"));
        let _ = self.system.set_text(i18n::t("系统工具", "System tools"));
        let _ = self.daily.set_text(i18n::t("日常工具", "Daily tools"));
        let _ = self.business.set_text(i18n::t("业务工具", "Business tools"));
        let _ = self.junk.set_text(i18n::t("垃圾清理", "Junk cleanup"));
        let _ = self.large.set_text(i18n::t("大文件清理", "Large files"));
        let _ = self.cdrive.set_text(i18n::t("C 盘专清", "C: drive cleanup"));
        let _ = self
            .startup
            .set_text(i18n::t("启动项管理", "Startup items"));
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
            &self.paste, &self.docs, &self.translate, &self.filefind, &self.watermark, &self.note, &self.todo, &self.face, &self.album,
            &self.idcard, &self.idphoto, &self.extract, &self.rail, &self.datefix, &self.junk, &self.large, &self.cdrive, &self.startup,
            &self.display, &self.open, &self.clean, &self.settings,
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
        if let Ok(mut c) = serde_json::from_str::<Config>(&s) {
            // 狸花猫素材目录已从 cat 改名为 lihua，旧配置自动迁移一次
            if c.pet_id == "cat" {
                c.pet_id = "lihua".to_string();
                save_config(app, &c);
            }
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
            let ww = match &win {
                Some(w) => match w.outer_size() {
                    Ok(s) => s.width as i32,
                    Err(_) => 0,
                },
                None => 0,
            };

            // 左键按下沿检测（VK_LBUTTON = 0x01，返回值 MSB 置位表示按下）。
            // 按下点不在球/气泡里时，通知前端收起气泡（点击空白处消失）。
            let down = unsafe { GetAsyncKeyState(0x01) } < 0;
            // 窗口只保留了这些形状（见 apply_region_from_shapes），形状外的点击本来
            // 就到不了我们；这里仍按形状判一次，处理「刚好在形状边界外一像素」这类情况。
            // 拖动时球一直跟着光标，按「可点」处理，免得手快时把气泡收掉。
            let in_shape = state.dragging.load(Ordering::SeqCst)
                || cursor_inside_hit(&state, mx, my, wx, wy, ww);
            if down && !was_down && !in_shape {
                let _ = app.emit_to("main", "mouse-outside-click", ());
            }
            was_down = down;

            // 屏幕截图全局快捷键：按下沿进入截屏
            let hotkey = state.config.lock().unwrap().note_hotkey.clone();
            let combo = note::hotkey_active(&hotkey);
            let snip_open = app.get_webview_window("snip")
                .is_some_and(|window| window.is_visible().unwrap_or(false));
            if note::hotkey_trigger(combo, prev_combo, snip_open, note::hotkey_recording(&app))
                && license::gate().is_ok()
            {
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
    let prev_appearance = {
        let g = state.config.lock().unwrap();
        (
            g.ball_color.clone(),
            g.ball_eye_color.clone(),
            g.ball_size,
            g.pet_style.clone(),
            g.pet_id.clone(),
        )
    };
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
    // 悬浮球外观：颜色/大小变了就通知主窗口，让它就地换色、改直径（不用重启）
    let appearance_changed = prev_appearance.0 != cfg.ball_color
        || prev_appearance.1 != cfg.ball_eye_color
        || prev_appearance.2 != cfg.ball_size
        || prev_appearance.3 != cfg.pet_style
        || prev_appearance.4 != cfg.pet_id;
    if lang_changed {
        // 托盘菜单只就地改文案，绝不重建/替换：Windows 上运行时 tray.set_menu()
        // 会让主线程等消息泵，实测直接把应用卡死（右键菜单是点击时新建的，不受影响）。
        if let Some(items) = state.menu_items.lock().unwrap().as_ref() {
            items.apply_lang();
        }
        // 资源管理器里的「文件粉碎」跟着切换中英文
        shred::ensure_shell_menu();
    }
    if lang_changed || appearance_changed {
        // 待办悬浮窗也要跟着换语言（它只读 lang 这一个字段）
        for label in ["main", "settings", "todofloat"] {
            if let Some(w) = app.get_webview_window(label) {
                let _ = w.emit(
                    "config-changed",
                    serde_json::json!({
                        "lang": cfg.lang,
                        "ballColor": cfg.ball_color,
                        "ballEyeColor": cfg.ball_eye_color,
                        "ballSize": cfg.ball_size,
                        "petStyle": cfg.pet_style,
                        "petId": cfg.pet_id,
                    }),
                );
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

/// 按「右下角一块矩形」裁剪可见区域 —— 仅用于启动那一瞬间（前端还没上报形状）。
fn apply_boot_region(window: &tauri::WebviewWindow, w: f64, h: f64) {
    let ratio = resolve_px_per_css(window, None);
    if let (Ok(size), Ok(hwnd)) = (window.outer_size(), window.hwnd()) {
        let width = size.width as i32;
        let height = size.height as i32;
        let visible_w = ((w * ratio).round() as i32).clamp(0, width);
        let visible_h = ((h * ratio).round() as i32).clamp(0, height);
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
            }
        }
    }
}

/// 按前端上报的形状裁剪可见区域：形状之外既不绘制、也不接收鼠标。
///
/// 这是「球多大就只挡多大」的关键：SetWindowRgn 是系统级裁剪，
/// 区域外的点击直接落到下层程序，透明窗口不会再挡住别人的按钮。
fn apply_region_from_shapes(
    window: &tauri::WebviewWindow,
    shapes: &[HitShape],
    css_w: Option<f64>,
) -> bool {
    if shapes.is_empty() {
        return false;
    }
    let (Ok(size), Ok(hwnd)) = (window.outer_size(), window.hwnd()) else {
        return false;
    };
    let ratio = resolve_px_per_css(window, css_w);
    let (width, height) = (size.width as i32, size.height as i32);
    // 留一行诊断：形状数量 + CSS 包围盒，形状算错时能直接看出是哪一块越界
    let mut ux0 = f64::MAX;
    let mut uy0 = f64::MAX;
    let mut ux1 = f64::MIN;
    let mut uy1 = f64::MIN;
    for s in shapes {
        ux0 = ux0.min(s.x);
        uy0 = uy0.min(s.y);
        ux1 = ux1.max(s.x + s.w);
        uy1 = uy1.max(s.y + s.h);
    }
    unsafe {
        // 空区域打底，再把每块形状并进去
        let total = CreateRectRgn(0, 0, 0, 0);
        if total.0.is_null() {
            return false;
        }
        let mut any = false;
        for s in shapes {
            // 左/上向下取整、右/下向上取整：宁可多 1 像素，也不要把面板边缘切掉
            let x0 = (s.x * ratio).floor().clamp(0.0, width as f64) as i32;
            let y0 = (s.y * ratio).floor().clamp(0.0, height as f64) as i32;
            let x1 = ((s.x + s.w) * ratio).ceil().clamp(0.0, width as f64) as i32;
            let y1 = ((s.y + s.h) * ratio).ceil().clamp(0.0, height as f64) as i32;
            if x1 - x0 < 2 || y1 - y0 < 2 {
                continue;
            }
            let part = if s.kind == "ellipse" {
                CreateEllipticRgn(x0, y0, x1, y1)
            } else {
                let r = (s.r * ratio).round() as i32;
                if r > 0 {
                    CreateRoundRectRgn(x0, y0, x1, y1, (r * 2).max(2), (r * 2).max(2))
                } else {
                    CreateRectRgn(x0, y0, x1, y1)
                }
            };
            if part.0.is_null() {
                continue;
            }
            let _ = CombineRgn(Some(total), Some(total), Some(part), RGN_OR);
            let _ = DeleteObject(HGDIOBJ(part.0));
            any = true;
        }
        if !any {
            let _ = DeleteObject(HGDIOBJ(total.0));
            return false;
        }
        let ok = SetWindowRgn(HWND(hwnd.0 as *mut _), Some(total), false) != 0;
        if ok {
            diag(&format!(
                "region: {} 块 ({:.0},{:.0})-({:.0},{:.0}) css ratio={:.3} 窗口 {width}x{height}",
                shapes.len(), ux0, uy0, ux1, uy1, ratio
            ));
        }
        if !ok {
            let _ = DeleteObject(HGDIOBJ(total.0));
        }
        ok
    }
}

/// 前端上报「屏幕上有东西的地方」（CSS 像素，相对视口左上角）。
#[tauri::command]
fn window_shapes(window: tauri::WebviewWindow, shapes: Vec<HitShape>, css_w: Option<f64>) {
    let state = window.app_handle().state::<AppState>();
    {
        let mut guard = state.hit_shapes.lock().unwrap();
        *guard = (shapes.clone(), css_w.unwrap_or(0.0));
    }
    if !apply_region_from_shapes(&window, &shapes, css_w) {
        diag("window_shapes: 形状为空或裁剪失败，保留原区域");
    }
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
    // 窗口尺寸变了，可见区域要按新比例重算一次（形状仍是同一套 CSS 坐标）。
    // 比例用「新物理宽 ÷ 设计 CSS 宽」推算：校正成功后二者就是一一对应关系。
    let last = window
        .app_handle()
        .state::<AppState>()
        .hit_shapes
        .lock()
        .unwrap()
        .clone();
    if !last.0.is_empty() {
        apply_region_from_shapes(&window, &last.0, Some(w));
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
    // 只改高度，然后重新居中：高度一变，原来的 y 就不再是居中位置了。
    let Some(w) = app.get_webview_window("settings") else {
        return;
    };
    SETTINGS_FIT_READY.store(true, Ordering::SeqCst);
    let (_sx, _sy, _sw, sh) = monitor_from_point();
    let max_h = (sh as f64 - 48.0).max(320.0);
    let h = height.clamp(320.0, max_h);
    // 高度没变就别动窗口：避免 ResizeObserver 的重复回调把用户拖到别处的窗口拽回去
    let scale = match w.scale_factor() {
        Ok(s) if s > 0.0 => s,
        _ => 1.0,
    };
    let cur_h = w
        .inner_size()
        .map(|s| s.height as f64 / scale)
        .unwrap_or(0.0);
    if (cur_h - h).abs() >= 1.0 {
        let _ = w.set_size(tauri::LogicalSize::new(SETTINGS_W, h));
        center_settings(&w, h);
    }
    // 尺寸落定后再显示：用户第一眼看到的就是最终高度，不会出现「弹出后被撑开」的跳变。
    // 窗口已经显示时这里什么都不做，后续的量高只管改尺寸。
    // 注意：必须先把标记消费掉再判断是否可见，否则预创建窗口隐藏时残留的标记
    // 会在关闭后的一次量高里把窗口又弹出来。
    let pending = SETTINGS_SHOW_PENDING.swap(false, Ordering::SeqCst);
    if pending {
        if !w.is_visible().unwrap_or(false) {
            center_settings(&w, h);
            let _ = w.show();
        }
        let _ = w.set_focus();
    }
}

/// 把设置窗口摆到鼠标所在屏幕工作区的正中间。
/// 全部按物理像素算（rcWork 是物理像素），再用 set_position 下发，
/// 否则 125% / 150% 缩放下会偏出去一截；窗口高度用「目标内容高 + 实测边框」推，
/// 不依赖 set_size 是否已经生效。
fn center_settings(w: &tauri::WebviewWindow, inner_h_css: f64) {
    let scale = match w.scale_factor() {
        Ok(s) if s > 0.0 => s,
        _ => 1.0,
    };
    // 标题栏 + 边框占掉的物理高度（外框高 - 内容高）
    let chrome = match (w.inner_size(), w.outer_size()) {
        (Ok(i), Ok(o)) => o.height as i32 - i.height as i32,
        _ => 0,
    };
    let pw = (SETTINGS_W * scale).round() as i32;
    let ph = (inner_h_css * scale).round() as i32 + chrome;
    let (sx, sy, sw, sh) = monitor_from_point();
    let x = sx + (sw - pw) / 2;
    let y = sy + (sh - ph) / 2;
    let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
}

/// 创建隐藏的设置窗口（必须在主线程调用）。样式与尺寸策略和原来一致：
/// 先不显示，等页面脚本量完最终高度调 settings_fit 后再由调用方决定是否 show。
fn create_settings_window(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    SETTINGS_FIT_READY.store(false, Ordering::SeqCst);
    let win = tauri::WebviewWindowBuilder::new(
        app,
        "settings",
        tauri::WebviewUrl::App("settings.html".into()),
    )
    .devtools(false)
    .title("设置")
    .inner_size(SETTINGS_W, SETTINGS_H)
    .resizable(false)
    // Windows 上 resizable 和 maximizable 是独立的窗口样式：只关 resizable 时放大按钮
    // 仍可点，点完会被内容撑大，紧接着 settings_fit 又按 540 宽 + 内容高缩回来。
    .maximizable(false)
    // 不在这里给 position：builder 收的是逻辑坐标，而 rcWork 是物理像素，
    // 缩放不是 100% 时会先偏一截再被 center_settings 拉回来。窗口在定尺寸前不显示，
    // 位置统一交给 center_settings（物理像素 set_position）处理就够了。
    .visible(false)
    .focused(false)
    .build()?;
    #[cfg(target_os = "windows")]
    if let Ok(h) = win.hwnd() {
        set_neutral_titlebar(h.0 as isize);
    }
    // 按占位高度先摆好位置：页面正常时会立刻被 settings_fit 纠正，这里只保证
    // 兜底显示那一帧也在屏幕中间。
    center_settings(&win, SETTINGS_H);
    Ok(win)
}

/// 把已有的设置窗口摆到屏幕中间并显示（隐藏复用 / 首次打开共用）。
fn show_settings_window(w: &tauri::WebviewWindow) {
    SETTINGS_SHOW_PENDING.store(false, Ordering::SeqCst);
    #[cfg(target_os = "windows")]
    if let Ok(h) = w.hwnd() {
        set_neutral_titlebar(h.0 as isize);
    }
    // 重新打开也回到屏幕中间：尺寸按窗口当前的 CSS 高度换算
    let scale = match w.scale_factor() {
        Ok(s) if s > 0.0 => s,
        _ => 1.0,
    };
    let inner_h = w
        .inner_size()
        .map(|s| s.height as f64 / scale)
        .unwrap_or(SETTINGS_H);
    center_settings(w, inner_h);
    let _ = w.show();
    let _ = w.set_focus();
}

/// 隐藏设置窗口并通知页面按最新配置复位。
/// 不再销毁 WebView2 窗口：销毁后下次打开要重新创建窗口 + 加载页面，会卡好几秒。
fn hide_settings_window(app: &AppHandle) {
    note::stop_hotkey_recording(app);
    SETTINGS_SHOW_PENDING.store(false, Ordering::SeqCst);
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.hide();
        // 隐藏状态下复位（丢弃未保存改动、回到默认 tab），下次打开第一眼就是干净状态
        let _ = app.emit_to("settings", "settings-reset", ());
    }
}

/// 兜底：页面脚本出错 / 迟迟没调 settings_fit 时，400ms 后照样把窗口显示出来，
/// 不能因为量高失败就让用户点了设置什么都不弹。只在仍处于「待显示」时生效。
fn schedule_settings_fallback_show(app: AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if !SETTINGS_SHOW_PENDING.swap(false, Ordering::SeqCst) {
                return;
            }
            if let Some(w) = handle.get_webview_window("settings") {
                let _ = w.show();
                let _ = w.set_focus();
            }
        });
    });
}

/// 请求显示已存在的设置窗口：页面已经量好高就直接显示；
/// 还在加载（预创建刚建好）就挂起，等 settings_fit 首次回调后再显示，避免高度跳变。
fn request_show_settings_window(app: &AppHandle, w: &tauri::WebviewWindow) {
    if SETTINGS_FIT_READY.load(Ordering::SeqCst) {
        show_settings_window(w);
        return;
    }
    SETTINGS_SHOW_PENDING.store(true, Ordering::SeqCst);
    let scale = match w.scale_factor() {
        Ok(s) if s > 0.0 => s,
        _ => 1.0,
    };
    let inner_h = w
        .inner_size()
        .map(|s| s.height as f64 / scale)
        .unwrap_or(SETTINGS_H);
    center_settings(w, inner_h);
    schedule_settings_fallback_show(app.clone());
}

/// 启动后延迟预建隐藏的设置窗口：等主界面先稳定显示，再在后台把设置页加载好、
/// 量好最终高度并保持隐藏。之后点右键菜单「设置」只需 show()，不用现场创建 WebView2。
fn prewarm_settings_window(app: AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1200));
        if app.get_webview_window("settings").is_some() {
            return;
        }
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if handle.get_webview_window("settings").is_some() {
                return;
            }
            if let Err(e) = create_settings_window(&handle) {
                eprintln!("预创建设置窗口失败: {e}");
            }
        });
    });
}

#[tauri::command]
async fn open_settings_command(app: AppHandle) {
    // 未激活不给进设置：语言已在首次启动时按系统自动判定，用户不需要进来改
    if !license::is_licensed(&app.state::<license::LicenseState>()) {
        license::notify_blocked(&app);
        return;
    }
    // 窗口已经存在（预创建或上次关闭后隐藏保留的）：直接显出来，毫秒级
    if let Some(w) = app.get_webview_window("settings") {
        request_show_settings_window(&app, &w);
        return;
    }
    // 还没建出来（启动后 1.2 秒内就点了设置 / 预创建失败）：走原来的按需创建
    SETTINGS_SHOW_PENDING.store(true, Ordering::SeqCst);
    let app_thread = app.clone();
    let _ = app.run_on_main_thread(move || {
        // 排队期间预创建线程可能已经建好了
        if let Some(w) = app_thread.get_webview_window("settings") {
            request_show_settings_window(&app_thread, &w);
            return;
        }
        match create_settings_window(&app_thread) {
            Ok(_win) => {
                schedule_settings_fallback_show(app_thread.clone());
            }
            Err(e) => {
                SETTINGS_SHOW_PENDING.store(false, Ordering::SeqCst);
                // 不要 panic（release 配置了 panic=abort，panic 会导致整个应用闪退）
                eprintln!("创建设置窗口失败: {e}");
            }
        }
    });
}

// 关闭设置窗口：隐藏复用而不是销毁，下次打开秒开。
// （WebView2 下原生 window.close() 对非脚本创建的窗口也无效，本来就必须后端处理。）
#[tauri::command]
fn close_settings(app: AppHandle) {
    hide_settings_window(&app);
}

// ============== 授权窗口（激活 / 管理员登录 / 激活码管理） ==============
// 三个视图共用一个 license.html，靠 ?mode= 切换，少建页面也少维护资源。
/// 建授权窗口。**先跳出当前调用栈**再建：
///
/// 这个函数会被右键菜单触发，而菜单动作是同步命令，跑在主线程、且正处在 WebView2 的
/// 消息回调里。在这样的回调里同步创建（或关闭）WebView2 窗口，会和 WebView2 争同一个
/// UI 线程，Windows 上表现为整个应用「未响应」——和托盘 set_menu 那次卡死是同一类问题。
/// 丢到异步运行时后再走 run_on_main_thread（由事件循环排队执行）就绕开了。
pub(crate) fn open_license_window(app: AppHandle, mode: &'static str) {
    tauri::async_runtime::spawn(async move {
        open_license_window_now(app, mode);
    });
}

fn open_license_window_now(app: AppHandle, mode: &'static str) {
    const LABEL: &str = "license";
    diag(&format!("license window: enter mode={mode}"));
    if let Some(w) = app.get_webview_window(LABEL) {
        diag("license window: closing existing");
        let _ = w.close();
    }
    let (w, h) = match mode {
        "codes" => (1180.0_f64, 660.0_f64),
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
        diag("license window: build start (main thread)");
        match tauri::WebviewWindowBuilder::new(
            &app_thread,
            LABEL,
            tauri::WebviewUrl::App("license.html".into()),
        )
        .devtools(false)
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
                diag("license window: build ok");
                #[cfg(target_os = "windows")]
                if let Ok(hwnd) = win.hwnd() {
                    set_neutral_titlebar(hwnd.0 as isize);
                    diag("license window: titlebar done");
                }
                let _ = win.set_focus();
                diag("license window: focus done");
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
    let m = license::mode(&app.state::<license::LicenseState>());
    let licensed = m.is_valid();
    let expired = matches!(m, license::LicenseMode::Expired(_));
    let info = m.info();
    serde_json::json!({
        "licensed": licensed,
        "expired": expired,
        "fingerprint": license::fingerprint(),
        "code": info.map(|i| i.code.clone()).unwrap_or_default(),
        "licenseId": info.map(|i| i.license_id).unwrap_or(0),
        "maxMajor": info.map(|i| i.max_major).unwrap_or(0),
        "activatedAt": info.map(|i| i.activated_at).unwrap_or(0),
        "expiresAt": info.and_then(|i| i.expires_at),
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
        "expiresAt": info.expires_at,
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
    valid_days: u32,
) -> Result<serde_json::Value, String> {
    license::admin_create(&app, count, holder, dept, note, max_major, valid_days).await
}

#[tauri::command]
async fn admin_code_action(app: AppHandle, action: String, id: u64) -> Result<(), String> {
    license::admin_action(&app, action, id).await
}

#[tauri::command]
async fn admin_set_validity(
    app: AppHandle,
    id: u64,
    valid_days: u32,
) -> Result<serde_json::Value, String> {
    license::admin_set_validity(&app, id, valid_days).await
}

#[tauri::command]
async fn admin_update_code(
    app: AppHandle,
    id: u64,
    holder: String,
    dept: String,
    note: String,
    max_major: u32,
) -> Result<serde_json::Value, String> {
    license::admin_update(&app, id, holder, dept, note, max_major).await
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

/// 让悬浮球把「寸照压缩转换」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_idphoto(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("idphoto-open", ());
    }
}

/// 让悬浮球把「文件提取」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_extract(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("ex-open", ());
    }
}

/// 让悬浮球把「铁路订车单信息提取」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_rail(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("rail-open", ());
    }
}

/// 让悬浮球把「台湾分房表客人信息提取」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_roomlist(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("room-open", ());
    }
}

/// 让悬浮球把「文档日期格式调整」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_datefix(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("docdate-open", ());
    }
}

/// 让悬浮球把「文件查找」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_filesearch(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("fs-open", ());
    }
}

/// 让悬浮球把「翻译」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_translate(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("tr-open", ());
    }
}

/// 让悬浮球把「豆包登录」气泡弹出来（菜单 / 左键复用同一个入口）。
fn open_doubao(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("doubao-open", ());
    }
}

/// 让悬浮球把「聊天」气泡弹出来（DPT 助手，豆包 CLI）。
fn open_chat(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit("chat-open", ());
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
    "translate",
    "paste",
    "docs",
    "filefind",
    "face",
    "watermark",
    "album",
    "idcard",
    "idphoto",
    "extract",
    "rail",
    "room",
    "datefix",
    "todo",
    "chat",
    "doubao",
    "junk",
    "large",
    "cdrive",
    "startup",
    "display",
];

fn is_tool_menu_item(id: &str) -> bool {
    TOOL_MENU_IDS.contains(&id)
}

/// 执行一个工具类菜单项；不是工具类返回 false
fn run_tool_menu_item(app: &AppHandle, id: &str) -> bool {
    // 所有工具入口的唯一闸门：未激活一律拦下并提示激活
    if !license::is_licensed(&app.state::<license::LicenseState>()) {
        license::notify_blocked(app);
        return true;
    }
    match id {
        "translate" => {
            open_translate(app);
            true
        }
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
        "idphoto" => {
            open_idphoto(app);
            true
        }
        "extract" => {
            open_extract(app);
            true
        }
        "rail" => {
            open_rail(app);
            true
        }
        "room" => {
            open_roomlist(app);
            true
        }
        "datefix" => {
            open_datefix(app);
            true
        }
        "todo" => {
            todo::open_todo(app);
            true
        }
        "chat" => {
            open_chat(app);
            true
        }
        "doubao" => {
            open_doubao(app);
            true
        }
        "display" => {
            open_display(app);
            true
        }
        "junk" | "large" | "cdrive" | "startup" => {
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
        license::notify_blocked(&app);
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
    let startup =
        MenuItemBuilder::with_id("startup", i18n::t("启动项管理", "Startup items")).build(app)?;
    let display =
        MenuItemBuilder::with_id("display", i18n::t("屏幕亮度", "Screen brightness")).build(app)?;
    let system = Submenu::with_items(
        app,
        i18n::t("系统工具", "System tools"),
        true,
        &[&junk, &large, &cdrive, &startup, &display],
    )?;
    // 主菜单二：日常工具（文档与图片的日常处理）
    let paste = MenuItemBuilder::with_id("paste", i18n::t("文档复制", "Copy documents")).build(app)?;
    let translate =
        MenuItemBuilder::with_id("translate", i18n::t("翻译", "Translate")).build(app)?;
    let docs = MenuItemBuilder::with_id("docs", i18n::t("文档工具", "Document tools")).build(app)?;
    // 文件查找：紧跟「文档工具」，按名称模糊匹配本机磁盘 / 网络共享盘
    let filefind = MenuItemBuilder::with_id("filefind", i18n::t("文件查找", "File search")).build(app)?;
    let watermark = MenuItemBuilder::with_id(
        "watermark",
        i18n::t("水印去除", "Remove watermark"),
    )
    .build(app)?;
    let note = MenuItemBuilder::with_id(
        "note",
        i18n::t("屏幕截图", "Screenshot"),
    )
    .build(app)?;
    let daily = Submenu::with_items(
        app,
        i18n::t("日常工具", "Daily tools"),
        true,
        &[&translate, &paste, &docs, &filefind, &watermark, &note],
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
    let idphoto = MenuItemBuilder::with_id(
        "idphoto",
        i18n::t("寸照压缩转换", "Photos: compress & convert"),
    )
    .build(app)?;
    let extract = MenuItemBuilder::with_id(
        "extract",
        i18n::t("文件提取", "Extract files"),
    )
    .build(app)?;
    let rail = MenuItemBuilder::with_id(
        "rail",
        i18n::t("铁路订车单信息提取", "Extract railway tickets"),
    )
    .build(app)?;
    let room = MenuItemBuilder::with_id(
        "room",
        i18n::t("台湾分房表信息提取", "Taiwan rooming list"),
    )
    .build(app)?;
    let datefix = MenuItemBuilder::with_id(
        "datefix",
        i18n::t("文档日期格式调整", "Adjust document dates"),
    )
    .build(app)?;
    let business = Submenu::with_items(
        app,
        i18n::t("业务工具", "Business tools"),
        true,
        &[&face, &album, &idcard, &idphoto, &extract, &rail, &room, &datefix],
    )?;
    // 主菜单四：今日待办（排在业务工具后面，点一下直接开日历窗口）
    let todo = MenuItemBuilder::with_id("todo", i18n::t("今日待办", "Today's todos")).build(app)?;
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
            .items(&[&system, &daily, &business, &todo])
            .separator()
            .items(&tail)
            .build()?
    } else {
        MenuBuilder::new(app).items(&[&quit]).build()?
    };

    let handles = MenuHandles {
        paste,
        docs,
        translate,
        filefind,
        face,
        watermark,
        album,
        idcard,
        idphoto,
        extract,
        rail,
        room,
        datefix,
        note,
        todo,
        system,
        daily,
        business,
        junk,
        large,
        cdrive,
        startup,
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

/// 托盘图标右键菜单：只保留「开机自启动 / 设置 / 退出」三项。
/// 和 `build_menu` 刻意分开：托盘菜单每次右键都新建一份（Windows 上不能在运行时替换
/// 已挂上的菜单），勾选状态与文案都按当前配置现算，所以改自启动、切语言后立刻生效。
/// 悬浮球右键菜单是前端自绘的，数据来自 `context_menu_items`，与这里互不影响。
fn build_tray_menu(app: &AppHandle, cfg: &Config) -> tauri::Result<Menu<tauri::Wry>> {
    let autostart = CheckMenuItemBuilder::with_id("autostart", i18n::t("开机自启动", "Launch at login"))
        .checked(cfg.auto_start)
        .build(app)?;
    let settings = MenuItemBuilder::with_id("settings", i18n::t("设置", "Settings")).build(app)?;
    let quit = MenuItemBuilder::with_id("quit", i18n::t("退出", "Quit")).build(app)?;
    MenuBuilder::new(app)
        .items(&[&autostart, &settings, &quit])
        .build()
}

// ============== 右键悬浮球的菜单数据（前端自绘，不再用原生菜单） ==============
/// 菜单条目。原生 Win32 菜单的样式完全跟随系统、无法定制，右键球上显得又糙又旧，
/// 所以右键悬浮球改成前端自绘菜单：这里只负责把「有哪些条目、叫什么、什么状态」
/// 组装给前端，点击后再回到 `dispatch_menu_id` 执行，和托盘原生菜单共用一份逻辑。
///
/// kind：item = 可点条目，group = 带子菜单的分组行，sep = 分隔线
/// disabled = 仅展示、不可点的条目（如「有效期」）
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct MenuEntry {
    id: String,
    label: String,
    icon: String,
    kind: String,
    checked: bool,
    danger: bool,
    disabled: bool,
    children: Vec<MenuEntry>,
}

fn menu_item(id: &str, label: String, icon: &str) -> MenuEntry {
    MenuEntry {
        id: id.to_string(),
        label,
        icon: icon.to_string(),
        kind: "item".to_string(),
        checked: false,
        danger: false,
        disabled: false,
        children: Vec::new(),
    }
}

fn menu_group(id: &str, label: String, icon: &str, children: Vec<MenuEntry>) -> MenuEntry {
    MenuEntry {
        kind: "group".to_string(),
        children,
        ..menu_item(id, label, icon)
    }
}

fn menu_sep() -> MenuEntry {
    MenuEntry {
        id: String::new(),
        label: String::new(),
        icon: String::new(),
        kind: "sep".to_string(),
        checked: false,
        danger: false,
        disabled: false,
        children: Vec::new(),
    }
}

/// 右键菜单的完整模型；未激活时 items 为空，前端据此不弹菜单（后端已弹激活提示）。
#[derive(Serialize)]
struct ContextMenu {
    licensed: bool,
    items: Vec<MenuEntry>,
}

/// 组装菜单条目，顺序与原来的原生菜单一致：
/// 三组工具 → 临时文件夹 / 开机自启动 → 管理员入口 → 设置 / 退出。
fn context_menu_items(app: &AppHandle, cfg: &Config) -> Vec<MenuEntry> {
    let system = menu_group(
        "g-system",
        i18n::t("系统工具", "System tools"),
        "system",
        vec![
            menu_item("junk", i18n::t("垃圾清理", "Junk cleanup"), "junk"),
            menu_item("large", i18n::t("大文件清理", "Large files"), "large"),
            menu_item("cdrive", i18n::t("C 盘专清", "C: drive cleanup"), "cdrive"),
            menu_item("startup", i18n::t("启动项管理", "Startup items"), "autostart"),
            menu_item("display", i18n::t("屏幕亮度", "Screen brightness"), "display"),
        ],
    );
    let daily = menu_group(
        "g-daily",
        i18n::t("日常工具", "Daily tools"),
        "daily",
        vec![
            menu_item("translate", i18n::t("翻译", "Translate"), "translate"),
            menu_item("paste", i18n::t("文档复制", "Copy documents"), "paste"),
            menu_item("docs", i18n::t("文档工具", "Document tools"), "docs"),
            menu_item("filefind", i18n::t("文件查找", "File search"), "filefind"),
            menu_item("watermark", i18n::t("水印去除", "Remove watermark"), "watermark"),
            menu_item("note", i18n::t("屏幕截图", "Screenshot"), "note"),
        ],
    );
    let business = menu_group(
        "g-business",
        i18n::t("业务工具", "Business tools"),
        "business",
        vec![
            menu_item("face", i18n::t("人脸比对", "Face matching"), "face"),
            menu_item("album", i18n::t("图片排版", "Image Layout"), "album"),
            menu_item("extract", i18n::t("文件提取", "Extract files"), "extract"),
            menu_item("idcard", i18n::t("证件信息提取", "Extract card info"), "idcard"),
            menu_item(
                "idphoto",
                i18n::t("寸照压缩转换", "Photos: compress & convert"),
                "idphoto",
            ),
            menu_item(
                "rail",
                i18n::t("铁路订车单信息提取", "Extract railway tickets"),
                "rail",
            ),
            menu_item(
                "room",
                i18n::t("台湾分房表信息提取", "Taiwan rooming list"),
                "room",
            ),
            menu_item(
                "datefix",
                i18n::t("文档日期格式调整", "Adjust document dates"),
                "datefix",
            ),
        ],
    );

    // AI 助手：豆包登录 + 聊天单独成一个模块，跟上面的工具分组区分开
    let assistant = menu_group(
        "assistant",
        i18n::t("AI 助手", "AI assistant"),
        "ai",
        vec![
            menu_item("chat", i18n::t("聊天", "Chat"), "chat"),
            // 未登录显示「豆包登录」，登录后只显示「豆包已登录」
            menu_item("doubao", doubao::menu_label(app), "doubao"),
        ],
    );

    let mut root = vec![
        system,
        daily,
        business,
        // 今日待办是独立的一级入口（排在业务工具后面），点一下直接开窗，没有子项
        menu_item("todo", i18n::t("今日待办", "Today's todos"), "todo"),
        assistant,
        menu_sep(),
    ];
    root.push(menu_item(
        "open",
        i18n::t("打开临时文件夹", "Open temp folder"),
        "open",
    ));
    root.push(menu_item(
        "clean",
        i18n::t("清理临时文件夹", "Clean temp folder"),
        "clean",
    ));
    let mut autostart = menu_item(
        "autostart",
        i18n::t("开机自启动", "Launch at login"),
        "autostart",
    );
    autostart.checked = cfg.auto_start;
    root.push(autostart);

    // 管理员入口只给右键球：托盘菜单在 Windows 上不能运行时重建，
    // 而登录状态会变（登录 / 退出），放托盘里会一直显示旧文案。
    let admin_logged = license::admin_name(app).is_some();
    root.push(menu_item(
        "adminlogin",
        if admin_logged {
            i18n::t("退出登录", "Sign out")
        } else {
            i18n::t("管理员登录", "Admin sign in")
        },
        "admin",
    ));
    if admin_logged {
        root.push(menu_item(
            "admincodes",
            i18n::t("激活码管理", "Activation codes"),
            "codes",
        ));
    }

    root.push(menu_sep());
    // 检查更新：只放在右键球的菜单里，不放托盘。托盘菜单在 Windows 上不能运行时重建，
    // 而这一项没有状态变化，放哪儿都一样；但用户日常用的是右键球，少一处就少一份维护。
    root.push(menu_item(
        "update",
        i18n::t("检查更新", "Check for updates"),
        "update",
    ));
    // 有效期：紧跟「检查更新」下方，纯展示不可点；定期授权显示剩余天数，永久授权显示「永久」
    if let Some(left) = license::validity_text(&app.state::<license::LicenseState>()) {
        let mut validity = menu_item(
            "validity",
            format!("{}{}", i18n::t("有效期：", "Validity: "), left),
            "validity",
        );
        validity.disabled = true;
        root.push(validity);
    }
    root.push(menu_item("settings", i18n::t("设置", "Settings"), "settings"));
    let mut quit = menu_item("quit", i18n::t("退出", "Quit"), "quit");
    quit.danger = true;
    root.push(quit);
    root
}

/// 右键悬浮球：取一次菜单数据（每次右键都重建，登录状态 / 自启动开关都是最新的）
#[tauri::command]
fn context_menu_model(app: AppHandle, state: State<AppState>) -> ContextMenu {
    // 未激活时右键球不弹菜单，只出「请输入激活码」提示
    if !license::is_licensed(&app.state::<license::LicenseState>()) {
        license::notify_blocked(&app);
        return ContextMenu {
            licensed: false,
            items: Vec::new(),
        };
    }
    // 豆包登录态缓存超过 25 秒时后台刷新一次，不阻塞这次右键弹出（本次用旧值，下次右键就是新值）
    doubao::maybe_refresh(&app);
    let cfg = state.config.lock().unwrap().clone();
    ContextMenu {
        licensed: true,
        items: context_menu_items(&app, &cfg),
    }
}

/// 点自定义菜单里的某一项：与托盘原生菜单走同一份执行实现
#[tauri::command]
fn context_menu_action(app: AppHandle, id: String) {
    dispatch_menu_id(&app, &id);
}

fn handle_menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let id = event.id().as_ref().to_string();
    dispatch_menu_id(app, &id);
}

/// 执行一个菜单项的 id（原生托盘菜单与自绘右键菜单共用）
fn dispatch_menu_id(app: &AppHandle, id: &str) {
    // 工具类条目：先记下它是「上次用过的工具」，再按同一份实现执行
    if is_tool_menu_item(id) {
        remember_tool(app, id);
        run_tool_menu_item(app, id);
        return;
    }
    match id {
        "adminlogin" => {
            if license::admin_name(app).is_some() {
                license::admin_logout(app);
                let _ = app.emit_to("main", "float-toast", i18n::t("已退出管理员登录", "Signed out"));
            } else if license::is_licensed(&app.state::<license::LicenseState>()) {
                // 不再开授权窗口：直接在悬浮球边弹气泡输入账号密码，样式与其它气泡一致
                license::prompt_admin_login(app);
            } else {
                license::notify_blocked(app);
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
                license::notify_blocked(app);
            }
        }
        "note" => {
            if !license::is_licensed(&app.state::<license::LicenseState>()) {
                license::notify_blocked(app);
                return;
            }
            let app_owned = app.to_owned();
            let _ = tauri::async_runtime::spawn(async move {
                note::enter_snip(&app_owned);
            });
        }
        "update" => update::check_manually(app),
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
    // 气泡里粘链接直接下载属于工具功能，未激活时同样拦在命令层
    license::gate()?;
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
    // 安全：WebView2 在创建环境时会读这几个环境变量，其中
    // WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS 能追加 --remote-debugging-port 之类的 Chromium 参数。
    // 一旦被外部设上，任何人都能连上本机调试端口，在页面里执行任意 JS 并直接 invoke 后端命令，
    // 完全绕过悬浮球菜单上的授权校验。这里在建任何 WebView 之前清掉（本程序自己不需要它们）。
    // 注意：只能挡住「设环境变量」这一种做法，改二进制的人还是能绕，真正的兜底是每个命令自身的 gate()。
    std::env::remove_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS");
    std::env::remove_var("WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER");
    std::env::remove_var("WEBVIEW2_PIPE_FOR_SCRIPT_DEBUGGER");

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
            Ok(license::CheckResult::Valid { .. }) => {
                println!("OK 复核通过");
                std::process::exit(0);
            }
            Ok(license::CheckResult::Expired(reason)) => {
                println!("EXPIRED {}", reason);
                std::process::exit(4);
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
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(AppState {
            config: Mutex::new(Config::default()),
            dragging: AtomicBool::new(false),
            hit_shapes: Mutex::new((Vec::new(), 0.0)),
            drag_origin: Mutex::new(None),
            menu: Mutex::new(None),
            menu_items: Mutex::new(None),
            tray: Mutex::new(None),
        })
        .manage(update::UpdateState::default())
        .manage(docs::DocsState::default())
        .manage(license::LicenseState::default())
        .manage(face::FaceState::default())
        .manage(watermark::WatermarkState::default())
        .manage(album::AlbumState::default())
        .manage(idcard::IdCardState::default())
        .manage(extract::ExtractState::default())
        .manage(railway::RailState::default())
        .manage(roomlist::RoomListState::default())
        .manage(docdate::DocDateState::default())
        .manage(idphoto::IdPhotoState::default())
        .manage(note::NoteState::default())
        .manage(cleanup::CleanupState::default())
        .manage(filesearch::SearchState::default())
        .manage(shred::ShredState::default())
        .manage(doubao::DoubaoState::default())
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
            // 命令层闸门：把 AppHandle 交给 license 模块，未授权时被命令拦下也能弹出激活气泡
            license::install(app.handle());
            let licensed_at_start = license::is_licensed(&app.state::<license::LicenseState>());
            {
                let state = app.state::<AppState>();
                *state.menu.lock().unwrap() = Some(menu.clone());
                *state.menu_items.lock().unwrap() = Some(menu_items);
            }

            // 托盘
            let tray_icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png")).ok();
            // 托盘菜单一旦挂上就不能在运行时替换（Windows 上 tray.set_menu() 会卡死界面），
            // 所以干脆一律不挂静态菜单：右键时用 `build_tray_menu` 现建一份
            // 「开机自启动 / 设置 / 退出」弹出。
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
                            // 托盘只放「开机自启动 / 设置 / 退出」三项，工具菜单只留给悬浮球
                            if let Ok(menu) = build_tray_menu(&app, &cfg) {
                                if let Some(w) = app.get_webview_window("main") {
                                    // 主窗口被收进托盘（隐藏）时先亮出来，
                                    // 否则 popup_menu 没有宿主窗口，菜单弹不出来
                                    if !w.is_visible().unwrap_or(true) {
                                        let _ = w.show();
                                    }
                                    // 托盘菜单仍是原生菜单：弹出期间临时把子菜单展开延迟置 0，
                                    // 关闭后立刻还原（见 MenuDelayGuard 注释）
                                    let guard = MenuDelayGuard::instant();
                                    let popped = w.popup_menu(&menu);
                                    drop(guard);
                                    if popped.is_err() {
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
            apply_boot_region(&main, 112.0, 112.0);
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
            // 今日待办：按配置恢复桌面悬浮窗，并开始 0 点跨日巡检
            todo::start(app.handle());
            // 豆包登录态：启动后后台查一次（右键菜单文案用缓存，不阻塞菜单弹出）
            doubao::startup(app.handle().clone());
            display::apply_saved(app.handle());
            start_global_tracking(app.handle().clone());
            // 授权每日复核：本地 0 点 + 启动补检，发现码被作废/解绑就回到未激活
            license::start_watch(app.handle().clone());
            // 自动更新：每天固定时刻检查一次 + 启动补查（只在用户点确认后才下载安装）
            update::start_scheduler(app.handle().clone());
            // 后台预建设置窗口并保持隐藏，点右键菜单「设置」时秒开
            prewarm_settings_window(app.handle().clone());

            Ok(())
        })
        // 设置窗口关闭按钮 / Alt+F4 也改成隐藏复用，避免销毁后下次打开重新创建卡顿
        .on_window_event(|window, event| {
            if window.label() == "settings" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    hide_settings_window(window.app_handle());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            download_start,
            config_get,
            config_set,
            config_pick_temp_dir,
            window_shapes,
            window_fit,
            drag_start,
            drag_end,
            request_close,
            context_menu_model,
            context_menu_action,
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
            admin_set_validity,
            admin_update_code,
            clipboard_read,
            docs::docs_pick_files,
            docs::docs_stage,
            docs::docs_take_pending,
            docs::docs_inspect,
            docs::docs_start,
            docs::docs_cancel,
            docs::docs_open_outdir,
            translate::tr_text,
            translate::tr_pick,
            translate::tr_doc,
            translate::tr_status,
            translate::tr_download,
            translate::tr_open_outdir,
            doubao::doubao_status,
            doubao::doubao_install,
            doubao::doubao_login,
            doubao::doubao_cancel_login,
            doubao::doubao_logout,
            chat::chat_list,
            chat::chat_pick_attachments,
            chat::chat_send,
            chat::chat_clear,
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
            extract::ex_pick_folders,
            extract::ex_start,
            extract::ex_cancel,
            extract::ex_open_result,
            railway::rail_pick,
            railway::rail_inspect,
            railway::rail_status,
            railway::rail_start,
            railway::rail_cancel,
            railway::rail_open_outdir,
            roomlist::room_pick,
            roomlist::room_inspect,
            roomlist::room_start,
            roomlist::room_cancel,
            roomlist::room_open_outdir,
            docdate::docdate_pick,
            docdate::docdate_inspect,
            docdate::docdate_start,
            docdate::docdate_cancel,
            docdate::docdate_open_outdir,
            idphoto::idphoto_pick,
            idphoto::idphoto_inspect,
            idphoto::idphoto_start,
            idphoto::idphoto_cancel,
            idphoto::idphoto_open_outdir,
            todo::todo_list,
            todo::todo_add,
            todo::todo_update,
            todo::todo_delete,
            todo::todo_float_set,
            todo::todo_probe_tone,
            todo::ui_log,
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
            cleanup::startup_scan,
            cleanup::startup_set,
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
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if matches!(
                event,
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
            ) {
                doubao::stop_acp(app);
            }
        });
}

