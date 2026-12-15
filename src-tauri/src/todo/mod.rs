//! 今日待办：日历选日 → 当日待办清单（增删改 / 勾选完成）→ 可选桌面悬浮。
//!
//! 数据不在本地：全部存到 dpt-server 的 todo_items 表，身份用本机激活码（code），
//! 和翻译一样走 `/api/todo/*`，客户端不持数据库凭证。
//!
//! 呈现方式：
//! - 日历 / 清单本身是主窗口里的**球边气泡**（`todoBubble`，见 ui/index.html + renderer.js），
//!   菜单项只往主窗口发 `todo-open` 事件。不再新建独立窗口——Windows 上从同步命令里
//!   build() 一个 WebView2 窗口会把主线程消息泵堵死，表现就是「点一下应用卡死」。
//! - `todofloat`：毛玻璃悬浮窗，默认贴当前屏幕右上角，显示「今天」的待办，后面再把
//!   未来一年的安排按天分组列出来（一次 `/api/todo/list` 取回，服务端限制跨度时退回只取今天），
//!   可以逐条勾选完成；跨过 0 点后由后台线程发 `todo-day-changed`，自动换成新一天。
//!
//! 毛玻璃走 Win32 的 `SetWindowCompositionAttribute`（系统级 acrylic），
//! 不是 CSS 的 backdrop-filter —— WebView2 取不到桌面像素，只能让系统合成器来模糊。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ffi::c_void;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

const MAIN_LABEL: &str = "main";
const FLOAT_LABEL: &str = "todofloat";
const FLOAT_W: f64 = 320.0;
const FLOAT_H: f64 = 420.0;
const FLOAT_MARGIN: f64 = 24.0;
/// 待办发生变化（增删改 / 勾选）时广播给气泡与悬浮窗，两边据此重画
const EVENT_CHANGED: &str = "todo-changed";
/// 跨过 0 点：悬浮窗换成新一天的待办
const EVENT_DAY_CHANGED: &str = "todo-day-changed";
/// 悬浮开关变化（发给气泡，用来同步那个开关）
const EVENT_FLOAT_CHANGED: &str = "todo-float-changed";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub id: u64,
    pub day: String,
    pub content: String,
    pub done: bool,
    #[serde(default)]
    pub sort: i64,
}

fn tr(zh: &str, en: &str) -> String {
    crate::i18n::t(zh, en)
}

// ------------------------------------------------------------------
// 身份与 HTTP
// ------------------------------------------------------------------

fn license_code(app: &AppHandle) -> Result<String, String> {
    let st = app.state::<crate::license::LicenseState>();
    match crate::license::current(&st) {
        Some(info) => Ok(info.code),
        None => Err(tr("请先激活本机", "Activate this device first")),
    }
}

async fn post(app: &AppHandle, path: &str, body: Value) -> Result<Value, String> {
    let base = crate::license::api_base(app);
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            let host = reqwest::Url::parse(&url)
                .ok()
                .and_then(|u| {
                    u.host_str().map(|h| match u.port() {
                        Some(p) => format!("{}:{}", h, p),
                        None => h.to_string(),
                    })
                })
                .unwrap_or_default();
            let what = if e.is_connect() {
                tr("连不上待办服务，请检查网络", "Cannot reach the todo service")
            } else if e.is_timeout() {
                tr("请求超时，请稍后重试", "Request timed out, please retry")
            } else {
                tr("请求待办服务失败", "Todo request failed")
            };
            format!("{}（{}）", what, host)
        })?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|_| format!("{}（HTTP {}）", tr("服务器返回异常", "Bad server response"), status))?;
    if v["ok"].as_bool() != Some(true) {
        // past_day 是服务端对历史日期的统一拒绝码，换成看得懂的话
        if v["error"].as_str() == Some("past_day") {
            return Err(tr("历史待办不能修改", "Past todos are read-only"));
        }
        let msg = match v["message"].as_str() {
            Some(m) => m.to_string(),
            None => tr("操作失败", "Operation failed"),
        };
        return Err(msg);
    }
    Ok(v)
}

