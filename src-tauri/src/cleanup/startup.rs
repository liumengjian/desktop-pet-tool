//! 启动项管理：注册表 Run 项 + 「启动」文件夹。
//!
//! 只做两件事：
//! - 扫描：读 Run 键、启动文件夹，顺带读出文件版本信息里的发行商，用来区分系统组件和第三方程序；
//! - 启用 / 禁用：写 `Explorer\StartupApproved` 状态位，和任务管理器用的是同一套机制，
//!   不删除注册表值、不移动快捷方式，随时可以恢复。
//!
//! 仍然是纯 std + windows crate，不引入新依赖。

use super::{expand, is_admin, wide};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::WIN32_ERROR;
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_32KEY,
    KEY_WOW64_64KEY, REG_BINARY, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ,
    REG_VALUE_TYPE,
};

const RUN_USER: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_MACHINE: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run";
const APPROVED_USER: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved";
const APPROVED_MACHINE: &str =
    "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved";

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub exe: String,
    pub args: String,
    pub publisher: String,
    pub desc: String,
    /// run-user / run-machine / run-machine32 / folder-user / folder-machine
    pub source: String,
    /// user / machine
    pub scope: String,
    pub enabled: bool,
    /// 系统组件（Windows 目录或微软签名）
    pub system: bool,
    /// keep / optional / off
    pub level: String,
    /// system / security / vendor / updater / broken / app
    pub reason: String,
    pub needs_admin: bool,
    pub missing: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct StartupReport {
    pub items: Vec<StartupItem>,
    pub admin: bool,
}

// ============== 注册表 ==============

fn open_key(root: HKEY, path: &str, extra: REG_SAM_FLAGS) -> Option<HKEY> {
    let w = wide(path);
    let mut hk = HKEY::default();
    let res = unsafe { RegOpenKeyExW(root, PCWSTR(w.as_ptr()), None, KEY_READ | extra, &mut hk) };
    if res.is_err() {
        None
    } else {
        Some(hk)
    }
}

/// 枚举一个键下的字符串值，返回（名称，展开环境变量后的数据）。
fn enum_string_values(hk: HKEY) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut name_buf = [0u16; 512];
        let mut name_len = name_buf.len() as u32;
        let mut data_buf = vec![0u8; 16 * 1024];
        let mut data_len = data_buf.len() as u32;
        let mut ty = REG_VALUE_TYPE::default();
        let res = unsafe {
            RegEnumValueW(
                hk,
                idx,
                Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty as *mut REG_VALUE_TYPE as *mut u32),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if res.is_err() {
            break;
        }
        idx += 1;
        if name_len == 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
            continue;
        }
        let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let n = (data_len as usize).min(data_buf.len());
        let s = unsafe {
            std::slice::from_raw_parts(data_buf.as_ptr() as *const u16, n / 2)
        };
        let s = String::from_utf16_lossy(s);
        let s = s.trim_end_matches('\0').trim().to_string();
        if s.is_empty() {
            continue;
        }
        out.push((name, expand(&s).to_string_lossy().into_owned()));
    }
    out
}

fn query_binary(hk: HKEY, name: &str) -> Option<Vec<u8>> {
    let wn = wide(name);
    let mut buf = vec![0u8; 64];
    let mut ty = REG_VALUE_TYPE::default();
    let mut cb = buf.len() as u32;
    let res = unsafe {
        RegQueryValueExW(
            hk,
            PCWSTR(wn.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut cb),
        )
    };
    if res.is_err() || ty != REG_BINARY {
        return None;
    }
    buf.truncate((cb as usize).min(buf.len()));
    Some(buf)
}

/// StartupApproved 里没有记录 = 启用；首字节奇数 = 已被禁用。
fn approved_enabled(root: HKEY, path: &str, extra: REG_SAM_FLAGS, name: &str) -> bool {
    let Some(hk) = open_key(root, path, extra) else {
        return true;
    };
    let enabled = match query_binary(hk, name) {
        Some(v) if !v.is_empty() => v[0] & 1 == 0,
        _ => true,
    };
    unsafe {
        let _ = RegCloseKey(hk);
    }
    enabled
}

fn filetime_now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    secs * 10_000_000 + 116_444_736_000_000_000
}

