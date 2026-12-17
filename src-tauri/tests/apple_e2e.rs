//! macOS / iOS（模拟器）端到端测试：
//! 1) Apple 形态的 ParsedTrace → DuckDB → 摘要 → 5 个只读查询工具（不依赖真实录制）；
//! 2) 可选真实录制（PA_TEST_APPLE_CLIENT）：xctrace record + log stream → 解析 → 入库 → 摘要；
//! 3) 可选 iOS 模拟器录制（PA_TEST_SIM_UDID + PA_TEST_SIM_CLIENT）：宿主 all-processes + simctl log stream；
//! 4) 可选解析已有 trace（PA_TEST_XCTRACE）。
#![cfg(target_os = "macos")]

use perfanalyzer_lib::parser::xctrace::{parse_trace, ParseOptions};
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

fn apple_like_trace() -> ParsedTrace {
    let mut trace = ParsedTrace {
        platform: "macos".into(),
        app_name: "TestClient".into(),
        cpu_cores: 4,
        duration_ms: 2000.0,
        target_fps: 60.0,
        has_sched_data: true,
        has_cpu_samples: true,
        source_file: String::new(),
        meta: HashMap::new(),
        threads: vec![
            ParsedThread {
                pid: 100,
                tid: 100,
                process_name: "TestClient".into(),
                thread_name: "TestClient!100".into(),
                is_main: true,
            },
            ParsedThread {
                pid: 100,
                tid: 101,
                process_name: "TestClient".into(),
                thread_name: "TestClient!101".into(),
                is_main: false,
            },
        ],
        spans: vec![
            ParsedSpan {
                span_id: 1,
                parent_id: None,
                pid: 100,
                tid: 100,
                span_type: "sync".into(),
                cookie: None,
                category: "Render".into(),
                name: "PresentFrame".into(),
                thread_name: "TestClient!100".into(),
                start_ms: 100.0,
                duration_ms: 16.7,
                cpu_time_ms: Some(4.0),
                wait_time_ms: Some(12.7),
            },
            ParsedSpan {
                span_id: 2,
                parent_id: None,
                pid: 100,
                tid: 100,
                span_type: "sync".into(),
                cookie: None,
                category: "Parse".into(),
                name: "ParseLargeDocument".into(),
                thread_name: "TestClient!100".into(),
                start_ms: 300.0,
                duration_ms: 80.0,
                cpu_time_ms: Some(70.0),
                wait_time_ms: Some(10.0),
            },
            ParsedSpan {
                span_id: 3,
                parent_id: None,
                pid: 100,
                tid: 101,
                span_type: "async".into(),
                cookie: Some(42),
                category: "Async".into(),
                name: "DecodeImage".into(),
                thread_name: "TestClient!101".into(),
                start_ms: 500.0,
                duration_ms: 40.0,
                cpu_time_ms: Some(20.0),
                wait_time_ms: Some(20.0),
            },
            ParsedSpan {
                span_id: 4,
                parent_id: None,
                pid: 100,
                tid: 100,
                span_type: "sync".into(),
                cookie: None,
                category: "Render".into(),
                name: "PresentFrame".into(),
                thread_name: "TestClient!100".into(),
                start_ms: 800.0,
                duration_ms: 150.0,
                cpu_time_ms: Some(120.0),
                wait_time_ms: Some(30.0),
            },
        ],
        counters: vec![
            ParsedCounter {
                ts_ms: 120.0,
                pid: 100,
                tid: 100,
                category: "GPU".into(),
                name: "FrameGpuTimeUs".into(),
                value: 12345.0,
            },
            ParsedCounter {
                ts_ms: 120.0,
                pid: 100,
                tid: 100,
                category: "Memory".into(),
                name: "RssMb".into(),
                value: 512.0,
            },
        ],
        thread_states: vec![
            ParsedThreadState {
                pid: 100,
                tid: 100,
                start_ms: 0.0,
                duration_ms: 500.0,
                state: "Running".into(),
                wait_reason: String::new(),
                cpu_core: 0,
            },
            ParsedThreadState {
                pid: 100,
                tid: 101,
                start_ms: 100.0,
                duration_ms: 400.0,
                state: "Blocked".into(),
                wait_reason: String::new(),
                cpu_core: 1,
            },
        ],
        samples: vec![
            ParsedSample {
                sample_id: 1,
                ts_ms: 10.0,
                pid: 100,
                tid: 100,
                cpu_core: 0,
                weight: 1.0,
                stack_id: 11,
                stack: vec![],
            },
            ParsedSample {
                sample_id: 2,
                ts_ms: 20.0,
                pid: 100,
                tid: 100,
                cpu_core: 0,
                weight: 1.0,
                stack_id: 11,
                stack: vec![],
            },
        ],
        callstacks: vec![(
            11,
            vec![
                SymbolFrame {
                    module: "TestClient".into(),
                    symbol: "BusyWaitMs".into(),
                    address: "0x100001000".into(),
                },
                SymbolFrame {
                    module: "TestClient".into(),
                    symbol: "main".into(),
                    address: "0x100000900".into(),
                },
            ],
        )],
        system_metrics: vec![
            ParsedSystemMetric {
                bucket_ms: 0,
                pid: 100,
                process_cpu_pct: Some(40.0),
                memory_rss_mb: Some(512.0),
                gpu_time_ms: Some(12.345),
                fps: Some(60.0),
                ..Default::default()
            },
            ParsedSystemMetric {
                bucket_ms: 800,
                pid: 100,
                process_cpu_pct: Some(80.0),
                memory_rss_mb: Some(520.0),
                gpu_time_ms: Some(14.0),
                fps: Some(10.0),
                ..Default::default()
            },
        ],
        frame_janks: vec![ParsedFrameJank {
            frame_id: 1,
            pid: 100,
            start_ms: 800.0,
            duration_ms: 150.0,
            budget_ms: 16.6667,
            dropped_frames: 8.0,
            jank_level: "Severe".into(),
        }],
        notes: vec!["测试用 Apple 形态 Trace：线程状态来自 xctrace Thread State Trace。".into()],
    };
    trace.meta.insert("source_tool".into(), "xcrun xctrace".into());
    trace
}

