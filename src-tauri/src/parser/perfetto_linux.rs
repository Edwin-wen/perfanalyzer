//! Linux / Perfetto 解析器：
//! - 通过 Perfetto `trace_processor_shell` 执行单条 SQL，从 `.pftrace`、ftrace 文本、
//!   `perf.data`（v59+）以及 trace-cmd 导出的文本中提取标准数据；
//! - 通过 `llvm-symbolizer` 对未内联符号化的用户态调用栈帧进行离线还原；
//! - 输出与 Windows ETW 解析器一致的标准化 `ParsedTrace`。

use crate::storage::models::*;
use anyhow::{anyhow, bail, Result};
use regex::RegexBuilder;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// 外部工具发现
// ---------------------------------------------------------------------------

fn exe_dir_candidates(name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(name));
            out.push(dir.join("binaries").join(name));
            if let Some(parent) = dir.parent() {
                out.push(parent.join(name));
                out.push(parent.join("binaries").join(name));
                // Linux 安装包（deb / AppImage）资源目录：/usr/lib/<package_name>/binaries/
                // 或 $APPDIR/usr/lib/<package_name>/binaries/（Tauri resource_dir 布局）。
                for pkg in ["perfanalyzer", "PerfAnalyzer"] {
                    out.push(parent.join("lib").join(pkg).join("binaries").join(name));
                    out.push(parent.join("lib").join(pkg).join(name));
                }
                if let Some(grand) = parent.parent() {
                    out.push(grand.join("binaries").join(name));
                }
            }
        }
    }
    // 开发/测试时（cargo run / cargo test）二进制位于 target/debug，源码目录下的 binaries 可作为兜底。
    out.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("binaries")
            .join(name),
    );
    out
}

/// 在 PATH 中查找可执行文件。
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// 查找 Perfetto `trace_processor_shell`：环境变量 PA_TRACE_PROCESSOR > 应用目录 > 源码 binaries > PATH > 常见路径。
pub fn find_trace_processor() -> Option<PathBuf> {
    static CACHE: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            if let Some(p) = std::env::var_os("PA_TRACE_PROCESSOR") {
                let p = PathBuf::from(p);
                if p.is_file() {
                    return Some(p);
                }
            }
            for cand in exe_dir_candidates("trace_processor_shell") {
                if cand.is_file() {
                    return Some(cand);
                }
            }
            if let Some(p) = which("trace_processor_shell") {
                return Some(p);
            }
            for p in [
                "/usr/local/bin/trace_processor_shell",
                "/usr/bin/trace_processor_shell",
                "/opt/perfetto/trace_processor_shell",
                "/opt/perfetto/bin/trace_processor_shell",
            ] {
                let p = PathBuf::from(p);
                if p.is_file() {
                    return Some(p);
                }
            }
            if let Some(home) = std::env::var_os("HOME") {
                for rel in [
                    ".local/bin/trace_processor_shell",
                    "perfetto/trace_processor_shell",
                    "perfetto/out/linux/trace_processor_shell",
                ] {
                    let p = PathBuf::from(&home).join(rel);
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
            None
        })
        .clone()
}

/// 查找 `llvm-symbolizer`：环境变量 PA_LLVM_SYMBOLIZER > PATH > 常见安装路径。
pub fn find_symbolizer() -> Option<PathBuf> {
    static CACHE: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            if let Some(p) = std::env::var_os("PA_LLVM_SYMBOLIZER") {
                let p = PathBuf::from(p);
                if p.is_file() {
                    return Some(p);
                }
            }
            for name in [
                "llvm-symbolizer",
                "llvm-symbolizer-20",
                "llvm-symbolizer-19",
                "llvm-symbolizer-18",
                "llvm-symbolizer-17",
                "llvm-symbolizer-16",
                "llvm-symbolizer-15",
                "llvm-symbolizer-14",
            ] {
                if let Some(p) = which(name) {
                    return Some(p);
                }
            }
            let mut cands: Vec<PathBuf> = Vec::new();
            if let Ok(rd) = std::fs::read_dir("/usr/lib") {
                for ent in rd.flatten() {
                    let name = ent.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("llvm-") {
                        cands.push(ent.path().join("bin/llvm-symbolizer"));
                    }
                }
            }
            cands.sort();
            cands.reverse();
            for c in cands {
                if c.is_file() {
                    return Some(c);
                }
            }
            if let Some(home) = std::env::var_os("HOME") {
                let ndk = PathBuf::from(&home).join("Android/Sdk/ndk");
                if let Ok(rd) = std::fs::read_dir(&ndk) {
                    let mut versions: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                    versions.sort();
                    versions.reverse();
                    for v in versions {
                        let c = v.join(
                            "toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-symbolizer",
                        );
                        if c.is_file() {
                            return Some(c);
                        }
                    }
                }
            }
            None
        })
        .clone()
}

// ---------------------------------------------------------------------------
// trace_processor_shell 查询
// ---------------------------------------------------------------------------

/// 单条 SQL 读取解析所需全部数据。所有文本列以 `hex()` 输出，避免 Perfetto CSV 输出
/// 不做引号转义导致无法区分分隔符；数字/布尔/NULL 直接输出。
/// 注意：SQL 同时兼容 Perfetto v39（`-q file trace`）与 v59（`-q` 会转到 query 子命令）。
const TRACE_SQL: &str = r#"
SELECT 'bounds' AS kind, CAST(start_ts AS TEXT) AS c1, CAST(end_ts AS TEXT) AS c2, CAST((SELECT int_value FROM metadata WHERE name='trace_time_clock_id' LIMIT 1) AS TEXT) AS c3, NULL AS c4, NULL AS c5, NULL AS c6, NULL AS c7, NULL AS c8, NULL AS c9, NULL AS c10 FROM trace_bounds
UNION ALL SELECT 'procs', CAST(p.pid AS TEXT), hex(p.name), hex(p.cmdline), NULL, NULL, NULL, NULL, NULL, NULL, NULL FROM process p
UNION ALL SELECT 'threads', CAST(t.tid AS TEXT), CAST(COALESCE(p.pid,t.tid) AS TEXT), hex(t.name), CAST(t.is_main_thread AS TEXT), NULL, NULL, NULL, NULL, NULL, NULL FROM thread t LEFT JOIN process p ON p.upid=t.upid
UNION ALL SELECT 'slice', CAST(s.id AS TEXT), CAST(s.ts AS TEXT), CAST(s.dur AS TEXT), CAST(s.parent_id AS TEXT), CAST(t.tid AS TEXT), CAST(COALESCE(p.pid,p2.pid) AS TEXT), hex(s.name), CAST(ca.int_value AS TEXT), CAST(CASE WHEN tt.utid IS NOT NULL THEN 0 ELSE 1 END AS TEXT), NULL FROM slice s LEFT JOIN thread_track tt ON tt.id=s.track_id LEFT JOIN process_track pt ON pt.id=s.track_id LEFT JOIN thread t ON t.utid=tt.utid LEFT JOIN process p ON p.upid=t.upid LEFT JOIN process p2 ON p2.upid=pt.upid LEFT JOIN args ca ON ca.arg_set_id=s.arg_set_id AND ca.key='cookie' WHERE COALESCE(p.pid,p2.pid) IS NOT NULL AND COALESCE(p.pid,p2.pid) <> 0
UNION ALL SELECT 'counter', CAST(c.ts AS TEXT), CAST(c.value AS TEXT), hex(ct.name), CAST(p.pid AS TEXT), NULL, NULL, NULL, NULL, NULL, NULL FROM counter c JOIN counter_track ct ON ct.id=c.track_id LEFT JOIN process_counter_track pct ON pct.id=ct.id LEFT JOIN process p ON p.upid=pct.upid WHERE p.pid IS NOT NULL AND p.pid <> 0 AND (substr(ct.name,1,1)='[' OR ct.name='mem.rss')
UNION ALL SELECT 'state', CAST(ts.ts AS TEXT), CAST(ts.dur AS TEXT), CAST(ts.cpu AS TEXT), hex(ts.state), CAST(ts.io_wait AS TEXT), hex(ts.blocked_function), CAST(t.tid AS TEXT), CAST(COALESCE(p.pid,t.tid) AS TEXT), NULL, NULL FROM thread_state ts JOIN thread t ON t.utid=ts.utid LEFT JOIN process p ON p.upid=t.upid WHERE ts.dur > 0 AND t.tid > 0 AND COALESCE(p.pid,t.tid) <> 0
UNION ALL SELECT 'callsite', CAST(c.id AS TEXT), CAST(c.parent_id AS TEXT), CAST(c.frame_id AS TEXT), NULL, NULL, NULL, NULL, NULL, NULL, NULL FROM stack_profile_callsite c
UNION ALL SELECT 'frame', CAST(f.id AS TEXT), hex(f.name), CAST(f.mapping AS TEXT), CAST(f.rel_pc AS TEXT), NULL, NULL, NULL, NULL, NULL, NULL FROM stack_profile_frame f
UNION ALL SELECT 'mapping', CAST(m.id AS TEXT), hex(m.name), CAST(m.load_bias AS TEXT), CAST(m.exact_offset AS TEXT), CAST(m.start_offset AS TEXT), hex(m.build_id), NULL, NULL, NULL, NULL FROM stack_profile_mapping m
UNION ALL SELECT 'sample', CAST(s.id AS TEXT), CAST(s.ts AS TEXT), CAST(s.cpu AS TEXT), CAST(t.tid AS TEXT), CAST(COALESCE(p.pid,t.tid) AS TEXT), CAST(s.callsite_id AS TEXT), NULL, NULL, NULL, NULL FROM perf_sample s JOIN thread t ON t.utid=s.utid LEFT JOIN process p ON p.upid=t.upid WHERE s.callsite_id IS NOT NULL AND t.tid > 0 AND COALESCE(p.pid,t.tid) <> 0
UNION ALL SELECT 'meta', hex(name), hex(str_value), CAST(int_value AS TEXT), NULL, NULL, NULL, NULL, NULL, NULL, NULL FROM metadata WHERE name IN ('system_name','system_release','system_machine','android_build_fingerprint','android_sdk_version')
"#;