fn write_approved(
    root: HKEY,
    path: &str,
    name: &str,
    enable: bool,
    extra: REG_SAM_FLAGS,
) -> Result<(), String> {
    let wpath = wide(path);
    let mut hk = HKEY::default();
    let res = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(wpath.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | extra,
            None,
            &mut hk,
            None,
        )
    };
    if res.is_err() {
        return Err(format!("无法写入启动项状态（错误码 {}）", res.0));
    }
    let mut data = vec![0u8; 12];
    if enable {
        data[0] = 0x02;
    } else {
        data[0] = 0x03;
        data[4..12].copy_from_slice(&filetime_now().to_le_bytes());
    }
    let wn = wide(name);
    let ok: WIN32_ERROR =
        unsafe { RegSetValueExW(hk, PCWSTR(wn.as_ptr()), None, REG_BINARY, Some(&data)) };
    unsafe {
        let _ = RegCloseKey(hk);
    }
    if ok.is_err() {
        return Err(format!("写入启动项状态失败（错误码 {}）", ok.0));
    }
    Ok(())
}

// ============== 文件信息 ==============

fn trim_nul(buf: &[u16]) -> String {
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n]).trim().to_string()
}

unsafe fn version_string(block: &[u8], key: &str) -> String {
    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let mut translations = [(0x0409u16, 0x04b0u16)];
    let sub = wide("\\VarFileInfo\\Translation");
    if VerQueryValueW(
        block.as_ptr() as *const _,
        PCWSTR(sub.as_ptr()),
        &mut ptr,
        &mut len,
    )
    .as_bool()
        && len >= 4
        && !ptr.is_null()
    {
        let words = std::slice::from_raw_parts(ptr as *const u16, (len as usize) / 2);
        translations = [(words[0], words[1])];
    }
    for (lang, cp) in translations {
        let sub = wide(&format!(
            "\\StringFileInfo\\{:04x}{:04x}\\{}",
            lang, cp, key
        ));
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(
            block.as_ptr() as *const _,
            PCWSTR(sub.as_ptr()),
            &mut ptr,
            &mut len,
        )
        .as_bool()
            && len > 0
            && !ptr.is_null()
        {
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(
                ptr as *const u16,
                len as usize,
            ));
            let s = s.trim_end_matches('\0').trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    String::new()
}

/// 读可执行文件的（发行商，文件说明）。
fn file_info(path: &Path) -> (String, String) {
    if !path.is_file() {
        return (String::new(), String::new());
    }
    let w = wide(&path.to_string_lossy());
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None);
        if size == 0 {
            return (String::new(), String::new());
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, size, buf.as_mut_ptr() as *mut _).is_err() {
            return (String::new(), String::new());
        }
        (
            version_string(&buf, "CompanyName"),
            version_string(&buf, "FileDescription"),
        )
    }
}

// ============== 命令行 / 快捷方式 ==============

fn split_command(raw: &str) -> (String, String) {
    let s = raw.trim();
    if s.is_empty() {
        return (String::new(), String::new());
    }
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
        }
    }
    let lower = s.to_ascii_lowercase();
    if let Some(pos) = lower.find(".exe") {
        let end = pos + 4;
        return (s[..end].to_string(), s[end..].trim().to_string());
    }
    match s.find(' ') {
        Some(i) => (s[..i].to_string(), s[i + 1..].trim().to_string()),
        None => (s.to_string(), String::new()),
    }
}

struct ComGuard {
    ready: bool,
}

impl ComGuard {
    fn new() -> Self {
        let ready = unsafe {
            use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok()
        };
        ComGuard { ready }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.ready {
            unsafe {
                use windows::Win32::System::Com::CoUninitialize;
                CoUninitialize();
            }
        }
    }
}

/// 解析 .lnk，返回（目标，参数）。解析失败返回 None。
fn resolve_link(path: &Path) -> Option<(String, String)> {
    use windows::core::Interface;
    use windows::Win32::System::Com::{
        CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let w = wide(&path.to_string_lossy());
        persist.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let target = trim_nul(&buf);
        if target.is_empty() {
            return None;
        }
        let mut abuf = [0u16; 1024];
        let args = match link.GetArguments(&mut abuf) {
            Ok(_) => trim_nul(&abuf),
            Err(_) => String::new(),
        };
        Some((target, args))
    }
}

fn read_url_file(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|l| l.trim().strip_prefix("URL=").map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
}

// ============== 分类 / 建议 ==============

fn windows_dir() -> String {
    std::env::var("SystemRoot")
        .or_else(|_| std::env::var("WINDIR"))
        .unwrap_or_else(|_| "C:\\Windows".to_string())
}