fn emit_changed(app: &AppHandle) {
    let _ = app.emit_to(MAIN_LABEL, EVENT_CHANGED, ());
    let _ = app.emit_to(FLOAT_LABEL, EVENT_CHANGED, ());
}

// ------------------------------------------------------------------
// 命令
// ------------------------------------------------------------------

/// 按日期区间取待办：气泡一次取整月（用来点日历上的小圆点），悬浮窗只取今天。
#[tauri::command]
pub async fn todo_list(app: AppHandle, from: String, to: String) -> Result<Vec<TodoItem>, String> {
    crate::license::gate()?;
    let code = license_code(&app)?;
    let v = post(
        &app,
        "/api/todo/list",
        json!({ "code": code, "from": from, "to": to }),
    )
    .await?;
    let items = v["items"].as_array().cloned().unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|it| serde_json::from_value::<TodoItem>(it).ok())
        .collect())
}

#[tauri::command]
pub async fn todo_add(app: AppHandle, day: String, content: String) -> Result<TodoItem, String> {
    crate::license::gate()?;
    let code = license_code(&app)?;
    let v = post(
        &app,
        "/api/todo/add",
        json!({ "code": code, "day": day, "content": content, "today": local_today() }),
    )
    .await?;
    let item: TodoItem =
        serde_json::from_value(v["item"].clone()).map_err(|e| e.to_string())?;
    emit_changed(&app);
    Ok(item)
}

#[tauri::command]
pub async fn todo_update(
    app: AppHandle,
    id: u64,
    content: Option<String>,
    done: Option<bool>,
) -> Result<(), String> {
    crate::license::gate()?;
    let code = license_code(&app)?;
    // 只把真正要改的字段放进请求体：content / done 传 null 会被服务端当成
    // 「把内容清空」而报「待办内容不能为空」（勾选完成时就是这条报错）。
    let mut body = json!({ "code": code, "id": id, "today": local_today() });
    if let Some(c) = content {
        body["content"] = json!(c);
    }
    if let Some(d) = done {
        body["done"] = json!(d);
    }
    post(&app, "/api/todo/update", body)
    .await?;
    emit_changed(&app);
    Ok(())
}

#[tauri::command]
pub async fn todo_delete(app: AppHandle, id: u64) -> Result<(), String> {
    crate::license::gate()?;
    let code = license_code(&app)?;
    post(
        &app,
        "/api/todo/delete",
        json!({ "code": code, "id": id, "today": local_today() }),
    )
    .await?;
    emit_changed(&app);
    Ok(())
}

/// 菜单入口：不建窗口，只让主窗口把球边气泡弹出来。
pub fn open_todo(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        let _ = w.show();
        let _ = w.emit("todo-open", ());
    }
}

// ------------------------------------------------------------------
// 桌面悬浮窗（毛玻璃）
// ------------------------------------------------------------------

/// 开关悬浮：改配置 + 建/关窗口，并通知气泡同步开关状态。
pub fn set_float(app: &AppHandle, on: bool) {
    {
        let state = app.state::<crate::AppState>();
        let mut cfg = state.config.lock().unwrap();
        if cfg.todo_float != on {
            cfg.todo_float = on;
            crate::save_config(app, &cfg);
        }
    }
    let app_t = app.clone();
    // 建窗口必须回到主线程（sync 命令里直接 build 会堵住消息泵）
    let _ = app.run_on_main_thread(move || {
        if on {
            build_float(&app_t);
        } else if let Some(w) = app_t.get_webview_window(FLOAT_LABEL) {
            let _ = w.close();
        }
    });
    let _ = app.emit_to(MAIN_LABEL, EVENT_FLOAT_CHANGED, on);
}

#[tauri::command]
pub async fn todo_float_set(app: AppHandle, on: bool) -> Result<bool, String> {
    crate::license::gate()?;
    set_float(&app, on);
    Ok(on)
}

