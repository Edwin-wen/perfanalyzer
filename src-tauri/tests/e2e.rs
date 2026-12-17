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
