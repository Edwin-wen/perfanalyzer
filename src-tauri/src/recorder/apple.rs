//! macOS / iOS 录制器：使用 `xcrun xctrace record`（Time Profiler + Points of Interest + Thread State Trace）
//! 录制 `.trace` 录制包，同时用 `log stream` 采集 PointsOfInterest 的 signpost（os-signpost）JSON 日志。
//!
//! 说明（本仓库开发机实测）：
//! - 部分机器的统一日志系统不可用（`xctrace record` 会打印 `The specified URL did not refer to a valid log archive`
//!   且以退出码 2 结束，但 `.trace` 仍会保存）。因此录制器以 trace 目录 + `Trace1.run` 是否生成来判定成败。
//! - iOS 模拟器在部分环境用 `--device <UDID>` 会挂起，因此模拟器复用宿主机的 `--all-processes` 采样，
//!   日志通过 `xcrun simctl spawn <UDID> log stream` 获取；解析器按 `target_device`/`target_pid` 聚焦目标进程。
//! - 目标进程为 iOS 模拟器/真机时，`startup_command` 由 lib.rs 通过 `/bin/sh -c` 执行；
//!   目标为宿主 macOS 且提供了启动命令时，由本模块通过 `xctrace record --launch --` 直接托管启动。
#![cfg(target_os = "macos")]

use crate::storage::models::*;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const XCRUN: &str = "/usr/bin/xcrun";
const LOG_BIN: &str = "/usr/bin/log";
const PS_BIN: &str = "/bin/ps";
const KILL_BIN: &str = "/bin/kill";
const SIMCTL: &str = "/usr/bin/xcrun";
const POI_PREDICATE: &str = "category == \"PointsOfInterest\"";

struct SessionHandles {
    session_id: String,
    started_at_ms: i64,
    trace_path: PathBuf,
    signpost_path: PathBuf,
    xctrace_log: PathBuf,
    record_json: PathBuf,
    xctrace: Child,
    log_stream: Option<Child>,
    target_pid: Option<u32>,
    target_process_name: Option<String>,
    target_device: String,
    target_platform: String,
    startup_command: Option<String>,
    #[allow(dead_code)]
    startup_command_handled: bool,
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

/// 与 sidecar `<session>.record.json` 对应的持久化内容（解析器据此确定目标进程与平台）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecordSidecar {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default)]
    pub target_pid: Option<u32>,
    #[serde(default)]
    pub target_process_name: Option<String>,
    /// host / sim:<udid> / device:<udid>
    #[serde(default)]
    pub target_device: String,
    /// macos / ios
    #[serde(default)]
    pub target_platform: String,
    #[serde(default)]
    pub target_name: Option<String>,
    #[serde(default)]
    pub target_os_version: Option<String>,
    #[serde(default)]
    pub signpost_log: Option<String>,
    #[serde(default)]
    pub startup_command: Option<String>,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub duration_secs: Option<u64>,
}

/// 活动录制句柄（通过会话表按 session_id 查回子进程与路径）。
#[derive(Debug, Clone)]
pub struct ActiveRecording {
    pub session_id: String,
    pub started_at_ms: i64,
    pub trace_path: PathBuf,
    pub signpost_path: PathBuf,
    pub target_pid: Option<u32>,
}

pub fn active_from_start(start: &RecordStart) -> ActiveRecording {
    let path = PathBuf::from(&start.output_path);
    let signpost_path = path.with_file_name(format!("{}.signposts.ndjson", start.session_id));
    ActiveRecording {
        session_id: start.session_id.clone(),
        started_at_ms: start.started_at_ms,
        trace_path: path,
        signpost_path,
        target_pid: None,
    }
}

pub fn is_admin() -> bool {
    // macOS 上 xctrace 录制不需要管理员权限（取不到内核级 CSwitch 数据，线程状态来自 Thread State Trace）。
    false
}

pub fn is_recording_active() -> bool {
    sessions().lock().map(|m| !m.is_empty()).unwrap_or(false)
}

pub fn startup_command_handled(options: &RecordOptions) -> bool {
    // 宿主 macOS 且提供启动命令时，由 xctrace --launch -- 直接托管启动；
    // iOS 模拟器/真机的启动命令（如 simctl launch/spawn）由 lib.rs 通过 /bin/sh -c 执行。
    let target = options.target_device.as_deref().unwrap_or("host").trim();
    let is_host = target.is_empty() || target == "host" || target == "macos";
    is_host && options.startup_command.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false)
}

