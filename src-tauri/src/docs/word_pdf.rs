//! Word conversion facade; the isolated process implementation is also usable by smoke tests.
use std::path::{Path, PathBuf};
use tauri::AppHandle;

pub fn convert(
    app: &AppHandle,
    src: &Path,
    dst: &Path,
    cancelled: &dyn Fn() -> bool,
    on_progress: &dyn Fn(f32, &str),
) -> Result<(), String> {
    if cancelled() { return Err("已取消".into()); }
    let runtime: PathBuf = super::word_runtime::ensure(app, cancelled, &|p, message| {
        on_progress(p.clamp(0.0, 100.0) * 0.65, message);
    })?;
    convert_with_runtime(&runtime, src, dst, cancelled, on_progress)
}

pub use super::word_pdf_process::convert_with_runtime;
