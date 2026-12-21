//! Android / Linux `.pftrace` 与 HarmonyOS `.htrace` 解析器：
//!
//! 统一通过 Perfetto 官方 `trace_processor_shell` Sidecar 加载 trace 并执行标准化 SQL，
//! 提取 `slice`（业务打点 Span）、`thread_state`/`sched`（调度状态）、`counter`（计数器）、
//! `perf_sample` + `stack_profile_*`（CPU 采样调用栈）等数据，映射为统一的 `ParsedTrace`。
//!
//! 平台差异：
//! - Android `.pftrace`：业务打点来自 atrace（`[category] name` 同步区间 / atrace async 区间 /
//!   trace_marker 写入的 `C|pid|name|value` 计数器）；CPU 采样来自 `linux.perf`（perf_sample）。
//! - HarmonyOS `.htrace`：Hitrace 文本或二进制 ftrace 格式；`tracing_mark_write` 中的
//!   `B|pid|name` / `E|pid` 同步区间、`S|pid|name|id` / `F|pid|name|id` 异步区间、`C|pid|name|value`
//!   计数器，名称多带 HiTrace 的 `H:...|I30` 后缀需清洗。
//!
//! 解析器把 trace_processor 输出为 CSV（每段结果前带 SELECT 哨兵列）并按顺序解析，
//! 避免多次加载 trace 带来的性能开销。

use crate::storage::models::*;
use anyhow::{anyhow, bail, Context, Result};
use regex::RegexBuilder;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct ParseOptions {
    pub target_fps: Option<f64>,
    pub target_pid: Option<u32>,
    /// 进程名正则过滤（多个正则之间为 OR，不区分大小写）；为空表示不过滤。
    pub process_name_patterns: Vec<String>,
    /// 可选的 unstripped .so / 符号目录，用于对 perf_sample 中未符号化地址做离线还原。
    pub symbol_paths: Vec<String>,
    /// 可选的 llvm-symbolizer 可执行文件路径；为空时自动探测。
    pub llvm_symbolizer: Option<String>,
}

/// 解析器入口：根据文件扩展名/内容自动识别 Android（pftrace）或 HarmonyOS（htrace）。
pub fn parse_perfetto_trace<F: FnMut(&str, f64, &str)>(
    source: &Path,
    opts: &ParseOptions,
    mut progress: F,
) -> Result<ParsedTrace> {
    if !source.exists() {
        bail!("找不到 Trace 文件：{}", source.display());
    }
    let is_dir = source.is_dir();
    if is_dir {
        bail!("不支持的 Trace 类型：{} 是目录，请选择 .pftrace / .htrace 文件。", source.display());
    }
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    // `.ftrace` / `.htrace` 来自 HarmonyOS hitrace；`.pftrace` / `.perfetto-trace` 来自 Android。
    let platform_hint = if ext == "htrace" || ext == "ftrace" {
        "harmony"
    } else {
        "android"
    };
    parse_with_platform(source, platform_hint, opts, &mut progress)
}

/// 解析指定平台的 trace（测试可直接指定 platform）。
pub fn parse_with_platform<F: FnMut(&str, f64, &str)>(
    source: &Path,
    platform_hint: &str,
    opts: &ParseOptions,
    progress: &mut F,
) -> Result<ParsedTrace> {
    let tp = find_trace_processor().ok_or_else(|| {
        anyhow!(
            "未找到 trace_processor_shell Sidecar：请将对应平台的 trace_processor_shell 放入 src-tauri/binaries/ 或设置 PA_TRACE_PROCESSOR 环境变量。"
        )
    })?;

    progress("parsing", 0.05, "启动 trace_processor_shell 加载 Trace...");
    let csv = run_sql_script(&tp, source, SCRIPT_SQL)?;
    progress("parsing", 0.35, "解析切片、线程状态与计数器...");
    let parsed = parse_script_output(&csv, platform_hint, opts)?;
    progress("finalizing", 0.85, "生成摘要指标...");
    Ok(parsed)
}

