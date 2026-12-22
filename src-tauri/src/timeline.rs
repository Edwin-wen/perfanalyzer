//! 本地 HTML 时间线查看器生成。
//!
//! 数据流：标准化 Trace 数据库（SDK 打点 Span + ETL CPU 采样与符号化调用栈 + 线程调度状态）
//! → 模板所需的 timeline data JSON → 注入单文件 HTML 模板。
//!
//! 这里只消费 SDK 打点（`spans` 表）与性能数据（`cpu_samples` / `callstacks` /
//! `thread_states` 表），不涉及任何 KPL / KLog 产物。

use crate::storage::db;
use anyhow::{bail, Context, Result};
use chrono::Local;
use duckdb::Connection;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// 模板中内嵌 JSON 的占位符。
pub const DATA_PLACEHOLDER: &str = "__TIMELINE_DATA_PLACEHOLDER__";
/// 单文件查看器模板（编译期嵌入，运行时无需附带模板文件）。
pub const TEMPLATE_HTML: &str = include_str!("../resources/timeline_viewer_template.html");

/// 时间线行粒度（毫秒）：与模板默认行为一致，1ms / 行。
const ROW_MS: f64 = 1.0;
/// 线程阻塞等待区间的最短时长（毫秒），过滤掉过短的调度切片噪声。
const WAIT_MIN_MS: f64 = 10.0;
/// 单个样本最多保留的栈帧数（存储顺序为叶→根）。
const MAX_STACK_FRAMES: usize = 128;
/// 少于该行数的连续空洞不折叠。
const MIN_GAP_ROWS: usize = 3;

/// `get_timeline_view` 的返回值。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineView {
    /// 已填充数据、可直接作为本地 HTML 展示/导出的完整文档。
    pub html: String,
    pub span_count: usize,
    pub sample_count: usize,
    pub wait_count: usize,
    /// 符号表中的唯一帧数量。
    pub symbol_count: usize,
}

#[derive(Debug, Default)]
struct TimelineStats {
    span_count: usize,
    sample_count: usize,
    wait_count: usize,
    symbol_count: usize,
}

#[derive(Debug)]
struct ProcessOut {
    pid: u32,
    name: String,
    threads: BTreeMap<u32, String>,
    /// 概览泳道（主线程视图）使用的线程 ID：优先取 SDK Span 最集中的线程，
    /// 没有 Span 时退回解析器标记的主线程。
    main_tid: Option<u32>,
    span_counts: BTreeMap<u32, usize>,
    spans: Vec<Value>,
}

struct Tables {
    processes: BTreeMap<u32, ProcessOut>,
    names: Vec<String>,
    name_idx: HashMap<String, usize>,
    cats: Vec<String>,
    cat_idx: HashMap<String, usize>,
    symbols: Vec<Value>,
    symbol_idx: HashMap<(u8, String), usize>,
    symbol_resolved: Vec<bool>,
}

impl Tables {
    fn new() -> Self {
        Self {
            processes: BTreeMap::new(),
            names: Vec::new(),
            name_idx: HashMap::new(),
            cats: Vec::new(),
            cat_idx: HashMap::new(),
            symbols: Vec::new(),
            symbol_idx: HashMap::new(),
            symbol_resolved: Vec::new(),
        }
    }

    fn name_index(&mut self, name: &str) -> usize {
        if let Some(&i) = self.name_idx.get(name) {
            return i;
        }
        let i = self.names.len();
        self.names.push(name.to_string());
        self.name_idx.insert(name.to_string(), i);
        i
    }

    fn cat_index(&mut self, category: &str) -> usize {
        let key = if category.trim().is_empty() { "默认" } else { category.trim() };
        if let Some(&i) = self.cat_idx.get(key) {
            return i;
        }
        let i = self.cats.len();
        self.cats.push(key.to_string());
        self.cat_idx.insert(key.to_string(), i);
        i
    }

    fn symbol_index(&mut self, module: &str, symbol: &str) -> usize {
        let (display, class, resolved) = classify_frame(module, symbol);
        if let Some(&i) = self.symbol_idx.get(&(class, display.clone())) {
            return i;
        }
        let i = self.symbols.len();
        self.symbols.push(json!([class, display]));
        self.symbol_resolved.push(resolved);
        self.symbol_idx.insert((class, display), i);
        i
    }

    fn ensure_process(&mut self, pid: u32) -> &mut ProcessOut {
        self.processes.entry(pid).or_insert_with(|| ProcessOut {
            pid,
            name: format!("pid-{pid}"),
            threads: BTreeMap::new(),
            main_tid: None,
            span_counts: BTreeMap::new(),
            spans: Vec::new(),
        })
    }

