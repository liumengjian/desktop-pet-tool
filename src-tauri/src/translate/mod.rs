// 翻译（文本 / 文档）：客户端不持任何百度凭证，全部由 dpt-server 代理。
// 服务端 .env 里放 BAIDU_APPID / BAIDU_KEY / BAIDU_API_KEY，安装包里没有 key。

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Manager};

fn tr(zh: &str, en: &str) -> String {
    crate::i18n::t(zh, en)
}

/// 目标语种代码 → 豆包提示词里的中文语种名（与前端 TR_LANGS 对应）
fn target_lang_name(code: &str) -> &'static str {
    match code {
        "zh" => "简体中文",
        "cht" => "繁体中文",
        "en" => "英语",
        "vie" => "越南语",
        "th" => "泰语",
        "ru" => "俄语",
        "jp" => "日语",
        "pt" => "葡萄牙语",
        "spa" => "西班牙语",
        "id" => "印尼语",
        "de" => "德语",
        "it" => "意大利语",
        "fra" => "法语",
        "kor" => "韩语",
        _ => "简体中文",
    }
}

fn license_code(app: &AppHandle) -> Result<String, String> {
    let st = app.state::<crate::license::LicenseState>();
    match crate::license::current(&st) {
        Some(info) => Ok(info.code),
        None => Err(tr("请先激活本机", "Activate this device first")),
    }
}

fn http_error(base: &str, url: &str, e: &reqwest::Error) -> String {
    // 只给一句人话 + 主机地址，reqwest 的整段英文会把气泡撑爆
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str().map(|h| match u.port() {
                Some(p) => format!("{}:{}", h, p),
                None => h.to_string(),
            })
        })
        .unwrap_or_else(|| base.to_string());
    let what = if e.is_connect() {
        tr("连不上翻译服务，请检查网络", "Cannot reach the translation service")
    } else if e.is_timeout() {
        tr("请求超时，请稍后重试", "Request timed out, please retry")
    } else {
        tr("请求翻译服务失败", "Translation request failed")
    };
    format!("{}（{}）", what, host)
}

fn client(secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(secs))
        .build()
        .map_err(|e| e.to_string())
}

/// 文本翻译：改用豆包 CLI（`doubao -p - --json`），未登录豆包时提示先登录。
/// 原百度云翻译（经 dpt-server `/translate/text` 转发）已停用，保留在下面作对照：
#[tauri::command]
pub async fn tr_text(app: AppHandle, text: String, to: String) -> Result<Value, String> {
    crate::license::gate()?;
    if text.trim().is_empty() {
        return Err(tr("请先输入要翻译的文字", "Type something to translate"));
    }
    // 调用豆包前先确认已登录，未登录明确提示先去登录豆包
    crate::doubao::require_login(&app, "翻译", "translation").await?;

    // ===== 原百度云翻译（已停用，保留注释对照） =====
    // let code = license_code(&app)?;
    // let base = crate::license::api_base(&app);
    // let url = format!("{}/translate/text", base.trim_end_matches('/'));
    // let resp = client(120)?
    //     .post(&url)
    //     .json(&json!({ "code": code, "text": text, "from": "auto", "to": to }))
    //     .send()
    //     .await
    //     .map_err(|e| http_error(&base, &url, &e))?;
    // let status = resp.status();
    // let body = resp.text().await.map_err(|e| e.to_string())?;
    // serde_json::from_str(&body).map_err(|_| format!("{}（HTTP {}）", tr("服务器返回异常", "Bad server response"), status))

    // ===== 豆包 CLI 翻译：独立空目录一次性调用，返回译文后由后端删除本次会话，不在桌面端留对话 =====
    let lang = target_lang_name(&to);
    let prompt = format!(
        "请把下面【待翻译文本】翻译成{}。\n要求：只输出译文本身，不要输出解释、原文、引号或 Markdown 代码块；保持原文的段落与换行。\n\n【待翻译文本】\n{}",
        lang, text
    );
    let app2 = app.clone();
    let out = tauri::async_runtime::spawn_blocking(move || {
        crate::doubao::run_translation_blocking(&app2, &prompt, Duration::from_secs(150))
    })
    .await
    .map_err(|e| e.to_string())??;
    let translated = out.trim().to_string();
    if translated.is_empty() {
        return Err(tr("没有拿到译文，请重试", "No translation returned, please retry").into());
    }
    Ok(json!({ "ok": true, "text": translated }))
}