/// 定位 trace_processor_shell：环境变量 PA_TRACE_PROCESSOR > 同目录 binaries/ > 可执行文件旁。
pub fn find_trace_processor() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PA_TRACE_PROCESSOR") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    // 1) 当前可执行文件所在目录（打包后 Sidecar 位于应用资源目录）
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("trace_processor_shell"));
            candidates.push(dir.join(format!("trace_processor_shell{}", std::env::consts::EXE_SUFFIX)));
            // 扫描同目录（打包时 sidecar 可能带 target triple 后缀）。
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    if e.file_name().to_string_lossy().starts_with("trace_processor_shell") {
                        candidates.push(e.path());
                    }
                }
            }
            // Linux deb / AppImage：/usr/lib/<package_name>/binaries/（Tauri resource_dir 布局）。
            if cfg!(target_os = "linux") {
                if let Some(prefix) = dir.parent() {
                    for pkg in ["perfanalyzer", "PerfAnalyzer"] {
                        let d = prefix.join("lib").join(pkg).join("binaries");
                        candidates.push(d.join("trace_processor_shell"));
                        if let Ok(rd) = std::fs::read_dir(&d) {
                            for e in rd.flatten() {
                                let name = e.file_name().to_string_lossy().to_string();
                                if name.starts_with("trace_processor_shell") {
                                    candidates.push(e.path());
                                }
                            }
                        }
                    }
                }
            }
            // macOS .app bundle：Contents/MacOS/<exe> 与 Contents/Resources/（含 binaries 子目录）。
            if let Some(contents) = dir.parent() {
                for rel in ["Resources", "resources"] {
                    let res_dir = contents.join(rel);
                    let mut dirs = vec![res_dir.clone(), res_dir.join("binaries")];
                    // 再扫一层（例如 Resources/resources/...），兼容不同打包布局。
                    for sub in ["resources", "sidecar"] {
                        dirs.push(res_dir.join(sub));
                        dirs.push(res_dir.join(sub).join("binaries"));
                    }
                    for d in dirs {
                        candidates.push(d.join("trace_processor_shell"));
                        if let Ok(rd) = std::fs::read_dir(&d) {
                            for e in rd.flatten() {
                                let name = e.file_name().to_string_lossy().to_string();
                                if name.starts_with("trace_processor_shell") {
                                    candidates.push(e.path());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // 2) 仓库内 src-tauri/binaries（开发态 cargo run / 测试）
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    candidates.push(manifest.join("binaries").join("trace_processor_shell-aarch64-apple-darwin"));
    candidates.push(manifest.join("binaries").join("trace_processor_shell"));
    candidates.push(manifest.join("binaries").join("trace_processor_shell-x86_64-apple-darwin"));
    candidates.push(manifest.join("binaries").join("trace_processor_shell.exe"));
    candidates.push(manifest.join("binaries").join("trace_processor_shell-x86_64-pc-windows-msvc.exe"));
    if let Ok(rd) = std::fs::read_dir(manifest.join("binaries")) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("trace_processor_shell") || name.starts_with("trace_processor_shell") {
                candidates.push(e.path());
            }
        }
    }
    // 3) PATH
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            candidates.push(dir.join("trace_processor_shell"));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 通过 stdin 传入 SQL 脚本、stdout 收集 CSV 输出。使用 `--no-agent --format csv --no-progress`。
fn run_sql_script(tp: &Path, trace: &Path, sql: &str) -> Result<String> {
    let mut child = Command::new(tp)
        .args([
            "query",
            "--no-progress",
            "--no-agent",
            "--format",
            "csv",
            "-f",
            "-",
        ])
        .arg(trace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("启动 trace_processor_shell 失败：{}", tp.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        stdin
            .write_all(sql.as_bytes())
            .context("写入 trace_processor SQL 脚本失败")?;
        // stdin 在此作用域结束后关闭，trace_processor 才会执行 -f -。
    }
    // 必须并行读取 stdout/stderr，否则大 CSV 会写满管道缓冲区导致 trace_processor 阻塞。
    let mut out_reader = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let mut err_reader = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    // 等待并限制最长 10 分钟（大 trace 解析可能较慢）。
    let deadline = Instant::now() + Duration::from_secs(600);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = out_reader.take() { let _ = h.join(); }
                    if let Some(h) = err_reader.take() { let _ = h.join(); }
                    bail!("trace_processor_shell 执行超时（超过 10 分钟）");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => bail!("等待 trace_processor_shell 退出失败：{e}"),
        }
    };
    let stdout = out_reader
        .take()
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let stderr = err_reader
        .take()
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    if !status.success() {
        let tail: String = stderr
            .lines()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        bail!("trace_processor_shell 执行失败（退出码 {}）：\n{}", status.code().unwrap_or(-1), tail);
    }
    if stdout.trim().is_empty() {
        bail!("trace_processor 未返回任何数据（stderr：{}）", stderr.trim());
    }
    Ok(stdout)
}

// ---------------------------------------------------------------------------
// SQL 脚本约定了固定顺序与哨兵表头，便于流式切分
// ---------------------------------------------------------------------------

const SCRIPT_SQL: &str = r#"
SELECT '__PA_BOUNDS__' AS marker;
SELECT COALESCE(CAST(start_ts AS VARCHAR), '') AS start_ts,
       COALESCE(CAST(end_ts AS VARCHAR), '') AS end_ts
FROM trace_bounds;
SELECT '__PA_PROCESSES__' AS marker;
SELECT p.upid AS upid, p.pid AS pid,
       COALESCE(hex(p.name), '') AS pname_hex,
       COALESCE(hex(p.cmdline), '') AS cmdline_hex
FROM process p;
SELECT '__PA_THREADS__' AS marker;
SELECT t.utid AS utid, t.tid AS tid, t.upid AS upid,
       COALESCE(hex(t.name), '') AS tname_hex,
       CASE WHEN t.is_main_thread THEN 1 ELSE 0 END AS is_main
FROM thread t;
SELECT '__PA_SLICES__' AS marker;
WITH SDK AS (
  SELECT s.id AS slice_id, s.ts AS ts, s.dur AS dur, s.name AS name, s.parent_id AS parent_id,
         s.track_id AS track_id, tr.type AS track_type,
         COALESCE(tt.utid, 0) AS utid,
         COALESCE(t.upid, tr.upid, 0) AS upid,
         COALESCE(t.tid, 0) AS tid,
         COALESCE((SELECT a.int_value FROM args a WHERE a.arg_set_id = s.arg_set_id AND a.key = 'cookie' LIMIT 1), -1) AS cookie
  FROM slice s
  JOIN __intrinsic_track tr ON tr.id = s.track_id
  LEFT JOIN thread_track tt ON tt.id = s.track_id
  LEFT JOIN thread t ON t.utid = tt.utid
  WHERE s.dur > 0
    AND tr.type IN ('thread_execution', 'atrace_async_slice')
    AND ( (s.name GLOB '[[]*') OR (s.name GLOB 'H:*') )
    AND NOT (s.name GLOB 'H:UV_TRACE*')
)
SELECT slice_id, ts, dur, hex(name) AS name_hex, COALESCE(parent_id, -1) AS parent_id,
       track_id, hex(track_type) AS track_type_hex, utid, upid, tid, cookie
FROM SDK
ORDER BY ts;
SELECT '__PA_STATES__' AS marker;
SELECT ts.ts AS ts, ts.dur AS dur, COALESCE(hex(ts.state), '') AS state_hex,
       COALESCE(ts.cpu, -1) AS cpu, COALESCE(hex(ts.blocked_function), '') AS blocked_hex,
       ts.utid AS utid, t.tid AS tid, t.upid AS upid, p.pid AS pid
FROM thread_state ts
JOIN thread t ON t.utid = ts.utid
JOIN process p ON p.upid = t.upid
WHERE ts.dur > 0;
SELECT '__PA_COUNTERS__' AS marker;
SELECT c.ts AS ts, c.value AS value, COALESCE(hex(tr.name), '') AS name_hex,
       COALESCE(tr.upid, 0) AS upid, COALESCE(tr.utid, 0) AS utid
FROM counter c
JOIN __intrinsic_track tr ON tr.id = c.track_id
WHERE tr.name IS NOT NULL;
SELECT '__PA_PERF__' AS marker;
SELECT ps.id AS sample_id, ps.ts AS ts, ps.cpu AS cpu, COALESCE(ps.callsite_id, -1) AS callsite_id,
       ps.utid AS utid, t.tid AS tid, t.upid AS upid, COALESCE(hex(ps.cpu_mode), '') AS mode_hex
FROM perf_sample ps
JOIN thread t ON t.utid = ps.utid;
SELECT '__PA_FRAMES__' AS marker;
SELECT f.id AS frame_id, COALESCE(hex(f.name), '') AS name_hex, f.rel_pc AS rel_pc,
       f.mapping AS mapping_id, m.name AS map_name_hex, COALESCE(m.exact_offset, 0) AS exact_offset,
       COALESCE(m.start_offset, 0) AS start_offset, m.load_bias AS load_bias
FROM stack_profile_frame f
LEFT JOIN stack_profile_mapping m ON m.id = f.mapping;
SELECT '__PA_CALLSITES__' AS marker;
SELECT c.id AS callsite_id, c.depth AS depth, COALESCE(c.parent_id, -1) AS parent_id, c.frame_id AS frame_id
FROM stack_profile_callsite c;
SELECT '__PA_DONE__' AS marker;
SELECT 1 AS done;
"#;

// ---------------------------------------------------------------------------
// CSV 解析（trace_processor 的 CSV 输出：逗号分隔，字符串用双引号包裹但内部引号不转义，
// 字段内可包含换行。因此需要按引号状态解析，并按哨兵结构分块）。
// ---------------------------------------------------------------------------

fn split_csv_records(text: &str) -> Vec<Vec<String>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut cur_record: Vec<String> = Vec::new();
    let mut cur_field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                // trace_processor 在字段内部不转义双引号；仅当引号后为分隔符（, 或 \n）时才视为字段结束。
                match chars.peek() {
                    Some(',') => {
                        in_quotes = false;
                        cur_record.push(std::mem::take(&mut cur_field));
                        chars.next();
                    }
                    Some('\n') => {
                        in_quotes = false;
                        cur_record.push(std::mem::take(&mut cur_field));
                        records.push(std::mem::take(&mut cur_record));
                        chars.next();
                    }
                    Some('\r') => {
                        in_quotes = false;
                        cur_record.push(std::mem::take(&mut cur_field));
                        chars.next();
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        records.push(std::mem::take(&mut cur_record));
                    }
                    None => {
                        in_quotes = false;
                        cur_record.push(std::mem::take(&mut cur_field));
                        records.push(std::mem::take(&mut cur_record));
                    }
                    Some(_) => {
                        cur_field.push(ch);
                    }
                }
            } else {
                cur_field.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            cur_record.push(std::mem::take(&mut cur_field));
        } else if ch == '\n' {
            cur_record.push(std::mem::take(&mut cur_field));
            if !(cur_record.len() == 1 && cur_record[0].is_empty()) {
                records.push(std::mem::take(&mut cur_record));
            } else {
                cur_record.clear();
            }
        } else if ch == '\r' {
            // 忽略
        } else {
            cur_field.push(ch);
        }
    }
    if !cur_field.is_empty() || !cur_record.is_empty() {
        cur_record.push(cur_field);
        records.push(cur_record);
    }
    records
}

fn decode_hex(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() || t == "[NULL]" {
        return String::new();
    }
    let bytes: Option<Vec<u8>> = (0..t.len())
        .step_by(2)
        .map(|i| {
            if i + 2 <= t.len() {
                u8::from_str_radix(&t[i..i + 2], 16).ok()
            } else {
                None
            }
        })
        .collect();
    match bytes {
        Some(b) => String::from_utf8_lossy(&b).trim_end_matches('\0').to_string(),
        None => t.to_string(),
    }
}

fn parse_i64(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() || t == "[NULL]" {
        return None;
    }
    t.parse::<i64>().ok()
}

fn parse_f64(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t == "[NULL]" {
        return None;
    }
    t.parse::<f64>().ok()
}

fn parse_i32(s: &str) -> i32 {
    parse_i64(s).map(|v| v as i32).unwrap_or(-1)
}

fn parse_u32(s: &str) -> u32 {
    parse_i64(s).unwrap_or(0).max(0) as u32
}

// ---------------------------------------------------------------------------
// 数据块
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct RawProcess {
    upid: u32,
    pid: u32,
    name: String,
    cmdline: String,
}

#[derive(Debug, Default)]
struct RawThread {
    utid: u32,
    tid: u32,
    upid: u32,
    name: String,
    is_main: bool,
}

#[derive(Debug, Default, Clone)]
struct RawSlice {
    slice_id: i64,
    ts_ns: i64,
    dur_ns: i64,
    name: String,
    parent_id: i64,
    #[allow(dead_code)]
    track_id: i64,
    track_type: String,
    #[allow(dead_code)]
    utid: u32,
    upid: u32,
    tid: u32,
    cookie: i64,
}

#[derive(Debug, Default, Clone)]
struct RawState {
    ts_ns: i64,
    dur_ns: i64,
    state: String,
    cpu: i32,
    blocked: String,
    #[allow(dead_code)]
    utid: u32,
    tid: u32,
    #[allow(dead_code)]
    upid: u32,
    pid: u32,
}