    fn ensure_thread(&mut self, pid: u32, tid: u32, process_name: Option<&str>) {
        let p = self.ensure_process(pid);
        if p.name.starts_with("pid-") {
            if let Some(n) = process_name.filter(|n| !n.trim().is_empty()) {
                p.name = n.to_string();
            }
        }
        if tid != 0 {
            p.threads.entry(tid).or_insert_with(|| p.name.clone());
        }
    }
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

/// DbgHelp 未命中 PDB 时解析器给出的兜底符号形如 `module+0xRVA`。
fn is_fallback_symbol(module: &str, symbol: &str) -> bool {
    let m = module.trim();
    let s = symbol.trim();
    if m.is_empty() || m.eq_ignore_ascii_case("unknown") || m.eq_ignore_ascii_case("???") {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    if lower.is_empty()
        || lower == "unknown"
        || lower == "???"
        || lower == "?"
        || s.starts_with("0x")
        || s.starts_with("0X")
    {
        return true;
    }
    let prefix = format!("{}+0x", m.to_ascii_lowercase());
    lower.starts_with(&prefix)
}

fn is_kernel_module(module: &str) -> bool {
    let m = module.trim().to_ascii_lowercase();
    m.ends_with(".sys")
        || m.starts_with("ntoskrnl")
        || m.starts_with("ntkrnl")
        || m.starts_with("ntkrpamp")
        || m == "hal.dll"
        || m.starts_with("win32k")
}

/// Windows 系统用户态模块（仅用于调用栈配色；App 自身模块与第三方模块归为 c0）。
fn is_system_dll(module: &str) -> bool {
    const SYSTEM_DLLS: &[&str] = &[
        "ntdll.dll", "kernel32.dll", "kernelbase.dll", "kernel.appcore.dll", "user32.dll",
        "win32u.dll", "gdi32.dll", "gdi32full.dll", "ucrtbase.dll", "msvcrt.dll", "advapi32.dll",
        "rpcrt4.dll", "sechost.dll", "ole32.dll", "oleaut32.dll", "combase.dll", "shcore.dll",
        "shell32.dll", "shlwapi.dll", "imm32.dll", "ws2_32.dll", "mswsock.dll", "userenv.dll",
        "profapi.dll", "bcrypt.dll", "crypt32.dll", "msasn1.dll", "wintrust.dll", "winmm.dll",
        "dwmapi.dll", "uxtheme.dll", "comctl32.dll", "comdlg32.dll", "oleacc.dll",
        "windowscodecs.dll", "d3d11.dll", "dxgi.dll", "d2d1.dll", "dwrite.dll", "opengl32.dll",
        "glu32.dll", "version.dll", "psapi.dll", "dbghelp.dll", "netapi32.dll", "powrprof.dll",
        "propsys.dll", "wtsapi32.dll", "msvcp_win.dll", "msvcp140.dll", "vcruntime140.dll",
        "vcruntime140_1.dll", "clbcatq.dll", "explorerframe.dll", "thumbcache.dll",
        "textinputframework.dll", "coreuicomponents.dll", "windows.ui.dll", "winhttp.dll",
        "wininet.dll", "urlmon.dll", "dnsapi.dll", "iphlpapi.dll", "nsi.dll", "mpr.dll",
        "wkscli.dll", "srvcli.dll", "netutils.dll", "sspicli.dll", "schannel.dll", "ncrypt.dll",
        "cryptsp.dll", "twinapi.appcore.dll", "dcomp.dll", "dxcore.dll", "d3dcompiler_47.dll",
        "evr.dll", "mfplat.dll", "mfreadwrite.dll", "mfuuid.dll", "msmpeg2vdec.dll",
        "iertutil.dll", "netmsg.dll", "mswsock.dll", "winnsi.dll", "winnlsres.dll",
    ];
    let m = module.trim().to_ascii_lowercase();
    SYSTEM_DLLS.contains(&m.as_str()) || m.starts_with("api-ms-win-") || m.starts_with("ext-ms-win-")
}

/// 返回 (展示文本, 配色类别, 是否已符号化)。
/// 类别：0=应用/第三方用户态，1=系统用户态，2=内核，3=未解析/未知。
fn classify_frame(module: &str, symbol: &str) -> (String, u8, bool) {
    let m = module.trim();
    let s = symbol.trim();
    let fallback = is_fallback_symbol(m, s);
    let class = if fallback {
        3
    } else if is_kernel_module(m) {
        2
    } else if is_system_dll(m) {
        1
    } else {
        0
    };

    let display = if s.is_empty() {
        if m.is_empty() {
            "<unknown>".to_string()
        } else {
            format!("{m}!<unknown>")
        }
    } else if s.contains('!') || m.is_empty() || m.eq_ignore_ascii_case("unknown") {
        s.to_string()
    } else if fallback {
        // `module+0xRVA` → `module!0xRVA`，未解析帧一眼可辨
        match s.rsplit_once("+0x") {
            Some((_, rva)) if lower_eq_module(m, s) => format!("{m}!0x{rva}"),
            _ => s.to_string(),
        }
    } else {
        format!("{m}!{s}")
    };
    (display, class, !fallback)
}

fn lower_eq_module(module: &str, symbol: &str) -> bool {
    let lower = symbol.to_ascii_lowercase();
    lower.starts_with(&format!("{}+0x", module.to_ascii_lowercase()))
}

fn parse_meta(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = conn.prepare("SELECT key, value FROM trace_meta")?;
    let mut rows = stmt.query([])?;
    let mut meta = HashMap::new();
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let value: Option<String> = row.get(1).ok();
        if key == "summary_json" {
            continue;
        }
        if let Some(v) = value {
            meta.insert(key, v);
        }
    }
    Ok(meta)
}

fn load_threads(conn: &Connection, tables: &mut Tables) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT pid, tid, process_name, thread_name, is_main FROM threads ORDER BY pid, tid",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let pid: i32 = row.get(0)?;
        let tid: i32 = row.get(1)?;
        let process_name: Option<String> = row.get(2).ok().flatten();
        let thread_name: Option<String> = row.get(3).ok().flatten();
        let is_main: Option<bool> = row.get(4).ok().flatten();
        let pid = pid.max(0) as u32;
        let tid = tid.max(0) as u32;
        let proc_name = process_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("pid-{pid}"));
        let p = tables.ensure_process(pid);
        p.name = proc_name.clone();
        if is_main == Some(true) && tid != 0 {
            p.main_tid = Some(tid);
        }
        if tid != 0 {
            // ETL 解析器生成的线程名是 `进程名!TID`，展示时仅保留进程名；其它平台给出的
            // 自定义线程名（如 MainThread / Worker）优先保留。
            let generated = format!("{proc_name}!{tid}");
            let custom = thread_name
                .as_deref()
                .map(str::trim)
                .filter(|n| {
                    !n.is_empty()
                        && *n != generated
                        && *n != proc_name
                        && *n != tid.to_string()
                        && *n != format!("pid-{pid}!{tid}")
                })
                .map(str::to_string);
            p.threads.insert(tid, custom.unwrap_or(proc_name.clone()));
        }
    }
    Ok(())
}

