//! HarmonyOS 录制器：通过 `hdc` 调用设备上的 `hitrace` 采集 ftrace 文本（`.ftrace`），
//! 停止时 `hitrace --trace_finish -o <remote>` 写盘后 `hdc file recv` 拉回本地。
//!
//! 说明（本机实测）：
//! - hitrace 需要以 shell 用户运行；`hitrace --trace_begin --buffer_size 32768 <categories>`
//!   在后台持续采集，`hitrace --trace_finish -o /data/local/tmp/x.ftrace <categories>` 停止并输出 ftrace 文本；
//! - 常用类别：`sched graphic ohos app ace binder`（完整列表见设备 `hitrace -l`）；
//! - `hiprofiler_cmd` 的 ftrace-plugin 配置在本机设备始终报 `unknown plugin: ftrace-plugin`，因此主路径使用 hitrace；
//! - 该 trace 包含设备上所有进程的 trace_marker / sched 事件，目标进程过滤由解析阶段完成。

use crate::recorder::device_tools::*;
use crate::storage::models::*;
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 默认 hitrace 类别：调度 + 图形 + 应用 + ArkUI + binder。
pub const DEFAULT_CATEGORIES: &[&str] = &["sched", "graphic", "ohos", "app", "ace", "binder"];

#[derive(Debug, Clone)]
pub struct ActiveRecording {
    pub session_id: String,
    pub started_at_ms: i64,
    pub device_id: String,
    pub remote_path: String,
    pub output_path: PathBuf,
    pub categories: Vec<String>,
}

struct SessionHandles {
    session_id: String,
    started_at_ms: i64,
    device_id: String,
    remote_path: String,
    output_path: PathBuf,
    categories: Vec<String>,
}

fn sessions() -> &'static Mutex<HashMap<String, SessionHandles>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, SessionHandles>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn is_admin() -> bool {
    false
}

pub fn is_recording_active() -> bool {
    sessions().lock().map(|m| !m.is_empty()).unwrap_or(false)
}

pub fn list_processes(device_id: Option<&str>) -> Vec<ProcessEntry> {
    let Some(hdc) = find_tool("hdc") else {
        return Vec::new();
    };
    let id = match resolve_device_id(hdc.as_path(), device_id) {
        Ok(id) => id,
        Err(_) => return Vec::new(),
    };
    list_harmony_processes(&hdc, &id)
        .into_iter()
        .map(|(pid, name)| ProcessEntry { pid, name })
        .collect()
}

fn first_available_device() -> Option<MobileDevice> {
    list_devices(false)
        .into_iter()
        .find(|d| d.platform == DevicePlatform::Harmony && d.available)
        .or_else(|| {
            list_devices(true)
                .into_iter()
                .find(|d| d.platform == DevicePlatform::Harmony && d.available)
        })
}

pub fn resolve_device_id(_hdc: &Path, target_device: Option<&str>) -> Result<String> {
    let raw = target_device.unwrap_or("").trim();
    if let Some(id) = raw
        .strip_prefix("hdc:")
        .or_else(|| raw.strip_prefix("harmony:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(id.to_string());
    }
    if !raw.is_empty()
        && raw != "host"
        && raw != "macos"
        && !raw.starts_with("adb:")
        && !raw.starts_with("android:")
        && !raw.starts_with("sim:")
        && !raw.starts_with("device:")
    {
        return Ok(raw.to_string());
    }
    first_available_device()
        .map(|d| d.id)
        .ok_or_else(|| anyhow!("未找到可用的 HarmonyOS 设备：请连接设备并确认 `hdc list targets` 可见、设备上存在 hitrace。"))
}

fn resolve_pid_by_name(hdc: &Path, device_id: &str, name: &str) -> Option<u32> {
    let procs = list_harmony_processes(hdc, device_id);
    let base = Path::new(name).file_name().and_then(|s| s.to_str()).unwrap_or(name);
    procs
        .iter()
        .find(|(_, n)| n == name || n == base || Path::new(n).file_name().and_then(|s| s.to_str()) == Some(base))
        .map(|(p, _)| *p)
}

fn hitrace_available(hdc: &Path, device_id: &str) -> bool {
    run_device_tool(
        hdc,
        "-t",
        device_id,
        &["shell", "command -v hitrace"],
        Duration::from_secs(5),
    )
    .ok()
    .map(|(ok, out, _)| ok && !out.trim().is_empty())
    .unwrap_or(false)
}

/// 该设备当前是否已有 hitrace 正在采集（`hitrace --trace_dump` 在未录时可能报错，改用 trace_begin 的返回信息不现实，
/// 这里仅通过文件标记与错误提示判断）。
fn parse_categories(options: &RecordOptions) -> Vec<String> {
    let raw = options
        .engine
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "auto" && *s != "hitrace" && *s != "auto-hitrace");
    // engine 字段在 HarmonyOS 下允许写 "hitrace:sched,graphic,ohos" 自定义类别。
    if let Some(eng) = options.engine.as_deref() {
        if let Some(rest) = eng.trim().strip_prefix("hitrace:") {
            let cats: Vec<String> = rest
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !cats.is_empty() {
                return cats;
            }
        }
    }
    let _ = raw;
    DEFAULT_CATEGORIES.iter().map(|s| s.to_string()).collect()
}

