//! 后端端到端测试：Mock 数据闭环、真实 ETL 解析（可选环境变量 PA_TEST_ETL）、5 个只读查询与 8KB 裁剪。
use perfanalyzer_lib::mock::build_and_store_mock;
use perfanalyzer_lib::storage::models::ImportResult;
use perfanalyzer_lib::storage::queries;
#[cfg(windows)]
use perfanalyzer_lib::storage::db;
use std::path::PathBuf;
#[cfg(windows)]
use perfanalyzer_lib::parser::etw_windows::{discover_etl_parts, parse_etl_files, ParseOptions};

fn temp_db(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("perfanalyzer_tests");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{}_{}.duckdb", name, std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn mock_trace_full_pipeline() {
    let db_path = temp_db("mock");
    let result: ImportResult = build_and_store_mock(&db_path.to_string_lossy(), 60.0).unwrap();
    assert!(db_path.exists());
    assert!(result.summary.duration_ms > 1000.0);
    assert!(result.summary.has_sched_data);
    assert!(result.summary.has_cpu_samples);
    assert!(!result.summary.anomaly_anchors.is_empty());
    assert!(!result.summary.top_hot_functions.is_empty());
    assert!(!result.summary.top_spans_by_total.is_empty());

    // 摘要 JSON 可以往返
    let summary2 = queries::get_trace_summary(&db_path.to_string_lossy()).unwrap();
    assert_eq!(summary2.app_name, result.summary.app_name);

    // 1) analyze_time_window
    let out = queries::analyze_time_window(&db_path.to_string_lossy(), 2900.0, 3400.0, Some("MockApp!MainThread"), Some(4242)).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["top_spans"].as_array().unwrap().len() > 0);
    assert!(!v["thread_state_mix"].as_array().unwrap().is_empty());
    assert!(!v["top_callstacks"].as_array().unwrap().is_empty());

    // 2) get_span_breakdown
    let out = queries::get_span_breakdown(&db_path.to_string_lossy(), "SleepBlocked", Some("IO")).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["stats"]["count"], 1);

    // 3) correlate_metric_spike
    let out = queries::correlate_metric_spike(&db_path.to_string_lossy(), "memory", None).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["spike"].is_object());

    // 4) run_readonly_sql
    let out = queries::run_readonly_sql(&db_path.to_string_lossy(), "SELECT name, COUNT(*) AS c FROM spans GROUP BY name").unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["rows"].as_array().unwrap().len() >= 2);

    // 安全校验：多语句 / 写操作 / 外部访问 被拦截
    assert!(queries::run_readonly_sql(&db_path.to_string_lossy(), "SELECT 1; DROP TABLE spans").is_err());
    assert!(queries::run_readonly_sql(&db_path.to_string_lossy(), "DELETE FROM spans").is_err());
    assert!(queries::run_readonly_sql(&db_path.to_string_lossy(), "SELECT * FROM read_csv('C:/a.csv')").is_err());
    assert!(queries::run_readonly_sql(&db_path.to_string_lossy(), "PRAGMA show_tables").is_err());

    // 5) compare_traces（对比自身）
    let out = queries::compare_traces(&db_path.to_string_lossy(), &db_path.to_string_lossy()).unwrap();
    assert!(out.len() <= 8192);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["span_deltas"].as_array().unwrap().is_empty());
}

#[test]
fn mock_summary_8kb_clamp() {
    let db_path = temp_db("mock_clamp");
    let _ = build_and_store_mock(&db_path.to_string_lossy(), 60.0).unwrap();
    // 构造一个超多行的查询，验证 8KB 裁剪
    let out = queries::run_readonly_sql(
        &db_path.to_string_lossy(),
        "SELECT s.*, c.process_name FROM spans s JOIN threads c ON s.pid = c.pid",
    )
    .unwrap();
    assert!(out.len() <= 8192, "len={}", out.len());
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["truncated"], true);
}

