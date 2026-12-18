//! Linux 录制器：
//! - 首选 Perfetto `tracebox`（`--background-wait --txt` + pbtxt 配置），录制 ftrace
//!   `sched_switch`/`sched_waking`/`ftrace/print`、`linux.process_stats` 与（有权限时）`linux.perf`；
//! - 无 tracebox 时降级 `trace-cmd record` + `perf record`；
//! - 无任何 ftrace 权限时仍可用 `perf record` 做纯采样（engine = perf）。
#![cfg(target_os = "linux")]

use crate::parser::perfetto_linux as perfetto;
use crate::storage::models::*;
use anyhow::{anyhow, bail, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TRACEBOX_OUTPUT_TAG: &str = "perfetto-tracebox";
const TRACE_CMD_OUTPUT_TAG: &str = "trace-cmd+perf";
const PERF_OUTPUT_TAG: &str = "perf";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 有效 UID 是否为 0。
pub fn is_admin() -> bool {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let fields: Vec<&str> = rest.split_whitespace().collect();
                if fields.len() >= 2 {
                    return fields[1] == "0";
                }
            }
        }
    }
    false
}

/// 当前用户是否可写 tracefs（ftrace 录制权限）。
pub fn ftrace_writable() -> bool {
    for root in ["/sys/kernel/tracing", "/sys/kernel/debug/tracing"] {
        let enable = Path::new(root).join("events/sched/sched_switch/enable");
        let marker = Path::new(root).join("trace_marker");
        let enable_ok = std::fs::OpenOptions::new()
            .write(true)
            .open(&enable)
            .is_ok();
        let marker_ok = std::fs::OpenOptions::new()
            .write(true)
            .open(&marker)
            .is_ok();
        if enable_ok && marker_ok {
            return true;
        }
    }
    false
}

pub fn perf_event_paranoid() -> i32 {
    std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(-1)
}

/// perf 采样是否可用：root，或 perf_event_paranoid <= 2（无 root 时建议 <= 1）。
fn perf_usable() -> bool {
    is_admin() || (perf_event_paranoid() >= -1 && perf_event_paranoid() <= 2)
}