pub fn start_record(out_dir: &Path, options: &RecordOptions) -> Result<RecordStart> {
    if is_recording_active() {
        bail!("已有录制会话正在进行，请先停止当前会话。");
    }
    let hdc = find_tool("hdc").ok_or_else(|| {
        anyhow!("未找到 hdc：请安装 HarmonyOS SDK 并将 toolchains 加入 PATH（也可设置 PA_HDC_PATH）。")
    })?;
    let device_id = resolve_device_id(&hdc, options.target_device.as_deref())?;
    if !hitrace_available(&hdc, &device_id) {
        bail!("设备 {device_id} 上未找到 hitrace 可执行文件，无法录制 HarmonyOS Trace。");
    }
    // 如指定了目标进程名但设备上找不到，仅记录提示，仍继续录制（hitrace 为系统级录制，解析阶段可过滤）。
    let mut notes: Vec<String> = Vec::new();
    if let Some(name) = options
        .target_process_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if options.target_pid.is_none() && resolve_pid_by_name(&hdc, &device_id, name).is_none() {
            notes.push(format!("开始录制时在设备上未找到进程「{name}」，如稍后启动应用属正常情况。"));
        }
    }
    let _ = std::fs::create_dir_all(out_dir);
    let session_id = next_session_id("rec-harmony");
    let started_at_ms = now_ms();
    let local_path = out_dir.join(format!("{session_id}.ftrace"));
    let remote_path = format!("/data/local/tmp/{session_id}.ftrace");
    let categories = parse_categories(options);

    let mut args: Vec<String> = vec![
        "-t".into(),
        device_id.clone(),
        "shell".into(),
        "hitrace".into(),
        "--trace_begin".into(),
        "--buffer_size".into(),
        "32768".into(),
    ];
    args.extend(categories.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let (ok, out, err) = run_tool(&hdc, &arg_refs, Duration::from_secs(20))
        .map_err(|e| anyhow!("执行 hitrace --trace_begin 失败：{e}"))?;
    if !ok {
        bail!(
            "hitrace 启动失败（退出码非 0）：{}",
            if err.trim().is_empty() { out.trim() } else { err.trim() }
        );
    }

    let record_json = out_dir.join(format!("{session_id}.record.json"));
    if let Ok(mut f) = File::create(&record_json) {
        let _ = writeln!(
            f,
            "{{\"session_id\":\"{session_id}\",\"device\":\"{device_id}\",\"remote\":\"{remote_path}\",\"categories\":\"{}\",\"notes\":\"{}\"}}",
            categories.join(" "),
            notes.join("; ").replace('"', "\\\"")
        );
    }

    let handles = SessionHandles {
        session_id: session_id.clone(),
        started_at_ms,
        device_id,
        remote_path,
        output_path: local_path.clone(),
        categories,
    };
    sessions()
        .lock()
        .map_err(|e| anyhow!("录制会话表不可用: {e}"))?
        .insert(session_id.clone(), handles);

    Ok(RecordStart {
        session_id,
        started_at_ms,
        engine: "hitrace".into(),
        output_path: local_path.to_string_lossy().to_string(),
    })
}

pub fn active_from_start(start: &RecordStart) -> ActiveRecording {
    let map = sessions().lock().ok();
    let info = map.as_ref().and_then(|m| m.get(&start.session_id)).map(|h| {
        (
            h.device_id.clone(),
            h.remote_path.clone(),
            h.categories.clone(),
        )
    });
    let (device_id, remote_path, categories) = info.unwrap_or_default();
    let output_path = PathBuf::from(&start.output_path);
    ActiveRecording {
        session_id: start.session_id.clone(),
        started_at_ms: start.started_at_ms,
        device_id,
        remote_path,
        output_path,
        categories,
    }
}

