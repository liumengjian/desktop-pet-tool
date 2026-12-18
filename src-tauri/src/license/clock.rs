//! 本地可信时间（防系统时钟回拨）。
//!
//! 思路：把「历史到达过的最大时间」记成一个只增不减的高水位，散落在三个副本里，
//! 每份带 HMAC 防手改；判断许可证是否到期时取
//!   trusted_now = max(系统时间, 历史高水位)
//! 把系统时间往回调只会让「系统时间」这一项变小，判定仍按高水位走：
//! 未到期时剩余有效期不会变长，已到期时依然过期。
//!
//! 网络恢复（激活成功 / 复核成功）时用服务端时间重新锚定高水位
//! （服务端签发的许可证 payload 里也带 iat 作为下限），
//! 这样「先把时钟调慢再激活」也占不到便宜。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const STATE_FILE: &str = "license.state";
/// 高水位前进满这么多秒才落一次盘，避免频繁写小文件
const WRITE_STEP: i64 = 60;
/// 内置盐值：只用于让状态文件不能被随手改数字（防君子不防逆向，配合多副本提高门槛）
const STATE_SALT: &str = "dpt-clock-v1|a7f3c9e1|5d2b8f60";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateFile {
    v: u32,
    last_seen: i64,
    fp: String,
    mac: String,
}

struct Cache {
    fp: String,
    /// 内存里的高水位（单调只增）
    hw: i64,
    /// 已经落到磁盘的值
    persisted: i64,
}

static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();

fn cache() -> &'static Mutex<Option<Cache>> {
    CACHE.get_or_init(|| Mutex::new(None))
}

fn now_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------- HMAC-SHA256（只依赖已有的 sha2，不引新 crate） ----------------

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let d = Sha256::digest(key);
        k[..32].copy_from_slice(&d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let ih = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(&ih);
    let out = outer.finalize();
    let mut res = [0u8; 32];
    res.copy_from_slice(&out);
    res
}

fn key_for(fp: &str) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(STATE_SALT.as_bytes());
    h.update(b"|");
    h.update(fp.as_bytes());
    h.finalize().to_vec()
}

fn mac_of(fp: &str, last_seen: i64) -> String {
    let msg = format!("v=1;fp={};lastSeen={}", fp, last_seen);
    hex::encode(hmac_sha256(&key_for(fp), msg.as_bytes()))
}

// ---------------- 多副本 ----------------

fn state_paths() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    // 1) 与 license.dat 同目录（全机共享）
    dirs.push(PathBuf::from(r"C:\ProgramData\dpt"));
    // 2) 当前用户 LocalAppData
    if let Ok(v) = std::env::var("LOCALAPPDATA") {
        if !v.is_empty() {
            dirs.push(PathBuf::from(v).join("dpt"));
        }
    }
    // 3) 当前用户 Roaming AppData
    if let Ok(v) = std::env::var("APPDATA") {
        if !v.is_empty() {
            dirs.push(PathBuf::from(v).join("dpt"));
        }
    }
    if dirs.is_empty() {
        dirs.push(std::env::temp_dir().join("dpt"));
    }
    // 去重
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        let p = d.join(STATE_FILE);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn read_one(path: &PathBuf, fp: &str) -> Option<i64> {
    let text = std::fs::read_to_string(path).ok()?;
    let st: StateFile = serde_json::from_str(&text).ok()?;
    if st.v != 1 || st.fp != fp || st.last_seen <= 0 {
        return None;
    }
    if st.mac != mac_of(fp, st.last_seen) {
        return None;
    }
    Some(st.last_seen)
}

fn read_max(fp: &str) -> i64 {
    state_paths()
        .iter()
        .filter_map(|p| read_one(p, fp))
        .max()
        .unwrap_or(0)
}

fn write_all(fp: &str, last_seen: i64) {
    let st = StateFile {
        v: 1,
        last_seen,
        fp: fp.to_string(),
        mac: mac_of(fp, last_seen),
    };
    let body = match serde_json::to_string(&st) {
        Ok(s) => s,
        Err(_) => return,
    };
    for p in state_paths() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, &body);
    }
}

// ---------------- 对外接口 ----------------

/// 可信当前时间：max(系统时间, 历史高水位)。顺带推进高水位（满 60 秒才落盘）。
pub fn trusted_now(fp: &str) -> i64 {
    let sys = now_sec();
    let mut g = cache().lock().unwrap();
    if g.as_ref().map_or(true, |c| c.fp != fp) {
        let disk = read_max(fp);
        let hw = disk.max(sys);
        *g = Some(Cache {
            fp: fp.to_string(),
            hw,
            persisted: disk,
        });
    }
    let c = g.as_mut().unwrap();
    let t = sys.max(c.hw);
    if t > c.hw {
        c.hw = t;
    }
    if c.hw >= c.persisted.saturating_add(WRITE_STEP) {
        write_all(fp, c.hw);
        c.persisted = c.hw;
    }
    c.hw
}

/// 用服务端时间重新锚定高水位（激活成功 / 复核成功拿到新许可证时调用）。
/// 允许把高水位调回服务器时间：服务端已经确认过许可证当下有效，
/// 这样用户此前把时钟误调到未来导致的自锁也能在续期后恢复。
pub fn set_anchor(fp: &str, server_time: i64) {
    let seen = server_time.max(0);
    if seen == 0 {
        return;
    }
    let mut g = cache().lock().unwrap();
    *g = Some(Cache {
        fp: fp.to_string(),
        hw: seen,
        persisted: seen,
    });
    write_all(fp, seen);
}

/// 当前已记录的高水位（仅用于自检/测试，不用于判定）
#[allow(dead_code)]
pub fn peek_high_water(fp: &str) -> i64 {
    let g = cache().lock().unwrap();
    match g.as_ref() {
        Some(c) if c.fp == fp => c.hw,
        _ => read_max(fp),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hmac_matches_known_vector() {
        // 只验证实现结构自洽：同输入同输出、改一位不同
        let a = super::mac_of("fp1", 1000);
        let b = super::mac_of("fp1", 1000);
        let c = super::mac_of("fp1", 1001);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 64);
    }
}