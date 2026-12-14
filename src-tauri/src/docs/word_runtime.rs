//! On-demand, verified LibreOffice runtime cache. No network is used for a valid cache.
use std::{fs, io::Write, path::{Path, PathBuf}, sync::Mutex, time::{Duration, SystemTime, UNIX_EPOCH}};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::AppHandle;

const MANIFEST_JSON: &str = include_str!("../../../deploy/word-runtime/manifest.json");
static INSTALL_LOCK: Mutex<()> = Mutex::new(());
#[derive(Deserialize)]
struct Manifest { tag: String, url: String, sha256: String, bytes: u64, entrypoint: String }
#[derive(Serialize, Deserialize)]
struct Marker { tag: String, sha256: String }
fn err(e: impl std::fmt::Display) -> String { e.to_string() }
fn check_cancel(cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    if cancelled() { Err("已取消".into()) } else { Ok(()) }
}
// Reject junctions as well as ordinary symlinks, including in existing ancestors.
fn safe_path(path: &Path) -> Result<(), String> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(m) => {
                #[cfg(windows)]
                { use std::os::windows::fs::MetadataExt;
                  if m.file_attributes() & 0x400 != 0 { return Err("运行时路径包含重解析点".into()); } }
                if m.file_type().is_symlink() { return Err("运行时路径包含符号链接".into()); }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(err(e)),
        }
    }
    Ok(())
}
fn validate_runtime(root: &Path) -> Result<(), String> {
    for name in ["program/soffice.com", "program/soffice.exe", "program/soffice.bin"] {
        let p = root.join(name); safe_path(&p)?;
        if !p.is_file() || fs::metadata(&p).map_err(err)?.len() == 0 { return Err(format!("Word 运行时文件缺失: {name}")); }
    }
    let share = root.join("share"); safe_path(&share)?;
    if !share.is_dir() { return Err("Word 运行时缺少 share 目录".into()); }
    // 旧版管理映像打包时可能残留未替换的 <installmode> 占位符；LibreOffice 读到它
    // 会判定 bootstrap.ini 损坏并在每次 headless 启动时弹窗。解压后统一回填为便携模式。
    let bootstrap = root.join("program/bootstrap.ini");
    safe_path(&bootstrap)?;
    if let Ok(ini) = fs::read_to_string(&bootstrap) {
        if ini.contains("<installmode>") {
            let fixed = ini.replace("<installmode>", "portable");
            fs::write(&bootstrap, fixed).map_err(err)?;
        }
    }
    Ok(())
}
// Polling is confined to the dedicated caller worker. It keeps cancellation responsive
// even while an HTTP server is silent, without adding an async-runtime dependency.
async fn cancellable<T>(future: impl std::future::Future<Output = T>, cancelled: &dyn Fn() -> bool) -> Result<T, String> {
    use futures_util::{future::{select, Either}, pin_mut};
    let abort = std::future::poll_fn(|cx| {
        if cancelled() { return std::task::Poll::Ready(()); }
        std::thread::sleep(Duration::from_millis(50));
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    });
    pin_mut!(future, abort);
    match select(future, abort).await { Either::Left((v, _)) => Ok(v), Either::Right(_) => Err("已取消".into()) }
}
async fn download(m: &Manifest, path: &Path, cancelled: &dyn Fn()->bool, progress: &dyn Fn(f32,&str)) -> Result<(),String> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(1800)).connect_timeout(Duration::from_secs(30)).build().map_err(err)?;
    let mut response = cancellable(client.get(&m.url).send(), cancelled).await?.map_err(err)?.error_for_status().map_err(err)?;
    let mut file = fs::OpenOptions::new().create_new(true).write(true).open(path).map_err(err)?;
    let mut hash = Sha256::new(); let mut size = 0u64;
    while let Some(chunk) = cancellable(response.chunk(), cancelled).await?.map_err(err)? {
        size = size.checked_add(chunk.len() as u64).ok_or("下载文件过大")?;
        if size > m.bytes { return Err("Word 运行时下载大小超出清单".into()); }
        file.write_all(&chunk).map_err(err)?; hash.update(&chunk);
        progress((size as f64 / m.bytes as f64 * 75.) as f32, "正在下载文档转换组件");
    }
    file.sync_all().map_err(err)?;
    if size != m.bytes || !hex::encode(hash.finalize()).eq_ignore_ascii_case(&m.sha256) { return Err("Word 运行时大小或 SHA256 校验失败".into()); }
    Ok(())
}

pub fn ensure(app: &AppHandle, cancelled: &dyn Fn()->bool, on_progress: &dyn Fn(f32,&str)) -> Result<PathBuf,String> {
    ensure_in(&crate::paths::install_data_root(app).join("word-runtime"), cancelled, on_progress)
}

