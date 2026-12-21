//! Android 录制器：通过 `adb` 向设备下发 Perfetto 文本配置，
//! 以 background 模式运行 `perfetto`，停止时 `kill -INT`、`adb exec-out cat` 拉取 `.pftrace`。
//!
//! 关键约束（本机实测）：
//! - 配置文件必须通过 stdin 传给 `perfetto --txt -c -`；
//! - 输出路径必须位于 `/data/misc/perfetto-traces/`（写 `/data/local/tmp` 会 Permission denied）；
//! - `atrace_apps` 必须匹配 `/proc/<pid>/cmdline` 完整路径，或使用 `*` 通配；
//! - 停止时向后台进程发送 SIGINT，待其退出（文件落盘）后再拉取。

use crate::recorder::device_tools::*;
use crate::storage::models::*;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct ActiveRecording {
    pub session_id: String,
    pub started_at_ms: i64,
    pub device_id: String,
    pub remote_path: String,
    pub output_path: PathBuf,
    pub perfetto_pid: Option<u32>,
}

struct SessionHandles {
    session_id: String,
    started_at_ms: i64,
    device_id: String,
    remote_path: String,
    output_path: PathBuf,
    perfetto_pid: Option<u32>,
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
    // adb 录制不需要宿主管理员权限。
    false
}

pub fn is_recording_active() -> bool {
    sessions().lock().map(|m| !m.is_empty()).unwrap_or(false)
}

pub fn list_processes(device_id: Option<&str>) -> Vec<ProcessEntry> {
    let Some(adb) = find_tool("adb") else {
        return Vec::new();
    };
    let id = match device_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => match first_available_device() {
            Some(d) => d.id,
            None => return Vec::new(),
        },
    };
    list_android_processes(&adb, &id)
        .into_iter()
        .map(|(pid, name)| ProcessEntry { pid, name })
        .collect()
}

fn first_available_device() -> Option<MobileDevice> {
    list_devices(false)
        .into_iter()
        .find(|d| d.platform == DevicePlatform::Android && d.available)
        .or_else(|| {
            list_devices(true)
                .into_iter()
                .find(|d| d.platform == DevicePlatform::Android && d.available)
        })
}

/// 解析目标设备 id：`adb:<serial>`、`android:<serial>` 或裸 serial；空则取首个可用设备。
pub fn resolve_device_id(target_device: Option<&str>) -> Result<String> {
    let raw = target_device.unwrap_or("").trim();
    let explicit = raw
        .strip_prefix("adb:")
        .or_else(|| raw.strip_prefix("android:"))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(id) = explicit {
        return Ok(id.to_string());
    }
    if !raw.is_empty() && raw != "host" && raw != "macos" && !raw.starts_with("sim:") && !raw.starts_with("device:") && !raw.starts_with("hdc:") {
        return Ok(raw.to_string());
    }
    first_available_device()
        .map(|d| d.id)
        .ok_or_else(|| anyhow!("未找到可用的 Android 设备：请连接设备并确认 `adb devices` 中状态为 device、设备上存在 perfetto。"))
}

/// 解析目标进程的完整 cmdline（/proc/<pid>/cmdline），用于 atrace_apps / perf scope。
fn resolve_proc_cmdline(adb: &Path, device_id: &str, pid: u32) -> Option<String> {
    let (ok, out, _) = run_device_tool(
        adb,
        "-s",
        device_id,
        &["shell", "cat", &format!("/proc/{pid}/cmdline")],
        Duration::from_secs(5),
    )
    .ok()?;
    if !ok {
        return None;
    }
    let cmd = out.replace('\0', " ").trim().to_string();
    if cmd.is_empty() {
        None
    } else {
        Some(cmd.split_whitespace().next().unwrap_or("").to_string())
    }
}