struct RawSpan {
    span_id: i64,
    parent_id: Option<i64>,
    pid: u32,
    tid: u32,
    category: String,
    name: String,
    start_ms: f64,
    duration_ms: f64,
}

fn compute_depth(
    id: i64,
    parents: &HashMap<i64, Option<i64>>,
    memo: &mut HashMap<i64, usize>,
    visiting: &mut HashSet<i64>,
) -> usize {
    if let Some(&d) = memo.get(&id) {
        return d;
    }
    if !visiting.insert(id) {
        return 0;
    }
    let depth = match parents.get(&id).copied().flatten() {
        Some(parent) if parent != id && parents.contains_key(&parent) => {
            compute_depth(parent, parents, memo, visiting).saturating_add(1)
        }
        _ => 0,
    };
    visiting.remove(&id);
    // 打点层级通常不会很深，限制展示缩进避免异常数据撑爆行内空间
    let depth = depth.min(32);
    memo.insert(id, depth);
    depth
}

fn load_spans(
    conn: &Connection,
    tables: &mut Tables,
    min_start: &mut f64,
    max_end: &mut f64,
) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT span_id, parent_id, pid, tid, category, name, start_ms, duration_ms \
         FROM spans ORDER BY start_ms, span_id",
    )?;
    let mut rows = stmt.query([])?;
    let mut raw: Vec<RawSpan> = Vec::new();
    while let Some(row) = rows.next()? {
        let span_id: i64 = row.get(0)?;
        let parent_id: Option<i64> = row.get(1).ok().flatten();
        let pid: i32 = row.get(2)?;
        let tid: i32 = row.get(3)?;
        let category: Option<String> = row.get(4).ok().flatten();
        let name: Option<String> = row.get(5).ok().flatten();
        let start_ms: f64 = row.get(6)?;
        let duration_ms: f64 = row.get(7)?;
        if !start_ms.is_finite() || !duration_ms.is_finite() {
            continue;
        }
        raw.push(RawSpan {
            span_id,
            parent_id,
            pid: pid.max(0) as u32,
            tid: tid.max(0) as u32,
            category: category.unwrap_or_default(),
            name: name.unwrap_or_default(),
            start_ms,
            duration_ms: duration_ms.max(0.0),
        });
    }
    let parents: HashMap<i64, Option<i64>> = raw.iter().map(|s| (s.span_id, s.parent_id)).collect();
    let mut depth_memo: HashMap<i64, usize> = HashMap::new();
    for s in raw {
        let depth = compute_depth(s.span_id, &parents, &mut depth_memo, &mut HashSet::new());
        let ni = tables.name_index(&s.name);
        let ci = tables.cat_index(&s.category);
        let pid = s.pid;
        let begin = round3(s.start_ms);
        let end = round3(s.start_ms + s.duration_ms);
        *min_start = min_start.min(s.start_ms);
        *max_end = max_end.max(s.start_ms + s.duration_ms);
        tables.ensure_thread(pid, s.tid, None);
        let p = tables.ensure_process(pid);
        *p.span_counts.entry(s.tid).or_insert(0) += 1;
        // [tid, nameIdx, beginMs, endMs, depth, truncated, categoryIdx]
        p.spans.push(json!([s.tid, ni, begin, end, depth, 0, ci]));
    }
    Ok(())
}

/// 为每个进程确定概览泳道展示的主线程。
///
/// SDK Span 是判断业务主线程最可靠的信号：例如 et.exe 的主线程 ID 往往不等于
/// 进程 PID，解析器的通用兜底（PresentFrame / tid==pid / 最小 tid）可能落在
/// 只有少量采样的启动线程上。因此有 Span 时选 Span 数最多的线程（并列取较小 tid），
/// 没有 Span 的进程（如 wps.exe / wpscloudsvr.exe）再退回解析器标记的主线程。
fn choose_main_threads(tables: &mut Tables) {
    for p in tables.processes.values_mut() {
        if let Some((&tid, _)) = p
            .span_counts
            .iter()
            .max_by_key(|(&tid, &count)| (count, std::cmp::Reverse(tid)))
        {
            p.main_tid = Some(tid);
        } else if p.main_tid.is_none() {
            p.main_tid = if p.threads.contains_key(&p.pid) {
                Some(p.pid)
            } else {
                p.threads.keys().next().copied()
            };
        }
    }
}