/// `base` is the word-runtime cache directory, not the installation data root.
pub(crate) fn ensure_in(base: &Path, cancelled: &dyn Fn()->bool, on_progress: &dyn Fn(f32,&str)) -> Result<PathBuf,String> {
    let _lock = loop {
        check_cancel(cancelled)?;
        match INSTALL_LOCK.try_lock() {
            Ok(lock) => break lock,
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => return Err("Word 运行时安装锁异常".into()),
        }
    };
    let m: Manifest = serde_json::from_str(MANIFEST_JSON).map_err(err)?;
    if m.tag.is_empty() || !m.tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') || m.bytes == 0 || m.sha256.len() != 64 || !m.sha256.bytes().all(|b| b.is_ascii_hexdigit()) || m.entrypoint != "program/soffice.com" || !m.url.starts_with("https://") {
        return Err("Word 运行时清单无效".into());
    }
    let target = base.join(&m.tag); let runtime = target.join("runtime");
    safe_path(&target)?;
    let marker_path = target.join("marker.json"); safe_path(&marker_path)?;
    if let Ok(marker) = fs::read(&marker_path).and_then(|b| serde_json::from_slice::<Marker>(&b).map_err(std::io::Error::other)) {
        if marker.tag == m.tag && marker.sha256.eq_ignore_ascii_case(&m.sha256) && validate_runtime(&runtime).is_ok() {
            check_cancel(cancelled)?;
            on_progress(100., "文档转换组件已就绪"); return Ok(runtime);
        }
    }
    fs::create_dir_all(&base).map_err(err)?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).map_err(err)?.as_nanos();
    let work = base.join(format!(".staging-{}-{nonce}", std::process::id()));
    safe_path(&work)?; fs::create_dir(&work).map_err(err)?;
    let result = (|| {
        let archive = work.join("runtime.zip.part");
        on_progress(0., "正在准备文档转换组件");
        tauri::async_runtime::block_on(download(&m, &archive, cancelled, on_progress))?;
        check_cancel(cancelled)?;
        let staged = work.join("install"); fs::create_dir(&staged).map_err(err)?;
        let extracted = staged.join("runtime"); fs::create_dir(&extracted).map_err(err)?;
        on_progress(76., "正在解压文档转换组件");
        extract(&archive, &extracted, &work, cancelled)?;
        validate_runtime(&extracted)?; check_cancel(cancelled)?;
        fs::write(staged.join("marker.json"), serde_json::to_vec(&Marker {tag:m.tag.clone(),sha256:m.sha256.clone()}).map_err(err)?).map_err(err)?;
        // Retain invalid/old data instead of recursively deleting user-owned paths.
        if target.exists() {
            safe_path(&target)?;
            fs::rename(&target, base.join(format!(".obsolete-{}-{nonce}",m.tag))).map_err(err)?;
        }
        fs::rename(&staged, &target).map_err(err)?;
        on_progress(100., "文档转换组件已就绪"); Ok(runtime)
    })();
    // Only this invocation's freshly-created staging directory is removed.
    if safe_path(&work).is_ok() { let _ = fs::remove_dir_all(&work); }
    result
}