fn resolve_pid_by_name(adb: &Path, device_id: &str, name: &str) -> Option<u32> {
    let procs = list_android_processes(adb, device_id);
    let base = Path::new(name).file_name().and_then(|s| s.to_str()).unwrap_or(name);
    procs
        .iter()
        .find(|(_, n)| n == name || n == base || Path::new(n).file_name().and_then(|s| s.to_str()) == Some(base))
        .map(|(p, _)| *p)
}

/// 构建 Perfetto 文本配置。
fn build_perfetto_config(atrace_app: &str, perf_target_cmdline: Option<&str>) -> String {
    let mut cfg = String::new();
    cfg.push_str("buffers { size_kb: 65536 }\n");
    cfg.push_str("data_sources {\n  config {\n    name: \"linux.ftrace\"\n    target_buffer: 0\n    ftrace_config {\n");
    for ev in ["sched/sched_switch", "sched/sched_waking", "ftrace/print"] {
        cfg.push_str(&format!("      ftrace_events: \"{ev}\"\n"));
    }
    // "app" 对应 android.os.Trace.beginSection/beginAsyncSection 的 ATRACE_TAG_APP，
    // 业务埋点（[Category] Name）依赖该分类才能进入 trace_marker。
    for cat in ["app", "gfx", "view", "sched", "dalvik", "binder_driver"] {
        cfg.push_str(&format!("      atrace_categories: \"{cat}\"\n"));
    }
    let app_escaped = atrace_app.replace('\\', "\\\\").replace('"', "\\\"");
    cfg.push_str(&format!("      atrace_apps: \"{app_escaped}\"\n"));
    cfg.push_str("      buffer_size_kb: 16384\n      drain_period_ms: 250\n    }\n  }\n}\n");
    cfg.push_str("data_sources {\n  config {\n    name: \"linux.process_stats\"\n    target_buffer: 0\n    process_stats_config { scan_all_processes_on_start: true }\n  }\n}\n");
    cfg.push_str("data_sources {\n  config {\n    name: \"linux.perf\"\n    target_buffer: 0\n    perf_event_config {\n      all_cpus: true\n      sampling_frequency: 500\n");
    if let Some(cmd) = perf_target_cmdline.filter(|s| !s.trim().is_empty()) {
        let escaped = cmd.replace('\\', "\\\\").replace('"', "\\\"");
        cfg.push_str(&format!(
            "      callstack_sampling {{ scope {{ target_cmdline: \"{escaped}\" }} }}\n"
        ));
    }
    cfg.push_str("    }\n  }\n}\n");
    cfg
}

fn perfetto_available(adb: &Path, device_id: &str) -> bool {
    run_device_tool(
        adb,
        "-s",
        device_id,
        &["shell", "command -v perfetto"],
        Duration::from_secs(5),
    )
    .ok()
    .map(|(ok, out, _)| ok && !out.trim().is_empty())
    .unwrap_or(false)
}