/// 采一下悬浮窗四周的桌面/窗口亮度，决定面板用浅色玻璃还是深色玻璃。
/// 前端每 2 秒问一次，换壁纸、挪到深色终端上面都能跟着变。
#[tauri::command]
pub fn todo_probe_tone(app: AppHandle) -> String {
    let Some(w) = app.get_webview_window(FLOAT_LABEL) else {
        return "light".into();
    };
    let (Ok(pos), Ok(size)) = (w.outer_position(), w.outer_size()) else {
        return "light".into();
    };
    let (x, y, wd, ht) = (pos.x, pos.y, size.width as i32, size.height as i32);
    // 只取窗口外侧的点，别采到面板自己
    let pts = [
        (x + wd / 2, y + ht + 16),
        (x + wd / 4, y + ht + 44),
        (x - 16, y + ht / 2),
        (x - 40, y + ht / 2),
    ];
    match sample_luma(&pts) {
        Some(luma) if luma >= 138.0 => "light".into(),
        Some(_) => "dark".into(),
        None => "light".into(),
    }
}

/// 几个点的平均亮度（0-255）；全部取不到时返回 None。
#[cfg(target_os = "windows")]
fn sample_luma(pts: &[(i32, i32)]) -> Option<f32> {
    use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let mut sum = 0.0f32;
        let mut n = 0.0f32;
        for &(x, y) in pts {
            let c = GetPixel(hdc, x, y);
            // CLR_INVALID：点跑到屏幕外或者取不到
            if c.0 == u32::MAX {
                continue;
            }
            let r = (c.0 & 0xFF) as f32;
            let g = ((c.0 >> 8) & 0xFF) as f32;
            let b = ((c.0 >> 16) & 0xFF) as f32;
            sum += 0.299 * r + 0.587 * g + 0.114 * b;
            n += 1.0;
        }
        let _ = ReleaseDC(None, hdc);
        if n == 0.0 {
            None
        } else {
            Some(sum / n)
        }
    }
}

fn build_float(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(FLOAT_LABEL) {
        let _ = w.show();
        return;
    }
    match WebviewWindowBuilder::new(app, FLOAT_LABEL, WebviewUrl::App("todofloat.html".into()))
        // 关掉 webview 自带的 devtools：否则右键菜单里的「检查」能直接进调试器
        .devtools(false)
        .title("")
        .inner_size(FLOAT_W, FLOAT_H)
        .decorations(false)
        .resizable(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .visible(false)
        .build()
    {
        Ok(win) => {
            #[cfg(target_os = "windows")]
            if let Ok(h) = win.hwnd() {
                apply_glass(h.0 as isize);
            }
            place_float_top_right(&win);
            // 先不显示：页面排好版会自己调高度再 show，否则会先按默认高度闪一下。
            // 万一页面没跑起来，1.5 秒后兜底显示出来。
            let fallback = win.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                if !fallback.is_visible().unwrap_or(true) {
                    let _ = fallback.show();
                }
            });
        }
        Err(e) => eprintln!("创建待办悬浮窗失败: {e}"),
    }
}

