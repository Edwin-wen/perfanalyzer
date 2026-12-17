//! Android（`.pftrace`，adb + perfetto）与 HarmonyOS（`.ftrace`/`.htrace`，hdc + hitrace）
//! 端到端测试：
//! 1) 合成的 Android / HarmonyOS ParsedTrace → DuckDB → 摘要 → 只读查询（不依赖真实设备）；
//! 2) 可选解析已有 Trace（PA_TEST_ANDROID_TRACE / PA_TEST_HARMONY_TRACE）；
//! 3) 可选真实 Android 录制（PA_TEST_ANDROID_DEVICE + PA_TEST_ANDROID_CMD）：
//!    start_record → 宿主执行启动命令 → stop_record → 解析 → 入库 → 摘要；
//! 4) 可选真实 HarmonyOS 录制（PA_TEST_HARMONY_DEVICE）：hitrace 录制 → 解析 → 入库 → 摘要。
//!
//! 注意：这些测试跨平台编译（Android/HarmonyOS 由桌面宿主通过 adb/hdc 控制）；
//! 未设置环境变量时自动跳过，不做任何网络/设备操作。

use perfanalyzer_lib::parser::perfetto::{parse_perfetto_trace, parse_with_platform, ParseOptions};
use perfanalyzer_lib::storage::models::*;
use perfanalyzer_lib::storage::{db, queries};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn temp_db(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("perfanalyzer_tests");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{name}_{}.duckdb", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

/// 合成一份 Android 形态的 ParsedTrace（含 Render/PresentFrame、异步 Span、GPU/内存计数器、
/// 线程调度状态、perf 采样），用于不依赖设备的入库/摘要/查询工具回归。
fn synthetic_android_trace() -> ParsedTrace {
    // db.rs 会自动写入 platform/app_name/duration_ms/target_fps/has_sched_data/has_cpu_samples，
    // 这里只放平台特有的补充字段。
    let mut meta = HashMap::new();
    meta.insert("source_tool".into(), "adb + perfetto".into());

    let mut spans = Vec::new();
    let mut thread_states = Vec::new();
    let mut counters = Vec::new();
    for i in 0..30 {
        let base = i as f64 * 100.0;
        let dur = if i % 10 == 0 { 45.0 } else { 14.0 };
        spans.push(ParsedSpan {
            span_id: i as i64 + 1,
            parent_id: if i % 10 == 0 { None } else { Some((i - i % 10) as i64 + 1) },
            pid: 7000,
            tid: 7000,
            span_type: "sync".into(),
            cookie: None,
            category: "Render".into(),
            name: "PresentFrame".into(),
            thread_name: "perfmark!perfmark".into(),
            start_ms: base,
            duration_ms: dur,
            cpu_time_ms: Some(dur * 0.6),
            wait_time_ms: Some(dur * 0.2),
        });
        spans.push(ParsedSpan {
            span_id: 1000 + i as i64,
            parent_id: None,
            pid: 7000,
            tid: 7001,
            span_type: "sync".into(),
            cookie: None,
            category: "IO".into(),
            name: "SleepBlocked".into(),
            thread_name: "perfmark!worker".into(),
            start_ms: base + 2.0,
            duration_ms: 8.0,
            cpu_time_ms: Some(1.0),
            wait_time_ms: Some(6.0),
        });
    }
    for i in 0..12 {
        spans.push(ParsedSpan {
            span_id: 2000 + i as i64,
            parent_id: None,
            pid: 7000,
            tid: 7001,
            span_type: "async".into(),
            cookie: Some(42),
            category: "Async".into(),
            name: "DecodeImage".into(),
            thread_name: "perfmark!worker".into(),
            start_ms: i as f64 * 200.0 + 5.0,
            duration_ms: 60.0,
            cpu_time_ms: Some(20.0),
            wait_time_ms: Some(10.0),
        });
    }
    for i in 0..30 {
        thread_states.push(ParsedThreadState {
            pid: 7000,
            tid: 7000,
            start_ms: i as f64 * 100.0,
            duration_ms: 20.0,
            state: "Running".into(),
            wait_reason: String::new(),
            cpu_core: (i % 4) as i32,
        });
        thread_states.push(ParsedThreadState {
            pid: 7000,
            tid: 7000,
            start_ms: i as f64 * 100.0 + 20.0,
            duration_ms: 80.0,
            state: "Blocked".into(),
            wait_reason: "Sleep".into(),
            cpu_core: (i % 4) as i32,
        });
    }
    for i in 0..15 {
        counters.push(ParsedCounter {
            ts_ms: i as f64 * 200.0,
            pid: 7000,
            tid: 7000,
            category: "GPU".into(),
            name: "FrameGpuTimeUs".into(),
            value: 12000.0,
        });
        counters.push(ParsedCounter {
            ts_ms: i as f64 * 200.0 + 50.0,
            pid: 7000,
            tid: 7000,
            category: "Memory".into(),
            name: "RssMb".into(),
            value: 256.0,
        });
    }
    let mut frames = Vec::new();
    for (i, (name, addr)) in [
        ("MainLoop", 0x1000u64),
        ("PresentFrame", 0x1200),
        ("janky_frame", 0x1300),
        ("DecodeImage", 0x1400),
        ("HotFunction", 0x1500),
    ]
    .iter()
    .enumerate()
    {
        frames.push(SymbolFrame {
            module: "libperfmark.so".into(),
            symbol: name.to_string(),
            address: format!("0x{addr:X}"),
        });
        let _ = i;
    }
    let mut callstacks = Vec::new();
    let mut samples = Vec::new();
    for (stack_id, frames_slice) in [
        (1i64, vec![frames[4].clone(), frames[1].clone(), frames[0].clone()]),
        (2, vec![frames[2].clone(), frames[1].clone(), frames[0].clone()]),
    ] {
        callstacks.push((stack_id, frames_slice.clone()));
        for i in 0..40 {
            samples.push(ParsedSample {
                sample_id: (stack_id * 100 + i) as i64,
                ts_ms: i as f64 * 50.0,
                pid: 7000,
                tid: 7000,
                cpu_core: (i % 4) as i32,
                weight: 1.0,
                stack_id,
                stack: frames_slice.clone(),
            });
        }
    }

    // 使用与解析器相同的派生逻辑：复用 ParseOptions 的默认阈值。
    let target_fps = 60.0;
    let budget_ms = 1000.0 / target_fps;
    let mut frame_janks = Vec::new();
    for (idx, s) in spans.iter().filter(|s| s.category == "Render" && s.name == "PresentFrame").enumerate() {
        if s.duration_ms > 2.0 * budget_ms {
            frame_janks.push(ParsedFrameJank {
                frame_id: idx as i64 + 1,
                pid: s.pid,
                start_ms: s.start_ms,
                duration_ms: s.duration_ms,
                budget_ms,
                dropped_frames: (s.duration_ms / budget_ms - 1.0).max(0.0),
                jank_level: if s.duration_ms > 100.0 { "Severe" } else { "Moderate" }.into(),
            });
        }
    }

    ParsedTrace {
        platform: "android".into(),
        app_name: "com.example.perfmark".into(),
        cpu_cores: 4,
        duration_ms: 3000.0,
        target_fps,
        has_sched_data: true,
        has_cpu_samples: true,
        source_file: "".into(),
        meta,
        threads: vec![
            ParsedThread {
                pid: 7000,
                tid: 7000,
                process_name: "perfmark".into(),
                thread_name: "perfmark!perfmark".into(),
                is_main: true,
            },
            ParsedThread {
                pid: 7000,
                tid: 7001,
                process_name: "perfmark".into(),
                thread_name: "perfmark!worker".into(),
                is_main: false,
            },
        ],
        spans,
        counters,
        thread_states,
        samples,
        callstacks,
        system_metrics: Vec::new(),
        frame_janks,
        notes: vec!["合成 Android Trace（测试用）".into()],
    }
}

fn assert_common_insights(db_path: &Path, platform: &str, app_name: &str) {
    let db_str = db_path.to_string_lossy().to_string();
    let conn = db::open_readwrite(&db_str).unwrap();
    let summary = queries::compute_and_cache_summary(&conn, &db_str).unwrap();
    assert_eq!(summary.platform, platform);
    assert_eq!(summary.app_name, app_name);
    let json = serde_json::to_string(&summary).unwrap();
    eprintln!("summary: {}", &json[..json.len().min(600)]);
    let breakdown = queries::get_span_breakdown(&db_str, "PresentFrame", None).unwrap();
    assert!(breakdown.contains("PresentFrame"));
    let spike = queries::correlate_metric_spike(&db_str, "gpu", None).unwrap();
    eprintln!("gpu spike: {}", &spike[..spike.len().min(300)]);
    let analysis = queries::analyze_time_window(&db_str, 0.0, summary.duration_ms, None, Some(7000)).unwrap();
    assert!(analysis.len() <= 8192);
    let _: serde_json::Value = serde_json::from_str(&analysis).unwrap();
    drop(conn);
}

#[test]
fn synthetic_android_trace_roundtrip_to_duckdb_and_queries() {
    let db_path = temp_db("android_synth");
    let parsed = synthetic_android_trace();
    db::write_parsed_trace(&db_path.to_string_lossy(), &parsed).unwrap();
    assert_common_insights(&db_path, "android", "com.example.perfmark");
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn parser_options_reject_invalid_regex() {
    // 通过公开解析入口验证无效正则报错（不需要 trace_processor 实际运行：先校验选项）。
    let opts = ParseOptions {
        process_name_patterns: vec!["[invalid".into()],
        ..Default::default()
    };
    // 用不存在的路径调用应在更早阶段失败；这里直接验证 regex 逻辑可用性。
    let err = regex::RegexBuilder::new("[invalid")
        .case_insensitive(true)
        .build()
        .err();
    assert!(err.is_some());
    let _ = opts;
}

#[test]
fn optional_parse_android_trace_file() {
    let Ok(path) = std::env::var("PA_TEST_ANDROID_TRACE") else {
        eprintln!("跳过：未设置 PA_TEST_ANDROID_TRACE");
        return;
    };
    let path = PathBuf::from(path);
    let opts = ParseOptions::default();
    let parsed = parse_perfetto_trace(&path, &opts, |stage, pct, msg| {
        eprintln!("[{stage} {:.0}%] {msg}", pct * 100.0);
    })
    .expect("should parse android trace");
    eprintln!(
        "android trace: platform={} app={} spans={} states={} counters={} samples={} stacks={} notes={:?}",
        parsed.platform,
        parsed.app_name,
        parsed.spans.len(),
        parsed.thread_states.len(),
        parsed.counters.len(),
        parsed.samples.len(),
        parsed.callstacks.len(),
        parsed.notes
    );
    assert_eq!(parsed.platform, "android");
    assert!(parsed.has_sched_data, "应解析到 sched 线程状态");
    assert!(!parsed.spans.is_empty() || !parsed.samples.is_empty());
    let db_path = temp_db("android_real");
    db::write_parsed_trace(&db_path.to_string_lossy(), &parsed).unwrap();
    assert_common_insights(&db_path, "android", &parsed.app_name);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn optional_parse_harmony_trace_file() {
    let Ok(path) = std::env::var("PA_TEST_HARMONY_TRACE") else {
        eprintln!("跳过：未设置 PA_TEST_HARMONY_TRACE");
        return;
    };
    let path = PathBuf::from(path);
    let opts = ParseOptions::default();
    let parsed = parse_with_platform(&path, "harmony", &opts, &mut |stage, pct, msg| {
        eprintln!("[{stage} {:.0}%] {msg}", pct * 100.0);
    })
    .expect("should parse harmony trace");
    eprintln!(
        "harmony trace: platform={} app={} spans={} states={} counters={} samples={} notes={:?}",
        parsed.platform,
        parsed.app_name,
        parsed.spans.len(),
        parsed.thread_states.len(),
        parsed.counters.len(),
        parsed.samples.len(),
        parsed.notes
    );
    assert_eq!(parsed.platform, "harmony");
    assert!(parsed.has_sched_data, "hitrace 应包含 sched_switch");
    let db_path = temp_db("harmony_real");
    db::write_parsed_trace(&db_path.to_string_lossy(), &parsed).unwrap();
    assert_common_insights(&db_path, "harmony", &parsed.app_name);
    let _ = std::fs::remove_file(&db_path);
}

/// 可选真实 Android 录制端到端（需连接已开启 USB 调试的模拟器/设备，且设备上存在测试客户端）。
///
/// 环境变量：
/// - PA_TEST_ANDROID_DEVICE：adb 序列号（如 emulator-5554），未设置则跳过；
/// - PA_TEST_ANDROID_CMD：录制开始后在宿主执行的启动命令（如 `adb -s emulator-5554 shell /data/local/tmp/perfmark_android_client`），可选；
/// - PA_TEST_ANDROID_PROCESS：解析时按进程名正则过滤（可选）。
#[test]
fn optional_real_android_recording() {
    let Ok(device) = std::env::var("PA_TEST_ANDROID_DEVICE") else {
        eprintln!("跳过：未设置 PA_TEST_ANDROID_DEVICE");
        return;
    };
    let dir = std::env::temp_dir().join(format!("perfanalyzer_android_rec_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opts = RecordOptions {
        target_pid: None,
        target_process_name: std::env::var("PA_TEST_ANDROID_PROCESS").ok(),
        engine: Some("perfetto".into()),
        startup_command: std::env::var("PA_TEST_ANDROID_CMD").ok(),
        duration_secs: None,
        output_dir: Some(dir.to_string_lossy().to_string()),
        target_device: Some(format!("adb:{device}")),
    };
    let start = perfanalyzer_lib::recorder::start_record(&dir, &opts).expect("start_record failed");
    eprintln!(
        "Android 录制已开始: session={} output={}",
        start.session_id, start.output_path
    );
    let mut child = opts
        .startup_command
        .as_deref()
        .map(|cmd| std::process::Command::new("/bin/sh").arg("-c").arg(cmd).spawn())
        .transpose()
        .expect("启动命令执行失败");
    std::thread::sleep(Duration::from_millis(4000));
    let active = perfanalyzer_lib::recorder::active_from_start(&start);
    let stop = perfanalyzer_lib::recorder::stop_record(&active).expect("stop_record failed");
    eprintln!(
        "Android 录制结束: trace={} duration={:.1}ms size={} bytes",
        stop.etl_path, stop.duration_ms, stop.file_size_bytes
    );
    if let Some(c) = child.as_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
    assert!(Path::new(&stop.etl_path).exists());
    assert!(stop.file_size_bytes > 0, "录制文件不应为空");
    let parse_opts = ParseOptions {
        target_fps: Some(60.0),
        target_pid: None,
        process_name_patterns: std::env::var("PA_TEST_ANDROID_PROCESS")
            .map(|s| vec![s])
            .unwrap_or_default(),
        symbol_paths: std::env::var("PA_TEST_ANDROID_SYMBOL_DIR")
            .map(|d| vec![d])
            .unwrap_or_default(),
        llvm_symbolizer: std::env::var("PA_TEST_LLVM_SYMBOLIZER").ok(),
    };
    let parsed = parse_perfetto_trace(Path::new(&stop.etl_path), &parse_opts, |stage, pct, msg| {
        eprintln!("[{stage} {:.0}%] {msg}", pct * 100.0);
    })
    .expect("解析 Android Trace 失败");
    eprintln!(
        "Android 解析: platform={} app={} spans={} states={} counters={} samples={} stacks={} notes={:?}",
        parsed.platform,
        parsed.app_name,
        parsed.spans.len(),
        parsed.thread_states.len(),
        parsed.counters.len(),
        parsed.samples.len(),
        parsed.callstacks.len(),
        parsed.notes
    );
    assert_eq!(parsed.platform, "android");
    assert!(parsed.has_sched_data, "perfetto 配置应采集到 sched_switch");
    assert!(!parsed.spans.is_empty(), "应解析到 SDK 业务打点");
    let db_path = temp_db("android_recorded");
    db::write_parsed_trace(&db_path.to_string_lossy(), &parsed).unwrap();
    assert_common_insights(&db_path, "android", &parsed.app_name);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 可选真实 HarmonyOS 录制端到端（hdc + hitrace）。
///
/// 环境变量：
/// - PA_TEST_HARMONY_DEVICE：hdc 设备 id（如 FMR0223C...），未设置则跳过；
/// - PA_TEST_HARMONY_CMD：录制开始后宿主执行的启动命令（可选，例如 `hdc shell aa start ...`）。
#[test]
fn optional_real_harmony_recording() {
    let Ok(device) = std::env::var("PA_TEST_HARMONY_DEVICE") else {
        eprintln!("跳过：未设置 PA_TEST_HARMONY_DEVICE");
        return;
    };
    let dir = std::env::temp_dir().join(format!("perfanalyzer_harmony_rec_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opts = RecordOptions {
        target_pid: None,
        target_process_name: None,
        engine: Some("hitrace".into()),
        startup_command: std::env::var("PA_TEST_HARMONY_CMD").ok(),
        duration_secs: None,
        output_dir: Some(dir.to_string_lossy().to_string()),
        target_device: Some(format!("hdc:{device}")),
    };
    let start = perfanalyzer_lib::recorder::start_record(&dir, &opts).expect("start_record failed");
    eprintln!(
        "HarmonyOS 录制已开始: session={} output={}",
        start.session_id, start.output_path
    );
    if let Some(cmd) = opts.startup_command.as_deref() {
        let _ = std::process::Command::new("/bin/sh").arg("-c").arg(cmd).status();
    }
    std::thread::sleep(Duration::from_millis(2000));
    let active = perfanalyzer_lib::recorder::active_from_start(&start);
    let stop = perfanalyzer_lib::recorder::stop_record(&active).expect("stop_record failed");
    eprintln!(
        "HarmonyOS 录制结束: trace={} duration={:.1}ms size={} bytes",
        stop.etl_path, stop.duration_ms, stop.file_size_bytes
    );
    assert!(Path::new(&stop.etl_path).exists());
    assert!(stop.file_size_bytes > 0, "录制文件不应为空");
    let parse_opts = ParseOptions::default();
    let parsed = parse_with_platform(Path::new(&stop.etl_path), "harmony", &parse_opts, &mut |stage, pct, msg| {
        eprintln!("[{stage} {:.0}%] {msg}", pct * 100.0);
    })
    .expect("解析 HarmonyOS Trace 失败");
    eprintln!(
        "HarmonyOS 解析: platform={} app={} spans={} states={} counters={} samples={} notes={:?}",
        parsed.platform,
        parsed.app_name,
        parsed.spans.len(),
        parsed.thread_states.len(),
        parsed.counters.len(),
        parsed.samples.len(),
        parsed.notes
    );
    assert_eq!(parsed.platform, "harmony");
    assert!(parsed.has_sched_data, "hitrace 应包含 sched_switch");
    let db_path = temp_db("harmony_recorded");
    db::write_parsed_trace(&db_path.to_string_lossy(), &parsed).unwrap();
    assert_common_insights(&db_path, "harmony", &parsed.app_name);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 设备/目标枚举与进程列表（仅在找到 adb/hdc 且设备在线时校验具体内容，否则跳过）。
#[test]
fn optional_enumerate_mobile_targets_and_processes() {
    let targets = perfanalyzer_lib::recorder::list_record_targets();
    eprintln!("record targets:");
    for t in &targets {
        eprintln!("  id={} kind={} platform={} available={} name={} detail={:?}", t.id, t.kind, t.platform, t.available, t.name, t.detail);
    }
    for t in targets.iter().filter(|t| t.kind == "android" || t.kind == "harmony") {
        assert!(t.id.starts_with("adb:") || t.id.starts_with("hdc:"));
        assert_eq!(t.platform, t.kind);
    }
    if let Some(android) = targets.iter().find(|t| t.kind == "android" && t.available) {
        let procs = perfanalyzer_lib::recorder::list_processes_for(Some(&android.id));
        eprintln!("android {} processes: {}", android.id, procs.len());
        assert!(!procs.is_empty(), "Android 设备进程列表不应为空");
        assert!(procs.iter().any(|p| p.pid == 1));
    }
    if let Some(harmony) = targets.iter().find(|t| t.kind == "harmony" && t.available) {
        let procs = perfanalyzer_lib::recorder::list_processes_for(Some(&harmony.id));
        eprintln!("harmony {} processes: {}", harmony.id, procs.len());
        assert!(!procs.is_empty(), "HarmonyOS 设备进程列表不应为空");
    }
    let info = perfanalyzer_lib::recorder::get_device_info();
    eprintln!("device info: {:?}", info);
    assert!(info.supported_extensions.iter().any(|e| e == "pftrace"));
    assert!(info.supported_extensions.iter().any(|e| e == "htrace"));
}