#[test]
fn apple_like_trace_storage_summary_and_tools() {
    let db_path = temp_db("apple_like");
    let trace = apple_like_trace();
    db::write_parsed_trace(&db_path.to_string_lossy(), &trace).unwrap();
    let conn = db::open_readwrite(&db_path.to_string_lossy()).unwrap();
    let summary = queries::compute_and_cache_summary(&conn, "mock://AppleLike").unwrap();
    drop(conn);
    assert_eq!(summary.platform, "macos");
    assert_eq!(summary.app_name, "TestClient");
    assert!(summary.has_sched_data);
    assert!(summary.has_cpu_samples);
    assert_eq!(summary.top_spans_by_total.len(), 3);
    assert!(summary.top_spans_by_total.iter().any(|s| s.name == "ParseLargeDocument"));
    let present = summary
        .top_spans_by_total
        .iter()
        .find(|s| s.name == "PresentFrame")
        .unwrap();
    assert_eq!(present.count, 2);
    assert!(summary.top_spans_by_total.iter().any(|s| s.name == "DecodeImage"));
    assert!(!summary.anomaly_anchors.is_empty());
    assert!(summary.global_metrics.avg_fps.is_some());
    assert_eq!(summary.global_metrics.severe_janks, 1);
    assert_eq!(summary.global_metrics.total_samples, 2);
    // 解析器 notes 合并入摘要
    assert!(summary.data_notes.iter().any(|n| n.contains("测试用 Apple 形态 Trace")));
    // 内存 / GPU 聚合已进入摘要
    assert_eq!(summary.global_metrics.peak_memory_rss_mb, Some(520.0));
    assert!(summary.global_metrics.avg_process_cpu_pct.is_some());

    // 5 个只读查询工具
    let out = queries::analyze_time_window(&db_path.to_string_lossy(), 0.0, 500.0, None, Some(100)).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(!v["top_spans"].as_array().unwrap().is_empty(), "{out}");
    assert!(!v["thread_state_mix"].as_array().unwrap().is_empty(), "{out}");
    assert!(!v["top_callstacks"].as_array().unwrap().is_empty(), "{out}");

    let out = queries::get_span_breakdown(&db_path.to_string_lossy(), "ParseLargeDocument", Some("Parse")).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["stats"]["count"].as_i64().unwrap(), 1);

    let out = queries::correlate_metric_spike(&db_path.to_string_lossy(), "gpu", None).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["spike"].is_object(), "{out}");

    let out = queries::compare_traces(&db_path.to_string_lossy(), &db_path.to_string_lossy()).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["span_deltas"].as_array().unwrap().is_empty());

    let out = queries::run_readonly_sql(
        &db_path.to_string_lossy(),
        "SELECT category, name, COUNT(*) AS c FROM spans GROUP BY 1,2 ORDER BY c DESC",
    )
    .unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["rows"].as_array().unwrap().len() >= 3);

    // 安全校验同样生效
    assert!(queries::run_readonly_sql(&db_path.to_string_lossy(), "DROP TABLE spans").is_err());
}

