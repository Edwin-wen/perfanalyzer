//! 平台录制器门面：Windows 使用原生 ETW（`windows` 模块），macOS 使用 `xcrun xctrace`（`apple` 模块），
//! 其他平台返回明确的不可用提示。

#[cfg(windows)]
pub mod windows;

#[cfg(target_os = "macos")]
pub mod apple;

#[cfg(windows)]
pub use windows::*;

#[cfg(target_os = "macos")]
pub use apple::*;

/// 非 Windows / 非 macOS 平台占位：录制与导入均返回明确的不可用提示。
#[cfg(not(any(windows, target_os = "macos")))]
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
            supported_extensions: Vec::new(),
            notes: "当前平台暂不支持录制与解析：Windows 支持 .etl（ETW），macOS 支持 .trace（xcrun xctrace）。".into(),
        }
    }

    pub fn list_processes() -> Vec<ProcessEntry> {
        Vec::new()
    }

    pub fn start_record(_out_dir: &Path, _options: &RecordOptions) -> anyhow::Result<RecordStart> {
        bail!("当前平台不支持录制：请在 Windows（ETW .etl）或 macOS（xcrun xctrace .trace）上运行 PerfAnalyzer。")
    }

    pub fn stop_record(_active: &ActiveRecording) -> anyhow::Result<RecordStop> {
        bail!("当前平台不支持录制。")
    }

    pub fn cancel_record() {}
}

#[cfg(not(any(windows, target_os = "macos")))]
pub use unsupported::*;
