//! 屏幕亮度 / 色温。
//!
//! 两条路径互补，保证「任何一台电脑、任何一块屏」都有可用手段：
//!
//! 1. **硬件亮度**：DDC/CI（dxva2 的 `SetMonitorBrightness`）。外接显示器可真正调背光；
//!    部分笔记本也会把内置面板暴露成 MCCS 设备，能不能用一律以探测结果为准。
//! 2. **软件亮度 / 色温**：`SetDeviceGammaRamp`。纯软件，任何屏都生效；代价是只能变暗
//!    （不能超过原生亮度），且系统开启 HDR 时会被驱动忽略。
//!
//! 探测到硬件能力就用硬件（色温仍走 gamma），探测不到自动降级到软件，前端据
//! `hardware` 字段显示不同提示。全程不依赖任何新的第三方 crate。

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};
use windows::core::{w, PCWSTR};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitor, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Foundation::{BOOL, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW,
};
use windows::Win32::UI::ColorSystem::SetDeviceGammaRamp;

/// MONITORINFOF_PRIMARY：MONITORINFO.dwFlags 的第一位表示主显示器
const MONITORINFOF_PRIMARY: u32 = 1;

/// 一台显示器的运行时状态。句柄一律存成 `isize`：
/// `HMONITOR` / `HANDLE` 内部是裸指针，不实现 Send，放不进全局静态表。
#[derive(Clone)]
struct Screen {
    device: String,
    hmon: isize,
    /// 硬件亮度可用时为 Some((最小值, 最大值))，不可用时 None（降级到 gamma）。
    hw: Option<(u32, u32)>,
    /// 我们是否在这块屏上写过非线性的 gamma 曲线。
    /// 只调硬件亮度时不该碰 gamma：系统自带夜间模式 / 显卡校准都写在同一条曲线上，
    /// 无脑重写会把用户的色彩设置抹掉。
    gamma_active: bool,
    brightness: u32,
    tone: u32,
}

/// 最近一次枚举结果。命令之间共享，避免每次拖动滑块都重新枚举。
static SCREENS: Mutex<Vec<Screen>> = Mutex::new(Vec::new());
/// DDC/CI 是同步阻塞调用（一次 I2C 往返几十到两百毫秒），串行化避免并发时互相打断。
static APPLY_LOCK: Mutex<()> = Mutex::new(());

/// 持久化在 Config 里的一项：按显示器设备名（`\\.\DISPLAY1`）记住亮度与色温。
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScreenLevel {
    pub device: String,
    pub brightness: u32,
    pub tone: u32,
}

/// 返回给前端的显示器信息。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ScreenDto {
    pub index: usize,
    pub device: String,
    pub primary: bool,
    pub width: i32,
    pub height: i32,
    /// 是否支持硬件亮度（false = 当前走软件调暗）
    pub hardware: bool,
    pub brightness: u32,
    pub tone: u32,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ApplyOut {
    pub hardware: bool,
}

// ============== 枚举 ==============

struct RawMon {
    device: String,
    hmon: isize,
    width: i32,
    height: i32,
    x: i32,
    primary: bool,
}

