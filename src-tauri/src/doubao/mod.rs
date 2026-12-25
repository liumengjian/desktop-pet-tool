//! 豆包 CLI 接入：静默下载安装（放到安装目录 data/doubao-cli/<版本>/）→ 扫码登录 → 登录态查询 / 退出登录。
//!
//! 说明：
//! - 豆包 CLI 的 Windows 原生包自带运行时（doubao.exe + 内置 V8 资源），客户端不需要另装 Node。
//! - 安装包直接从豆包官方 CDN 静默下载，不走自有 COS（没有按流量计费）；版本号 / 地址 / SHA-256
//!   全部写死在校验里，不接受远端下发的 latest，官方包与校验值一致才安装。
//! - 所有子进程都用 `CREATE_NO_WINDOW` 启动（见 crate::proc::hide_console），全程不弹 cmd 窗口。
//! - 登录用 `doubao login --qr=png`：stdout 输出 `QR_IMAGE=<临时图片路径>`，读成 data URL 发给前端气泡展示；
//!   登录进程保持存活直到扫码完成（二维码图片会在进程结束时被 CLI 清理）。
//! - 登录态存在 `%LOCALAPPDATA%\doubao_cli`（CLI 自己管理，不支持改目录）。
//!   界面与菜单只展示「已登录 / 未登录」状态，不展示账号 ID、设备 ID 或昵称。
//! - 另外对外提供 `require_login`（翻译 / 聊天前的登录校验）、`run_translation_blocking`
//!   （一次性翻译：独立空目录，返回译文后立即删除会话，不在桌面端留「新对话」）以及
//!   `run_prompt_session_blocking` / `rename_session_blocking` / `delete_session_blocking`
//!   （带 `-c` 续接同一会话、重命名、删除，供聊天复用）。

use base64::Engine as _;
use futures_util::StreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

fn tr(zh: &str, en: &str) -> String {
    crate::i18n::t(zh, en)
}

const VERSION: &str = "2.41.1";
const ROOT_NAME: &str = "doubao-cli-2.41.1-win-x64";
const ZIP_NAME: &str = "doubao-cli-2.41.1-win-x64-signed.zip";
const ZIP_URL: &str =
    "https://lf-flow-web-cdn.doubao.com/obj/flow-doubao/doubao_cli/2.41.1/doubao-cli-2.41.1-win-x64-signed.zip";
const ZIP_SHA256: &str = "dbf4681ffd4ec730d30f5932c6283805623a78985bfce2668a84634d9bd12935";

const EVENT_PROGRESS: &str = "doubao-progress";
const EVENT_LOGIN: &str = "doubao-login";

/// 登录状态缓存：菜单每次右键都读它，避免每次右键都跑一遍 `auth status --verify`（要走网络）
#[derive(Clone, Default)]
pub struct Cache {
    pub installed: bool,
    pub logged_in: bool,
    pub user_id: String,
    pub device_id: String,
    pub checked_at: Option<Instant>,
}

#[derive(Default)]
pub struct DoubaoState {
    pub cache: Mutex<Cache>,
    /// 正在运行的登录进程 PID（取消 / 重新登录时按进程树结束它）
    pub login_pid: Mutex<Option<u32>>,
    pub installing: AtomicBool,
    pub refreshing: AtomicBool,
    /// 登录会话代号：每次发起登录 +1，旧进程退出时据此丢弃过期事件
    pub login_gen: AtomicU32,
    /// ACP 常驻 JSON-RPC 进程；懒启动，断线 / 退出登录时整体结束
    pub acp: Mutex<Option<Arc<AcpProcess>>>,
}

// ------------------------------------------------------------------
// ACP 常驻 JSON-RPC 进程
// ------------------------------------------------------------------

/// 常驻 `doubao acp serve` 进程。stdout 后台读取线程按 JSON-RPC `id` 把响应回送给等待方，
/// `session/update` 里的 `agent_message_chunk` 按会话缓存回复片段。
pub struct AcpProcess {
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    next_id: AtomicU32,
    pending: Mutex<HashMap<u32, mpsc::Sender<Value>>>,
    chunks: Mutex<HashMap<String, String>>,
    broken: AtomicBool,
}

impl AcpProcess {
    fn alive(&self) -> bool {
        if self.broken.load(Ordering::SeqCst) {
            return false;
        }
        match self
            .child
            .lock()
            .unwrap()
            .as_mut()
            .map(|child| child.try_wait())
        {
            Some(Ok(None)) => true,
            _ => false,
        }
    }

    fn stop(&self) {
        self.broken.store(true, Ordering::SeqCst);
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        *self.stdin.lock().unwrap() = None;
        self.pending.lock().unwrap().clear();
    }

    fn handle_message(self: &Arc<Self>, v: Value) {
        if let Some(id) = v.get("id").and_then(|x| x.as_u64()) {
            let id = id as u32;
            let sender = self.pending.lock().unwrap().remove(&id);
            if let Some(sender) = sender {
                let _ = sender.send(v);
            }
            return;
        }

        let method = v.get("method").and_then(|x| x.as_str()).unwrap_or_default();
        if method != "session/update" {
            return;
        }
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        let sid = params
            .get("sessionId")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();
        if sid.is_empty() {
            return;
        }
        let update = params.get("update").cloned().unwrap_or(Value::Null);
        if update.get("sessionUpdate").and_then(|x| x.as_str()) != Some("agent_message_chunk") {
            return;
        }
        let text = update
            .get("content")
            .and_then(|x| x.get("text"))
            .and_then(|x| x.as_str())
            .unwrap_or_default();
        if !text.is_empty() {
            self.chunks
                .lock()
                .unwrap()
                .entry(sid)
                .or_default()
                .push_str(text);
        }
    }
}