pub fn find_tracebox() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PA_TRACEBOX") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in ["tracebox", "binaries/tracebox"] {
                let cand = dir.join(rel);
                if cand.is_file() {
                    return Some(cand);
                }
            }
            if let Some(parent) = dir.parent() {
                for rel in ["tracebox", "binaries/tracebox"] {
                    let cand = parent.join(rel);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
                // Tauri deb / AppImage 资源目录：/usr/lib/<package_name>/binaries/tracebox
                for pkg in ["perfanalyzer", "PerfAnalyzer"] {
                    for rel in ["binaries/tracebox", "tracebox"] {
                        let cand = parent.join("lib").join(pkg).join(rel);
                        if cand.is_file() {
                            return Some(cand);
                        }
                    }
                }
            }
        }
    }
    let manifest_bin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("binaries")
        .join("tracebox");
    if manifest_bin.is_file() {
        return Some(manifest_bin);
    }
    if let Some(p) = perfetto::which("tracebox") {
        return Some(p);
    }
    if let Some(p) = perfetto::which("perfetto") {
        return Some(p);
    }
    for p in [
        "/usr/local/bin/tracebox",
        "/usr/bin/tracebox",
        "/opt/perfetto/tracebox",
        "/opt/perfetto/bin/tracebox",
    ] {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn get_device_info() -> DeviceInfo {
    let admin = is_admin();
    let ftrace_ok = ftrace_writable();
    let paranoid = perf_event_paranoid();
    let tracebox = find_tracebox();
    let tracebox_ok = tracebox.is_some();
    let trace_cmd = perfetto::which("trace-cmd");
    let perf = perfetto::which("perf");
    let tp = perfetto::find_trace_processor();
    let sym = perfetto::find_symbolizer();
    let perf_ok = admin || (paranoid <= 2 && paranoid >= -1);

    let mut notes: Vec<String> = Vec::new();
    if !ftrace_ok {
        notes.push(format!(
            "当前用户无法写入 tracefs（/sys/kernel/tracing）：ftrace 的 sched/atrace 录制需要 root 权限（或为当前用户开放 tracefs 权限）。当前 uid{}、perf_event_paranoid={}。",
            if admin { "=0" } else { " 非 0" },
            paranoid
        ));
    }
    if tracebox_ok && ftrace_ok {
        notes.push(format!(
            "Linux 录制已就绪：Perfetto tracebox 录制 ftrace（sched_switch/sched_waking/ftrace/print）+ process_stats{}。",
            if perf_ok { " + perf 调用栈采样" } else { "（无 perf 采样权限，已省略 linux.perf）" }
        ));
    } else if !tracebox_ok {
        if trace_cmd.is_some() || perf.is_some() {
            notes.push("未找到 Perfetto tracebox：将使用 trace-cmd / perf 降级录制（需要 ftrace/perf 权限）。".into());
        } else {
            notes.push("未找到 tracebox、perfetto、trace-cmd 或 perf：无法进行 Linux 录制。可运行 scripts/fetch-perfetto.sh 下载 Perfetto 工具。".into());
        }
    }
    if !perf_ok && (tracebox_ok || trace_cmd.is_some()) {
        notes.push(format!(
            "perf_event_paranoid={paranoid}：非 root 用户无法进行 perf 采样，调用栈/热点函数将缺失；如需采样可执行 sudo sysctl kernel.perf_event_paranoid=1 或以 root 运行。"
        ));
    }
    if tp.is_none() {
        notes.push("未找到 trace_processor_shell：无法导入解析 Trace；请运行 scripts/fetch-perfetto.sh 或设置 PA_TRACE_PROCESSOR。".into());
    }
    if sym.is_none() {
        notes.push("未找到 llvm-symbolizer：采样调用栈仅保留 module+0xoffset。".into());
    }

    DeviceInfo {
        platform: "linux".into(),
        is_admin: admin,
        wpr_usable: false,
        wpr_available: false,
        xperf_available: false,
        supported_extensions: vec![
            "pftrace".into(),
            "txt".into(),
            "trace".into(),
            "dat".into(),
            "data".into(),
        ],
        notes: notes.join(" "),
        perfetto_available: tracebox_ok,
        perfetto_usable: tracebox_ok && ftrace_ok,
        trace_cmd_available: trace_cmd.is_some(),
        perf_available: perf.is_some(),
        trace_processor_available: tp.is_some(),
        symbolizer_available: sym.is_some(),
        ftrace_writable: ftrace_ok,
        perf_event_paranoid: paranoid,
        ..Default::default()
    }
}

fn read_proc_name(pid: u32) -> Option<String> {
    if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        let argv0 = cmdline
            .split(|b| *b == 0)
            .next()
            .map(|s| String::from_utf8_lossy(s).trim().to_string())
            .unwrap_or_default();
        if !argv0.is_empty() {
            let base = argv0.rsplit('/').next().unwrap_or(&argv0).to_string();
            if !base.is_empty() {
                return Some(base);
            }
        }
    }
    if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        let comm = comm.trim().to_string();
        if !comm.is_empty() {
            return Some(comm);
        }
    }
    None
}

pub fn list_processes() -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return out;
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(pid) = name.parse::<u32>() else { continue };
        if pid == 0 {
            continue;
        }
        if let Some(proc_name) = read_proc_name(pid) {
            out.push(ProcessEntry {
                pid,
                name: proc_name,
            });
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.pid.cmp(&b.pid)));
    out
}

enum ActiveEngine {
    Tracebox { pid: u32 },
    TraceCmd { child: std::process::Child, dat_path: PathBuf },
    PerfOnly { child: std::process::Child },
}

