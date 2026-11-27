//! Executes production cache unit tests without the Tauri application build script.
extern crate self as tauri;
pub struct AppHandle;
pub mod paths {
    pub fn install_data_root(_: &crate::AppHandle) -> std::path::PathBuf {
        std::env::temp_dir().join("dpt-word-runtime-smoke")
    }
}
pub mod async_runtime {
    pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
    }
}
#[path = "../../../src-tauri/src/docs/word_runtime.rs"]
mod word_runtime;
fn main() {
    if let Some(base) = std::env::args_os().nth(1) {
        match word_runtime::ensure_in(std::path::Path::new(&base), &|| false, &|_, message| eprintln!("{message}")) {
            Ok(path) => println!("Runtime ready: {}", path.display()),
            Err(error) => { eprintln!("{error}"); std::process::exit(1); }
        }
    } else {
        eprintln!("Use cargo test --bin word-runtime-smoke, or pass an existing cache base directory.");
    }
}