fn xcrun_available() -> bool {
    Command::new(XCRUN)
        .args(["--find", "xctrace"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn get_device_info() -> DeviceInfo {
    let ok = xcrun_available();
    DeviceInfo {
        platform: "macos".into(),
        is_admin: false,
        wpr_usable: false,
        wpr_available: false,
        xperf_available: false,
        xctrace_available: ok,
        android_available: false,
        harmony_available: false,
        adb_available: false,
        hdc_available: false,
        supported_extensions: vec!["trace".into()],
        notes: if ok {
            "macOS 录制已就绪：使用 xcrun xctrace（Time Profiler + Points of Interest；单进程目标附加 Thread State Trace）录制 .trace，并通过 log stream 采集 PointsOfInterest signpost 日志。支持导入外部 .trace 录制包。全系统/模拟器录制不含 Thread State Trace（避免 dylib 重叠导致 trace 无法导出），CPU% 由采样权重估算。".into()
        } else {
            "未找到 xcrun xctrace：请安装 Xcode 或 Command Line Tools 后重试；当前仍可导入已有的 .trace 录制包（需 xctrace 导出）。".into()
        },
        ..Default::default()
    }
}

pub fn list_processes() -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    let Ok(output) = Command::new(PS_BIN).args(["-axo", "pid=,comm="]).output() else {
        return out;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let mut it = line.trim().splitn(2, char::is_whitespace);
        let Some(pid_str) = it.next() else { continue };
        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        if pid == 0 {
            continue;
        }
        let comm = it.next().unwrap_or("").trim();
        if comm.is_empty() {
            continue;
        }
        let name = Path::new(comm)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(comm)
            .to_string();
        out.push(ProcessEntry { pid, name });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.pid.cmp(&b.pid)));
    out
}

/// 列出可录制目标：本机 macOS、已启动的 iOS 模拟器、已连接/离线的 iOS 真机。
pub fn list_apple_targets() -> Vec<AppleTarget> {
    let mut targets = Vec::new();
    // 1) Host macOS
    let host_name = Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "本机 macOS".into());
    let os_version = Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    targets.push(AppleTarget {
        id: "host".into(),
        name: format!("{host_name}（本机）"),
        kind: "host".into(),
        platform: "macos".into(),
        udid: None,
        available: xcrun_available(),
        detail: Some(match &os_version {
            Some(v) => format!("macOS {v} · xcrun xctrace Time Profiler + POI + Thread State Trace"),
            None => "xcrun xctrace Time Profiler + POI + Thread State Trace".into(),
        }),
    });

    // 2) Booted iOS simulators
    if let Ok(output) = Command::new(SIMCTL)
        .args(["simctl", "list", "devices", "booted", "--json"])
        .output()
    {
        if output.status.success() {
            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                if let Some(devices) = json.get("devices").and_then(|d| d.as_object()) {
                    for (runtime_key, arr) in devices {
                        let raw_runtime = runtime_key.rsplit('.').next().unwrap_or(runtime_key);
                        let runtime_label = raw_runtime
                            .trim_start_matches("iOS-")
                            .trim_start_matches("iOS.")
                            .replace('-', ".")
                            .trim_start_matches("iOS.")
                            .to_string();
                        if let Some(list) = arr.as_array() {
                            for dev in list {
                                if dev.get("state").and_then(|s| s.as_str()) != Some("Booted") {
                                    continue;
                                }
                                let Some(udid) = dev.get("udid").and_then(|s| s.as_str()) else {
                                    continue;
                                };
                                let name = dev.get("name").and_then(|s| s.as_str()).unwrap_or("iOS Simulator");
                                targets.push(AppleTarget {
                                    id: format!("sim:{udid}"),
                                    name: format!("{name}（模拟器）"),
                                    kind: "ios-simulator".into(),
                                    platform: "ios".into(),
                                    udid: Some(udid.to_string()),
                                    available: true,
                                    detail: Some(format!(
                                        "iOS {runtime_label} · 复用宿主 all-processes + simctl log stream；请先从进程列表选择模拟器内 App"
                                    )),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 3) Physical iOS devices (paired / offline shown but unavailable)
    let tmp = std::env::temp_dir().join(format!("pa_devicectl_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let ok = Command::new(XCRUN)
        .args(["devicectl", "list", "devices", "--json-output"])
        .arg(&tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        if let Ok(text) = std::fs::read_to_string(&tmp) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(devices) = json
                    .get("result")
                    .and_then(|r| r.get("devices"))
                    .and_then(|d| d.as_array())
                {
                    for dev in devices {
                        let Some(udid) = dev.get("identifier").and_then(|s| s.as_str()) else {
                            continue;
                        };
                        let props = dev.get("deviceProperties");
                        let conn = dev.get("connectionProperties");
                        let hw = dev.get("hardwareProperties");
                        let name = props
                            .and_then(|p| p.get("name"))
                            .and_then(|s| s.as_str())
                            .unwrap_or("iOS Device");
                        let os_ver = props
                            .and_then(|p| p.get("osVersionNumber"))
                            .and_then(|s| s.as_str())
                            .map(|s| s.to_string());
                        let platform = hw
                            .and_then(|h| h.get("platform"))
                            .and_then(|s| s.as_str())
                            .unwrap_or("iOS");
                        let tunnel = conn
                            .and_then(|c| c.get("tunnelState"))
                            .and_then(|s| s.as_str())
                            .unwrap_or("unavailable");
                        let available = tunnel != "unavailable";
                        let mut detail = format!("{platform} {os_ver}", os_ver = os_ver.clone().unwrap_or_else(|| "?".into()));
                        if !available {
                            detail.push_str(" · 设备离线/未连接（物理设备录制未验证）");
                        } else {
                            detail.push_str(" · 物理设备录制未验证（xcrun xctrace --device）");
                        }
                        targets.push(AppleTarget {
                            id: format!("device:{udid}"),
                            name: format!("{name}（真机）"),
                            kind: "ios-device".into(),
                            platform: "ios".into(),
                            udid: Some(udid.to_string()),
                            available,
                            detail: Some(detail),
                        });
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    targets
}

/// 解析 target_device 字段：返回 (device_type, udid)。
fn parse_target_device(raw: Option<&str>) -> (String, Option<String>) {
    let raw = raw.unwrap_or("").trim();
    if let Some(u) = raw.strip_prefix("sim:") {
        return ("simulator".into(), Some(u.trim().to_string()));
    }
    if let Some(u) = raw.strip_prefix("device:") {
        return ("device".into(), Some(u.trim().to_string()));
    }
    if raw.is_empty() || raw == "host" || raw == "macos" {
        return ("host".into(), None);
    }
    // 裸 UDID 视为真机
    ("device".into(), Some(raw.to_string()))
}

/// 通过 ps 解析目标进程 pid（按名称精确匹配，取第一个）。
fn resolve_pid_by_name(name: &str) -> Option<u32> {
    let output = Command::new(PS_BIN).args(["-axo", "pid=,comm="]).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut found = None;
    for line in text.lines() {
        let mut it = line.trim().splitn(2, char::is_whitespace);
        let Some(pid_str) = it.next() else { continue };
        let Ok(pid) = pid_str.parse::<u32>() else { continue };
        let comm = it.next().unwrap_or("").trim();
        let base = Path::new(comm).file_name().and_then(|s| s.to_str()).unwrap_or(comm);
        if base == name || comm == name {
            found = Some(pid);
            break;
        }
    }
    found
}

/// 判断启动命令是否可以安全地交给 `xctrace --launch -- <argv>`，否则需要 `/bin/sh -c`。
fn launch_argv_from_command(command: &str) -> Option<Vec<String>> {
    // 仅处理简单命令：不含 shell 元字符且首 token 为绝对/相对路径。
    let shell_meta = ['|', '&', ';', '<', '>', '(', ')', '$', '`', '*', '?', '[', ']', '{', '}', '~', '\n', '\r', '\''];
    if command.chars().any(|c| shell_meta.contains(&c)) {
        return None;
    }
    let mut parts = command.split_whitespace();
    let first = parts.next()?;
    if !(first.starts_with('/') || first.starts_with("./") || first.starts_with("../")) {
        return None;
    }
    let mut argv = vec![first.to_string()];
    argv.extend(parts.map(|s| s.to_string()));
    Some(argv)
}

fn build_xctrace_command(
    trace_path: &Path,
    device_type: &str,
    device_udid: Option<&str>,
    options: &RecordOptions,
    target_pid: Option<u32>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "xctrace".into(),
        "record".into(),
        "--template".into(),
        "Time Profiler".into(),
        "--instrument".into(),
        "Points of Interest".into(),
    ];
    // Thread State Trace 只用于单进程目标（--launch / --attach）：
    // 本机实测 --all-processes + Thread State Trace 会因模拟器运行时 dylib 地址重叠导致
    // "Timeline modification failed" 与 "Document Missing Template Error"（trace 无法导出，甚至卡住）。
    let single_process_mode = match device_type {
        "device" => false,
        "simulator" => false,
        _ => options
            .startup_command
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
            || target_pid.is_some(),
    };
    if single_process_mode || device_type == "device" {
        args.push("--instrument".into());
        args.push("Thread State Trace".into());
    }
    args.push("--output".into());
    args.push(trace_path.to_string_lossy().to_string());
    args.push("--no-prompt".into());
    match device_type {
        "device" => {
            if let Some(u) = device_udid {
                args.push("--device".into());
                args.push(u.to_string());
            }
            args.push("--all-processes".into());
        }
        "simulator" => {
            // 模拟器在本机实测用 --device 会挂起、--attach 失败：
            // 改用宿主 --all-processes 采样模拟器进程，并配合 simctl log stream。
            args.push("--all-processes".into());
        }
        _ => {
            if let Some(cmd) = options
                .startup_command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--launch".into());
                args.push("--".into());
                if let Some(argv) = launch_argv_from_command(cmd) {
                    args.extend(argv);
                } else {
                    args.push("/bin/sh".into());
                    args.push("-c".into());
                    args.push(cmd.to_string());
                }
            } else if let Some(pid) = target_pid {
                args.push("--attach".into());
                args.push(pid.to_string());
            } else {
                args.push("--all-processes".into());
            }
        }
    }
    args
}

fn spawn_log_stream(
    device_type: &str,
    device_udid: Option<&str>,
    signpost_path: &Path,
    xctrace_log: &Path,
) -> Result<Child> {
    let file = File::create(signpost_path)
        .with_context(|| format!("无法创建 signpost 日志文件 {}", signpost_path.display()))?;
    let err_file = File::options()
        .create(true)
        .append(true)
        .open(xctrace_log)
        .ok();
    let mut cmd = if device_type == "simulator" {
        let mut c = Command::new(XCRUN);
        c.arg("simctl").arg("spawn");
        if let Some(u) = device_udid {
            c.arg(u);
        }
        // 注意：模拟器环境内的 /usr/bin/log 是 iOS 运行时自带的 log 工具（需要管理员权限），
        // 必须用 PATH 中的 `log`（由 simctl 解析为宿主工具的转发入口）。
        c.arg("log");
        c
    } else if device_type == "device" {
        // 物理设备日志未验证：尝试通过 xcrun devicectl 不可行，跳过 log stream。
        // 返回一个空的 sleep 占位进程，保持子进程字段非空。
        let mut c = Command::new("/bin/sleep");
        c.arg("86400");
        c
    } else {
        Command::new(LOG_BIN)
    };
    cmd.args([
        "stream",
        "--style",
        "ndjson",
        "--signpost",
        "--predicate",
        POI_PREDICATE,
    ]);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::from(file));
    if let Some(ef) = err_file {
        cmd.stderr(Stdio::from(ef));
    } else {
        cmd.stderr(Stdio::null());
    }
    let child = cmd
        .spawn()
        .with_context(|| "启动 log stream 进程失败（用于采集 PointsOfInterest signpost 日志）")?;
    Ok(child)
}

fn terminate_child(child: &mut Child, grace_ms: u64) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    // 先 TERM 再 KILL；SIGINT 用于 xctrace 正常收尾。
    let _ = Command::new(KILL_BIN)
        .arg("-TERM")
        .arg(child.id().to_string())
        .status();
    let deadline = Instant::now() + Duration::from_millis(grace_ms);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn send_signal(pid: u32, sig: &str) {
    let _ = Command::new(KILL_BIN)
        .arg(sig)
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn wait_for_exit(child: &mut Child, timeout: Duration, sigint_first: bool) -> bool {
    if let Ok(Some(_)) = child.try_wait() {
        return true;
    }
    if sigint_first {
        send_signal(child.id(), "-INT");
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return false,
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn trace_has_data(trace_path: &Path) -> bool {
    trace_path.join("Trace1.run").is_dir()
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(md) = std::fs::metadata(path) {
        if md.is_file() {
            return md.len();
        }
    }
    if let Ok(rd) = std::fs::read_dir(path) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(dir_size(&p));
            } else if let Ok(md) = entry.metadata() {
                total = total.saturating_add(md.len());
            }
        }
    }
    total
}

fn tail_of(path: &Path, max_chars: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(max_chars);
    chars[start..].iter().collect::<String>().trim().to_string()
}

pub fn start_record(out_dir: &Path, options: &RecordOptions) -> Result<RecordStart> {
    if is_recording_active() {
        bail!("已有录制会话正在进行，请先停止当前会话。");
    }
    if !xcrun_available() {
        bail!("未找到 xcrun xctrace：请先安装 Xcode 或 Command Line Tools。");
    }
    let _ = std::fs::create_dir_all(out_dir);
    let session_id = format!("rec-{}-{}", now_ms(), std::process::id());
    let trace_path = out_dir.join(format!("{session_id}.trace"));
    let signpost_path = out_dir.join(format!("{session_id}.signposts.ndjson"));
    let xctrace_log = out_dir.join(format!("{session_id}.xctrace.log"));
    let record_json = out_dir.join(format!("{session_id}.record.json"));

    let (device_type, device_udid) = parse_target_device(options.target_device.as_deref());
    let platform = if device_type == "host" { "macos" } else { "ios" };

    // 解析目标 pid：options.target_pid 优先，其次按名称
    let mut target_pid = options.target_pid;
    if target_pid.is_none() {
        if let Some(name) = options
            .target_process_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            target_pid = resolve_pid_by_name(name);
        }
    }

    let has_startup = options
        .startup_command
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let handled = device_type == "host" && has_startup;

    // 预先创建/清空 xctrace 日志文件，子进程 stdout/stderr 直接写入避免管道阻塞。
    {
        let mut f = File::create(&xctrace_log)
            .with_context(|| format!("无法创建 xctrace 日志文件 {}", xctrace_log.display()))?;
        let _ = writeln!(f, "# xctrace record session {session_id}");
    }

    // 启动 log stream 采集 signpost
    let log_stream = spawn_log_stream(&device_type, device_udid.as_deref(), &signpost_path, &xctrace_log)
        .context("启动 signpost 日志采集失败")?;
    // 等待 log stream 进入过滤状态
    std::thread::sleep(Duration::from_millis(500));

    let args = build_xctrace_command(
        &trace_path,
        &device_type,
        device_udid.as_deref(),
        options,
        target_pid,
    );
    let xctrace_out = File::options()
        .create(true)
        .append(true)
        .open(&xctrace_log)
        .with_context(|| format!("无法打开 xctrace 日志 {}", xctrace_log.display()))?;
    let xctrace_err = xctrace_out.try_clone().ok();
    let mut cmd = Command::new(XCRUN);
    // args 以 "xctrace record ..." 开头，完整参数交给 xcrun。
    cmd.args(&args);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::from(xctrace_out));
    if let Some(e) = xctrace_err {
        cmd.stderr(Stdio::from(e));
    }
    let mut xctrace = cmd
        .spawn()
        .with_context(|| format!("启动 xctrace record 失败: xcrun {}", args[1..].join(" ")))?;

    // 等待 xctrace 开始写入 trace。部分机器会立即以退出码 2 结束但 trace 仍有效，
    // 因此以 trace 目录 + Trace1.run 是否存在为准。
    let wait_deadline = Instant::now() + Duration::from_millis(1200);
    loop {
        if trace_has_data(&trace_path) {
            break;
        }
        match xctrace.try_wait() {
            Ok(Some(status)) => {
                if trace_has_data(&trace_path) {
                    break;
                }
                // 给文件系统一点时间，再判一次
                std::thread::sleep(Duration::from_millis(300));
                if trace_has_data(&trace_path) {
                    break;
                }
                let mut ls = log_stream;
                terminate_child(&mut ls, 800);
                let tail = tail_of(&xctrace_log, 1200);
                let code = status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into());
                bail!(
                    "xctrace record 启动失败（退出码 {code}）。请确认 Xcode/xctrace 可用并检查输出目录权限。\n日志尾部：{tail}"
                );
            }
            Ok(None) => {}
            Err(e) => {
                let mut ls = log_stream;
                terminate_child(&mut ls, 800);
                bail!("等待 xctrace record 启动失败：{e}");
            }
        }
        if Instant::now() >= wait_deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !trace_has_data(&trace_path) {
        // 仍在运行但尚未创建 trace：再等 1.5s 后接受（Stop 时会校验）
        std::thread::sleep(Duration::from_millis(1500));
    }

    // 宿主 --launch -- 托管启动时，真实目标 pid 由 ToC 的 target/process 记录（sh 可能 exec 为 App，pid 相同），
    // 不再通过进程名反查 pid，避免误命中同名残留进程；target_process_name 仅用于展示与进程过滤。
    let mut target_process_name = options
        .target_process_name
        .clone()
        .filter(|s| !s.trim().is_empty());
    if target_process_name.is_none() && handled {
        if let Some(cmd) = options.startup_command.as_deref() {
            let argv = launch_argv_from_command(cmd);
            if let Some(first) = argv.as_ref().and_then(|v| v.first()) {
                if let Some(name) = Path::new(first).file_name().and_then(|s| s.to_str()) {
                    target_process_name = Some(name.to_string());
                }
            }
        }
    }

    let started_at_ms = now_ms();
    let sidecar = RecordSidecar {
        session_id: session_id.clone(),
        started_at_ms,
        target_pid,
        target_process_name: target_process_name.clone().or_else(|| {
            target_pid.and_then(|pid| {
                list_processes()
                    .into_iter()
                    .find(|p| p.pid == pid)
                    .map(|p| p.name)
            })
        }),
        target_device: options.target_device.clone().unwrap_or_else(|| "host".into()),
        target_platform: platform.to_string(),
        target_name: None,
        target_os_version: None,
        signpost_log: Some(signpost_path.to_string_lossy().to_string()),
        startup_command: options.startup_command.clone(),
        engine: "xctrace".into(),
        duration_secs: options.duration_secs,
    };
    let _ = std::fs::write(
        &record_json,
        serde_json::to_string_pretty(&sidecar).unwrap_or_default(),
    );

    let handles = SessionHandles {
        session_id: session_id.clone(),
        started_at_ms,
        trace_path: trace_path.clone(),
        signpost_path: signpost_path.clone(),
        xctrace_log,
        record_json,
        xctrace,
        log_stream: Some(log_stream),
        target_pid,
        target_process_name,
        target_device: sidecar.target_device.clone(),
        target_platform: platform.to_string(),
        startup_command: options.startup_command.clone(),
        startup_command_handled: handled,
    };
    sessions()
        .lock()
        .map_err(|e| anyhow::anyhow!("录制会话表不可用: {e}"))?
        .insert(session_id.clone(), handles);

    Ok(RecordStart {
        session_id,
        started_at_ms,
        engine: "xctrace".into(),
        output_path: trace_path.to_string_lossy().to_string(),
    })
}

pub fn stop_record(active: &ActiveRecording) -> Result<RecordStop> {
    let mut handles = {
        let mut map = sessions()
            .lock()
            .map_err(|e| anyhow::anyhow!("录制会话表不可用: {e}"))?;
        map.remove(&active.session_id)
    };
    let Some(mut h) = handles.take() else {
        bail!("录制会话已结束或不存在：{}", active.session_id);
    };

    // 1) 停止 xctrace：SIGINT 触发正常收尾并写盘；超时再 TERM/KILL。
    let stopped_gracefully = wait_for_exit(&mut h.xctrace, Duration::from_secs(20), true);
    if !stopped_gracefully {
        send_signal(h.xctrace.id(), "-TERM");
        if !wait_for_exit(&mut h.xctrace, Duration::from_secs(4), false) {
            let _ = h.xctrace.kill();
            let _ = h.xctrace.wait();
        }
    }
    // 2) 停止 log stream（先 TERM 再 KILL）
    if let Some(mut ls) = h.log_stream.take() {
        if h.target_device.starts_with("device:") {
            let _ = ls.kill();
            let _ = ls.wait();
        } else {
            terminate_child(&mut ls, 1500);
        }
    }
    // 3) 等待文件系统刷盘
    std::thread::sleep(Duration::from_millis(300));

    if !trace_has_data(&h.trace_path) {
        let tail = tail_of(&h.xctrace_log, 1200);
        bail!(
            "xctrace 未生成有效的 .trace 录制包（缺少 Trace1.run）。\n日志尾部：{tail}"
        );
    }
    // 4) 更新 sidecar 的 target_pid（launch 情况下可能在启动后才确定）
    let sidecar = RecordSidecar {
        session_id: h.session_id.clone(),
        started_at_ms: h.started_at_ms,
        target_pid: h.target_pid,
        target_process_name: h.target_process_name.clone(),
        target_device: h.target_device.clone(),
        target_platform: h.target_platform.clone(),
        target_name: None,
        target_os_version: None,
        signpost_log: Some(h.signpost_path.to_string_lossy().to_string()),
        startup_command: h.startup_command.clone(),
        engine: "xctrace".into(),
        duration_secs: None,
    };
    let _ = std::fs::write(
        &h.record_json,
        serde_json::to_string_pretty(&sidecar).unwrap_or_default(),
    );

    let duration_ms = (now_ms() - h.started_at_ms).max(0) as f64;
    let file_size_bytes = dir_size(&h.trace_path);
    Ok(RecordStop {
        session_id: h.session_id.clone(),
        etl_path: h.trace_path.to_string_lossy().to_string(),
        duration_ms,
        engine: "xctrace".into(),
        file_size_bytes,
    })
}

pub fn cancel_record() {
    let removed: Vec<SessionHandles> = match sessions().lock() {
        Ok(mut map) => map.drain().map(|(_, v)| v).collect(),
        Err(_) => Vec::new(),
    };
    for mut h in removed {
        // 取消：直接 TERM/KILL，不保存结果
        send_signal(h.xctrace.id(), "-TERM");
        if !wait_for_exit(&mut h.xctrace, Duration::from_secs(3), false) {
            let _ = h.xctrace.kill();
            let _ = h.xctrace.wait();
        }
        if let Some(mut ls) = h.log_stream.take() {
            terminate_child(&mut ls, 800);
        }
        let _ = std::fs::remove_dir_all(&h.trace_path);
        let _ = std::fs::remove_file(&h.signpost_path);
        let _ = std::fs::remove_file(&h.xctrace_log);
        let _ = std::fs::remove_file(&h.record_json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_argv_simple_command_is_split() {
        let argv = launch_argv_from_command("/tmp/perfmark_apple_client --short 3").unwrap();
        assert_eq!(argv, vec!["/tmp/perfmark_apple_client", "--short", "3"]);
    }

    #[test]
    fn launch_argv_complex_command_uses_shell() {
        assert!(launch_argv_from_command("FOO=1 /tmp/app | tee /tmp/log").is_none());
        assert!(launch_argv_from_command("xcrun simctl launch booted com.example.app").is_none());
    }

    #[test]
    fn target_device_parsing() {
        assert_eq!(parse_target_device(None).0, "host");
        assert_eq!(parse_target_device(Some("host")).0, "host");
        let (k, u) = parse_target_device(Some("sim:ABC-123"));
        assert_eq!(k, "simulator");
        assert_eq!(u.as_deref(), Some("ABC-123"));
        let (k, _) = parse_target_device(Some("device:XYZ"));
        assert_eq!(k, "device");
    }

    #[test]
    fn xctrace_args_for_host_launch() {
        let opts = RecordOptions {
            startup_command: Some("/tmp/perfmark_apple_client --short 3".into()),
            target_device: Some("host".into()),
            ..Default::default()
        };
        let args = build_xctrace_command(Path::new("/tmp/x.trace"), "host", None, &opts, None);
        let joined = args.join(" ");
        assert!(joined.contains("--launch -- /tmp/perfmark_apple_client --short 3"));
        assert!(joined.contains("--instrument Points of Interest"));
        assert!(joined.contains("--instrument Thread State Trace"));
    }

    #[test]
    fn xctrace_args_for_simulator_uses_all_processes() {
        let opts = RecordOptions {
            target_device: Some("sim:UDID".into()),
            ..Default::default()
        };
        let args = build_xctrace_command(Path::new("/tmp/x.trace"), "simulator", Some("UDID"), &opts, Some(1234));
        assert!(args.iter().any(|a| a == "--all-processes"));
        assert!(!args.iter().any(|a| a == "--device"));
        // --all-processes + Thread State Trace 在模拟器运行时会导致 trace 无法导出，必须省略
        let joined = args.join(" ");
        assert!(!joined.contains("Thread State Trace"), "args={joined}");
        let opts2 = RecordOptions {
            target_device: Some("device:UDID".into()),
            ..Default::default()
        };
        let args2 = build_xctrace_command(Path::new("/tmp/x.trace"), "device", Some("UDID"), &opts2, Some(1234));
        assert!(args2.iter().any(|a| a == "--device"));
    }
}