/// 选文档（只给文档翻译支持的格式）
#[tauri::command]
pub async fn tr_pick(app: AppHandle) -> Result<Vec<String>, String> {
    crate::license::gate()?;
    let picked = tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        app.dialog()
            .file()
            .add_filter(
                tr("可翻译的文档", "Translatable documents").as_str(),
                &["doc", "docx", "pdf", "ppt", "pptx", "xls", "xlsx", "txt", "html", "htm", "xml"],
            )
            .set_title(tr("选择要翻译的文档", "Choose a document to translate"))
            .blocking_pick_file()
    })
    .await
    .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    if let Some(f) = picked {
        if let Ok(p) = f.into_path() {
            out.push(p.to_string_lossy().to_string());
        }
    }
    Ok(out)
}

/// 文档翻译：文件原样上传到自己的服务端，由服务端转给百度，返回任务 id
#[tauri::command]
pub async fn tr_doc(app: AppHandle, path: String, to: String) -> Result<Value, String> {
    crate::license::gate()?;
    let code = license_code(&app)?;
    let base = crate::license::api_base(&app);
    let p = PathBuf::from(&path);
    let name = p
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .ok_or_else(|| tr("文件名无效", "Invalid file name"))?;
    let (bytes, size) = tauri::async_runtime::spawn_blocking(move || {
        std::fs::read(&p).map(|b| {
            let n = b.len();
            (b, n)
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{}{}", tr("读取文件失败：", "Failed to read the file: "), e))?;
    if size > 20 * 1024 * 1024 {
        return Err(tr("文件超过 20MB，请拆分后再试", "File is larger than 20 MB"));
    }

    let url = format!("{}/translate/doc", base.trim_end_matches('/'));
    let encoded = utf8_percent_encode(&name, NON_ALPHANUMERIC).to_string();
    let resp = client(180)?
        .post(&url)
        .header("X-Code", code)
        .header("X-Filename", encoded)
        .header("X-From", "auto")
        .header("X-To", to)
        .header("X-Mode", "1")
        .header("Content-Type", "application/octet-stream")
        .body(bytes)
        .send()
        .await
        .map_err(|e| http_error(&base, &url, &e))?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| e.to_string())?;
    serde_json::from_str(&body).map_err(|_| format!("{}（HTTP {}）", tr("服务器返回异常", "Bad server response"), status))
}

/// 查询文档翻译进度（status：0 翻译中 / 1 成功 / 2 失败）
#[tauri::command]
pub async fn tr_status(app: AppHandle, request_id: String) -> Result<Value, String> {
    crate::license::gate()?;
    let code = license_code(&app)?;
    let base = crate::license::api_base(&app);
    let url = format!("{}/translate/doc/status", base.trim_end_matches('/'));
    let resp = client(30)?
        .post(&url)
        .json(&json!({ "code": code, "requestId": request_id }))
        .send()
        .await
        .map_err(|e| http_error(&base, &url, &e))?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| e.to_string())?;
    serde_json::from_str(&body).map_err(|_| format!("{}（HTTP {}）", tr("服务器返回异常", "Bad server response"), status))
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{}.{}", stem, ext));
    let mut n = 1;
    while candidate.exists() {
        candidate = dir.join(format!("{}({}).{}", stem, n, ext));
        n += 1;
    }
    candidate
}

/// 下载译文到临时文件夹，返回落盘路径
#[tauri::command]
pub async fn tr_download(
    app: AppHandle,
    request_id: String,
    name: String,
    format: String,
) -> Result<Value, String> {
    crate::license::gate()?;
    let code = license_code(&app)?;
    let base = crate::license::api_base(&app);
    let url = format!("{}/translate/doc/download", base.trim_end_matches('/'));
    let resp = client(300)?
        .get(&url)
        .query(&[("code", code.as_str()), ("requestId", request_id.as_str())])
        .send()
        .await
        .map_err(|e| http_error(&base, &url, &e))?;

    let is_file = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("octet-stream"))
        .unwrap_or(false);
    if !is_file {
        let body = resp.text().await.map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&body)
            .map_err(|_| tr("下载译文失败", "Failed to download the result"))?;
        return Ok(v);
    }

    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    let stem = Path::new(&name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| tr("译文", "translated"));
    let ext = if format.trim().is_empty() {
        Path::new(&name)
            .extension()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "txt".to_string())
    } else {
        format
    };
    let dir = crate::docs::resolve_output_dir(&app);
    let target = unique_path(&dir, &format!("{}-{}", stem, tr("译文", "translated")), &ext);
    std::fs::write(&target, &bytes)
        .map_err(|e| format!("{}{}", tr("保存译文失败：", "Failed to save the result: "), e))?;
    Ok(json!({ "ok": true, "path": target.to_string_lossy() }))
}

/// 打开临时文件夹（译文的落点，与其它工具一致）
#[tauri::command]
pub fn tr_open_outdir(app: AppHandle) -> Result<(), String> {
    crate::license::gate()?;
    let dir = crate::docs::resolve_output_dir(&app);
    crate::reveal::open_folder_selecting(&dir, &[])
}