fn extract(archive: &Path, destination: &Path, work: &Path, cancelled: &dyn Fn()->bool) -> Result<(),String> {
    use std::process::{Command, Stdio};
    let script = r#"
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$root=[IO.Path]::GetFullPath($env:DPT_WORD_DEST).TrimEnd('\')+'\'
$zip=[IO.Compression.ZipFile]::OpenRead($env:DPT_WORD_ZIP)
try {
 foreach($entry in $zip.Entries) {
  $name=$entry.FullName.Replace('/','\')
  if ([IO.Path]::IsPathRooted($name) -or $name.Contains(':') -or (($name.Split('\') | Where-Object { $_ -eq '..' -or $_.EndsWith('.') -or $_.EndsWith(' ') }).Count -gt 0)) { throw 'Unsafe ZIP path' }
  $mode=($entry.ExternalAttributes -shr 16) -band 0xF000
  if ($mode -eq 0xA000 -or ($entry.ExternalAttributes -band 0x400) -ne 0) { throw 'ZIP links are forbidden' }
  $path=[IO.Path]::GetFullPath([IO.Path]::Combine($root,$name))
  if (!$path.StartsWith($root,[StringComparison]::OrdinalIgnoreCase)) { throw 'ZIP entry escapes destination' }
  if ($name.EndsWith('\')) { [IO.Directory]::CreateDirectory($path) | Out-Null; continue }
  [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)) | Out-Null
  $inputStream=$entry.Open()
  try {
   $outputStream=[IO.File]::Open($path,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
   try { $inputStream.CopyTo($outputStream) } finally { $outputStream.Dispose() }
  } finally { $inputStream.Dispose() }
 }
} finally { $zip.Dispose() }
"#;
    let script_path = work.join("extract.ps1"); fs::write(&script_path,script).map_err(err)?;
    let error_path = work.join("extract-error.txt");
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File"]).arg(&script_path)
        .env("DPT_WORD_DEST",destination).env("DPT_WORD_ZIP",archive).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(fs::File::create(&error_path).map_err(err)?));
    #[cfg(windows)] { use std::os::windows::process::CommandExt; command.creation_flags(0x08000000); }
    let mut child = command.spawn().map_err(err)?;
    let started = std::time::Instant::now();
    loop {
        if cancelled() { let _=child.kill(); let _=child.wait(); return Err("已取消".into()); }
        if started.elapsed() >= Duration::from_secs(600) {
            let _=child.kill(); let _=child.wait();
            return Err("Word 运行时解压超时（10 分钟）".into());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(format!("Word 运行时解压失败: {}", fs::read_to_string(&error_path).unwrap_or_default())),
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => { let _=child.kill(); let _=child.wait(); return Err(err(e)); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempCache(PathBuf);
    impl TempCache {
        fn new() -> Self {
            let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("dpt-word-runtime-test-{}-{nonce}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempCache {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn fake_runtime(root: &Path) {
        fs::create_dir_all(root.join("program")).unwrap();
        fs::create_dir(root.join("share")).unwrap();
        for name in ["soffice.com", "soffice.exe", "soffice.bin"] {
            fs::write(root.join("program").join(name), b"fake test executable").unwrap();
        }
    }

    fn seed_cache(base: &Path) -> PathBuf {
        let manifest: Manifest = serde_json::from_str(MANIFEST_JSON).unwrap();
        let target = base.join(&manifest.tag);
        let runtime = target.join("runtime");
        fake_runtime(&runtime);
        fs::write(target.join("marker.json"), serde_json::to_vec(&Marker {
            tag: manifest.tag, sha256: manifest.sha256,
        }).unwrap()).unwrap();
        runtime
    }

    #[test]
    fn stream_download_checks_size_and_sha256() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        for valid in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            eprintln!("Runtime download test PID={}, port={}", std::process::id(), address.port());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096]; let _ = stream.read(&mut request);
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest").unwrap();
            });
            let temp = TempCache::new();
            let manifest = Manifest {
                tag: "test".into(), url: format!("http://{address}/runtime.zip"),
                sha256: if valid { hex::encode(Sha256::digest(b"test")) } else { "0".repeat(64) },
                bytes: 4, entrypoint: "program/soffice.com".into(),
            };
            let result = tauri::async_runtime::block_on(download(&manifest, &temp.0.join("runtime.part"), &|| false, &|_, _| {}));
            server.join().unwrap();
            assert_eq!(result.is_ok(), valid);
            assert_eq!(fs::read(temp.0.join("runtime.part")).unwrap(), b"test");
            // The listener and accepted socket are gone after the server thread joins.
            assert!(TcpListener::bind(address).is_ok());
        }
    }

    #[test]
    fn matching_marker_uses_offline_cache() {
        let temp = TempCache::new();
        let runtime = seed_cache(&temp.0);
        let progress = std::cell::RefCell::new(Vec::new());
        assert_eq!(ensure_in(&temp.0, &|| false, &|n, _| progress.borrow_mut().push(n)).unwrap(), runtime);
        assert_eq!(*progress.borrow(), vec![100.]);
        // No staging/archive is created on a cache hit.
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn rejects_missing_empty_and_wrong_type_runtime_files() {
        let temp = TempCache::new();
        let runtime = temp.0.join("runtime");
        assert!(validate_runtime(&runtime).is_err());
        fake_runtime(&runtime);
        assert!(validate_runtime(&runtime).is_ok());
        let executable = runtime.join("program/soffice.exe");
        fs::write(&executable, b"").unwrap();
        assert!(validate_runtime(&runtime).is_err());
        fs::remove_file(&executable).unwrap();
        fs::create_dir(&executable).unwrap();
        assert!(validate_runtime(&runtime).is_err());
        fs::remove_dir(&executable).unwrap();
        fs::write(&executable, b"test").unwrap();
        fs::remove_dir(runtime.join("share")).unwrap();
        assert!(validate_runtime(&runtime).is_err());
    }

    #[test]
    fn already_cancelled_creates_no_cache_or_network_request() {
        let temp = TempCache::new();
        let absent = temp.0.join("absent-cache");
        let result = ensure_in(&absent, &|| true, &|_, _| panic!("cancelled work reported progress"));
        assert_eq!(result.unwrap_err(), "已取消");
        assert!(!absent.exists());
    }

    #[test]
    fn cancellation_is_checked_again_before_cache_hit() {
        let temp = TempCache::new();
        seed_cache(&temp.0);
        let calls = std::cell::Cell::new(0);
        let result = ensure_in(&temp.0, &|| {
            let n = calls.get() + 1; calls.set(n); n >= 2
        }, &|_, _| panic!("cancelled cache hit reported success"));
        assert_eq!(result.unwrap_err(), "已取消");
        assert!(calls.get() >= 2);
    }
}
