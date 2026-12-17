use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SpanStat {
    pub category: String,
    pub name: String,
    pub count: u64,
    pub total_ms: f64,
    pub avg_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub avg_wait_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HotFunction {
    pub module: String,
    pub symbol: String,
    pub samples: u64,
    pub pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AnomalyAnchor {
    pub start_ms: f64,
    pub end_ms: f64,
    pub kind: String,
    pub level: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GlobalMetrics {
    pub avg_fps: Option<f64>,
    pub min_fps: Option<f64>,
    pub moderate_janks: u64,
    pub severe_janks: u64,
    pub peak_memory_rss_mb: Option<f64>,
    pub avg_process_cpu_pct: Option<f64>,
    pub total_samples: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TraceSummary {
    pub platform: String,
    pub app_name: String,
    pub cpu_cores: u64,
    pub duration_ms: f64,
    pub target_fps: f64,
    pub has_sched_data: bool,
    pub has_cpu_samples: bool,
    pub source_file: String,
    pub global_metrics: GlobalMetrics,
    pub top_spans_by_total: Vec<SpanStat>,
    pub top_spans_by_max: Vec<SpanStat>,
    pub top_hot_functions: Vec<HotFunction>,
    pub anomaly_anchors: Vec<AnomalyAnchor>,
    pub data_notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub platform: String,
    pub is_admin: bool,
    pub wpr_usable: bool,
    pub wpr_available: bool,
    pub xperf_available: bool,
    /// macOS 宿主端 xcrun xctrace 是否可用（非 macOS 恒为 false）。
    #[serde(default)]
    pub xctrace_available: bool,
    /// 是否存在可用的 Android 设备（adb + perfetto）。
    #[serde(default)]
    pub android_available: bool,
    /// 是否存在可用的 HarmonyOS 设备（hdc + hitrace）。
    #[serde(default)]
    pub harmony_available: bool,
    /// 是否找到 adb。
    #[serde(default)]
    pub adb_available: bool,
    /// 是否找到 hdc。
    #[serde(default)]
    pub hdc_available: bool,
    /// Linux：Perfetto tracebox 是否可用（录制）。
    #[serde(default)]
    pub perfetto_available: bool,
    /// Linux：tracebox 录制是否具备所需权限（root 或 tracefs 可写）。
    #[serde(default)]
    pub perfetto_usable: bool,
    /// Linux：trace-cmd 是否可用（降级录制）。
    #[serde(default)]
    pub trace_cmd_available: bool,
    /// Linux：perf 是否可用（降级录制 / 采样）。
    #[serde(default)]
    pub perf_available: bool,
    /// Linux：trace_processor_shell 是否可用（解析）。
    #[serde(default)]
    pub trace_processor_available: bool,
    /// Linux：llvm-symbolizer 是否可用（符号还原）。
    #[serde(default)]
    pub symbolizer_available: bool,
    /// Linux：当前是否可写 tracefs（调度 / 业务打点录制）。
    #[serde(default)]
    pub ftrace_writable: bool,
    /// Linux：perf_event_paranoid 值（-1 表示无法读取）。
    #[serde(default)]
    pub perf_event_paranoid: i32,
    pub supported_extensions: Vec<String>,
    pub notes: String,
}

/// 可录制目标（macOS 本机 / 已启动的 iOS 模拟器 / 已连接或离线的 iOS 真机 /
/// Android 设备 / HarmonyOS 设备）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppleTarget {
    /// 传给 RecordOptions.target_device 的标识：
    /// host / sim:<udid> / device:<udid> / adb:<serial> / hdc:<id>。
    pub id: String,
    pub name: String,
    /// host | ios-simulator | ios-device | android | harmony
    pub kind: String,
    /// macos | ios | android | harmony
    pub platform: String,
    #[serde(default)]
    pub udid: Option<String>,
    /// 当前是否可直接录制（离线真机与未启动模拟器为 false）。
    pub available: bool,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecordOptions {
    #[serde(default)]
    pub target_pid: Option<u32>,
    #[serde(default)]
    pub target_process_name: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    /// 开始录制后执行的启动命令（可选，Windows 下通过 cmd /c 执行，macOS 下通过 /bin/sh -c）。
    #[serde(default)]
    pub startup_command: Option<String>,
    /// 定时录制秒数；> 0 时到达时间后后端自动停止录制并发出事件。
    #[serde(default)]
    pub duration_secs: Option<u64>,
    /// 性能文件（.etl / .trace）存放目录；为空时使用应用默认目录。
    #[serde(default)]
    pub output_dir: Option<String>,
    /// 录制目标：host（本机 macOS）、sim:<udid>（iOS 模拟器）、device:<udid>（iOS 真机）、
    /// adb:<serial>（Android 设备）、hdc:<id>（HarmonyOS 设备）。
    #[serde(default)]
    pub target_device: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordStart {
    pub session_id: String,
    pub started_at_ms: i64,
    pub engine: String,
    pub output_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordStop {
    pub session_id: String,
    pub etl_path: String,
    pub duration_ms: f64,
    pub engine: String,
    pub file_size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRequest {
    pub file_path: String,
    #[serde(default)]
    pub pdb_search_paths: Vec<String>,
    /// Android/HarmonyOS 符号目录（unstripped .so 所在目录或文件路径），供 llvm-symbolizer 使用。
    #[serde(default)]
    pub symbol_paths: Vec<String>,
    /// 可选 llvm-symbolizer 可执行文件路径；为空时自动探测。
    #[serde(default)]
    pub llvm_symbolizer: Option<String>,
    #[serde(default)]
    pub target_fps: Option<f64>,
    #[serde(default)]
    pub target_pid: Option<u32>,
    /// 进程名正则过滤（多个正则之间为 OR，不区分大小写）；为空表示不过滤。
    #[serde(default)]
    pub process_name_patterns: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    pub stage: String,
    pub percent: f64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub db_path: String,
    pub source_path: String,
    pub summary: TraceSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub db_path: String,
    pub file_name: String,
    pub modified_ms: i64,
    pub summary: TraceSummary,
}

// ---------- Internal parsed trace model ----------

#[derive(Debug, Clone, Default)]
pub struct ParsedSpan {
    pub span_id: i64,
    pub parent_id: Option<i64>,
    pub pid: u32,
    pub tid: u32,
    pub span_type: String, // sync | async
    pub cookie: Option<i64>,
    pub category: String,
    pub name: String,
    pub thread_name: String,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub cpu_time_ms: Option<f64>,
    pub wait_time_ms: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedCounter {
    pub ts_ms: f64,
    pub pid: u32,
    pub tid: u32,
    pub category: String,
    pub name: String,
    pub value: f64,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedThreadState {
    pub pid: u32,
    pub tid: u32,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub state: String, // Running | Runnable | Blocked | IO | Sleep
    pub wait_reason: String,
    pub cpu_core: i32,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedSample {
    pub sample_id: i64,
    pub ts_ms: f64,
    pub pid: u32,
    pub tid: u32,
    pub cpu_core: i32,
    pub weight: f64,
    pub stack_id: i64,
    pub stack: Vec<SymbolFrame>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct SymbolFrame {
    pub module: String,
    pub symbol: String,
    pub address: String,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedSystemMetric {
    pub bucket_ms: i64,
    pub pid: u32,
    pub process_cpu_pct: Option<f64>,
    pub memory_rss_mb: Option<f64>,
    pub gpu_time_ms: Option<f64>,
    pub fps: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedFrameJank {
    pub frame_id: i64,
    pub pid: u32,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub budget_ms: f64,
    pub dropped_frames: f64,
    pub jank_level: String,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedThread {
    pub pid: u32,
    pub tid: u32,
    pub process_name: String,
    pub thread_name: String,
    pub is_main: bool,
}

/// Full parsed trace before storage.
#[derive(Debug, Clone, Default)]
pub struct ParsedTrace {
    pub platform: String,
    pub app_name: String,
    pub cpu_cores: u32,
    pub duration_ms: f64,
    pub target_fps: f64,
    pub has_sched_data: bool,
    pub has_cpu_samples: bool,
    pub source_file: String,
    pub meta: HashMap<String, String>,
    pub threads: Vec<ParsedThread>,
    pub spans: Vec<ParsedSpan>,
    pub counters: Vec<ParsedCounter>,
    pub thread_states: Vec<ParsedThreadState>,
    pub samples: Vec<ParsedSample>,
    pub callstacks: Vec<(i64, Vec<SymbolFrame>)>, // stack_id -> frames (depth 0 = top)
    pub system_metrics: Vec<ParsedSystemMetric>,
    pub frame_janks: Vec<ParsedFrameJank>,
    pub notes: Vec<String>,
}
