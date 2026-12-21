//! Record a Flutter mobile demo app's cold start + N seconds with PerfAnalyzer's
//! own recorder, then import the trace (parse -> DuckDB -> summary) exactly like
//! the desktop "导入并分析" action.
//!
//! Usage (from the `src-tauri` directory):
//!   cargo run --example mobile_demo_record -- \
//!     --device adb:emulator-5554 \
//!     --package com.example.perfmark_mobile \
//!     --seconds 5

use anyhow::{bail, Context, Result};
use perfanalyzer_lib::parser::perfetto::{parse_perfetto_trace, ParseOptions};
use perfanalyzer_lib::recorder;
use perfanalyzer_lib::storage::models::RecordOptions;
use perfanalyzer_lib::storage::{db, queries};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].clone())
        .or_else(|| {
            args.iter()
                .find_map(|a| a.strip_prefix(&format!("{name}=")).map(str::to_string))
        })
}

fn default_artifacts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("examples/demo/mobile/artifacts")
}

fn default_history_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/com.perfanalyzer.desktop/traces")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or(home.clone())
            .join("com.perfanalyzer.desktop/traces")
    } else {
        home.join(".config/com.perfanalyzer.desktop/traces")
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("错误: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let device = arg_value(&args, "--device")
        .or_else(|| std::env::var("PA_DEMO_DEVICE").ok())
        .unwrap_or_else(|| "adb:emulator-5554".to_string());
    let package = arg_value(&args, "--package")
        .unwrap_or_else(|| "com.example.perfmark_mobile".to_string());
    let seconds: u64 = arg_value(&args, "--seconds")
        .as_deref()
        .unwrap_or("5")
        .parse()
        .context("--seconds 必须是整数")?;
    let out_dir = arg_value(&args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(default_artifacts_dir);
    let history_dir = arg_value(&args, "--history-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_history_dir);
    std::fs::create_dir_all(&out_dir)?;

    let is_android = device.starts_with("adb:") || device.starts_with("android:");
    let platform_tag = if is_android { "Android" } else { "HarmonyOS" };
    let serial = device
        .split_once(':')
        .map(|(_, v)| v.to_string())
        .unwrap_or_else(|| device.clone());

    // Make the recorded launch a real cold start.
    if is_android {
        let adb = recorder::device_tools::find_tool("adb")
            .context("未找到 adb，请将 Android SDK platform-tools 加入 PATH")?;
        let _ = Command::new(&adb)
            .args(["-s", &serial, "shell", "am", "force-stop", &package])
            .status();
        std::thread::sleep(Duration::from_millis(800));
    }

    let default_cmd = if is_android {
        format!(
            "adb -s {serial} shell am start -W -n {package}/.MainActivity"
        )
    } else {
        format!(
            "hdc -t {serial} shell aa start -a EntryAbility -b {package}"
        )
    };
    let startup_cmd = arg_value(&args, "--cmd").unwrap_or(default_cmd);

    let opts = RecordOptions {
        target_pid: None,
        target_process_name: None,
        engine: Some(if is_android {
            "perfetto".to_string()
        } else {
            "hitrace".to_string()
        }),
        startup_command: Some(startup_cmd.clone()),
        duration_secs: Some(seconds),
        output_dir: Some(out_dir.to_string_lossy().to_string()),
        target_device: Some(device.clone()),
    };

    println!("开始录制: device={device} package={package} seconds={seconds}");
    println!("启动命令: {startup_cmd}");
    let start = recorder::start_record(&out_dir, &opts).context("开始录制失败")?;
    let launch_moment = Instant::now();
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(&startup_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .context("执行启动命令失败")?;
    std::thread::sleep(Duration::from_millis(250));
    if let Ok(Some(status)) = child.try_wait() {
        if !status.success() {
            let active = recorder::active_from_start(&start);
            let _ = recorder::stop_record(&active);
            bail!("启动命令立即失败，退出码 {:?}", status.code());
        }
    }
    let delay = Duration::from_secs(seconds).saturating_sub(launch_moment.elapsed());
    std::thread::sleep(delay);
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let active = recorder::active_from_start(&start);
    let stop = recorder::stop_record(&active).context("停止录制失败")?;
    println!(
        "录制完成: session={} duration={:.0}ms size={} bytes",
        stop.session_id, stop.duration_ms, stop.file_size_bytes
    );

    let ext = if is_android { "pftrace" } else { "ftrace" };
    let trace_path = out_dir.join(format!(
        "PerfMarkMobile_{platform_tag}_startup{seconds}s.{ext}"
    ));
    if Path::new(&stop.etl_path) != trace_path {
        let _ = std::fs::remove_file(&trace_path);
        std::fs::rename(&stop.etl_path, &trace_path)
            .with_context(|| format!("重命名 Trace 失败: {}", stop.etl_path))?;
    }
    let recorded_meta = out_dir.join(format!("{}.record.json", stop.session_id));
    let renamed_meta = out_dir.join(format!(
        "PerfMarkMobile_{platform_tag}_startup{seconds}s.record.json"
    ));
    if recorded_meta.exists() {
        let _ = std::fs::remove_file(&renamed_meta);
        let _ = std::fs::rename(&recorded_meta, &renamed_meta);
    }
    println!("Trace 文件: {}", trace_path.display());

    // 导入：解析 -> 进程过滤 -> 写入 DuckDB -> 生成体检摘要。
    let parse_opts = ParseOptions {
        target_fps: Some(60.0),
        target_pid: None,
        process_name_patterns: vec![package.clone()],
        symbol_paths: Vec::new(),
        llvm_symbolizer: None,
    };
    let mut parsed =
        parse_perfetto_trace(&trace_path, &parse_opts, |stage, pct, msg| {
            eprintln!("[{stage} {:>3.0}%] {msg}", pct * 100.0);
        })
        .context("解析 Trace 失败")?;
    parsed.source_file = trace_path.to_string_lossy().to_string();

    let span_summary: Vec<String> = parsed
        .spans
        .iter()
        .map(|s| format!("{}:{}", s.category, s.name))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let counter_summary: Vec<String> = parsed
        .counters
        .iter()
        .map(|c| format!("{}:{}", c.category, c.name))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    println!(
        "解析结果: platform={} app={} duration={:.0}ms spans={} counters={} states={} samples={}",
        parsed.platform,
        parsed.app_name,
        parsed.duration_ms,
        parsed.spans.len(),
        parsed.counters.len(),
        parsed.thread_states.len(),
        parsed.samples.len()
    );
    println!("业务打点: {}", span_summary.join(", "));
    println!("计数器: {}", counter_summary.join(", "));

    for (category, name) in [("App", "Startup"), ("Render", "PresentFrame")] {
        let found = parsed
            .spans
            .iter()
            .any(|s| s.category == category && s.name == name);
        if !found {
            bail!("Trace 中缺少预期打点 [{category}] {name}，SDK 未生效或过滤条件过严");
        }
    }

    db::ensure_dir(&history_dir)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let stem = trace_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("trace")
        .replace(|c: char| !c.is_alphanumeric() && c != '_' && c != '-', "_");
    let db_path = history_dir.join(format!("{stem}_{ts}.duckdb"));
    db::write_parsed_trace(&db_path.to_string_lossy(), &parsed)?;
    let conn = db::open_readwrite(&db_path.to_string_lossy())?;
    let summary = queries::compute_and_cache_summary(&conn, &trace_path.to_string_lossy())?;
    drop(conn);

    let summary_path = out_dir.join(format!(
        "PerfMarkMobile_{platform_tag}_startup{seconds}s.summary.json"
    ));
    std::fs::write(&summary_path, serde_json::to_string_pretty(&summary)?)?;
    let archived_db = out_dir.join(format!(
        "PerfMarkMobile_{platform_tag}_startup{seconds}s.duckdb"
    ));
    let _ = std::fs::remove_file(&archived_db);
    std::fs::copy(&db_path, &archived_db)?;

    println!("导入完成:");
    println!("  历史库: {}", db_path.display());
    println!(
        "  应用={} 平台={} 时长={:.0}ms 采样={} 帧卡顿={}",
        summary.app_name,
        summary.platform,
        summary.duration_ms,
        summary.global_metrics.total_samples,
        summary.global_metrics.moderate_janks + summary.global_metrics.severe_janks
    );
    println!("  摘要: {}", summary_path.display());
    println!("  归档库: {}", archived_db.display());
    Ok(())
}