/// 可选真实 ETL 端到端测试：设置环境变量 PA_TEST_ETL 指向一个 ETL 文件后执行。
#[cfg(windows)]
#[test]
fn optional_real_etl_parse() {
    let Ok(etl) = std::env::var("PA_TEST_ETL") else {
        eprintln!("跳过真实 ETL 测试：未设置 PA_TEST_ETL");
        return;
    };
    let path = PathBuf::from(&etl);
    assert!(path.exists(), "ETL 文件不存在: {etl}");
    let parts = discover_etl_parts(&path);
    let opts = ParseOptions {
        pdb_search_paths: vec![],
        target_fps: Some(60.0),
        target_pid: None,
        process_name_patterns: vec![],
    };
    let trace = parse_etl_files(&parts, &opts, |stage, pct, msg| {
        if stage == "parsing" || stage == "symbolizing" {
            eprintln!("[{pct:.2}] {msg}");
        }
    })
    .unwrap();
    assert!(trace.duration_ms > 0.0);
    let db_path = temp_db("real_etl");
    let mut trace = trace;
    trace.source_file = etl.clone();
    db::write_parsed_trace(&db_path.to_string_lossy(), &trace).unwrap();
    let conn = db::open_readwrite(&db_path.to_string_lossy()).unwrap();
    let summary = queries::compute_and_cache_summary(&conn, &etl).unwrap();
    eprintln!(
        "ETL 摘要: app={} duration={:.1}ms spans={} states={} samples={} janks={} anchors={} hot={}",
        summary.app_name,
        summary.duration_ms,
        trace.spans.len(),
        trace.thread_states.len(),
        trace.samples.len(),
        trace.frame_janks.len(),
        summary.anomaly_anchors.len(),
        summary.top_hot_functions.len()
    );
    eprintln!("notes: {:?}", trace.notes);
    assert!(!trace.spans.is_empty() || !trace.samples.is_empty(), "ETL 中未解析到任何事件");
}

