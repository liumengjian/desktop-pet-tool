//! Runs the exact production conversion process against an explicit standalone runtime.
#[path = "../../../src-tauri/src/docs/word_pdf_process.rs"]
mod word_pdf_process;
mod proc {
    pub fn hide_console(command: &mut std::process::Command) {
        #[cfg(windows)] {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
    }
}
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() < 3 || args.len() > 4 {
        eprintln!("usage: word-pdf-smoke <runtime-root> <input.docx|doc> <output.pdf> [cancel_after_ms]");
        std::process::exit(2);
    }
    let last = std::cell::Cell::new(-1);
    let started = std::time::Instant::now();
    let cancel_after = args.get(3).and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok());
    let result = word_pdf_process::convert_with_runtime(
        std::path::Path::new(&args[0]), std::path::Path::new(&args[1]),
        std::path::Path::new(&args[2]), &|| cancel_after.is_some_and(|ms| started.elapsed().as_millis() >= u128::from(ms)),
        &|percent, message| { let value = percent as i32; if last.replace(value) != value { eprintln!("{percent:.0}% {message}"); } },
    );
    if let Err(error) = result { eprintln!("{error}"); std::process::exit(1); }
}