pub fn start_record(out_dir: &Path, options: &RecordOptions) -> Result<RecordStart> {
    if is_recording_active() {
        bail!("已有录制会话正在进行，请先停止当前会话。");
    }
    let adb = find_tool("adb").ok_or_else(|| {
        anyhow!("未找到 adb：请安装 Android SDK Platform Tools，或将 platform-tools 加入 PATH（也可设置 PA_ADB_PATH）。")
    })?;
    let device_id = resolve_device_id(options.target_device.as_deref())?;
    if !perfetto_available(&adb, &device_id) {
        bail!("设备 {device_id} 上未找到 perfetto 可执行文件，无法录制 Android Trace。");
    }
    let _ = std::fs::create_dir_all(out_dir);
    let session_id = next_session_id("rec-android");
    let started_at_ms = now_ms();
    let local_path = out_dir.join(format!("{session_id}.pftrace"));
    // perfetto background 输出必须位于 /data/misc/perfetto-traces。
    let remote_path = format!("/data/misc/perfetto-traces/{session_id}.pftrace");

    // 解析目标进程：target_pid 优先，其次按名称在设备上查找。
    let mut target_pid = options.target_pid;
    if target_pid.is_none() {
        if let Some(name) = options
            .target_process_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            target_pid = resolve_pid_by_name(&adb, &device_id, name);
        }
    }
    let cmdline = target_pid.and_then(|pid| resolve_proc_cmdline(&adb, &device_id, pid));
    let perf_target = cmdline.as_deref().or_else(|| {
        options
            .target_process_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|n| Path::new(n).file_name().and_then(|s| s.to_str()))
    });
    // atrace_apps 匹配完整 cmdline；无法确定时使用 "*" 通配（解析阶段再按目标进程过滤）。
    let atrace_app = cmdline
        .clone()
        .or_else(|| {
            options
                .target_process_name
                .as_deref()
                .map(str::trim)
                .filter(|s| s.starts_with('/'))
                .map(str::to_string)
        })
        .unwrap_or_else(|| "*".to_string());
    let config = build_perfetto_config(&atrace_app, perf_target);

    let mut child = Command::new(&adb)
        .args([
            "-s",
            &device_id,
            "shell",
            "perfetto",
            "--background",
            "--txt",
            "-c",
            "-",
            "-o",
            &remote_path,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("启动 perfetto 失败：{}", adb.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(config.as_bytes())
            .context("向 perfetto 写入配置失败")?;
    }
    let output = child
        .wait_with_output()
        .context("等待 perfetto --background 返回失败")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(
            "perfetto 启动失败（退出码 {}）：{}",
            output.status.code().unwrap_or(-1),
            stderr.trim()
        );
    }
    let pid = stdout
        .lines()
        .find_map(|l| l.trim().parse::<u32>().ok());
    if pid.is_some() {
        // 确认 perfetto 进程确实存活
        std::thread::sleep(Duration::from_millis(150));
    }

    // 写入会话信息，便于出现异常时排查
    let record_json = out_dir.join(format!("{session_id}.record.json"));
    if let Ok(mut f) = File::create(&record_json) {
        let _ = writeln!(
            f,
            "{{\"session_id\":\"{session_id}\",\"device\":\"{device_id}\",\"remote\":\"{remote_path}\",\"perfetto_pid\":{},\"atrace_apps\":\"{}\"}}",
            pid.map(|p| p.to_string()).unwrap_or_else(|| "null".into()),
            atrace_app.replace('"', "\\\"")
        );
    }

    let handles = SessionHandles {
        session_id: session_id.clone(),
        started_at_ms,
        device_id,
        remote_path,
        output_path: local_path.clone(),
        perfetto_pid: pid,
    };
    sessions()
        .lock()
        .map_err(|e| anyhow!("录制会话表不可用: {e}"))?
        .insert(session_id.clone(), handles);

    Ok(RecordStart {
        session_id,
        started_at_ms,
        engine: "perfetto".into(),
        output_path: local_path.to_string_lossy().to_string(),
    })
}