pub fn stop_record(active: &ActiveRecording) -> Result<RecordStop> {
    let mut handles = {
        let mut map = sessions()
            .lock()
            .map_err(|e| anyhow!("录制会话表不可用: {e}"))?;
        map.remove(&active.session_id)
    };
    let Some(h) = handles.take() else {
        bail!("录制会话已结束或不存在：{}", active.session_id);
    };
    let hdc = find_tool("hdc").ok_or_else(|| anyhow!("未找到 hdc，无法停止 HarmonyOS 录制。"))?;

    // 1) 停止 hitrace，输出到远端文件
    let mut args: Vec<String> = vec![
        "-t".into(),
        h.device_id.clone(),
        "shell".into(),
        "hitrace".into(),
        "--trace_finish".into(),
        "-o".into(),
        h.remote_path.clone(),
    ];
    args.extend(h.categories.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let (ok, out, err) = run_tool(&hdc, &arg_refs, Duration::from_secs(30))
        .map_err(|e| anyhow!("执行 hitrace --trace_finish 失败：{e}"))?;
    if !ok {
        let _ = run_tool(
            &hdc,
            &["-t", &h.device_id, "shell", "hitrace", "--trace_finish"],
            Duration::from_secs(10),
        );
        bail!(
            "hitrace 停止失败：{}",
            if err.trim().is_empty() { out.trim() } else { err.trim() }
        );
    }

    // 2) 拉取远端 ftrace 文本
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut pulled = false;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        let status = Command::new(&hdc)
            .args([
                "-t",
                &h.device_id,
                "file",
                "recv",
                &h.remote_path,
                &h.output_path.to_string_lossy(),
            ])
            .output();
        match status {
            Ok(o) if o.status.success() => {
                if let Ok(md) = std::fs::metadata(&h.output_path) {
                    if md.len() > 0 {
                        pulled = true;
                        break;
                    }
                    last_err = "远端 Trace 文件为空".into();
                } else {
                    last_err = "hdc file recv 后本地文件不存在".into();
                }
            }
            Ok(o) => {
                last_err = format!(
                    "hdc file recv 失败：{}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
            }
            Err(e) => last_err = format!("执行 hdc 失败：{e}"),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // 3) 清理远端文件
    let _ = run_tool(
        &hdc,
        &["-t", &h.device_id, "shell", "rm", "-f", &h.remote_path],
        Duration::from_secs(5),
    );
    if !pulled {
        bail!(
            "停止 HarmonyOS 录制后未能拉取 Trace：{}",
            if last_err.is_empty() { "未知错误".into() } else { last_err }
        );
    }
    let size = std::fs::metadata(&h.output_path).map(|m| m.len()).unwrap_or(0);
    let duration_ms = (now_ms() - h.started_at_ms).max(0) as f64;
    Ok(RecordStop {
        session_id: h.session_id,
        etl_path: h.output_path.to_string_lossy().to_string(),
        duration_ms,
        engine: "hitrace".into(),
        file_size_bytes: size,
    })
}

pub fn cancel_record() {
    let handles: Vec<SessionHandles> = {
        let mut map = match sessions().lock() {
            Ok(m) => m,
            Err(p) => p.into_inner(),
        };
        map.drain().map(|(_, v)| v).collect()
    };
    if handles.is_empty() {
        return;
    }
    if let Some(hdc) = find_tool("hdc") {
        for h in handles {
            let mut args: Vec<String> = vec![
                "-t".into(),
                h.device_id.clone(),
                "shell".into(),
                "hitrace".into(),
                "--trace_finish".into(),
                "-o".into(),
                h.remote_path.clone(),
            ];
            args.extend(h.categories.iter().cloned());
            let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let _ = run_tool(&hdc, &refs, Duration::from_secs(15));
            let _ = run_tool(
                &hdc,
                &["-t", &h.device_id, "shell", "rm", "-f", &h.remote_path],
                Duration::from_secs(5),
            );
        }
    }
}

/// 把 HarmonyOS 设备转换为统一的可录制目标列表。
pub fn list_targets() -> Vec<AppleTarget> {
    list_devices(false)
        .into_iter()
        .filter(|d| d.platform == DevicePlatform::Harmony)
        .map(|d| AppleTarget {
            id: format!("hdc:{}", d.id),
            name: format!("{}（HarmonyOS 设备）", d.name),
            kind: "harmony".into(),
            platform: "harmony".into(),
            udid: Some(d.id.clone()),
            available: d.available,
            detail: Some(d.detail),
        })
        .collect()
}

pub fn probe_info() -> (bool, bool) {
    let hdc = find_tool("hdc").is_some();
    let devices = list_targets();
    let available = devices.iter().any(|d| d.available);
    (hdc, available)
}