impl Drop for AcpProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn start_acp(app: &AppHandle, workdir: &Path) -> Result<Arc<AcpProcess>, String> {
    let exe = exe_path(app);
    if !exe.is_file() {
        return Err(tr("豆包组件尚未安装，请先登录豆包", "Doubao CLI is not installed"));
    }
    std::fs::create_dir_all(workdir).map_err(|e| e.to_string())?;

    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd.current_dir(workdir);
    cmd.args([
        "acp",
        "serve",
        "-C",
        workdir.to_string_lossy().as_ref(),
        "--model",
        "9",
        "--effort",
        "low",
        "--permission-mode",
        "bypass_permissions",
    ]);
    crate::proc::hide_console(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}{}", tr("启动豆包 ACP 失败：", "Failed to start Doubao ACP: "), e))?;
    let stdin = child.stdin.take().ok_or_else(|| tr("ACP 标准输入不可用", "ACP stdin unavailable"))?;
    let stdout = child.stdout.take().ok_or_else(|| tr("ACP 标准输出不可用", "ACP stdout unavailable"))?;

    let proc = Arc::new(AcpProcess {
        child: Mutex::new(Some(child)),
        stdin: Mutex::new(Some(stdin)),
        next_id: AtomicU32::new(0),
        pending: Mutex::new(HashMap::new()),
        chunks: Mutex::new(HashMap::new()),
        broken: AtomicBool::new(false),
    });

    let reader_proc = proc.clone();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        reader_proc.handle_message(v);
                    }
                }
                Err(_) => break,
            }
        }
        reader_proc.broken.store(true, Ordering::SeqCst);
        if let Some(mut child) = reader_proc.child.lock().unwrap().take() {
            let _ = child.kill();
        }
    });

    acp_request(
        &proc,
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "auth": { "terminal": false }
            },
            "clientInfo": { "name": "DPT", "version": env!("CARGO_PKG_VERSION") }
        }),
        Duration::from_secs(15),
    )?;

    Ok(proc)
}

fn ensure_acp(app: &AppHandle, workdir: &Path) -> Result<Arc<AcpProcess>, String> {
    let state = app.state::<DoubaoState>();
    let existing = state.acp.lock().unwrap().clone();
    if let Some(proc) = existing {
        if proc.alive() {
            return Ok(proc);
        }
        proc.stop();
    }
    let proc = start_acp(app, workdir)?;
    *state.acp.lock().unwrap() = Some(proc.clone());
    Ok(proc)
}

fn acp_request(
    proc: &Arc<AcpProcess>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    if proc.broken.load(Ordering::SeqCst) {
        return Err(tr("ACP 进程已断开", "ACP process is disconnected"));
    }
    let id = proc
        .next_id
        .fetch_add(1, Ordering::SeqCst)
        .saturating_add(1);
    let (tx, rx) = mpsc::channel::<Value>();
    proc.pending.lock().unwrap().insert(id, tx);

    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;

    let write_result = (|| -> Result<(), String> {
        let mut stdin = proc.stdin.lock().unwrap();
        let Some(writer) = stdin.as_mut() else {
            return Err("ACP stdin unavailable".to_string());
        };
        writeln!(writer, "{}", line).map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    })();
    if let Err(_e) = write_result {
        proc.broken.store(true, Ordering::SeqCst);
    }

    let resp = rx
        .recv_timeout(timeout)
        .map_err(|_| tr("ACP 请求超时", "ACP request timed out"))?;
    proc.pending.lock().unwrap().remove(&id);

    if let Some(err) = resp.get("error") {
        let message = err
            .get("message")
            .and_then(|x| x.as_str())
            .unwrap_or("ACP error")
            .to_string();
        return Err(message);
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

/// 结束常驻 ACP 进程（退出登录 / 应用退出时调用）。
pub fn stop_acp(app: &AppHandle) {
    let state = app.state::<DoubaoState>();
    let existing = state.acp.lock().unwrap().take();
    if let Some(proc) = existing {
        proc.stop();
    }
}

fn delete_acp_session_inner(proc: &Arc<AcpProcess>, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    let _ = acp_request(
        proc,
        "session/delete",
        json!({ "sessionId": session_id }),
        Duration::from_secs(5),
    );
    let _ = acp_request(
        proc,
        "session/close",
        json!({ "sessionId": session_id }),
        Duration::from_secs(5),
    );
}

/// 删除并关闭 ACP 会话；进程不在时不做任何事。
pub fn close_acp_session_blocking(app: &AppHandle, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    let state = app.state::<DoubaoState>();
    let existing = state.acp.lock().unwrap().clone();
    if let Some(proc) = existing {
        if proc.alive() {
            delete_acp_session_inner(&proc, session_id);
        }
    }
}

/// 通过 ACP 常驻进程发一次聊天提示词。`existing_sid` 存在时先尝试恢复，失败再新建会话。
pub fn run_acp_prompt_blocking(
    app: &AppHandle,
    workdir: &Path,
    existing_sid: Option<&str>,
    prompt: &str,
    timeout: Duration,
) -> Result<PromptReply, String> {
    if prompt.trim().is_empty() {
        return Err(tr("请输入内容", "Input cannot be empty"));
    }
    let proc = ensure_acp(app, workdir)?;

    let mut sid: Option<String> = None;
    let mut is_new = false;
    if let Some(old) = existing_sid.filter(|s| !s.is_empty()) {
        let load = acp_request(
            &proc,
            "session/load",
            json!({
                "sessionId": old,
                "cwd": workdir,
                "additionalDirectories": [],
                "mcpServers": [],
                "systemPrompt": null,
            }),
            Duration::from_secs(15),
        );
        if let Ok(result) = load {
            sid = result
                .get("sessionId")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .or_else(|| Some(old.to_string()));
        }
    }

    if sid.is_none() {
        let result = acp_request(
            &proc,
            "session/new",
            json!({
                "cwd": workdir,
                "additionalDirectories": [],
                "mcpServers": [],
                "context": [],
                "systemPrompt": null,
            }),
            Duration::from_secs(30),
        )?;
        let Some(id) = result
            .get("sessionId")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
        else {
            return Err(tr("ACP 未返回会话 ID", "ACP did not return a session ID"));
        };
        sid = Some(id);
        is_new = true;
    }
    let sid = sid.unwrap();
    proc.chunks.lock().unwrap().remove(&sid);

    acp_request(
        &proc,
        "session/prompt",
        json!({
            "sessionId": sid,
            "prompt": [{ "type": "text", "text": prompt }]
        }),
        timeout,
    )?;

    let text = proc
        .chunks
        .lock()
        .unwrap()
        .remove(&sid)
        .unwrap_or_default();
    if text.trim().is_empty() {
        return Err(tr("豆包没有返回内容，请重试", "Doubao returned no content, please retry"));
    }
    // 只有新会话需要反查一次云端数字 ID；续接会话沿用本地已保存的兜底 ID，避免每条消息再启动一次列表子进程。
    let cli_session_id = if is_new {
        latest_cloud_session_for_cwd(app, workdir).unwrap_or_default()
    } else {
        String::new()
    };
    Ok(PromptReply {
        text,
        session_id: sid,
        cli_session_id,
    })
}

/// 按工作目录反查最近一个云端会话数字 ID；ACP 协议本身不返回可删除的云端 ID。
pub fn latest_cloud_session_for_cwd(app: &AppHandle, cwd: &Path) -> Option<String> {
    if !is_installed(app) {
        return None;
    }
    let exe = exe_path(app);
    let (_, out, _) = run_short(&exe, &["--list", "--limit", "20", "--json"], Duration::from_secs(15)).ok()?;
    let v: Value = serde_json::from_str(&out).ok()?;
    let sessions = v["result"]["sessions"].as_array()?;
    let cwd_str = cwd.to_string_lossy();
    sessions
        .iter()
        .filter(|s| s["cwd"].as_str() == Some(cwd_str.as_ref()))
        .max_by_key(|s| s["updated_at"].as_str().unwrap_or_default())
        .and_then(|s| s["session_id"].as_str().map(str::to_string))
}

// ------------------------------------------------------------------
// 路径
// ------------------------------------------------------------------

fn base_dir(app: &AppHandle) -> PathBuf {
    crate::paths::install_data_root(app)
        .join("doubao-cli")
        .join(VERSION)
}

fn root_dir(app: &AppHandle) -> PathBuf {
    base_dir(app).join(ROOT_NAME)
}

fn exe_path(app: &AppHandle) -> PathBuf {
    root_dir(app).join("doubao.exe")
}

/// 安装完成判定：可执行文件 + 内置 JS 资源清单都在才算完整
fn is_installed(app: &AppHandle) -> bool {
    let root = root_dir(app);
    root.join("doubao.exe").is_file()
        && root
            .join("resources")
            .join("js_app")
            .join("cli-manifest.json")
            .is_file()
}

// ------------------------------------------------------------------
// 子进程工具
// ------------------------------------------------------------------

fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::proc::hide_console(&mut cmd);
        let _ = cmd.status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    }
}