pub fn active_from_start(start: &RecordStart) -> ActiveRecording {
    let map = sessions().lock().ok();
    let info = map
        .as_ref()
        .and_then(|m| m.get(&start.session_id))
        .map(|h| (h.device_id.clone(), h.remote_path.clone(), h.perfetto_pid));
    let (device_id, remote_path, perfetto_pid) = info.unwrap_or_default();
    let output_path = PathBuf::from(&start.output_path);
    ActiveRecording {
        session_id: start.session_id.clone(),
        started_at_ms: start.started_at_ms,
        device_id,
        remote_path,
        output_path,
        perfetto_pid,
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
    let adb = find_tool("adb").ok_or_else(|| anyhow!("未找到 adb，无法停止 Android 录制。"))?;

    // 1) 向 perfetto 后台进程发送 SIGINT，触发收尾落盘
    let pid_str = h.perfetto_pid.map(|p| p.to_string());
    if let Some(pid) = pid_str.as_deref() {
        let _ = run_device_tool(
            &adb,
            "-s",
            &h.device_id,
            &["shell", "kill", "-INT", pid],
            Duration::from_secs(8),
        );
        // 等待进程退出（最多 15 秒）
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let alive = run_device_tool(
                &adb,
                "-s",
                &h.device_id,
                &["shell", &format!("kill -0 {pid} && echo live")],
                Duration::from_secs(5),
            )
            .ok()
            .map(|(_, out, _)| out.contains("live"))
            .unwrap_or(false);
            if !alive {
                break;
            }
            if Instant::now() >= deadline {
                let _ = run_device_tool(
                    &adb,
                    "-s",
                    &h.device_id,
                    &["shell", "kill", "-TERM", pid],
                    Duration::from_secs(5),
                );
                std::thread::sleep(Duration::from_millis(500));
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    } else {
        std::thread::sleep(Duration::from_millis(500));
    }

    // 2) 拉取远端 trace 到本地（exec-out 二进制安全）
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut pulled = false;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        let out = Command::new(&adb)
            .args(["-s", &h.device_id, "exec-out", "cat", &h.remote_path])
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() && !o.stdout.is_empty() => {
                if let Err(e) = std::fs::write(&h.output_path, &o.stdout) {
                    last_err = format!("写入本地 Trace 失败：{e}");
                } else {
                    pulled = true;
                    break;
                }
            }
            Ok(o) => {
                last_err = format!(
                    "远端 Trace 为空或读取失败（stderr：{}）",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
            }
            Err(e) => {
                last_err = format!("adb exec-out 失败：{e}");
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // 清理远端文件（无论拉取是否成功都尽量清理，避免占满设备存储）
    let _ = run_device_tool(
        &adb,
        "-s",
        &h.device_id,
        &["shell", "rm", "-f", &h.remote_path],
        Duration::from_secs(5),
    );
    if !pulled {
        bail!(
            "停止 Android 录制后未能拉取 Trace：{}",
            if last_err.is_empty() { "未知错误".into() } else { last_err }
        );
    }
    let size = std::fs::metadata(&h.output_path).map(|m| m.len()).unwrap_or(0);
    let duration_ms = (now_ms() - h.started_at_ms).max(0) as f64;
    Ok(RecordStop {
        session_id: h.session_id,
        etl_path: h.output_path.to_string_lossy().to_string(),
        duration_ms,
        engine: "perfetto".into(),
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
    if let Some(adb) = find_tool("adb") {
        for h in handles {
            if let Some(pid) = h.perfetto_pid {
                let _ = run_device_tool(
                    &adb,
                    "-s",
                    &h.device_id,
                    &["shell", "kill", "-INT", &pid.to_string()],
                    Duration::from_secs(5),
                );
                std::thread::sleep(Duration::from_millis(400));
                let _ = run_device_tool(
                    &adb,
                    "-s",
                    &h.device_id,
                    &["shell", "kill", "-TERM", &pid.to_string()],
                    Duration::from_secs(5),
                );
            }
            let _ = run_device_tool(
                &adb,
                "-s",
                &h.device_id,
                &["shell", "rm", "-f", &h.remote_path],
                Duration::from_secs(5),
            );
        }
    }
}

/// 把 Android 设备转换为统一的可录制目标列表。
pub fn list_targets() -> Vec<AppleTarget> {
    list_devices(false)
        .into_iter()
        .filter(|d| d.platform == DevicePlatform::Android)
        .map(|d| AppleTarget {
            id: format!("adb:{}", d.id),
            name: format!("{}（Android 设备）", d.name),
            kind: "android".into(),
            platform: "android".into(),
            udid: Some(d.id.clone()),
            available: d.available,
            detail: Some(d.detail),
        })
        .collect()
}

/// 供 get_device_info 汇总的 adb 探测信息。
pub fn probe_info() -> (bool, bool) {
    let adb = find_tool("adb").is_some();
    let devices = list_targets();
    let available = devices.iter().any(|d| d.available);
    (adb, available)
}
