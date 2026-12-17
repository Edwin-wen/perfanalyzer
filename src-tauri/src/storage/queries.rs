use crate::storage::db::*;
use crate::storage::models::*;
use anyhow::Result;
use duckdb::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;

/// 读取摘要（若已缓存）或现算。
pub fn get_trace_summary(db_path: &str) -> Result<TraceSummary> {
    let conn = open_readonly(db_path)?;
    if let Some(s) = read_meta(&conn, "summary_json")? {
        if let Ok(summary) = serde_json::from_str::<TraceSummary>(&s) {
            return Ok(summary);
        }
    }
    build_summary(&conn, db_path)
}

/// 在读写连接上计算摘要并缓存。
pub fn compute_and_cache_summary(conn: &Connection, source_file: &str) -> Result<TraceSummary> {
    let summary = build_summary(conn, source_file)?;
    let s = serde_json::to_string(&summary)?;
    save_summary(conn, &s)?;
    Ok(summary)
}

pub fn build_summary(conn: &Connection, db_path: &str) -> Result<TraceSummary> {
    let meta_get = |k: &str| read_meta(conn, k).ok().flatten();
    let platform = meta_get("platform").unwrap_or_else(|| "windows".into());
    let app_name = meta_get("app_name").unwrap_or_default();
    let cpu_cores = meta_get("cpu_cores")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let duration_ms = meta_get("duration_ms")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    let target_fps = meta_get("target_fps")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(60.0);
    let has_sched_data = meta_get("has_sched_data")
        .map(|v| v == "true")
        .unwrap_or(false);
    let has_cpu_samples = meta_get("has_cpu_samples")
        .map(|v| v == "true")
        .unwrap_or(false);
    let source_file = meta_get("source_file").unwrap_or_else(|| db_path.to_string());

    let avg_fps = query_scalar_f64(conn, "SELECT AVG(fps) FROM system_metrics WHERE fps IS NOT NULL")?;
    let min_fps = query_scalar_f64(conn, "SELECT MIN(fps) FROM system_metrics WHERE fps IS NOT NULL")?;
    let moderate_janks = query_scalar_i64(
        conn,
        "SELECT COUNT(*) FROM frame_janks WHERE jank_level = 'Moderate'",
    )?
    .unwrap_or(0) as u64;
    let severe_janks = query_scalar_i64(
        conn,
        "SELECT COUNT(*) FROM frame_janks WHERE jank_level = 'Severe'",
    )?
    .unwrap_or(0) as u64;
    let peak_memory_rss_mb = query_scalar_f64(
        conn,
        "SELECT MAX(memory_rss_mb) FROM system_metrics WHERE memory_rss_mb IS NOT NULL",
    )?;
    let avg_process_cpu_pct = query_scalar_f64(
        conn,
        "SELECT AVG(process_cpu_pct) FROM system_metrics WHERE process_cpu_pct IS NOT NULL",
    )?;
    let total_samples = query_scalar_i64(conn, "SELECT COUNT(*) FROM cpu_samples")?.unwrap_or(0) as u64;

    let top_spans_by_total = span_stats(conn, "total_ms DESC", 10)?;
    let top_spans_by_max = span_stats(conn, "max_ms DESC", 10)?;

    let top_hot_functions = hot_functions(conn, 5)?;
    let anomaly_anchors = build_anomaly_anchors(conn, target_fps)?;

    let mut data_notes = Vec::new();
    if !has_sched_data {
        if platform == "macos" || platform == "ios" {
            data_notes.push("未采集到线程状态数据（xctrace Thread State Trace）：无法计算 cpu_time_ms / wait_time_ms，也无法区分 Running/Runnable/Blocked。".into());
        } else if platform == "android" {
            data_notes.push("未采集到线程调度数据（perfetto linux.ftrace sched_switch）：无法计算 cpu_time_ms / wait_time_ms，也无法区分 Running/Runnable/Blocked。".into());
        } else if platform == "linux" {
            data_notes.push("未采集到线程调度数据（Linux sched_switch）：无法计算 cpu_time_ms / wait_time_ms，也无法区分 Running/Runnable/Blocked/IO。".into());
        } else if platform == "harmony" || platform == "harmonyos" {
            data_notes.push("未采集到线程调度数据（hitrace sched_switch）：无法计算 cpu_time_ms / wait_time_ms，也无法区分 Running/Runnable/Blocked。".into());
        } else {
            data_notes.push("未采集到线程调度（CSwitch）数据：无法计算 cpu_time_ms / wait_time_ms，也无法区分 Running/Runnable/Blocked。".into());
        }
    }
    if !has_cpu_samples {
        if platform == "android" {
            data_notes.push("未采集到 CPU 采样调用栈数据（perfetto linux.perf / perf_sample）：无法定位未插桩函数热点。".into());
        } else if platform == "linux" {
            data_notes.push("未采集到 CPU 采样调用栈数据（Linux perf / perf.data）：无法定位未插桩函数热点。".into());
        } else if platform == "harmony" || platform == "harmonyos" {
            data_notes.push("未采集到 CPU 采样调用栈数据（hitrace ftrace 文本不含 perf 采样）：无法定位未插桩函数热点。".into());
        } else {
            data_notes.push("未采集到 CPU 采样调用栈数据：无法定位未插桩函数热点。".into());
        }
    }
    if avg_fps.is_none() {
        data_notes.push("未找到 Render/PresentFrame 帧打点：FPS 与卡顿帧为空。".into());
    }
    // 合并解析器写入的说明（去重）
    if let Some(raw) = meta_get("data_notes") {
        if let Ok(notes) = serde_json::from_str::<Vec<String>>(&raw) {
            for n in notes {
                if !n.trim().is_empty() && !data_notes.contains(&n) {
                    data_notes.push(n);
                }
            }
        }
    }

    Ok(TraceSummary {
        platform,
        app_name,
        cpu_cores,
        duration_ms,
        target_fps,
        has_sched_data,
        has_cpu_samples,
        source_file,
        global_metrics: GlobalMetrics {
            avg_fps,
            min_fps,
            moderate_janks,
            severe_janks,
            peak_memory_rss_mb,
            avg_process_cpu_pct,
            total_samples,
        },
        top_spans_by_total,
        top_spans_by_max,
        top_hot_functions,
        anomaly_anchors,
        data_notes,
    })
}