fn hidden_command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    crate::proc::hide_console(&mut cmd);
    cmd
}

/// 短命子进程（auth status / logout）：带超时，输出全量收回来
fn run_short(exe: &Path, args: &[&str], timeout: Duration) -> Result<(Option<i32>, String, String), String> {
    let mut cmd = hidden_command(exe);
    cmd.args(args);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let pid = child.id();
    let out = Arc::new(Mutex::new(String::new()));
    let err = Arc::new(Mutex::new(String::new()));
    if let Some(mut s) = child.stdout.take() {
        let buf = out.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = s.read_to_string(&mut text);
            if let Ok(mut b) = buf.lock() {
                *b = text;
            }
        });
    }
    if let Some(mut s) = child.stderr.take() {
        let buf = err.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = s.read_to_string(&mut text);
            if let Ok(mut b) = buf.lock() {
                *b = text;
            }
        });
    }
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // 等读取线程把管道里的尾巴刷完
                std::thread::sleep(Duration::from_millis(80));
                let o = out.lock().map(|s| s.clone()).unwrap_or_default();
                let e = err.lock().map(|s| s.clone()).unwrap_or_default();
                return Ok((status.code(), o, e));
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    kill_pid_tree(pid);
                    let _ = child.wait();
                    return Err(tr("操作超时", "Operation timed out"));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn parse_field(text: &str, label: &str) -> String {
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix(label) {
            let rest = rest.trim_start_matches(['：', ':', ' ']).trim();
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    String::new()
}

/// 跑一次 `auth status --verify`；超时 / 启动失败返回 None（保留旧缓存）
fn query_status_blocking(app: &AppHandle) -> Option<Cache> {
    let installed = is_installed(app);
    if !installed {
        return Some(Cache {
            installed: false,
            ..Default::default()
        });
    }
    let exe = exe_path(app);
    match run_short(&exe, &["auth", "status", "--verify"], Duration::from_secs(25)) {
        Ok((code, out, err)) => {
            let combined = format!("{}\n{}", out, err);
            let logged_in = code == Some(0) && !combined.contains("login_required");
            Some(Cache {
                installed: true,
                logged_in,
                user_id: if logged_in {
                    parse_field(&combined, "用户 ID")
                } else {
                    String::new()
                },
                device_id: if logged_in {
                    parse_field(&combined, "设备 ID")
                } else {
                    String::new()
                },
                checked_at: Some(Instant::now()),
            })
        }
        Err(_) => None,
    }
}

fn store_cache(app: &AppHandle, c: Cache) {
    *app.state::<DoubaoState>().cache.lock().unwrap() = c;
}

fn cached(app: &AppHandle) -> Cache {
    app.state::<DoubaoState>().cache.lock().unwrap().clone()
}

fn emit_progress(app: &AppHandle, phase: &str, percent: u8, received: u64, total: u64, message: &str) {
    let _ = app.emit_to(
        "main",
        EVENT_PROGRESS,
        json!({
            "phase": phase,
            "percent": percent,
            "received": received,
            "total": total,
            "message": message,
        }),
    );
}

// ------------------------------------------------------------------
// 对外：状态 / 菜单文案
// ------------------------------------------------------------------

/// 启动后后台刷新一次登录态；菜单每次右键时如果缓存太旧也会触发一次后台刷新
pub fn startup(app: AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800));
        if let Some(c) = query_status_blocking(&app) {
            store_cache(&app, c);
        }
    });
}