fn load_callstacks(conn: &Connection) -> Result<HashMap<i64, Vec<(String, String)>>> {
    let mut stmt = conn.prepare(
        "SELECT stack_hash, depth, module_name, symbol_name FROM callstacks ORDER BY stack_hash, depth",
    )?;
    let mut rows = stmt.query([])?;
    let mut out: HashMap<i64, Vec<(String, String)>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let hash: i64 = row.get(0)?;
        let module: Option<String> = row.get(2).ok().flatten();
        let symbol: Option<String> = row.get(3).ok().flatten();
        out.entry(hash)
            .or_default()
            .push((module.unwrap_or_default(), symbol.unwrap_or_default()));
    }
    Ok(out)
}

fn load_samples(
    conn: &Connection,
    tables: &mut Tables,
    stacks: &HashMap<i64, Vec<(String, String)>>,
    scope: Option<&HashSet<u32>>,
    max_end: &mut f64,
) -> Result<(Vec<Value>, usize, usize)> {
    let mut stmt = conn.prepare(
        "SELECT ts_ms, pid, tid, cpu_core, stack_hash FROM cpu_samples ORDER BY ts_ms, sample_id",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    let mut total_slots = 0usize;
    let mut resolved_slots = 0usize;
    let mut stack_cache: HashMap<i64, Vec<usize>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let ts_ms: f64 = row.get(0)?;
        let pid: i32 = row.get(1)?;
        let tid: i32 = row.get(2)?;
        let cpu_core: Option<i32> = row.get(3).ok().flatten();
        let stack_id: Option<i64> = row.get(4).ok().flatten();
        if !ts_ms.is_finite() {
            continue;
        }
        let pid = pid.max(0) as u32;
        let tid = tid.max(0) as u32;
        // 系统级 ETL 会包含全机所有进程的采样；时间线只展示有 SDK 打点的目标进程。
        if let Some(scope) = scope {
            if !scope.contains(&pid) {
                continue;
            }
        }
        *max_end = max_end.max(ts_ms);
        tables.ensure_thread(pid, tid, None);
        let frames: Vec<usize> = if let Some(id) = stack_id {
            if let Some(cached) = stack_cache.get(&id) {
                cached.clone()
            } else {
                let mut idxs = Vec::new();
                if let Some(frames) = stacks.get(&id) {
                    for (module, symbol) in frames.iter().take(MAX_STACK_FRAMES) {
                        idxs.push(tables.symbol_index(module, symbol));
                    }
                }
                stack_cache.insert(id, idxs.clone());
                idxs
            }
        } else {
            Vec::new()
        };
        for &fi in &frames {
            total_slots += 1;
            if tables.symbol_resolved.get(fi).copied().unwrap_or(false) {
                resolved_slots += 1;
            }
        }
        out.push(json!([
            round3(ts_ms),
            pid,
            tid,
            cpu_core.unwrap_or(-1),
            frames
        ]));
    }
    Ok((out, total_slots, resolved_slots))
}

struct RawWait {
    pid: u32,
    tid: u32,
    start_ms: f64,
    end_ms: f64,
    reason: String,
}

fn load_waits(
    conn: &Connection,
    tables: &mut Tables,
    scope: Option<&HashSet<u32>>,
    min_start: &mut f64,
    max_end: &mut f64,
) -> Result<(Vec<RawWait>, BTreeSet<String>)> {
    let mut stmt = conn.prepare(
        "SELECT pid, tid, start_ms, duration_ms, state, wait_reason FROM thread_states \
         WHERE state NOT IN ('Running', 'Runnable') AND duration_ms > 0 ORDER BY start_ms",
    )?;
    let mut rows = stmt.query([])?;
    let mut waits = Vec::new();
    let mut reasons: BTreeSet<String> = BTreeSet::new();
    while let Some(row) = rows.next()? {
        let pid: i32 = row.get(0)?;
        let tid: i32 = row.get(1)?;
        let start_ms: f64 = row.get(2)?;
        let duration_ms: f64 = row.get(3)?;
        let state: Option<String> = row.get(4).ok().flatten();
        let reason: Option<String> = row.get(5).ok().flatten();
        if !start_ms.is_finite() || !duration_ms.is_finite() || duration_ms < WAIT_MIN_MS {
            continue;
        }
        let pid = pid.max(0) as u32;
        let tid = tid.max(0) as u32;
        if pid == 0 || tid == 0 {
            continue;
        }
        if let Some(scope) = scope {
            if !scope.contains(&pid) {
                continue;
            }
        }
        let reason = reason
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| state.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "Blocked".to_string());
        *min_start = min_start.min(start_ms);
        *max_end = max_end.max(start_ms + duration_ms);
        tables.ensure_thread(pid, tid, None);
        reasons.insert(reason.clone());
        waits.push(RawWait {
            pid,
            tid,
            start_ms,
            end_ms: start_ms + duration_ms,
            reason,
        });
    }
    Ok((waits, reasons))
}

