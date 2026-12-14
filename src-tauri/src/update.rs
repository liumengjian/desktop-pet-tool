// 应用自动更新：查版本、下载、安装，以及「每天固定时间」的定时触发。
//
// 分发方式：安装包与 latest.json 一起放 COS，客户端只认一个静态地址
// （见 tauri.conf.json > plugins.updater.endpoints）。签名公钥同样写在配置里，
// 私钥只留在发版机的 ~/.tauri/dpt-updater.key —— 私钥丢了，已装用户就再也收不到更新。
//
// 三条不能妥协的行为：
// 1. 绝不静默安装：程序要被关闭重启，正在转换的文档会中断，必须先让用户点「立即更新」。
// 2. 每天固定时间只查一次；用户那个点不开机就靠「距上次检查超过 24h 补查」兜住。
// 3. 断网、COS 挂了、签名不对都只写日志，不弹错误打扰用户（手动点的那次除外）。

use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_updater::UpdaterExt;

use crate::i18n;

/// 每天固定检查的时刻（本地时间，24 小时制）。要改时间只改这里。
const DAILY_CHECK_HOUR: u32 = 10;
/// 距上次检查超过这么久，启动后就补查一次（秒）
const CATCH_UP_SECS: i64 = 24 * 60 * 60;
/// 启动补查前的等待，避开启动期的一堆初始化（秒）
const STARTUP_DELAY_SECS: u64 = 90;
/// 有文档任务在跑时的重试次数与间隔（12 次 × 5 分钟 = 最多等 1 小时）
const BUSY_RETRIES: u32 = 12;
const BUSY_RETRY_SECS: u64 = 300;

/// 手动下载入口：发版脚本会把同一份安装包另存到这个固定对象名，
/// 用户在自动更新失败（被杀软拦、安装被取消）时可以直接下载。
pub const MANUAL_DOWNLOAD_URL: &str =
    "https://prina-1413661498.cos.ap-shanghai.myqcloud.com/desktop-pet-tool/update/latest/dpt-setup-latest.exe";