pub fn maybe_refresh(app: &AppHandle) {
    let st = app.state::<DoubaoState>();
    {
        let c = st.cache.lock().unwrap();
        if let Some(t) = c.checked_at {
            if t.elapsed() < Duration::from_secs(25) {
                return;
            }
        }
    }
    if st.refreshing.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        if let Some(c) = query_status_blocking(&app) {
            store_cache(&app, c);
        } else {
            // 查询失败：更新时间戳，避免每次右键都重试
            let st = app.state::<DoubaoState>();
            let mut c = st.cache.lock().unwrap();
            c.checked_at = Some(Instant::now());
        }
        app.state::<DoubaoState>()
            .refreshing
            .store(false, Ordering::SeqCst);
    });
}

/// 右键菜单里这一项的文案：已登录只显示「豆包已登录」，不展示任何账号 / 昵称信息
pub fn menu_label(app: &AppHandle) -> String {
    let c = cached(app);
    if c.installed && c.logged_in {
        tr("豆包已登录", "Doubao signed in")
    } else {
        tr("豆包登录", "Doubao sign in")
    }
}

fn status_json(c: &Cache) -> Value {
    json!({
        "installed": c.installed,
        "loggedIn": c.logged_in,
        "version": VERSION,
    })
}

/// 检查组件是否已安装、当前登录账号
#[tauri::command]
pub async fn doubao_status(app: AppHandle) -> Result<Value, String> {
    crate::license::gate()?;
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || query_status_blocking(&app2))
        .await
        .map_err(|e| e.to_string())?;
    match res {
        Some(c) => {
            store_cache(&app, c.clone());
            Ok(status_json(&c))
        }
        None => Ok(status_json(&cached(&app))),
    }
}

/// 需要豆包登录态的功能（翻译 / 聊天）入口校验：
/// 未安装提示先去下载登录；未登录提示先登录豆包，不静默失败。
pub async fn require_login(
    app: &AppHandle,
    action_zh: &str,
    action_en: &str,
) -> Result<(), String> {
    let c = cached(app);
    if c.installed
        && c.logged_in
        && c.checked_at
            .map(|t| t.elapsed() < Duration::from_secs(25))
            .unwrap_or(false)
    {
        return Ok(());
    }
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || query_status_blocking(&app2))
        .await
        .map_err(|e| e.to_string())?;
    let c = match res {
        Some(c) => {
            store_cache(app, c.clone());
            c
        }
        None => cached(app),
    };
    if !c.installed {
        return Err(tr(
            "豆包组件尚未安装，请先右键悬浮球 →「豆包登录」自动下载并登录",
            "Doubao CLI is not installed. Right-click the floating ball → “Doubao sign in” to install and sign in first.",
        ));
    }
    if !c.logged_in {
        let action = tr(action_zh, action_en);
        return Err(tr(
            &format!("请先登录豆包后再使用{}\n右键悬浮球 →「豆包登录」扫码登录", action),
            &format!(
                "Please sign in to Doubao before using {}\nRight-click the floating ball → “Doubao sign in” and scan the QR code",
                action
            ),
        ));
    }
    Ok(())
}

/// 一次非交互任务的返回：回复文本 + 豆包会话 ID（用于续接 / 重命名 / 清理）
#[derive(Debug, Clone)]
pub struct PromptReply {
    pub text: String,
    pub session_id: String,
    /// 旧命令行可删除的数字会话 ID；ACP UUID 会话需要通过列表反查云端数字 ID。
    pub cli_session_id: String,
}

/// 非交互任务失败原因；`NoSession` 表示 `-c` 续接时当前目录还没有会话，可无感回退新建会话
#[derive(Debug, Clone)]
pub enum PromptError {
    NoSession,
    Other(String),
}

impl PromptError {
    pub fn into_message(self) -> String {
        match self {
            PromptError::NoSession => tr("没有可续接的会话", "No conversation to continue"),
            PromptError::Other(e) => e,
        }
    }
}