#[derive(Debug, Default, Clone)]
struct RawCounter {
    ts_ns: i64,
    value: f64,
    name: String,
    upid: u32,
    utid: u32,
}

#[derive(Debug, Default, Clone)]
struct RawPerfSample {
    #[allow(dead_code)]
    sample_id: i64,
    ts_ns: i64,
    cpu: i32,
    callsite_id: i64,
    #[allow(dead_code)]
    utid: u32,
    tid: u32,
    upid: u32,
    #[allow(dead_code)]
    mode: String,
}

#[derive(Debug, Default, Clone)]
struct RawFrame {
    frame_id: i64,
    name: String,
    rel_pc: i64,
    #[allow(dead_code)]
    mapping_id: i64,
    map_name: String,
    #[allow(dead_code)]
    exact_offset: i64,
    #[allow(dead_code)]
    start_offset: i64,
    #[allow(dead_code)]
    load_bias: i64,
}

#[derive(Debug, Default, Clone)]
struct RawCallsite {
    callsite_id: i64,
    #[allow(dead_code)]
    depth: i32,
    parent_id: i64,
    frame_id: i64,
}

#[derive(Debug, Default)]
struct ScriptData {
    bounds: Option<(i64, i64)>,
    processes: Vec<RawProcess>,
    threads: Vec<RawThread>,
    slices: Vec<RawSlice>,
    states: Vec<RawState>,
    counters: Vec<RawCounter>,
    perf_samples: Vec<RawPerfSample>,
    frames: Vec<RawFrame>,
    callsites: Vec<RawCallsite>,
}

fn parse_script_output(csv: &str, platform_hint: &str, opts: &ParseOptions) -> Result<ParsedTrace> {
    let records = split_csv_records(csv);
    let mut data = ScriptData::default();
    let mut section = String::new();
    let mut header: Vec<String> = Vec::new();
    for rec in records {
        if rec.is_empty() {
            continue;
        }
        // 哨兵检测：单列 __PA_XXX__。
        if rec.len() == 1 && rec[0].starts_with("__PA_") {
            section = rec[0].clone();
            header.clear();
            continue;
        }
        if rec.len() == 1 && rec[0] == "marker" {
            header.clear();
            continue;
        }
        if header.is_empty() {
            header = rec;
            continue;
        }
        let col = |name: &str| -> &str {
            header
                .iter()
                .position(|h| h == name)
                .and_then(|i| rec.get(i))
                .map(|s| s.as_str())
                .unwrap_or("")
        };
        match section.as_str() {
            "__PA_BOUNDS__" => {
                let s = parse_i64(col("start_ts")).unwrap_or(0);
                let e = parse_i64(col("end_ts")).unwrap_or(0);
                if e > s {
                    data.bounds = Some((s, e));
                }
            }
            "__PA_PROCESSES__" => data.processes.push(RawProcess {
                upid: parse_u32(col("upid")),
                pid: parse_u32(col("pid")),
                name: decode_hex(col("pname_hex")),
                cmdline: decode_hex(col("cmdline_hex")),
            }),
            "__PA_THREADS__" => data.threads.push(RawThread {
                utid: parse_u32(col("utid")),
                tid: parse_u32(col("tid")),
                upid: parse_u32(col("upid")),
                name: decode_hex(col("tname_hex")),
                is_main: parse_i64(col("is_main")).unwrap_or(0) != 0,
            }),
            "__PA_SLICES__" => data.slices.push(RawSlice {
                slice_id: parse_i64(col("slice_id")).unwrap_or(0),
                ts_ns: parse_i64(col("ts")).unwrap_or(0),
                dur_ns: parse_i64(col("dur")).unwrap_or(0),
                name: decode_hex(col("name_hex")),
                parent_id: parse_i64(col("parent_id")).unwrap_or(-1),
                track_id: parse_i64(col("track_id")).unwrap_or(-1),
                track_type: decode_hex(col("track_type_hex")),
                utid: parse_u32(col("utid")),
                upid: parse_u32(col("upid")),
                tid: parse_u32(col("tid")),
                cookie: parse_i64(col("cookie")).unwrap_or(-1),
            }),
            "__PA_STATES__" => data.states.push(RawState {
                ts_ns: parse_i64(col("ts")).unwrap_or(0),
                dur_ns: parse_i64(col("dur")).unwrap_or(0),
                state: decode_hex(col("state_hex")),
                cpu: parse_i32(col("cpu")),
                blocked: decode_hex(col("blocked_hex")),
                utid: parse_u32(col("utid")),
                tid: parse_u32(col("tid")),
                upid: parse_u32(col("upid")),
                pid: parse_u32(col("pid")),
            }),
            "__PA_COUNTERS__" => data.counters.push(RawCounter {
                ts_ns: parse_i64(col("ts")).unwrap_or(0),
                value: parse_f64(col("value")).unwrap_or(0.0),
                name: decode_hex(col("name_hex")),
                upid: parse_u32(col("upid")),
                utid: parse_u32(col("utid")),
            }),
            "__PA_PERF__" => data.perf_samples.push(RawPerfSample {
                sample_id: parse_i64(col("sample_id")).unwrap_or(0),
                ts_ns: parse_i64(col("ts")).unwrap_or(0),
                cpu: parse_i32(col("cpu")),
                callsite_id: parse_i64(col("callsite_id")).unwrap_or(-1),
                utid: parse_u32(col("utid")),
                tid: parse_u32(col("tid")),
                upid: parse_u32(col("upid")),
                mode: decode_hex(col("mode_hex")),
            }),
            "__PA_FRAMES__" => data.frames.push(RawFrame {
                frame_id: parse_i64(col("frame_id")).unwrap_or(0),
                name: decode_hex(col("name_hex")),
                rel_pc: parse_i64(col("rel_pc")).unwrap_or(0),
                mapping_id: parse_i64(col("mapping_id")).unwrap_or(0),
                map_name: decode_hex(col("map_name_hex")),
                exact_offset: parse_i64(col("exact_offset")).unwrap_or(0),
                start_offset: parse_i64(col("start_offset")).unwrap_or(0),
                load_bias: parse_i64(col("load_bias")).unwrap_or(0),
            }),
            "__PA_CALLSITES__" => data.callsites.push(RawCallsite {
                callsite_id: parse_i64(col("callsite_id")).unwrap_or(0),
                depth: parse_i32(col("depth")),
                parent_id: parse_i64(col("parent_id")).unwrap_or(-1),
                frame_id: parse_i64(col("frame_id")).unwrap_or(-1),
            }),
            _ => {}
        }
    }

    if data.slices.is_empty() && data.states.is_empty() && data.counters.is_empty() && data.perf_samples.is_empty() {
        bail!("Trace 中没有可解析的切片/线程状态/计数器/采样数据：请确认 Trace 包含 atrace 或 sched 数据源。");
    }

    build_parsed_trace(&data, platform_hint, opts)
}

// ---------------------------------------------------------------------------
// 名称解析与平台差异处理
// ---------------------------------------------------------------------------

/// 解析 `[Category] Name` 格式（Android / Harmony 业务打点统一采用该格式）。
fn parse_category_name(raw: &str) -> (String, String) {
    let t = raw.trim();
    // HiTrace 前缀 `H:` 与 `|I<level>` 后缀不影响业务名称解析，先清洗。
    let t = t.strip_prefix("H:").unwrap_or(t).trim();
    let t = strip_hitrace_level(t);
    if let Some(rest) = t.strip_prefix('[') {
        if let Some(end) = rest.find("] ") {
            let cat = rest[..end].trim();
            let name = rest[end + 2..].trim();
            if !name.is_empty() {
                return (cat.to_string(), name.to_string());
            }
        }
    }
    // HarmonyOS HiTrace：<name>|I<level> 已在入口清洗。
    let s = t.trim();
    if s.is_empty() {
        (String::new(), t.to_string())
    } else {
        ("Hitrace".to_string(), s.to_string())
    }
}

/// 去掉 HiTrace 的 `|<level><digits>` 后缀（如 `H:[Render] PresentFrame|I30`、
/// `H:[Canvas] FirstFrame|M62` -> 去掉后缀）。不同输出等级会编码为 I/M/D 等字母。
fn strip_hitrace_level(s: &str) -> &str {
    if let Some(idx) = s.rfind('|') {
        let rest = &s[idx + 1..];
        let bytes = rest.as_bytes();
        if bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1..].iter().all(|b| b.is_ascii_digit())
        {
            return s[..idx].trim_end();
        }
    }
    s
}