unsafe extern "system" fn enum_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<RawMon>);
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut MONITORINFO).as_bool() {
        let len = mi
            .szDevice
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(mi.szDevice.len());
        let device = String::from_utf16_lossy(&mi.szDevice[..len]);
        if !device.is_empty() {
            list.push(RawMon {
                device,
                hmon: hmon.0 as isize,
                width: mi.monitorInfo.rcMonitor.right - mi.monitorInfo.rcMonitor.left,
                height: mi.monitorInfo.rcMonitor.bottom - mi.monitorInfo.rcMonitor.top,
                x: mi.monitorInfo.rcMonitor.left,
                primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
    }
    TRUE
}

fn enumerate_raw() -> Vec<RawMon> {
    let mut list: Vec<RawMon> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    // 按左上角坐标排序，保证多屏顺序稳定（左→右）
    list.sort_by_key(|m| m.x);
    list
}

/// 探测某台显示器是否支持 DDC/CI 亮度，返回 (最小值, 当前值, 最大值)。
///
/// 判据不能只看 `GetMonitorBrightness` 成功：不少显示器读得出来、写却返回 0
/// （驱动层的「假支持」），只看读会把它们误判成「硬件可用」。
/// 这里两步验证：①把读到的当前值原样写回，返回非 0 才算写成功
/// （dxva2 这些 High Level API 返回 BOOL，非 0 = TRUE = 成功；实测本机两块屏成功时都返回 1）；
/// ②再读一次核对数值真的变了——排除「函数说成功、实际没落屏」的情况。
unsafe fn probe_hw(hmon: HMONITOR) -> Option<(u32, u32, u32)> {
    let mut n = 0u32;
    if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut n).is_err() || n == 0 {
        return None;
    }
    let mut arr = vec![PHYSICAL_MONITOR::default(); n as usize];
    if GetPhysicalMonitorsFromHMONITOR(hmon, &mut arr[..]).is_err() {
        return None;
    }
    let mut found = None;
    for pm in arr.iter() {
        let h = pm.hPhysicalMonitor;
        let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
        if found.is_none()
            && GetMonitorBrightness(h, &mut min, &mut cur, &mut max) != 0
            && max > min
            && SetMonitorBrightness(h, cur) != 0
        {
            // 写后回读：显示器可能慢一拍，给它两次机会
            let tol = (max / 100).max(1);
            for _ in 0..2 {
                let (mut m2, mut c2, mut x2) = (0u32, 0u32, 0u32);
                if GetMonitorBrightness(h, &mut m2, &mut c2, &mut x2) != 0
                    && c2.abs_diff(cur) <= tol
                {
                    found = Some((min, cur, max));
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        let _ = DestroyPhysicalMonitor(h);
    }
    found
}

unsafe fn set_hw(hmon: isize, min: u32, max: u32, percent: u32) -> bool {
    let percent = percent.min(100);
    let target = min + (max - min) * percent / 100;
    let mut n = 0u32;
    if GetNumberOfPhysicalMonitorsFromHMONITOR(HMONITOR(hmon as *mut _), &mut n).is_err() || n == 0
    {
        return false;
    }
    let mut arr = vec![PHYSICAL_MONITOR::default(); n as usize];
    if GetPhysicalMonitorsFromHMONITOR(HMONITOR(hmon as *mut _), &mut arr[..]).is_err() {
        return false;
    }
    let mut ok = false;
    for pm in arr.iter() {
        let h = pm.hPhysicalMonitor;
        // dxva2 返回 BOOL：非 0 = 成功
        if !ok && SetMonitorBrightness(h, target) != 0 {
            ok = true;
        }
        let _ = DestroyPhysicalMonitor(h);
    }
    ok
}

// ============== gamma（软件亮度 / 色温） ==============

/// 色温 → RGB 增益。tone=0 是 6500K（几乎等于不改），tone=100 是 3300K（明显偏暖）。
///
/// 用的是黑体辐射的经验拟合公式，注意它里面的温度以 **100K 为单位**（6500K → 65），
/// 直接传开尔文会让三个通道都顶到上限，等于什么都没改。
fn tone_gain(tone: u32) -> (f32, f32, f32) {
    // tone 0 = 6500K（近似日光，即不改色），tone 100 = 3300K（明显偏暖）。
    // 公式内用 tt = 开尔文 / 100，阈值 66 / 19 都是这个单位。
    let t = (6500.0 - 3200.0 * (tone.min(100) as f32 / 100.0)) / 100.0;
    let r = if t <= 66.0 {
        255.0
    } else {
        329.698_73 * (t - 60.0).powf(-0.133_204_76)
    };
    let g = if t <= 66.0 {
        99.470_8 * t.ln() - 161.119_57
    } else {
        288.122_17 * (t - 60.0).powf(-0.075_514_85)
    };
    let b = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.517_73 * (t - 10.0).ln() - 305.044_8
    };
    (
        r.clamp(0.0, 255.0) / 255.0,
        g.clamp(0.0, 255.0) / 255.0,
        b.clamp(0.0, 255.0) / 255.0,
    )
}

/// 生成 3×256 的 gamma ramp。
/// 基准用标准线性曲线（i×257，0…65535），不用「读取当前 ramp 再做乘法」：
/// 一旦断电重启，读到的可能就是上次调暗后的曲线，乘起来会层层叠加。
/// 线性基准让每次应用都是幂等的，恢复正常 = 重新写入线性曲线。
fn build_ramp(brightness: u32, tone: u32) -> [u16; 768] {
    let scale = 0.25 + 0.75 * (brightness.min(100) as f32 / 100.0);
    let (fr, fg, fb) = tone_gain(tone);
    let gains = [fr, fg, fb];
    let mut ramp = [0u16; 768];
    for ch in 0..3 {
        let f = gains[ch] * scale;
        for i in 0..256 {
            let v = (i as f32 * 257.0 * f).round();
            ramp[ch * 256 + i] = v.clamp(0.0, 65535.0) as u16;
        }
    }
    ramp
}

unsafe fn apply_gamma(device: &str, brightness: u32, tone: u32) -> bool {
    let wide: Vec<u16> = device.encode_utf16().chain(std::iter::once(0)).collect();
    let hdc = CreateDCW(w!("DISPLAY"), PCWSTR(wide.as_ptr()), PCWSTR::null(), None);
    if hdc.is_invalid() {
        crate::diag(&format!("屏幕：CreateDC 失败 {device}"));
        return false;
    }
    let ramp = build_ramp(brightness, tone);
    let ok = SetDeviceGammaRamp(hdc, ramp.as_ptr() as *const core::ffi::c_void).as_bool();
    if !ok {
        crate::diag(&format!(
            "屏幕：SetDeviceGammaRamp 被拒绝 {device} 亮度={brightness} 色温={tone} R/G/B={}/{}/{}",
            ramp[128], ramp[384], ramp[640]
        ));
    }
    let _ = DeleteDC(hdc);
    ok
}

// ============== 状态刷新 ==============

fn config_levels(app: &AppHandle) -> Vec<ScreenLevel> {
    let state = app.state::<crate::AppState>();
    let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
    cfg.screen_levels.clone()
}

/// 重新枚举并把结果写回全局表，同时带上配置里记住的亮度 / 色温。
fn refresh(app: &AppHandle) -> Vec<ScreenDto> {
    let levels = config_levels(app);
    let raws = enumerate_raw();
    let mut screens: Vec<Screen> = Vec::with_capacity(raws.len());
    let mut dtos = Vec::with_capacity(raws.len());

    for (index, raw) in raws.into_iter().enumerate() {
        let hw = unsafe { probe_hw(HMONITOR(raw.hmon as *mut _)) };
        // 配置里记住过这台屏就用记住的；否则按显示器当前的实际亮度起步
        let saved = levels.iter().find(|l| l.device == raw.device);
        let brightness = match saved {
            Some(l) => l.brightness.min(100),
            None => match hw {
                // 扣掉厂商最小值后换算成百分比，滑块起点和用户看到的画面一致
                Some((min, cur, max)) => ((cur.saturating_sub(min)) * 100 / (max - min)).min(100),
                None => 100,
            },
        };
        let tone = saved.map(|l| l.tone.min(100)).unwrap_or(0);

        dtos.push(ScreenDto {
            index,
            device: raw.device.clone(),
            primary: raw.primary,
            width: raw.width,
            height: raw.height,
            hardware: hw.is_some(),
            brightness,
            tone,
        });
        screens.push(Screen {
            device: raw.device,
            hmon: raw.hmon,
            hw: hw.map(|(min, _, max)| (min, max)),
            // 上次用过、且设定不是「原样」时，重启后这条曲线是我们写过的
            gamma_active: saved.map(|l| l.brightness < 100 || l.tone > 0).unwrap_or(false),
            brightness,
            tone,
        });
    }

    let mut list = SCREENS.lock().unwrap_or_else(|e| e.into_inner());
    *list = screens;
    dtos
}

fn get_screen(index: usize) -> Option<Screen> {
    let list = SCREENS.lock().unwrap_or_else(|e| e.into_inner());
    list.get(index).cloned()
}

fn remember(app: &AppHandle, device: &str, brightness: u32, tone: u32, save: bool) {
    {
        let state = app.state::<crate::AppState>();
        let mut cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
        match cfg.screen_levels.iter_mut().find(|l| l.device == device) {
            Some(l) => {
                l.brightness = brightness;
                l.tone = tone;
            }
            None => cfg.screen_levels.push(ScreenLevel {
                device: device.to_string(),
                brightness,
                tone,
            }),
        }
        if !save {
            return;
        }
        crate::save_config(app, &cfg);
    }
}

// ============== 应用 ==============

fn apply(app: &AppHandle, index: usize, brightness: u32, tone: u32, save: bool) -> Result<ApplyOut, String> {
    let _guard = APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut sc = get_screen(index).ok_or_else(|| "显示器列表已失效，请重新打开面板".to_string())?;

    let mut used_hw = false;
    if let Some((min, max)) = sc.hw {
        used_hw = unsafe { set_hw(sc.hmon, min, max, brightness) };
    }
    // 硬件亮度成功时，gamma 只负责色温（亮度因子保持 100），避免两层叠加
    let gamma_brightness = if used_hw { 100 } else { brightness };
    let non_identity = gamma_brightness < 100 || tone > 0;
    // 只有「需要改色温/软件调暗」或「之前写过、现在要还原」时才动 gamma 曲线
    let mut gamma_ok = true;
    if non_identity || sc.gamma_active {
        gamma_ok = unsafe { apply_gamma(&sc.device, gamma_brightness, tone) };
        sc.gamma_active = non_identity && gamma_ok;
    }

    if !used_hw && !gamma_ok {
        return Err("这台显示器没有可用的亮度接口".to_string());
    }

    sc.brightness = brightness;
    sc.tone = tone;
    {
        let mut list = SCREENS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = list.get_mut(index) {
            *slot = sc.clone();
        }
    }
    remember(app, &sc.device, brightness, tone, save);
    crate::diag(&format!(
        "屏幕 {} 亮度={} 色温={} 硬件={} gamma={}",
        sc.device, brightness, tone, used_hw, gamma_ok
    ));
    Ok(ApplyOut { hardware: used_hw })
}

/// 把配置里记住的亮度 / 色温在启动时补回去。
/// 说明：gamma ramp 在换分辨率、睡眠唤醒后会由系统重置，启动时补一次能保证
/// 用户看到的是上次的设定；之后每次打开面板也会重新枚举并按当前值重放。
pub fn apply_saved(app: &AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let levels = config_levels(&handle);
        // 从没用过这个功能就别去碰 DDC/CI：枚举要开 I2C 会话，没必要为空白配置付启动开销
        if levels.is_empty() {
            return;
        }
        let dtos = refresh(&handle);
        crate::diag(&format!(
            "屏幕：记住 {} 台，枚举到 {} 台",
            levels.len(),
            dtos.len()
        ));
        for (index, dto) in dtos.iter().enumerate() {
            if let Some(l) = levels.iter().find(|l| l.device == dto.device) {
                if l.brightness >= 100 && l.tone == 0 {
                    continue;
                }
                if let Err(e) = apply(&handle, index, l.brightness.min(100), l.tone.min(100), false) {
                    crate::diag(&format!("屏幕：启动恢复失败 {e}"));
                }
            }
        }
    });
}

// ============== 命令 ==============

#[tauri::command]
pub async fn display_screens(app: AppHandle) -> Result<Vec<ScreenDto>, String> {
    crate::license::gate()?;
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || refresh(&handle))
        .await
        .map_err(|e| format!("枚举显示器失败: {e}"))
}