fn under_windows(exe: &str) -> bool {
    let exe = exe.to_ascii_lowercase();
    let win = format!("{}\\", windows_dir().trim_end_matches('\\').to_ascii_lowercase());
    exe.starts_with(&win)
}

fn contains_any(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| hay.contains(n))
}

fn recommend(
    name: &str,
    exe: &str,
    publisher: &str,
    missing: bool,
    system: bool,
) -> (&'static str, &'static str) {
    if missing {
        return ("off", "broken");
    }
    if system {
        return ("keep", "system");
    }
    let hay = format!("{} {}", name, exe).to_ascii_lowercase();
    let pub_l = publisher.to_ascii_lowercase();
    if contains_any(
        &hay,
        &[
            "defender",
            "securityhealth",
            "huorong",
            "火绒",
            "360safe",
            "360tray",
            "qhsafe",
            "kav",
            "avp",
            "nortonsecurity",
        ],
    ) || contains_any(
        &pub_l,
        &[
            "kaspersky",
            "eset",
            "avast",
            "avg technologies",
            "bitdefender",
            "mcafee",
            "norton",
            "symantec",
            "trend micro",
            "qihoo",
            "火绒",
            "360.cn",
        ],
    ) {
        return ("keep", "security");
    }
    if contains_any(
        &pub_l,
        &[
            "realtek",
            "intel corporation",
            "nvidia",
            "advanced micro devices",
            "amd",
            "logitech",
            "synaptics",
            "elantech",
            "qualcomm",
            "mediatek",
            "cirrus logic",
            "conexant",
            "broadcom",
            "dolby",
            "waves audio",
            "fortemedia",
        ],
    ) {
        return ("keep", "vendor");
    }
    if contains_any(
        &hay,
        &[
            "update",
            "updater",
            "upgrade",
            "jusched",
            "sunjava",
            "quicktime task",
            "adobe gc",
            "acrobat assistant",
            "adobearm",
            "驱动人生",
            "驱动精灵",
        ],
    ) {
        return ("off", "updater");
    }
    ("optional", "app")
}

// ============== 扫描 ==============

fn push_item(
    name: String,
    command: String,
    source: &str,
    scope: &str,
    enabled: bool,
    out: &mut Vec<StartupItem>,
) {
    let (exe, args) = split_command(&command);
    let exe_path = PathBuf::from(&exe);
    let is_file = !exe.is_empty() && exe_path.is_file();
    let (publisher, desc) = if is_file {
        file_info(&exe_path)
    } else {
        (String::new(), String::new())
    };
    let system = !exe.is_empty() && (under_windows(&exe) || publisher.to_lowercase().contains("microsoft"));
    // 只有「看起来是本地绝对路径、但文件不在了」才算失效；URL / 裸命令名不算
    let missing = !exe.is_empty() && exe_path.is_absolute() && !is_file;
    let (level, reason) = recommend(&name, &exe, &publisher, missing, system);
    out.push(StartupItem {
        id: format!("{}|{}", source, name),
        name,
        command,
        exe,
        args,
        publisher,
        desc,
        source: source.to_string(),
        scope: scope.to_string(),
        enabled,
        system,
        level: level.to_string(),
        reason: reason.to_string(),
        needs_admin: scope == "machine",
        missing,
    });
}

#[allow(clippy::too_many_arguments)]
fn collect_run(
    root: HKEY,
    key_path: &str,
    approved_path: &str,
    key_extra: REG_SAM_FLAGS,
    approved_extra: REG_SAM_FLAGS,
    source: &str,
    scope: &str,
    cancel: &AtomicBool,
    out: &mut Vec<StartupItem>,
) {
    let Some(hk) = open_key(root, key_path, key_extra) else {
        return;
    };
    for (name, command) in enum_string_values(hk) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let enabled = approved_enabled(root, approved_path, approved_extra, &name);
        push_item(name, command, source, scope, enabled, out);
    }
    unsafe {
        let _ = RegCloseKey(hk);
    }
}

fn startup_dirs() -> Vec<(bool, PathBuf)> {
    let mut out = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        out.push((
            false,
            PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"),
        ));
    }
    let common = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_string());
    out.push((
        true,
        PathBuf::from(common).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"),
    ));
    out
}

