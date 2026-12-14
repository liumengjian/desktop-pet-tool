//! 授权（激活码 / 许可证）与管理员会话。
//!
//! 流程：安装 → 首次点工具被拦 → 输入激活码 → 请求后端一次 → 后端原子消耗激活码并
//! 用 Ed25519 私钥签一份许可证 → 客户端只用内置公钥验签 + 比对本机指纹 → 落盘。
//! 之后全程离线：启动只读本地许可证，不再联网。
//!
//! 安全边界说明：
//! - 许可证被拷到别的机器 → payload 里的 fp 与本机指纹不符 → 拒绝。
//! - 安装目录整体被拷走 → 许可证不在安装目录（在 ProgramData），新机器无授权。
//! - 激活码被转发 → 后端已记录绑定指纹，换机器激活返回 code_used。

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

/// 后端地址；config.json 里的 apiBase 优先，这里只是默认值
pub const DEFAULT_API_BASE: &str = "http://111.229.133.119:18080";
/// 与 server/init.js 输出的 license_pubkey_hex 一致（只放公钥，私钥永远在服务端）
const LICENSE_PUBKEY_HEX: &str = "993a584f70ecae456e0f98dae69dc14d3a0e9688de401e9e394f83f5d3a25b1a";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LicInfo {
    pub code: String,
    #[serde(rename = "licenseId")]
    pub license_id: u64,
    pub fp: String,
    pub max_major: u32,
    pub activated_at: i64,
}

#[derive(Clone, Debug)]
pub struct AdminSession {
    pub token: String,
    pub username: String,
}

#[derive(Default)]
pub struct LicenseState {
    /// 是否已经从磁盘读过一次
    checked: AtomicBool,
    /// 已授权的许可证信息
    lic: Mutex<Option<LicInfo>>,
    /// 管理员会话（只在内存里，重启即失效）
    admin: Mutex<Option<AdminSession>>,
    /// 有一条「未激活」提示还没被前端取走（前端就绪后主动来取，避免事件发早了丢掉）
    prompt_pending: AtomicBool,
    /// 这条待提示附带的原因（如「激活码已被作废」），没有则为空串
    prompt_reason: Mutex<String>,
}

// ------------------------------------------------------------------
// 命令层闸门
// ------------------------------------------------------------------
//
// 菜单入口（run_tool_menu_item）只是第一道门，真正执行功能的是各个 tauri 命令本身。
// 只要有任何一处能执行 JS（比如被打开 WebView2 远程调试端口），就能绕过菜单直接 invoke，
// 所以每个功能命令内部都要再问一次「本机现在有没有有效许可证」。
//
// 这里用进程内原子量而不是 app.state()：命令签名差异很大（有些连 AppHandle 都没有），
// 逐个加参数要改一百多个签名；而授权状态本来就只有「有 / 没有」两种，全局标志最省事也最统一。
// 同步点在 current() 与 set_lic()，覆盖读盘、激活、复核失效三条全部路径。

static GATE_OPEN: AtomicBool = AtomicBool::new(false);
static GATE_APP: OnceLock<AppHandle> = OnceLock::new();
static GATE_PROMPT_AT: AtomicI64 = AtomicI64::new(0);

/// setup 阶段注入 AppHandle，让闸门被触发时能把「输入激活码」气泡弹出来
pub fn install(app: &AppHandle) {
    let _ = GATE_APP.set(app.clone());
}

fn sync_gate(on: bool) {
    GATE_OPEN.store(on, Ordering::SeqCst);
}

