//! 平台录制器门面：
//! - 宿主原生：Windows 使用原生 ETW（`windows` 模块），macOS 使用 `xcrun xctrace`（`apple` 模块），
//!   Linux 使用 Perfetto tracebox / trace-cmd + perf / perf（`linux` 模块）；
//! - 移动设备（跨宿主平台）：Android 使用 `adb + perfetto`（`android` 模块），HarmonyOS 使用 `hdc + hitrace`（`harmony` 模块）。
//!
//! `RecordOptions.target_device` 决定录制目标：
//! `host` / `sim:<udid>` / `device:<udid>` 走宿主原生录制器；
//! `adb:<serial>` / `android:<serial>` 走 Android 录制器；
//! `hdc:<id>` / `harmony:<id>` 走 HarmonyOS 录制器。

use crate::storage::models::{AppleTarget, DeviceInfo, ProcessEntry, RecordOptions, RecordStart, RecordStop};

#[cfg(windows)]
pub mod windows;

#[cfg(target_os = "macos")]
pub mod apple;

#[cfg(target_os = "linux")]
pub mod linux;

pub mod android;
pub mod device_tools;
pub mod harmony;

#[cfg(windows)]
mod native {
    pub use super::windows::*;
}

#[cfg(target_os = "macos")]
mod native {
    pub use super::apple::*;
}