fn parse_and_report(trace: &Path, expect_platform: &str) -> ParsedTrace {
    let opts = ParseOptions {
        target_fps: Some(60.0),
        target_pid: None,
        process_name_patterns: vec![],
        signpost_log: None,
    };
    let parsed = parse_trace(trace, &opts, |stage, pct, msg| {
        eprintln!("[{stage} {pct:.2}] {msg}");
    })
    .unwrap_or_else(|e| panic!("parse_trace failed: {e:#}"));
    eprintln!(
        "解析结果: platform={} app={} duration={:.1}ms threads={} spans={} counters={} states={} samples={} stacks={} janks={} metrics={}",
        parsed.platform,
        parsed.app_name,
        parsed.duration_ms,
        parsed.threads.len(),
        parsed.spans.len(),
        parsed.counters.len(),
        parsed.thread_states.len(),
        parsed.samples.len(),
        parsed.callstacks.len(),
        parsed.frame_janks.len(),
        parsed.system_metrics.len()
    );
    eprintln!("spans: {:?}", parsed.spans.iter().map(|s| (s.category.clone(), s.name.clone(), s.span_type.clone(), s.pid, s.duration_ms)).collect::<Vec<_>>());
    eprintln!("counters: {:?}", parsed.counters.iter().map(|c| (c.category.clone(), c.name.clone(), c.value)).collect::<Vec<_>>());
    eprintln!("notes: {:?}", parsed.notes);
    eprintln!("meta: {:?}", parsed.meta);
    assert_eq!(parsed.platform, expect_platform, "unexpected platform");
    assert!(parsed.duration_ms > 0.0);
    assert!(!parsed.samples.is_empty(), "应解析到 time-profile 采样");
    let mut db_trace = parsed.clone();
    db_trace.source_file = trace.to_string_lossy().to_string();
    let db_path = temp_db("apple_real");
    db::write_parsed_trace(&db_path.to_string_lossy(), &db_trace).unwrap();
    let conn = db::open_readwrite(&db_path.to_string_lossy()).unwrap();
    let summary = queries::compute_and_cache_summary(&conn, &db_trace.source_file).unwrap();
    drop(conn);
    eprintln!(
        "摘要: platform={} app={} duration={:.1}ms avgFps={:?} janks={}/{} samples={} hot={} notes={}",
        summary.platform,
        summary.app_name,
        summary.duration_ms,
        summary.global_metrics.avg_fps,
        summary.global_metrics.moderate_janks,
        summary.global_metrics.severe_janks,
        summary.global_metrics.total_samples,
        summary.top_hot_functions.len(),
        summary.data_notes.len()
    );
    for h in summary.top_hot_functions.iter().take(5) {
        eprintln!("  热点: {} :: {} ({} samples)", h.module, h.symbol, h.samples);
    }
    let out = queries::analyze_time_window(
        &db_path.to_string_lossy(),
        0.0,
        summary.duration_ms.min(2000.0),
        None,
        Some(parsed.spans.first().map(|s| s.pid).unwrap_or(0)),
    )
    .unwrap_or_else(|e| panic!("analyze_time_window failed: {e}"));
    assert!(out.len() <= 8192);
    let _: serde_json::Value = serde_json::from_str(&out).unwrap();
    drop(db_trace);
    parsed
}

