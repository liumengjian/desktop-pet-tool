//! Isolated LibreOffice runner. No source-document rewriting or text extraction.
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(600);
static SERIAL: AtomicU64 = AtomicU64::new(0);

struct WorkDir { path: PathBuf, parent: PathBuf }
impl WorkDir {
    fn create() -> Result<Self, String> {
        let parent = fs::canonicalize(std::env::temp_dir()).map_err(|e| e.to_string())?;
        for _ in 0..100 {
            let name = format!("dpt-word-{}-{}-{}", std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default().as_nanos(), SERIAL.fetch_add(1, Ordering::Relaxed));
            let path = parent.join(name);
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path, parent }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("创建转换临时目录失败: {e}")),
            }
        }
        Err("无法创建独立转换目录".into())
    }
}
impl Drop for WorkDir {
    fn drop(&mut self) {
        // Refuse recursive removal if the directory was replaced by a link or moved.
        if self.path.parent() == Some(self.parent.as_path())
            && fs::symlink_metadata(&self.path).map(|m| !m.file_type().is_symlink()).unwrap_or(false)
            && fs::canonicalize(&self.path).ok().as_ref() == Some(&self.path) {
            if let Err(e) = fs::remove_dir_all(&self.path) {
                eprintln!("清理 Word 转换临时目录失败 {}: {e}", self.path.display());
            }
        }
    }
}

struct OwnedProcess { child: Child, finished: bool }
impl OwnedProcess {
    fn stop(&mut self) -> Result<(), String> {
        if self.finished { return Ok(()); }
        #[cfg(windows)]
        {
            let mut kill = Command::new("taskkill.exe");
            kill.args(["/PID", &self.child.id().to_string(), "/T", "/F"])
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            crate::proc::hide_console(&mut kill);
            let result = kill.status();
            if !matches!(result, Ok(status) if status.success()) {
                // A process may already have exited between polling and taskkill.
                if self.child.try_wait().map_err(|e| e.to_string())?.is_none() {
                    return Err("终止 Word 转换进程树失败".into());
                }
            }
        }
        #[cfg(not(windows))]
        self.child.kill().map_err(|e| format!("终止转换进程失败: {e}"))?;
        self.child.wait().map_err(|e| format!("等待转换进程清理失败: {e}"))?;
        self.finished = true;
        Ok(())
    }
}
impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if let Err(e) = self.stop() { eprintln!("{e}"); }
    }
}

fn validate_pdf(path: &Path) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| format!("转换引擎未生成 PDF: {e}"))?;
    let mut header = [0; 5];
    file.read_exact(&mut header).map_err(|e| format!("PDF 产物为空或不完整: {e}"))?;
    if &header != b"%PDF-" { return Err("转换产物不是 PDF".into()); }
    let doc = lopdf::Document::load(path).map_err(|e| format!("PDF 产物损坏: {e}"))?;
    if doc.get_pages().is_empty() { return Err("PDF 产物没有页面".into()); }
    Ok(())
}

fn publish_file(src: &Path, dst: &Path, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    if cancelled() { return Err("已取消".into()); }
    // create_new is essential: preserve an existing destination, even during a race.
    let mut output = OpenOptions::new().write(true).create_new(true).open(dst)
        .map_err(|e| format!("创建目标文件失败（不会覆盖已有文件）: {e}"))?;
    let result = (|| {
        let mut input = File::open(src).map_err(|e| e.to_string())?;
        let mut bytes = [0u8; 65536];
        loop {
            if cancelled() { return Err("已取消".into()); }
            let count = input.read(&mut bytes).map_err(|e| e.to_string())?;
            if count == 0 { break; }
            output.write_all(&bytes[..count]).map_err(|e| e.to_string())?;
        }
        output.sync_all().map_err(|e| e.to_string())?;
        if cancelled() { return Err("已取消".into()); }
        Ok(())
    })();
    drop(output);
    if result.is_err() {
        fs::remove_file(dst).map_err(|e| format!("清理未完成的目标文件失败: {e}"))?;
    }
    result
}

/// 旧版 doc/xls 转新格式时的产物校验：必须是带主文档部件的 OOXML 包
fn validate_package(path: &Path, target: &str) -> Result<(), String> {
    let entries = super::zip_min::read_zip(path).map_err(|e| format!("转换产物损坏: {e}"))?;
    let marker = if target == "xlsx" { "xl/workbook.xml" } else { "word/document.xml" };
    if !entries.iter().any(|e| e.name == marker) {
        return Err("转换产物缺少主文档部件".into());
    }
    Ok(())
}

fn filter_for(target: &str) -> Option<&'static str> {
    match target {
        "pdf" => Some("pdf:writer_pdf_Export"),
        "docx" => Some("docx:MS Word 2007 XML"),
        "xlsx" => Some("xlsx:Calc MS Excel 2007 XML"),
        _ => None,
    }
}