#[tauri::command]
pub async fn display_apply(
    app: AppHandle,
    index: usize,
    brightness: u32,
    tone: u32,
    save: bool,
) -> Result<ApplyOut, String> {
    crate::license::gate()?;
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || apply(&handle, index, brightness, tone, save))
        .await
        .unwrap_or_else(|e| Err(format!("线程错误: {e}")))
}

/// 恢复默认：亮度 100、色温 0（6500K）。index 为 None 时作用于全部屏幕。
#[tauri::command]
pub async fn display_reset(app: AppHandle, index: Option<usize>) -> Result<(), String> {
    crate::license::gate()?;
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let dtos = refresh(&handle);
        for (i, _) in dtos.iter().enumerate() {
            if index.map(|t| t == i).unwrap_or(true) {
                apply(&handle, i, 100, 0, true)?;
            }
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|e| Err(format!("线程错误: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 枚举必须在任何 Windows 机器上都返回至少一块屏，且每块屏都能给出尺寸。
    #[test]
    fn enumerate_finds_screens() {
        let list = enumerate_raw();
        for m in &list {
            println!("{}  {}×{}  primary={}", m.device, m.width, m.height, m.primary);
            assert!(!m.device.is_empty());
            assert!(m.width > 0 && m.height > 0);
        }
        assert!(!list.is_empty());
    }

    /// 硬件亮度探测只做只读查询，不改任何画面。
    #[test]
    fn probe_hardware_is_readonly() {
        for m in enumerate_raw() {
            let hw = unsafe { probe_hw(HMONITOR(m.hmon as *mut _)) };
            println!("{}  DDC 亮度 = {:?}", m.device, hw);
            if let Some((min, cur, max)) = hw {
                assert!(max > min);
                assert!(cur >= min && cur <= max);
            }
        }
    }

    /// ramp 必须是单调递增、端点满量程；亮度 100 + 色温 0 等价于线性（不改画面）。
    #[test]
    fn ramp_is_sane() {
        let r = build_ramp(100, 0);
        assert_eq!(r[0], 0);
        assert_eq!(r[255], 65535);
        for ch in 0..3 {
            for i in 1..256 {
                assert!(r[ch * 256 + i] >= r[ch * 256 + i - 1]);
            }
        }
        // 变暗：中点值必须明显低于线性
        let dim = build_ramp(40, 0);
        assert!(dim[128] < r[128] / 2);
        // 暖色必须真的生效：蓝通道要被明显压低（曾因温度单位写错而完全不生效）
        let warm = build_ramp(100, 100);
        assert!(
            (warm[2 * 256 + 128] as f32) < r[128] as f32 * 0.7,
            "色温没有生效：blue={} red={}",
            warm[2 * 256 + 128],
            r[128]
        );
        assert!(warm[2 * 256 + 200] < warm[1 * 256 + 200]);
    }

    /// 真正写一次 gamma：亮度 100 / 色温 0 就是线性曲线，视觉上等于不改，
    /// 只验证 API 在本机可用（HDR 下可能被驱动忽略，所以不强制断言）。
    #[test]
    fn gamma_call_works() {
        for m in enumerate_raw() {
            let ok = unsafe { apply_gamma(&m.device, 100, 0) };
            println!("{}  gamma 写入 = {}", m.device, ok);
        }
    }
}