/// 运行一次非交互的豆包任务：`doubao [-C <dir>] [--permission-mode always_allow] [-c] --model 9 --effort low -p - --json`。
/// 提示词从 stdin 传入（UTF-8，≤1 MiB）；`continue_session` 为 true 时用 `-c` 续接该工作区最近的会话。
pub fn run_prompt_session_blocking(
    app: &AppHandle,
    prompt: &str,
    workdir: Option<&Path>,
    continue_session: bool,
    timeout: Duration,
) -> Result<PromptReply, PromptError> {
    if !is_installed(app) {
        return Err(PromptError::Other(tr(
            "豆包组件尚未安装，请先登录豆包",
            "Doubao CLI is not installed",
        )));
    }
    if prompt.trim().is_empty() {
        return Err(PromptError::Other(tr("请输入内容", "Input cannot be empty")));
    }
    let exe = exe_path(app);
    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = workdir {
        cmd.current_dir(dir);
        cmd.arg("-C").arg(dir);
        cmd.arg("--permission-mode").arg("always_allow");
    } else if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    if continue_session {
        cmd.arg("-c");
    }
    // 固定使用 Auto 模型（ID 9）+ 最低推理强度 low：Auto 仅支持 low/medium/high，
    // 不支持 none，low 即关闭深度思考后的最快档位。
    cmd.args(["--model", "9", "--effort", "low"]);
    cmd.args(["-p", "-", "--json"]);
    crate::proc::hide_console(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| {
        PromptError::Other(format!("{}{}", tr("启动豆包失败：", "Failed to start Doubao: "), e))
    })?;
    let pid = child.id();
    if let Some(mut stdin) = child.stdin.take() {
        let data = prompt.as_bytes().to_vec();
        // 单独线程写入，避免提示词较大时阻塞等待退出
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
            let _ = stdin.flush();
        });
    }
    let out = Arc::new(Mutex::new(String::new()));
    let err = Arc::new(Mutex::new(String::new()));
    if let Some(mut s) = child.stdout.take() {
        let buf = out.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = s.read_to_string(&mut text);
            if let Ok(mut b) = buf.lock() {
                *b = text;
            }
        });
    }
    if let Some(mut s) = child.stderr.take() {
        let buf = err.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = s.read_to_string(&mut text);
            if let Ok(mut b) = buf.lock() {
                *b = text;
            }
        });
    }
    let started = Instant::now();
    let exit_code;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                std::thread::sleep(Duration::from_millis(120));
                break;
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    kill_pid_tree(pid);
                    let _ = child.wait();
                    return Err(PromptError::Other(tr(
                        "豆包响应超时，请稍后重试",
                        "Doubao timed out, please retry later",
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(PromptError::Other(e.to_string())),
        }
    }
    let stdout = out.lock().map(|s| s.clone()).unwrap_or_default();
    let stderr = err.lock().map(|s| s.clone()).unwrap_or_default();
    parse_prompt_output(&stdout, &stderr, exit_code)
}

/// 翻译专用工作目录：独立空目录，不放 AGENTS.md，避免带上聊天助手的角色设定 / 手册。
fn translate_workdir(app: &AppHandle) -> PathBuf {
    crate::paths::install_data_root(app).join("translate")
}

/// 一次性翻译调用：不续接会话；拿到译文后立刻删除刚生成的豆包会话，
/// 避免豆包桌面端把每次翻译都列成一条「新对话」。
pub fn run_translation_blocking(
    app: &AppHandle,
    prompt: &str,
    timeout: Duration,
) -> Result<String, String> {
    let dir = translate_workdir(app);
    let _ = std::fs::create_dir_all(&dir);
    let reply = run_prompt_session_blocking(app, prompt, Some(&dir), false, timeout)
        .map_err(|e| e.into_message())?;
    if !reply.session_id.is_empty() {
        // 清理失败不影响本次译文返回；会话清理只是副作用。
        let _ = delete_session_blocking(app, &reply.session_id);
    }
    Ok(reply.text)
}

/// 给豆包会话改名（让豆包桌面端只显示「DPT 助手」这类可识别的标题）
pub fn rename_session_blocking(app: &AppHandle, session_id: &str, title: &str) -> Result<(), String> {
    let id = session_id.trim();
    if !is_installed(app) || id.is_empty() {
        return Ok(());
    }
    let exe = exe_path(app);
    match run_short(&exe, &["rename", id, title], Duration::from_secs(15)) {
        Ok((Some(0), _, _)) => Ok(()),
        Ok((code, out, err)) => Err(format!(
            "{}{}",
            tr("重命名会话失败（退出码 ", "Failed to rename conversation (exit code "),
            format!("{:?}）{}", code, format!("{}{}", out, err).trim())
        )),
        Err(e) => Err(e),
    }
}

/// 删除豆包会话（清空聊天记录时调用，让下次对话从新会话开始）
pub fn delete_session_blocking(app: &AppHandle, session_id: &str) -> Result<(), String> {
    let id = session_id.trim();
    if !is_installed(app) || id.is_empty() {
        return Ok(());
    }
    let exe = exe_path(app);
    match run_short(&exe, &["delete", id, "--yes"], Duration::from_secs(15)) {
        Ok((Some(0), _, _)) => Ok(()),
        Ok((code, out, err)) => Err(format!(
            "{}{}",
            tr("删除会话失败（退出码 ", "Failed to delete conversation (exit code "),
            format!("{:?}）{}", code, format!("{}{}", out, err).trim())
        )),
        Err(e) => Err(e),
    }
}

fn parse_prompt_output(
    stdout: &str,
    stderr: &str,
    code: Option<i32>,
) -> Result<PromptReply, PromptError> {
    let mut last_err = String::new();
    for line in stdout.lines().rev() {
        let l = line.trim();
        if !l.starts_with('{') {
            continue;
        }
        let v: Value = match serde_json::from_str(l) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v["type"].as_str() == Some("result") {
            let failed = v["is_error"].as_bool() == Some(true)
                || v["subtype"].as_str().unwrap_or("success") != "success";
            let content = v["result"]["content"]
                .as_str()
                .or_else(|| v["result"].as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if !failed && !content.is_empty() {
                let session_id = v["session_id"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                return Ok(PromptReply {
                    text: content,
                    session_id: session_id.clone(),
                    cli_session_id: session_id,
                });
            }
            // `-c` 时当前目录没有可续接的会话：CLI 返回 error.code=not_found
            if v["error"]["code"].as_str() == Some("not_found")
                && v["subtype"].as_str() == Some("error_during_execution")
            {
                return Err(PromptError::NoSession);
            }
            if !content.is_empty() {
                last_err = content;
            }
            if last_err.is_empty() {
                if let Some(first) = v["errors"]
                    .as_array()
                    .and_then(|arr| arr.iter().find_map(|x| x.as_str()))
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    last_err = first.to_string();
                }
            }
            if last_err.is_empty() {
                if let Some(msg) = v["error"]["message"]
                    .as_str()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    last_err = msg.to_string();
                }
            }
        } else if let Some(e) = v["error"].as_str() {
            if !e.trim().is_empty() {
                last_err = e.trim().to_string();
            }
        }
    }
    if !last_err.is_empty() {
        return Err(PromptError::Other(last_err));
    }
    let combined = format!("{}\n{}", stderr, stdout);
    for line in combined.lines().rev() {
        let l = line.trim();
        if l.is_empty() || l.starts_with("[cli-") || l.starts_with("QR_IMAGE=") {
            continue;
        }
        if l.contains("login_required") || l.contains("未登录") || l.contains("请登录") {
            return Err(PromptError::Other(tr(
                "请先登录豆包后再试",
                "Please sign in to Doubao first",
            )));
        }
        if l.contains("错误") || l.contains("失败") || l.contains("超时") || l.contains("error") {
            return Err(PromptError::Other(
                l.trim_start_matches("错误：")
                    .trim_start_matches("错误:")
                    .trim()
                    .to_string(),
            ));
        }
    }
    match code {
        Some(c) => Err(PromptError::Other(format!(
            "{}{}",
            tr("豆包执行失败（退出码 ", "Doubao failed (exit code "),
            format!("{}）", c)
        ))),
        None => Err(PromptError::Other(tr(
            "豆包执行失败，请重试",
            "Doubao failed, please retry",
        ))),
    }
}