fn compute_gaps(
    start_ms: f64,
    row_ms: f64,
    row_count: usize,
    processes: &[Value],
    sample_times: &[f64],
    first_span_ms: Option<f64>,
) -> Vec<Value> {
    if row_count == 0 || row_ms <= 0.0 {
        return Vec::new();
    }
    let mut has_data = vec![false; row_count];
    let row_of = |t: f64| -> Option<usize> {
        let r = ((t - start_ms) / row_ms).floor();
        if r.is_finite() && r >= 0.0 && (r as usize) < row_count {
            Some(r as usize)
        } else {
            None
        }
    };
    for p in processes {
        if let Some(spans) = p.get("spans").and_then(Value::as_array) {
            for sp in spans {
                let (Some(b), Some(e)) = (
                    sp.get(2).and_then(Value::as_f64),
                    sp.get(3).and_then(Value::as_f64),
                ) else {
                    continue;
                };
                let (Some(r0), Some(r1)) = (row_of(b), row_of(e.max(b))) else {
                    continue;
                };
                for r in r0..=r1 {
                    has_data[r] = true;
                }
            }
        }
    }
    for &t in sample_times {
        if let Some(r) = row_of(t) {
            has_data[r] = true;
        }
    }

    let mut gaps = Vec::new();
    let mut i = 0usize;
    while i < row_count {
        if has_data[i] {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < row_count && !has_data[j] {
            j += 1;
        }
        if j - i >= MIN_GAP_ROWS {
            let t0 = start_ms + i as f64 * row_ms;
            let t1 = start_ms + j as f64 * row_ms;
            let label = match first_span_ms {
                Some(first) if t1 <= first + 1e-9 => {
                    "启动加载期（首个 SDK 打点前，无观测数据）"
                }
                Some(first) if t0 >= first - 1e-9 => {
                    "SDK 打点覆盖空洞（该区间无打点与采样）"
                }
                _ => "无观测区间（无打点与采样）",
            };
            gaps.push(json!([
                i,
                j - 1,
                (t0 * 10.0).round() / 10.0,
                (t1 * 10.0).round() / 10.0,
                label
            ]));
        }
        i = j;
    }
    gaps
}

/// 从只读 DuckDB 组装模板所需的 timeline data JSON。
fn build_timeline_json(conn: &Connection) -> Result<(String, TimelineStats)> {
    let meta_map = parse_meta(conn)?;
    let get_meta = |k: &str| meta_map.get(k).map(String::as_str).unwrap_or("");
    let app_name = get_meta("app_name");
    let platform = get_meta("platform");
    let source_file = get_meta("source_file");
    let duration_ms = get_meta("duration_ms").parse::<f64>().unwrap_or(0.0);

    let mut tables = Tables::new();
    load_threads(conn, &mut tables).context("读取 threads 表失败")?;

    let mut min_start = 0.0f64;
    let mut max_end = if duration_ms.is_finite() { duration_ms.max(1.0) } else { 1.0 };
    load_spans(conn, &mut tables, &mut min_start, &mut max_end).context("读取 spans 表失败")?;
    choose_main_threads(&mut tables);
    // 导入时显式指定了目标 PID / 进程名过滤：以当时命中的目标进程集合为准，
    // 即使其中某些进程（如 wps.exe / wpscloudsvr.exe）只有 CPU 采样、没有 SDK Span，
    // 也要保留它们的线程、采样与等待区间。
    let explicit_scope: Option<HashSet<u32>> = meta_map
        .get("target_scope_pids")
        .and_then(|s| serde_json::from_str::<Vec<u32>>(s).ok())
        .map(|v| v.into_iter().collect());
    let explicit_process_scope = explicit_scope.is_some();
    let scope = if explicit_scope.is_some() {
        explicit_scope
    } else {
        // 未显式过滤（全系统录制）或旧版本数据库：默认只展示有 SDK 打点的进程；
        // 完全没有 Span 时退化为不按 PID 过滤。
        let target_pids: HashSet<u32> = tables
            .processes
            .values()
            .filter(|p| !p.spans.is_empty())
            .map(|p| p.pid)
            .collect();
        if target_pids.is_empty() {
            None
        } else {
            Some(target_pids)
        }
    };
    let stacks = load_callstacks(conn).context("读取 callstacks 表失败")?;
    let (samples, total_slots, resolved_slots) =
        load_samples(conn, &mut tables, &stacks, scope.as_ref(), &mut max_end)
            .context("读取 cpu_samples 表失败")?;
    let (raw_waits, reason_set) =
        load_waits(conn, &mut tables, scope.as_ref(), &mut min_start, &mut max_end)
            .context("读取 thread_states 表失败")?;

    let wait_reasons: Vec<String> = reason_set.into_iter().collect();
    let reason_idx: HashMap<&str, usize> = wait_reasons
        .iter()
        .enumerate()
        .map(|(i, r)| (r.as_str(), i))
        .collect();
    let waits: Vec<Value> = raw_waits
        .iter()
        .map(|w| {
            json!([
                w.pid,
                w.tid,
                round3(w.start_ms),
                round3(w.end_ms),
                -1,
                -1,
                reason_idx.get(w.reason.as_str()).copied().unwrap_or(0),
                -1
            ])
        })
        .collect();

    let start_ms = if min_start < 0.0 { min_start.floor() } else { 0.0 };
    let mut end_ms = max_end.max(start_ms + 1.0);
    if end_ms.is_finite() {
        // 对齐到整毫秒，避免浮点尾数导致多出一行几乎为空的记录
        end_ms = (end_ms * 1000.0).ceil() / 1000.0;
    }
    let span_total: usize = tables.processes.values().map(|p| p.spans.len()).sum();
    let sample_count = samples.len();
    let wait_count = waits.len();
    let row_count = (((end_ms - start_ms) / ROW_MS) - 1e-9).ceil().max(1.0) as usize;

    // 进程按 pid 升序输出（BTreeMap 已排序）；线程映射键必须为字符串
    let mut processes_json: Vec<Value> = Vec::with_capacity(tables.processes.len());
    for (_, p) in &tables.processes {
        if let Some(scope) = scope.as_ref() {
            if !scope.contains(&p.pid) {
                continue;
            }
        }
        let threads: Map<String, Value> = p
            .threads
            .iter()
            .map(|(tid, name)| (tid.to_string(), Value::String(name.clone())))
            .collect();
        processes_json.push(json!({
            "pid": p.pid,
            "name": p.name,
            "main_tid": p.main_tid,
            "threads": Value::Object(threads),
            "spans": p.spans,
        }));
    }

    let sample_times: Vec<f64> = samples
        .iter()
        .filter_map(|s| s.get(0).and_then(Value::as_f64))
        .collect();
    let first_span_ms = processes_json
        .iter()
        .filter_map(|p| p.get("spans").and_then(Value::as_array))
        .flat_map(|spans| spans.iter())
        .filter_map(|sp| sp.get(2).and_then(Value::as_f64))
        .fold(None::<f64>, |acc, t| Some(acc.map_or(t, |a| a.min(t))));
    let gaps = compute_gaps(
        start_ms,
        ROW_MS,
        row_count,
        &processes_json,
        &sample_times,
        first_span_ms,
    );

    let warnings: Vec<String> = serde_json::from_str::<Vec<String>>(get_meta("data_notes"))
        .unwrap_or_default()
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect();

    let symbol_resolved_ratio = if total_slots > 0 {
        resolved_slots as f64 / total_slots as f64
    } else {
        0.0
    };

    let meta = json!({
        "version": 1,
        "generated": Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
        "app_name": app_name,
        "platform": platform,
        "source_file": source_file,
        "row_ms": ROW_MS,
        "start_ms": round3(start_ms),
        "end_ms": round3(end_ms),
        "row_count": row_count,
        "stack_order": "leaf_to_root",
        // 显式指定了目标 PID / 进程名正则：概览泳道绘制全部命中进程（含仅采样无 Span 的进程）
        "explicit_process_scope": explicit_process_scope,
        "samples_source": if sample_count > 0 { "cpu_samples" } else { "none" },
        "symbol_resolved_ratio": round4(symbol_resolved_ratio),
        "waits": {
            "min_ms": WAIT_MIN_MS,
            "count": wait_count,
            "source": if wait_count > 0 { "etl_thread_states" } else { "none" }
        },
        "warnings": warnings,
        "gaps": gaps,
    });

    let stats = TimelineStats {
        span_count: span_total,
        sample_count,
        wait_count,
        symbol_count: tables.symbols.len(),
    };
    let data = json!({
        "meta": meta,
        "nametab": tables.names,
        "cattab": tables.cats,
        "symtab": tables.symbols,
        "processes": processes_json,
        "samples": samples,
        "waits": waits,
        "wait_reasons": wait_reasons,
    });
    let payload = serde_json::to_string(&data)?;
    Ok((payload, stats))
}

/// 把 JSON 安全地注入单文件 HTML 模板。
pub fn inject_timeline_data(template: &str, payload: &str) -> Result<String> {
    let Some(pos) = template.find(DATA_PLACEHOLDER) else {
        bail!("时间线 HTML 模板缺少数据占位符 {DATA_PLACEHOLDER}");
    };
    // `</script>` 等序列不能原样出现在内嵌脚本中；`<\/` 在 JSON 字符串里仍是合法转义。
    let escaped = payload.replace("</", "<\\/");
    let mut html = String::with_capacity(template.len() + escaped.len());
    html.push_str(&template[..pos]);
    html.push_str(&escaped);
    html.push_str(&template[pos + DATA_PLACEHOLDER.len()..]);
    Ok(html)
}

fn render_with_conn(conn: &Connection) -> Result<TimelineView> {
    let (payload, stats) = build_timeline_json(conn)?;
    let html = inject_timeline_data(TEMPLATE_HTML, &payload)?;
    Ok(TimelineView {
        html,
        span_count: stats.span_count,
        sample_count: stats.sample_count,
        wait_count: stats.wait_count,
        symbol_count: stats.symbol_count,
    })
}

/// 从已导入的 Trace 数据库生成中间区域/导出用的单文件 HTML 时间线。
pub fn render_timeline_view(db_path: &str) -> Result<TimelineView> {
    let path = db::validate_db_path(db_path)?;
    let conn = db::open_readonly(&path.to_string_lossy())?;
    render_with_conn(&conn)
}

/// 把生成的单文件 HTML 写到用户指定路径，返回写入的路径。
pub fn export_timeline_html(db_path: &str, out_path: &str) -> Result<String> {
    let view = render_timeline_view(db_path)?;
    std::fs::write(out_path, view.html.as_bytes())
        .with_context(|| format!("写入时间线 HTML 失败: {out_path}"))?;
    Ok(out_path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::models::ParsedTrace;

    fn temp_db_path(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("perfanalyzer_timeline_tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{tag}_{}_{}.duckdb", std::process::id(), round3(123.0) as i64))
    }

    fn render_trace(trace: &ParsedTrace, tag: &str) -> (String, TimelineView) {
        let db_path = temp_db_path(tag);
        let db_str = db_path.to_string_lossy().to_string();
        db::write_parsed_trace(&db_str, trace).unwrap();
        let conn = db::open_readwrite(&db_str).unwrap();
        let (payload, _) = build_timeline_json(&conn).unwrap();
        drop(conn);
        let view = render_timeline_view(&db_str).unwrap();
        let _ = std::fs::remove_file(&db_path);
        (payload, view)
    }

    fn embedded_json(html: &str) -> Value {
        let marker = "<script id=\"timeline-data\" type=\"application/json\">";
        let start = html.find(marker).expect("missing data script") + marker.len();
        let end = html[start..].find("</script>").expect("missing closing script") + start;
        serde_json::from_str(&html[start..end]).expect("embedded JSON must parse")
    }

    #[test]
    fn mock_trace_produces_complete_timeline_data() {
        let trace = crate::mock::build_mock_trace(60.0);
        let (_, view) = render_trace(&trace, "mock");
        assert!(!view.html.contains(DATA_PLACEHOLDER));
        assert!(view.span_count > 100);
        assert!(view.sample_count > 0);
        assert!(view.wait_count > 0);
        let data = embedded_json(&view.html);
        assert_eq!(data["meta"]["row_ms"], 1.0);
        assert_eq!(data["meta"]["samples_source"], "cpu_samples");
        assert_eq!(data["meta"]["stack_order"], "leaf_to_root");
        assert_eq!(data["meta"]["explicit_process_scope"], false);
        let spans: usize = data["processes"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p["spans"].as_array().unwrap().iter())
            .count();
        assert_eq!(spans, view.span_count);
        // 每个 span 有 7 个字段：tid, ni, begin, end, depth, truncated, ci
        let first_span = &data["processes"][0]["spans"][0];
        assert_eq!(first_span.as_array().unwrap().len(), 7);
        // 主线程：Span 最集中的线程（MockApp 主线程 4242 有很多 PresentFrame）
        assert_eq!(data["processes"][0]["main_tid"], 4242);
        // 嵌套子 span 深度应大于父 span
        let p = &data["processes"][0];
        let names = data["nametab"].as_array().unwrap();
        let deep = p["spans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| names[s[1].as_u64().unwrap() as usize] == "SleepBlocked")
            .expect("mock trace has nested SleepBlocked span");
        assert!(deep[4].as_u64().unwrap() >= 1);
        // CPU 采样栈帧已映射到符号表
        let sample = &data["samples"][0];
        assert_eq!(sample.as_array().unwrap().len(), 5);
        assert!(!sample[4].as_array().unwrap().is_empty());
        let symtab = data["symtab"].as_array().unwrap();
        let sym = &symtab[sample[4][0].as_u64().unwrap() as usize];
        assert!(sym[1].as_str().unwrap().contains("mockapp.exe!"));
        assert_eq!(sym[0], 0);
        assert!(data["waits"].as_array().unwrap().len() == view.wait_count);
        assert!(!data["wait_reasons"].as_array().unwrap().is_empty());
        assert_eq!(data["meta"]["symbol_resolved_ratio"], 1.0);
    }

    #[test]
    fn html_escaping_keeps_script_block_intact() {
        let payload = r#"{"symtab":[[3,"evil!</script><script>alert(1)</script>"]]}"#;
        let html = inject_timeline_data(
            "<script id=\"timeline-data\" type=\"application/json\">__TIMELINE_DATA_PLACEHOLDER__</script>",
            payload,
        )
        .unwrap();
        assert_eq!(html.matches("</script>").count(), 1);
        assert!(html.contains("<\\/script>"));
        let value: Value = serde_json::from_str(
            &html[html.find('>').unwrap() + 1..html.rfind("</script>").unwrap()],
        )
        .unwrap();
        assert!(value["symtab"][0][1].as_str().unwrap().contains("</script>"));
    }

    #[test]
    fn unresolved_frames_are_marked_not_fabricated() {
        let (display, class, resolved) = classify_frame("kbase.dll", "kbase.dll+0x1A2B");
        assert_eq!(display, "kbase.dll!0x1A2B");
        assert_eq!(class, 3);
        assert!(!resolved);
        let (display, class, resolved) = classify_frame("ntdll.dll", "RtlUserThreadStart");
        assert_eq!(display, "ntdll.dll!RtlUserThreadStart");
        assert_eq!(class, 1);
        assert!(resolved);
        let (display, class, resolved) = classify_frame("ntoskrnl.exe", "KiSystemServiceStart");
        assert_eq!(display, "ntoskrnl.exe!KiSystemServiceStart");
        assert_eq!(class, 2);
        assert!(resolved);
    }

    #[test]
    fn timeline_scopes_samples_and_waits_to_instrumented_processes() {
        use crate::storage::models::*;
        let frame = |module: &str, symbol: &str| SymbolFrame {
            module: module.into(),
            symbol: symbol.into(),
            address: "0x1000".into(),
        };
        let span = |span_id, parent_id, pid, name: &str, start_ms, duration_ms| ParsedSpan {
            span_id,
            parent_id,
            pid,
            tid: pid + 1,
            span_type: "sync".into(),
            cookie: None,
            category: "Render".into(),
            name: name.into(),
            thread_name: String::new(),
            start_ms,
            duration_ms,
            cpu_time_ms: None,
            wait_time_ms: None,
        };
        let state = |pid, start_ms, duration_ms| ParsedThreadState {
            pid,
            tid: pid + 1,
            start_ms,
            duration_ms,
            state: "Blocked".into(),
            wait_reason: "WrQueue".into(),
            cpu_core: 0,
        };
        let trace = ParsedTrace {
            platform: "windows".into(),
            app_name: "app.exe".into(),
            duration_ms: 500.0,
            threads: vec![
                ParsedThread { pid: 100, tid: 101, process_name: "app.exe".into(), thread_name: "app.exe!101".into(), is_main: true },
                ParsedThread { pid: 200, tid: 201, process_name: "other.exe".into(), thread_name: "other.exe!201".into(), is_main: true },
            ],
            spans: vec![span(1, None, 100, "Frame", 100.0, 60.0), span(2, Some(1), 100, "Parse", 110.0, 20.0)],
            counters: vec![],
            thread_states: vec![state(100, 120.0, 30.0), state(200, 120.0, 45.0)],
            samples: vec![
                ParsedSample { sample_id: 1, ts_ms: 125.0, pid: 100, tid: 101, cpu_core: 1, weight: 1.0, stack_id: 1, stack: vec![] },
                ParsedSample { sample_id: 2, ts_ms: 126.0, pid: 200, tid: 201, cpu_core: 2, weight: 1.0, stack_id: 2, stack: vec![] },
            ],
            callstacks: vec![
                (1, vec![frame("app.exe", "Parse"), frame("app.exe", "Frame")]),
                (2, vec![frame("other.dll", "Noise"), frame("ntdll.dll", "RtlUserThreadStart")]),
            ],
            ..Default::default()
        };
        let (_, view) = render_trace(&trace, "scope");
        let data = embedded_json(&view.html);
        assert_eq!(view.span_count, 2);
        assert_eq!(view.sample_count, 1);
        assert_eq!(view.wait_count, 1);
        let processes = data["processes"].as_array().unwrap();
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0]["pid"], 100);
        assert_eq!(processes[0]["name"], "app.exe");
        assert_eq!(processes[0]["spans"].as_array().unwrap().len(), 2);
        assert_eq!(processes[0]["spans"][1][4], 1);
        assert_eq!(data["samples"].as_array().unwrap().len(), 1);
        assert_eq!(data["samples"][0][1], 100);
        assert_eq!(data["waits"].as_array().unwrap().len(), 1);
        assert_eq!(data["waits"][0][0], 100);
        assert!(data["symtab"].as_array().unwrap().iter().all(|s| !s[1].as_str().unwrap().contains("other.dll")));
        assert_eq!(data["meta"]["symbol_resolved_ratio"], 1.0);
        assert!(data["meta"]["gaps"].as_array().is_some());

        // 导入时显式指定了进程范围（例如 ^et\.exe$;^wps）：即使目标是“仅采样、
        // 没有 SDK Span”的进程，也必须保留其采样栈与等待区间。
        let mut scoped_trace = trace.clone();
        scoped_trace
            .meta
            .insert("target_scope_pids".into(), "[100,200]".into());
        let (_, scoped_view) = render_trace(&scoped_trace, "scope_explicit");
        let scoped = embedded_json(&scoped_view.html);
        assert_eq!(scoped["meta"]["explicit_process_scope"], true);
        let scoped_procs = scoped["processes"].as_array().unwrap();
        assert_eq!(scoped_procs.len(), 2);
        assert_eq!(scoped_procs[0]["pid"], 100);
        assert_eq!(scoped_procs[1]["pid"], 200);
        assert_eq!(scoped_procs[1]["name"], "other.exe");
        assert_eq!(scoped_procs[0]["main_tid"], 101);
        assert_eq!(scoped_procs[1]["main_tid"], 201);
        assert!(scoped_procs[1]["spans"].as_array().unwrap().is_empty());
        assert_eq!(scoped_view.sample_count, 2);
        assert_eq!(scoped_view.wait_count, 2);
        assert!(scoped["samples"].as_array().unwrap().iter().any(|s| s[1] == 200));
        assert!(scoped["waits"].as_array().unwrap().iter().any(|w| w[0] == 200));
        assert!(scoped["symtab"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s[1].as_str().unwrap().contains("other.dll!Noise")));
    }
}