struct ActiveState {
    session_id: String,
    engine_label: String,
    engine: ActiveEngine,
    output_path: PathBuf,
    config_path: Option<PathBuf>,
    config_dir: Option<PathBuf>,
    extra_files: Vec<PathBuf>,
    perf_child: Option<std::process::Child>,
}

static ACTIVE: Mutex<Option<ActiveState>> = Mutex::new(None);
static RECORDING_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn is_recording_active() -> bool {
    RECORDING_ACTIVE.load(Ordering::SeqCst)
}

/// 与 Windows 录制器同名的会话句柄；实际运行状态保存在本模块的全局表里。
#[derive(Debug, Clone)]
pub struct ActiveRecording {
    pub session_id: String,
    pub started_at_ms: i64,
    pub kernel_etl: PathBuf,
    pub user_etl: PathBuf,
    pub merged_etl: Option<PathBuf>,
}

/// 从 RecordStart 构造会话句柄，与 Windows/macOS/Android/HarmonyOS 的 `active_from_start` 接口保持一致。
pub fn active_from_start(start: &RecordStart) -> ActiveRecording {
    let base = PathBuf::from(&start.output_path);
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("trace");
    let perf_sibling = base.with_file_name(format!("{stem}.perf.data"));
    ActiveRecording {
        session_id: start.session_id.clone(),
        started_at_ms: start.started_at_ms,
        kernel_etl: base,
        user_etl: perf_sibling,
        merged_etl: None,
    }
}

/// Linux 宿主由 lib.rs 统一通过 `sh -c` 执行启动命令；录制器不接管。
pub fn startup_command_handled(_options: &RecordOptions) -> bool {
    false
}

/// Linux 宿主无 Apple 录制目标。返回值列表为空。
pub fn list_apple_targets() -> Vec<AppleTarget> {
    Vec::new()
}

fn engine_choice(options: &RecordOptions) -> &'static str {
    match options
        .engine
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "perfetto" | "tracebox" | "perfetto-tracebox" => "perfetto",
        "trace-cmd" | "tracecmd" => "trace-cmd",
        "perf" => "perf",
        _ => "auto",
    }
}

fn has_ftrace_permission_err(engine: &str) -> anyhow::Error {
    anyhow!(
        "Linux ftrace 录制需要权限：当前用户无法写入 tracefs（/sys/kernel/tracing），无法启动 {engine} 录制。请以 root 运行 PerfAnalyzer（如 sudo），或为当前用户开放 tracefs 读写权限（例如 chown/chmod tracefs 或加入 tracing 组并重新挂载）。perf_event_paranoid={}。",
        perf_event_paranoid()
    )
}