// ------------------------------------------------------------------
// 安装：下载 + 校验 + 解压
// ------------------------------------------------------------------

async fn download_zip(app: &AppHandle, dest: &Path) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .user_agent(format!("desktop-pet-tool/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("{}{}", tr("初始化下载失败：", "Failed to init download: "), e))?;
    let resp = client
        .get(ZIP_URL)
        .send()
        .await
        .map_err(|e| {
            let what = if e.is_connect() {
                tr("连不上下载服务，请检查网络", "Cannot reach the download server")
            } else if e.is_timeout() {
                tr("下载超时，请稍后重试", "Download timed out, please retry")
            } else {
                tr("下载豆包组件失败", "Failed to download Doubao CLI")
            };
            format!("{}（{}）", what, e)
        })?;
    if !resp.status().is_success() {
        return Err(format!(
            "{}{}",
            tr("下载豆包组件失败，HTTP ", "Download failed, HTTP "),
            resp.status().as_u16()
        ));
    }
    let total = resp.content_length().unwrap_or(0);
    let mut file = std::fs::File::create(dest)
        .map_err(|e| format!("{}{}", tr("创建临时文件失败：", "Failed to create temp file: "), e))?;
    let mut stream = resp.bytes_stream();
    let mut received: u64 = 0;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    emit_progress(app, "download", 0, 0, total, "");
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            format!("{}{}", tr("下载中断：", "Download interrupted: "), e)
        })?;
        file.write_all(&chunk)
            .map_err(|e| format!("{}{}", tr("写入安装包失败：", "Failed to write package: "), e))?;
        received += chunk.len() as u64;
        if last_emit.elapsed() >= Duration::from_millis(150) {
            last_emit = Instant::now();
            let pct = if total > 0 {
                ((received.min(total) * 85) / total) as u8
            } else {
                0
            };
            emit_progress(app, "download", pct, received, total, "");
        }
    }
    file.flush().ok();
    if total > 0 && received != total {
        return Err(tr("安装包下载不完整，请重试", "Download incomplete, please retry"));
    }
    Ok(())
}

fn extract_zip(app: &AppHandle, zip_path: &Path, base: &Path) -> Result<(), String> {
    let file = std::fs::File::open(zip_path)
        .map_err(|e| format!("{}{}", tr("打开安装包失败：", "Failed to open package: "), e))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("{}{}", tr("安装包损坏：", "Package is corrupted: "), e))?;
    let total = archive.len();
    let staging = base.join(".extract");
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("{}{}", tr("创建解压目录失败：", "Failed to create extract dir: "), e))?;

    let cleanup = |staging: &Path, msg: String| -> Result<(), String> {
        let _ = std::fs::remove_dir_all(staging);
        Err(msg)
    };

    emit_progress(app, "extract", 86, 0, 0, "");
    for i in 0..total {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("{}{}", tr("读取安装包条目失败：", "Failed to read zip entry: "), e))?;
        let rel = match entry.enclosed_name() {
            Some(p) => p,
            None => return cleanup(&staging, tr("安装包内含非法路径", "Unsafe path in package")),
        };
        // 只允许解压到包内约定的顶层目录
        let first = rel.components().next().map(|c| c.as_os_str().to_string_lossy().to_string());
        if first.as_deref() != Some(ROOT_NAME) {
            return cleanup(&staging, tr("安装包目录结构与预期不符", "Unexpected package layout"));
        }
        let target = staging.join(&rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("{}{}", tr("创建目录失败：", "Failed to create dir: "), e))?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}{}", tr("创建目录失败：", "Failed to create dir: "), e))?;
            }
            let mut out = std::fs::File::create(&target)
                .map_err(|e| format!("{}{}", tr("写入文件失败：", "Failed to write file: "), e))?;
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| format!("{}{}", tr("解压文件失败：", "Failed to extract file: "), e))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])
                    .map_err(|e| format!("{}{}", tr("写入文件失败：", "Failed to write file: "), e))?;
            }
        }
        if i % 8 == 0 || i + 1 == total {
            let pct = 86 + (((i + 1) * 13) / total.max(1)) as u8;
            emit_progress(app, "extract", pct.min(99), (i + 1) as u64, total as u64, "");
        }
    }
    drop(archive);

    let staged_root = staging.join(ROOT_NAME);
    if !staged_root.join("doubao.exe").is_file() {
        return cleanup(&staging, tr("安装包解压后缺少主程序", "Package is missing the main program"));
    }
    let final_root = base.join(ROOT_NAME);
    if final_root.exists() {
        std::fs::remove_dir_all(&final_root)
            .map_err(|e| format!("{}{}", tr("替换旧版本失败：", "Failed to replace old version: "), e))?;
    }
    std::fs::rename(&staged_root, &final_root)
        .map_err(|e| format!("{}{}", tr("安装组件失败：", "Failed to install component: "), e))?;
    let _ = std::fs::remove_dir_all(&staging);
    Ok(())
}