/// 功能命令的第一行：未授权直接返回错误，并顺手把激活气泡弹出来。
pub fn gate() -> Result<(), String> {
    if GATE_OPEN.load(Ordering::SeqCst) {
        return Ok(());
    }
    // 2 秒节流：被脚本连着 invoke 时不要刷出一堆气泡
    let now = now_sec();
    let last = GATE_PROMPT_AT.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 2
        && GATE_PROMPT_AT
            .compare_exchange(last, now, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    {
        if let Some(app) = GATE_APP.get() {
            notify_unlicensed(app);
        }
    }
    Err("未激活：请先在悬浮球旁边输入激活码".to_string())
}

// ------------------------------------------------------------------
// 机器指纹
// ------------------------------------------------------------------

fn now_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 本机指纹：优先 SMBIOS UUID（重装系统、换内存、换 CPU、换硬盘都不变），
/// 虚拟机/固件异常取不到时退回「卷序列号 + 计算机名 + 用户名」组合。
pub fn fingerprint() -> String {
    let raw = match smbios_uuid() {
        Some(u) => format!("smbios:{}", u),
        None => format!(
            "fallback:{}|{}|{}",
            volume_serial(),
            computer_name(),
            std::env::var("USERNAME").unwrap_or_default()
        ),
    };
    let mut h = Sha256::new();
    h.update(b"dpt-fp-v1|");
    h.update(raw.as_bytes());
    let hex = hex::encode(h.finalize());
    hex[..32].to_string()
}

/// 读取原始 SMBIOS 表里 Type 1（System Information）的 UUID 字段。
fn smbios_uuid() -> Option<String> {
    use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

    unsafe {
        let size = GetSystemFirmwareTable(RSMB, 0, None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let got = GetSystemFirmwareTable(RSMB, 0, Some(&mut buf));
        if got == 0 {
            return None;
        }
        // RawSMBIOSData 头 8 字节，之后才是结构表
        let data = &buf[8..got as usize];
        let mut pos = 0usize;
        while pos + 4 <= data.len() {
            let ty = data[pos];
            let len = data[pos + 1] as usize;
            if len < 4 || pos + len > data.len() {
                break;
            }
            if ty == 1 && len >= 0x18 {
                let uuid = &data[pos + 0x08..pos + 0x18];
                let zero = uuid.iter().all(|b| *b == 0);
                let ones = uuid.iter().all(|b| *b == 0xFF);
                if !zero && !ones {
                    let hex: String = uuid.iter().map(|b| format!("{:02x}", b)).collect();
                    return Some(hex);
                }
            }
            // 跳过结构 + 双 0 结尾的字符串区
            let mut p = pos + len;
            while p + 1 < data.len() && !(data[p] == 0 && data[p + 1] == 0) {
                p += 1;
            }
            pos = p + 2;
        }
        None
    }
}

fn volume_serial() -> String {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;

    let root: Vec<u16> = "C:\\".encode_utf16().chain(std::iter::once(0)).collect();
    let mut serial: u32 = 0;
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            None,
            Some(&mut serial as *mut u32),
            None,
            None,
            None,
        )
    };
    if ok.is_ok() {
        format!("{:08X}", serial)
    } else {
        "0".to_string()
    }
}

pub fn computer_name() -> String {
    use windows::core::PWSTR;
    use windows::Win32::System::SystemInformation::{GetComputerNameExW, ComputerNamePhysicalDnsHostname};

    let mut buf = [0u16; 256];
    let mut size = buf.len() as u32;
    let ok = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            Some(PWSTR(buf.as_mut_ptr())),
            &mut size,
        )
    };
    if ok.is_ok() && size > 0 {
        String::from_utf16_lossy(&buf[..size as usize])
    } else {
        String::new()
    }
}

/// 本机内网 IPv4：只做一次 UDP connect 取出口地址，不实际发包、不产生流量。
pub fn lan_ip() -> String {
    use std::net::UdpSocket;
    let s = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    if s.connect("223.5.5.5:53").is_err() {
        return String::new();
    }
    s.local_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default()
}

// ------------------------------------------------------------------
// 许可证验签与落盘
// ------------------------------------------------------------------

fn store_path() -> PathBuf {
    // 全机共享：同一台电脑的不同 Windows 账号不必各激活一次
    let shared = PathBuf::from(r"C:\ProgramData\dpt");
    if std::fs::create_dir_all(&shared).is_ok() {
        return shared.join("license.dat");
    }
    let local = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    let dir = local.join("dpt");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("license.dat")
}