/// 用独立 LibreOffice 运行时把源文档转成 target（pdf / docx / xlsx）。
/// 只用于旧版格式或排版还原，不做文本抽取。
pub fn convert_to_with_runtime(
    runtime: &Path,
    src: &Path,
    dst: &Path,
    target: &str,
    cancelled: &dyn Fn() -> bool,
    on_progress: &dyn Fn(f32, &str),
) -> Result<(), String> {
    let filter = filter_for(target).ok_or("不支持的转换目标")?;
    if cancelled() { return Err("已取消".into()); }
    if dst.exists() { return Err("目标文件已存在，拒绝覆盖".into()); }
    let src = fs::canonicalize(src).map_err(|e| format!("源文档不可读: {e}"))?;
    let executable = ["soffice.com", "soffice.exe", "soffice.bin"].iter()
        .map(|name| runtime.join("program").join(name)).find(|path| path.is_file())
        .ok_or("文档转换引擎缺少 program/soffice")?;
    let executable = fs::canonicalize(executable).map_err(|e| e.to_string())?;
    let work = WorkDir::create()?;
    let profile = work.path.join("profile");
    let out = work.path.join("output");
    fs::create_dir(&profile).and_then(|_| fs::create_dir(&out)).map_err(|e| e.to_string())?;
    let profile_url = url::Url::from_directory_path(&profile).map_err(|_| "转换配置目录无效")?;
    let log = File::create(work.path.join("engine.log")).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(executable);
    cmd.arg(format!("-env:UserInstallation={profile_url}"))
        .args(["--headless", "--nologo", "--nodefault", "--nofirststartwizard", "--norestore",
            "--convert-to", filter, "--outdir"])
        .arg(&out).arg(&src).current_dir(&work.path).stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?)).stderr(Stdio::from(log));
    crate::proc::hide_console(&mut cmd);
    on_progress(65.0, "正在保留原始排版转换文档");
    if cancelled() { return Err("已取消".into()); }
    let mut process = OwnedProcess { child: cmd.spawn().map_err(|e| format!("启动文档转换引擎失败: {e}"))?, finished: false };
    eprintln!("Doc convert task started: PID={}, target={}", process.child.id(), target);
    let started = Instant::now();
    let status = loop {
        if cancelled() {
            process.stop()?;
            return Err("已取消".into());
        }
        if started.elapsed() >= TIMEOUT {
            process.stop()?;
            return Err("文档转换超过 10 分钟，已终止本任务进程".into());
        }
        match process.child.try_wait() {
            Ok(Some(status)) => { process.finished = true; break status; }
            Ok(None) => {},
            Err(e) => { process.stop()?; return Err(format!("等待文档转换失败: {e}")); }
        }
        on_progress((65.0 + started.elapsed().as_secs_f32() * 0.1).min(92.0), "正在转换文档");
        std::thread::sleep(Duration::from_millis(150));
    };
    if !status.success() { return Err(format!("文档转换引擎失败: {status}")); }
    if cancelled() { return Err("已取消".into()); }
    on_progress(94.0, "正在校验转换产物");
    let mut name = src.file_stem().ok_or("源文档名称无效")?.to_os_string();
    name.push(".");
    name.push(target);
    let produced = out.join(name);
    if target == "pdf" {
        validate_pdf(&produced)?;
    } else {
        validate_package(&produced, target)?;
    }
    publish_file(&produced, dst, cancelled)?;
    on_progress(100.0, "转换完成");
    Ok(())
}

pub fn convert_with_runtime(
    runtime: &Path,
    src: &Path,
    dst: &Path,
    cancelled: &dyn Fn() -> bool,
    on_progress: &dyn Fn(f32, &str),
) -> Result<(), String> {
    let extension = src.extension().and_then(|s| s.to_str()).unwrap_or("");
    if !extension.eq_ignore_ascii_case("doc") && !extension.eq_ignore_ascii_case("docx") {
        return Err("仅支持 DOC 和 DOCX 文档".into());
    }
    convert_to_with_runtime(runtime, src, dst, "pdf", cancelled, on_progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_and_empty_pdf() {
        let work = WorkDir::create().unwrap();
        let pdf = work.path.join("bad.pdf");
        for contents in [b"".as_slice(), b"not pdf", b"%PDF-1.7\n%%EOF"] {
            fs::write(&pdf, contents).unwrap();
            assert!(validate_pdf(&pdf).is_err());
        }
    }
    #[test]
    fn cancellation_prevents_start_and_destination_creation() {
        let work = WorkDir::create().unwrap();
        let dst = work.path.join("out.pdf");
        assert!(convert_with_runtime(&work.path, &work.path.join("a.docx"), &dst, &|| true, &|_, _| {}).unwrap_err().contains("取消"));
        assert!(!dst.exists());
    }
    #[test]
    fn preserves_existing_destination_and_removes_cancelled_copy() {
        let work = WorkDir::create().unwrap();
        let source = work.path.join("source.pdf");
        let dst = work.path.join("out.pdf");
        fs::write(&source, b"test").unwrap();
        fs::write(&dst, b"keep").unwrap();
        assert!(publish_file(&source, &dst, &|| false).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"keep");
        fs::remove_file(&dst).unwrap();
        let calls = std::cell::Cell::new(0);
        assert!(publish_file(&source, &dst, &|| { calls.set(calls.get() + 1); calls.get() > 1 }).is_err());
        assert!(!dst.exists());
    }
}