fn build_tracebox_config(
    target_pid: Option<u32>,
    target_process_name: Option<&str>,
    with_perf: bool,
) -> String {
    let mut cfg = String::new();
    cfg.push_str("buffers { size_kb: 32768 fill_policy: DISCARD }\n");
    cfg.push_str("data_sources {\n  config {\n    name: \"linux.ftrace\"\n    ftrace_config {\n");
    cfg.push_str("      ftrace_events: \"sched/sched_switch\"\n");
    cfg.push_str("      ftrace_events: \"sched/sched_waking\"\n");
    cfg.push_str("      ftrace_events: \"ftrace/print\"\n");
    cfg.push_str("      buffer_size_kb: 8192\n");
    cfg.push_str("    }\n  }\n}\n");
    cfg.push_str("data_sources {\n  config {\n    name: \"linux.process_stats\"\n    process_stats_config {\n");
    cfg.push_str("      scan_all_processes_on_start: true\n");
    cfg.push_str("      proc_stats_poll_ms: 250\n");
    cfg.push_str("      record_thread_names: true\n");
    cfg.push_str("    }\n  }\n}\n");
    if with_perf {
        // scope 省略或为空时，Perfetto 采样进程范围为全部进程（root/perf 权限足够时）。
        cfg.push_str("data_sources {\n  config {\n    name: \"linux.perf\"\n    perf_event_config {\n");
        cfg.push_str("      timebase { counter: SW_CPU_CLOCK frequency: 99 timestamp_clock: PERF_CLOCK_BOOTTIME }\n");
        cfg.push_str("      callstack_sampling {\n");
        let scope_pid = target_pid;
        let scope_name = if scope_pid.is_none() {
            target_process_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        if scope_pid.is_some() || scope_name.is_some() {
            cfg.push_str("        scope {\n");
            if let Some(pid) = scope_pid {
                cfg.push_str(&format!("          target_pid: {pid}\n"));
            }
            if let Some(name) = scope_name {
                let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
                cfg.push_str(&format!("          target_cmdline: \"{escaped}\"\n"));
            }
            cfg.push_str("        }\n");
        }
        cfg.push_str("        kernel_frames: false\n");
        cfg.push_str("      }\n");
        cfg.push_str("      ignore_open_failure: true\n");
        cfg.push_str("      ring_buffer_pages: 1024\n");
        cfg.push_str("    }\n  }\n}\n");
    }
    cfg
}

fn start_tracebox(
    out_dir: &Path,
    options: &RecordOptions,
    session_id: &str,
    with_perf: bool,
) -> Result<ActiveState> {
    let tracebox = find_tracebox().ok_or_else(|| {
        anyhow!(
            "未找到 Perfetto tracebox。请运行 scripts/fetch-perfetto.sh 下载到 src-tauri/binaries/，或将其加入 PATH / 设置环境变量 PA_TRACEBOX。"
        )
    })?;
    if !ftrace_writable() {
        return Err(has_ftrace_permission_err("Perfetto tracebox (ftrace)"));
    }
    let out_path = out_dir.join(format!("{session_id}.pftrace"));
    let cfg_path = out_dir.join(format!("{session_id}.pbtxt"));
    let cfg = build_tracebox_config(
        options.target_pid,
        options.target_process_name.as_deref(),
        with_perf,
    );
    std::fs::write(&cfg_path, cfg)?;

    let mut cmd = Command::new(&tracebox);
    cmd.arg("--background-wait").arg("--txt");
    cmd.arg("-c").arg(&cfg_path).arg("-o").arg(&out_path);
    cmd.stdin(Stdio::null());
    let output = cmd.output().map_err(|e| {
        anyhow!(
            "启动 Perfetto tracebox 失败（{}）：{e}",
            tracebox.display()
        )
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let pid = stdout
        .split_whitespace()
        .find_map(|s| s.trim().parse::<u32>().ok());
    if !output.status.success() {
        if let Some(pid) = pid {
            let _ = Command::new("kill").arg("-TERM").arg(pid.to_string()).status();
        }
        let _ = std::fs::remove_file(&cfg_path);
        let _ = std::fs::remove_file(&out_path);
        let msg = {
            let stderr_trim = stderr.trim();
            if stderr_trim.is_empty() {
                format!("退出码 {}", output.status.code().unwrap_or(-1))
            } else {
                let tail: Vec<&str> = stderr_trim.lines().rev().take(8).collect();
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            }
        };
        bail!(
            "启动 Perfetto tracebox 录制失败（{}）：{}。请确认当前用户具备 tracefs / perf 权限。",
            tracebox.display(),
            msg
        );
    }
    let Some(pid) = pid else {
        let _ = std::fs::remove_file(&cfg_path);
        bail!("Perfetto tracebox 已启动但未返回后台进程 PID：{}\n{}", stdout.trim(), stderr.trim());
    };
    Ok(ActiveState {
        session_id: session_id.to_string(),
        engine_label: TRACEBOX_OUTPUT_TAG.into(),
        engine: ActiveEngine::Tracebox { pid },
        output_path: out_path,
        config_path: Some(cfg_path),
        config_dir: None,
        extra_files: Vec::new(),
        perf_child: None,
    })
}

fn spawn_perf_record(
    out_dir: &Path,
    session_id: &str,
    options: &RecordOptions,
) -> Result<Option<std::process::Child>> {
    if !perf_usable() {
        return Ok(None);
    }
    let Some(perf) = perfetto::which("perf") else {
        return Ok(None);
    };
    let perf_path = out_dir.join(format!("{session_id}.perf.data"));
    let mut cmd = Command::new(&perf);
    cmd.arg("record")
        .arg("-F")
        .arg("99")
        .arg("-g")
        .arg("-k")
        .arg("CLOCK_BOOTTIME")
        .arg("-o")
        .arg(&perf_path);
    if let Some(pid) = options.target_pid {
        cmd.arg("-p").arg(pid.to_string());
    } else {
        cmd.arg("-a");
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let child = cmd
        .spawn()
        .map_err(|e| anyhow!("启动 perf record 失败：{e}"))?;
    std::thread::sleep(Duration::from_millis(150));
    Ok(Some(child))
}

fn start_trace_cmd(
    out_dir: &Path,
    options: &RecordOptions,
    session_id: &str,
) -> Result<ActiveState> {
    let trace_cmd = perfetto::which("trace-cmd").ok_or_else(|| {
        anyhow!("未找到 trace-cmd（请安装 trace-cmd），或运行 scripts/fetch-perfetto.sh 使用 Perfetto tracebox。")
    })?;
    if !ftrace_writable() {
        return Err(has_ftrace_permission_err("trace-cmd (ftrace)"));
    }
    let dat_path = out_dir.join(format!("{session_id}.trace.dat"));
    let mut cmd = Command::new(&trace_cmd);
    cmd.arg("record")
        .arg("-o")
        .arg(&dat_path)
        .arg("-e")
        .arg("sched:sched_switch")
        .arg("-e")
        .arg("sched:sched_waking")
        .arg("-e")
        .arg("ftrace:print")
        .arg("-i")
        .arg("-q");
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let child = cmd
        .spawn()
        .map_err(|e| anyhow!("启动 trace-cmd record 失败：{e}"))?;
    let perf_child = match spawn_perf_record(out_dir, session_id, options) {
        Ok(c) => c,
        Err(e) => {
            // perf 启动失败不影响 ftrace 录制
            eprintln!("[perfanalyzer] {e}");
            None
        }
    };
    let mut extra_files = Vec::new();
    if perf_child.is_some() {
        let p = out_dir.join(format!("{session_id}.perf.data"));
        if p.exists() {
            extra_files.push(p);
        }
    }
    std::thread::sleep(Duration::from_millis(150));
    Ok(ActiveState {
        session_id: session_id.to_string(),
        engine_label: TRACE_CMD_OUTPUT_TAG.into(),
        engine: ActiveEngine::TraceCmd { child, dat_path },
        output_path: out_dir.join(format!("{session_id}.trace.dat")),
        config_path: None,
        config_dir: None,
        extra_files,
        perf_child,
    })
}

fn start_perf_only(
    out_dir: &Path,
    options: &RecordOptions,
    session_id: &str,
) -> Result<ActiveState> {
    if !perf_usable() {
        bail!(
            "当前用户无法使用 perf 采样（perf_event_paranoid={}），请以 root 运行或执行 sudo sysctl kernel.perf_event_paranoid=1。",
            perf_event_paranoid()
        );
    }
    let perf = perfetto::which("perf")
        .ok_or_else(|| anyhow!("未找到 perf（请安装 linux-tools-common / linux-tools-generic）。"))?;
    let perf_path = out_dir.join(format!("{session_id}.perf.data"));
    let mut cmd = Command::new(&perf);
    cmd.arg("record")
        .arg("-F")
        .arg("99")
        .arg("-g")
        .arg("-k")
        .arg("CLOCK_BOOTTIME")
        .arg("-o")
        .arg(&perf_path);
    if let Some(pid) = options.target_pid {
        cmd.arg("-p").arg(pid.to_string());
    } else {
        cmd.arg("-a");
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let child = cmd
        .spawn()
        .map_err(|e| anyhow!("启动 perf record 失败：{e}"))?;
    std::thread::sleep(Duration::from_millis(150));
    Ok(ActiveState {
        session_id: session_id.to_string(),
        engine_label: PERF_OUTPUT_TAG.into(),
        engine: ActiveEngine::PerfOnly { child },
        output_path: perf_path,
        config_path: None,
        config_dir: None,
        extra_files: Vec::new(),
        perf_child: None,
    })
}

pub fn start_record(out_dir: &Path, options: &RecordOptions) -> Result<RecordStart> {
    if is_recording_active() {
        bail!("已有录制会话正在进行，请先停止当前会话。");
    }
    let _ = std::fs::create_dir_all(out_dir);
    let session_id = format!("rec-{}-{}", now_ms(), std::process::id());
    let choice = engine_choice(options);
    let ftrace_ok = ftrace_writable();
    let tracebox = find_tracebox();
    let trace_cmd = perfetto::which("trace-cmd");

    let state = match choice {
        "perfetto" => {
            if tracebox.is_none() {
                bail!(
                    "未找到 Perfetto tracebox。请运行 scripts/fetch-perfetto.sh 下载到 src-tauri/binaries/，或设置环境变量 PA_TRACEBOX。"
                );
            }
            start_tracebox(out_dir, options, &session_id, perf_usable())?
        }
        "trace-cmd" => start_trace_cmd(out_dir, options, &session_id)?,
        "perf" => start_perf_only(out_dir, options, &session_id)?,
        _ => {
            if tracebox.is_some() && ftrace_ok {
                start_tracebox(out_dir, options, &session_id, perf_usable())?
            } else if trace_cmd.is_some() && ftrace_ok {
                start_trace_cmd(out_dir, options, &session_id)?
            } else if ftrace_ok {
                bail!(
                    "未找到 Perfetto tracebox 或 trace-cmd，无法录制 ftrace 事件。请运行 scripts/fetch-perfetto.sh 或安装 trace-cmd。"
                );
            } else if perf_usable() && perfetto::which("perf").is_some() {
                start_perf_only(out_dir, options, &session_id)?
            } else {
                return Err(has_ftrace_permission_err("Perfetto tracebox / trace-cmd").into());
            }
        }
    };

    let output_path = state.output_path.clone();
    let engine_label = state.engine_label.clone();
    let started_at_ms = now_ms();
    {
        let mut guard = ACTIVE.lock().map_err(|e| anyhow!(e.to_string()))?;
        *guard = Some(state);
    }
    RECORDING_ACTIVE.store(true, Ordering::SeqCst);
    Ok(RecordStart {
        session_id,
        started_at_ms,
        engine: engine_label,
        output_path: output_path.to_string_lossy().to_string(),
    })
}

fn kill_pid(pid: u32) -> bool {
    Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn wait_pid_gone(pid: u32, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    !pid_alive(pid)
}

fn signal_child(child: &std::process::Child, sig: &str) {
    let _ = Command::new("kill")
        .arg(sig)
        .arg(child.id().to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn wait_child_timeout(child: &mut std::process::Child, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return false,
        }
    }
}

fn stop_child(perf_child: &mut Option<std::process::Child>) -> Option<Result<()>> {
    let mut child = perf_child.take()?;
    signal_child(&child, "-INT");
    if !wait_child_timeout(&mut child, Duration::from_secs(8)) {
        signal_child(&child, "-TERM");
        if !wait_child_timeout(&mut child, Duration::from_secs(3)) {
            signal_child(&child, "-KILL");
            let _ = child.wait();
            return Some(Err(anyhow!("perf record 进程未能在停止后退出，已强制结束")));
        }
    }
    Some(Ok(()))
}

pub fn stop_record(active: &ActiveRecording) -> Result<RecordStop> {
    let mut guard = ACTIVE.lock().map_err(|e| anyhow!(e.to_string()))?;
    let Some(mut state) = guard.take() else {
        RECORDING_ACTIVE.store(false, Ordering::SeqCst);
        bail!("当前没有正在进行的录制会话。");
    };
    if state.session_id != active.session_id {
        *guard = Some(state);
        bail!("录制会话状态不一致，请重新开始录制。");
    }
    RECORDING_ACTIVE.store(false, Ordering::SeqCst);

    let mut errors: Vec<String> = Vec::new();
    let mut final_path = state.output_path.clone();

    match &mut state.engine {
        ActiveEngine::Tracebox { pid } => {
            let pid = *pid;
            if pid_alive(pid) {
                kill_pid(pid);
                if !wait_pid_gone(pid, Duration::from_secs(10)) {
                    // 再尝试一次更强制的方式
                    let _ = Command::new("kill").arg("-KILL").arg(pid.to_string()).status();
                    wait_pid_gone(pid, Duration::from_secs(2));
                    errors.push(format!("tracebox 进程 {pid} 在停止后未及时退出，已强制结束，输出文件可能不完整"));
                }
            }
            // 等待输出刷盘
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                if std::fs::metadata(&state.output_path).map(|m| m.len() > 0).unwrap_or(false) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !state.output_path.exists() {
                errors.push(format!("未生成 Trace 文件：{}", state.output_path.display()));
            }
        }
        ActiveEngine::TraceCmd { child, dat_path } => {
            signal_child(child, "-INT");
            if !wait_child_timeout(child, Duration::from_secs(8)) {
                signal_child(child, "-TERM");
                if !wait_child_timeout(child, Duration::from_secs(3)) {
                    signal_child(child, "-KILL");
                    let _ = child.wait();
                    errors.push("trace-cmd record 未能在停止后正常退出，已强制结束".into());
                }
            }
            // 将 trace.dat 转为 Perfetto 可解析的 ftrace 文本
            if dat_path.exists() {
                if let Some(tc) = perfetto::which("trace-cmd") {
                    let stem = Path::new(&state.session_id);
                    let text_path = active
                        .kernel_etl
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(format!("{}.ftrace.txt", stem.to_string_lossy()));
                    let output = Command::new(&tc)
                        .arg("report")
                        .arg("-t")
                        .arg("-i")
                        .arg(dat_path)
                        .output();
                    if let Ok(out) = output {
                        if out.status.success() && !out.stdout.is_empty() {
                            let body = String::from_utf8_lossy(&out.stdout);
                            let mut content = String::new();
                            if !body.starts_with("# tracer:") {
                                content.push_str("# tracer: nop\n");
                            }
                            content.push_str(&body);
                            if std::fs::write(&text_path, content).is_ok() {
                                final_path = text_path;
                            }
                        }
                    }
                }
            }
            if !final_path.exists() {
                errors.push(format!("未生成 Trace 文件：{}", final_path.display()));
            }
        }
        ActiveEngine::PerfOnly { child } => {
            signal_child(child, "-INT");
            if !wait_child_timeout(child, Duration::from_secs(8)) {
                signal_child(child, "-TERM");
                if !wait_child_timeout(child, Duration::from_secs(3)) {
                    signal_child(child, "-KILL");
                    let _ = child.wait();
                    errors.push("perf record 未能在停止后正常退出，已强制结束".into());
                }
            }
            if !state.output_path.exists() {
                errors.push(format!("未生成 perf.data：{}", state.output_path.display()));
            }
        }
    }
    if let Some(r) = stop_child(&mut state.perf_child) {
        if let Err(e) = r {
            errors.push(e.to_string());
        }
    }
    // 清理临时配置
    if let Some(cfg) = &state.config_path {
        let _ = std::fs::remove_file(cfg);
    }
    if let Some(dir) = &state.config_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    if !errors.is_empty() && !final_path.exists() {
        bail!("停止录制失败：{}", errors.join("；"));
    }
    let duration_ms = (now_ms() - active.started_at_ms) as f64;
    let file_size_bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    if file_size_bytes == 0 {
        bail!(
            "录制结束但输出文件为空：{}。请确认录制权限与工具是否正常（{}）。",
            final_path.display(),
            if state.engine_label == TRACEBOX_OUTPUT_TAG {
                "Perfetto tracebox 需要 tracefs 权限"
            } else {
                "请检查 trace-cmd / perf 输出日志"
            }
        );
    }
    let engine_label = state.engine_label.clone();
    Ok(RecordStop {
        session_id: active.session_id.clone(),
        etl_path: final_path.to_string_lossy().to_string(),
        duration_ms,
        engine: engine_label,
        file_size_bytes,
    })
}

pub fn cancel_record() {
    let state = ACTIVE.lock().ok().and_then(|mut g| g.take());
    RECORDING_ACTIVE.store(false, Ordering::SeqCst);
    let Some(mut state) = state else {
        return;
    };
    match &mut state.engine {
        ActiveEngine::Tracebox { pid } => {
            let pid = *pid;
            if pid_alive(pid) {
                kill_pid(pid);
                let _ = wait_pid_gone(pid, Duration::from_secs(5));
            }
        }
        ActiveEngine::TraceCmd { child, .. } | ActiveEngine::PerfOnly { child } => {
            signal_child(child, "-INT");
            if !wait_child_timeout(child, Duration::from_secs(5)) {
                signal_child(child, "-KILL");
                let _ = child.wait();
            }
        }
    }
    if let Some(mut child) = state.perf_child.take() {
        signal_child(&child, "-INT");
        if !wait_child_timeout(&mut child, Duration::from_secs(5)) {
            signal_child(&child, "-KILL");
            let _ = child.wait();
        }
    }
    if let Some(cfg) = &state.config_path {
        let _ = std::fs::remove_file(cfg);
    }
    if let Some(dir) = &state.config_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    let _ = std::fs::remove_file(&state.output_path);
    for f in &state.extra_files {
        let _ = std::fs::remove_file(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracebox_config_contains_expected_sources() {
        let cfg = build_tracebox_config(Some(123), None, true);
        assert!(cfg.contains("linux.ftrace"));
        assert!(cfg.contains("sched/sched_switch"));
        assert!(cfg.contains("ftrace/print"));
        assert!(cfg.contains("linux.process_stats"));
        assert!(cfg.contains("linux.perf"));
        assert!(cfg.contains("target_pid: 123"));
        assert!(cfg.contains("timestamp_clock: PERF_CLOCK_BOOTTIME"));
        let no_perf = build_tracebox_config(None, Some("myapp"), false);
        assert!(!no_perf.contains("linux.perf"));
        assert!(!no_perf.contains("scope"));
        let scoped = build_tracebox_config(None, Some("myapp"), true);
        assert!(scoped.contains("target_cmdline: \"myapp\""));
    }

    #[test]
    fn engine_choice_normalizes_names() {
        let mk = |e: Option<&str>| RecordOptions {
            engine: e.map(String::from),
            ..Default::default()
        };
        assert_eq!(engine_choice(&mk(None)), "auto");
        assert_eq!(engine_choice(&mk(Some("perfetto"))), "perfetto");
        assert_eq!(engine_choice(&mk(Some("tracebox"))), "perfetto");
        assert_eq!(engine_choice(&mk(Some("trace-cmd"))), "trace-cmd");
        assert_eq!(engine_choice(&mk(Some("perf"))), "perf");
        assert_eq!(engine_choice(&mk(Some("unknown"))), "auto");
    }

    #[test]
    fn process_list_contains_self() {
        let pid = std::process::id();
        let list = list_processes();
        assert!(list.iter().any(|p| p.pid == pid), "list should contain current process");
    }

    #[test]
    fn device_info_is_linux() {
        let info = get_device_info();
        assert_eq!(info.platform, "linux");
        assert!(info.supported_extensions.contains(&"pftrace".to_string()));
        assert!(info.supported_extensions.contains(&"data".to_string()));
    }
}
