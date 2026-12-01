//! Windows 子进程窗口控制。
//!
//! 从 GUI 程序启动 `python.exe` 这类控制台程序时，Windows 默认会新建一个黑色
//! 控制台窗口。这里统一使用 `CREATE_NO_WINDOW`，保持 stdout/stderr 管道可用，
//! 但不再闪出控制台窗口。

use std::process::Command;

#[cfg(windows)]
pub fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn hide_console(_cmd: &mut Command) {}

/// 隐藏控制台，并把进程优先级降到「低于正常」。
///
/// 用于证件 OCR 这类 CPU 密集的后台任务：低配机器上让前台界面、键盘鼠标
/// 优先拿到 CPU 时间片，避免识别期间整机明显卡顿；优先级只影响调度让步，
/// 不改变识别结果。
#[cfg(windows)]
pub fn hide_console_low_priority(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
}

#[cfg(not(windows))]
pub fn hide_console_low_priority(_cmd: &mut Command) {}