/// 从 trace_marker 的原始 `C|pid|name|value` 格式中提取计数器名（若此时 name 仍带管道）。
fn normalize_counter_name(name: &str) -> String {
    let t = name.trim();
    if t.starts_with("C|") {
        let parts: Vec<&str> = t.split('|').collect();
        if parts.len() >= 3 {
            let mut n = parts[2].trim();
            if let Some(rest) = n.strip_prefix("H:") {
                n = rest;
            }
            if let Some(idx) = n.rfind('|') {
                n = &n[..idx];
            }
            if !n.is_empty() {
                return n.to_string();
            }
        }
    }
    t.to_string()
}

fn map_state(raw: &str, blocked: &str) -> (String, String) {
    let s = raw.trim();
    let reason = if blocked.trim().is_empty() || blocked.trim() == "[NULL]" {
        String::new()
    } else {
        let b = blocked.trim();
        // blocked_function 常为 `kernel_function+offset`，取函数名部分。
        b.split('+').next().unwrap_or(b).to_string()
    };
    match s {
        "Running" => ("Running".to_string(), String::new()),
        "R" | "R+" | "Runnable" => ("Runnable".to_string(), String::new()),
        "D" | "D+" => ("Blocked".to_string(), if reason.is_empty() { "IOWait".to_string() } else { reason }),
        "S" | "S+" | "Sleeping" => ("Blocked".to_string(), if reason.is_empty() { "Sleep".to_string() } else { reason }),
        "I" | "Idle" => ("Sleep".to_string(), reason),
        "X" | "Z" => ("Blocked".to_string(), reason),
        "" => ("Sleep".to_string(), reason),
        other => (other.to_string(), reason),
    }
}

// ---------------------------------------------------------------------------
// 构建 ParsedTrace
// ---------------------------------------------------------------------------

struct TargetFilter {
    pids: Option<HashSet<u32>>,
    reason: Option<String>,
}

fn build_target_filter(
    processes: &[RawProcess],
    threads: &[RawThread],
    opts: &ParseOptions,
) -> Result<TargetFilter> {
    let patterns: Vec<String> = opts
        .process_name_patterns
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if patterns.is_empty() {
        if let Some(pid) = opts.target_pid {
            let mut set = HashSet::new();
            set.insert(pid);
            return Ok(TargetFilter {
                pids: Some(set),
                reason: None,
            });
        }
        return Ok(TargetFilter {
            pids: None,
            reason: None,
        });
    }
    let mut regexes = Vec::new();
    for p in &patterns {
        let r = RegexBuilder::new(p)
            .case_insensitive(true)
            .build()
            .map_err(|e| anyhow!("进程名过滤正则无效「{p}」：{e}"))?;
        regexes.push(r);
    }
    let mut set = HashSet::new();
    for proc in processes {
        let names = [
            proc.name.clone(),
            proc.cmdline.clone(),
            proc.name.rsplit('/').next().unwrap_or("").to_string(),
        ];
        if names
            .iter()
            .any(|n| !n.is_empty() && regexes.iter().any(|r| r.is_match(n)))
        {
            set.insert(proc.pid);
        }
    }
    // 同时按线程名匹配（HarmonyOS ftrace 有时 process.name 为 NULL，只能靠 comm 线程名）。
    let pid_by_upid: HashMap<u32, u32> = processes.iter().map(|p| (p.upid, p.pid)).collect();
    for th in threads {
        if !th.name.is_empty() && regexes.iter().any(|r| r.is_match(&th.name)) {
            if let Some(pid) = pid_by_upid.get(&th.upid) {
                set.insert(*pid);
            }
        }
    }
    if let Some(pid) = opts.target_pid {
        // target_pid 与正则同时存在时取交集，但为空时仍只按 target_pid。
        if !set.is_empty() {
            set.retain(|p| *p == pid);
        } else {
            set.insert(pid);
        }
    }
    let reason = if set.is_empty() {
        Some(format!(
            "未找到匹配进程过滤条件「{}」的目标进程；Trace 中仅有 {} 个进程。",
            patterns.join("、"),
            processes.len()
        ))
    } else {
        None
    };
    Ok(TargetFilter {
        pids: Some(set),
        reason,
    })
}