fn verify_token(token: &str, expect_fp: &str) -> Result<LicInfo, String> {
    let body = token
        .strip_prefix("DPT1.")
        .ok_or_else(|| "许可证格式不正确".to_string())?;
    let (payload_b64, sig_b64) = body
        .split_once('.')
        .ok_or_else(|| "许可证格式不正确".to_string())?;

    let payload = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "许可证内容损坏".to_string())?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| "许可证签名损坏".to_string())?;
    if sig_bytes.len() != 64 {
        return Err("许可证签名损坏".to_string());
    }

    let pk_bytes: [u8; 32] = hex::decode(LICENSE_PUBKEY_HEX)
        .map_err(|_| "内置公钥异常".to_string())?
        .try_into()
        .map_err(|_| "内置公钥异常".to_string())?;
    let vk = VerifyingKey::from_bytes(&pk_bytes).map_err(|_| "内置公钥异常".to_string())?;
    let sig = Signature::from_bytes(&{
        let mut a = [0u8; 64];
        a.copy_from_slice(&sig_bytes);
        a
    });
    vk.verify_strict(&payload, &sig)
        .map_err(|_| "许可证签名校验失败".to_string())?;

    let v: Value =
        serde_json::from_slice(&payload).map_err(|_| "许可证内容损坏".to_string())?;

    let fp = v["fp"].as_str().unwrap_or_default();
    if fp != expect_fp {
        return Err("许可证不属于这台电脑".to_string());
    }

    // 大版本锚：maxMajor 之后的大版本需要换发
    let max_major = v["mm"].as_u64().unwrap_or(1) as u32;
    let major = env!("CARGO_PKG_VERSION")
        .split('.')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    if major > max_major {
        return Err(format!("当前版本已超出许可证范围（{} 版）", max_major));
    }

    // ea 为 null 表示永久；有时间戳则校验是否过期
    if let Some(ea) = v["ea"].as_i64() {
        if now_sec() > ea {
            return Err("许可证已过期".to_string());
        }
    }

    Ok(LicInfo {
        code: v["code"].as_str().unwrap_or_default().to_string(),
        license_id: v["lid"].as_u64().unwrap_or(0),
        fp: fp.to_string(),
        max_major,
        activated_at: v["ia"].as_i64().unwrap_or(0),
    })
}

fn load_from_disk() -> Option<LicInfo> {
    let text = std::fs::read_to_string(store_path()).ok()?;
    verify_token(text.trim(), &fingerprint()).ok()
}

/// 读取当前授权状态（首次调用会读盘，之后走缓存）
pub fn current(state: &LicenseState) -> Option<LicInfo> {
    if !state.checked.load(Ordering::Relaxed) {
        let on_disk = load_from_disk();
        // 命令层闸门跟着一起收敛：读盘结果才是「本机是否已授权」的唯一答案
        sync_gate(on_disk.is_some());
        *state.lic.lock().unwrap() = on_disk;
        state.checked.store(true, Ordering::Relaxed);
    }
    state.lic.lock().unwrap().clone()
}

pub fn is_licensed(state: &LicenseState) -> bool {
    current(state).is_some()
}

fn set_lic(app: &AppHandle, info: Option<LicInfo>) {
    // 激活成功 / 复核判定失效，都要立刻同步命令层闸门
    sync_gate(info.is_some());
    let state = app.state::<LicenseState>();
    *state.lic.lock().unwrap() = info;
    state.checked.store(true, Ordering::Relaxed);
    let _ = app.emit("license-changed", ());
}

// ------------------------------------------------------------------
// HTTP
// ------------------------------------------------------------------

pub(crate) fn api_base(app: &AppHandle) -> String {
    let cfg = app.state::<crate::AppState>();
    let base = cfg.config.lock().unwrap().api_base.clone();
    if base.is_empty() {
        DEFAULT_API_BASE.to_string()
    } else {
        base
    }
}

async fn post_json_at(base: &str, path: &str, body: &Value) -> Result<Value, String> {
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&url)
        .json(body)
        .send()
        .await
        .map_err(|e| {
            // 只给一句人话 + 主机地址；reqwest 的整段英文会把气泡撑爆
            let host = reqwest::Url::parse(&url)
                .ok()
                .and_then(|u| u.host_str().map(|h| match u.port() {
                    Some(p) => format!("{}:{}", h, p),
                    None => h.to_string(),
                }))
                .unwrap_or_default();
            let what = if e.is_connect() {
                "连不上激活服务，请确认服务端已启动"
            } else if e.is_timeout() {
                "连接激活服务超时"
            } else {
                "请求激活服务失败"
            };
            format!("{}（{}）", what, host)
        })?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|_| format!("服务器返回异常（HTTP {}）", status))?;
    Ok(v)
}

fn err_of(v: &Value) -> String {
    v["message"]
        .as_str()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "操作失败".to_string())
}