fn span_stats(conn: &Connection, order: &str, limit: usize) -> Result<Vec<SpanStat>> {
    let sql = format!(
        r#"
        SELECT
            COALESCE(category, '') AS category,
            COALESCE(name, '') AS name,
            COUNT(*) AS cnt,
            SUM(duration_ms) AS total_ms,
            AVG(duration_ms) AS avg_ms,
            quantile_cont(duration_ms, 0.95) AS p95_ms,
            MAX(duration_ms) AS max_ms,
            AVG(wait_time_ms) AS avg_wait_ms
        FROM spans
        GROUP BY category, name
        ORDER BY {order}
        LIMIT {limit}
        "#
    );
    let rows = rows_to_json(conn, &sql)?;
    let mut out = Vec::new();
    for mut r in rows {
        let obj = r.as_object_mut().unwrap();
        let category = take_str(obj, "category");
        let name = take_str(obj, "name");
        let count = take_u64(obj, "cnt");
        let total_ms = take_f64(obj, "total_ms").unwrap_or(0.0);
        let avg_ms = take_f64(obj, "avg_ms").unwrap_or(0.0);
        let p95_ms = take_f64(obj, "p95_ms").unwrap_or(0.0);
        let max_ms = take_f64(obj, "max_ms").unwrap_or(0.0);
        let avg_wait_ms = take_f64(obj, "avg_wait_ms");
        out.push(SpanStat {
            category,
            name,
            count,
            total_ms,
            avg_ms,
            p95_ms,
            max_ms,
            avg_wait_ms,
        });
    }
    Ok(out)
}

fn hot_functions(conn: &Connection, limit: usize) -> Result<Vec<HotFunction>> {
    let total = query_scalar_i64(conn, "SELECT COUNT(*) FROM cpu_samples")?.unwrap_or(0).max(1);
    let sql = format!(
        r#"
        SELECT
            COALESCE(c.module_name, '') AS module,
            COALESCE(c.symbol_name, '') AS symbol,
            COUNT(*) AS samples
        FROM cpu_samples s
        JOIN callstacks c ON s.stack_hash = c.stack_hash AND c.depth = 0
        GROUP BY module, symbol
        ORDER BY samples DESC
        LIMIT {limit}
        "#
    );
    let rows = rows_to_json(conn, &sql)?;
    let mut out = Vec::new();
    for mut r in rows {
        let obj = r.as_object_mut().unwrap();
        let module = take_str(obj, "module");
        let symbol = take_str(obj, "symbol");
        let samples = take_u64(obj, "samples");
        out.push(HotFunction {
            module,
            symbol,
            samples,
            pct: if total > 0 {
                samples as f64 * 100.0 / total as f64
            } else {
                0.0
            },
        });
    }
    Ok(out)
}