#[cfg(target_os = "linux")]
mod native {
    pub use super::linux::*;
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod native {
    pub use super::unsupported::*;
}

/// 非 Windows / macOS / Linux 平台占位：宿主原生录制与导入不可用，
/// 但仍可通过 adb / hdc 录制与解析 Android / HarmonyOS Trace。
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub mod unsupported {
    use crate::storage::models::*;
    use anyhow::bail;
    use std::path::Path;

    #[derive(Debug, Clone)]
    pub struct ActiveRecording {
        pub session_id: String,
        pub started_at_ms: i64,
    }

    pub fn active_from_start(start: &RecordStart) -> ActiveRecording {
        ActiveRecording {
            session_id: start.session_id.clone(),
            started_at_ms: start.started_at_ms,
        }
    }

    pub fn is_admin() -> bool {
        false
    }

    pub fn is_recording_active() -> bool {
        false
    }

    pub fn startup_command_handled(_options: &RecordOptions) -> bool {
        false
    }

    pub fn list_apple_targets() -> Vec<AppleTarget> {
        Vec::new()
    }

    pub fn get_device_info() -> DeviceInfo {
        DeviceInfo {
            platform: std::env::consts::OS.to_string(),
            is_admin: false,
            wpr_usable: false,
            wpr_available: false,
            xperf_available: false,
            xctrace_available: false,
            android_available: false,
            harmony_available: false,
            adb_available: false,
            hdc_available: false,
            supported_extensions: Vec::new(),
            notes: "当前宿主平台不支持本机原生录制：Windows 支持 .etl（ETW），macOS 支持 .trace（xcrun xctrace）；Android 设备可通过 adb + perfetto 录制 .pftrace，HarmonyOS 设备可通过 hdc + hitrace 录制 .ftrace。".into(),
            ..Default::default()
        }
    }

    pub fn list_processes() -> Vec<ProcessEntry> {
        Vec::new()
    }

    pub fn start_record(_out_dir: &Path, _options: &RecordOptions) -> anyhow::Result<RecordStart> {
        bail!("当前宿主平台不支持本机原生录制：请指定 Android（adb:<serial>）或 HarmonyOS（hdc:<id>）设备，或在 Windows / macOS 上录制本机。")
    }

    pub fn stop_record(_active: &ActiveRecording) -> anyhow::Result<RecordStop> {
        bail!("当前宿主平台不支持本机原生录制。")
    }

    pub fn cancel_record() {}
}

/// 读设备类型前缀，返回 (platform, 剩余 id)。
pub enum TargetKind {
    Native,
    Android(String),
    Harmony(String),
}

pub fn target_kind(target_device: Option<&str>) -> TargetKind {
    let raw = target_device.unwrap_or("").trim();
    if let Some(rest) = raw.strip_prefix("adb:").or_else(|| raw.strip_prefix("android:")) {
        return TargetKind::Android(rest.trim().to_string());
    }
    if let Some(rest) = raw.strip_prefix("hdc:").or_else(|| raw.strip_prefix("harmony:")) {
        return TargetKind::Harmony(rest.trim().to_string());
    }
    TargetKind::Native
}

/// 跨平台统一的活动录制句柄（宿主原生 / Android / HarmonyOS）。
#[derive(Debug, Clone)]
pub enum ActiveRecording {
    Native(native::ActiveRecording),
    Android(android::ActiveRecording),
    Harmony(harmony::ActiveRecording),
}

fn base_device_info() -> DeviceInfo {
    native::get_device_info()
}

pub fn get_device_info() -> DeviceInfo {
    let mut info = base_device_info();
    let (adb, android_available) = android::probe_info();
    let (hdc, harmony_available) = harmony::probe_info();
    info.adb_available = adb;
    info.hdc_available = hdc;
    info.android_available = android_available;
    info.harmony_available = harmony_available;
    for ext in ["pftrace", "htrace"] {
        if !info.supported_extensions.iter().any(|e| e == ext) {
            info.supported_extensions.push(ext.to_string());
        }
    }
    // 追加移动设备状态提示
    if adb || android_available {
        let targets = android::list_targets();
        if let Some(t) = targets.iter().find(|t| t.available) {
            info.notes.push_str(&format!(" Android 设备已就绪：{}。", t.name));
        } else if adb {
            info.notes.push_str(" 已找到 adb，但未检测到可用的 Android 设备（设备需开启 USB 调试并存在 perfetto）。");
        }
    }
    if hdc || harmony_available {
        let targets = harmony::list_targets();
        if let Some(t) = targets.iter().find(|t| t.available) {
            info.notes.push_str(&format!(" HarmonyOS 设备已就绪：{}。", t.name));
        } else if hdc {
            info.notes.push_str(" 已找到 hdc，但未检测到可用的 HarmonyOS 设备（设备需存在 hitrace）。");
        }
    }
    info
}

/// 列出全部可录制目标：宿主原生（macOS host/sim/device、Windows/Linux 主机） + Android + HarmonyOS 设备。
pub fn list_record_targets() -> Vec<AppleTarget> {
    let mut targets = native::list_apple_targets();
    targets.extend(android::list_targets());
    targets.extend(harmony::list_targets());
    targets
}

/// 列出指定目标设备上的进程；target_device 为空或宿主类型时走宿主原生命令。
pub fn list_processes_for(target_device: Option<&str>) -> Vec<ProcessEntry> {
    match target_kind(target_device) {
        TargetKind::Android(id) => android::list_processes(Some(&id)),
        TargetKind::Harmony(id) => harmony::list_processes(Some(&id)),
        TargetKind::Native => native::list_processes(),
    }
}

pub fn list_processes() -> Vec<ProcessEntry> {
    native::list_processes()
}

pub fn list_apple_targets() -> Vec<AppleTarget> {
    native::list_apple_targets()
}

pub fn is_recording_active() -> bool {
    native::is_recording_active() || android::is_recording_active() || harmony::is_recording_active()
}

pub fn is_admin() -> bool {
    native::is_admin()
}

pub fn startup_command_handled(options: &RecordOptions) -> bool {
    match target_kind(options.target_device.as_deref()) {
        TargetKind::Native => native::startup_command_handled(options),
        // Android / HarmonyOS 的启动命令由宿主 shell 执行（如 `adb shell am start ...`）。
        _ => false,
    }
}

pub fn start_record(out_dir: &std::path::Path, options: &RecordOptions) -> anyhow::Result<RecordStart> {
    match target_kind(options.target_device.as_deref()) {
        TargetKind::Android(_) => android::start_record(out_dir, options),
        TargetKind::Harmony(_) => harmony::start_record(out_dir, options),
        TargetKind::Native => native::start_record(out_dir, options),
    }
}

pub fn active_from_start(start: &RecordStart) -> ActiveRecording {
    // Linux 宿主原生录制器产出的 engine 以 "perfetto-tracebox" / "trace-cmd+perf" / "perf" 标识，
    // 不会与移动设备的 "perfetto"（Android）/ "hitrace"（HarmonyOS）冲突，默认走 Native。
    match start.engine.as_str() {
        "perfetto" => ActiveRecording::Android(android::active_from_start(start)),
        "hitrace" => ActiveRecording::Harmony(harmony::active_from_start(start)),
        _ => ActiveRecording::Native(native::active_from_start(start)),
    }
}

pub fn stop_record(active: &ActiveRecording) -> anyhow::Result<RecordStop> {
    match active {
        ActiveRecording::Native(a) => native::stop_record(a),
        ActiveRecording::Android(a) => android::stop_record(a),
        ActiveRecording::Harmony(a) => harmony::stop_record(a),
    }
}

pub fn cancel_record() {
    native::cancel_record();
    android::cancel_record();
    harmony::cancel_record();
}