fn collect_folder(
    common: bool,
    dir: &Path,
    cancel: &AtomicBool,
    out: &mut Vec<StartupItem>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let (root, source, scope, approved_path, approved_extra) = if common {
        (
            HKEY_LOCAL_MACHINE,
            "folder-machine",
            "machine",
            format!("{}\\StartupFolder", APPROVED_MACHINE),
            KEY_WOW64_64KEY,
        )
    } else {
        (
            HKEY_CURRENT_USER,
            "folder-user",
            "user",
            format!("{}\\StartupFolder", APPROVED_USER),
            REG_SAM_FLAGS(0),
        )
    };
    let mut entries: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            let n = p.file_name().map(|s| s.to_string_lossy().to_lowercase());
            !matches!(n.as_deref(), Some("desktop.ini"))
        })
        .collect();
    entries.sort();
    for path in entries {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let ext = path
            .extension()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let command = if ext == "lnk" {
            match resolve_link(&path) {
                Some((target, args)) => {
                    if args.is_empty() {
                        target
                    } else {
                        format!("\"{}\" {}", target, args)
                    }
                }
                None => path.to_string_lossy().into_owned(),
            }
        } else if ext == "url" {
            read_url_file(&path).unwrap_or_else(|| path.to_string_lossy().into_owned())
        } else {
            path.to_string_lossy().into_owned()
        };
        let enabled = approved_enabled(root, &approved_path, approved_extra, &name);
        push_item(name, command, source, scope, enabled, out);
    }
}

pub fn scan(cancel: &AtomicBool) -> StartupReport {
    let _com = ComGuard::new();
    let mut items = Vec::new();
    collect_run(
        HKEY_CURRENT_USER,
        RUN_USER,
        &format!("{}\\Run", APPROVED_USER),
        REG_SAM_FLAGS(0),
        REG_SAM_FLAGS(0),
        "run-user",
        "user",
        cancel,
        &mut items,
    );
    collect_run(
        HKEY_LOCAL_MACHINE,
        RUN_MACHINE,
        &format!("{}\\Run", APPROVED_MACHINE),
        KEY_WOW64_64KEY,
        KEY_WOW64_64KEY,
        "run-machine",
        "machine",
        cancel,
        &mut items,
    );
    collect_run(
        HKEY_LOCAL_MACHINE,
        RUN_MACHINE,
        &format!("{}\\Run32", APPROVED_MACHINE),
        KEY_WOW64_32KEY,
        KEY_WOW64_64KEY,
        "run-machine32",
        "machine",
        cancel,
        &mut items,
    );
    for (common, dir) in startup_dirs() {
        collect_folder(common, &dir, cancel, &mut items);
    }
    // 系统类在前，其次按建议等级，同级按名称
    items.sort_by_key(|i| {
        let rank = match i.level.as_str() {
            "keep" => 0,
            "optional" => 1,
            _ => 2,
        };
        (rank, !i.system, i.name.to_lowercase())
    });
    StartupReport {
        items,
        admin: is_admin(),
    }
}

/// 启用 / 禁用某个启动项。只写 StartupApproved 状态位，不改原始项。
pub fn set_enabled(id: &str, enable: bool) -> Result<StartupReport, String> {
    let report = scan(&AtomicBool::new(false));
    let item = report
        .items
        .iter()
        .find(|i| i.id == id)
        .cloned()
        .ok_or_else(|| "启动项已变化，请重新扫描".to_string())?;
    if item.scope == "machine" && !is_admin() {
        return Err("修改所有用户的启动项需要管理员权限".to_string());
    }
    let (root, key_path, extra) = match item.source.as_str() {
        "run-user" => (
            HKEY_CURRENT_USER,
            format!("{}\\Run", APPROVED_USER),
            REG_SAM_FLAGS(0),
        ),
        "run-machine" => (
            HKEY_LOCAL_MACHINE,
            format!("{}\\Run", APPROVED_MACHINE),
            KEY_WOW64_64KEY,
        ),
        "run-machine32" => (
            HKEY_LOCAL_MACHINE,
            format!("{}\\Run32", APPROVED_MACHINE),
            KEY_WOW64_64KEY,
        ),
        "folder-user" => (
            HKEY_CURRENT_USER,
            format!("{}\\StartupFolder", APPROVED_USER),
            REG_SAM_FLAGS(0),
        ),
        "folder-machine" => (
            HKEY_LOCAL_MACHINE,
            format!("{}\\StartupFolder", APPROVED_MACHINE),
            KEY_WOW64_64KEY,
        ),
        _ => return Err("未知的启动项来源".to_string()),
    };
    write_approved(root, &key_path, &item.name, enable, extra)?;
    Ok(scan(&AtomicBool::new(false)))
}