fn split_csv_row(line: &str) -> Option<Vec<String>> {
    let line = line.trim_end_matches(['\r', '\n']);
    if !line.starts_with('"') || !line.ends_with('"') || line.len() < 2 {
        return None;
    }
    let inner = &line[1..line.len() - 1];
    Some(inner.split("\",\"").map(|s| s.to_string()).collect())
}

fn hex_to_string(s: &str) -> Option<String> {
    if s == "[NULL]" {
        return None;
    }
    if s.is_empty() {
        return Some(String::new());
    }
    if s.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let b = u8::from_str_radix(&s[i..i + 2], 16).ok()?;
        bytes.push(b);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn opt_num(s: &str) -> Option<i64> {
    if s == "[NULL]" || s.is_empty() {
        None
    } else {
        s.parse::<i64>().ok()
    }
}

fn opt_f64(s: &str) -> Option<f64> {
    if s == "[NULL]" || s.is_empty() {
        None
    } else {
        s.parse::<f64>().ok()
    }
}

fn req_i64(s: &str) -> i64 {
    s.parse::<i64>().unwrap_or(0)
}

fn req_u32(s: &str) -> u32 {
    s.parse::<i64>().unwrap_or(0).max(0) as u32
}

struct RawProc {
    pid: u32,
    name: Option<String>,
    cmdline: Option<String>,
}

struct RawThread {
    tid: u32,
    pid: u32,
    name: Option<String>,
    is_main: bool,
}

struct RawSlice {
    id: i64,
    ts: i64,
    dur: i64,
    parent_id: Option<i64>,
    tid: Option<u32>,
    pid: u32,
    name: String,
    cookie: Option<i64>,
    is_async: bool,
}

struct RawCounter {
    ts: i64,
    value: f64,
    name: String,
    pid: u32,
}

struct RawState {
    ts: i64,
    dur: i64,
    cpu: Option<i64>,
    state: &'static str,
    wait_reason: String,
    tid: u32,
    pid: u32,
}

struct RawCallsite {
    parent: Option<i64>,
    frame: i64,
}

struct RawFrame {
    name: Option<String>,
    mapping: Option<i64>,
    rel_pc: u64,
}

struct RawMapping {
    name: String,
    load_bias: u64,
    exact_offset: u64,
    start_offset: u64,
    build_id: String,
}

struct RawSample {
    id: i64,
    ts: i64,
    cpu: Option<i64>,
    tid: u32,
    pid: u32,
    callsite: i64,
}

#[derive(Default)]
struct RawData {
    bounds_start: Option<i64>,
    bounds_end: Option<i64>,
    clock: Option<i64>,
    procs: Vec<RawProc>,
    threads: Vec<RawThread>,
    slices: Vec<RawSlice>,
    counters: Vec<RawCounter>,
    states: Vec<RawState>,
    callsites: HashMap<i64, RawCallsite>,
    frames: HashMap<i64, RawFrame>,
    mappings: HashMap<i64, RawMapping>,
    samples: Vec<RawSample>,
    metas: HashMap<String, String>,
}

fn map_sched_state(raw: &str, io_wait: bool) -> (&'static str, String) {
    // Perfetto 的 thread_state.state 对 off-CPU 区间使用 sched_switch 的 prev_state 字符串，
    // 对 on-CPU 区间固定为 "Running"。
    let s = raw.trim();
    if s == "Running" {
        return ("Running", String::new());
    }
    if s == "R" || s == "R+" {
        return ("Runnable", String::new());
    }
    let has = |c: char| s.contains(c);
    if io_wait {
        return ("IO", s.to_string());
    }
    if has('D') {
        return ("IO", s.to_string());
    }
    if has('S') || has('I') || has('N') || has('W') || has('K') {
        return ("Sleep", s.to_string());
    }
    if has('T') || has('t') || has('X') || has('Z') || has('x') || has('P') {
        return ("Blocked", s.to_string());
    }
    ("Sleep", s.to_string())
}

fn split_atrace(raw: &str) -> (String, String) {
    if let Some(rest) = raw.strip_prefix('[') {
        if let Some(pos) = rest.find(']') {
            let cat = &rest[..pos];
            let mut name = &rest[pos + 1..];
            if let Some(n) = name.strip_prefix(' ') {
                name = n;
            }
            if !cat.is_empty() {
                return (cat.to_string(), name.to_string());
            }
        }
    }
    (String::new(), raw.to_string())
}

fn data_ns_to_ms(ns: i64) -> f64 {
    ns as f64 / 1_000_000.0
}

impl RawData {
    fn ingest_csv<R: BufRead>(&mut self, reader: R) -> Result<()> {
        for line in reader.lines() {
            let line = line?;
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Some(cells) = split_csv_row(line) else {
                continue;
            };
            if cells.len() < 4 {
                continue;
            }
            let kind = cells[0].as_str();
            if kind == "kind" {
                continue;
            }
            let cell = |i: usize| cells.get(i).map(|s| s.as_str()).unwrap_or("[NULL]");
            match kind {
                "bounds" => {
                    let s = opt_num(cell(1));
                    let e = opt_num(cell(2));
                    if let Some(s) = s {
                        self.bounds_start = Some(match self.bounds_start {
                            Some(prev) => prev.min(s),
                            None => s,
                        });
                    }
                    if let Some(e) = e {
                        self.bounds_end = Some(match self.bounds_end {
                            Some(prev) => prev.max(e),
                            None => e,
                        });
                    }
                    if self.clock.is_none() {
                        self.clock = opt_num(cell(3));
                    }
                }
                "procs" => {
                    self.procs.push(RawProc {
                        pid: req_u32(cell(1)),
                        name: hex_to_string(cell(2)),
                        cmdline: hex_to_string(cell(3)),
                    });
                }
                "threads" => {
                    self.threads.push(RawThread {
                        tid: req_u32(cell(1)),
                        pid: req_u32(cell(2)),
                        name: hex_to_string(cell(3)),
                        is_main: cell(4) == "1",
                    });
                }
                "slice" => {
                    let name = hex_to_string(cell(7)).unwrap_or_default();
                    self.slices.push(RawSlice {
                        id: req_i64(cell(1)),
                        ts: req_i64(cell(2)),
                        dur: req_i64(cell(3)),
                        parent_id: opt_num(cell(4)),
                        tid: opt_num(cell(5)).map(|v| v.max(0) as u32),
                        pid: req_u32(cell(6)),
                        name,
                        cookie: opt_num(cell(8)),
                        is_async: cell(9) == "1",
                    });
                }
                "counter" => {
                    let Some(value) = opt_f64(cell(2)) else {
                        continue;
                    };
                    self.counters.push(RawCounter {
                        ts: req_i64(cell(1)),
                        value,
                        name: hex_to_string(cell(3)).unwrap_or_default(),
                        pid: req_u32(cell(4)),
                    });
                }
                "state" => {
                    let raw_state = hex_to_string(cell(4)).unwrap_or_default();
                    let io_wait = cell(5) == "1";
                    let (state, mut reason) = map_sched_state(&raw_state, io_wait);
                    if let Some(bf) = hex_to_string(cell(6)) {
                        if !bf.is_empty() {
                            reason = bf;
                        }
                    }
                    self.states.push(RawState {
                        ts: req_i64(cell(1)),
                        dur: req_i64(cell(2)),
                        cpu: opt_num(cell(3)),
                        state,
                        wait_reason: reason,
                        tid: req_u32(cell(7)),
                        pid: req_u32(cell(8)),
                    });
                }
                "callsite" => {
                    let id = req_i64(cell(1));
                    self.callsites.insert(
                        id,
                        RawCallsite {
                            parent: opt_num(cell(2)),
                            frame: req_i64(cell(3)),
                        },
                    );
                }
                "frame" => {
                    let id = req_i64(cell(1));
                    self.frames.insert(
                        id,
                        RawFrame {
                            name: hex_to_string(cell(2)),
                            mapping: opt_num(cell(3)),
                            rel_pc: opt_num(cell(4)).unwrap_or(0) as u64,
                        },
                    );
                }
                "mapping" => {
                    let id = req_i64(cell(1));
                    self.mappings.insert(
                        id,
                        RawMapping {
                            name: hex_to_string(cell(2)).unwrap_or_default(),
                            load_bias: opt_num(cell(3)).unwrap_or(0) as u64,
                            exact_offset: opt_num(cell(4)).unwrap_or(0) as u64,
                            start_offset: opt_num(cell(5)).unwrap_or(0) as u64,
                            build_id: hex_to_string(cell(6)).unwrap_or_default(),
                        },
                    );
                }
                "meta" => {
                    let key = hex_to_string(cell(1)).unwrap_or_default();
                    let val = if cell(2) != "[NULL]" && !cell(2).is_empty() {
                        hex_to_string(cell(2)).unwrap_or_default()
                    } else if cell(3) != "[NULL]" {
                        cell(3).to_string()
                    } else {
                        String::new()
                    };
                    if !key.is_empty() {
                        self.metas.entry(key).or_insert(val);
                    }
                }
                "sample" => {
                    self.samples.push(RawSample {
                        id: req_i64(cell(1)),
                        ts: req_i64(cell(2)),
                        cpu: opt_num(cell(3)),
                        tid: req_u32(cell(4)),
                        pid: req_u32(cell(5)),
                        callsite: req_i64(cell(6)),
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn temp_work_dir(tag: &str) -> Result<PathBuf> {
    let base = std::env::temp_dir().join(format!(
        "perfanalyzer_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&base)?;
    Ok(base)
}

fn run_tp_query(tp: &Path, trace: &Path) -> Result<RawData> {
    let work = temp_work_dir("tp")?;
    let sql_path = work.join("query.sql");
    let err_path = work.join("stderr.log");
    std::fs::write(&sql_path, TRACE_SQL)?;
    let err_file = std::fs::File::create(&err_path)?;

    let mut child = Command::new(tp)
        .arg("-q")
        .arg(&sql_path)
        .arg(trace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(err_file))
        .spawn()
        .map_err(|e| anyhow!("启动 trace_processor_shell 失败（{}）：{e}", tp.display()))?;

    let mut raw = RawData::default();
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::with_capacity(1 << 20, stdout);
        raw.ingest_csv(reader)?;
    }
    let status = child.wait()?;
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&work);

    if !status.success() {
        let tail: String = stderr
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        if stderr.contains("perf.data parsing support is disabled") {
            bail!(
                "当前 trace_processor_shell 版本过旧，不支持解析 perf.data；请使用 Perfetto v59.1+（可运行 scripts/fetch-perfetto.sh 下载）。"
            );
        }
        bail!(
            "trace_processor_shell 解析失败（退出码 {}）：{}",
            status.code().unwrap_or(-1),
            if tail.trim().is_empty() {
                stderr.trim().to_string()
            } else {
                tail
            }
        );
    }
    Ok(raw)
}

// ---------------------------------------------------------------------------
// ELF 加载信息与地址修正（与 Perfetto LocalSymbolizer 保持一致）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct ElfLoadInfo {
    p_vaddr: u64,
    p_align: u64,
}

fn read_u16(data: &[u8], off: usize, le: bool) -> Option<u16> {
    let b: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
    Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
}

fn read_u32(data: &[u8], off: usize, le: bool) -> Option<u32> {
    let b: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
}

fn read_u64(data: &[u8], off: usize, le: bool) -> Option<u64> {
    let b: [u8; 8] = data.get(off..off + 8)?.try_into().ok()?;
    Some(if le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) })
}

/// 读取 ELF 首个可执行 PT_LOAD 段（PF_X）的 p_vaddr 与 p_align。
fn read_elf_exec_load(path: &Path) -> Option<ElfLoadInfo> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 64];
    f.read_exact(&mut header).ok()?;
    if &header[0..4] != b"\x7fELF" {
        return None;
    }
    let class = header[4];
    let le = header[5] == 1;
    let (phoff, phentsize, phnum) = match class {
        1 => (
            read_u32(&header, 28, le)? as u64,
            read_u16(&header, 42, le)? as usize,
            read_u16(&header, 44, le)? as usize,
        ),
        2 => (
            read_u64(&header, 32, le)?,
            read_u16(&header, 54, le)? as usize,
            read_u16(&header, 56, le)? as usize,
        ),
        _ => return None,
    };
    if phnum == 0 || phnum > 4096 || phentsize == 0 || phentsize > 256 {
        return None;
    }
    use std::io::{Seek, SeekFrom};
    f.seek(SeekFrom::Start(phoff)).ok()?;
    let mut buf = vec![0u8; phentsize * phnum];
    f.read_exact(&mut buf).ok()?;
    for i in 0..phnum {
        let base = i * phentsize;
        let ph = &buf[base..base + phentsize];
        let (p_type, p_flags, p_vaddr, p_align) = match class {
            1 => (
                read_u32(ph, 0, le)?,
                read_u32(ph, 24, le)?,
                read_u32(ph, 8, le)? as u64,
                read_u32(ph, 28, le)? as u64,
            ),
            2 => (
                read_u32(ph, 0, le)?,
                read_u32(ph, 4, le)?,
                read_u64(ph, 16, le)?,
                read_u64(ph, 48, le)?,
            ),
            _ => return None,
        };
        if p_type == 1 && (p_flags & 1) != 0 {
            return Some(ElfLoadInfo { p_vaddr, p_align });
        }
    }
    None
}

fn align_down(value: u64, align: u64) -> u64 {
    if align == 0 {
        value
    } else {
        value / align * align
    }
}

/// 计算传给 llvm-symbolizer 的地址修正量（Perfetto ComputeUserSpaceAddressCorrection 的等价实现）。
fn compute_address_correction(
    mapping_name: &str,
    load_bias: u64,
    exact_offset: u64,
    start_offset: u64,
    load: &ElfLoadInfo,
) -> u64 {
    if mapping_name.starts_with("[kernel.kallsyms]") {
        return load.p_vaddr;
    }
    let offset = exact_offset.wrapping_sub(start_offset);
    let align_to = if load.p_align == 0 { 1 } else { load.p_align };
    let adj_vaddr = align_down(load.p_vaddr, align_to);
    let adj_offset = align_down(offset, align_to);
    let real_load_bias = adj_vaddr.wrapping_sub(adj_offset);
    if real_load_bias > load_bias {
        real_load_bias - load_bias
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// llvm-symbolizer 批量符号化
// ---------------------------------------------------------------------------

fn parse_symbolizer_output(out: &str) -> HashMap<u64, String> {
    let mut map = HashMap::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(addr_str) = v.get("Address").and_then(|a| a.as_str()) else {
            continue;
        };
        let hex = addr_str.trim_start_matches("0x").trim_start_matches("0X");
        let Ok(addr) = u64::from_str_radix(hex, 16) else {
            continue;
        };
        let func = v
            .get("Symbol")
            .and_then(|s| s.as_array())
            .and_then(|arr| arr.first())
            .and_then(|sym| sym.get("FunctionName"))
            .and_then(|f| f.as_str())
            .unwrap_or("");
        if !func.is_empty() {
            map.insert(addr, func.to_string());
        }
    }
    map
}

fn run_symbolizer(symbolizer: &Path, binary: &Path, addrs: &[u64]) -> HashMap<u64, String> {
    if addrs.is_empty() {
        return HashMap::new();
    }
    let mut input = String::new();
    for a in addrs {
        input.push_str(&format!("0x{a:x}\n"));
    }
    let try_run = |extra_no_debuginfod: bool| -> Option<String> {
        let mut cmd = Command::new(symbolizer);
        cmd.arg(format!("--obj={}", binary.display()))
            .arg("--output-style=JSON")
            .arg("--demangle")
            .arg("--no-inlines");
        if extra_no_debuginfod {
            cmd.arg("--no-debuginfod");
        }
        // 避免系统 llvm-symbolizer 触发 debuginfod 网络请求导致长期阻塞。
        cmd.env("DEBUGINFOD_URLS", "");
        cmd.env_remove("DEBUGINFOD_URLS");
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input.as_bytes());
        }
        let output = child.wait_with_output().ok()?;
        if output.status.success() {
            Some(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            None
        }
    };
    let out = try_run(true).or_else(|| try_run(false));
    match out {
        Some(text) => parse_symbolizer_output(&text),
        None => HashMap::new(),
    }
}

fn basename_of(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

struct LoadedBinary {
    load: Option<ElfLoadInfo>,
}

fn resolve_binary(mapping_name: &str, build_id: &str, search_dirs: &[String]) -> Option<PathBuf> {
    let lower = mapping_name.to_string();
    if lower.starts_with('[') || lower.is_empty() {
        return None;
    }
    if lower == "[vdso]" || lower.starts_with("/memfd:") || lower.contains(" (deleted)") {
        return None;
    }
    let name = mapping_name.trim_end_matches(" (deleted)");
    let p = Path::new(name);
    if p.is_absolute() && p.is_file() {
        return Some(p.to_path_buf());
    }
    let base = basename_of(name);
    for dir in search_dirs {
        let cand = Path::new(dir).join(&base);
        if cand.is_file() {
            return Some(cand);
        }
    }
    let bid = build_id.trim().to_ascii_lowercase();
    if bid.len() >= 4 && bid.chars().all(|c| c.is_ascii_hexdigit()) {
        // build-id 查找：<dir>/<buildid>、<dir>/.build-id/xx/yyyy.debug、/usr/lib/debug/.build-id/xx/yyyy.debug
        for dir in search_dirs {
            let cand = Path::new(dir).join(&bid);
            if cand.is_file() {
                return Some(cand);
            }
            let cand = Path::new(dir)
                .join(".build-id")
                .join(&bid[..2])
                .join(format!("{}.debug", &bid[2..]));
            if cand.is_file() {
                return Some(cand);
            }
        }
        let cand = Path::new("/usr/lib/debug/.build-id")
            .join(&bid[..2])
            .join(format!("{}.debug", &bid[2..]));
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// llvm-symbolizer 支持的内联复用：这里通过每个二进制一次批量调用，按映射分组收集地址。
struct SymbolResolver {
    symbolizer: Option<PathBuf>,
    search_dirs: Vec<String>,
    binaries: HashMap<PathBuf, LoadedBinary>,
}

impl SymbolResolver {
    fn new(search_dirs: &[String], symbolizer: Option<PathBuf>) -> Self {
        let mut search = Vec::new();
        for d in search_dirs {
            let d = d.trim();
            if !d.is_empty() && !search.contains(&d.to_string()) {
                search.push(d.to_string());
            }
        }
        SymbolResolver {
            symbolizer,
            search_dirs: search,
            binaries: HashMap::new(),
        }
    }

    fn load_binary(&mut self, path: &Path) -> &LoadedBinary {
        self.binaries
            .entry(path.to_path_buf())
            .or_insert_with(|| LoadedBinary {
                load: read_elf_exec_load(path),
            })
    }
}

// ---------------------------------------------------------------------------
// 单文件解析
// ---------------------------------------------------------------------------

struct ParsedOne {
    trace: ParsedTrace,
    start_ns: i64,
    end_ns: i64,
    clock: Option<i64>,
}

fn looks_like_perf_data(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 8];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    &head == b"PERFILE2" || &head[..4] == b"PERF"
}

fn prepare_text_trace(main: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    // trace-cmd 的 trace.dat 通过 `trace-cmd report -t -i` 转为 Perfetto 可解析的文本 ftrace。
    let ext = main
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !(ext == "dat" || ext == "data") || looks_like_perf_data(main) {
        return Ok((main.to_path_buf(), None));
    }
    // 只对 trace-cmd 原始数据尝试转换；若文件本身就是文本则原样返回。
    let mut head = [0u8; 16];
    let n = std::fs::File::open(main)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    let head_slice = &head[..n];
    if head_slice
        .iter()
        .all(|b| b.is_ascii_graphic() || *b == b'\n' || *b == b'\r' || *b == b'\t' || *b == b' ')
    {
        // 纯文本 ftrace / systrace，直接交给 trace_processor 解析
        return Ok((main.to_path_buf(), None));
    }
    let Some(trace_cmd) = which("trace-cmd") else {
        bail!(
            "无法解析 {}：该文件看起来是 trace-cmd 的 trace.dat，但系统中未找到 trace-cmd，无法转换为 ftrace 文本。",
            main.display()
        );
    };
    let output = Command::new(&trace_cmd)
        .arg("report")
        .arg("-t")
        .arg("-i")
        .arg(main)
        .output()
        .map_err(|e| anyhow!("执行 trace-cmd report 失败：{e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "trace-cmd report 转换 {} 失败（退出码 {}）：{}",
            main.display(),
            output.status.code().unwrap_or(-1),
            stderr.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if text.trim().is_empty() {
        bail!("trace-cmd report 未输出任何事件：{}", main.display());
    }
    let work = temp_work_dir("ftrace")?;
    let name = main
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("trace.dat");
    let out_path = work.join(format!("{name}.ftrace.txt"));
    let mut body = String::new();
    if !text.starts_with("# tracer:") {
        body.push_str("# tracer: nop\n");
    }
    body.push_str(&text);
    std::fs::write(&out_path, body)?;
    Ok((out_path, Some(work)))
}

fn process_name_of(
    pid: u32,
    procs: &HashMap<u32, RawProc>,
    threads_by_pid: &HashMap<u32, Vec<(u32, Option<String>)>>,
) -> String {
    if let Some(p) = procs.get(&pid) {
        if let Some(name) = p.name.as_deref() {
            let n = name.trim();
            if !n.is_empty() {
                let b = basename_of(n);
                return if b.is_empty() { n.to_string() } else { b };
            }
        }
        if let Some(cmd) = p.cmdline.as_deref() {
            let argv0 = cmd.split('\0').next().unwrap_or("").trim();
            if !argv0.is_empty() {
                let b = basename_of(argv0);
                if !b.is_empty() {
                    return b;
                }
            }
        }
    }
    if let Some(list) = threads_by_pid.get(&pid) {
        if let Some((_, Some(n))) = list.iter().find(|(tid, n)| {
            *tid == pid && n.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
        }) {
            return n.clone();
        }
        let mut sorted: Vec<&(u32, Option<String>)> = list.iter().collect();
        sorted.sort_by_key(|(tid, _)| *tid);
        for (_, n) in sorted {
            if let Some(n) = n.as_deref() {
                if !n.is_empty() {
                    return n.to_string();
                }
            }
        }
    }
    format!("pid-{pid}")
}

fn parse_one(
    tp: &Path,
    path: &Path,
    opts: &ParseOptions,
    progress: &mut dyn FnMut(&str, f64, &str),
) -> Result<ParsedOne> {
    progress(
        "parsing",
        0.08,
        &format!("正在使用 Perfetto trace_processor 解析: {}", path.display()),
    );
    let raw = run_tp_query(tp, path)?;

    let start_ns = raw.bounds_start.unwrap_or_else(|| {
        raw.samples
            .iter()
            .map(|s| s.ts)
            .chain(raw.slices.iter().map(|s| s.ts))
            .chain(raw.states.iter().map(|s| s.ts))
            .chain(raw.counters.iter().map(|c| c.ts))
            .min()
            .unwrap_or(0)
    });
    let end_ns = raw.bounds_end.unwrap_or_else(|| {
        raw.samples
            .iter()
            .map(|s| s.ts)
            .chain(raw.slices.iter().map(|s| s.ts + s.dur.max(0)))
            .chain(raw.states.iter().map(|s| s.ts + s.dur.max(0)))
            .chain(raw.counters.iter().map(|c| c.ts))
            .max()
            .unwrap_or(start_ns + 1_000_000)
    });
    let duration_ms = if end_ns > start_ns {
        data_ns_to_ms(end_ns - start_ns)
    } else {
        1.0
    }
    .max(1.0);
    let is_android = raw.metas.contains_key("android_build_fingerprint")
        || raw.metas.contains_key("android_sdk_version");

    progress(
        "parsing",
        0.30,
        &format!(
            "Trace 读取完成（slice {} / state {} / sample {}），整理区间与线程状态...",
            raw.slices.len(),
            raw.states.len(),
            raw.samples.len()
        ),
    );

    // ---------- 进程 / 线程 ----------
    let mut procs: HashMap<u32, RawProc> = HashMap::new();
    for p in &raw.procs {
        if p.pid == 0 {
            continue;
        }
        procs
            .entry(p.pid)
            .and_modify(|old| {
                if old.name.as_deref().unwrap_or("").is_empty() && p.name.is_some() {
                    old.name = p.name.clone();
                }
                if old.cmdline.as_deref().unwrap_or("").is_empty() && p.cmdline.is_some() {
                    old.cmdline = p.cmdline.clone();
                }
            })
            .or_insert(RawProc {
                pid: p.pid,
                name: p.name.clone(),
                cmdline: p.cmdline.clone(),
            });
    }
    let mut threads: HashMap<(u32, u32), RawThread> = HashMap::new();
    for t in &raw.threads {
        if t.pid == 0 || t.tid == 0 {
            continue;
        }
        threads
            .entry((t.pid, t.tid))
            .and_modify(|old| {
                if old.name.as_deref().unwrap_or("").is_empty() && t.name.is_some() {
                    old.name = t.name.clone();
                }
                old.is_main = old.is_main || t.is_main;
            })
            .or_insert(RawThread {
                tid: t.tid,
                pid: t.pid,
                name: t.name.clone(),
                is_main: t.is_main,
            });
    }
    let mut threads_by_pid: HashMap<u32, Vec<(u32, Option<String>)>> = HashMap::new();
    for ((pid, tid), t) in &threads {
        threads_by_pid
            .entry(*pid)
            .or_default()
            .push((*tid, t.name.clone()));
    }
    let process_name = |pid: u32| -> String {
        let n = process_name_of(pid, &procs, &threads_by_pid);
        // Android 进程名可能是完整路径（如 /data/local/tmp/xxx），统一取 basename。
        if is_android && n.contains('/') {
            n.trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(&n)
                .to_string()
        } else {
            n
        }
    };
    // 线程显示名：`<process_name>!<thread_name>`；无线程名（含异步 Span 的 tid=0）
    // 回退为 `pid-<pid>!<tid>`（与 Windows 解析器一致）。
    let thread_display_name = |pid: u32, tid: u32| -> String {
        if tid == 0 {
            return format!("{}!async", process_name(pid));
        }
        if let Some(n) = threads
            .get(&(pid, tid))
            .and_then(|t| t.name.as_deref())
            .filter(|n| !n.is_empty())
        {
            return format!("{}!{}", process_name(pid), n);
        }
        format!("pid-{pid}!{tid}")
    };

    // 过滤：目标 PID / 进程名正则
    let target_pid = opts.target_pid;
    let filter_patterns: Vec<String> = opts
        .process_name_patterns
        .iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let filter_regexes: Vec<_> = filter_patterns
        .iter()
        .map(|pattern| {
            RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .map_err(|e| anyhow!("进程名过滤正则无效「{pattern}」：{e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let known_pids: HashSet<u32> = procs
        .keys()
        .copied()
        .chain(threads.keys().map(|(pid, _)| *pid))
        .chain(raw.slices.iter().map(|s| s.pid))
        .chain(raw.counters.iter().map(|c| c.pid))
        .chain(raw.states.iter().map(|s| s.pid))
        .chain(raw.samples.iter().map(|s| s.pid))
        .collect();
    let matched_pids: Option<HashSet<u32>> = if filter_regexes.is_empty() {
        None
    } else {
        Some(
            known_pids
                .iter()
                .copied()
                .filter(|pid| {
                    let name = process_name(*pid);
                    filter_regexes.iter().any(|r| r.is_match(&name))
                })
                .collect(),
        )
    };
    let keep_pid = |pid: u32| -> bool {
        if let Some(t) = target_pid {
            if pid != t {
                return false;
            }
        }
        match &matched_pids {
            Some(set) => set.contains(&pid),
            None => true,
        }
    };

    // ---------- Spans ----------
    let mut spans: Vec<ParsedSpan> = Vec::new();
    let mut unclosed_spans = 0usize;
    for s in &raw.slices {
        if !keep_pid(s.pid) {
            continue;
        }
        if is_android && !s.name.trim_start().starts_with('[') {
            // Android atrace 系统噪声（非 [Category] 形式）
            continue;
        }
        if s.dur < 0 {
            unclosed_spans += 1;
        }
        let (category, name) = split_atrace(&s.name);
        let tid = if s.is_async {
            0
        } else {
            s.tid.unwrap_or(0)
        };
        let thread_name = thread_display_name(s.pid, tid);
        let start_ms = data_ns_to_ms(s.ts - start_ns);
        let dur_ms = if s.dur < 0 {
            (duration_ms - start_ms).max(0.0)
        } else {
            data_ns_to_ms(s.dur)
        };
        spans.push(ParsedSpan {
            span_id: s.id,
            parent_id: s.parent_id,
            pid: s.pid,
            tid,
            span_type: if s.is_async { "async".into() } else { "sync".into() },
            cookie: s.cookie,
            category,
            name,
            thread_name,
            start_ms,
            duration_ms: dur_ms,
            cpu_time_ms: None,
            wait_time_ms: None,
        });
    }

    // ---------- Counters ----------
    let mut counters: Vec<ParsedCounter> = Vec::new();
    for c in &raw.counters {
        if !keep_pid(c.pid) {
            continue;
        }
        let (category, name, value) = if c.name == "mem.rss" {
            ("Memory".to_string(), "RssMb".to_string(), c.value / 1_048_576.0)
        } else {
            let (cat, n) = split_atrace(&c.name);
            (cat, n, c.value)
        };
        counters.push(ParsedCounter {
            ts_ms: data_ns_to_ms(c.ts - start_ns),
            pid: c.pid,
            tid: 0,
            category,
            name,
            value,
        });
    }

    // ---------- Thread states ----------
    let mut states: Vec<ParsedThreadState> = Vec::new();
    for s in &raw.states {
        if !keep_pid(s.pid) {
            continue;
        }
        states.push(ParsedThreadState {
            pid: s.pid,
            tid: s.tid,
            start_ms: data_ns_to_ms(s.ts - start_ns),
            duration_ms: data_ns_to_ms(s.dur),
            state: s.state.to_string(),
            wait_reason: s.wait_reason.clone(),
            cpu_core: s.cpu.map(|c| c as i32).unwrap_or(-1),
        });
    }
    let has_sched = !states.is_empty();

    // 线程集合 = 线程表（按过滤条件） + Span/State/Sample 中出现但线程表缺失的线程
    let mut pair_set: HashSet<(u32, u32)> = threads
        .keys()
        .copied()
        .filter(|(pid, _)| keep_pid(*pid))
        .collect();
    for s in &spans {
        if s.tid != 0 {
            pair_set.insert((s.pid, s.tid));
        }
    }
    for s in &states {
        if s.tid != 0 {
            pair_set.insert((s.pid, s.tid));
        }
    }
    for s in &raw.samples {
        if keep_pid(s.pid) && s.tid != 0 {
            pair_set.insert((s.pid, s.tid));
        }
    }
    let mut thread_pairs: Vec<(u32, u32)> = pair_set.into_iter().collect();
    thread_pairs.sort();
    let mut threads_out: Vec<ParsedThread> = Vec::new();
    for (pid, tid) in &thread_pairs {
        let is_main = threads
            .get(&(*pid, *tid))
            .map(|t| t.is_main)
            .unwrap_or(false)
            || *tid == *pid;
        threads_out.push(ParsedThread {
            pid: *pid,
            tid: *tid,
            process_name: process_name(*pid),
            thread_name: thread_display_name(*pid, *tid),
            is_main,
        });
    }

    // ---------- CPU/Wait 归因 ----------
    if has_sched {
        let mut by_tid: HashMap<(u32, u32), Vec<(f64, f64, &'static str)>> = HashMap::new();
        for st in &states {
            by_tid
                .entry((st.pid, st.tid))
                .or_default()
                .push((st.start_ms, st.start_ms + st.duration_ms, match st.state.as_str() {
                    "Running" => "Running",
                    "Runnable" => "Runnable",
                    "IO" => "IO",
                    "Blocked" => "Blocked",
                    _ => "Sleep",
                }));
        }
        for v in by_tid.values_mut() {
            v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        }
        for s in &mut spans {
            let end = s.start_ms + s.duration_ms;
            let mut cpu = 0.0;
            if let Some(list) = by_tid.get(&(s.pid, s.tid)) {
                for (ws, we, st) in list {
                    if *we <= s.start_ms {
                        continue;
                    }
                    if *ws >= end {
                        break;
                    }
                    if *st == "Running" {
                        let ov = we.min(end) - ws.max(s.start_ms);
                        if ov > 0.0 {
                            cpu += ov;
                        }
                    }
                }
            }
            s.cpu_time_ms = Some(cpu.min(s.duration_ms));
            s.wait_time_ms = Some((s.duration_ms - cpu).max(0.0));
        }
    }

    // ---------- 帧卡顿与系统指标 ----------
    let target_fps = opts.target_fps.unwrap_or(60.0).clamp(1.0, 1000.0);
    let budget_ms = 1000.0 / target_fps;
    let bucket_ms: i64 = 100;

    let mut frames_by_pid: HashMap<u32, Vec<&ParsedSpan>> = HashMap::new();
    for s in &spans {
        if s.category == "Render" && s.name == "PresentFrame" {
            frames_by_pid.entry(s.pid).or_default().push(s);
        }
    }
    for v in frames_by_pid.values_mut() {
        v.sort_by(|a, b| a.start_ms.partial_cmp(&b.start_ms).unwrap_or(std::cmp::Ordering::Equal));
    }
    let mut frame_janks = Vec::new();
    let mut frame_counter = 0i64;
    let mut fps_map: HashMap<(i64, u32), f64> = HashMap::new();
    let mut pids_sorted: Vec<u32> = frames_by_pid.keys().copied().collect();
    pids_sorted.sort();
    for pid in &pids_sorted {
        let Some(frames) = frames_by_pid.get(pid) else {
            continue;
        };
        for f in frames {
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
        for f in frames {
            let b = (f.start_ms / bucket_ms as f64).floor() as i64;
            *fps_map.entry((b, *pid)).or_insert(0.0) += 1000.0 / bucket_ms as f64;
        }
    }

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
        } else if c.name.eq_ignore_ascii_case("RssMb")
            || c.name.eq_ignore_ascii_case("MemoryRssMb")
        {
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

    // ---------- 采样与调用栈 ----------
    let mut raw_samples: Vec<&RawSample> = raw.samples.iter().filter(|s| keep_pid(s.pid)).collect();
    raw_samples.sort_by_key(|s| (s.ts, s.id));
    let has_samples = !raw_samples.is_empty();
    let mut parsed_samples: Vec<ParsedSample> = Vec::new();
    let mut callstacks_map: HashMap<i64, Vec<SymbolFrame>> = HashMap::new();
    let mut symbolizer_missing = false;

    if has_samples {
        progress(
            "symbolizing",
            0.40,
            &format!("正在还原符号并构建调用栈（{} 个采样）...", raw_samples.len()),
        );
        // 1) 展开每个采样的帧链（leaf -> root），并收集用到的 frame_id
        let mut sample_chains: Vec<Vec<i64>> = Vec::with_capacity(raw_samples.len());
        let mut used_frames: Vec<i64> = Vec::new();
        let mut used_set: HashSet<i64> = HashSet::new();
        for s in &raw_samples {
            let mut chain: Vec<i64> = Vec::new();
            let mut cur = Some(s.callsite);
            let mut seen = HashSet::new();
            let mut depth = 0;
            while let Some(cid) = cur {
                if depth > 1024 || !seen.insert(cid) {
                    break;
                }
                let Some(cs) = raw.callsites.get(&cid) else {
                    break;
                };
                chain.push(cs.frame);
                if used_set.insert(cs.frame) {
                    used_frames.push(cs.frame);
                }
                cur = cs.parent;
                depth += 1;
            }
            sample_chains.push(chain);
        }

        // 2) 为所有用到的帧解析符号（已有内联符号直接使用，其余批量调用 llvm-symbolizer）
        let sym_bin = opts
            .llvm_symbolizer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(find_symbolizer);
        if sym_bin.is_none() && used_frames.iter().any(|fid| {
            raw.frames
                .get(fid)
                .map(|f| f.name.as_deref().unwrap_or("").is_empty())
                .unwrap_or(true)
        }) {
            symbolizer_missing = true;
        }
        // 符号目录 = PDB 目录 + symbol_paths（Android/HarmonyOS 字段，去重后合并）
        let mut search_dirs: Vec<String> = opts
            .pdb_search_paths
            .iter()
            .chain(opts.symbol_paths.iter())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        search_dirs.sort();
        search_dirs.dedup();
        let mut resolver = SymbolResolver::new(&search_dirs, sym_bin);
        struct PendingFrame {
            module: String,
            rel_pc: u64,
            binary: Option<PathBuf>,
            addr: Option<u64>,
        }
        let mut frame_infos: HashMap<i64, PendingFrame> = HashMap::new();
        let mut batch: HashMap<PathBuf, Vec<u64>> = HashMap::new();
        for fid in &used_frames {
            let Some(frame) = raw.frames.get(fid) else {
                continue;
            };
            let mapping = frame.mapping.and_then(|mid| raw.mappings.get(&mid));
            let mname = mapping.map(|m| m.name.as_str()).unwrap_or("");
            let module = if mname.is_empty() {
                "unknown".to_string()
            } else {
                basename_of(mname)
            };
            let inline_name = frame.name.as_deref().unwrap_or("").trim();
            if !inline_name.is_empty() {
                // Trace 已带符号名，直接使用
                frame_infos.insert(
                    *fid,
                    PendingFrame {
                        module: module.clone(),
                        rel_pc: frame.rel_pc,
                        binary: None,
                        addr: None,
                    },
                );
                continue;
            }
            let mut binary: Option<PathBuf> = None;
            let mut addr: Option<u64> = None;
            if resolver.symbolizer.is_some() {
                if let Some(m) = mapping {
                    if let Some(bin) = resolve_binary(&m.name, &m.build_id, &resolver.search_dirs) {
                        let load = resolver.load_binary(&bin).load;
                        if let Some(load) = load {
                            let corr = compute_address_correction(
                                &m.name,
                                m.load_bias,
                                m.exact_offset,
                                m.start_offset,
                                &load,
                            );
                            let a = frame.rel_pc.wrapping_add(corr);
                            addr = Some(a);
                            batch.entry(bin.clone()).or_default().push(a);
                        }
                        binary = Some(bin);
                    }
                }
            }
            frame_infos.insert(
                *fid,
                PendingFrame {
                    module,
                    rel_pc: frame.rel_pc,
                    binary,
                    addr,
                },
            );
        }
        // 批量符号化
        let mut resolved: HashMap<(PathBuf, u64), String> = HashMap::new();
        if let Some(sym) = resolver.symbolizer.clone() {
            let total_bins = batch.len();
            for (i, (bin, mut addrs)) in batch.into_iter().enumerate() {
                addrs.sort_unstable();
                addrs.dedup();
                let out = run_symbolizer(&sym, &bin, &addrs);
                progress(
                    "symbolizing",
                    0.40 + 0.40 * ((i + 1) as f64 / total_bins.max(1) as f64),
                    &format!("符号还原中：{}", basename_of(&bin.to_string_lossy())),
                );
                for (a, s) in out {
                    resolved.insert((bin.clone(), a), s);
                }
            }
        }
        // 3) 组装帧与采样
        let mut frame_cache: HashMap<i64, SymbolFrame> = HashMap::new();
        for (i, s) in raw_samples.iter().enumerate() {
            let chain = &sample_chains[i];
            let mut frames: Vec<SymbolFrame> = Vec::with_capacity(chain.len());
            let mut hasher = DefaultHasher::new();
            for fid in chain {
                let sf = if let Some(f) = frame_cache.get(fid) {
                    f.clone()
                } else {
                    let Some(info) = frame_infos.get(fid) else {
                        continue;
                    };
                    let frame = raw.frames.get(fid);
                    let trace_inline_name = frame
                        .and_then(|f| f.name.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let symbol = if let Some(name) = trace_inline_name {
                        name.to_string()
                    } else if let (Some(bin), Some(a)) = (&info.binary, info.addr) {
                        match resolved.get(&(bin.clone(), a)) {
                            Some(s) => s.clone(),
                            None => format!("{}+0x{:X}", info.module, info.rel_pc),
                        }
                    } else {
                        format!("{}+0x{:X}", info.module, info.rel_pc)
                    };
                    let sf = SymbolFrame {
                        module: info.module.clone(),
                        symbol,
                        address: format!("0x{:X}", info.rel_pc),
                    };
                    frame_cache.insert(*fid, sf.clone());
                    sf
                };
                sf.module.hash(&mut hasher);
                sf.symbol.hash(&mut hasher);
                frames.push(sf);
            }
            let stack_hash = hasher.finish() as i64;
            let stack_hash = if stack_hash == 0 { 1 } else { stack_hash };
            callstacks_map
                .entry(stack_hash)
                .or_insert_with(|| frames.clone());
            parsed_samples.push(ParsedSample {
                sample_id: i as i64 + 1,
                ts_ms: data_ns_to_ms(s.ts - start_ns),
                pid: s.pid,
                tid: s.tid,
                cpu_core: s.cpu.map(|c| c as i32).unwrap_or(-1),
                weight: 1.0,
                stack_id: stack_hash,
                stack: frames,
            });
        }
    }

    // ---------- app_name ----------
    let app_name = if let Some(pid) = target_pid {
        process_name(pid)
    } else {
        let mut counts: HashMap<u32, usize> = HashMap::new();
        for s in &spans {
            *counts.entry(s.pid).or_insert(0) += 1;
        }
        for s in &parsed_samples {
            *counts.entry(s.pid).or_insert(0) += 1;
        }
        let mut pids: Vec<u32> = spans
            .iter()
            .filter(|s| s.name == "PresentFrame")
            .map(|s| s.pid)
            .collect();
        pids.sort();
        let chosen = pids.first().copied().or_else(|| {
            // 并列时取较小 PID，保证结果确定性
            counts
                .iter()
                .max_by(|(pa, ca), (pb, cb)| ca.cmp(cb).then(pb.cmp(pa)))
                .map(|(p, _)| *p)
        })
        .unwrap_or(0);
        if chosen == 0 {
            "Linux Trace".into()
        } else {
            process_name(chosen)
        }
    };

    // ---------- notes / meta ----------
    let mut notes = Vec::new();
    if !filter_patterns.is_empty()
        && threads_out.is_empty()
        && spans.is_empty()
        && parsed_samples.is_empty()
    {
        notes.push(format!(
            "进程名过滤条件「{}」未匹配到任何进程，请检查正则表达式（不区分大小写，按进程名匹配）。",
            filter_patterns.join("、")
        ));
    }
    if spans.is_empty() {
        notes.push(
            "未解析到 atrace / PerfMark 业务打点（Slice / Counter）：请确认录制配置包含 ftrace/print 事件且 SDK 已写入 trace_marker。".into(),
        );
    }
    if !has_sched {
        notes.push(
            "未解析到 sched_switch 线程调度数据：无法计算 cpu_time_ms / wait_time_ms。".into(),
        );
    }
    if !has_samples {
        notes.push(
            "未解析到 CPU 采样调用栈数据（linux.perf / perf.data）：无法定位未插桩函数热点。".into(),
        );
    }
    if symbolizer_missing {
        notes.push(
            "未找到 llvm-symbolizer：调用栈仅以 module+0xoffset 形式保留，请安装 LLVM 或设置 PA_LLVM_SYMBOLIZER。".into(),
        );
    }
    if raw.clock == Some(10) {
        notes.push(
            "该 Trace 使用 perf 时钟（PERF clock）：时间戳相对 perf 会话起点，与 ftrace 数据合并时需确保使用同一时钟采集。".into(),
        );
    }
    if unclosed_spans > 0 {
        notes.push(format!(
            "有 {unclosed_spans} 个未闭合的 Span 已按 Trace 结束时间补齐时长。"
        ));
    }

    let cpu_cores = {
        let max_cpu = raw
            .states
            .iter()
            .filter_map(|s| s.cpu)
            .chain(raw.samples.iter().filter_map(|s| s.cpu))
            .max();
        match max_cpu {
            Some(m) if m >= 0 => (m as u32 + 1).max(1),
            _ => std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(1),
        }
    };

    let mut meta = HashMap::new();
    if let Some(clock) = raw.clock {
        meta.insert("trace_clock".into(), clock.to_string());
    }
    if let Some(sys) = raw.metas.get("system_name") {
        if !sys.is_empty() {
            meta.insert("system_name".into(), sys.clone());
        }
    }
    if let Some(rel) = raw.metas.get("system_release") {
        if !rel.is_empty() {
            meta.insert("system_release".into(), rel.clone());
        }
    }
    if is_android {
        if let Some(rel) = raw.metas.get("android_build_fingerprint") {
            if !rel.is_empty() {
                meta.insert("android_build_fingerprint".into(), rel.clone());
            }
        }
        notes.push("Android Trace（atrace/perfetto）：业务 Span 来自 [Category] Name，CPU 采样来自 linux.perf/perf_sample，调度状态来自 sched_switch。".into());
    }

    let callstacks: Vec<(i64, Vec<SymbolFrame>)> = callstacks_map.into_iter().collect();
    progress("finalizing", 0.82, "正在整理并输出标准化 Trace 数据...");
    Ok(ParsedOne {
        trace: ParsedTrace {
            platform: if is_android { "android".into() } else { "linux".into() },
            app_name,
            cpu_cores,
            duration_ms,
            target_fps,
            has_sched_data: has_sched,
            has_cpu_samples: has_samples,
            source_file: String::new(),
            meta,
            threads: threads_out,
            spans,
            counters,
            thread_states: states,
            samples: parsed_samples,
            callstacks,
            system_metrics,
            frame_janks,
            notes,
        },
        start_ns,
        end_ns,
        clock: raw.clock,
    })
}

fn shift_trace_times(t: &mut ParsedTrace, shift_ms: f64) {
    if shift_ms == 0.0 {
        return;
    }
    for s in &mut t.spans {
        s.start_ms += shift_ms;
    }
    for s in &mut t.thread_states {
        s.start_ms += shift_ms;
    }
    for c in &mut t.counters {
        c.ts_ms += shift_ms;
    }
    for s in &mut t.samples {
        s.ts_ms += shift_ms;
    }
    let shift_bucket = shift_ms.round() as i64;
    for m in &mut t.system_metrics {
        m.bucket_ms += shift_bucket;
    }
    for j in &mut t.frame_janks {
        j.start_ms += shift_ms;
    }
    // 本次实现不持久化 notes 以外的绝对时间，duration 单独调整
}

fn merge_supplementary(main: &mut ParsedOne, supp: ParsedOne, notes: &mut Vec<String>) {
    let delta_ns = match (main.clock, supp.clock) {
        (Some(a), Some(b)) if a == b => supp.start_ns - main.start_ns,
        (Some(a), Some(b)) => {
            notes.push(format!(
                "主 Trace 时钟（{a}）与附带 perf.data 时钟（{b}）不同，按两者开始时间对齐，采样可能有偏移。"
            ));
            supp.start_ns - main.start_ns
        }
        _ if main.start_ns > 1_000_000_000_000 && supp.start_ns > 1_000_000_000_000 => {
            notes.push(
                "主 Trace 与附带 perf.data 缺少时钟元数据，按两者均为绝对时间戳对齐。".into(),
            );
            supp.start_ns - main.start_ns
        }
        _ => {
            notes.push(
                "主 Trace 与附带 perf.data 缺少时钟元数据，按两者开始时间对齐（采样可能相对主 Trace 存在偏移）。".into(),
            );
            0
        }
    };
    let mut delta_ms = data_ns_to_ms(delta_ns);
    if delta_ms < 0.0 {
        let shift = -delta_ms;
        shift_trace_times(&mut main.trace, shift);
        main.trace.duration_ms += shift;
        main.start_ns -= delta_ns;
        delta_ms = 0.0;
    }
    let end_off_ms = delta_ms + data_ns_to_ms(supp.end_ns - supp.start_ns);
    if end_off_ms > main.trace.duration_ms {
        main.trace.duration_ms = end_off_ms.max(1.0);
    }
    // 采样与调用栈合并（重新分配 sample_id、处理 stack hash 冲突）
    let mut stack_map: HashMap<i64, Vec<SymbolFrame>> = main.trace.callstacks.iter().cloned().collect();
    let mut next_sample_id = main
        .trace
        .samples
        .iter()
        .map(|s| s.sample_id)
        .max()
        .unwrap_or(0)
        + 1;
    let supp_stack_map: HashMap<i64, Vec<SymbolFrame>> = supp.trace.callstacks.into_iter().collect();
    for mut s in supp.trace.samples {
        s.sample_id = next_sample_id;
        next_sample_id += 1;
        s.ts_ms += delta_ms;
        let frames = supp_stack_map
            .get(&s.stack_id)
            .cloned()
            .unwrap_or_else(|| s.stack.clone());
        let mut hasher = DefaultHasher::new();
        frames.iter().for_each(|f| {
            f.module.hash(&mut hasher);
            f.symbol.hash(&mut hasher);
        });
        let mut h = hasher.finish() as i64;
        if h == 0 {
            h = 1;
        }
        let mut candidate = h;
        loop {
            match stack_map.get(&candidate) {
                Some(existing)
                    if existing.len() != frames.len()
                        || existing.iter().zip(frames.iter()).any(|(a, b)| {
                            a.module != b.module
                                || a.symbol != b.symbol
                                || a.address != b.address
                        }) =>
                {
                    let mut hasher = DefaultHasher::new();
                    candidate.hash(&mut hasher);
                    candidate = hasher.finish() as i64;
                    if candidate == 0 {
                        candidate = 1;
                    }
                }
                Some(_) => break,
                None => {
                    stack_map.insert(candidate, frames.clone());
                    break;
                }
            }
        }
        s.stack_id = candidate;
        s.stack = frames;
        main.trace.samples.push(s);
    }
    main.trace.callstacks = stack_map.into_iter().collect();
    // 合并线程（避免重复）
    let existing: HashSet<(u32, u32)> = main
        .trace
        .threads
        .iter()
        .map(|t| (t.pid, t.tid))
        .collect();
    for t in supp.trace.threads {
        if existing.contains(&(t.pid, t.tid)) {
            continue;
        }
        main.trace.threads.push(t);
    }
    main.trace
        .threads
        .sort_by_key(|t| (t.pid, t.tid));
    if !main.trace.samples.is_empty() {
        main.trace.has_cpu_samples = true;
    }
    main.trace.duration_ms = main.trace.duration_ms.max(1.0);
}

#[derive(Default)]
pub struct ParseOptions {
    pub pdb_search_paths: Vec<String>,
    pub target_fps: Option<f64>,
    pub target_pid: Option<u32>,
    /// 进程名正则过滤（多个正则之间为 OR，不区分大小写）；为空表示不过滤。
    pub process_name_patterns: Vec<String>,
    /// 兼容 Android/HarmonyOS 解析器的字段：Linux 解析时与 pdb_search_paths 合并使用。
    pub symbol_paths: Vec<String>,
    /// 可选 llvm-symbolizer 可执行文件路径；为空时自动探测。
    pub llvm_symbolizer: Option<String>,
}

fn find_tp_or_err() -> Result<PathBuf> {
    find_trace_processor().ok_or_else(|| {
        anyhow!(
            "未找到 Perfetto trace_processor_shell。请运行 scripts/fetch-perfetto.sh 下载到 src-tauri/binaries/，或将其加入 PATH / 设置环境变量 PA_TRACE_PROCESSOR。"
        )
    })
}

/// 解析一个主 Trace（`.pftrace` / ftrace 文本 / `perf.data` / trace-cmd `trace.dat`）
/// 以及可选的附带 `perf.data`（用于把 trace-cmd+perf 录制结果合并为一个 ParsedTrace）。
pub fn parse_perfetto_files<F: FnMut(&str, f64, &str)>(
    paths: &[PathBuf],
    opts: &ParseOptions,
    mut progress: F,
) -> Result<ParsedTrace> {
    if paths.is_empty() {
        bail!("未提供 Trace 文件路径。");
    }
    let main_path = &paths[0];
    if !main_path.exists() {
        bail!("找不到文件: {}", main_path.display());
    }
    let tp = find_tp_or_err()?;

    let mut tmp_dirs: Vec<PathBuf> = Vec::new();
    let prep = |p: &Path| -> Result<(PathBuf, Option<PathBuf>)> { prepare_text_trace(p) };

    let (main_prepared, main_tmp) = prep(main_path)?;
    if let Some(d) = main_tmp {
        tmp_dirs.push(d);
    }
    let mut result = parse_one(&tp, &main_prepared, opts, &mut progress)?;

    let mut notes = result.trace.notes.clone();
    for p in &paths[1..] {
        if !p.exists() {
            continue;
        }
        progress(
            "parsing",
            0.36,
            &format!("正在合并附带采样文件: {}", p.display()),
        );
        let (prepared, tmp) = prep(p)?;
        if let Some(d) = tmp {
            tmp_dirs.push(d);
        }
        let supp = parse_one(&tp, &prepared, opts, &mut progress)?;
        merge_supplementary(&mut result, supp, &mut notes);
    }
    result.trace.notes = notes;

    for d in tmp_dirs {
        let _ = std::fs::remove_dir_all(d);
    }
    Ok(result.trace)
}

 /// 发现主 Trace 及同目录同名的附带文件：
/// 例：`rec-1.ftrace.txt` + `rec-1.perf.data`，`rec-1.trace.dat` + `rec-1.perf.data`，
/// `rec-1.pftrace` + `rec-1.perf.data`（若有）。
pub fn discover_parts(main: &Path) -> Vec<PathBuf> {
    let mut parts = vec![main.to_path_buf()];
    let mut push = |cand: PathBuf| {
        if cand.exists() && cand != main && !parts.contains(&cand) {
            parts.push(cand);
        }
    };
    let file_name = main
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    if file_name.ends_with(".perf.data") {
        return parts;
    }
    let stem = main.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let mut base = stem;
    if let Some(b) = base.strip_suffix(".ftrace") {
        base = b;
    } else if let Some(b) = base.strip_suffix(".trace") {
        base = b;
    }
    if !base.is_empty() {
        push(main.with_file_name(format!("{base}.perf.data")));
    }
    // 若主文件就是 trace-cmd 的原始 trace.dat，附带转换前的 ftrace 文本不在同目录，无需发现。
    parts
}


/// 当前平台支持的导入扩展名 / 文件名判断（供 lib.rs 使用）。
pub fn is_supported_trace_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "pftrace" | "txt" | "trace" | "dat" | "pb" | "perf" | "data")
        || file_name.ends_with(".perf.data")
}

/// 仅用于测试与设备信息：返回解析器所需的两个外部工具状态。
pub fn probe_tooling() -> (bool, bool) {
    (
        find_trace_processor().is_some(),
        find_symbolizer().is_some(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_rows_with_empty_and_null_cells() {
        let cells = split_csv_row("\"frame\",\"0\",\"\",\"2\",\"1299\",\"[NULL]\"").unwrap();
        assert_eq!(cells, vec!["frame", "0", "", "2", "1299", "[NULL]"]);

        let mut raw = RawData::default();
        let data = "\"kind\",\"c1\",\"c2\",\"c3\",\"c4\",\"c5\",\"c6\",\"c7\",\"c8\",\"c9\",\"c10\"\n\
\"bounds\",\"100\",\"200\",\"3\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\"\n\
\"procs\",\"123\",\"617070\",\"\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\",\"[NULL]\"\n\
\"slice\",\"7\",\"100\",\"50000000\",\"[NULL]\",\"124\",\"123\",\"5B52656E6465725D2050726573656E744672616D65\",\"42\",\"1\",\"[NULL]\"\n";
        raw.ingest_csv(std::io::Cursor::new(data)).unwrap();
        assert_eq!(raw.bounds_start, Some(100));
        assert_eq!(raw.bounds_end, Some(200));
        assert_eq!(raw.clock, Some(3));
        assert_eq!(raw.procs.len(), 1);
        assert_eq!(raw.procs[0].name.as_deref(), Some("app"));
        assert_eq!(raw.slices.len(), 1);
        assert_eq!(raw.slices[0].name, "[Render] PresentFrame");
        assert_eq!(raw.slices[0].tid, Some(124));
        assert_eq!(raw.slices[0].pid, 123);
        assert_eq!(raw.slices[0].cookie, Some(42));
        assert!(raw.slices[0].is_async);
    }

    #[test]
    fn atrace_name_split() {
        assert_eq!(
            split_atrace("[Render] PresentFrame"),
            ("Render".to_string(), "PresentFrame".to_string())
        );
        assert_eq!(
            split_atrace("[GPU]FrameGpuTimeUs"),
            ("GPU".to_string(), "FrameGpuTimeUs".to_string())
        );
        assert_eq!(split_atrace("RssMb"), (String::new(), "RssMb".to_string()));
        assert_eq!(split_atrace("[broken"), (String::new(), "[broken".to_string()));
    }

    #[test]
    fn sched_state_mapping() {
        assert_eq!(map_sched_state("Running", false).0, "Running");
        assert_eq!(map_sched_state("R", false).0, "Runnable");
        assert_eq!(map_sched_state("R+", false).0, "Runnable");
        assert_eq!(map_sched_state("S", false).0, "Sleep");
        assert_eq!(map_sched_state("S", false).1, "S");
        assert_eq!(map_sched_state("D", false).0, "IO");
        assert_eq!(map_sched_state("DK", false).0, "IO");
        assert_eq!(map_sched_state("T", false).0, "Blocked");
        assert_eq!(map_sched_state("S", true).0, "IO");
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(hex_to_string("617070").as_deref(), Some("app"));
        assert_eq!(hex_to_string("").as_deref(), Some(""));
        assert_eq!(hex_to_string("[NULL]"), None);
    }

    #[test]
    fn address_correction_matches_perfetto_formula() {
        // 普通 PIE：链接地址 0x1000 左右，映射 load_bias 为 0 时修正后可直接给 llvm-symbolizer
        let load = ElfLoadInfo {
            p_vaddr: 0x400000,
            p_align: 0x200000,
        };
        // perf.data 的 /elf 映射：rel_pc = abs - 0x400000，load_bias=0 -> 加 0x400000
        assert_eq!(
            compute_address_correction("/elf", 0, 0, 0, &load),
            0x400000
        );
        let pie = ElfLoadInfo {
            p_vaddr: 0x16c0,
            p_align: 0x1000,
        };
        assert_eq!(compute_address_correction("/bin/app", 0, 0, 0, &pie), 0x1000);
        assert_eq!(
            compute_address_correction("/bin/app", 0x1000, 0, 0, &pie),
            0
        );
        assert_eq!(
            compute_address_correction("[kernel.kallsyms]_text", 0, 0, 0, &load),
            0x400000
        );
    }

    #[test]
    fn parse_elf_headers_from_self_exe() {
        let info = read_elf_exec_load(&std::env::current_exe().expect("current exe")).expect("self exe must be ELF");
        assert!(info.p_align == 0 || info.p_align.is_power_of_two());
    }

    #[test]
    fn discover_parts_finds_sibling_perf_data() {
        let dir = temp_work_dir("parts").unwrap();
        let main = dir.join("rec-1.trace.dat");
        let perf = dir.join("rec-1.perf.data");
        std::fs::write(&main, b"x").unwrap();
        std::fs::write(&perf, b"x").unwrap();
        let parts = discover_parts(&main);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], main);
        assert_eq!(parts[1], perf);

        let txt = dir.join("rec-2.ftrace.txt");
        let perf2 = dir.join("rec-2.perf.data");
        std::fs::write(&txt, b"x").unwrap();
        std::fs::write(&perf2, b"x").unwrap();
        let parts2 = discover_parts(&txt);
        assert_eq!(parts2, vec![txt, perf2]);

        // perf.data 自身不会再寻找附带文件
        let parts3 = discover_parts(&perf);
        assert_eq!(parts3, vec![perf]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_text_trace_keeps_plaintext_dat() {
        let dir = temp_work_dir("textdat").unwrap();
        let path = dir.join("plain.trace.dat");
        std::fs::write(
            &path,
            "# tracer: nop\n   app-1 [000] d... 1.000000000: sched_switch: prev_comm=app prev_pid=1 prev_prio=120 prev_state=R ==> next_comm=swapper/0 next_pid=0 next_prio=120\n",
        )
        .unwrap();
        let (prepared, tmp) = prepare_text_trace(&path).unwrap();
        assert_eq!(prepared, path);
        assert!(tmp.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn supported_trace_path_extensions() {
        assert!(is_supported_trace_path(Path::new("a.pftrace")));
        assert!(is_supported_trace_path(Path::new("a.perf.data")));
        assert!(is_supported_trace_path(Path::new("a.trace.dat")));
        assert!(is_supported_trace_path(Path::new("a.ftrace.txt")));
        assert!(!is_supported_trace_path(Path::new("a.etl")));
        assert!(!is_supported_trace_path(Path::new("a.exe")));
    }

    #[test]
    fn symbolizer_resolves_compiled_binary_symbols() {
        let Some(cc) = which_any(&["cc", "gcc", "clang"]) else {
            eprintln!("跳过符号化集成测试：未找到 C 编译器");
            return;
        };
        let Some(sym) = find_symbolizer() else {
            eprintln!("跳过符号化集成测试：未找到 llvm-symbolizer");
            return;
        };
        let work = temp_work_dir("symtest").unwrap();
        let src = work.join("symtest.c");
        let exe = work.join("symtest");
        std::fs::write(
            &src,
            "\n__attribute__((noinline)) int pa_symbol_test_func(int x) { return x * 3 + 1; }\nint main(void) { return pa_symbol_test_func(2); }\n",
        )
        .unwrap();
        let compiled = Command::new(&cc)
            .arg("-g")
            .arg("-O0")
            .arg("-no-pie")
            .arg("-o")
            .arg(&exe)
            .arg(&src)
            .output();
        if compiled.map(|o| !o.status.success()).unwrap_or(true) {
            eprintln!("跳过符号化集成测试：编译测试程序失败");
            let _ = std::fs::remove_dir_all(&work);
            return;
        }
        // 通过 nm 读取函数地址
        let nm_out = Command::new("nm").arg(&exe).output().ok();
        let addr = nm_out
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
            .lines()
            .find_map(|line| {
                let mut parts = line.split_whitespace();
                let a = parts.next()?;
                let kind = parts.next()?;
                let name = parts.next()?;
                if name == "pa_symbol_test_func" && (kind == "T" || kind == "t") {
                    u64::from_str_radix(a, 16).ok()
                } else {
                    None
                }
            });
        let Some(addr) = addr else {
            eprintln!("跳过符号化集成测试：nm 未找到函数符号");
            let _ = std::fs::remove_dir_all(&work);
            return;
        };
        let load = read_elf_exec_load(&exe).expect("elf load info");
        // 非 PIE：perf 映射的 rel_pc = link_addr - AlignDown(p_vaddr, p_align)
        let aligned = align_down(load.p_vaddr, if load.p_align == 0 { 1 } else { load.p_align });
        let rel_pc = addr - aligned;
        let corr = compute_address_correction("/symtest", 0, 0, 0, &load);
        let resolved = run_symbolizer(&sym, &exe, &[rel_pc + corr]);
        assert_eq!(
            resolved.get(&(rel_pc + corr)).map(String::as_str),
            Some("pa_symbol_test_func"),
            "resolved={resolved:?} addr={addr:#x} rel={rel_pc:#x} corr={corr:#x}"
        );
        let _ = std::fs::remove_dir_all(&work);
    }

    fn which_any(names: &[&str]) -> Option<PathBuf> {
        for n in names {
            if let Some(p) = which(n) {
                return Some(p);
            }
        }
        None
    }

    #[test]
    fn parse_symbolizer_json_lines() {
        let out = "\
{\"Address\":\"0x400513\",\"ModuleName\":\"/tmp/elf\",\"Symbol\":[{\"Column\":0,\"Discriminator\":0,\"FileName\":\"\",\"FunctionName\":\"GlobalFunc\",\"Line\":0,\"StartAddress\":\"0x400502\",\"StartFileName\":\"\",\"StartLine\":0}]}
{\"Address\":\"0x4005a7\",\"ModuleName\":\"/tmp/elf\",\"Symbol\":[{\"Column\":0,\"Discriminator\":0,\"FileName\":\"\",\"FunctionName\":\"\",\"Line\":0,\"StartAddress\":\"\",\"StartFileName\":\"\",\"StartLine\":0}]}
";
        let map = parse_symbolizer_output(out);
        assert_eq!(map.get(&0x400513).map(String::as_str), Some("GlobalFunc"));
        assert!(!map.contains_key(&0x4005a7));
    }
}