/// 摆到当前屏幕工作区的右上角（用物理像素算，125% / 150% 缩放下也不会偏）。
fn place_float_top_right(win: &tauri::WebviewWindow) {
    let scale = win.scale_factor().unwrap_or(1.0);
    let (sx, sy, sw, _sh) = crate::monitor_from_point();
    let pw = (FLOAT_W * scale).round().max(180.0) as i32;
    let ph = (FLOAT_H * scale).round().max(160.0) as i32;
    let margin = (FLOAT_MARGIN * scale).round().max(8.0) as i32;
    let x = sx + sw - pw - margin;
    let y = sy + margin;
    let _ = win.set_position(tauri::PhysicalPosition::new(x, y));
    let _ = win.set_size(tauri::PhysicalSize::new(pw as u32, ph as u32));
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WinCompAttrData {
    attrib: u32,
    data: *const c_void,
    size: usize,
}

#[link(name = "user32")]
extern "system" {
    // 未公开 API，但 Win10/11 一直在用；返回 0 表示系统不支持
    fn SetWindowCompositionAttribute(hwnd: *mut c_void, data: *mut WinCompAttrData) -> i32;
}

/// 系统级毛玻璃：acrylic 优先，老系统退回 blur；顺带给 Win11 加上窗口圆角。
fn apply_glass(hwnd: isize) {
    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
    const DWMWA_WINDOW_CORNER_PREFERENCE: i32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    const DWMWA_BORDER_COLOR: i32 = 34;
    const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

    unsafe {
        let h = windows::Win32::Foundation::HWND(hwnd as *mut _);

        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            h,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(DWMWA_WINDOW_CORNER_PREFERENCE),
            &DWMWCP_ROUND as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        // 去掉系统给无边框窗口描的那 1px 白边，否则四周会有一圈白光
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            h,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(DWMWA_BORDER_COLOR),
            &DWMWA_COLOR_NONE as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        // 系统这一层只留「模糊」，着色压到很低（A=0x20 约 12% 白）；
        // 卡片本身的深浅、透明度全部交给页面 CSS，才能做到真透明
        for state in [ACCENT_ENABLE_ACRYLICBLURBEHIND, ACCENT_ENABLE_BLURBEHIND] {
            let policy = AccentPolicy {
                accent_state: state,
                accent_flags: 0,
                gradient_color: 0x20F5F4F2,
                animation_id: 0,
            };
            let mut data = WinCompAttrData {
                attrib: WCA_ACCENT_POLICY,
                data: &policy as *const AccentPolicy as *const c_void,
                size: std::mem::size_of::<AccentPolicy>(),
            };
            if SetWindowCompositionAttribute(hwnd as *mut c_void, &mut data) != 0 {
                break;
            }
        }
    }
}

// ------------------------------------------------------------------
// 跨日：0 点后自动换成新一天的待办
// ------------------------------------------------------------------

pub fn local_today() -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay)
}

/// 当前本地时间 "HH:MM"，和配置里的提醒时间点同格式，可直接字符串比较。
fn local_hm() -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

/// 当前本地时间 "HH:MM:SS"，只用于提醒日志
fn local_hms() -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
}

/// 提醒相关的诊断日志：写到 %TEMP%\dpt-remind.log，追加，不阻塞（失败也不管）
fn remind_log(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("dpt-remind.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{} {}", local_hms(), msg);
    }
}

/// 今天还有多少条没勾完的待办。
/// 返回 None = 这轮查不到（未激活 / 网络异常），调用方跳过本次提醒、下轮再试。
async fn undone_today(app: &AppHandle) -> Option<usize> {
    if !crate::license::is_licensed(&app.state::<crate::license::LicenseState>()) {
        remind_log("skip: not licensed");
        return None;
    }
    let code = match license_code(app) {
        Ok(c) => c,
        Err(e) => {
            remind_log(&format!("skip: no code ({e})"));
            return None;
        }
    };
    let day = local_today();
    let body = json!({ "code": code, "from": day, "to": day });
    let v = match post(app, "/api/todo/list", body).await {
        Ok(v) => v,
        Err(e) => {
            remind_log(&format!("list failed: {e}"));
            return None;
        }
    };
    let Some(items) = v["items"].as_array() else {
        remind_log(&format!("list bad shape: {v}"));
        return None;
    };
    let undone = items
        .iter()
        .filter(|it| it["done"].as_bool() != Some(true))
        .count();
    remind_log(&format!("list ok: total={} undone={undone}", items.len()));
    Some(undone)
}