fn build_anomaly_anchors(conn: &Connection, target_fps: f64) -> Result<Vec<AnomalyAnchor>> {
    let mut anchors = Vec::new();
    // 严重卡顿帧
    let janks = rows_to_json(
        conn,
        r#"
        SELECT j.frame_id, j.pid, j.start_ms, j.duration_ms, j.jank_level,
               COALESCE(t.thread_name, '') AS thread_name
        FROM frame_janks j
        LEFT JOIN threads t ON t.pid = j.pid AND t.is_main = TRUE
        ORDER BY j.duration_ms DESC
        LIMIT 5
        "#,
    )?;
    for j in janks {
        let obj = j.as_object().cloned().unwrap_or_default();
        let start = take_f64_clone(&obj, "start_ms").unwrap_or(0.0);
        let dur = take_f64_clone(&obj, "duration_ms").unwrap_or(0.0);
        let level = take_str_clone(&obj, "jank_level");
        let thread_name = take_str_clone(&obj, "thread_name");
        let budget = 1000.0 / target_fps.max(1.0);
        anchors.push(AnomalyAnchor {
            start_ms: start,
            end_ms: start + dur,
            kind: "jank".into(),
            level: level.clone(),
            title: format!("{} Jank {:.1}ms (预算 {:.1}ms)", level, dur, budget),
            thread_name: if thread_name.is_empty() { None } else { Some(thread_name) },
            span_name: Some("PresentFrame".into()),
            detail: Some(format!("frame duration {:.2}ms", dur)),
        });
    }

    // 最慢的业务 Span
    let spans = rows_to_json(
        conn,
        r#"
        SELECT span_id, pid, tid, category, name, thread_name, start_ms, duration_ms,
               cpu_time_ms, wait_time_ms
        FROM spans
        WHERE name <> 'PresentFrame'
        ORDER BY duration_ms DESC
        LIMIT 5
        "#,
    )?;
    for s in spans {
        let obj = s.as_object().cloned().unwrap_or_default();
        let start = take_f64_clone(&obj, "start_ms").unwrap_or(0.0);
        let dur = take_f64_clone(&obj, "duration_ms").unwrap_or(0.0);
        let category = take_str_clone(&obj, "category");
        let name = take_str_clone(&obj, "name");
        let thread_name = take_str_clone(&obj, "thread_name");
        let wait = take_f64_clone(&obj, "wait_time_ms");
        anchors.push(AnomalyAnchor {
            start_ms: start,
            end_ms: start + dur,
            kind: "span".into(),
            level: if dur > 100.0 { "Severe".into() } else if dur > 30.0 { "Moderate".into() } else { "Info".into() },
            title: format!("慢打点 [{category}] {name} {dur:.1}ms"),
            thread_name: if thread_name.is_empty() { None } else { Some(thread_name) },
            span_name: Some(name),
            detail: wait.map(|w| format!("wait_time {:.1}ms", w)),
        });
    }
    anchors.sort_by(|a, b| b.end_ms.partial_cmp(&a.end_ms).unwrap_or(std::cmp::Ordering::Equal));
    anchors.truncate(10);
    Ok(anchors)
}

fn take_str(obj: &mut serde_json::Map<String, Value>, key: &str) -> String {
    obj.remove(key)
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}
fn take_u64(obj: &mut serde_json::Map<String, Value>, key: &str) -> u64 {
    obj.remove(key).and_then(|v| v.as_u64()).unwrap_or(0)
}
fn take_f64(obj: &mut serde_json::Map<String, Value>, key: &str) -> Option<f64> {
    obj.remove(key).and_then(|v| v.as_f64())
}
fn take_str_clone(obj: &serde_json::Map<String, Value>, key: &str) -> String {
    obj.get(key).and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_default()
}
fn take_f64_clone(obj: &serde_json::Map<String, Value>, key: &str) -> Option<f64> {
    obj.get(key).and_then(|v| v.as_f64())
}