async fn post_json(app: &AppHandle, path: &str, body: &Value) -> Result<Value, String> {
    post_json_at(&api_base(app), path, body).await
}

// ------------------------------------------------------------------
// 激活
// ------------------------------------------------------------------

/// 未授权时的统一提示：直接在球旁边展开「输入激活码」的气泡框，不打开任何窗口。
/// 启动、托盘轮询、读待处理队列等路径都会走到这里，所以绝不能自动开窗。
pub fn notify_unlicensed(app: &AppHandle) {
    notify_unlicensed_msg(app, "");
}

/// 同上，但带一句原因：每日复核发现激活码被作废/解绑时，直接告诉用户为什么回到这一步。
pub fn notify_unlicensed_msg(app: &AppHandle, reason: &str) {
    // 直接在球旁边展开「输入激活码」的气泡框（就是文档复制那个输入气泡），不弹任何窗口。
    let payload = json!({ "mode": "license", "reason": reason });
    // 记一个待取标志：前端可能还没挂上监听，稍后自己来取一次，避免靠延迟重发造成"弹两次"
    let state = app.state::<LicenseState>();
    *state.prompt_reason.lock().unwrap() = reason.to_string();
    state.prompt_pending.store(true, Ordering::SeqCst);
    let _ = app.emit_to("main", "float-activate-input", payload);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit_to("main", "ball-attention", ());
    }
    // 未激活时右键球不再弹菜单，托盘上的「退出」是唯一出口：
    // 程序已经开着却被远程回收（0 点复核）时，托盘图标可能本来是隐藏的，这里强制亮出来。
    if let Some(tray) = app.state::<crate::AppState>().tray.lock().unwrap().as_ref() {
        let _ = tray.set_visible(true);
    }
}

/// 在球边弹「管理员登录」气泡（不弹窗口，样式与其它气泡一致）。
/// 与 notify_unlicensed 的区别：不写 prompt_pending，因为那个标志只对应激活码提示。
pub fn prompt_admin_login(app: &AppHandle) {
    let payload = json!({ "mode": "admin" });
    let _ = app.emit_to("main", "float-activate-input", payload);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.emit_to("main", "ball-attention", ());
    }
}

/// 前端就绪后取一次待提示（取走即清零），只有真的错过事件时才补一次。
/// 返回 `None` 表示没有待提示，否则返回要显示的原因（可能为空串）。
pub fn take_pending_prompt(app: &AppHandle) -> Option<String> {
    let state = app.state::<LicenseState>();
    if !state.prompt_pending.swap(false, Ordering::SeqCst) {
        return None;
    }
    let reason = state.prompt_reason.lock().unwrap().clone();
    Some(reason)
}

pub async fn activate(app: &AppHandle, code: String) -> Result<LicInfo, String> {
    let base = api_base(app);
    let info = activate_at(&base, &code).await?;
    set_lic(app, Some(info.clone()));
    Ok(info)
}

/// 与 UI 无关的激活流程：发请求 → 验签 → 落盘。命令行自检也走这条路径。
pub async fn activate_at(base: &str, code: &str) -> Result<LicInfo, String> {
    let code = code.trim().to_string();
    if code.is_empty() {
        return Err("请输入激活码".to_string());
    }
    let fp = fingerprint();
    let body = json!({
        "code": code,
        "fp": fp,
        "hostname": computer_name(),
        "lanIp": lan_ip(),
        "osUser": std::env::var("USERNAME").unwrap_or_default(),
        "appVersion": env!("CARGO_PKG_VERSION"),
        "machineInfo": {
            "smbios": smbios_uuid().unwrap_or_default(),
            "volume": volume_serial(),
        }
    });

    let v = post_json_at(base, "/api/activate", &body).await?;
    if v["ok"].as_bool() != Some(true) {
        return Err(err_of(&v));
    }
    let token = v["token"].as_str().ok_or_else(|| "服务器未返回许可证".to_string())?;
    let info = verify_token(token, &fp)?;

    let path = store_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, token).map_err(|e| format!("许可证写入失败: {}", e))?;

    Ok(info)
}

/// 删除本地许可证（命令行 --deactivate 用，也给管理员留个本地兜底）
#[allow(dead_code)]
pub fn clear_local(app: &AppHandle) {
    let _ = std::fs::remove_file(store_path());
    set_lic(app, None);
}

