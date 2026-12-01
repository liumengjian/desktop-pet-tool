// 证件 OCR 模型的本地缓存与下发。
//
// 选型：PP-OCRv6 det-tiny 检测 + rec-small 识别 ONNX（原生支持简/繁体中文），
// 全部在本机推理，证件信息不上传云端。模型与字典首次使用时从 COS 公开直链下载，
// sha256 校验后缓存到安装目录 data，之后离线可用。onnxruntime 运行时复用人脸比对
// 那套叠加依赖（同一目录优先复用，缺失时再下载共享依赖包），不为 OCR 重复打包一份运行时。
//
// 缓存布局（安装目录/data 下）：
//   idcard/<TAG>/models/det.onnx
//   idcard/<TAG>/models/rec.onnx
//   idcard/<TAG>/models/dict.txt
//   idcard/<TAG>/deps/onnxruntime/...
//   idcard/<TAG>/marker.json

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::AppHandle;

const TAG: &str = "v3";
/// OCR 模型在 COS 上的目录（公开读直链，无签名）。
const BASE_URL: &str =
    "https://prina-1413661498.cos.ap-shanghai.myqcloud.com/desktop-pet-tool/idcard-models/pack";

const DET_NAME: &str = "PP-OCRv6_det_tiny.onnx";
const REC_NAME: &str = "PP-OCRv6_rec_small.onnx";
const DICT_NAME: &str = "ppocrv6_dict.txt";

/// 共享 onnxruntime 依赖包（与人脸比对同源，避免重复打包运行时）。
const DEPS_URL: &str =
    "https://prina-1413661498.cos.ap-shanghai.myqcloud.com/desktop-pet-tool/face-models/pack/face-deps-v1.zip";
const DEPS_SHA256: &str = "2d97a7ed24da07f879563eb24885c7840c46b6f6c19be8f4da134e1836d67b42";
const DEPS_BYTES: u64 = 17770995;

const DOWNLOAD_TIMEOUT_SECS: u64 = 900;

#[derive(Serialize, Deserialize, Clone)]
struct FileSpec {
    name: String,
    sha256: String,
    bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    models: Vec<FileSpec>,
}

#[derive(Serialize, Deserialize)]
struct Marker {
    tag: String,
    at: u64,
}

/// 就绪后的路径：检测模型、识别模型、字典、onnxruntime 依赖目录。
pub struct Models {
    pub det: PathBuf,
    pub rec: PathBuf,
    pub dict: PathBuf,
    pub deps: PathBuf,
}

fn cache_root(app: &AppHandle) -> PathBuf {
    crate::paths::install_data_root(app).join("idcard").join(TAG)
}

fn models_dir(app: &AppHandle) -> PathBuf {
    cache_root(app).join("models")
}

fn deps_dir(app: &AppHandle) -> PathBuf {
    cache_root(app).join("deps")
}

fn onnx_file_ok(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.len() > 1_000_000).unwrap_or(false)
}

fn dict_ok(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.len() > 500).unwrap_or(false)
}

fn deps_ready(dir: &Path) -> bool {
    dir.join("onnxruntime").join("__init__.py").exists()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("读取文件失败: {}", e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取文件失败: {}", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn fetch_manifest() -> Result<Manifest, String> {
    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 desktop-pet-tool/1.0")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("初始化下载失败: {}", e))?;
    let url = format!("{}/manifest.json", BASE_URL);
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("拉取模型清单失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("拉取模型清单失败，HTTP {}", resp.status().as_u16()));
    }
    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取模型清单失败: {}", e))?;
    serde_json::from_str::<Manifest>(&text).map_err(|e| format!("模型清单格式错误: {}", e))
}

async fn download(url: &str, dst: &Path, total: u64, mut on: impl FnMut(f32)) -> Result<(), String> {
    use std::io::Write;

    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 desktop-pet-tool/1.0")
        .timeout(Duration::from_secs(DOWNLOAD_TIMEOUT_SECS))
        .build()
        .map_err(|e| format!("初始化下载失败: {}", e))?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("下载失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("下载失败，HTTP {}", resp.status().as_u16()));
    }

    let part = dst.with_extension("part");
    let _ = std::fs::remove_file(&part);
    if let Some(parent) = part.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    }
    let mut file = std::fs::File::create(&part).map_err(|e| format!("创建临时文件失败: {}", e))?;
    let expect = total.max(1);
    let mut got: u64 = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载中断: {}", e))? {
        file.write_all(&chunk)
            .map_err(|e| format!("写入文件失败: {}", e))?;
        got += chunk.len() as u64;
        on(((got as f32) / (expect as f32)).min(1.0));
    }
    drop(file);
    if got == 0 {
        let _ = std::fs::remove_file(&part);
        return Err("下载内容为空".to_string());
    }
    std::fs::rename(&part, dst).map_err(|e| format!("落盘失败: {}", e))?;
    Ok(())
}

