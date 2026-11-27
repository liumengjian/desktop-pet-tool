//! Key names shared with the settings recorder. Supports held multi-key chords.
pub fn virtual_keys(name: &str) -> Option<Vec<i32>> {
    let upper = name.to_ascii_uppercase();
    if upper.len() == 1 {
        let ch = upper.as_bytes()[0];
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() { return Some(vec![i32::from(ch)]); }
    }
    if let Some(digit) = upper.strip_prefix("NUM").and_then(|n| n.parse::<i32>().ok()) {
        if (0..=9).contains(&digit) { return Some(vec![0x60 + digit]); }
    }
    if let Some(number) = upper.strip_prefix('F').and_then(|n| n.parse::<i32>().ok()) {
        if (1..=24).contains(&number) { return Some(vec![0x70 + number - 1]); }
    }
    let keys = match upper.as_str() {
        "CTRL" | "CONTROL" => vec![0x11],
        "SHIFT" => vec![0x10],
        "ALT" => vec![0x12],
        "WIN" | "META" => vec![0x5B, 0x5C],
        "NUM+" => vec![0x6B],
        "NUM-" => vec![0x6D],
        "NUM*" => vec![0x6A],
        "NUM/" => vec![0x6F],
        "NUM." => vec![0x6E],
        "SPACE" | " " => vec![0x20],
        "TAB" => vec![0x09],
        "ENTER" => vec![0x0D],
        "BACKSPACE" => vec![0x08],
        "DELETE" => vec![0x2E],
        "INSERT" => vec![0x2D],
        "HOME" => vec![0x24],
        "END" => vec![0x23],
        "PAGEUP" => vec![0x21],
        "PAGEDOWN" => vec![0x22],
        "ARROWLEFT" | "LEFT" => vec![0x25],
        "ARROWUP" | "UP" => vec![0x26],
        "ARROWRIGHT" | "RIGHT" => vec![0x27],
        "ARROWDOWN" | "DOWN" => vec![0x28],
        _ => return None,
    };
    Some(keys)
}

pub fn chord_active(cfg: &[String], down: impl Fn(i32) -> bool) -> bool {
    let mut main_key = false;
    if cfg.is_empty() { return false; }
    for key in cfg {
        if !matches!(key.to_ascii_uppercase().as_str(), "CTRL" | "CONTROL" | "SHIFT" | "ALT" | "WIN" | "META") {
            main_key = true;
        }
        let Some(keys) = virtual_keys(key) else { return false };
        if !keys.into_iter().any(&down) { return false; }
    }
    main_key
}

pub fn trigger_on_edge(pressed: bool, previous: bool, snip_visible: bool, recording: bool) -> bool {
    pressed && !previous && !snip_visible && !recording
}

#[cfg(test)]
mod tests {
    use super::*;
    fn active(names: &[&str], pressed: &[i32]) -> bool {
        chord_active(&names.iter().map(|s| s.to_string()).collect::<Vec<_>>(), |vk| pressed.contains(&vk))
    }
    #[test]
    fn hidden_prewarmed_window_allows_activation_but_recording_does_not() {
        assert!(trigger_on_edge(true, false, false, false));
        assert!(!trigger_on_edge(true, true, false, false));
        assert!(!trigger_on_edge(true, false, true, false));
        assert!(!trigger_on_edge(true, false, false, true));
        assert!(!trigger_on_edge(false, false, false, false));
    }
    #[test]
    fn every_main_key_is_required() {
        assert!(!active(&["C", "V"], &[0x43]));
        assert!(!active(&["C", "V"], &[0x56]));
        assert!(active(&["C", "V"], &[0x43, 0x56]));
        assert!(active(&["Ctrl", "Shift", "K"], &[0x11,0x10,0x4B]));
        assert!(!active(&["Ctrl", "Shift", "K"], &[0x11,0x4B]));
    }
    #[test]
    fn function_and_navigation_keys_and_both_win_keys() {
        assert!(active(&["Alt", "F12"], &[0x12,0x7B]));
        assert!(active(&["Win", "Space"], &[0x5C,0x20]));
        assert!(active(&["Win", "Space"], &[0x5B,0x20]));
        assert!(active(&["Ctrl", "ArrowLeft"], &[0x11,0x25]));
        assert!(active(&["F24"], &[0x87]));
        assert!(active(&["Num0", "Num+"], &[0x60,0x6B]));
    }
    #[test]
    fn invalid_or_incomplete_chords_never_fire() {
        assert!(!active(&[], &[]));
        assert!(!active(&["Ctrl"], &[0x11]));
        assert!(!active(&["C", "Invalid"], &[0x43]));
        assert!(!active(&["F25"], &[0x88]));
    }
}