/// 可选：解析已有的 .trace（PA_TEST_XCTRACE），可附带 PA_TEST_XCTRACE_SIGNPOSTS。
#[test]
fn optional_real_xctrace_parse() {
    let Ok(trace) = std::env::var("PA_TEST_XCTRACE") else {
        eprintln!("跳过真实 xctrace 解析测试：未设置 PA_TEST_XCTRACE");
        return;
    };
    let path = PathBuf::from(&trace);
    assert!(path.exists(), "trace 不存在: {trace}");
    let opts = ParseOptions {
        target_fps: Some(60.0),
        target_pid: None,
        process_name_patterns: vec![],
        signpost_log: std::env::var("PA_TEST_XCTRACE_SIGNPOSTS").ok(),
    };
    let parsed = parse_trace(&path, &opts, |stage, pct, msg| {
        if stage == "parsing" || stage == "symbolizing" {
            eprintln!("[{pct:.2}] {msg}");
        }
    })
    .unwrap();
    assert!(parsed.duration_ms > 0.0);
    assert!(!parsed.samples.is_empty() || !parsed.spans.is_empty());
    eprintln!(
        "PA_TEST_XCTRACE={trace} platform={} app={} spans={} samples={} states={}",
        parsed.platform,
        parsed.app_name,
        parsed.spans.len(),
        parsed.samples.len(),
        parsed.thread_states.len()
    );
}

/// 可选：host 录制端到端（PA_TEST_APPLE_CLIENT 指向 /tmp/perfmark_apple_client）。
#[test]
fn optional_host_recording_e2e() {
    let Ok(client) = std::env::var("PA_TEST_APPLE_CLIENT") else {
        eprintln!("跳过 host 录制测试：未设置 PA_TEST_APPLE_CLIENT");
        return;
    };
    assert!(Path::new(&client).exists(), "客户端不存在: {client}");
    let _ = std::process::Command::new("/usr/bin/pkill")
        .args(["-9", "-f", &client])
        .status();
    let dir = std::env::temp_dir().join(format!("perfanalyzer_apple_rec_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opts = RecordOptions {
        target_pid: None,
        target_process_name: None,
        engine: Some("auto".into()),
        startup_command: Some(client.clone()),
        duration_secs: None,
        output_dir: Some(dir.to_string_lossy().to_string()),
        target_device: Some("host".into()),
    };
    let start = perfanalyzer_lib::recorder::start_record(&dir, &opts).expect("start_record failed");
    eprintln!("录制已开始: session={} output={}", start.session_id, start.output_path);
    std::thread::sleep(Duration::from_millis(3500));
    let active = perfanalyzer_lib::recorder::active_from_start(&start);
    let stop = perfanalyzer_lib::recorder::stop_record(&active).expect("stop_record failed");
    eprintln!(
        "录制结束: trace={} duration={:.1}ms size={} bytes",
        stop.etl_path, stop.duration_ms, stop.file_size_bytes
    );
    assert!(Path::new(&stop.etl_path).exists());
    assert!(Path::new(&stop.etl_path).join("Trace1.run").exists());
    let signpost_log = dir.join(format!("{}.signposts.ndjson", start.session_id));
    eprintln!(
        "signpost 日志: {} ({} bytes)",
        signpost_log.display(),
        std::fs::metadata(&signpost_log).map(|m| m.len()).unwrap_or(0)
    );
    let parsed = parse_and_report(Path::new(&stop.etl_path), "macos");
    assert!(
        parsed.spans.iter().any(|s| s.name == "PresentFrame"),
        "应解析到 PresentFrame span"
    );
    assert!(
        parsed.spans.iter().any(|s| s.name == "ParseLargeDocument"),
        "应解析到 ParseLargeDocument span"
    );
    assert!(parsed.spans.iter().any(|s| s.category == "IO" && s.name == "SleepBlocked"));
    assert!(
        parsed.spans.iter().any(|s| s.name == "DecodeImage" && s.span_type == "async"),
        "应解析到 DecodeImage 异步 Span"
    );
    assert!(parsed.counters.iter().any(|c| c.category == "GPU" && c.name == "FrameGpuTimeUs"));
    assert!(parsed.counters.iter().any(|c| c.name == "RssMb"));
    assert!(!parsed.samples.is_empty(), "应解析到 time-profile 采样");
    assert!(
        parsed.callstacks.iter().any(|(_, frames)| frames.iter().any(|f| f.symbol.contains("BusyWaitMs"))),
        "调用栈应符号化出 BusyWaitMs"
    );
    // 收尾清理
    let _ = std::process::Command::new("/usr/bin/pkill").args(["-9", "-f", &client]).status();
    let _ = std::fs::remove_dir_all(&dir);
}

fn find_host_pid_of_sim_client(name: &str) -> Option<u32> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,command="])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let line = line.trim();
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(pid_s) = parts.next() else { continue };
        let Ok(pid) = pid_s.parse::<u32>() else { continue };
        let rest = parts.next().unwrap_or("");
        // 跳过 simctl spawn 包装进程：真正的模拟器 App 是 launchd_sim 的子进程，命令行就是二进制路径
        if rest.contains(name) && !rest.contains("simctl") && !rest.contains("sh -c") && !rest.contains("xcrun") {
            return Some(pid);
        }
    }
    None
}