// ------------------- AI Query Tools -------------------

pub fn analyze_time_window(
    db_path: &str,
    start_ms: f64,
    end_ms: f64,
    thread_name: Option<&str>,
    pid: Option<u32>,
) -> Result<String> {
    let conn = open_readonly(db_path)?;
    let mut filters = vec![
        format!("start_ms < {end_ms:.3}"),
        format!("(start_ms + duration_ms) > {start_ms:.3}"),
    ];
    if let Some(t) = thread_name {
        filters.push(format!("thread_name = {}", sql_quote(t)));
    }
    if let Some(p) = pid {
        filters.push(format!("pid = {p}"));
    }
    let f = filters.join(" AND ");

    let top_spans_sql = format!(
        r#"
        SELECT pid, tid, category, name, thread_name,
               ROUND(start_ms, 2) AS start_ms,
               ROUND(duration_ms, 2) AS duration_ms,
               ROUND(cpu_time_ms, 2) AS cpu_time_ms,
               ROUND(wait_time_ms, 2) AS wait_time_ms
        FROM spans
        WHERE {f}
        ORDER BY duration_ms DESC
        LIMIT 20
        "#
    );
    let top_spans = rows_to_json(&conn, &top_spans_sql)?;

    // 线程状态占比（区间重叠近似按切片开始落在区间内）
    let mut sfilters = vec![
        format!("start_ms < {end_ms:.3}"),
        format!("(start_ms + duration_ms) > {start_ms:.3}"),
    ];
    if let Some(t) = thread_name {
        sfilters.push(format!("tid IN (SELECT tid FROM threads WHERE thread_name = {})", sql_quote(t)));
    }
    if let Some(p) = pid {
        sfilters.push(format!("pid = {p}"));
    }
    let sf = sfilters.join(" AND ");
    let state_sql = format!(
        r#"
        SELECT COALESCE(state, 'Unknown') AS state,
               ROUND(SUM(duration_ms), 2) AS total_ms,
               ROUND(100.0 * SUM(duration_ms) / NULLIF(SUM(SUM(duration_ms)) OVER (), 0), 2) AS pct
        FROM thread_states
        WHERE {sf}
        GROUP BY state
        ORDER BY total_ms DESC
        "#
    );
    let state_mix = rows_to_json(&conn, &state_sql).unwrap_or_default();

    let reason_sql = format!(
        r#"
        SELECT COALESCE(wait_reason, '') AS wait_reason,
               ROUND(SUM(duration_ms), 2) AS total_ms
        FROM thread_states
        WHERE {sf} AND wait_reason IS NOT NULL AND wait_reason <> ''
        GROUP BY wait_reason
        ORDER BY total_ms DESC
        LIMIT 3
        "#
    );
    let top_wait_reasons = rows_to_json(&conn, &reason_sql).unwrap_or_default();

    // Top 热点 CPU 采样栈
    let mut cfilters = vec![format!(
        "s.ts_ms >= {start_ms:.3} AND s.ts_ms <= {end_ms:.3}"
    )];
    if let Some(p) = pid {
        cfilters.push(format!("s.pid = {p}"));
    }
    if let Some(t) = thread_name {
        cfilters.push(format!(
            "s.tid IN (SELECT tid FROM threads WHERE thread_name = {})",
            sql_quote(t)
        ));
    }
    let cf = cfilters.join(" AND ");
    let stacks_sql = format!(
        r#"
        WITH top_stacks AS (
            SELECT s.stack_hash, COUNT(*) AS samples, ANY_VALUE(s.pid) AS pid, ANY_VALUE(s.tid) AS tid
            FROM cpu_samples s
            WHERE {cf}
            GROUP BY s.stack_hash
            ORDER BY samples DESC
            LIMIT 10
        )
        SELECT t.stack_hash, t.samples,
               LIST(c.module_name || '!' || c.symbol_name ORDER BY c.depth) AS stack_frames
        FROM top_stacks t
        JOIN callstacks c ON c.stack_hash = t.stack_hash
        GROUP BY t.stack_hash, t.samples
        ORDER BY t.samples DESC
        "#
    );
    let top_stacks = rows_to_json(&conn, &stacks_sql).unwrap_or_default();

    let result = json!({
        "window": {"start_ms": start_ms, "end_ms": end_ms, "thread_name": thread_name, "pid": pid},
        "top_spans": top_spans,
        "thread_state_mix": state_mix,
        "top_wait_reasons": top_wait_reasons,
        "top_callstacks": top_stacks,
    });
    Ok(clamp_json(&result, 8192))
}

