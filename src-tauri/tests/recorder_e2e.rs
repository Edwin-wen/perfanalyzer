#![cfg(windows)]
//! 可选真实录制端到端测试：设置 PA_TEST_CLIENT 指向 profiler_sdk 测试客户端 exe 后执行。
//! 验证：原生 ETW 双会话录制 -> xperf 合并 -> 解析 PerfMark 业务打点/CSwitch/Sample -> 入库 -> 摘要。
use perfanalyzer_lib::parser::etw_windows::{parse_etl_files, ParseOptions};
use perfanalyzer_lib::recorder::windows as winrec;
use perfanalyzer_lib::storage::models::RecordOptions;
use perfanalyzer_lib::storage::{db, queries};
use std::path::PathBuf;

#[test]
fn optional_recorder_e2e() {
    let Ok(client) = std::env::var("PA_TEST_CLIENT") else {
        eprintln!("跳过真实录制测试：未设置 PA_TEST_CLIENT");
        return;
    };
    if !winrec::is_admin() {
        eprintln!("跳过真实录制测试：当前非管理员");
        return;
    }
    let dir = std::env::temp_dir().join("perfanalyzer_record_test");
    let _ = std::fs::create_dir_all(&dir);
    let opts = RecordOptions {
        target_pid: None,
        target_process_name: None,
        engine: Some("auto".into()),
        ..Default::default()
    };
    let start = winrec::start_record(&dir, &opts).expect("start_record failed");
    eprintln!("recording started: {} -> {}", start.session_id, start.output_path);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let status = std::process::Command::new(&client).status().expect("run client failed");
    eprintln!("client exited: {status}");
    std::thread::sleep(std::time::Duration::from_millis(300));

    let kernel_etl = PathBuf::from(&start.output_path);
    let stem = kernel_etl.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let user_etl = kernel_etl.with_file_name(format!("{stem}.user.etl"));
    let merged_etl = kernel_etl.with_file_name(format!("{stem}.merged.etl"));
    let active = winrec::ActiveRecording {
        session_id: start.session_id.clone(),
        started_at_ms: start.started_at_ms,
        kernel_etl: kernel_etl.clone(),
        user_etl: user_etl.clone(),
        merged_etl: Some(merged_etl.clone()),
    };
    let stop = winrec::stop_record(&active).expect("stop_record failed");
    eprintln!(
        "recording stopped: etl={} size={} duration={:.1}ms",
        stop.etl_path, stop.file_size_bytes, stop.duration_ms
    );
    assert!(PathBuf::from(&stop.etl_path).exists(), "ETL 未生成");
    assert!(stop.file_size_bytes > 0);

    // 解析（若合并失败，则自动读取 kernel+user 两个文件）
    let parts = if stop.etl_path.ends_with(".merged.etl") {
        vec![PathBuf::from(&stop.etl_path)]
    } else {
        let mut v = vec![kernel_etl];
        if user_etl.exists() {
            v.push(user_etl);
        }
        v
    };
    let parse_opts = ParseOptions {
        pdb_search_paths: vec![],
        target_fps: Some(60.0),
        target_pid: None,
        process_name_patterns: vec![],
    };
    let mut trace = parse_etl_files(&parts, &parse_opts, |_s, _p, _m| {}).expect("parse failed");
    trace.source_file = stop.etl_path.clone();
    eprintln!(
        "parsed: spans={} states={} samples={} janks={} duration={:.1}ms",
        trace.spans.len(),
        trace.thread_states.len(),
        trace.samples.len(),
        trace.frame_janks.len(),
        trace.duration_ms
    );
    let span_names: Vec<String> = trace
        .spans
        .iter()
        .map(|s| format!("{}:{}:{:.1}ms", s.category, s.name, s.duration_ms))
        .collect();
    eprintln!("spans: {span_names:?}");
    assert!(
        trace.spans.iter().any(|s| s.name == "SleepBlocked"),
        "未解析到 PerfMark 的 SleepBlocked 打点"
    );
    assert!(trace.spans.iter().any(|s| s.name == "DecodeImage" && s.span_type == "async"));
    assert!(!trace.thread_states.is_empty(), "未解析到 CSwitch 线程调度切片");
    assert!(!trace.samples.is_empty(), "未解析到 CPU 采样");
    assert!(trace.has_sched_data);
    assert!(trace.has_cpu_samples);

    let db_path = dir.join("recorder_e2e.duckdb");
    let db_s = db_path.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&db_path);
    db::write_parsed_trace(&db_s, &trace).expect("write duckdb failed");
    let conn = db::open_readwrite(&db_s).unwrap();
    let summary = queries::compute_and_cache_summary(&conn, &stop.etl_path).unwrap();
    eprintln!(
        "summary: app={} duration={:.1}ms anchors={} hot={} janks_severe={}",
        summary.app_name,
        summary.duration_ms,
        summary.anomaly_anchors.len(),
        summary.top_hot_functions.len(),
        summary.global_metrics.severe_janks
    );
}