/// 同一时刻只允许一条检查/下载流程在跑。
#[derive(Default)]
pub struct UpdateState {
    running: std::sync::atomic::AtomicBool,
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 精灵球上的气泡提示（复用前端现成的 float-toast 通道）
fn toast(app: &AppHandle, msg: impl Into<String>) {
    let _ = app.emit_to("main", "float-toast", msg.into());
}

/// 下载进度：单独一条通道，前端用「常驻气泡、不断刷新文字」的方式显示，不自动消失
fn progress(app: &AppHandle, msg: String) {
    let _ = app.emit_to("main", "update-progress", msg);
}

fn docs_busy(app: &AppHandle) -> bool {
    app.try_state::<crate::docs::DocsState>()
        .map(|s| s.running.load(Ordering::SeqCst))
        .unwrap_or(false)
}

/// 文档转换进行中就等一等再弹窗，别在半路把程序关掉
fn wait_docs_idle(app: &AppHandle) {
    for _ in 0..BUSY_RETRIES {
        if !docs_busy(app) {
            return;
        }
        std::thread::sleep(Duration::from_secs(BUSY_RETRY_SECS));
    }
}

// ============== 上次检查时间（存在 config.json 里，供「启动补查」判断） ==============
fn read_last_check(app: &AppHandle) -> i64 {
    app.state::<crate::AppState>()
        .config
        .lock()
        .unwrap()
        .last_update_check
}

fn mark_checked(app: &AppHandle) {
    let state = app.state::<crate::AppState>();
    let snapshot = {
        let mut cfg = state.config.lock().unwrap();
        cfg.last_update_check = now_unix();
        cfg.clone()
    };
    crate::save_config(app, &snapshot);
}

fn take_pending_install(app: &AppHandle) -> String {
    let state = app.state::<crate::AppState>();
    let (pending, snapshot) = {
        let mut cfg = state.config.lock().unwrap();
        let v = cfg.pending_update_version.clone();
        cfg.pending_update_version.clear();
        (v, cfg.clone())
    };
    if !pending.is_empty() {
        crate::save_config(app, &snapshot);
    }
    pending
}

fn set_pending_install(app: &AppHandle, version: &str) {
    let state = app.state::<crate::AppState>();
    let snapshot = {
        let mut cfg = state.config.lock().unwrap();
        cfg.pending_update_version = version.to_string();
        cfg.clone()
    };
    crate::save_config(app, &snapshot);
}

// ============== 确认框 ==============
fn confirm_body(version: &str, notes: Option<&str>) -> String {
    let notes = notes.map(str::trim).filter(|s| !s.is_empty());
    if i18n::is_en() {
        let mut s = format!("A new version {version} is available.");
        if let Some(n) = notes {
            s.push_str("\n\n");
            s.push_str(n);
        }
        s.push_str(
            "\n\nThe app will close and restart to install it. Any document conversion or editing in progress will be interrupted.\n\nUpdate now?",
        );
        s
    } else {
        let mut s = format!("发现新版本 {version}。");
        if let Some(n) = notes {
            s.push_str("\n\n");
            s.push_str(n);
        }
        s.push_str("\n\n更新会关闭并重新启动本程序，正在进行的文档转换或编辑会中断。\n\n是否现在更新？");
        s
    }
}

/// 弹系统确认框。返回 true = 用户点了「立即更新」。
///
/// 只在后台线程调用（`blocking_show` 不能跑在主线程上）。
fn ask_confirm(app: &AppHandle, body: &str) -> bool {
    let mut dialog = app
        .dialog()
        .message(body)
        .title(i18n::t("软件更新", "Software update"))
        .buttons(MessageDialogButtons::OkCancelCustom(
            i18n::t("立即更新", "Update now"),
            i18n::t("稍后", "Later"),
        ));
    if let Some(w) = app.get_webview_window("main") {
        // 球被收进托盘时先亮出来，否则对话框没有宿主，可能落在看不见的位置
        if !w.is_visible().unwrap_or(true) {
            let _ = w.show();
        }
        dialog = dialog.parent(&w);
    }
    dialog.blocking_show()
}

// ============== 主流程 ==============
/// 把插件抛出的英文错误换成用户能看懂的一句话。
///
/// 插件原样抛出底层错误（`Could not fetch a valid release JSON from the remote`），
/// 用户看到只会以为是程序坏了。这里只认最常见的三类，其余保留原文。
fn describe_error(e: &str) -> Option<String> {
    let low = e.to_lowercase();
    if low.contains("valid release json") || low.contains("404") || low.contains("not found") {
        Some(
            i18n::t(
                "服务器上还没有发布更新（或更新源暂时打不开）",
                "No release published on the update server yet",
            )
            .to_string(),
        )
    } else if low.contains("timed out")
        || low.contains("timeout")
        || low.contains("dns")
        || low.contains("connect")
        || low.contains("network")
        || low.contains("certificate")
    {
        Some(
            i18n::t(
                "连不上更新服务器，请检查网络后重试",
                "Cannot reach the update server, check your network",
            )
            .to_string(),
        )
    } else if low.contains("signature") || low.contains("verify") || low.contains("minisign") {
        Some(
            i18n::t(
                "更新包校验不通过，已取消本次更新",
                "Update package failed verification, update cancelled",
            )
            .to_string(),
        )
    } else {
        None
    }
}

async fn run_check(app: AppHandle, manual: bool) -> Result<(), String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let pending = updater.check().await.map_err(|e| e.to_string())?;
    let current = app.package_info().version.to_string();
    mark_checked(&app);

    let Some(update) = pending else {
        if manual {
            toast(
                &app,
                format!(
                    "{}（v{current}）",
                    i18n::t("已是最新版本", "Already up to date")
                ),
            );
        }
        return Ok(());
    };

    let version = update.version.clone();
    if !manual {
        wait_docs_idle(&app);
    }
    if !ask_confirm(&app, &confirm_body(&version, update.body.as_deref())) {
        return Ok(());
    }

    // 记下来：装完重启后靠它自检「到底装上没有」
    set_pending_install(&app, &version);

    let mut downloaded: u64 = 0;
    let mut bucket: u64 = 0;
    let progress_app = app.clone();
    let download_app = app.clone();
    progress(&app, format!("{} 0%", i18n::t("正在下载更新", "Downloading update")));