// ---------------------------------------------------------------------------
// Linux（Perfetto）端到端测试
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod linux_e2e {
    use super::temp_db;
    use perfanalyzer_lib::parser::perfetto_linux::{discover_parts, parse_perfetto_files, ParseOptions};
    use perfanalyzer_lib::storage::db;
    use perfanalyzer_lib::storage::queries;
    use std::path::PathBuf;

    fn tp_or_skip() -> bool {
        match std::env::var("PA_TRACE_PROCESSOR") {
            Ok(p) if PathBuf::from(&p).is_file() => true,
            _ => {
                eprintln!("跳过 Linux 解析测试：需设置 PA_TRACE_PROCESSOR 指向 trace_processor_shell（可运行 scripts/fetch-perfetto.sh）");
                false
            }
        }
    }

    const SYNTHETIC_TRACE: &str = "# tracer: nop\n\
          app-123   [000] d...  1234.500000000: sched_switch: prev_comm=app prev_pid=123 prev_prio=120 prev_state=R ==> next_comm=swapper/0 next_pid=0 next_prio=120\n\
          app-123   [000] d...  1234.500000000: tracing_mark_write: B|123|[Render] PresentFrame\n\
          app-123   [000] d...  1234.502000000: tracing_mark_write: B|123|[Parse] Document\n\
          app-123   [000] d...  1234.509000000: tracing_mark_write: E|123\n\
          app-123   [000] d...  1234.510000000: tracing_mark_write: E|123\n\
          app-123   [000] d...  1234.515000000: tracing_mark_write: S|123|[Async] Decode|42\n\
          app-123   [000] d...  1234.520000000: sched_switch: prev_comm=swapper/0 prev_pid=0 prev_prio=120 prev_state=R ==> next_comm=app next_pid=123 next_prio=120\n\
          app-123   [000] d...  1234.530000000: sched_switch: prev_comm=app prev_pid=123 prev_prio=120 prev_state=S ==> next_comm=swapper/0 next_pid=0 next_prio=120\n\
          app-123   [000] d...  1234.545000000: tracing_mark_write: F|123|[Async] Decode|42\n\
          app-123   [000] d...  1234.560000000: tracing_mark_write: C|123|[GPU] FrameGpuTimeUs|12345\n\
          app-123   [000] d...  1234.565000000: tracing_mark_write: C|123|[Memory] RssMb|512\n\
          app-123   [000] d...  1234.570000000: sched_switch: prev_comm=swapper/0 prev_pid=0 prev_prio=120 prev_state=R ==> next_comm=app next_pid=123 next_prio=120\n\
          app-123   [000] d...  1234.600000000: sched_switch: prev_comm=app prev_pid=123 prev_prio=120 prev_state=D ==> next_comm=swapper/0 next_pid=0 next_prio=120\n\
          app-123   [000] d...  1234.620000000: sched_switch: prev_comm=swapper/0 prev_pid=0 prev_prio=120 prev_state=R ==> next_comm=app next_pid=123 next_prio=120\n\
          app-123   [000] d...  1234.700000000: sched_switch: prev_comm=app prev_pid=123 prev_prio=120 prev_state=R ==> next_comm=swapper/0 next_pid=0 next_prio=120\n\
          app-123   [000] d...  1234.700000000: tracing_mark_write: B|123|[Render] PresentFrame\n\
          app-123   [000] d...  1234.760000000: tracing_mark_write: E|123\n";

    fn unique_trace_path(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join("perfanalyzer_tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!(
            "linux_{tag}_{}_{}.txt",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ))
    }

    fn parse_synthetic(opts: ParseOptions) -> perfanalyzer_lib::storage::models::ParsedTrace {
        let path = unique_trace_path("synth");
        std::fs::write(&path, SYNTHETIC_TRACE).unwrap();
        let parts = discover_parts(&path);
        let trace = parse_perfetto_files(&parts, &opts, |_s, _p, _m| {}).unwrap();
        let _ = std::fs::remove_file(&path);
        trace
    }

    #[test]
    fn synthetic_trace_full_pipeline() {
        if !tp_or_skip() {
            return;
        }
        let opts = ParseOptions {
            pdb_search_paths: vec![],
            target_fps: Some(60.0),
            target_pid: None,
            process_name_patterns: vec![],
            ..Default::default()
        };
        let trace = parse_synthetic(ParseOptions {
            pdb_search_paths: opts.pdb_search_paths.clone(),
            target_fps: opts.target_fps,
            target_pid: opts.target_pid,
            process_name_patterns: opts.process_name_patterns.clone(),
            ..Default::default()
        });
        assert_eq!(trace.platform, "linux");
        assert!(trace.duration_ms > 200.0, "duration={}", trace.duration_ms);
        assert_eq!(trace.target_fps, 60.0);
        assert!(trace.has_sched_data, "sched data should exist");
        assert!(!trace.has_cpu_samples);

        // Spans: sync + async, category split, thread_name
        let sync = trace
            .spans
            .iter()
            .find(|s| s.name == "PresentFrame" && s.span_type == "sync")
            .expect("sync PresentFrame");
        assert_eq!(sync.category, "Render");
        assert_eq!(sync.pid, 123);
        assert_eq!(sync.tid, 123);
        assert_eq!(sync.thread_name, "app!app");
        assert!((sync.duration_ms - 10.0).abs() < 0.5, "dur={}", sync.duration_ms);
        let async_span = trace
            .spans
            .iter()
            .find(|s| s.name == "Decode")
            .expect("async Decode");
        assert_eq!(async_span.span_type, "async");
        assert_eq!(async_span.category, "Async");
        assert_eq!(async_span.cookie, Some(42));
        assert_eq!(async_span.tid, 0);
        assert!((async_span.duration_ms - 30.0).abs() < 0.5);
        let nested = trace
            .spans
            .iter()
            .find(|s| s.name == "Document")
            .expect("nested Document");
        assert!(nested.parent_id.is_some());

        // Counters
        let gpu = trace
            .counters
            .iter()
            .find(|c| c.category == "GPU" && c.name == "FrameGpuTimeUs")
            .expect("gpu counter");
        assert_eq!(gpu.value, 12345.0);
        let mem = trace
            .counters
            .iter()
            .find(|c| c.category == "Memory" && c.name == "RssMb")
            .expect("rss counter");
        assert_eq!(mem.value, 512.0);

        // Thread states
        assert!(trace.thread_states.iter().any(|s| s.state == "Running"));
        assert!(trace.thread_states.iter().any(|s| s.state == "Runnable"));
        assert!(trace.thread_states.iter().any(|s| s.state == "Sleep"));
        assert!(trace.thread_states.iter().any(|s| s.state == "IO"));
        assert!(trace
            .thread_states
            .iter()
            .all(|s| s.duration_ms > 0.0));

        // CPU/Wait attribution for sync span (10ms span, all Running? 1ms running in window only 0-10ms)
        assert!(sync.cpu_time_ms.is_some());
        assert!(sync.wait_time_ms.is_some());

        // System metrics: fps buckets and gpu/memory aggregates
        assert!(trace.system_metrics.iter().any(|m| m.fps.is_some()));
        assert!(trace.system_metrics.iter().any(|m| m.gpu_time_ms.is_some()));
        assert!(trace.system_metrics.iter().any(|m| m.memory_rss_mb.is_some()));
        assert!(!trace.frame_janks.is_empty());

        // Threads contain app!app
        assert!(trace
            .threads
            .iter()
            .any(|t| t.pid == 123 && t.tid == 123 && t.thread_name == "app!app"));

        // DB roundtrip + summary
        let db_path = temp_db("linux_synth");
        let db_s = db_path.to_string_lossy().to_string();
        let mut trace = trace;
        trace.source_file = "synthetic.txt".into();
        db::write_parsed_trace(&db_s, &trace).unwrap();
        let conn = db::open_readwrite(&db_s).unwrap();
        let summary = queries::compute_and_cache_summary(&conn, "synthetic.txt").unwrap();
        assert_eq!(summary.platform, "linux");
        assert_eq!(summary.app_name, "app");
        assert!(summary.duration_ms > 200.0);
        assert!(summary.global_metrics.avg_fps.is_some());
        assert!(summary.global_metrics.peak_memory_rss_mb.is_some());
        assert!(!summary.top_spans_by_total.is_empty());
        assert!(!summary.anomaly_anchors.is_empty());
        drop(conn);
        let out = queries::analyze_time_window(&db_s, 0.0, 300.0, Some("app!app"), Some(123)).unwrap();
        assert!(out.len() <= 8192);
    }

    #[test]
    fn synthetic_trace_pid_and_regex_filter() {
        if !tp_or_skip() {
            return;
        }
        let mk = |target_pid: Option<u32>, patterns: Vec<String>| ParseOptions {
            pdb_search_paths: vec![],
            target_fps: Some(60.0),
            target_pid,
            process_name_patterns: patterns,
            ..Default::default()
        };
        // PID 过滤：不存在的 PID 得到空结果
        let trace = parse_synthetic(mk(Some(999999), vec![]));
        assert!(trace.spans.is_empty());
        assert!(trace.thread_states.is_empty());
        // 正则过滤：匹配不到时 notes 给出提示
        let filtered = parse_synthetic(mk(None, vec!["^nomatch$".into()]));
        assert!(filtered.spans.is_empty());
        assert!(filtered.notes.iter().any(|n| n.contains("未匹配到任何进程")));
        // 非法正则给出明确错误
        let err = {
            let path = unique_trace_path("err");
            std::fs::write(&path, SYNTHETIC_TRACE).unwrap();
            let r = parse_perfetto_files(
                &[path.clone()],
                &mk(None, vec!["(".into()]),
                |_s, _p, _m| {},
            );
            let _ = std::fs::remove_file(&path);
            r.unwrap_err().to_string()
        };
        assert!(err.contains("进程名过滤正则无效"), "err={err}");
    }

    #[test]
    fn optional_real_pftrace_parse() {
        if !tp_or_skip() {
            return;
        }
        let Ok(path) = std::env::var("PA_TEST_PFTFILE") else {
            eprintln!("跳过真实 pftrace 测试：未设置 PA_TEST_PFTFILE");
            return;
        };
        let p = PathBuf::from(&path);
        assert!(p.exists(), "pftrace 不存在: {path}");
        let opts = ParseOptions {
            pdb_search_paths: vec![],
            target_fps: Some(60.0),
            target_pid: None,
            process_name_patterns: vec![],
            ..Default::default()
        };
        let mut trace = parse_perfetto_files(&[p.clone()], &opts, |_s, _p, _m| {}).unwrap();
        // Perfetto 官方样例来自 Android 设备，解析器按 metadata 自动识别为 android；Linux 本机录制的 pftrace 为 linux。
        assert!(
            trace.platform == "android" || trace.platform == "linux",
            "platform={}",
            trace.platform
        );
        assert!(trace.duration_ms > 0.0);
        // process_stats-only 录制（非 root / 无 tracefs 权限）只含计数器；也视为有效 Trace。
        assert!(
            !trace.spans.is_empty()
                || !trace.thread_states.is_empty()
                || !trace.samples.is_empty()
                || !trace.counters.is_empty(),
            "pftrace 中未解析到任何事件"
        );
        let db_path = temp_db("real_pftrace");
        trace.source_file = path.clone();
        db::write_parsed_trace(&db_path.to_string_lossy(), &trace).unwrap();
        let conn = db::open_readwrite(&db_path.to_string_lossy()).unwrap();
        let summary = queries::compute_and_cache_summary(&conn, &path).unwrap();
        assert_eq!(summary.platform, trace.platform);
        eprintln!(
            "pftrace 摘要: platform={} app={} duration={:.1}ms spans={} states={} samples={} counters={} janks={} peak_mem_mb={:?}",
            summary.platform,
            summary.app_name,
            summary.duration_ms,
            trace.spans.len(),
            trace.thread_states.len(),
            trace.samples.len(),
            trace.counters.len(),
            trace.frame_janks.len(),
            summary.global_metrics.peak_memory_rss_mb
        );
        eprintln!("pftrace notes: {:?}", trace.notes);
        eprintln!("summary data_notes: {:?}", summary.data_notes);
        assert!(summary.cpu_cores > 0);
        assert!(summary.source_file == path);

        // 可选：验证 Electron PC demo 的业务打点确实被录制到 Trace 中
        // （仅在具备 tracefs 写权限、录制到 ftrace 业务打点时由脚本设置）。
        if std::env::var("PA_TEST_EXPECT_PC_DEMO").ok().as_deref() == Some("1") {
            let has_span = |cat: &str, name: &str| {
                trace
                    .spans
                    .iter()
                    .any(|s| s.category == cat && s.name == name)
            };
            let has_counter = |cat: &str, name: &str| {
                trace
                    .counters
                    .iter()
                    .any(|c| c.category == cat && c.name == name)
            };
            assert!(has_span("Launch", "AppStart"), "缺少 Launch/AppStart Span");
            assert!(has_span("Render", "PresentFrame"), "缺少 Render/PresentFrame Span");
            assert!(has_span("Parse", "ParseDocument"), "缺少 Parse/ParseDocument Span");
            assert!(has_span("IO", "SleepBlocked"), "缺少 IO/SleepBlocked Span");
            assert!(has_span("Async", "DecodeImage"), "缺少 Async/DecodeImage Span");
            assert!(has_counter("GPU", "FrameGpuTimeUs"), "缺少 GPU/FrameGpuTimeUs Counter");
            assert!(has_counter("Memory", "RssMb"), "缺少 Memory/RssMb Counter");
            assert!(
                !trace.thread_states.is_empty(),
                "缺少 sched_switch 线程调度数据（ftrace 未生效？）"
            );
        }
    }

    /// tracebox 仅 process_stats 录制（非 root 也可用）：验证录制启停、输出非空、解析出内存计数器。
    #[test]
    fn optional_tracebox_process_stats_record() {
        if !tp_or_skip() {
            return;
        }
        let Ok(path) = std::env::var("PA_TEST_TRACEBOX") else {
            eprintln!("跳过 tracebox 录制测试：未设置 PA_TEST_TRACEBOX");
            return;
        };
        let tracebox = PathBuf::from(&path);
        if !tracebox.is_file() {
            eprintln!("跳过 tracebox 录制测试：文件不存在 {}", tracebox.display());
            return;
        }
        let dir = std::env::temp_dir().join(format!("pa_tracebox_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 用仅 process_stats 的配置避免依赖 tracefs 权限：录制器的 ftrace 配置在无 root 下无法启动，
        // 这里直接以 `tracebox --background-wait --txt` 验证“录制启停 + 解析计数器”链路。
        let cfg_path = dir.join("ps.pbtxt");
        std::fs::write(
            &cfg_path,
            "buffers { size_kb: 4096 fill_policy: DISCARD }\ndata_sources {\n  config {\n    name: \"linux.process_stats\"\n    process_stats_config {\n      scan_all_processes_on_start: true\n      proc_stats_poll_ms: 250\n      record_thread_names: true\n    }\n  }\n}\n",
        )
        .unwrap();
        let out_path = dir.join("ps.pftrace");
        let output = std::process::Command::new(&tracebox)
            .arg("--background-wait")
            .arg("--txt")
            .arg("-c")
            .arg(&cfg_path)
            .arg("-o")
            .arg(&out_path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "tracebox 启动失败: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let pid: u32 = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .find_map(|s| s.parse().ok())
            .expect("tracebox 应返回后台 PID");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let _ = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status();
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(5) {
            if out_path.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(out_path.exists() && out_path.metadata().unwrap().len() > 0, "tracebox 未生成输出");
        let parse_opts = ParseOptions {
            pdb_search_paths: vec![],
            target_fps: Some(60.0),
            target_pid: None,
            process_name_patterns: vec![],
            ..Default::default()
        };
        let trace = parse_perfetto_files(&[out_path.clone()], &parse_opts, |_s, _p, _m| {}).unwrap();
        assert!(trace.duration_ms > 0.0);
        assert!(
            trace
                .counters
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case("RssMb") && c.value > 0.0),
            "应解析出 mem.rss -> Memory/RssMb 计数器"
        );
        let _ = &dir;
    }

    #[test]
    fn optional_real_perf_data_parse() {
        if !tp_or_skip() {
            return;
        }
        let Ok(path) = std::env::var("PA_TEST_PERF_DATA") else {
            eprintln!("跳过真实 perf.data 测试：未设置 PA_TEST_PERF_DATA");
            return;
        };
        let p = PathBuf::from(&path);
        assert!(p.exists(), "perf.data 不存在: {path}");
        let search_dirs: Vec<String> = std::env::var("PA_TEST_SYMDIR")
            .ok()
            .map(|v| {
                v.split(';')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let opts = ParseOptions {
            pdb_search_paths: search_dirs.clone(),
            target_fps: Some(60.0),
            target_pid: None,
            process_name_patterns: vec![],
            ..Default::default()
        };
        let trace = match parse_perfetto_files(&[p.clone()], &opts, |_s, _p, _m| {}) {
            Ok(t) => t,
            Err(e) => {
                // 旧版 trace_processor 不支持 perf.data 解析：跳过并打印原因
                eprintln!("跳过 perf.data 测试：{e}");
                return;
            }
        };
        assert!(!trace.samples.is_empty(), "未解析到任何 CPU 采样");
        assert!(trace.has_cpu_samples);
        assert!(!trace.callstacks.is_empty(), "未解析到调用栈");
        // 每个采样至少有一帧；未知符号回退为 module+0xoffset
        let with_frames = trace.samples.iter().filter(|s| !s.stack.is_empty()).count();
        assert!(with_frames > 0, "采样均无调用栈帧");
        assert!(trace
            .callstacks
            .iter()
            .all(|(_, frames)| !frames.is_empty()));
        assert!(trace
            .samples
            .iter()
            .all(|s| trace.callstacks.iter().any(|(h, _)| *h == s.stack_id)));
        let all_symbols: Vec<&str> = trace
            .callstacks
            .iter()
            .flat_map(|(_, frames)| frames.iter().map(|f| f.symbol.as_str()))
            .collect();
        if !search_dirs.is_empty() {
            assert!(
                all_symbols.iter().any(|s| *s == "GlobalFunc" || *s == "CalledFunc"),
                "提供 PA_TEST_SYMDIR 后应能还原出 GlobalFunc/CalledFunc：{:?}",
                &all_symbols[..all_symbols.len().min(20)]
            );
        }
        let db_path = temp_db("real_perf");
        let mut trace = trace;
        trace.source_file = path.clone();
        db::write_parsed_trace(&db_path.to_string_lossy(), &trace).unwrap();
        let mut conn = db::open_readwrite(&db_path.to_string_lossy()).unwrap();
        let summary = queries::compute_and_cache_summary(&conn, &path).unwrap();
        assert!(!summary.top_hot_functions.is_empty(), "热点函数列表不应为空");
        let _ = &mut conn;
        eprintln!(
            "perf.data 解析: samples={} callstacks={} app={} duration={:.1}ms hot_top={:?}",
            trace.samples.len(),
            trace.callstacks.len(),
            trace.app_name,
            trace.duration_ms,
            summary.top_hot_functions.first().map(|f| f.symbol.clone())
        );
    }
}