// ------------------------------------------------------------------
// 每日静默复核：让「作废 / 解绑」能真正回收已装好的机器
// ------------------------------------------------------------------

/// 复核结论：有效，或「已失效 + 原因」
pub enum CheckResult {
    Valid,
    Invalid(String),
}

/// 与 UI 无关的复核：读本地许可证 → 问服务端这台机器还有没有资格。命令行自检也走这条。
pub async fn checkin_at(base: &str) -> Result<CheckResult, String> {
    let info = load_from_disk().ok_or_else(|| "本机没有可用的许可证".to_string())?;
    let body = json!({
        "code": info.code,
        "fp": fingerprint(),
        "licenseId": info.license_id,
        "appVersion": env!("CARGO_PKG_VERSION"),
    });
    let v = post_json_at(base, "/api/license/checkin", &body).await?;
    if v["ok"].as_bool() == Some(true) {
        return Ok(CheckResult::Valid);
    }
    let code = v["error"].as_str().unwrap_or_default();
    if matches!(code, "code_revoked" | "code_unbound" | "code_moved" | "code_not_found") {
        return Ok(CheckResult::Invalid(err_of(&v)));
    }
    // 其它错误（参数问题、服务端 500 等）不动本地许可证，避免误伤
    Err(err_of(&v))
}

/// 调一次服务端，确认这条码仍然属于这台机器。
///
/// 只有服务端明确判定失效（已作废 / 已解绑 / 已绑到别的机器 / 码不存在）才清掉本地许可证；
/// 网络不通、服务停摆一律当作「这次没查到」，本地继续可用，等下一次复核。
pub async fn checkin(app: &AppHandle) -> Result<(), String> {
    if current(&app.state::<LicenseState>()).is_none() {
        return Ok(());
    }
    match checkin_at(&api_base(app)).await? {
        CheckResult::Valid => Ok(()),
        CheckResult::Invalid(reason) => {
            // 回到「未激活」：删掉本机许可证 → 菜单/托盘只剩「退出」→ 球边弹出激活气泡并说明原因
            let _ = std::fs::remove_file(store_path());
            set_lic(app, None);
            notify_unlicensed_msg(app, &reason);
            Err(reason)
        }
    }
}

/// 每天本地 0 点复核一次；启动 10 秒后再补一次（机器半夜关机也能在下次打开时收敛）。
pub fn start_watch(app: AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        run_check(&app);
        loop {
            // 睡到下一个本地 0 点；系统时钟被改动、休眠唤醒偏晚都无所谓，下一轮自然纠偏
            let wait = secs_to_midnight().clamp(30, 86_400);
            std::thread::sleep(Duration::from_secs(wait));
            run_check(&app);
        }
    });
}

fn run_check(app: &AppHandle) {
    if !is_licensed(&app.state::<LicenseState>()) {
        return;
    }
    let app = app.clone();
    // 交给异步运行时，别在网络请求上卡住调度线程
    tauri::async_runtime::spawn(async move {
        let _ = checkin(&app).await;
    });
}

/// 距离下一个本地 0 点还有多少秒（SystemTime 只给 UTC，这里取 Windows 本地时钟）
fn secs_to_midnight() -> u64 {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st = unsafe { GetLocalTime() };
    let used = (st.wHour as u64) * 3600 + (st.wMinute as u64) * 60 + (st.wSecond as u64);
    86_400 - used
}

// ------------------------------------------------------------------
// 管理员
// ------------------------------------------------------------------

pub fn admin_name(app: &AppHandle) -> Option<String> {
    app.state::<LicenseState>()
        .admin
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.username.clone())
}

pub fn admin_task(app: &AppHandle) -> Option<AdminSession> {
    app.state::<LicenseState>().admin.lock().unwrap().clone()
}

pub async fn admin_login(app: &AppHandle, username: String, password: String) -> Result<String, String> {
    let v = post_json(
        app,
        "/api/admin/login",
        &json!({
            "username": username.trim(),
            "password": password,
            // 供服务端做"本机连续错 3 次锁 10 分钟 / 累计 10 次永久禁止"的判定
            "fp": fingerprint(),
            "hostname": computer_name(),
            "lanIp": lan_ip(),
            "osUser": std::env::var("USERNAME").unwrap_or_default(),
        }),
    )
    .await?;
    if v["ok"].as_bool() != Some(true) {
        return Err(err_of(&v));
    }
    let token = v["token"].as_str().ok_or_else(|| "登录失败".to_string())?.to_string();
    let name = v["username"].as_str().unwrap_or("admin").to_string();
    *app.state::<LicenseState>().admin.lock().unwrap() = Some(AdminSession {
        token,
        username: name.clone(),
    });
    let _ = app.emit("admin-changed", ());
    Ok(name)
}