pub fn get_span_breakdown(db_path: &str, span_name: &str, category: Option<&str>) -> Result<String> {
    let conn = open_readonly(db_path)?;
    let mut filt = format!("name = {}", sql_quote(span_name));
    if let Some(c) = category {
        filt.push_str(&format!(" AND category = {}", sql_quote(c)));
    }
    let stats_sql = format!(
        r#"
        SELECT COUNT(*) AS count,
               ROUND(AVG(duration_ms), 2) AS avg_ms,
               ROUND(quantile_cont(duration_ms, 0.5), 2) AS p50_ms,
               ROUND(quantile_cont(duration_ms, 0.95), 2) AS p95_ms,
               ROUND(quantile_cont(duration_ms, 0.99), 2) AS p99_ms,
               ROUND(MAX(duration_ms), 2) AS max_ms,
               ROUND(SUM(duration_ms), 2) AS total_ms,
               ROUND(AVG(cpu_time_ms), 2) AS avg_cpu_ms,
               ROUND(AVG(wait_time_ms), 2) AS avg_wait_ms
        FROM spans WHERE {filt}
        "#
    );
    let stats = rows_to_json(&conn, &stats_sql)?.into_iter().next().unwrap_or(json!({}));

    let slowest_sql = format!(
        r#"
        SELECT pid, tid, thread_name, ROUND(start_ms, 2) AS start_ms, ROUND(duration_ms, 2) AS duration_ms
        FROM spans WHERE {filt}
        ORDER BY duration_ms DESC LIMIT 3
        "#
    );
    let slowest_instances = rows_to_json(&conn, &slowest_sql)?;

    let children_sql = format!(
        r#"
        SELECT p.category, p.name, COUNT(*) AS count,
               ROUND(SUM(c.duration_ms), 2) AS total_ms,
               ROUND(100.0 * SUM(c.duration_ms) / NULLIF((SELECT SUM(duration_ms) FROM spans WHERE {filt}), 0), 2) AS pct
        FROM spans c
        JOIN spans p ON c.parent_id = p.span_id
        WHERE p.name = {name} {cat}
        GROUP BY p.category, p.name
        ORDER BY total_ms DESC
        LIMIT 10
        "#,
        name = sql_quote(span_name),
        cat = category.map(|c| format!("AND p.category = {}", sql_quote(c))).unwrap_or_default()
    );
    let children = rows_to_json(&conn, &children_sql).unwrap_or_default();

    let result = json!({
        "span_name": span_name,
        "category": category,
        "stats": stats,
        "slowest_instances": slowest_instances,
        "top_children": children,
    });
    Ok(clamp_json(&result, 8192))
}