    let result = update
        .download_and_install(
            move |chunk_len, content_len| {
                downloaded += chunk_len as u64;
                if let Some(total) = content_len {
                    if total > 0 {
                        let pct = (downloaded * 100 / total).min(100);
                        // 每 5% 才刷一次，别让每块数据都去动一次界面
                        if pct / 5 != bucket / 5 {
                            bucket = pct;
                            progress(
                                &progress_app,
                                format!(
                                    "{} {pct}%",
                                    i18n::t("正在下载更新", "Downloading update")
                                ),
                            );
                        }
                    }
                }
            },
            move || {
                progress(
                    &download_app,
                    i18n::t("下载完成，正在安装…", "Downloaded, installing…").to_string(),
                );
            },
        )
        .await;

    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            // 下载/安装没走完：清掉待确认标记，免得下次启动误报「上次更新未完成」
            set_pending_install(&app, "");
            let raw = e.to_string();
            Err(describe_error(&raw).unwrap_or(raw))
        }
    }
}

/// 手动检查：右键菜单「检查更新」。不管结果怎样都要给用户回话。
pub fn check_manually(app: &AppHandle) {
    if app.state::<UpdateState>().running.swap(true, Ordering::SeqCst) {
        toast(
            app,
            i18n::t("正在检查或下载更新，请稍候", "An update task is in progress"),
        );
        return;
    }
    toast(app, i18n::t("正在检查新版本…", "Checking for updates…"));
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = run_check(handle.clone(), true).await {
            eprintln!("[dpt] 检查更新失败: {e}");
            let msg = describe_error(&e).unwrap_or_else(|| {
                format!(
                    "{}：{e}",
                    i18n::t("检查更新失败，请稍后重试", "Update check failed")
                )
            });
            toast(&handle, msg);
        }
        handle
            .state::<UpdateState>()
            .running
            .store(false, Ordering::SeqCst);
    });
}

/// 定时检查：失败只记日志。用户没点过任何东西，就别给他弹错误。
fn check_automatically(app: &AppHandle) {
    if app.state::<UpdateState>().running.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = run_check(handle.clone(), false).await {
            eprintln!("[dpt] 后台检查更新失败（已忽略）: {e}");
        }
        handle
            .state::<UpdateState>()
            .running
            .store(false, Ordering::SeqCst);
    });
}

// ============== 定时器 ==============
fn local_hms() -> (u32, u32, u32) {
    // 不用 chrono：这里只需要「现在几点」，系统 API 足够
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st = unsafe { GetLocalTime() };
    (st.wHour as u32, st.wMinute as u32, st.wSecond as u32)
}

fn secs_until_daily() -> u64 {
    let (h, m, s) = local_hms();
    let now = h as u64 * 3600 + m as u64 * 60 + s as u64;
    let target = DAILY_CHECK_HOUR as u64 * 3600;
    if now < target {
        target - now
    } else {
        86_400 - now + target
    }
}

/// 上次更新装完重启后自检：没变版本说明安装没成功（被杀软拦、用户取消等），
/// 这时候必须明确告诉用户，否则他会以为「已是最新」。
pub fn check_install_result(app: &AppHandle) {
    let pending = take_pending_install(app);
    if pending.is_empty() {
        return;
    }
    let current = app.package_info().version.to_string();
    if pending == current {
        eprintln!("[dpt] 更新成功: v{pending}");
        return;
    }
    eprintln!("[dpt] 更新未生效: 期望 v{pending}，实际 v{current}");
    toast(
        app,
        format!(
            "{}（v{pending}）\n{}",
            i18n::t("上次更新未完成", "Previous update did not finish"),
            MANUAL_DOWNLOAD_URL
        ),
    );
}

/// 启动定时器：一个常驻线程，睡到下一个 DAILY_CHECK_HOUR 就查一次。
pub fn start_scheduler(app: AppHandle) {
    std::thread::spawn(move || {
        // 等前端把事件监听挂上再自检，否则这条提示会发在没人收的时候
        std::thread::sleep(Duration::from_secs(8));
        check_install_result(&app);

        // 启动补查：长时间没查过（比如用户每天 9 点开机、10 点在开会）
        if now_unix().saturating_sub(read_last_check(&app)) >= CATCH_UP_SECS {
            std::thread::sleep(Duration::from_secs(STARTUP_DELAY_SECS));
            check_automatically(&app);
        }
        loop {
            let wait = secs_until_daily();
            std::thread::sleep(Duration::from_secs(wait.max(1)));
            check_automatically(&app);
            // 睡过头落在同一秒里，别连着触发两次
            std::thread::sleep(Duration::from_secs(5));
        }
    });
}