pub fn admin_logout(app: &AppHandle) {
    if let Some(s) = admin_task(app) {
        // 尽力通知服务端删会话；离线时忽略
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = post_json(&app2, "/api/admin/logout", &json!({ "token": s.token })).await;
        });
    }
    *app.state::<LicenseState>().admin.lock().unwrap() = None;
    let _ = app.emit("admin-changed", ());
}

async fn admin_call(app: &AppHandle, path: &str, mut body: Value) -> Result<Value, String> {
    let token = admin_task(app)
        .map(|s| s.token)
        .ok_or_else(|| "请先登录管理员".to_string())?;
    body["token"] = json!(token);
    let v = post_json(app, path, &body).await?;
    if v["error"].as_str() == Some("unauthorized") {
        *app.state::<LicenseState>().admin.lock().unwrap() = None;
        let _ = app.emit("admin-changed", ());
        return Err("登录已失效，请重新登录".to_string());
    }
    Ok(v)
}

pub async fn admin_list(app: &AppHandle, query: String, status: String) -> Result<Value, String> {
    let v = admin_call(app, "/api/admin/codes/list", json!({ "q": query, "status": status })).await?;
    if v["ok"].as_bool() != Some(true) {
        return Err(err_of(&v));
    }
    Ok(v)
}

pub async fn admin_create(
    app: &AppHandle,
    count: u32,
    holder: String,
    dept: String,
    note: String,
    max_major: u32,
) -> Result<Value, String> {
    let v = admin_call(
        app,
        "/api/admin/codes/create",
        json!({ "count": count, "holder": holder, "dept": dept, "note": note, "maxMajor": max_major }),
    )
    .await?;
    if v["ok"].as_bool() != Some(true) {
        return Err(err_of(&v));
    }
    Ok(v)
}

pub async fn admin_action(app: &AppHandle, action: String, id: u64) -> Result<(), String> {
    let path = match action.as_str() {
        "revoke" => "/api/admin/codes/revoke",
        "rebind" => "/api/admin/codes/rebind",
        _ => return Err("未知操作".to_string()),
    };
    let v = admin_call(app, path, json!({ "id": id })).await?;
    if v["ok"].as_bool() != Some(true) {
        return Err(err_of(&v));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // 由后端真实签发的一条许可证（fp = rusttest00000001），用于验证
    // base64url 报文 + Ed25519 验签 + 指纹比对的整条链路。
    const SAMPLE: &str = "DPT1.eyJ2IjoxLCJsaWQiOjQsImNvZGUiOiJEUFQtN0ZCVC1TWjdaLUdHUVctUjZKWS1SOEpOIiwiZnAiOiJydXN0dGVzdDAwMDAwMDAxIiwibW0iOjEsImlhIjoxNzk2MDIyMDE1LCJlYSI6bnVsbCwiYXBwIjoiZHB0In0.1uUNuGwcbhqa7ZMgT2HIo0OHGhc1VnkJ0VYvfZVGuslARaAEejlSVkXHb0MYliXd1srPuNsLXK4kZZpBgIXOAw";

    #[test]
    fn verifies_server_token() {
        let info = super::verify_token(SAMPLE, "rusttest00000001").expect("应能通过验签");
        assert_eq!(info.max_major, 1);
        assert_eq!(info.license_id, 4);
        assert!(info.code.starts_with("DPT-"));
    }

    #[test]
    fn rejects_other_machine() {
        assert!(super::verify_token(SAMPLE, "othermachine00000").is_err());
    }

    #[test]
    fn rejects_tampered_payload() {
        // 把报文里任意一个字符改掉，签名必须对不上
        let mut chars: Vec<char> = SAMPLE.chars().collect();
        let idx = 20;
        chars[idx] = if chars[idx] == 'A' { 'B' } else { 'A' };
        let bad: String = chars.into_iter().collect();
        assert!(super::verify_token(&bad, "rusttest00000001").is_err());
    }
}