pub fn correlate_metric_spike(
    db_path: &str,
    metric_type: &str,
    window_ms: Option<f64>,
) -> Result<String> {
    let conn = open_readonly(db_path)?;
    let w = window_ms.unwrap_or(1000.0).clamp(100.0, 10000.0);
    let (col, direction) = match metric_type {
        "cpu" => ("process_cpu_pct", "peak"),
        "memory" => ("memory_rss_mb", "peak"),
        "fps" => ("fps", "drop"),
        "gpu" => ("gpu_time_ms", "peak"),
        _ => return Ok(json!({"error": "不支持的 metric_type"}).to_string()),
    };
    let order = if direction == "peak" { "DESC" } else { "ASC" };
    let spike_sql = format!(
        "SELECT bucket_ms, pid, ROUND({col}, 3) AS value FROM system_metrics WHERE {col} IS NOT NULL ORDER BY {col} {order} LIMIT 1"
    );
    let spike = rows_to_json(&conn, &spike_sql)?.into_iter().next();
    let Some(spike) = spike else {
        return Ok(clamp_json(&json!({
            "metric_type": metric_type,
            "error": format!("指标 {metric_type} 无数据或未采集")
        }), 8192));
    };
    let bucket = spike.get("bucket_ms").and_then(|v| v.as_i64()).unwrap_or(0) as f64;
    let center = bucket + 50.0;
    let from = (center - w).max(0.0);
    let to = center + w * 0.5;

    let spans_sql = format!(
        r#"
        SELECT category, name, thread_name, ROUND(start_ms, 2) AS start_ms, ROUND(duration_ms, 2) AS duration_ms
        FROM spans
        WHERE start_ms <= {to:.3} AND (start_ms + duration_ms) >= {from:.3}
        ORDER BY duration_ms DESC LIMIT 15
        "#
    );
    let related_spans = rows_to_json(&conn, &spans_sql).unwrap_or_default();

    let counters_sql = format!(
        r#"
        SELECT ts_ms, category, name, value
        FROM counters
        WHERE ts_ms BETWEEN {from:.3} AND {to:.3}
        ORDER BY ts_ms LIMIT 15
        "#
    );
    let related_counters = rows_to_json(&conn, &counters_sql).unwrap_or_default();

    let stacks_sql = format!(
        r#"
        WITH top_stacks AS (
            SELECT stack_hash, COUNT(*) AS samples
            FROM cpu_samples
            WHERE ts_ms BETWEEN {from:.3} AND {to:.3}
            GROUP BY stack_hash ORDER BY samples DESC LIMIT 5
        )
        SELECT t.stack_hash, t.samples,
               LIST(c.module_name || '!' || c.symbol_name ORDER BY c.depth) AS stack_frames
        FROM top_stacks t JOIN callstacks c ON c.stack_hash = t.stack_hash
        GROUP BY t.stack_hash, t.samples ORDER BY t.samples DESC
        "#
    );
    let related_stacks = rows_to_json(&conn, &stacks_sql).unwrap_or_default();

    let result = json!({
        "metric_type": metric_type,
        "spike": spike,
        "related_window_ms": {"from": from, "to": to},
        "related_spans": related_spans,
        "related_counters": related_counters,
        "related_callstacks": related_stacks,
    });
    Ok(clamp_json(&result, 8192))
}