fn build_parsed_trace(
    data: &ScriptData,
    platform_hint: &str,
    opts: &ParseOptions,
) -> Result<ParsedTrace> {
    let mut notes: Vec<String> = Vec::new();

    // 1) 进程与线程映射
    let mut pid_by_upid: HashMap<u32, u32> = HashMap::new();
    for p in &data.processes {
        pid_by_upid.insert(p.upid, p.pid);
    }
    let filter = build_target_filter(&data.processes, &data.threads, opts)?;
    if let Some(reason) = &filter.reason {
        notes.push(reason.clone());
    }
    let keep_pid = |pid: u32| -> bool {
        match &filter.pids {
            Some(set) => set.contains(&pid),
            None => true,
        }
    };

    // 平台判定：有带 [cat] 的 atrace 切片视为 android；否则若为 Harmony 提示或存在 H: 切片视为 harmony。
    let has_android_slices = data.slices.iter().any(|s| s.name.trim_start().starts_with('['));
    let has_harmony_slices = data.slices.iter().any(|s| s.name.starts_with("H:"));
    let platform = if platform_hint.eq_ignore_ascii_case("harmony") || has_harmony_slices && !has_android_slices {
        "harmony".to_string()
    } else {
        "android".to_string()
    };

    // 时间基准：以 trace_bounds.start_ts（微秒）或最小事件时间戳为 0 点。
    let min_ts = data
        .bounds
        .map(|(s, _)| s)
        .or_else(|| data.slices.iter().map(|s| s.ts_ns).min())
        .or_else(|| data.states.iter().map(|s| s.ts_ns).min())
        .unwrap_or(0);
    let base_ns = min_ts;
    let ts_ms = |ns: i64| -> f64 { (ns - base_ns) as f64 / 1_000_000.0 };

    // 2) 线程名映射：优先 comm（线程名），空则用进程名；thread_name 统一 `process!tid` 形式。
    let mut process_names: HashMap<u32, String> = HashMap::new();
    for p in &data.processes {
        let mut name = p.name.clone();
        if name.is_empty() {
            // Harmony ftrace 的 process.name 常为空：用主线程 comm 或 cmdline 推断。
            let cmd = p.cmdline.split_whitespace().next().unwrap_or("");
            let from_main = data
                .threads
                .iter()
                .find(|t| t.upid == p.upid && t.is_main)
                .map(|t| t.name.clone())
                .unwrap_or_default();
            if !from_main.is_empty() {
                name = from_main;
            } else if !cmd.is_empty() {
                name = cmd.rsplit('/').next().unwrap_or(cmd).to_string();
            }
        }
        // 去掉路径前缀（Android 进程名常为完整路径 /data/local/tmp/xxx）。
        if name.contains('/') {
            if let Some(base) = name.rsplit('/').next() {
                if !base.is_empty() {
                    name = base.to_string();
                }
            }
        }
        process_names.insert(p.pid, name);
    }
    let proc_name = |pid: u32| -> String {
        process_names
            .get(&pid)
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("pid-{pid}"))
    };
    let thread_comm = |tid: u32, pid: u32| -> String {
        data.threads
            .iter()
            .find(|t| t.tid == tid && pid_by_upid.get(&t.upid).copied() == Some(pid))
            .map(|t| t.name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("tid-{tid}"))
    };

    // 3) 业务 Span：清洗名称、分类、父子关系
    let mut spans: Vec<ParsedSpan> = Vec::new();
    let mut old_to_new: HashMap<i64, i64> = HashMap::new();
    let mut raws: Vec<(&RawSlice, String, String, String)> = Vec::new();
    for s in &data.slices {
        let pid = pid_by_upid.get(&s.upid).copied().unwrap_or(0);
        if !keep_pid(pid) {
            continue;
        }
        let (cat, name) = parse_category_name(&s.name);
        if name.is_empty() {
            continue;
        }
        // 过滤 HiTrace 系统噪声（保留用户打点：无 [traceId...]# 前缀的 H: 事件或带 [Category] 的事件）。
        if platform == "harmony" && s.name.starts_with("H:") && s.name.contains("]#") {
            continue;
        }
        // Android/Linux 的 atrace 系统噪声：非 [Category] 形式的切片（sched 等）也可能混入，
        // 只保留带业务 `[Category] Name` 前缀或 Harmony 用户打点（H: 且无 # 前缀）。
        if platform == "android" {
            if !s.name.trim_start().starts_with('[') {
                continue;
            }
        }
        raws.push((s, cat, name, thread_comm(s.tid, pid)));
    }
    raws.sort_by(|a, b| a.0.ts_ns.cmp(&b.0.ts_ns).then(a.0.slice_id.cmp(&b.0.slice_id)));
    for (idx, (s, cat, name, _tcomm)) in raws.iter().enumerate() {
        let pid = pid_by_upid.get(&s.upid).copied().unwrap_or(0);
        let new_id = idx as i64 + 1;
        old_to_new.insert(s.slice_id, new_id);
        let span_type = if s.track_type == "atrace_async_slice" {
            "async"
        } else {
            "sync"
        };
        spans.push(ParsedSpan {
            span_id: new_id,
            parent_id: None,
            pid,
            tid: s.tid,
            span_type: span_type.to_string(),
            cookie: if s.cookie >= 0 { Some(s.cookie) } else { None },
            category: cat.clone(),
            name: name.clone(),
            thread_name: String::new(),
            start_ms: ts_ms(s.ts_ns),
            duration_ms: (s.dur_ns as f64 / 1_000_000.0).max(0.0),
            cpu_time_ms: None,
            wait_time_ms: None,
        });
    }
    // 父子关系：parent_id 指向的 slice 必须在保留集合中
    for (idx, (s, _, _, _)) in raws.iter().enumerate() {
        if s.parent_id >= 0 {
            if let Some(new_parent) = old_to_new.get(&s.parent_id) {
                spans[idx].parent_id = Some(*new_parent);
            }
        }
    }
    // 4) 线程状态
    let mut states: Vec<ParsedThreadState> = Vec::new();
    for st in &data.states {
        if !keep_pid(st.pid) {
            continue;
        }
        let (state, wait_reason) = map_state(&st.state, &st.blocked);
        states.push(ParsedThreadState {
            pid: st.pid,
            tid: st.tid,
            start_ms: ts_ms(st.ts_ns),
            duration_ms: (st.dur_ns as f64 / 1_000_000.0).max(0.0),
            state,
            wait_reason,
            cpu_core: st.cpu,
        });
    }
    let has_sched_data = !states.is_empty();
    if !has_sched_data {
        notes.push("Trace 中未包含线程调度（sched_switch）数据：无法计算 cpu_time_ms / wait_time_ms。".into());
    }

    // 5) 计数器
    let mut counters: Vec<ParsedCounter> = Vec::new();
    for c in &data.counters {
        let pid = pid_by_upid.get(&c.upid).copied().unwrap_or(0);
        if !keep_pid(pid) {
            continue;
        }
        let name = normalize_counter_name(&c.name);
        if name.is_empty() {
            continue;
        }
        // 过滤 Android 系统/合成器噪声计数器（非业务 Counter）。
        if name.starts_with("HW_VSYNC")
            || name.starts_with("VSR")
            || name.starts_with("VSP")
            || name.starts_with("VSYNC")
            || name.starts_with("Prev")
            || name.starts_with("VC ")
            || name.starts_with("VSC ")
            || name.starts_with("QueuedBuffer")
            || name.starts_with("BufferTX")
            || name.starts_with("PendingRelease")
            || name.starts_with("TransactionQueue")
            || name.starts_with("gfxstream")
            || name.starts_with("hasClientComposition")
            || name.starts_with("RenderRate")
        {
            continue;
        }
        let (category, simple_name) = if name == "FrameGpuTimeUs" {
            ("GPU".to_string(), name)
        } else if name.eq_ignore_ascii_case("RssMb") || name.eq_ignore_ascii_case("MemoryRssMb") {
            ("Memory".to_string(), if name.eq_ignore_ascii_case("MemoryRssMb") { "RssMb".to_string() } else { name })
        } else {
            // 其他计数器归为自定义类别：若名字带 H: 前缀则移除
            let n = name.strip_prefix("H:").unwrap_or(&name).to_string();
            ("Custom".to_string(), n)
        };
        let tid = data
            .threads
            .iter()
            .find(|t| t.utid == c.utid)
            .map(|t| t.tid)
            .unwrap_or(0);
        counters.push(ParsedCounter {
            ts_ms: ts_ms(c.ts_ns),
            pid,
            tid,
            category,
            name: simple_name,
            value: c.value,
        });
    }

    // 6) CPU 采样与调用栈（perf_sample）
    let mut callstacks: Vec<(i64, Vec<SymbolFrame>)> = Vec::new();
    let mut samples: Vec<ParsedSample> = Vec::new();
    let has_cpu_samples = !data.perf_samples.is_empty();
    if has_cpu_samples {
        let frame_by_id: HashMap<i64, &RawFrame> = data.frames.iter().map(|f| (f.frame_id, f)).collect();
        let callsite_by_id: HashMap<i64, &RawCallsite> = data.callsites.iter().map(|c| (c.callsite_id, c)).collect();
        // 需要符号化的帧：名称为空且 rel_pc 非 0 的用户态帧。
        let mut sym_cache: HashMap<i64, SymbolFrame> = HashMap::new();
        let mut extra_notes: Vec<String> = Vec::new();
        // 收集待符号化帧（按目标进程的 mapping 分组）
        let mut seen_frames: HashSet<i64> = HashSet::new();
        for sample in &data.perf_samples {
            if sample.callsite_id < 0 {
                continue;
            }
            let mut cur = Some(sample.callsite_id);
            let mut guard = 0;
            while let Some(cid) = cur {
                guard += 1;
                if guard > 256 {
                    break;
                }
                let Some(cs) = callsite_by_id.get(&cid) else { break };
                if seen_frames.insert(cs.frame_id) {
                    let _ = frame_by_id.get(&cs.frame_id);
                }
                cur = if cs.parent_id >= 0 { Some(cs.parent_id) } else { None };
            }
        }
        // 批量符号化：按 mapping 分组调用 llvm-symbolizer
        let symbolizer = opts
            .llvm_symbolizer
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| crate::recorder::device_tools::find_llvm_symbolizer().map(|p| p.to_string_lossy().to_string()));
        let symbol_dirs: Vec<PathBuf> = opts
            .symbol_paths
            .iter()
            .map(|s| PathBuf::from(s.trim()))
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        if !seen_frames.is_empty() {
            let mut by_module: HashMap<String, Vec<(&RawFrame, i64)>> = HashMap::new();
            for fid in &seen_frames {
                let Some(f) = frame_by_id.get(fid) else { continue };
                if f.rel_pc <= 0 && f.name.is_empty() {
                    continue;
                }
                if !f.name.is_empty() {
                    continue;
                }
                by_module
                    .entry(f.map_name.clone())
                    .or_default()
                    .push((*f, *fid));
            }
            let mut unresolved = 0usize;
            let mut resolved_total = 0usize;
            let module_count = by_module.len().max(1);
            for (mi, (map_name, items)) in by_module.into_iter().enumerate() {
                let module_base = map_name.rsplit('/').next().unwrap_or(&map_name).to_string();
                let module = if module_base.is_empty() {
                    "unknown".to_string()
                } else {
                    module_base
                };
                // 从符号目录或原始路径查找 ELF 文件
                let mut obj_path: Option<PathBuf> = None;
                if !map_name.is_empty() && Path::new(&map_name).is_file() {
                    obj_path = Some(PathBuf::from(&map_name));
                }
                if obj_path.is_none() {
                    for dir in &symbol_dirs {
                        let cand = dir.join(&module);
                        if cand.is_file() {
                            obj_path = Some(cand);
                            break;
                        }
                    }
                }
                let mut addrs: Vec<i64> = items.iter().map(|(f, _)| f.rel_pc).collect();
                addrs.sort_unstable();
                addrs.dedup();
                let mut sym_by_off: HashMap<i64, String> = HashMap::new();
                if let (Some(sym_bin), Some(obj)) = (symbolizer.as_ref(), obj_path.as_ref()) {
                    if let Ok(map) = run_llvm_symbolizer(sym_bin, obj, &addrs) {
                        for (off, s) in map {
                            sym_by_off.insert(off, s);
                        }
                    }
                }
                for (f, fid) in &items {
                    let sym = match sym_by_off.get(&f.rel_pc) {
                        Some(s) => s.clone(),
                        None => {
                            unresolved += 1;
                            format!("{module}+0x{:X}", f.rel_pc)
                        }
                    };
                    if !sym.contains("+0x") {
                        resolved_total += 1;
                    }
                    sym_cache.insert(
                        *fid,
                        SymbolFrame {
                            module: module.clone(),
                            symbol: sym,
                            address: format!("0x{:X}", f.rel_pc),
                        },
                    );
                }
                if mi % 4 == 0 {
                    let _ = module_count;
                }
            }
            if unresolved > 0 && resolved_total == 0 && symbolizer.is_none() {
                extra_notes.push(format!(
                    "未找到 llvm-symbolizer：{} 个采样帧回退为「模块+偏移」。请配置 PA_LLVM_SYMBOLIZER 或安装 NDK 后重试。",
                    unresolved
                ));
            } else if unresolved > 0 {
                extra_notes.push(format!(
                    "{} 个采样帧未能符号化（缺少 unstripped .so 或调试信息），已回退为「模块+偏移」。",
                    unresolved
                ));
            }
            if resolved_total > 0 {
                extra_notes.push(format!("已通过 llvm-symbolizer 符号化 {} 个采样帧。", resolved_total));
            }
        }
        notes.extend(extra_notes);

        let mut symbol_frame_for = |fid: i64| -> Option<SymbolFrame> {
            if let Some(s) = sym_cache.get(&fid) {
                return Some(s.clone());
            }
            let f = frame_by_id.get(&fid)?;
            let module_base = f.map_name.rsplit('/').next().unwrap_or(&f.map_name);
            let module = if module_base.is_empty() { "unknown".to_string() } else { module_base.to_string() };
            let symbol = if !f.name.is_empty() {
                f.name.clone()
            } else if f.rel_pc > 0 {
                format!("{module}+0x{:X}", f.rel_pc)
            } else {
                "0x0".to_string()
            };
            let sf = SymbolFrame {
                module,
                symbol,
                address: format!("0x{:X}", f.rel_pc),
            };
            sym_cache.insert(fid, sf.clone());
            Some(sf)
        };

        let mut stack_to_id: HashMap<Vec<SymbolFrame>, i64> = HashMap::new();
        let mut next_id = 1i64;
        let mut sample_counter = 0i64;
        let mut stack_cache: HashMap<i64, i64> = HashMap::new();
        for sample in &data.perf_samples {
            let pid = pid_by_upid.get(&sample.upid).copied().unwrap_or(0);
            if !keep_pid(pid) {
                continue;
            }
            if sample.tid == 0 && pid == 0 {
                continue;
            }
            let (stack_id, frames) = if sample.callsite_id >= 0 {
                if let Some(id) = stack_cache.get(&sample.callsite_id) {
                    (*id, Vec::new())
                } else {
                    let mut frames: Vec<SymbolFrame> = Vec::new();
                    let mut cur = Some(sample.callsite_id);
                    let mut guard = 0;
                    while let Some(cid) = cur {
                        guard += 1;
                        if guard > 256 {
                            break;
                        }
                        let Some(cs) = callsite_by_id.get(&cid) else { break };
                        if let Some(sf) = symbol_frame_for(cs.frame_id) {
                            frames.push(sf);
                        }
                        cur = if cs.parent_id >= 0 { Some(cs.parent_id) } else { None };
                    }
                    // callsite depth 0 是叶子（采样点），当前按 parent 链走得到叶子在前；
                    // 保持 depth 0 = 采样点（热点函数）。
                    let key = frames.clone();
                    let id = if let Some(existing) = stack_to_id.get(&key) {
                        *existing
                    } else {
                        let id = next_id;
                        next_id += 1;
                        callstacks.push((id, frames.clone()));
                        stack_to_id.insert(key, id);
                        id
                    };
                    stack_cache.insert(sample.callsite_id, id);
                    (id, frames)
                }
            } else {
                // 无调用栈：归入 stack_id 0（空帧）
                let id = 0i64;
                if !stack_to_id.values().any(|v| *v == 0) {
                    stack_to_id.insert(Vec::new(), 0);
                    callstacks.push((0, Vec::new()));
                }
                (id, Vec::new())
            };
            let _ = frames;
            sample_counter += 1;
            samples.push(ParsedSample {
                sample_id: sample_counter,
                ts_ms: ts_ms(sample.ts_ns),
                pid,
                tid: sample.tid,
                cpu_core: sample.cpu,
                weight: 1.0,
                stack_id,
                stack: Vec::new(),
            });
        }
        if samples.is_empty() {
            notes.push("perf_sample 中没有属于目标进程的采样记录。".into());
        }
    } else {
        notes.push("Trace 中未包含 CPU 采样（linux.perf / perf_sample）数据：无法定位未插桩函数热点。".into());
    }

    // 7) 计算每个 Span 的 cpu_time_ms / wait_time_ms（按线程状态与区间重叠）
    if has_sched_data {
        let mut states_by_thread: HashMap<(u32, u32), Vec<&ParsedThreadState>> = HashMap::new();
        for st in &states {
            states_by_thread.entry((st.pid, st.tid)).or_default().push(st);
        }
        for v in states_by_thread.values_mut() {
            v.sort_by(|a, b| a.start_ms.partial_cmp(&b.start_ms).unwrap_or(std::cmp::Ordering::Equal));
        }
        for span in &mut spans {
            let Some(list) = states_by_thread.get(&(span.pid, span.tid)) else { continue };
            let s0 = span.start_ms;
            let s1 = span.start_ms + span.duration_ms;
            let mut cpu = 0.0f64;
            let mut wait = 0.0f64;
            for st in list {
                let e0 = st.start_ms;
                let e1 = st.start_ms + st.duration_ms;
                if e1 <= s0 {
                    continue;
                }
                if e0 >= s1 {
                    break;
                }
                let ov = (s1.min(e1) - s0.max(e0)).max(0.0);
                if ov <= 0.0 {
                    continue;
                }
                if st.state == "Running" {
                    cpu += ov;
                } else if st.state == "Runnable" || st.state == "Blocked" {
                    wait += ov;
                }
            }
            span.cpu_time_ms = Some(cpu);
            span.wait_time_ms = Some(wait);
        }
    }

    // 8) 线程表
    let mut thread_pairs: Vec<(u32, u32)> = Vec::new();
    {
        let mut set: HashSet<(u32, u32)> = HashSet::new();
        for s in &spans {
            if set.insert((s.pid, s.tid)) {
                thread_pairs.push((s.pid, s.tid));
            }
        }
        for s in &states {
            if set.insert((s.pid, s.tid)) {
                thread_pairs.push((s.pid, s.tid));
            }
        }
        for s in &samples {
            if set.insert((s.pid, s.tid)) {
                thread_pairs.push((s.pid, s.tid));
            }
        }
        for c in &counters {
            if c.tid != 0 && set.insert((c.pid, c.tid)) {
                thread_pairs.push((c.pid, c.tid));
            }
        }
        thread_pairs.sort();
    }
    let mut main_tid_by_pid: HashMap<u32, u32> = HashMap::new();
    {
        // 主线程判定：含 PresentFrame 的线程 > tid == pid > is_main_thread 标记 > 最小 tid。
        for s in &spans {
            if s.category == "Render" && s.name == "PresentFrame" {
                main_tid_by_pid.entry(s.pid).or_insert(s.tid);
            }
        }
        for &(pid, tid) in &thread_pairs {
            if tid == pid {
                main_tid_by_pid.entry(pid).or_insert(tid);
            }
        }
        for th in &data.threads {
            if th.is_main {
                if let Some(pid) = pid_by_upid.get(&th.upid) {
                    main_tid_by_pid.entry(*pid).or_insert(th.tid);
                }
            }
        }
        for &(pid, tid) in &thread_pairs {
            main_tid_by_pid.entry(pid).or_insert(tid);
        }
    }
    // 线程名：process!comm
    let mut thread_name_map: HashMap<(u32, u32), String> = HashMap::new();
    for &(pid, tid) in &thread_pairs {
        // 异步 atrace 轨道没有归属线程（tid=0），统一标记为 async。
        if tid == 0 {
            thread_name_map.insert((pid, tid), format!("{}!async", proc_name(pid)));
        } else {
            let comm = thread_comm(tid, pid);
            thread_name_map.insert((pid, tid), format!("{}!{}", proc_name(pid), comm));
        }
    }
    for s in &mut spans {
        if let Some(tn) = thread_name_map.get(&(s.pid, s.tid)) {
            s.thread_name = tn.clone();
        }
    }
    let threads: Vec<ParsedThread> = thread_pairs
        .iter()
        .map(|&(pid, tid)| ParsedThread {
            pid,
            tid,
            process_name: proc_name(pid),
            thread_name: thread_name_map
                .get(&(pid, tid))
                .cloned()
                .unwrap_or_else(|| format!("{}!{}", proc_name(pid), tid)),
            is_main: main_tid_by_pid.get(&pid).copied() == Some(tid),
        })
        .collect();

    // 9) 持续时间
    let duration_ns = data
        .bounds
        .map(|(s, e)| (e - s).max(0))
        .or_else(|| data.slices.iter().map(|s| s.ts_ns + s.dur_ns).max().map(|m| m - base_ns))
        .unwrap_or(0);
    let duration_ms = (duration_ns as f64 / 1_000_000.0).max(1.0);

    // 10) FPS / 帧卡顿 / 系统指标（与 xctrace 相同派生规则）
    let target_fps = opts.target_fps.unwrap_or(60.0).clamp(1.0, 1000.0);
    let budget_ms = 1000.0 / target_fps;
    let bucket_ms: i64 = 100;
    let mut frames_by_pid: HashMap<u32, Vec<&ParsedSpan>> = HashMap::new();
    for s in &spans {
        if s.category == "Render" && s.name == "PresentFrame" {
            frames_by_pid.entry(s.pid).or_default().push(s);
        }
    }
    let mut frame_janks = Vec::new();
    let mut frame_counter = 0i64;
    let mut fps_map: HashMap<(i64, u32), f64> = HashMap::new();
    let mut present_pids: HashSet<u32> = HashSet::new();
    for (pid, frames) in &frames_by_pid {
        let mut frames = frames.clone();
        frames.sort_by(|a, b| a.start_ms.partial_cmp(&b.start_ms).unwrap_or(std::cmp::Ordering::Equal));
        for f in &frames {
            let dur = f.duration_ms;
            let dropped = (dur / budget_ms - 1.0).max(0.0);
            let level = if dur > 6.0 * budget_ms || dur > 100.0 {
                "Severe"
            } else if dur > 2.0 * budget_ms {
                "Moderate"
            } else {
                continue;
            };
            frame_counter += 1;
            frame_janks.push(ParsedFrameJank {
                frame_id: frame_counter,
                pid: *pid,
                start_ms: f.start_ms,
                duration_ms: dur,
                budget_ms,
                dropped_frames: dropped,
                jank_level: level.into(),
            });
        }
        // FPS：按帧间隔计算（对同一 pid）；单帧内按 100ms 桶均摊。
        for f in &frames {
            let b = (f.start_ms / bucket_ms as f64).floor() as i64;
            *fps_map.entry((b, *pid)).or_insert(0.0) += 0.0;
            present_pids.insert(*pid);
        }
        // 相邻 PresentFrame 起始间隔 -> 瞬时 FPS，落在较晚帧的起始桶。
        for w in frames.windows(2) {
            let dt = w[1].start_ms - w[0].start_ms;
            if dt > 0.0 {
                let b = (w[1].start_ms / bucket_ms as f64).floor() as i64;
                *fps_map.entry((b, *pid)).or_insert(0.0) += 1000.0 / dt;
            }
        }
        if frames.len() == 1 {
            let b = (frames[0].start_ms / bucket_ms as f64).floor() as i64;
            *fps_map.entry((b, *pid)).or_insert(0.0) += 0.0;
        }
    }
    // 把桶内累加的 FPS 转为窗口均值更合理：保留累加值（每个桶只持续 100ms，通常 1 帧）。
    fn touch_metric(
        map: &mut BTreeMap<(i64, u32), ParsedSystemMetric>,
        b: i64,
        pid: u32,
        bucket_ms: i64,
    ) -> &mut ParsedSystemMetric {
        map.entry((b, pid)).or_insert_with(|| ParsedSystemMetric {
            bucket_ms: b * bucket_ms,
            pid,
            process_cpu_pct: Some(0.0),
            memory_rss_mb: None,
            gpu_time_ms: None,
            fps: None,
        })
    }
    let mut metrics: BTreeMap<(i64, u32), ParsedSystemMetric> = BTreeMap::new();
    if has_sched_data {
        for st in &states {
            if st.state != "Running" {
                continue;
            }
            let start = st.start_ms;
            let end = st.start_ms + st.duration_ms;
            if end <= start {
                continue;
            }
            let b0 = (start / bucket_ms as f64).floor() as i64;
            let b1 = ((end - 0.0001) / bucket_ms as f64).floor() as i64;
            for b in b0..=b1 {
                let bs = b as f64 * bucket_ms as f64;
                let be = bs + bucket_ms as f64;
                let ov = end.min(be) - start.max(bs);
                if ov > 0.0 {
                    let e = touch_metric(&mut metrics, b, st.pid, bucket_ms);
                    let cur = e.process_cpu_pct.unwrap_or(0.0);
                    e.process_cpu_pct = Some(cur + ov / bucket_ms as f64 * 100.0);
                }
            }
        }
    } else {
        for s in &samples {
            let b = (s.ts_ms / bucket_ms as f64).floor() as i64;
            let e = touch_metric(&mut metrics, b, s.pid, bucket_ms);
            let cur = e.process_cpu_pct.unwrap_or(0.0);
            e.process_cpu_pct = Some(cur + s.weight);
        }
    }
    for (&(b, pid), fps) in &fps_map {
        let e = touch_metric(&mut metrics, b, pid, bucket_ms);
        e.fps = Some(*fps);
    }
    let mut gpu_acc: HashMap<(i64, u32), f64> = HashMap::new();
    let mut mem_acc: HashMap<(i64, u32), (f64, f64)> = HashMap::new();
    for c in &counters {
        let b = (c.ts_ms / bucket_ms as f64).floor() as i64;
        if c.category == "GPU" && c.name == "FrameGpuTimeUs" {
            *gpu_acc.entry((b, c.pid)).or_insert(0.0) += c.value / 1000.0;
        } else if c.name.eq_ignore_ascii_case("RssMb") || c.name.eq_ignore_ascii_case("MemoryRssMb") {
            let e = mem_acc.entry((b, c.pid)).or_insert((0.0, 0.0));
            e.0 += c.value;
            e.1 += 1.0;
        }
    }
    for ((b, pid), sum) in gpu_acc {
        let e = touch_metric(&mut metrics, b, pid, bucket_ms);
        e.gpu_time_ms = Some(sum);
    }
    for ((b, pid), (sum, cnt)) in mem_acc {
        let e = touch_metric(&mut metrics, b, pid, bucket_ms);
        e.memory_rss_mb = Some(if cnt > 0.0 { sum / cnt } else { 0.0 });
    }
    let system_metrics: Vec<ParsedSystemMetric> = metrics.into_values().collect();

    // 11) app_name 选择
    let app_pid: Option<u32> = opts
        .target_pid
        .filter(|pid| filter.pids.as_ref().map(|s| s.contains(pid)).unwrap_or(true))
        .or_else(|| {
            // 含 PresentFrame 的进程优先（取 PresentFrame 最多的进程）
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for s in &spans {
                if s.category == "Render" && s.name == "PresentFrame" {
                    *counts.entry(s.pid).or_insert(0) += 1;
                }
            }
            counts.into_iter().max_by_key(|(_, c)| *c).map(|(p, _)| p)
        })
        .or_else(|| {
            // 打点最多的进程
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for s in &spans {
                *counts.entry(s.pid).or_insert(0) += 1;
            }
            counts.into_iter().max_by_key(|(_, c)| *c).map(|(p, _)| p)
        })
        .or_else(|| {
            let mut counts: HashMap<u32, usize> = HashMap::new();
            for s in &samples {
                *counts.entry(s.pid).or_insert(0) += 1;
            }
            counts.into_iter().max_by_key(|(_, c)| *c).map(|(p, _)| p)
        });
    let app_name = app_pid.map(&proc_name).unwrap_or_else(|| "unknown".to_string());

    // 12) 平台相关补充
    if platform == "harmony" {
        notes.push(
            "HarmonyOS Trace 来自 hitrace（ftrace 文本）：业务打点由 HiTrace/atrace 写入 trace_marker，线程调度来自 sched_switch；未采集 CPU 采样时无法定位未插桩函数热点。".into(),
        );
    } else {
        notes.push(
            "Android Trace 来自 adb + perfetto：业务 Span 来自 atrace（[Category] Name 同步区间 / atrace async 区间），计数器来自 trace_marker 的 C|pid|name|value；CPU 采样需在 perfetto 配置中开启 linux.perf。".into(),
        );
        if has_sched_data && !has_cpu_samples {
            notes.push("perfetto 配置缺少 data_sources.linux.perf 时无 perf_sample（CPU 采样）；如有需要请重新录制。".into());
        }
    }
    if present_pids.is_empty() {
        notes.push("未找到 Render/PresentFrame 帧打点：FPS 与卡顿帧为空。".into());
    }

    // 13) 汇总 meta（db.rs 会自动写入 platform/app_name/cpu_cores/duration_ms/target_fps/
    // has_sched_data/has_cpu_samples/source_file，此处只放平台特有的补充字段，避免主键冲突）
    let mut meta: HashMap<String, String> = HashMap::new();
    meta.insert("source_tool".into(), if platform == "harmony" { "hdc + hitrace".into() } else { "adb + perfetto".into() });
    if let Some(pid) = app_pid {
        meta.insert("target_pid".into(), pid.to_string());
    }
    // CPU 核数：从 thread_state cpu 最大值推断，无调度数据时为 1。
    let max_cpu = states.iter().map(|s| s.cpu_core).max().unwrap_or(-1);
    let cores = if max_cpu >= 0 { (max_cpu + 1) as u32 } else { 1 };

    Ok(ParsedTrace {
        platform,
        app_name,
        cpu_cores: cores,
        duration_ms,
        target_fps,
        has_sched_data,
        has_cpu_samples,
        source_file: String::new(),
        meta,
        threads,
        spans,
        counters,
        thread_states: states,
        samples,
        callstacks,
        system_metrics,
        frame_janks,
        notes,
    })
}