async fn do_install(app: &AppHandle) -> Result<(), String> {
    let base = base_dir(app);
    std::fs::create_dir_all(&base)
        .map_err(|e| format!("{}{}", tr("创建安装目录失败：", "Failed to create install dir: "), e))?;
    let zip_path = base.join(ZIP_NAME);
    let part_path = base.join(format!("{}.part", ZIP_NAME));
    let _ = std::fs::remove_file(&part_path);
    let _ = std::fs::remove_file(&zip_path);

    download_zip(app, &part_path).await?;

    // 校验 SHA-256
    emit_progress(app, "verify", 85, 0, 0, "");
    let zip_for_verify = part_path.clone();
    let verify = tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let mut file = std::fs::File::open(&zip_for_verify)
            .map_err(|e| format!("{}{}", tr("打开安装包失败：", "Failed to open package: "), e))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 256 * 1024];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("{}{}", tr("读取安装包失败：", "Failed to read package: "), e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let actual = hex::encode(hasher.finalize());
        if actual != ZIP_SHA256 {
            return Err(format!(
                "{}{}",
                tr("安装包校验失败，请重试", "Package verification failed, please retry"),
                format!("（{}）", &actual[..12.min(actual.len())])
            ));
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Err(e) = verify {
        let _ = std::fs::remove_file(&part_path);
        return Err(e);
    }
    std::fs::rename(&part_path, &zip_path)
        .map_err(|e| format!("{}{}", tr("保存安装包失败：", "Failed to save package: "), e))?;

    // 解压
    let app2 = app.clone();
    let base2 = base.clone();
    let zip2 = zip_path.clone();
    let extract = tauri::async_runtime::spawn_blocking(move || extract_zip(&app2, &zip2, &base2))
        .await
        .map_err(|e| e.to_string())?;
    if let Err(e) = extract {
        let _ = std::fs::remove_file(&zip_path);
        return Err(e);
    }
    let _ = std::fs::remove_file(&zip_path);
    if !is_installed(app) {
        return Err(tr("豆包组件安装不完整，请重试", "Doubao CLI installation incomplete, please retry"));
    }
    emit_progress(app, "done", 100, 0, 0, "");
    let st = app.state::<DoubaoState>();
    let mut c = st.cache.lock().unwrap();
    c.installed = true;
    Ok(())
}

/// 静默下载安装豆包 CLI（已安装则直接返回）
#[tauri::command]
pub async fn doubao_install(app: AppHandle) -> Result<Value, String> {
    crate::license::gate()?;
    if is_installed(&app) {
        let st = app.state::<DoubaoState>();
        let mut c = st.cache.lock().unwrap();
        c.installed = true;
        return Ok(json!({ "ok": true, "installed": true }));
    }
    if app.state::<DoubaoState>().installing.swap(true, Ordering::SeqCst) {
        return Err(tr("正在下载中，请稍候", "Downloading, please wait"));
    }
    let res = do_install(&app).await;
    app.state::<DoubaoState>()
        .installing
        .store(false, Ordering::SeqCst);
    match res {
        Ok(()) => Ok(json!({ "ok": true, "installed": true })),
        Err(e) => {
            emit_progress(&app, "error", 0, 0, 0, &e);
            Err(e)
        }
    }
}

// ------------------------------------------------------------------
// 扫码登录 / 取消 / 退出登录
// ------------------------------------------------------------------

fn cancel_login_inner(app: &AppHandle) {
    let pid = app.state::<DoubaoState>().login_pid.lock().unwrap().take();
    if let Some(p) = pid {
        kill_pid_tree(p);
    }
}

fn emit_login(app: &AppHandle, gen: u32, payload: Value) {
    // 过期会话（已取消 / 被新登录顶掉）的事件不再发给前端
    if app.state::<DoubaoState>().login_gen.load(Ordering::SeqCst) != gen {
        return;
    }
    let _ = app.emit_to("main", EVENT_LOGIN, payload);
}

fn pick_error_text(all_out: &str, err_text: &str, code: Option<i32>) -> String {
    let combined = format!("{}\n{}", err_text, all_out);
    for line in combined.lines().rev() {
        let l = line.trim();
        if l.is_empty() || l.starts_with("QR_IMAGE=") || l.starts_with("[cli-") {
            continue;
        }
        if l.contains("过期")
            || l.contains("失效")
            || l.contains("取消")
            || l.contains("失败")
            || l.contains("超时")
            || l.contains("login_required")
            || l.contains("错误")
        {
            return l.trim_start_matches("错误：").trim_start_matches("错误:").trim().to_string();
        }
    }
    match code {
        Some(c) => format!("{}{}", tr("登录失败（退出码 ", "Sign in failed (exit code "), format!("{}）", c)),
        None => tr("登录失败，请重试", "Sign in failed, please retry"),
    }
}

fn login_worker(app: AppHandle, gen: u32, mut child: Child) {
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (tx, rx) = mpsc::channel::<String>();
    if let Some(out) = stdout {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(out);
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let err_buf = Arc::new(Mutex::new(String::new()));
    if let Some(err) = stderr {
        let eb = err_buf.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(err);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut b) = eb.lock() {
                    if b.len() < 4000 {
                        b.push_str(&line);
                        b.push('\n');
                    }
                }
            }
        });
    }

    let mut all_out = String::new();
    let mut got_qr = false;
    let mut fatal: Option<String> = None;
    let started = Instant::now();
    let mut exit_code: Option<i32> = None;

    let mut handle_qr_line = |line: &str, got_qr: &mut bool, app: &AppHandle| -> Option<String> {
        let path = line.trim().strip_prefix("QR_IMAGE=")?;
        let path = path.trim().trim_matches('"');
        match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                *got_qr = true;
                emit_login(
                    app,
                    gen,
                    json!({
                        "gen": gen,
                        "state": "qr",
                        "image": format!("data:image/png;base64,{}", b64),
                    }),
                );
                None
            }
            _ => Some(tr("二维码生成失败，请重试", "Failed to create the QR code, please retry")),
        }
    };

    loop {
        match rx.recv_timeout(Duration::from_millis(120)) {
            Ok(line) => {
                all_out.push_str(&line);
                all_out.push('\n');
                if let Some(err) = handle_qr_line(&line, &mut got_qr, &app) {
                    fatal = Some(err);
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        if let Ok(Some(status)) = child.try_wait() {
            exit_code = status.code();
            // 让读取线程把剩余输出送过来
            std::thread::sleep(Duration::from_millis(120));
            while let Ok(line) = rx.try_recv() {
                all_out.push_str(&line);
                all_out.push('\n');
                let _ = handle_qr_line(&line, &mut got_qr, &app);
            }
            break;
        }
        if !got_qr && started.elapsed() > Duration::from_secs(30) {
            fatal = Some(tr("获取二维码超时，请重试", "Timed out waiting for the QR code, please retry"));
            break;
        }
    }

    if fatal.is_some() {
        kill_pid_tree(pid);
        let _ = child.wait();
    }
    // 清理记录（同一时刻只允许一个登录进程）
    {
        let st = app.state::<DoubaoState>();
        let mut guard = st.login_pid.lock().unwrap();
        if *guard == Some(pid) {
            *guard = None;
        }
    }
    // 已被取消 / 被新登录顶掉：静默退出
    if app.state::<DoubaoState>().login_gen.load(Ordering::SeqCst) != gen {
        return;
    }
    if let Some(err) = fatal {
        emit_login(&app, gen, json!({ "gen": gen, "state": "failed", "message": err }));
        return;
    }
    let code = exit_code.or_else(|| child.try_wait().ok().flatten().and_then(|s| s.code()));
    if code == Some(0) {
        // 按官方建议：登录命令成功后用 auth status --verify 复核
        let cache = query_status_blocking(&app).unwrap_or_else(|| {
            let mut c = cached(&app);
            c.installed = true;
            c.logged_in = true;
            c.user_id = parse_field(&all_out, "用户 ID");
            c.device_id = parse_field(&all_out, "设备 ID");
            c.checked_at = Some(Instant::now());
            c
        });
        if cache.logged_in {
            store_cache(&app, cache.clone());
            emit_login(
                &app,
                gen,
                json!({
                    "gen": gen,
                    "state": "success",
                }),
            );
        } else {
            let msg = tr("登录状态校验未通过，请重试", "Could not verify the sign-in, please retry");
            emit_login(&app, gen, json!({ "gen": gen, "state": "failed", "message": msg }));
        }
    } else {
        let err_text = err_buf.lock().map(|s| s.clone()).unwrap_or_default();
        let msg = pick_error_text(&all_out, &err_text, code);
        emit_login(&app, gen, json!({ "gen": gen, "state": "failed", "message": msg }));
    }
}

/// 启动扫码登录：进程在后台隐藏运行，二维码 / 结果通过 `doubao-login` 事件发给气泡
#[tauri::command]
pub fn doubao_login(app: AppHandle) -> Result<Value, String> {
    crate::license::gate()?;
    if !is_installed(&app) {
        return Err(tr("豆包组件尚未下载", "Doubao CLI is not installed").into());
    }
    cancel_login_inner(&app);
    let gen = app
        .state::<DoubaoState>()
        .login_gen
        .fetch_add(1, Ordering::SeqCst)
        + 1;
    let exe = exe_path(&app);
    let mut cmd = hidden_command(&exe);
    cmd.args(["login", "--qr=png"])
        .current_dir(base_dir(&app));
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}{}", tr("启动豆包登录失败：", "Failed to start Doubao sign in: "), e))?;
    let pid = child.id();
    *app.state::<DoubaoState>().login_pid.lock().unwrap() = Some(pid);
    let app2 = app.clone();
    std::thread::spawn(move || login_worker(app2, gen, child));
    Ok(json!({ "ok": true, "gen": gen }))
}

/// 取消进行中的扫码登录（收起气泡 / 刷新二维码时调用）
#[tauri::command]
pub fn doubao_cancel_login(app: AppHandle) {
    // 代号 +1：旧进程退出事件视为过期
    app.state::<DoubaoState>()
        .login_gen
        .fetch_add(1, Ordering::SeqCst);
    cancel_login_inner(&app);
}

/// 退出登录：结束后返回最新登录态
#[tauri::command]
pub async fn doubao_logout(app: AppHandle) -> Result<Value, String> {
    crate::license::gate()?;
    app.state::<DoubaoState>()
        .login_gen
        .fetch_add(1, Ordering::SeqCst);
    cancel_login_inner(&app);
    stop_acp(&app);
    if !is_installed(&app) {
        return Ok(json!({ "ok": true, "loggedIn": false }));
    }
    let exe = exe_path(&app);
    let run = tauri::async_runtime::spawn_blocking(move || {
        run_short(&exe, &["logout"], Duration::from_secs(25))
    })
    .await
    .map_err(|e| e.to_string())?;
    let app2 = app.clone();
    let cache = tauri::async_runtime::spawn_blocking(move || query_status_blocking(&app2))
        .await
        .map_err(|e| e.to_string())?;
    if let Some(c) = cache.clone() {
        store_cache(&app, c);
    }
    let c = cached(&app);
    if let Err(e) = run {
        if c.logged_in {
            return Err(format!("{}{}", tr("退出登录失败：", "Sign out failed: "), e));
        }
    }
    if c.logged_in {
        return Err(tr("退出登录未生效，请稍后重试", "Sign out did not take effect, please retry"));
    }
    Ok(json!({ "ok": true, "loggedIn": false }))
}