pub fn compare_traces(baseline_db: &str, target_db: &str) -> Result<String> {
    let base_summary = get_trace_summary(baseline_db)?;
    let target_summary = get_trace_summary(target_db)?;
    let base_conn = open_readonly(baseline_db)?;
    let target_conn = open_readonly(target_db)?;

    let fetch_stats = |conn: &Connection| -> Result<HashMap<(String, String), (f64, f64, f64, u64)>> {
        let rows = rows_to_json(
            conn,
            r#"
            SELECT category, name,
                   AVG(duration_ms) AS avg_ms,
                   quantile_cont(duration_ms, 0.95) AS p95_ms,
                   SUM(duration_ms) AS total_ms,
                   COUNT(*) AS cnt
            FROM spans GROUP BY category, name
            "#,
        )?;
        let mut map = HashMap::new();
        for r in rows {
            let obj = r.as_object().cloned().unwrap_or_default();
            let category = obj.get("category").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = obj.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let avg = obj.get("avg_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let p95 = obj.get("p95_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let total = obj.get("total_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let cnt = obj.get("cnt").and_then(|v| v.as_u64()).unwrap_or(0);
            map.insert((category, name), (avg, p95, total, cnt));
        }
        Ok(map)
    };
    let base_stats = fetch_stats(&base_conn)?;
    let target_stats = fetch_stats(&target_conn)?;

    let mut deltas = Vec::new();
    for (key, (t_avg, t_p95, t_total, t_cnt)) in &target_stats {
        if let Some((b_avg, b_p95, b_total, b_cnt)) = base_stats.get(key) {
            let p95_change_pct = if *b_p95 > 0.0 {
                (*t_p95 - *b_p95) / *b_p95 * 100.0
            } else if *t_p95 > 0.0 {
                100.0
            } else {
                0.0
            };
            let avg_change_pct = if *b_avg > 0.0 {
                (*t_avg - *b_avg) / *b_avg * 100.0
            } else if *t_avg > 0.0 {
                100.0
            } else {
                0.0
            };
            let abs_p95_diff = (*t_p95 - *b_p95).abs();
            if p95_change_pct.abs() >= 10.0 || abs_p95_diff > 2.0 || avg_change_pct.abs() >= 10.0 {
                deltas.push(json!({
                    "category": key.0,
                    "name": key.1,
                    "baseline_p95_ms": round2(*b_p95),
                    "target_p95_ms": round2(*t_p95),
                    "p95_change_pct": round2(p95_change_pct),
                    "baseline_avg_ms": round2(*b_avg),
                    "target_avg_ms": round2(*t_avg),
                    "avg_change_pct": round2(avg_change_pct),
                    "baseline_total_ms": round2(*b_total),
                    "target_total_ms": round2(*t_total),
                    "baseline_count": b_cnt,
                    "target_count": t_cnt,
                }));
            }
        } else {
            deltas.push(json!({
                "category": key.0,
                "name": key.1,
                "status": "only_in_target",
                "target_p95_ms": round2(*t_p95),
                "target_avg_ms": round2(*t_avg),
                "target_count": t_cnt,
            }));
        }
    }
    for (key, (b_avg, b_p95, b_total, b_cnt)) in &base_stats {
        if !target_stats.contains_key(key) {
            deltas.push(json!({
                "category": key.0,
                "name": key.1,
                "status": "only_in_baseline",
                "baseline_p95_ms": round2(*b_p95),
                "baseline_avg_ms": round2(*b_avg),
                "baseline_count": b_cnt,
                "baseline_total_ms": round2(*b_total),
            }));
        }
    }
    deltas.sort_by(|a, b| {
        let ap = a.get("p95_change_pct").and_then(|v| v.as_f64()).unwrap_or(0.0).abs();
        let bp = b.get("p95_change_pct").and_then(|v| v.as_f64()).unwrap_or(0.0).abs();
        bp.partial_cmp(&ap).unwrap_or(std::cmp::Ordering::Equal)
    });
    deltas.truncate(30);

    let delta_hot = |a: &Vec<HotFunction>, b: &Vec<HotFunction>| -> Vec<Value> {
        let mut out = Vec::new();
        for x in a {
            let key = format!("{}!{}", x.module, x.symbol);
            if !b.iter().any(|y| format!("{}!{}", y.module, y.symbol) == key) {
                out.push(json!({"module": x.module, "symbol": x.symbol, "samples": x.samples, "status": "only_in_baseline"}));
            }
        }
        for x in b {
            let key = format!("{}!{}", x.module, x.symbol);
            if !a.iter().any(|y| format!("{}!{}", y.module, y.symbol) == key) {
                out.push(json!({"module": x.module, "symbol": x.symbol, "samples": x.samples, "status": "only_in_target"}));
            }
        }
        out
    };
    let hot_function_changes = delta_hot(&base_summary.top_hot_functions, &target_summary.top_hot_functions);

    let result = json!({
        "baseline": {"source_file": base_summary.source_file, "duration_ms": base_summary.duration_ms, "global_metrics": base_summary.global_metrics},
        "target": {"source_file": target_summary.source_file, "duration_ms": target_summary.duration_ms, "global_metrics": target_summary.global_metrics},
        "span_deltas": deltas,
        "hot_function_changes": hot_function_changes,
    });
    Ok(clamp_json(&result, 8192))
}

pub fn run_readonly_sql(db_path: &str, sql: &str) -> Result<String> {
    let cleaned = sql.trim().trim_end_matches(';').trim();
    if cleaned.is_empty() {
        anyhow::bail!("SQL 不能为空");
    }
    if cleaned.contains(';') {
        anyhow::bail!("仅允许单条只读 SQL 语句（禁止分号多语句）");
    }
    let lower = cleaned.to_lowercase();
    if !(lower.starts_with("select") || lower.starts_with("with")) {
        anyhow::bail!("仅允许 SELECT 或 WITH 开头的只读查询");
    }
    for forbidden in [
        "insert ", "update ", "delete ", "drop ", "create ", "alter ", "copy ", "attach ",
        "detach ", "install ", "load ", "pragma ", "set ", "export ", "import ", "call ",
        "read_csv", "read_parquet", "read_json", "glob(", "httpfs", "http://", "https://",
        "system(", "system_",
    ] {
        if lower.contains(forbidden) {
            anyhow::bail!("检测到不允许的只读查询关键字: {forbidden}");
        }
    }
    let conn = open_readonly(db_path)?;
    let wrapped = format!("SELECT * FROM ({cleaned}) AS _q LIMIT 50");
    let rows = rows_to_json(&conn, &wrapped)?;
    let result = json!({
        "row_count": rows.len(),
        "rows": rows,
    });
    Ok(clamp_json(&result, 8192))
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