/// 到点唤醒：把主窗口（悬浮球）叫到前台，再让前端弹一条「还有 N 项待办没完成」的提醒气泡。
fn wake_for_remind(app: &AppHandle, n: usize) {
    let Some(w) = app.get_webview_window(MAIN_LABEL) else {
        remind_log("wake: main window not found");
        return;
    };
    if w.is_minimized().unwrap_or(false) {
        let _ = w.unminimize();
    }
    let _ = w.show();
    let _ = w.set_focus();
    match w.emit("todo-remind", n) {
        Ok(_) => remind_log(&format!("wake: emitted todo-remind n={n}")),
        Err(e) => remind_log(&format!("wake: emit failed {e}")),
    }
}

/// 每 20 秒被调用一次：到了配置的提醒时间、当天还没提醒过、且有未完成待办，就唤醒。
/// 只比 "HH:MM" 字符串，所以电脑睡眠错过整点后再醒来也会补一次（一天一次）。
/// 查询放到 tokio 任务里做，巡检线程本身绝不阻塞（避免卡住/panic 把线程弄死）。
fn check_remind(app: &AppHandle, today: &str, last: &std::sync::Arc<std::sync::Mutex<String>>) {
    let (on, at) = {
        let state = app.state::<crate::AppState>();
        let cfg = state.config.lock().unwrap();
        (cfg.todo_remind_on, cfg.todo_remind_at.clone())
    };
    if !on || at.is_empty() || local_hm().as_str() < at.as_str() {
        return;
    }
    let key = format!("{today} {at}");
    {
        // 同一天同一个时间点只提醒一次；把时间点也记进 key，改过时间就按新时间重新算
        let mut g = last.lock().unwrap();
        if *g == key {
            return;
        }
        *g = key;
    }
    remind_log(&format!("due at {at}, querying"));
    let app2 = app.clone();
    let last2 = last.clone();
    tauri::async_runtime::spawn(async move {
        match undone_today(&app2).await {
            Some(0) => return,
            Some(n) => wake_for_remind(&app2, n),
            // 查不到（未激活 / 网络异常）：放开占位，20 秒后重试
            None => {
                *last2.lock().unwrap() = String::new();
            }
        }
    });
}

/// 前端诊断日志（临时排障用）：写进同一份 dpt-remind.log，确认提醒事件有没有到前端
#[tauri::command]
pub fn ui_log(msg: String) {
    remind_log(&format!("ui: {msg}"));
}

/// 启动时调用一次：按配置决定要不要直接拉起悬浮窗，并开启跨日巡检。
pub fn start(app: &AppHandle) {
    let on = app.state::<crate::AppState>().config.lock().unwrap().todo_float;
    if on && crate::license::is_licensed(&app.state::<crate::license::LicenseState>()) {
        // 在 setup 里直接 build 也能成，但统一走主线程队列，避免和主窗口初始化抢消息泵
        let app_t = app.clone();
        let _ = app.run_on_main_thread(move || build_float(&app_t));
    }
    let app_t = app.clone();
    std::thread::spawn(move || {
        let mut last = local_today();
        {
            // 启动自检日志：确认巡检线程起来了、读到的时间点是什么
            let state = app_t.state::<crate::AppState>();
            let cfg = state.config.lock().unwrap();
            remind_log(&format!(
                "watch started: on={} at={} today={last}",
                cfg.todo_remind_on, cfg.todo_remind_at
            ));
        }
        // 上一次已经提醒过的日期：同一天只提醒一次（跨线程共享）
        let reminded = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        loop {
            // 20 秒一轮：跨过 0 点最多 20 秒后换新一天；睡眠休眠唤醒后也能立刻纠偏
            std::thread::sleep(Duration::from_secs(20));
            let now = local_today();
            if now != last {
                let _ = app_t.emit_to(FLOAT_LABEL, EVENT_DAY_CHANGED, now.clone());
                let _ = app_t.emit_to(MAIN_LABEL, EVENT_DAY_CHANGED, now.clone());
                last = now.clone();
            }
            check_remind(&app_t, &now, &reminded);
        }
    });
}