fn unzip_to(zip: &Path, dst: &Path) -> Result<(), String> {
    let entries = crate::docs::zip_min::read_zip(zip)?;
    std::fs::create_dir_all(dst).map_err(|e| format!("创建目录失败: {}", e))?;
    for entry in &entries {
        let rel: PathBuf = entry
            .name
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        if rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            continue;
        }
        let target = dst.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| format!("创建目录失败: {}", e))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
        }
        std::fs::write(&target, entry.bytes()?).map_err(|e| format!("解压文件失败: {}", e))?;
    }
    Ok(())
}

/// 优先复用人脸比对已下载的 onnxruntime 叠加目录。
fn reuse_face_deps(app: &AppHandle) -> Option<PathBuf> {
    let face = crate::paths::install_data_root(app)
        .join("face")
        .join("v1")
        .join("deps");
    if deps_ready(&face) {
        Some(face)
    } else {
        None
    }
}

/// 确保模型、字典与 onnxruntime 就绪。`on_progress` 回调拿到整条链路 0–100。
pub fn ensure(app: &AppHandle, on_progress: &dyn Fn(f32, &str)) -> Result<Models, String> {
    let det = models_dir(app).join(DET_NAME);
    let rec = models_dir(app).join(REC_NAME);
    let dict = models_dir(app).join(DICT_NAME);
    let deps = deps_dir(app);

    if onnx_file_ok(&det) && onnx_file_ok(&rec) && dict_ok(&dict) && deps_ready(&deps) {
        on_progress(100.0, "模型就绪");
        return Ok(Models { det, rec, dict, deps });
    }
    // 运行时可复用人脸那套：模型字典本地齐了就直接返回复用目录。
    if onnx_file_ok(&det) && onnx_file_ok(&rec) && dict_ok(&dict) {
        if let Some(face_deps) = reuse_face_deps(app) {
            on_progress(100.0, "模型就绪");
            return Ok(Models {
                det,
                rec,
                dict,
                deps: face_deps,
            });
        }
    }

    let root = cache_root(app);
    std::fs::create_dir_all(models_dir(app)).map_err(|e| format!("创建缓存目录失败: {}", e))?;

    on_progress(0.0, "检查模型");
    let manifest = match tauri::async_runtime::block_on(fetch_manifest()) {
        Ok(m) => m,
        Err(e) => {
            if onnx_file_ok(&det) && onnx_file_ok(&rec) && dict_ok(&dict) {
                return Err(format!(
                    "{}；模型文件已在本地，但运行时依赖未就绪，请联网重试。",
                    e
                ));
            }
            return Err(format!(
                "{}。首次使用需要联网下载 OCR 模型；也可以手动把 {} / {} / {} 放进 {} 后重试。",
                e,
                DET_NAME,
                REC_NAME,
                DICT_NAME,
                models_dir(app).display()
            ));
        }
    };

    let spec = |name: &str| manifest.models.iter().find(|m| m.name == name).cloned();
    let det_spec = spec(DET_NAME);
    let rec_spec = spec(REC_NAME);
    let dict_spec = spec(DICT_NAME);

    let model_items: Vec<(PathBuf, Option<FileSpec>, bool)> = vec![
        (det.clone(), det_spec, true),
        (rec.clone(), rec_spec, true),
        (dict.clone(), dict_spec, false),
    ];
    for (idx, (path, sp, is_onnx)) in model_items.iter().enumerate() {
        let ok = if *is_onnx { onnx_file_ok(path) } else { dict_ok(path) };
        if ok {
            continue;
        }
        let Some(sp) = sp else {
            return Err(format!(
                "模型清单里缺少 {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
        };
        let url = format!("{}/{}", BASE_URL, sp.name);
        let base = if idx == 0 { 0.0 } else if idx == 1 { 40.0 } else { 75.0 };
        let span = 35.0;
        on_progress(base as f32, &format!("下载 {}", sp.name));
        let path_ref: &Path = path;
        tauri::async_runtime::block_on(download(
            &url,
            path_ref,
            sp.bytes,
            |p| on_progress((base + span * p) as f32, &format!("下载 {}", sp.name)),
        ))?;
        let actual = sha256_file(path_ref)?;
        if !sp.sha256.is_empty() && actual != sp.sha256.to_lowercase() {
            let _ = std::fs::remove_file(path_ref);
            return Err(format!("{} 校验失败（sha256 不一致），可能下载损坏，请重试", sp.name));
        }
    }

    // onnxruntime 叠加依赖：先复用人脸目录，否则下载共享包。
    if !deps_ready(&deps) {
        if let Some(face_deps) = reuse_face_deps(app) {
            // 直接复用，不拷贝。
            let _ = &root;
            write_marker(&root);
            on_progress(100.0, "模型就绪");
            return Ok(Models {
                det,
                rec,
                dict,
                deps: face_deps,
            });
        }
        on_progress(85.0, "下载运行时依赖");
        let zip = root.join("onnxruntime-deps.zip");
        tauri::async_runtime::block_on(download(
            DEPS_URL,
            &zip,
            DEPS_BYTES,
            |p| on_progress(85.0 + 10.0 * p, "下载运行时依赖"),
        ))?;
        let actual = sha256_file(&zip)?;
        if !DEPS_SHA256.is_empty() && actual != DEPS_SHA256 {
            let _ = std::fs::remove_file(&zip);
            return Err("运行时依赖包校验失败（sha256 不一致），请重试".to_string());
        }
        let staging = root.join("deps-stage");
        let _ = std::fs::remove_dir_all(&staging);
        unzip_to(&zip, &staging)?;
        if !deps_ready(&staging) {
            let _ = std::fs::remove_dir_all(&staging);
            let _ = std::fs::remove_file(&zip);
            return Err("依赖包解压后缺少 onnxruntime".to_string());
        }
        if deps.exists() {
            let _ = std::fs::remove_dir_all(&deps);
        }
        std::fs::rename(&staging, &deps).map_err(|e| format!("就位依赖目录失败: {}", e))?;
        let _ = std::fs::remove_file(&zip);
    }

    write_marker(&root);
    on_progress(100.0, "模型就绪");
    Ok(Models { det, rec, dict, deps })
}

fn write_marker(root: &Path) {
    let marker = Marker {
        tag: TAG.to_string(),
        at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    };
    let _ = std::fs::write(
        root.join("marker.json"),
        serde_json::to_vec_pretty(&marker).unwrap_or_default(),
    );
}

/// 只查状态，不触发下载。
pub fn status(app: &AppHandle) -> (bool, String) {
    let det = models_dir(app).join(DET_NAME);
    let rec = models_dir(app).join(REC_NAME);
    let dict = models_dir(app).join(DICT_NAME);
    let deps = deps_dir(app);
    let ready = onnx_file_ok(&det)
        && onnx_file_ok(&rec)
        && dict_ok(&dict)
        && (deps_ready(&deps) || reuse_face_deps(app).is_some());
    (ready, cache_root(app).to_string_lossy().to_string())
}
