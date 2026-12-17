//! 生成合成的测试 Trace（MockTraceBuilder），供无真实录制时联调前端与 AI 工具。
use crate::storage::models::*;
use anyhow::Result;
use std::collections::HashMap;

pub fn build_mock_trace(target_fps: f64) -> ParsedTrace {
    let target_fps = if target_fps > 1.0 { target_fps } else { 60.0 };
    let budget = 1000.0 / target_fps;
    let pid = 4242u32;
    let main_tid = 4242u32;
    let worker_tid = 4260u32;
    let duration = 8000.0;
    let mut spans = Vec::new();
    let mut span_id = 0i64;
    let mut add_span = |spans: &mut Vec<ParsedSpan>, tid: u32, category: &str, name: &str, start: f64, dur: f64, parent: Option<i64>| -> i64 {
        span_id += 1;
        spans.push(ParsedSpan {
            span_id,
            parent_id: parent,
            pid,
            tid,
            span_type: "sync".into(),
            cookie: None,
            category: category.into(),
            name: name.into(),
            thread_name: if tid == main_tid { "MockApp!MainThread".into() } else { "MockApp!WorkerThread".into() },
            start_ms: start,
            duration_ms: dur,
            cpu_time_ms: None,
            wait_time_ms: None,
        });
        span_id
    };

    // 帧序列：每 budget 一帧，在 3000ms 制造 250ms Sleep 阻塞、在 6000ms 制造 120ms CPU 计算
    let mut frame_i = 0i64;
    loop {
        let t = frame_i as f64 * budget;
        if t >= duration - 20.0 {
            break;
        }
        let dur = if (t - 3000.0).abs() < 0.01 {
            250.0
        } else if (t - 6000.0).abs() < 0.01 {
            120.0
        } else {
            budget + if frame_i % 17 == 0 { 3.5 } else { 0.3 }
        };
        let frame_id = add_span(&mut spans, main_tid, "Render", "PresentFrame", t, dur, None);
        if dur > 200.0 {
            add_span(&mut spans, main_tid, "IO", "SleepBlocked", t + 5.0, dur - 10.0, Some(frame_id));
            add_span(&mut spans, main_tid, "Render", "LayoutTree", t + 2.0, 8.0, Some(frame_id));
        } else if dur > 100.0 {
            add_span(&mut spans, main_tid, "Compute", "ParseLargeDocument", t + 3.0, dur - 8.0, Some(frame_id));
        }
        frame_i += 1;
    }
    // 后台工作线程 span + 异步 span
    add_span(&mut spans, worker_tid, "Network", "HttpRequest", 2000.0, 320.0, None);
    add_span(&mut spans, worker_tid, "Network", "ParseResponse", 2320.0, 60.0, None);
    span_id += 1;
    spans.push(ParsedSpan {
        span_id,
        parent_id: None,
        pid,
        tid: worker_tid,
        span_type: "async".into(),
        cookie: Some(42),
        category: "Async".into(),
        name: "DecodeImage".into(),
        thread_name: "MockApp!WorkerThread".into(),
        start_ms: 4000.0,
        duration_ms: 85.0,
        cpu_time_ms: None,
        wait_time_ms: None,
    });

    // 线程调度切片：用简化方式生成，使卡顿区间有 Running 与 Sleep/Blocked 状态
    let mut states = Vec::new();
    for (pid_span_idx, s) in spans.iter().enumerate() {
        let _ = pid_span_idx;
        if s.tid != main_tid {
            continue;
        }
        let start = s.start_ms;
        let end = s.start_ms + s.duration_ms;
        let mut cursor = start;
        if s.name == "SleepBlocked" {
            states.push(ParsedThreadState {
                pid,
                tid: main_tid,
                start_ms: cursor,
                duration_ms: s.duration_ms,
                state: "IO".into(),
                wait_reason: "WrQueue".into(),
                cpu_core: 0,
            });
        } else if s.category == "Compute" {
            states.push(ParsedThreadState {
                pid,
                tid: main_tid,
                start_ms: cursor,
                duration_ms: s.duration_ms,
                state: "Running".into(),
                wait_reason: String::new(),
                cpu_core: 0,
            });
        } else {
            // 运行 30% + 睡眠 70%
            let run = s.duration_ms * 0.3;
            if run > 0.0 {
                states.push(ParsedThreadState {
                    pid,
                    tid: main_tid,
                    start_ms: cursor,
                    duration_ms: run,
                    state: "Running".into(),
                    wait_reason: String::new(),
                    cpu_core: 0,
                });
                cursor += run;
            }
            if end > cursor {
                states.push(ParsedThreadState {
                    pid,
                    tid: main_tid,
                    start_ms: cursor,
                    duration_ms: end - cursor,
                    state: "Sleep".into(),
                    wait_reason: "WrUserRequest".into(),
                    cpu_core: 0,
                });
            }
        }
    }

    // 计数器
    let mut counters = Vec::new();
    let mut tc: f64 = 0.0;
    let mut mem = 420.0;
    while tc < duration {
        mem += if (tc - 4500.0) >= 0.0 && (tc - 4500.0) < 200.0 { 6.0 } else { -0.2 };
        counters.push(ParsedCounter {
            ts_ms: tc,
            pid,
            tid: main_tid,
            category: "Memory".into(),
            name: "RssMb".into(),
            value: mem,
        });
        let gpu = if (tc - 3000.0).abs() < 300.0 { 18000.0 } else { 4200.0 };
        counters.push(ParsedCounter {
            ts_ms: tc,
            pid,
            tid: main_tid,
            category: "GPU".into(),
            name: "FrameGpuTimeUs".into(),
            value: gpu,
        });
        tc += 100.0;
    }

    // 采样调用栈
    let mut callstacks = Vec::new();
    let stacks: Vec<(i64, Vec<SymbolFrame>)> = vec![
        (
            1001,
            vec![
                SymbolFrame { module: "mockapp.exe".into(), symbol: "ParseLargeDocument".into(), address: "0x140012340".into() },
                SymbolFrame { module: "mockapp.exe".into(), symbol: "RenderFrame".into(), address: "0x140010000".into() },
                SymbolFrame { module: "mockapp.exe".into(), symbol: "main".into(), address: "0x140001000".into() },
            ],
        ),
        (
            1002,
            vec![
                SymbolFrame { module: "mockapp.exe".into(), symbol: "LayoutTree".into(), address: "0x140022340".into() },
                SymbolFrame { module: "mockapp.exe".into(), symbol: "RenderFrame".into(), address: "0x140010000".into() },
            ],
        ),
        (
            1003,
            vec![
                SymbolFrame { module: "mocklib.dll".into(), symbol: "JsonTokenizer::next".into(), address: "0x180012340".into() },
                SymbolFrame { module: "mockapp.exe".into(), symbol: "ParseLargeDocument".into(), address: "0x140012400".into() },
            ],
        ),
    ];
    for (id, frames) in &stacks {
        callstacks.push((*id, frames.clone()));
    }
    let mut samples = Vec::new();
    let mut sid = 0i64;
    let mut ts: f64 = 0.0;
    while ts < duration {
        if ts >= 5980.0 && ts <= 6130.0 {
            for _ in 0..6 {
                sid += 1;
                samples.push(ParsedSample {
                    sample_id: sid,
                    ts_ms: ts,
                    pid,
                    tid: main_tid,
                    cpu_core: 1,
                    weight: 1.0,
                    stack_id: 1001,
                    stack: Vec::new(),
                });
            }
        } else if (ts % 47.0) < 1.0 {
            sid += 1;
            samples.push(ParsedSample {
                sample_id: sid,
                ts_ms: ts,
                pid,
                tid: main_tid,
                cpu_core: 0,
                weight: 1.0,
                stack_id: if sid % 3 == 0 { 1003 } else { 1002 },
                stack: Vec::new(),
            });
        }
        ts += 17.0;
    }
    // 同步 frames 到 samples（保持 stack 字段可选为空）

    // 系统指标
    let mut metrics = Vec::new();
    let mut b = 0;
    while (b as f64) * 100.0 < duration {
        let bs = b as f64 * 100.0;
        let jank = (bs - 3000.0).abs() < 300.0 || (bs - 6000.0).abs() < 200.0;
        metrics.push(ParsedSystemMetric {
            bucket_ms: bs as i64,
            pid,
            process_cpu_pct: Some(if (bs - 6000.0).abs() < 200.0 { 95.0 } else if jank { 22.0 } else { 8.0 }),
            memory_rss_mb: Some(420.0 + (bs / 100.0) * 0.8),
            gpu_time_ms: Some(if jank { 12.0 } else { 4.2 }),
            fps: Some(if jank { 24.0 } else { target_fps }),
        });
        b += 1;
    }

    // 帧卡顿记录
    let mut frame_janks = Vec::new();
    let mut fid = 0i64;
    for s in &spans {
        if s.category == "Render" && s.name == "PresentFrame" && s.duration_ms > 2.0 * budget {
            fid += 1;
            let level = if s.duration_ms > 6.0 * budget || s.duration_ms > 100.0 { "Severe" } else { "Moderate" };
            frame_janks.push(ParsedFrameJank {
                frame_id: fid,
                pid,
                start_ms: s.start_ms,
                duration_ms: s.duration_ms,
                budget_ms: budget,
                dropped_frames: (s.duration_ms / budget - 1.0).max(0.0),
                jank_level: level.into(),
            });
        }
    }

    let threads = vec![
        ParsedThread {
            pid,
            tid: main_tid,
            process_name: "MockApp".into(),
            thread_name: "MockApp!MainThread".into(),
            is_main: true,
        },
        ParsedThread {
            pid,
            tid: worker_tid,
            process_name: "MockApp".into(),
            thread_name: "MockApp!WorkerThread".into(),
            is_main: false,
        },
    ];

    // 给 spans 填充 CPU/Wait 时间（简化：Compute/Sync 部分见上）
    for s in &mut spans {
        if s.name == "SleepBlocked" || s.name == "HttpRequest" {
            s.cpu_time_ms = Some(s.duration_ms * 0.02);
            s.wait_time_ms = Some(s.duration_ms * 0.98);
        } else if s.name == "ParseLargeDocument" {
            s.cpu_time_ms = Some(s.duration_ms * 0.95);
            s.wait_time_ms = Some(s.duration_ms * 0.05);
        } else {
            s.cpu_time_ms = Some(s.duration_ms * 0.4);
            s.wait_time_ms = Some(s.duration_ms * 0.6);
        }
    }

    let mut meta = HashMap::new();
    meta.insert("trace_kind".into(), "mock".into());

    ParsedTrace {
        platform: "windows".into(),
        app_name: "MockApp (示例数据)".into(),
        cpu_cores: 8,
        duration_ms: duration,
        target_fps,
        has_sched_data: true,
        has_cpu_samples: true,
        source_file: "mock://PerfAnalyzerMock".into(),
        meta,
        threads,
        spans,
        counters,
        thread_states: states,
        samples,
        callstacks,
        system_metrics: metrics,
        frame_janks,
        notes: vec![
            "当前为示例数据（Mock），用于验证界面与 AI 诊断链路；请导入真实 .etl/.trace 文件以获得真实归因。".into(),
        ],
    }
}

pub fn build_and_store_mock(
    db_path: &str,
    target_fps: f64,
) -> Result<ImportResult> {
    let trace = build_mock_trace(target_fps);
    crate::storage::db::write_parsed_trace(db_path, &trace)?;
    let conn = crate::storage::db::open_readwrite(db_path)?;
    let summary = crate::storage::queries::compute_and_cache_summary(&conn, &trace.source_file)?;
    drop(conn);
    Ok(ImportResult {
        db_path: db_path.to_string(),
        source_path: trace.source_file.clone(),
        summary,
    })
}


