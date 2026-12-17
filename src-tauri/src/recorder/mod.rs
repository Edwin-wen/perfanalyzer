#[cfg(windows)]
pub mod windows;

/// 非 Windows 平台占位：本版本仅支持 Windows ETL，其余平台返回明确的不可用提示。
#[cfg(not(windows))]
pub mod windows {
    use crate::storage::models::*;
    use anyhow::bail;
    use std::path::{Path, PathBuf};

    pub struct ActiveRecording {
        pub session_id: String,
        pub started_at_ms: i64,
        pub kernel_etl: PathBuf,
        pub user_etl: PathBuf,
        pub merged_etl: Option<PathBuf>,
    }

    pub fn is_admin() -> bool {
        false
    }

    pub fn is_recording_active() -> bool {
        false
    }

    pub fn get_device_info() -> DeviceInfo {
        DeviceInfo {
            platform: std::env::consts::OS.to_string(),
            is_admin: false,
            wpr_usable: false,
            wpr_available: false,
            xperf_available: false,
            supported_extensions: vec!["etl".into()],
            notes: "当前版本仅支持在 Windows 上录制与分析 .etl；其他平台暂未启用。".into(),
        }
    }

    pub fn list_processes() -> Vec<ProcessEntry> {
        Vec::new()
    }

    pub fn start_record(_out_dir: &Path, _options: &RecordOptions) -> anyhow::Result<RecordStart> {
        bail!("当前版本仅支持 Windows ETW 录制，请在 Windows 上运行 PerfAnalyzer。")
    }

    pub fn stop_record(_active: &ActiveRecording) -> anyhow::Result<RecordStop> {
        bail!("当前版本仅支持 Windows ETW 录制。")
    }

    pub fn cancel_record() {}
}