/// 可选：iOS 模拟器录制端到端（PA_TEST_SIM_UDID + PA_TEST_SIM_CLIENT）。
#[test]
fn optional_simulator_recording_e2e() {
    let (Ok(udid), Ok(client)) = (
        std::env::var("PA_TEST_SIM_UDID"),
        std::env::var("PA_TEST_SIM_CLIENT"),
    ) else {
        eprintln!("跳过 iOS 模拟器录制测试：未设置 PA_TEST_SIM_UDID / PA_TEST_SIM_CLIENT");
        return;
    };
    assert!(Path::new(&client).exists(), "模拟器客户端不存在: {client}");
    let client_name = Path::new(&client)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("perfmark_sim_client");
    let _ = std::process::Command::new("/usr/bin/pkill")
        .args(["-9", "-f", &client])
        .status();
    let dir = std::env::temp_dir().join(format!("perfanalyzer_sim_rec_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // 模拟器的录制目标：target_pid 在开始录制时尚未确定（客户端稍后在模拟器内启动），
    // 由解析阶段用 PA 的 target_pid 过滤；录制器通过 sim:<udid> 记录平台为 ios 并使用
    // 宿主 --all-processes + simctl log stream。
    let opts = RecordOptions {
        target_pid: None,
        target_process_name: Some(client_name.to_string()),
        engine: Some("auto".into()),
        startup_command: None,
        duration_secs: None,
        output_dir: Some(dir.to_string_lossy().to_string()),
        target_device: Some(format!("sim:{udid}")),
    };
    let start = perfanalyzer_lib::recorder::start_record(&dir, &opts).expect("start_record failed");
    eprintln!("模拟器录制已开始: session={} output={}", start.session_id, start.output_path);
    // 录制开始后再在模拟器内启动客户端，确保能录到打点与采样
    let mut spawn = std::process::Command::new("/usr/bin/xcrun")
        .args(["simctl", "spawn", &udid, &client])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("simctl spawn failed");
    let mut pid = None;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(p) = find_host_pid_of_sim_client(client_name) {
            pid = Some(p);
            break;
        }
    }
    let pid = pid.expect("未找到模拟器内客户端的宿主 pid");
    eprintln!("模拟器客户端宿主 pid={pid} udid={udid}");
    std::thread::sleep(Duration::from_millis(3000));
    let active = perfanalyzer_lib::recorder::active_from_start(&start);
    let stop = perfanalyzer_lib::recorder::stop_record(&active).expect("stop_record failed");
    eprintln!("模拟器录制结束: trace={} duration={:.1}ms", stop.etl_path, stop.duration_ms);
    let signpost_log = dir.join(format!("{}.signposts.ndjson", start.session_id));
    eprintln!(
        "signpost 日志: {} ({} bytes)",
        signpost_log.display(),
        std::fs::metadata(&signpost_log).map(|m| m.len()).unwrap_or(0)
    );
    let parse_opts = ParseOptions {
        target_fps: Some(60.0),
        target_pid: Some(pid),
        process_name_patterns: vec![],
        signpost_log: None,
    };
    let parsed = parse_trace(Path::new(&stop.etl_path), &parse_opts, |stage, pct, msg| {
        eprintln!("[{stage} {pct:.2}] {msg}");
    })
    .unwrap_or_else(|e| panic!("parse_trace failed: {e:#}"));
    eprintln!(
        "解析结果: platform={} app={} duration={:.1}ms threads={} spans={} counters={} states={} samples={} stacks={}",
        parsed.platform,
        parsed.app_name,
        parsed.duration_ms,
        parsed.threads.len(),
        parsed.spans.len(),
        parsed.counters.len(),
        parsed.thread_states.len(),
        parsed.samples.len(),
        parsed.callstacks.len()
    );
    eprintln!("notes: {:?}", parsed.notes);
    eprintln!("meta: {:?}", parsed.meta);
    assert_eq!(parsed.platform, "ios");
    assert_eq!(parsed.app_name, client_name, "app_name 应为模拟器客户端");
    assert!(
        parsed.spans.iter().all(|s| s.pid == pid),
        "target_pid 过滤应只保留目标进程 Span"
    );
    assert!(
        parsed.samples.iter().all(|s| s.pid == pid),
        "target_pid 过滤应只保留目标进程样本"
    );
    assert!(parsed.spans.iter().any(|s| s.name == "PresentFrame"), "应有 PresentFrame span");
    assert!(
        parsed.spans.iter().any(|s| s.name == "ParseLargeDocument"),
        "应有 ParseLargeDocument span"
    );
    assert!(
        parsed.spans.iter().any(|s| s.category == "IO" && s.name == "SleepBlocked"),
        "应有 SleepBlocked span"
    );
    assert!(
        parsed.spans.iter().any(|s| s.name == "DecodeImage" && s.span_type == "async"),
        "应有 DecodeImage 异步 Span：{:?}",
        parsed.spans.iter().map(|s| (&s.category, &s.name, &s.span_type)).collect::<Vec<_>>()
    );
    assert!(
        parsed.counters.iter().any(|c| c.category == "GPU" && c.name == "FrameGpuTimeUs"),
        "应有 GPU FrameGpuTimeUs 计数器"
    );
    assert!(parsed.counters.iter().any(|c| c.name == "RssMb"), "应有 Memory RssMb 计数器");
    assert!(!parsed.samples.is_empty(), "应有 time-profile 采样");
    // 写入 DB 并生成摘要与工具调用
    let mut db_trace = parsed.clone();
    db_trace.source_file = stop.etl_path.clone();
    let db_path = temp_db("apple_sim");
    db::write_parsed_trace(&db_path.to_string_lossy(), &db_trace).unwrap();
    let conn = db::open_readwrite(&db_path.to_string_lossy()).unwrap();
    let summary = queries::compute_and_cache_summary(&conn, &db_trace.source_file).unwrap();
    drop(conn);
    assert_eq!(summary.platform, "ios");
    assert_eq!(summary.app_name, client_name);
    assert!(summary.global_metrics.avg_fps.is_some(), "应包含帧率指标");
    let out = queries::analyze_time_window(&db_path.to_string_lossy(), 0.0, summary.duration_ms, None, Some(pid)).unwrap();
    assert!(out.len() <= 8192);
    let _: serde_json::Value = serde_json::from_str(&out).unwrap();
    // 清理客户端与日志进程
    let _ = std::process::Command::new("/usr/bin/pkill")
        .args(["-9", "-f", client_name])
        .status();
    let _ = spawn.kill();
    let _ = spawn.wait();
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn apple_targets_enumerate_host_and_devices() {
    let t = perfanalyzer_lib::recorder::list_apple_targets();
    for x in &t {
        eprintln!("{x:?}");
    }
    assert!(t.iter().any(|x| x.id == "host"), "should list host target");
    let host = t.iter().find(|x| x.id == "host").unwrap();
    assert_eq!(host.platform, "macos");
    // 模拟器/真机取决于本机状态：存在时校验关键字段
    for sim in t.iter().filter(|x| x.kind == "ios-simulator") {
        assert!(sim.id.starts_with("sim:"));
        assert_eq!(sim.platform, "ios");
        assert!(sim.available);
    }
    for dev in t.iter().filter(|x| x.kind == "ios-device") {
        assert!(dev.id.starts_with("device:"));
        assert_eq!(dev.platform, "ios");
    }
}