/// 调用 llvm-symbolizer 批量符号化：输入偏移列表，返回 偏移 -> 符号名 映射。
fn run_llvm_symbolizer(
    symbolizer: &str,
    obj: &Path,
    offsets: &[i64],
) -> Result<HashMap<i64, String>, String> {
    let obj_arg = format!("--obj={}", obj.display());
    let addrs: Vec<String> = offsets.iter().map(|o| format!("0x{o:X}")).collect();
    let joined = addrs.join("\n");
    let mut child = Command::new(symbolizer)
        .args([&obj_arg, "--inlines", "--demangle", "--output-style=GNU"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 llvm-symbolizer 失败：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(joined.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("读取 llvm-symbolizer 输出失败：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "llvm-symbolizer 退出码 {}: {}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut result: HashMap<i64, String> = HashMap::new();
    let mut lines = text.lines();
    for off in offsets {
        let Some(sym_line) = lines.next() else { break };
        let _loc = lines.next().unwrap_or("");
        let sym = sym_line.trim();
        if sym.is_empty() || sym == "??" {
            continue;
        }
        if sym.contains("+0x") && sym.ends_with("+0x") {
            continue;
        }
        result.insert(*off, sym.to_string());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_category_name_formats() {
        assert_eq!(parse_category_name("[Render] PresentFrame"), ("Render".into(), "PresentFrame".into()));
        assert_eq!(parse_category_name("[Async] DecodeImage"), ("Async".into(), "DecodeImage".into()));
        assert_eq!(parse_category_name("H:[Render] PresentFrame|I30"), ("Render".into(), "PresentFrame".into()));
        assert_eq!(parse_category_name("H:[Canvas] FirstFrame|M62"), ("Canvas".into(), "FirstFrame".into()));
        assert_eq!(parse_category_name("H:UV_TRACE|I30"), ("Hitrace".into(), "UV_TRACE".into()));
        assert_eq!(parse_category_name("plain"), ("Hitrace".into(), "plain".into()));
    }

    #[test]
    fn decodes_hex_strings() {
        assert_eq!(decode_hex("5B52656E6465725D2050726573656E744672616D65"), "[Render] PresentFrame");
        assert_eq!(decode_hex(""), "");
        assert_eq!(decode_hex("[NULL]"), "");
    }

    #[test]
    fn maps_linux_states() {
        assert_eq!(map_state("Running", "").0, "Running");
        assert_eq!(map_state("R", "").0, "Runnable");
        assert_eq!(map_state("S", "").0, "Blocked");
        assert_eq!(map_state("S", "do_sys_openat2+0x10").1, "do_sys_openat2");
        assert_eq!(map_state("D", "").1, "IOWait");
    }

    #[test]
    fn find_trace_processor_discovers_sidecar() {
        // 本机仓库内提供了 trace_processor_shell-aarch64-apple-darwin。
        let tp = find_trace_processor();
        eprintln!("trace_processor: {tp:?}");
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert!(tp.is_some(), "仓库 binaries/ 下应找到 trace_processor_shell");
        }
    }

    #[test]
    fn csv_parser_handles_trace_processor_quirks() {
        let csv = "\"marker\"\n\"__PA_BOUNDS__\"\n\n\"start_ts\",\"end_ts\"\n\"100\",\"200\"\n\n\"marker\"\n\"__PA_SLICES__\"\n\n\"slice_id\",\"name_hex\"\n1,\"5B52656E6465725D2050726573656E744672616D65\"\n2,\"612C620A63\"\n";
        let recs = split_csv_records(csv);
        // 应能读到包含逗号/换行的 hex 字段（作为 hex 字符串本身无逗号）
        assert!(recs.iter().any(|r| r.len() == 2 && r[0] == "2" && r[1] == "612C620A63"));
        assert!(recs.iter().any(|r| r.len() == 1 && r[0] == "__PA_SLICES__"));
    }

    #[test]
    fn builds_parsed_trace_from_script_data() {
        let mut data = ScriptData::default();
        data.bounds = Some((1_000_000_000, 3_000_000_000));
        data.processes.push(RawProcess { upid: 1, pid: 100, name: "demo".into(), cmdline: "/data/app/demo".into() });
        data.threads.push(RawThread { utid: 1, tid: 100, upid: 1, name: "demo".into(), is_main: true });
        data.threads.push(RawThread { utid: 2, tid: 200, upid: 1, name: "worker".into(), is_main: false });
        data.slices.push(RawSlice {
            slice_id: 10,
            ts_ns: 1_100_000_000,
            dur_ns: 100_000_000,
            name: "[Render] PresentFrame".into(),
            parent_id: -1,
            track_id: 1,
            track_type: "thread_execution".into(),
            utid: 1,
            upid: 1,
            tid: 100,
            cookie: -1,
        });
        data.slices.push(RawSlice {
            slice_id: 11,
            ts_ns: 1_150_000_000,
            dur_ns: 50_000_000,
            name: "[Async] DecodeImage".into(),
            parent_id: -1,
            track_id: 2,
            track_type: "atrace_async_slice".into(),
            utid: 0,
            upid: 1,
            tid: 0,
            cookie: 42,
        });
        data.states.push(RawState { ts_ns: 1_000_000_000, dur_ns: 2_000_000_000, state: "Running".into(), cpu: 0, blocked: String::new(), utid: 1, tid: 100, upid: 1, pid: 100 });
        data.counters.push(RawCounter { ts_ns: 1_200_000_000, value: 12345.0, name: "FrameGpuTimeUs".into(), upid: 1, utid: 1 });
        data.counters.push(RawCounter { ts_ns: 1_300_000_000, value: 512.0, name: "RssMb".into(), upid: 1, utid: 1 });
        let opts = ParseOptions::default();
        let parsed = build_parsed_trace(&data, "android", &opts).unwrap();
        assert_eq!(parsed.platform, "android");
        assert_eq!(parsed.app_name, "demo");
        assert_eq!(parsed.spans.len(), 2);
        let present = parsed.spans.iter().find(|s| s.name == "PresentFrame").unwrap();
        assert_eq!(present.category, "Render");
        assert_eq!(present.span_type, "sync");
        assert_eq!(present.thread_name, "demo!demo");
        assert!((present.duration_ms - 100.0).abs() < 1e-6);
        let async_span = parsed.spans.iter().find(|s| s.name == "DecodeImage").unwrap();
        assert_eq!(async_span.span_type, "async");
        assert_eq!(async_span.cookie, Some(42));
        assert_eq!(parsed.counters.len(), 2);
        assert!(parsed.counters.iter().any(|c| c.category == "GPU" && c.name == "FrameGpuTimeUs" && c.value == 12345.0));
        assert!(parsed.counters.iter().any(|c| c.category == "Memory" && c.name == "RssMb"));
        assert!(parsed.has_sched_data);
        assert!(!parsed.has_cpu_samples);
        assert!(!parsed.frame_janks.is_empty(), "PresentFrame 100ms 应判为 Severe 卡顿");
        assert!(parsed.system_metrics.iter().any(|m| m.memory_rss_mb == Some(512.0)));
    }

    #[test]
    fn filters_processes_by_regex() {
        let mut data = ScriptData::default();
        data.bounds = Some((0, 1_000_000_000));
        data.processes.push(RawProcess { upid: 1, pid: 10, name: "com.example.app".into(), cmdline: "".into() });
        data.processes.push(RawProcess { upid: 2, pid: 20, name: "system_server".into(), cmdline: "".into() });
        data.threads.push(RawThread { utid: 1, tid: 10, upid: 1, name: "main".into(), is_main: true });
        data.threads.push(RawThread { utid: 2, tid: 20, upid: 2, name: "system_server".into(), is_main: true });
        for (upid, pid) in [(1u32, 10u32), (2u32, 20u32)] {
            data.slices.push(RawSlice {
                slice_id: pid as i64,
                ts_ns: 100_000_000,
                dur_ns: 10_000_000,
                name: "[Render] PresentFrame".into(),
                parent_id: -1,
                track_id: 1,
                track_type: "thread_execution".into(),
                utid: upid,
                upid,
                tid: pid,
                cookie: -1,
            });
        }
        let opts = ParseOptions {
            process_name_patterns: vec!["^com\\.example".into()],
            ..Default::default()
        };
        let parsed = build_parsed_trace(&data, "android", &opts).unwrap();
        assert_eq!(parsed.spans.len(), 1);
        assert_eq!(parsed.spans[0].pid, 10);
        assert_eq!(parsed.app_name, "com.example.app");
    }
}
