//! macOS / iOS `.trace` 解析器：调用 `xcrun xctrace export` 导出 ToC、time-profile（Time Profiler 采样）、
//! thread-state（Thread State Trace 线程状态）与 os-signpost 表，并结合 `.signposts.ndjson`
//! 或 trace 内的 os-signpost 表解析 PerfMark 的 Span/Counter 业务打点。
//!
//! 符号化：对 name 为十六进制地址的帧，按 binary 的 path/arch/load-addr 调用 `xcrun atos` 批量还原；
//! 二进制不存在或 atos 失败时回退为 `模块+0x偏移`。
#![cfg(target_os = "macos")]

use crate::storage::models::*;
use anyhow::{anyhow, bail, Context, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;
use quick_xml::XmlVersion;
use regex::RegexBuilder;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File as StdFile;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const XCRUN: &str = "/usr/bin/xcrun";
const ATOS: &str = "/usr/bin/xcrun";

pub struct ParseOptions {
    pub target_fps: Option<f64>,
    pub target_pid: Option<u32>,
    /// 进程名正则过滤（多个正则之间为 OR，不区分大小写）；为空表示不过滤。
    pub process_name_patterns: Vec<String>,
    /// 可选的 signpost ndjson 日志路径；为空时自动查找同名 `.signposts.ndjson` / sidecar。
    pub signpost_log: Option<String>,
}

// ---------------------------------------------------------------------------
// 轻量 XML DOM + 流式行解析（quick-xml 0.42）
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<Node>,
}

impl Node {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
    fn id(&self) -> Option<u64> {
        self.attr("id").and_then(|s| s.trim().parse::<u64>().ok())
    }
    fn ref_id(&self) -> Option<u64> {
        self.attr("ref").and_then(|s| s.trim().parse::<u64>().ok())
    }
}

fn node_from_start(e: &BytesStart<'_>) -> Result<Node> {
    let name = e.name().as_ref().to_string();
    let mut attrs = Vec::new();
    for a in e.attributes().with_checks(false) {
        let a = a.map_err(|err| anyhow!("XML 属性解析失败：{err}"))?;
        let key = a.key.as_ref().to_string();
        let val = a
            .normalized_value(XmlVersion::Implicit1_0)
            .map(|c| c.to_string())
            .unwrap_or_else(|_| a.value.to_string());
        attrs.push((key, val));
    }
    Ok(Node {
        name,
        attrs,
        text: String::new(),
        children: Vec::new(),
    })
}

fn push_text(stack: &mut [Node], s: &str) {
    if let Some(top) = stack.last_mut() {
        top.text.push_str(s);
    }
}

fn resolve_general_ref(e: &quick_xml::events::BytesRef<'_>) -> Option<String> {
    if e.is_char_ref() {
        return e.resolve_char_ref().ok().flatten().map(|c| c.to_string());
    }
    quick_xml::escape::resolve_predefined_entity(e).map(|s| s.to_string())
}

/// 流式解析 XML：每完成一个 `<row>` 立即交付回调，不保留整棵树；其余元素按栈构建（用于 ToC 等小文档）。
fn stream_xml<R: BufRead, F: FnMut(Node) -> Result<()>>(reader: R, mut on_row: F) -> Result<()> {
    let mut xml = Reader::from_reader(reader);
    xml.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut stack: Vec<Node> = Vec::new();
    loop {
        buf.clear();
        match xml.read_event_into(&mut buf) {
            Err(e) => bail!("XML 解析失败（偏移 {}）：{e}", xml.buffer_position()),
            Ok(Event::Start(e)) => {
                stack.push(node_from_start(&e)?);
            }
            Ok(Event::Empty(e)) => {
                let node = node_from_start(&e)?;
                if node.name == "row" {
                    on_row(node)?;
                } else if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                }
            }
            Ok(Event::End(_)) => {
                if let Some(node) = stack.pop() {
                    if node.name == "row" {
                        on_row(node)?;
                    } else if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    }
                }
            }
            Ok(Event::Text(e)) => push_text(&mut stack, &e.into_inner()),
            Ok(Event::CData(e)) => push_text(&mut stack, &e.into_inner()),
            Ok(Event::GeneralRef(e)) => {
                let resolved = resolve_general_ref(&e);
                if let Some(s) = resolved {
                    push_text(&mut stack, &s);
                } else {
                    let raw = format!("&{};", &*e);
                    push_text(&mut stack, &raw);
                }
            }
            Ok(Event::Decl(_)) | Ok(Event::PI(_)) | Ok(Event::DocType(_)) | Ok(Event::Comment(_)) => {}
            Ok(Event::Eof) => break,
        }
    }
    Ok(())
}

/// 解析完整小文档（ToC）为根节点。
fn parse_dom<R: BufRead>(reader: R) -> Result<Node> {
    let mut xml = Reader::from_reader(reader);
    xml.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    loop {
        buf.clear();
        match xml.read_event_into(&mut buf) {
            Err(e) => bail!("XML 解析失败（偏移 {}）：{e}", xml.buffer_position()),
            Ok(Event::Start(e)) => stack.push(node_from_start(&e)?),
            Ok(Event::Empty(e)) => {
                let node = node_from_start(&e)?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else if root.is_none() {
                    root = Some(node);
                }
            }
            Ok(Event::End(_)) => {
                if let Some(node) = stack.pop() {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        root = Some(node);
                    }
                }
            }
            Ok(Event::Text(e)) => push_text(&mut stack, &e.into_inner()),
            Ok(Event::CData(e)) => push_text(&mut stack, &e.into_inner()),
            Ok(Event::GeneralRef(e)) => {
                if let Some(s) = resolve_general_ref(&e) {
                    push_text(&mut stack, &s);
                }
            }
            Ok(Event::Decl(_)) | Ok(Event::PI(_)) | Ok(Event::DocType(_)) | Ok(Event::Comment(_)) => {}
            Ok(Event::Eof) => break,
        }
    }
    root.ok_or_else(|| anyhow!("XML 文档为空"))
}

fn parse_dom_str(content: &str) -> Result<Node> {
    parse_dom(BufReader::new(content.as_bytes()))
}

/// 单元格文本：优先自身文本，其次嵌套子节点文本（如 `<string>`），最后 fmt 属性。
fn value_text(node: &Node) -> String {
    let t = node.text.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    for ch in &node.children {
        let s = value_text(ch);
        if !s.is_empty() {
            return s;
        }
    }
    node.attr("fmt").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn parse_hex_or_dec(s: &str) -> Option<u64> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        t.parse::<u64>().ok()
    }
}

// ---------------------------------------------------------------------------
// ToC / sidecar
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct TargetProcess {
    name: String,
    pid: u32,
    arguments: String,
}

#[derive(Debug, Clone, Default)]
struct TocInfo {
    device_platform: String,
    device_model: String,
    device_name: String,
    device_uuid: String,
    os_version: String,
    target_process: Option<TargetProcess>,
    all_processes: bool,
    start_date_raw: String,
    end_date_raw: String,
    start_epoch_ms: Option<f64>,
    end_epoch_ms: Option<f64>,
    duration_ms: f64,
    template_name: String,
    schemas: HashSet<String>,
    /// os-signpost 表在 ToC 中的 category 属性（例如 PointsOfInterest）。
    signpost_category: Option<String>,
    processes: Vec<(u32, String, String)>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Sidecar {
    #[serde(default)]
    target_pid: Option<u32>,
    #[serde(default)]
    target_process_name: Option<String>,
    #[serde(default)]
    target_device: String,
    #[serde(default)]
    target_platform: String,
    #[serde(default)]
    target_name: Option<String>,
    #[serde(default)]
    target_os_version: Option<String>,
    #[serde(default)]
    signpost_log: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    startup_command: Option<String>,
}

fn parse_toc_dom(root: &Node) -> Result<TocInfo> {
    let run = root
        .children_named("run")
        .find(|r| r.attr("number").map(|n| n == "1").unwrap_or(false))
        .or_else(|| root.child("run"))
        .ok_or_else(|| anyhow!("trace ToC 中缺少 run 节点，录制包可能已损坏或不完整"))?;
    let mut info = TocInfo::default();
    if let Some(info_node) = run.child("info") {
        if let Some(target) = info_node.child("target") {
            if let Some(dev) = target.child("device") {
                info.device_platform = dev.attr("platform").unwrap_or("").to_string();
                info.device_model = dev.attr("model").unwrap_or("").to_string();
                info.device_name = dev.attr("name").unwrap_or("").to_string();
                info.device_uuid = dev.attr("uuid").unwrap_or("").to_string();
                info.os_version = dev.attr("os-version").unwrap_or("").to_string();
            }
            if let Some(proc_node) = target.child("process") {
                info.target_process = Some(TargetProcess {
                    name: proc_node.attr("name").unwrap_or("").to_string(),
                    pid: proc_node
                        .attr("pid")
                        .and_then(|p| p.trim().parse::<u32>().ok())
                        .unwrap_or(0),
                    arguments: proc_node.attr("arguments").unwrap_or("").to_string(),
                });
            }
            if target.child("all-processes").is_some() {
                info.all_processes = true;
            }
        }
        if let Some(summary) = info_node.child("summary") {
            if let Some(sd) = summary.child("start-date") {
                info.start_date_raw = sd.text.trim().to_string();
                info.start_epoch_ms = parse_rfc3339_ms(&info.start_date_raw);
            }
            if let Some(ed) = summary.child("end-date") {
                info.end_date_raw = ed.text.trim().to_string();
                info.end_epoch_ms = parse_rfc3339_ms(&info.end_date_raw);
            }
            if let Some(d) = summary.child("duration") {
                if let Ok(secs) = d.text.trim().parse::<f64>() {
                    info.duration_ms = (secs * 1000.0).max(0.0);
                }
            }
            if let Some(t) = summary.child("template-name") {
                info.template_name = t.text.trim().to_string();
            }
        }
    }
    if info.duration_ms <= 0.0 {
        if let (Some(s), Some(e)) = (info.start_epoch_ms, info.end_epoch_ms) {
            info.duration_ms = (e - s).max(0.0);
        }
    }
    if let Some(procs) = run.child("processes") {
        for p in procs.children_named("process") {
            let pid = p.attr("pid").and_then(|s| s.trim().parse::<u32>().ok());
            let name = p.attr("name").unwrap_or("").to_string();
            let path = p.attr("path").unwrap_or("").to_string();
            if let Some(pid) = pid {
                info.processes.push((pid, name, path));
            }
        }
    }
    if let Some(data) = run.child("data") {
        for table in data.children_named("table") {
            if let Some(schema) = table.attr("schema") {
                info.schemas.insert(schema.to_string());
                if schema == "os-signpost" {
                    if let Some(cat) = table.attr("category") {
                        if cat == "PointsOfInterest" {
                            info.signpost_category = Some(cat.to_string());
                        } else if info.signpost_category.is_none() {
                            info.signpost_category = Some(cat.to_string());
                        }
                    } else if info.signpost_category.is_none() {
                        info.signpost_category = Some(String::new());
                    }
                }
            }
        }
    }
    Ok(info)
}

fn parse_rfc3339_ms(s: &str) -> Option<f64> {
    let dt = chrono::DateTime::parse_from_rfc3339(s.trim()).ok()?;
    Some(dt.timestamp() as f64 * 1000.0 + dt.timestamp_subsec_nanos() as f64 / 1e6)
}

fn read_sidecar(trace: &Path) -> Option<Sidecar> {
    let path = trace.with_extension("record.json");
    let text = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str::<Sidecar>(&text).ok()
}

// ---------------------------------------------------------------------------
// 导出辅助
// ---------------------------------------------------------------------------

fn unique_temp(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "pa_xctrace_{tag}_{}_{}_{}.xml",
        std::process::id(),
        nanos,
        n
    ))
}

fn stderr_tail(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(max_chars);
    chars[start..].iter().collect::<String>().trim().to_string()
}

/// 运行 xctrace export 到临时文件。返回临时文件路径（调用方负责删除）。
fn export_with_xpath(trace: &Path, xpath: Option<&str>) -> Result<PathBuf> {
    let tmp = unique_temp("export");
    let _ = std::fs::remove_file(&tmp);
    let mut cmd = Command::new(XCRUN);
    cmd.arg("xctrace").arg("export").arg("--input").arg(trace);
    if let Some(xp) = xpath {
        cmd.arg("--xpath").arg(xp);
    } else {
        cmd.arg("--toc");
    }
    cmd.arg("--output").arg(&tmp);
    cmd.stdin(Stdio::null());
    let output = cmd
        .output()
        .with_context(|| format!("启动 xcrun xctrace export 失败（trace={}）", trace.display()))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || !tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
        bail!(
            "xcrun xctrace export 失败（{}）：{}",
            xpath.unwrap_or("--toc"),
            stderr_tail(&stderr, 800)
        );
    }
    Ok(tmp)
}

fn export_toc_xml(trace: &Path) -> Result<String> {
    let tmp = export_with_xpath(trace, None)?;
    let text = std::fs::read_to_string(&tmp).context("读取 xctrace ToC 临时文件失败")?;
    let _ = std::fs::remove_file(&tmp);
    Ok(text)
}

fn export_table_xpath(
    trace: &Path,
    schema: &str,
    category: Option<&str>,
) -> Result<Option<PathBuf>> {
    let primary = match category {
        Some(cat) if !cat.is_empty() => format!(
            "/trace-toc/run[@number=\"1\"]/data/table[@schema=\"{schema}\" and @category=\"{cat}\"]"
        ),
        _ => format!("/trace-toc/run[@number=\"1\"]/data/table[@schema=\"{schema}\"]"),
    };
    match export_with_xpath(trace, Some(&primary)) {
        Ok(p) => Ok(Some(p)),
        Err(primary_err) => {
            // 有的 xctrace 版本不支持 predicate，退回仅按 schema 导出。
            let fallback = format!("/trace-toc/run[@number=\"1\"]/data/table[@schema=\"{schema}\"]");
            if fallback != primary {
                match export_with_xpath(trace, Some(&fallback)) {
                    Ok(p) => Ok(Some(p)),
                    Err(_) => Err(primary_err),
                }
            } else {
                Err(primary_err)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 原始数据结构与共享缓存
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct BinaryDef {
    name: String,
    arch: String,
    load_addr: Option<u64>,
    path: String,
    #[allow(dead_code)]
    uuid: String,
}

#[derive(Debug, Clone, Default)]
struct FrameDef {
    name: String,
    addr: Option<u64>,
    binary: Option<BinaryDef>,
}

struct Backtrace {
    frames: Vec<Rc<FrameDef>>,
}

struct RawSample {
    ts_ms: f64,
    pid: u32,
    tid: u32,
    cpu_core: i32,
    weight_ms: f64,
    bt: Option<Rc<Backtrace>>,
}

#[derive(Debug, Clone)]
struct RawState {
    pid: u32,
    tid: u32,
    start_ms: f64,
    duration_ms: f64,
    state: String,
    cpu_core: i32,
}

#[derive(Default)]
struct Caches {
    pids: HashMap<u64, u32>,
    tids: HashMap<u64, u32>,
    processes: HashMap<u64, (u32, String)>,
    threads: HashMap<u64, (u32, u32)>,
    frames: HashMap<u64, Rc<FrameDef>>,
    binaries: HashMap<u64, BinaryDef>,
    weights: HashMap<u64, f64>,
    cores: HashMap<u64, i32>,
    states: HashMap<u64, String>,
    nums: HashMap<u64, f64>,
    backtraces: HashMap<u64, Rc<Backtrace>>,
    tagged: HashMap<u64, Rc<Backtrace>>,
    process_names: HashMap<u32, String>,
    main_tids: HashSet<(u32, u32)>,
}

fn process_name_from_fmt(fmt: &str) -> String {
    if fmt.ends_with(')') {
        if let Some(idx) = fmt.rfind(" (") {
            return fmt[..idx].trim().to_string();
        }
    }
    fmt.trim().to_string()
}

fn resolve_pid(node: &Node, c: &mut Caches) -> Option<u32> {
    if let Some(id) = node.ref_id() {
        return c.pids.get(&id).copied();
    }
    let v = value_text(node).parse::<u32>().ok()?;
    if let Some(id) = node.id() {
        c.pids.insert(id, v);
    }
    Some(v)
}

fn resolve_tid(node: &Node, c: &mut Caches) -> Option<u32> {
    if let Some(id) = node.ref_id() {
        return c.tids.get(&id).copied();
    }
    let v = value_text(node).parse::<u32>().ok()?;
    if let Some(id) = node.id() {
        c.tids.insert(id, v);
    }
    Some(v)
}

fn resolve_process(node: &Node, c: &mut Caches) -> Option<(u32, String)> {
    if let Some(id) = node.ref_id() {
        return c.processes.get(&id).cloned();
    }
    let mut pid: Option<u32> = None;
    for ch in node.children_named("pid") {
        if pid.is_none() {
            pid = resolve_pid(ch, c);
        }
    }
    let pid = pid?;
    let mut name = node.attr("fmt").map(process_name_from_fmt).unwrap_or_default();
    if name.is_empty() {
        name = value_text(node);
    }
    if let Some(id) = node.id() {
        c.processes.insert(id, (pid, name.clone()));
    }
    if !name.is_empty() {
        c.process_names.entry(pid).or_insert(name.clone());
    }
    Some((pid, name))
}

fn resolve_thread(node: &Node, c: &mut Caches) -> Option<(u32, u32)> {
    if let Some(id) = node.ref_id() {
        return c.threads.get(&id).copied();
    }
    let mut tid: Option<u32> = None;
    let mut proc: Option<(u32, String)> = None;
    for ch in &node.children {
        match ch.name.as_str() {
            "tid" => {
                if tid.is_none() {
                    tid = resolve_tid(ch, c);
                }
            }
            "process" => {
                if proc.is_none() {
                    proc = resolve_process(ch, c);
                }
            }
            _ => {}
        }
    }
    let tid = tid?;
    let (pid, _) = proc?;
    if let Some(id) = node.id() {
        c.threads.insert(id, (pid, tid));
    }
    if node
        .attr("fmt")
        .map(|f| f.trim_start().starts_with("Main Thread"))
        .unwrap_or(false)
    {
        c.main_tids.insert((pid, tid));
    }
    Some((pid, tid))
}

fn resolve_num(node: &Node, c: &mut Caches) -> Option<f64> {
    if let Some(id) = node.ref_id() {
        return c.nums.get(&id).copied();
    }
    let v = value_text(node).parse::<f64>().ok()?;
    if let Some(id) = node.id() {
        c.nums.insert(id, v);
    }
    Some(v)
}

fn resolve_weight_ms(node: &Node, c: &mut Caches) -> Option<f64> {
    if let Some(id) = node.ref_id() {
        return c.weights.get(&id).copied();
    }
    let ns = value_text(node).parse::<f64>().ok()?;
    let ms = ns / 1_000_000.0;
    if let Some(id) = node.id() {
        c.weights.insert(id, ms);
    }
    Some(ms)
}

fn resolve_core(node: &Node, c: &mut Caches) -> Option<i32> {
    if let Some(id) = node.ref_id() {
        return c.cores.get(&id).copied();
    }
    let text = value_text(node);
    let v = text.parse::<i32>().ok().or_else(|| {
        let digits: String = text
            .trim_start_matches("CPU")
            .trim()
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        digits.parse::<i32>().ok()
    })?;
    if let Some(id) = node.id() {
        c.cores.insert(id, v);
    }
    Some(v)
}

fn resolve_state(node: &Node, c: &mut Caches) -> Option<String> {
    if let Some(id) = node.ref_id() {
        return c.states.get(&id).cloned();
    }
    let v = value_text(node);
    if v.is_empty() {
        return None;
    }
    if let Some(id) = node.id() {
        c.states.insert(id, v.clone());
    }
    Some(v)
}

fn resolve_binary(node: &Node, c: &mut Caches) -> Option<BinaryDef> {
    if let Some(id) = node.ref_id() {
        return c.binaries.get(&id).cloned();
    }
    let def = BinaryDef {
        name: node.attr("name").unwrap_or("").to_string(),
        arch: node.attr("arch").unwrap_or("").to_string(),
        load_addr: node.attr("load-addr").and_then(parse_hex_or_dec),
        path: node.attr("path").unwrap_or("").to_string(),
        uuid: node.attr("UUID").unwrap_or("").to_string(),
    };
    if let Some(id) = node.id() {
        c.binaries.insert(id, def.clone());
    }
    Some(def)
}

fn resolve_frame(node: &Node, c: &mut Caches) -> Option<Rc<FrameDef>> {
    if let Some(id) = node.ref_id() {
        return c.frames.get(&id).cloned();
    }
    let mut binary = None;
    for ch in node.children_named("binary") {
        binary = resolve_binary(ch, c);
        if binary.is_some() {
            break;
        }
    }
    let def = Rc::new(FrameDef {
        name: node.attr("name").unwrap_or("").to_string(),
        addr: node.attr("addr").and_then(parse_hex_or_dec),
        binary,
    });
    if let Some(id) = node.id() {
        c.frames.insert(id, def.clone());
    }
    Some(def)
}

fn resolve_backtrace(node: &Node, c: &mut Caches) -> Option<Rc<Backtrace>> {
    if let Some(id) = node.ref_id() {
        return c.backtraces.get(&id).cloned();
    }
    let mut frames = Vec::new();
    for ch in node.children_named("frame") {
        if let Some(f) = resolve_frame(ch, c) {
            frames.push(f);
        }
    }
    let bt = Rc::new(Backtrace { frames });
    if let Some(id) = node.id() {
        c.backtraces.insert(id, bt.clone());
    }
    Some(bt)
}

fn resolve_tagged_backtrace(node: &Node, c: &mut Caches) -> Option<Rc<Backtrace>> {
    if let Some(id) = node.ref_id() {
        return c.tagged.get(&id).cloned();
    }
    let mut bt = None;
    for ch in node.children_named("backtrace") {
        bt = resolve_backtrace(ch, c);
        if bt.is_some() {
            break;
        }
    }
    let bt = bt?;
    if let Some(id) = node.id() {
        c.tagged.insert(id, bt.clone());
    }
    Some(bt)
}

// ---------------------------------------------------------------------------
// time-profile 表
// ---------------------------------------------------------------------------

struct TimeProfileTable {
    samples: Vec<RawSample>,
    process_names: HashMap<u32, String>,
    main_tids: HashSet<(u32, u32)>,
}

fn handle_sample_row(row: &Node, c: &mut Caches, out: &mut Vec<RawSample>) {
    let mut ts_ns: Option<f64> = None;
    let mut thread: Option<(u32, u32)> = None;
    let mut row_pid: Option<u32> = None;
    let mut core: Option<i32> = None;
    let mut weight_ms: Option<f64> = None;
    let mut bt: Option<Rc<Backtrace>> = None;
    for ch in &row.children {
        match ch.name.as_str() {
            "sample-time" => ts_ns = resolve_num(ch, c),
            "thread" => thread = resolve_thread(ch, c),
            "process" => {
                if let Some((pid, _)) = resolve_process(ch, c) {
                    row_pid = Some(pid);
                }
            }
            "core" => core = resolve_core(ch, c),
            "weight" => weight_ms = resolve_weight_ms(ch, c),
            "tagged-backtrace" => bt = resolve_tagged_backtrace(ch, c),
            "thread-state" => {
                let _ = resolve_state(ch, c);
            }
            _ => {}
        }
    }
    let Some(ts_ns) = ts_ns else { return };
    let Some((tid_pid, tid)) = thread else { return };
    let pid = if tid_pid != 0 { tid_pid } else { row_pid.unwrap_or(0) };
    out.push(RawSample {
        ts_ms: ts_ns / 1_000_000.0,
        pid,
        tid,
        cpu_core: core.unwrap_or(-1),
        weight_ms: weight_ms.unwrap_or(1.0),
        bt,
    });
}

fn parse_time_profile_reader<R: BufRead>(reader: R) -> Result<TimeProfileTable> {
    let mut c = Caches::default();
    let mut samples = Vec::new();
    stream_xml(reader, |row| {
        handle_sample_row(&row, &mut c, &mut samples);
        Ok(())
    })?;
    Ok(TimeProfileTable {
        samples,
        process_names: c.process_names,
        main_tids: c.main_tids,
    })
}

// ---------------------------------------------------------------------------
// thread-state 表
// ---------------------------------------------------------------------------

struct ThreadStateTable {
    states: Vec<RawState>,
    process_names: HashMap<u32, String>,
    main_tids: HashSet<(u32, u32)>,
}

fn parse_thread_state_reader<R: BufRead>(reader: R) -> Result<ThreadStateTable> {
    let mut c = Caches::default();
    let mut states = Vec::new();
    let mut last_thread: Option<(u32, u32)> = None;
    // 部分行（如 Blocked）没有 <thread> 标签，需要继承上一行的线程/进程信息。
    let mut last_pid: Option<u32> = None;
    stream_xml(reader, |row| {
        let mut start_ns: Option<f64> = None;
        let mut duration_ns: Option<f64> = None;
        let mut thread: Option<(u32, u32)> = None;
        let mut row_pid: Option<u32> = None;
        let mut state: Option<String> = None;
        let mut core: Option<i32> = None;
        for ch in &row.children {
            match ch.name.as_str() {
                "start-time" => start_ns = resolve_num(ch, &mut c),
                "duration" => duration_ns = resolve_num(ch, &mut c),
                "thread" => thread = resolve_thread(ch, &mut c),
                "process" => {
                    if let Some((pid, _)) = resolve_process(ch, &mut c) {
                        row_pid = Some(pid);
                    }
                }
                "thread-state" => state = resolve_state(ch, &mut c),
                "core" => core = resolve_core(ch, &mut c),
                _ => {}
            }
        }
        if let Some(pid) = row_pid {
            last_pid = Some(pid);
        }
        if let Some(t) = thread {
            last_thread = Some(t);
        }
        let Some((pid, tid)) = thread.or_else(|| {
            last_thread.map(|(lp, tid)| {
                let pid = row_pid.or(last_pid).unwrap_or(lp);
                (pid, tid)
            })
        }) else {
            return Ok(());
        };
        last_thread = Some((pid, tid));
        let (Some(start_ns), Some(duration_ns)) = (start_ns, duration_ns) else {
            return Ok(());
        };
        if duration_ns <= 0.0 {
            return Ok(());
        }
        let state = state.unwrap_or_else(|| "Unknown".into());
        states.push(RawState {
            pid,
            tid,
            start_ms: start_ns / 1_000_000.0,
            duration_ms: duration_ns / 1_000_000.0,
            state,
            cpu_core: core.unwrap_or(-1),
        });
        Ok(())
    })?;
    Ok(ThreadStateTable {
        states,
        process_names: c.process_names,
        main_tids: c.main_tids,
    })
}

// ---------------------------------------------------------------------------
// signpost（ndjson + os-signpost 表）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignKind {
    Begin,
    End,
    Event,
}

#[derive(Debug, Clone)]
struct RawSignEvent {
    ts_ms: f64,
    pid: u32,
    tid: u32,
    kind: SignKind,
    signpost_name: String,
    message: String,
    signpost_id: u64,
}

#[derive(Debug, Clone)]
struct RawSignpostSpan {
    pid: u32,
    tid: u32,
    span_type: String,
    cookie: Option<i64>,
    category: String,
    name: String,
    start_ms: f64,
    duration_ms: f64,
    /// 指向同一事件流中父 Span 的索引（配对完成前的稳定下标）。
    parent_index: Option<usize>,
}

#[derive(Debug, Clone)]
struct RawSignpostCounter {
    ts_ms: f64,
    pid: u32,
    tid: u32,
    category: String,
    name: String,
    value: f64,
}

#[derive(Default)]
pub struct SignpostData {
    spans: Vec<RawSignpostSpan>,
    counters: Vec<RawSignpostCounter>,
    process_paths: HashMap<u32, String>,
    process_names: HashMap<u32, String>,
    event_count: usize,
    unclosed_closed: usize,
    unmatched_ends: usize,
    counters_emitted: usize,
}

fn parse_message_category_name(message: &str) -> (String, String) {
    let m = message.trim();
    if let Some((cat, name)) = m.split_once(':') {
        let cat = cat.trim();
        let name = name.trim();
        if !name.is_empty() {
            return (
                if cat.is_empty() { "Signpost".into() } else { cat.to_string() },
                name.to_string(),
            );
        }
    }
    ("Signpost".into(), m.to_string())
}

fn parse_counter_message(message: &str) -> Option<(String, String, f64)> {
    let (cat, rest) = message.trim().split_once(':')?;
    let (name, value) = rest.split_once('=')?;
    let value = value.trim().parse::<f64>().ok()?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some((
        if cat.trim().is_empty() { "Signpost".into() } else { cat.trim().to_string() },
        name.to_string(),
        value,
    ))
}

/// 将 signpost 事件按类型/线程栈/异步 id 配对为 Span 与 Counter。
/// 纯函数：不依赖文件系统，便于单元测试。
fn pair_signpost_events(mut events: Vec<RawSignEvent>, duration_ms: f64) -> SignpostData {
    // 按时间稳定排序（保持同一时间戳下的原始顺序）
    events.sort_by(|a, b| a.ts_ms.partial_cmp(&b.ts_ms).unwrap_or(std::cmp::Ordering::Equal));
    let mut data = SignpostData::default();
    let mut sync_stacks: HashMap<(u32, u32), Vec<(usize, String, String)>> = HashMap::new();
    let mut async_open: HashMap<(u32, u64, String), usize> = HashMap::new();
    let mut durations: Vec<Option<f64>> = Vec::new();

    for ev in events {
        let t = ev.ts_ms.clamp(0.0, duration_ms.max(0.0));
        data.event_count += 1;
        match ev.signpost_name.as_str() {
            "Counter" => {
                if let Some((cat, name, value)) = parse_counter_message(&ev.message) {
                    data.counters.push(RawSignpostCounter {
                        ts_ms: t,
                        pid: ev.pid,
                        tid: ev.tid,
                        category: cat,
                        name,
                        value,
                    });
                    data.counters_emitted += 1;
                }
            }
            "Span" => match ev.kind {
                SignKind::Begin => {
                    let (category, name) = parse_message_category_name(&ev.message);
                    let stack = sync_stacks.entry((ev.pid, ev.tid)).or_default();
                    let parent_index = stack.last().map(|(idx, _, _)| *idx);
                    let idx = data.spans.len();
                    data.spans.push(RawSignpostSpan {
                        pid: ev.pid,
                        tid: ev.tid,
                        span_type: "sync".into(),
                        cookie: None,
                        category: category.clone(),
                        name: name.clone(),
                        start_ms: t,
                        duration_ms: 0.0,
                        parent_index,
                    });
                    durations.push(None);
                    stack.push((idx, category, name));
                }
                SignKind::End => {
                    let (category, name) = parse_message_category_name(&ev.message);
                    if let Some(stack) = sync_stacks.get_mut(&(ev.pid, ev.tid)) {
                        if let Some(pos) = stack
                            .iter()
                            .rposition(|(_, c, n)| *c == category && *n == name)
                        {
                            let (idx, _, _) = stack.remove(pos);
                            durations[idx] = Some((t - data.spans[idx].start_ms).max(0.0));
                        } else {
                            data.unmatched_ends += 1;
                        }
                    } else {
                        data.unmatched_ends += 1;
                    }
                }
                SignKind::Event => {}
            },
            "AsyncSpan" => match ev.kind {
                SignKind::Begin => {
                    let (category, name) = parse_message_category_name(&ev.message);
                    let idx = data.spans.len();
                    data.spans.push(RawSignpostSpan {
                        pid: ev.pid,
                        tid: ev.tid,
                        span_type: "async".into(),
                        cookie: Some(ev.signpost_id as i64),
                        category: category.clone(),
                        name: name.clone(),
                        start_ms: t,
                        duration_ms: 0.0,
                        parent_index: None,
                    });
                    durations.push(None);
                    async_open.insert((ev.pid, ev.signpost_id, name), idx);
                }
                SignKind::End => {
                    let (_, name) = parse_message_category_name(&ev.message);
                    if let Some(idx) = async_open.remove(&(ev.pid, ev.signpost_id, name)) {
                        durations[idx] = Some((t - data.spans[idx].start_ms).max(0.0));
                    } else {
                        data.unmatched_ends += 1;
                    }
                }
                SignKind::Event => {}
            },
            _ => {}
        }
    }
    // 未闭合的 begin 截止到 trace 结束
    for (i, span) in data.spans.iter_mut().enumerate() {
        match durations[i] {
            Some(d) => span.duration_ms = d,
            None => {
                span.duration_ms = (duration_ms - span.start_ms).max(0.0);
                data.unclosed_closed += 1;
            }
        }
    }
    data
}

fn parse_signpost_timestamp_ms(s: &str) -> Option<f64> {
    let dt = chrono::DateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S%.f%z")
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(s.trim()))
        .ok()?;
    Some(dt.timestamp() as f64 * 1000.0 + dt.timestamp_subsec_nanos() as f64 / 1e6)
}

/// 解析 `log stream --style ndjson --signpost` 的 JSON 行；trace_start_ms 为 trace 开始时刻（epoch ms）。
/// 纯函数，便于单元测试。
pub fn parse_signposts_ndjson(
    content: &str,
    trace_start_ms: f64,
    duration_ms: f64,
) -> (SignpostData, Vec<String>) {
    let mut warnings = Vec::new();
    let mut events = Vec::new();
    let mut process_paths: HashMap<u32, String> = HashMap::new();
    let mut bad_lines = 0usize;
    let mut skipped_out_of_range = 0usize;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            bad_lines += 1;
            continue;
        };
        if v.get("eventType").and_then(|x| x.as_str()) != Some("signpostEvent") {
            continue;
        }
        if let Some(cat) = v.get("category").and_then(|x| x.as_str()) {
            if cat != "PointsOfInterest" {
                continue;
            }
        }
        let Some(pid) = v.get("processID").and_then(|x| x.as_u64()).map(|x| x as u32) else {
            continue;
        };
        let Some(tid) = v.get("threadID").and_then(|x| x.as_u64()).map(|x| x as u32) else {
            continue;
        };
        if let Some(path) = v.get("processImagePath").and_then(|x| x.as_str()) {
            if let Some(name) = Path::new(path).file_name().and_then(|s| s.to_str()) {
                process_paths.insert(pid, name.to_string());
            }
        }
        let Some(ts_str) = v.get("timestamp").and_then(|x| x.as_str()) else {
            continue;
        };
        let Some(log_epoch_ms) = parse_signpost_timestamp_ms(ts_str) else {
            bad_lines += 1;
            continue;
        };
        let mut ts_ms = log_epoch_ms - trace_start_ms;
        if ts_ms < -1000.0 || ts_ms > duration_ms + 1000.0 {
            skipped_out_of_range += 1;
            continue;
        }
        ts_ms = ts_ms.clamp(0.0, duration_ms.max(0.0));
        let kind = match v.get("signpostType").and_then(|x| x.as_str()) {
            Some("begin") => SignKind::Begin,
            Some("end") => SignKind::End,
            Some("event") => SignKind::Event,
            _ => continue,
        };
        let signpost_name = v
            .get("signpostName")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if signpost_name.is_empty() {
            continue;
        }
        let message = v
            .get("eventMessage")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let signpost_id = v
            .get("signpostID")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        events.push(RawSignEvent {
            ts_ms,
            pid,
            tid,
            kind,
            signpost_name,
            message,
            signpost_id,
        });
    }
    if bad_lines > 0 {
        warnings.push(format!("signpost 日志中有 {bad_lines} 行无法解析（非 JSON 或缺字段），已忽略。"));
    }
    if skipped_out_of_range > 0 {
        warnings.push(format!(
            "signpost 日志中有 {skipped_out_of_range} 条事件时间不在 trace 时间范围内，已忽略。"
        ));
    }
    let mut data = pair_signpost_events(events, duration_ms);
    data.process_paths = process_paths;
    (data, warnings)
}

/// 单元格文本并按 XML id/ref 缓存：os-signpost 表会大量复用前一行定义的值（ref="N"），
/// 只读当前节点的文本会拿到空串，导致事件被丢弃。
fn resolve_cached_text(node: &Node, cache: &mut HashMap<u64, String>) -> String {
    if let Some(id) = node.ref_id() {
        if let Some(v) = cache.get(&id) {
            return v.clone();
        }
    }
    let v = value_text(node);
    if let Some(id) = node.id() {
        cache.insert(id, v.clone());
    }
    v
}

fn collect_all_text(node: &Node, out: &mut String) {
    let t = node.text.trim();
    if !t.is_empty() {
        out.push_str(t);
    }
    for ch in &node.children {
        collect_all_text(ch, out);
    }
}

/// os-log-metadata 是渲染后的消息（可能由多个 `<string>` / `<narrative-text>` 子节点拼接而成）。
fn resolve_cached_metadata(node: &Node, cache: &mut HashMap<u64, String>) -> String {
    if let Some(id) = node.ref_id() {
        if let Some(v) = cache.get(&id) {
            return v.clone();
        }
    }
    let mut joined = String::new();
    collect_all_text(node, &mut joined);
    let mut v = joined.trim().to_string();
    if v.is_empty() {
        v = node.attr("fmt").map(|s| s.trim().to_string()).unwrap_or_default();
    }
    if let Some(id) = node.id() {
        cache.insert(id, v.clone());
    }
    v
}

/// 尝试解析 trace 内 os-signpost 表（健康的统一日志系统上可能存在数据；本机统一日志损坏时为空）。
fn parse_os_signpost_reader<R: BufRead>(reader: R, duration_ms: f64) -> Result<SignpostData> {
    let mut c = Caches::default();
    let mut events = Vec::new();
    // 实测 xctrace 导出的 os-signpost 列名为 event-type / signpost-name /
    // os-signpost-identifier / os-log-metadata，且大量列用 ref="N" 复用首行的值。
    let mut event_type_cache: HashMap<u64, String> = HashMap::new();
    let mut identifier_cache: HashMap<u64, String> = HashMap::new();
    let mut name_cache: HashMap<u64, String> = HashMap::new();
    let mut format_cache: HashMap<u64, String> = HashMap::new();
    let mut message_cache: HashMap<u64, String> = HashMap::new();
    let mut metadata_cache: HashMap<u64, String> = HashMap::new();
    let mut category_cache: HashMap<u64, String> = HashMap::new();
    stream_xml(reader, |row| {
        let mut time_ns: Option<f64> = None;
        let mut thread: Option<(u32, u32)> = None;
        let mut event_type = String::new();
        let mut identifier = 0u64;
        let mut name = String::new();
        let mut message = String::new();
        let mut format_string = String::new();
        let mut category = String::new();
        for ch in &row.children {
            match ch.name.as_str() {
                "time" | "event-time" => time_ns = resolve_num(ch, &mut c),
                "thread" => thread = resolve_thread(ch, &mut c),
                "process" => {
                    let _ = resolve_process(ch, &mut c);
                }
                "event-type" => event_type = resolve_cached_text(ch, &mut event_type_cache),
                "identifier" | "os-signpost-identifier" => {
                    let text = resolve_cached_text(ch, &mut identifier_cache);
                    identifier = parse_hex_or_dec(&text).unwrap_or(0);
                }
                "name" | "signpost-name" => name = resolve_cached_text(ch, &mut name_cache),
                "format-string" => format_string = resolve_cached_text(ch, &mut format_cache),
                "message" => message = resolve_cached_text(ch, &mut message_cache),
                "os-log-metadata" => message = resolve_cached_metadata(ch, &mut metadata_cache),
                "category" => category = resolve_cached_text(ch, &mut category_cache),
                _ => {}
            }
        }
        if !category.is_empty() && category != "PointsOfInterest" {
            return Ok(());
        }
        let Some((pid, tid)) = thread else {
            return Ok(());
        };
        let Some(time_ns) = time_ns else { return Ok(()) };
        let lower = event_type.to_lowercase();
        let kind = if lower.contains("begin") {
            SignKind::Begin
        } else if lower.contains("end") {
            SignKind::End
        } else if lower.contains("event") {
            SignKind::Event
        } else {
            return Ok(());
        };
        if name.is_empty() {
            name = format_string.clone();
        }
        let msg = if !message.trim().is_empty() {
            message
        } else if !format_string.is_empty() && !format_string.contains("%{") {
            format_string
        } else {
            String::new()
        };
        if msg.is_empty() {
            return Ok(());
        }
        events.push(RawSignEvent {
            ts_ms: time_ns / 1_000_000.0,
            pid,
            tid,
            kind,
            signpost_name: name,
            message: msg,
            signpost_id: identifier,
        });
        Ok(())
    })?;
    let mut data = pair_signpost_events(events, duration_ms);
    data.process_names = c.process_names;
    Ok(data)
}

// ---------------------------------------------------------------------------
// 符号化（atos）
// ---------------------------------------------------------------------------

fn is_hex_frame_name(name: &str) -> bool {
    let t = name.trim();
    if t.is_empty() {
        return true;
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())
    } else {
        false
    }
}

fn frame_needs_symbolization(f: &FrameDef) -> bool {
    is_hex_frame_name(&f.name) || f.name.trim().is_empty()
}

fn clean_atos_symbol(line: &str) -> Option<String> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    // 无法符号化时 atos 输出 `0xADDR (in module) + N`
    if t.starts_with("0x") && t.contains("(in ") {
        return None;
    }
    if t.contains("??") || t.contains("not found") {
        return None;
    }
    let symbol = match t.find(" (in ") {
        Some(idx) => t[..idx].trim(),
        None => t,
    };
    if symbol.is_empty() {
        None
    } else {
        Some(symbol.to_string())
    }
}

fn run_atos_batch(path: &str, arch: &str, load_addr: u64, addrs: &[u64]) -> Vec<Option<String>> {
    let mut results = vec![None; addrs.len()];
    for (chunk_idx, chunk) in addrs.chunks(80).enumerate() {
        let out_path = unique_temp(&format!("atos{chunk_idx}"));
        let _ = std::fs::remove_file(&out_path);
        let Ok(out_file) = StdFile::create(&out_path) else {
            continue;
        };
        let mut cmd = Command::new(ATOS);
        cmd.arg("atos")
            .arg("-arch")
            .arg(arch)
            .arg("-o")
            .arg(path)
            .arg("-l")
            .arg(format!("0x{load_addr:x}"));
        for a in chunk {
            cmd.arg(format!("0x{a:x}"));
        }
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::from(out_file));
        cmd.stderr(Stdio::null());
        let Ok(mut child) = cmd.spawn() else {
            let _ = std::fs::remove_file(&out_path);
            continue;
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {}
                Err(_) => break,
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let text = std::fs::read_to_string(&out_path).unwrap_or_default();
        let _ = std::fs::remove_file(&out_path);
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() == chunk.len() {
            for (i, line) in lines.iter().enumerate() {
                results[chunk_idx * 80 + i] = clean_atos_symbol(line);
            }
        }
    }
    results
}

fn format_hex_addr(addr: Option<u64>) -> String {
    match addr {
        Some(a) => format!("0x{a:X}"),
        None => String::new(),
    }
}

/// 构建 SymbolFrame：已经带符号名的帧直接使用；十六进制帧使用 atos 结果或回退 模块+偏移。
fn build_symbol_frame(
    f: &FrameDef,
    key: usize,
    atos_results: &HashMap<usize, String>,
) -> SymbolFrame {
    let module = f
        .binary
        .as_ref()
        .map(|b| b.name.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let address = format_hex_addr(f.addr);
    if !frame_needs_symbolization(f) {
        return SymbolFrame {
            module,
            symbol: f.name.clone(),
            address,
        };
    }
    if let Some(sym) = atos_results.get(&key) {
        return SymbolFrame {
            module,
            symbol: sym.clone(),
            address,
        };
    }
    let symbol = match (f.addr, f.binary.as_ref().and_then(|b| b.load_addr)) {
        (Some(addr), Some(load)) => {
            let offset = addr.saturating_sub(load);
            if module == "unknown" {
                format!("0x{offset:X}")
            } else {
                format!("{module}+0x{offset:X}")
            }
        }
        _ => {
            if f.name.trim().is_empty() {
                format!("0x0")
            } else {
                f.name.clone()
            }
        }
    };
    SymbolFrame {
        module,
        symbol,
        address,
    }
}

// ---------------------------------------------------------------------------
// 主流程
// ---------------------------------------------------------------------------

fn is_shell_name(name: &str) -> bool {
    matches!(
        name.trim(),
        "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" | "csh" | "tcsh" | "login"
    )
}

fn merge_process_name(map: &mut HashMap<u32, String>, pid: u32, name: String, authoritative: bool) {
    let name = name.trim().to_string();
    if name.is_empty() {
        return;
    }
    match map.get(&pid) {
        None => {
            map.insert(pid, name);
        }
        Some(existing) => {
            if is_shell_name(existing) && !is_shell_name(&name) {
                map.insert(pid, name);
            } else if authoritative && !is_shell_name(&name) && existing != &name {
                map.insert(pid, name);
            }
        }
    }
}

fn normalize_platform(raw: &str) -> String {
    let l = raw.trim().to_lowercase();
    if l.is_empty() {
        return "macos".into();
    }
    if l == "macos" || l == "mac os x" || l == "os x" {
        "macos".into()
    } else if l == "ios" || l.starts_with("ios ") || l.starts_with("ios-") {
        "ios".into()
    } else {
        l
    }
}

fn resolve_signpost_log_path(
    trace: &Path,
    opts: &ParseOptions,
    sidecar: Option<&Sidecar>,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = opts.signpost_log.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(p);
        candidates.push(if p.is_absolute() {
            p
        } else {
            trace.parent().map(|d| d.join(&p)).unwrap_or(p)
        });
    }
    if let Some(p) = sidecar
        .and_then(|s| s.signpost_log.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(p);
        candidates.push(if p.is_absolute() {
            p
        } else {
            trace.parent().map(|d| d.join(&p)).unwrap_or(p)
        });
    }
    candidates.push(trace.with_extension("signposts.ndjson"));
    // 其它同类 sibling：<stem>*.signposts.ndjson
    if let (Some(dir), Some(stem)) = (trace.parent(), trace.file_stem().and_then(|s| s.to_str())) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            let prefix = format!("{stem}.");
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(&prefix) && name.ends_with(".signposts.ndjson") {
                    candidates.push(entry.path());
                }
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub fn parse_trace<F: FnMut(&str, f64, &str)>(
    source: &Path,
    opts: &ParseOptions,
    mut progress: F,
) -> Result<ParsedTrace> {
    if !source.exists() {
        bail!("找不到 .trace 录制包：{}", source.display());
    }
    if !source.is_dir() {
        bail!(
            "不是有效的 Apple .trace 录制包（应为目录）：{}",
            source.display()
        );
    }
    if !source.join("Trace1.run").is_dir() {
        bail!(
            "不是有效的 Apple .trace 录制包（缺少 Trace1.run）：{}",
            source.display()
        );
    }

    progress("parsing", 0.02, "读取 trace 目录 (ToC)...");
    let toc_xml = export_toc_xml(source)?;
    let toc_root = parse_dom_str(&toc_xml)?;
    let toc = parse_toc_dom(&toc_root)?;
    let sidecar = read_sidecar(source);

    // 1) time-profile 采样表
    let mut samples: Vec<RawSample> = Vec::new();
    let mut process_names: HashMap<u32, String> = HashMap::new();
    let mut main_tids: HashSet<(u32, u32)> = HashSet::new();
    let has_time_profile = toc.schemas.contains("time-profile");
    if has_time_profile {
        progress("parsing", 0.08, "导出 time-profile 采样表...");
        let tmp = export_table_xpath(source, "time-profile", None)?
            .ok_or_else(|| anyhow!("xctrace 未导出 time-profile 表"))?;
        let file = StdFile::open(&tmp).with_context(|| format!("打开临时导出文件失败: {}", tmp.display()))?;
        let result = parse_time_profile_reader(BufReader::new(file));
        let _ = std::fs::remove_file(&tmp);
        let table = result?;
        samples = table.samples;
        process_names = table.process_names;
        main_tids = table.main_tids;
    }

    // 2) thread-state 线程状态表
    let mut states: Vec<RawState> = Vec::new();
    if toc.schemas.contains("thread-state") {
        progress("parsing", 0.30, "导出 thread-state 线程状态表...");
        let tmp = export_table_xpath(source, "thread-state", None)?
            .ok_or_else(|| anyhow!("xctrace 未导出 thread-state 表"))?;
        let file = StdFile::open(&tmp).with_context(|| format!("打开临时导出文件失败: {}", tmp.display()))?;
        let result = parse_thread_state_reader(BufReader::new(file));
        let _ = std::fs::remove_file(&tmp);
        let table = result?;
        states = table.states;
        for (pid, name) in table.process_names {
            merge_process_name(&mut process_names, pid, name, false);
        }
        main_tids.extend(table.main_tids);
    }

    if samples.is_empty() && states.is_empty() && !has_time_profile {
        bail!("该 .trace 中未找到 time-profile 或 thread-state 表：请使用 Time Profiler 模板（含 Points of Interest / Thread State Trace）录制。");
    }

    // 推算 duration
    let mut duration_ms = toc.duration_ms;
    if duration_ms <= 0.0 {
        if let (Some(s), Some(e)) = (toc.start_epoch_ms, toc.end_epoch_ms) {
            duration_ms = (e - s).max(0.0);
        }
    }
    if duration_ms <= 0.0 {
        let max_ts = samples
            .iter()
            .map(|s| s.ts_ms)
            .chain(states.iter().map(|s| s.start_ms + s.duration_ms))
            .fold(0.0, f64::max);
        duration_ms = if max_ts > 0.0 { max_ts } else { 1.0 };
    }
    duration_ms = duration_ms.max(1.0);

    // 3) signpost 日志 / os-signpost 表
    progress("parsing", 0.48, "读取 Points of Interest signpost 日志...");
    let mut signpost = SignpostData::default();
    let mut signpost_source: Option<String> = None;
    let mut extra_warnings: Vec<String> = Vec::new();
    let trace_start_ms = toc.start_epoch_ms.unwrap_or(0.0);
    if let Some(log_path) = resolve_signpost_log_path(source, opts, sidecar.as_ref()) {
        match std::fs::read_to_string(&log_path) {
            Ok(content) => {
                let (data, warnings) = parse_signposts_ndjson(&content, trace_start_ms, duration_ms);
                signpost = data;
                extra_warnings.extend(warnings);
                signpost_source = Some(format!("file:{}", log_path.display()));
            }
            Err(e) => {
                extra_warnings.push(format!("读取 signpost 日志 {} 失败：{e}", log_path.display()));
            }
        }
    }
    if signpost_source.is_none() && toc.schemas.contains("os-signpost") {
        let category = toc
            .signpost_category
            .as_deref()
            .filter(|s| !s.is_empty());
        match export_table_xpath(source, "os-signpost", category) {
            Ok(Some(tmp)) => {
                let file = StdFile::open(&tmp).ok();
                if let Some(file) = file {
                    match parse_os_signpost_reader(BufReader::new(file), duration_ms) {
                        Ok(data) => {
                            if !data.spans.is_empty() || !data.counters.is_empty() || data.event_count > 0 {
                                signpost = data;
                                signpost_source = Some("trace:os-signpost".into());
                            }
                        }
                        Err(e) => {
                            extra_warnings.push(format!("解析 trace 内 os-signpost 表失败：{e}"));
                        }
                    }
                }
                let _ = std::fs::remove_file(&tmp);
            }
            Ok(None) => {}
            Err(e) => {
                // 表可能为空/不支持：忽略，后续按无 signpost 数据处理
                let msg = e.to_string();
                if !msg.contains("empty") {
                    // 不把 xctrace 的详细错误作为致命错误，只记录警告
                    extra_warnings.push(format!("导出 os-signpost 表失败：{}", msg.lines().next().unwrap_or("")));
                }
            }
        }
    }

    // 4) 合并进程名（ToC / time-profile / thread-state / signpost 镜像路径 / sidecar）
    for (pid, name, _path) in &toc.processes {
        merge_process_name(&mut process_names, *pid, name.clone(), false);
    }
    if let Some(tp) = &toc.target_process {
        merge_process_name(&mut process_names, tp.pid, tp.name.clone(), false);
    }
    for (pid, name) in &signpost.process_paths {
        merge_process_name(&mut process_names, *pid, name.clone(), true);
    }
    for (pid, name) in &signpost.process_names {
        merge_process_name(&mut process_names, *pid, name.clone(), false);
    }

    // 目标 pid 优先级：显式 opts > sidecar > 非 all-processes 的 ToC 目标进程
    let target_pid = opts
        .target_pid
        .or_else(|| sidecar.as_ref().and_then(|s| s.target_pid))
        .or_else(|| {
            if !toc.all_processes {
                toc.target_process.as_ref().map(|p| p.pid)
            } else {
                None
            }
        });
    if let (Some(pid), Some(sidecar)) = (target_pid, sidecar.as_ref()) {
        if let Some(name) = sidecar.target_process_name.as_deref() {
            merge_process_name(&mut process_names, pid, name.to_string(), true);
        }
        if let Some(name) = sidecar.target_name.as_deref() {
            merge_process_name(&mut process_names, pid, name.to_string(), false);
        }
    }

    // 进程名正则过滤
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
    let matched_pids: Option<HashSet<u32>> = if filter_regexes.is_empty() {
        None
    } else {
        Some(
            process_names
                .iter()
                .filter(|(_, name)| filter_regexes.iter().any(|r| r.is_match(name)))
                .map(|(pid, _)| *pid)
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

    // 5) 过滤（保留 Span 的原始下标，过滤后重新映射 parent_id）
    samples.retain(|s| keep_pid(s.pid));
    states.retain(|s| keep_pid(s.pid));
    let kept_span_indices: Vec<usize> = signpost
        .spans
        .iter()
        .enumerate()
        .filter(|(_, s)| keep_pid(s.pid))
        .map(|(i, _)| i)
        .collect();
    let old_to_new: HashMap<usize, i64> = kept_span_indices
        .iter()
        .enumerate()
        .map(|(new_i, old_i)| (*old_i, new_i as i64 + 1))
        .collect();
    let mut kept_spans: Vec<RawSignpostSpan> = Vec::with_capacity(kept_span_indices.len());
    for &i in &kept_span_indices {
        let mut sp = signpost.spans[i].clone();
        sp.parent_index = sp.parent_index.and_then(|old| old_to_new.get(&old).copied().map(|id| id as usize - 1));
        kept_spans.push(sp);
    }
    signpost.spans = kept_spans;
    signpost.counters.retain(|c| keep_pid(c.pid));

    // 6) 符号化保留样本中的帧
    progress("symbolizing", 0.55, "正在使用 xcrun atos 符号化调用栈...");
    let mut frame_by_key: HashMap<usize, Rc<FrameDef>> = HashMap::new();
    let mut atos_groups: HashMap<(String, u64, String), Vec<(u64, usize)>> = HashMap::new();
    let mut fallback_frames: HashSet<usize> = HashSet::new();
    {
        let mut seen: HashSet<usize> = HashSet::new();
        for s in &samples {
            let Some(bt) = &s.bt else { continue };
            for f in &bt.frames {
                let key = Rc::as_ptr(f) as usize;
                if !seen.insert(key) {
                    continue;
                }
                if !frame_needs_symbolization(f) {
                    continue;
                }
                frame_by_key.insert(key, f.clone());
                let Some(binary) = f.binary.as_ref() else {
                    fallback_frames.insert(key);
                    continue;
                };
                let (Some(addr), Some(load), true) = (
                    f.addr,
                    binary.load_addr,
                    !binary.path.is_empty() && Path::new(&binary.path).exists(),
                ) else {
                    fallback_frames.insert(key);
                    continue;
                };
                if binary.arch.is_empty() {
                    fallback_frames.insert(key);
                    continue;
                }
                atos_groups
                    .entry((binary.path.clone(), load, binary.arch.clone()))
                    .or_default()
                    .push((addr, key));
            }
        }
    }
    let mut atos_results: HashMap<usize, String> = HashMap::new();
    let total_groups = atos_groups.len().max(1);
    for (gi, ((path, load, arch), items)) in atos_groups.into_iter().enumerate() {
        let mut addrs: Vec<u64> = items.iter().map(|(a, _)| *a).collect();
        addrs.sort_unstable();
        addrs.dedup();
        let resolved = run_atos_batch(&path, &arch, load, &addrs);
        let mut by_addr: HashMap<u64, Option<String>> = HashMap::new();
        for (a, r) in addrs.iter().zip(resolved.into_iter()) {
            by_addr.insert(*a, r);
        }
        for (addr, key) in &items {
            if let Some(Some(sym)) = by_addr.get(addr) {
                atos_results.insert(*key, sym.clone());
            } else {
                fallback_frames.insert(*key);
            }
        }
        if gi % 8 == 0 {
            progress(
                "symbolizing",
                0.55 + 0.35 * (gi as f64 / total_groups as f64),
                &format!("atos 符号化 {}/{} 个二进制...", gi + 1, total_groups),
            );
        }
    }
    // 统一处理回退集合：有 atos 结果的以 atos 为准，其余回退 模块+偏移
    let mut symbol_cache: HashMap<usize, SymbolFrame> = HashMap::new();
    let mut fallback_count = 0usize;
    for s in &samples {
        let Some(bt) = &s.bt else { continue };
        for f in &bt.frames {
            let key = Rc::as_ptr(f) as usize;
            if !frame_needs_symbolization(f) {
                continue;
            }
            if symbol_cache.contains_key(&key) {
                continue;
            }
            if frame_by_key.contains_key(&key) && atos_results.contains_key(&key) {
                symbol_cache.insert(key, build_symbol_frame(f, key, &atos_results));
            } else {
                symbol_cache.insert(key, build_symbol_frame(f, key, &HashMap::new()));
                fallback_count += 1;
            }
        }
    }

    // 7) 调用栈去重与样本构建
    let mut callstacks_map: HashMap<i64, Vec<SymbolFrame>> = HashMap::new();
    let mut bt_stack_ids: HashMap<usize, i64> = HashMap::new();
    let mut parsed_samples: Vec<ParsedSample> = Vec::with_capacity(samples.len());
    for (i, s) in samples.iter().enumerate() {
        let bt_key = s.bt.as_ref().map(|b| Rc::as_ptr(b) as usize);
        let stack_id = if let Some(k) = bt_key {
            if let Some(id) = bt_stack_ids.get(&k) {
                *id
            } else {
                let frames: Vec<SymbolFrame> = match &s.bt {
                    Some(bt) => bt
                        .frames
                        .iter()
                        .map(|f| {
                            let key = Rc::as_ptr(f) as usize;
                            if frame_needs_symbolization(f) {
                                symbol_cache.get(&key).cloned().unwrap_or_else(|| {
                                    build_symbol_frame(f, key, &HashMap::new())
                                })
                            } else {
                                build_symbol_frame(f, key, &HashMap::new())
                            }
                        })
                        .collect(),
                    None => Vec::new(),
                };
                let mut hasher = DefaultHasher::new();
                for f in &frames {
                    f.module.hash(&mut hasher);
                    f.symbol.hash(&mut hasher);
                    f.address.hash(&mut hasher);
                }
                let mut id = hasher.finish() as i64;
                if id == 0 {
                    id = 1;
                }
                callstacks_map.entry(id).or_insert_with(|| frames);
                bt_stack_ids.insert(k, id);
                id
            }
        } else {
            let id = 0i64;
            callstacks_map.entry(id).or_insert_with(Vec::new);
            id
        };
        parsed_samples.push(ParsedSample {
            sample_id: i as i64 + 1,
            ts_ms: s.ts_ms,
            pid: s.pid,
            tid: s.tid,
            cpu_core: s.cpu_core,
            weight: s.weight_ms,
            stack_id,
            stack: Vec::new(),
        });
    }
    let _ = fallback_count;

    progress("finalizing", 0.90, "整理 Span、线程状态与系统指标...");

    // 8) 线程集合
    let mut thread_pairs: Vec<(u32, u32)> = Vec::new();
    {
        let mut set: HashSet<(u32, u32)> = HashSet::new();
        for s in &parsed_samples {
            if set.insert((s.pid, s.tid)) {
                thread_pairs.push((s.pid, s.tid));
            }
        }
        for s in &states {
            if set.insert((s.pid, s.tid)) {
                thread_pairs.push((s.pid, s.tid));
            }
        }
        for s in &signpost.spans {
            if set.insert((s.pid, s.tid)) {
                thread_pairs.push((s.pid, s.tid));
            }
        }
        for c in &signpost.counters {
            if set.insert((c.pid, c.tid)) {
                thread_pairs.push((c.pid, c.tid));
            }
        }
        thread_pairs.sort();
    }

    let process_name_of = |pid: u32| -> String {
        process_names
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| format!("pid-{pid}"))
    };
    let thread_name_map: HashMap<(u32, u32), String> = thread_pairs
        .iter()
        .map(|&(pid, tid)| ((pid, tid), format!("{}!{}", process_name_of(pid), tid)))
        .collect();

    // 主线程：PresentFrame 线程 → fmt 标记的 Main Thread → tid == pid → 每 pid 首个线程
    let mut main_tid_by_pid: HashMap<u32, u32> = HashMap::new();
    for s in &signpost.spans {
        if s.category == "Render" && s.name == "PresentFrame" {
            main_tid_by_pid.entry(s.pid).or_insert(s.tid);
        }
    }
    for &(pid, tid) in &thread_pairs {
        if main_tids.contains(&(pid, tid)) {
            main_tid_by_pid.entry(pid).or_insert(tid);
        }
    }
    for &(pid, tid) in &thread_pairs {
        if !main_tid_by_pid.contains_key(&pid) && tid == pid {
            main_tid_by_pid.insert(pid, tid);
        }
    }
    for &(pid, tid) in &thread_pairs {
        main_tid_by_pid.entry(pid).or_insert(tid);
    }

    // 9) Span 构建与 CPU/Wait 归因
    let has_sched = !states.is_empty();
    let mut spans: Vec<ParsedSpan> = signpost
        .spans
        .iter()
        .enumerate()
        .map(|(i, s)| ParsedSpan {
            span_id: i as i64 + 1,
            parent_id: s.parent_index.map(|p| p as i64 + 1),
            pid: s.pid,
            tid: s.tid,
            span_type: s.span_type.clone(),
            cookie: s.cookie,
            category: s.category.clone(),
            name: s.name.clone(),
            thread_name: thread_name_map
                .get(&(s.pid, s.tid))
                .cloned()
                .unwrap_or_else(|| format!("pid-{}!{}", s.pid, s.tid)),
            start_ms: s.start_ms,
            duration_ms: s.duration_ms,
            cpu_time_ms: None,
            wait_time_ms: None,
        })
        .collect();
    if has_sched {
        let mut by_tid: HashMap<(u32, u32), Vec<(f64, f64, String)>> = HashMap::new();
        for st in &states {
            by_tid
                .entry((st.pid, st.tid))
                .or_default()
                .push((st.start_ms, st.start_ms + st.duration_ms, st.state.clone()));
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
                    if st == "Running" {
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

    let counters: Vec<ParsedCounter> = signpost
        .counters
        .iter()
        .filter(|c| keep_pid(c.pid))
        .map(|c| ParsedCounter {
            ts_ms: c.ts_ms,
            pid: c.pid,
            tid: c.tid,
            category: c.category.clone(),
            name: c.name.clone(),
            value: c.value,
        })
        .collect();

    // 10) FPS / 帧卡顿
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
    for (pid, frames) in &frames_by_pid {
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

    // 11) 系统指标桶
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
    if has_sched {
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
        // 没有 thread-state 时：用采样权重估算 CPU%（1ms 权重 = 1 个采样点 = 1% 单核占用）
        for s in &parsed_samples {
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

    // 12) 线程表
    let mut threads: Vec<ParsedThread> = thread_pairs
        .iter()
        .map(|&(pid, tid)| ParsedThread {
            pid,
            tid,
            process_name: process_name_of(pid),
            thread_name: thread_name_map
                .get(&(pid, tid))
                .cloned()
                .unwrap_or_else(|| format!("{pid}!{tid}")),
            is_main: main_tid_by_pid.get(&pid).copied() == Some(tid),
        })
        .collect();
    threads.sort_by_key(|t| (t.pid, t.tid));

    // 13) 平台 / app_name / meta / notes
    let mut platform = normalize_platform(&toc.device_platform);
    if let Some(s) = sidecar.as_ref() {
        let dev = s.target_device.trim();
        if dev.starts_with("sim:") || dev.starts_with("device:") {
            platform = "ios".into();
        } else if !s.target_platform.trim().is_empty() {
            platform = normalize_platform(&s.target_platform);
        } else if dev == "host" || dev.is_empty() {
            platform = "macos".into();
        }
    }
    let app_name = if let Some(pid) = target_pid {
        process_names
            .get(&pid)
            .cloned()
            .or_else(|| {
                sidecar
                    .as_ref()
                    .and_then(|s| s.target_process_name.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| format!("pid-{pid}"))
    } else {
        // 优先含 PresentFrame 或 signpost 事件最多的 pid，其次样本最多的 pid，再退回 ToC 目标/设备名
        let mut sign_count: HashMap<u32, usize> = HashMap::new();
        for s in &signpost.spans {
            *sign_count.entry(s.pid).or_insert(0) += 1;
        }
        for c in &signpost.counters {
            *sign_count.entry(c.pid).or_insert(0) += 1;
        }
        let present_pid = signpost
            .spans
            .iter()
            .find(|s| s.category == "Render" && s.name == "PresentFrame")
            .map(|s| s.pid);
        let mut sample_count: HashMap<u32, usize> = HashMap::new();
        for s in &parsed_samples {
            *sample_count.entry(s.pid).or_insert(0) += 1;
        }
        let chosen = present_pid
            .or_else(|| {
                sign_count
                    .iter()
                    .max_by_key(|(pid, c)| (**c, std::cmp::Reverse(**pid)))
                    .map(|(p, _)| *p)
            })
            .or_else(|| {
                sample_count
                    .iter()
                    .max_by_key(|(pid, c)| (**c, std::cmp::Reverse(**pid)))
                    .map(|(p, _)| *p)
            });
        match chosen {
            Some(pid) => process_name_of(pid),
            None => toc
                .target_process
                .as_ref()
                .map(|p| p.name.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    if toc.device_name.is_empty() {
                        None
                    } else {
                        Some(toc.device_name.clone())
                    }
                })
                .unwrap_or_else(|| "macOS xctrace Trace".into()),
        }
    };

    let mut cpu_cores = {
        let max_core = parsed_samples
            .iter()
            .map(|s| s.cpu_core)
            .chain(states.iter().map(|s| s.cpu_core))
            .filter(|c| *c >= 0)
            .max()
            .unwrap_or(-1);
        if max_core >= 0 {
            (max_core + 1) as u32
        } else {
            0
        }
    };
    if cpu_cores == 0 {
        cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
    }

    let has_samples = !parsed_samples.is_empty();
    let signpost_has_data = !signpost.spans.is_empty() || !signpost.counters.is_empty();

    let mut meta: HashMap<String, String> = HashMap::new();
    meta.insert("source_tool".into(), "xcrun xctrace".into());
    if !toc.template_name.is_empty() {
        meta.insert("apple_template".into(), toc.template_name.clone());
    }
    if !toc.start_date_raw.is_empty() {
        meta.insert("apple_start_date".into(), toc.start_date_raw.clone());
    }
    if !toc.end_date_raw.is_empty() {
        meta.insert("apple_end_date".into(), toc.end_date_raw.clone());
    }
    if !toc.device_platform.is_empty() {
        meta.insert("device_platform".into(), toc.device_platform.clone());
    }
    if !toc.device_model.is_empty() {
        meta.insert("device_model".into(), toc.device_model.clone());
    }
    if !toc.device_name.is_empty() {
        meta.insert("device_name".into(), toc.device_name.clone());
    }
    if !toc.device_uuid.is_empty() {
        meta.insert("device_uuid".into(), toc.device_uuid.clone());
    }
    if !toc.os_version.is_empty() {
        meta.insert("os_version".into(), toc.os_version.clone());
    }
    if let Some(tp) = &toc.target_process {
        meta.insert("target_process".into(), tp.name.clone());
        meta.insert("toc_target_pid".into(), tp.pid.to_string());
        if !tp.arguments.is_empty() {
            meta.insert("target_arguments".into(), tp.arguments.clone());
        }
    }
    if let Some(pid) = target_pid {
        meta.insert("target_pid".into(), pid.to_string());
    }
    if let Some(s) = &sidecar {
        if !s.target_device.is_empty() {
            meta.insert("target_device".into(), s.target_device.clone());
        }
        if !s.target_platform.is_empty() {
            meta.insert("target_platform".into(), s.target_platform.clone());
        }
        if let Some(name) = &s.target_name {
            if !name.is_empty() {
                meta.insert("target_name".into(), name.clone());
            }
        }
        if let Some(v) = &s.target_os_version {
            if !v.is_empty() {
                meta.insert("target_os_version".into(), v.clone());
            }
        }
    }
    meta.insert(
        "signpost_source".into(),
        signpost_source
            .clone()
            .unwrap_or_else(|| "none".into()),
    );
    meta.insert(
        "thread_state_source".into(),
        if has_sched {
            "xctrace:thread-state".into()
        } else {
            "none".into()
        },
    );

    let mut notes: Vec<String> = Vec::new();
    if has_sched {
        notes.push("数据由 macOS xcrun xctrace 采集（Time Profiler + Points of Interest + Thread State Trace）：线程状态来自 Thread State Trace（按 Running 切片归因 CPU/Wait），不同于 Windows 内核 CSwitch。".into());
        notes.push("线程状态来自 xcrun xctrace Thread State Trace（非内核 CSwitch）：Blocked 状态不包含具体 waitReason，CPU% 按 Running 时长 / 100ms 桶计算。".into());
    } else {
        notes.push("数据由 macOS xcrun xctrace 采集（Time Profiler + Points of Interest）。".into());
        if platform == "ios" {
            notes.push("模拟器/全系统录制未启用 Thread State Trace（--all-processes 与 Thread State Trace 在模拟器运行时会导致 dylib 地址重叠、trace 无法导出）：CPU% 由采样权重估算，无需依赖内核 CSwitch。".into());
        }
    }
    if !has_sched {
        notes.push("未解析到 thread-state 表（Thread State Trace）：cpu_time_ms / wait_time_ms 为空，CPU% 由采样权重估算，无法区分 Running/Runnable/Blocked。".into());
    }
    if !signpost_has_data {
        notes.push("未找到 Apple os-signpost（Points of Interest）数据：本机统一日志不可用或外部 Trace 未附带 .signposts.ndjson；Span/Counter 为空，无法分析业务打点与帧率。录制时需通过 host log stream / simctl spawn log stream 采集 PointsOfInterest signpost 日志（同名 .signposts.ndjson）。".into());
    } else if spans.is_empty() && !counters.is_empty() {
        notes.push("已解析到 Counter 打点但未解析到 Span（PointsOfInterest begin/end）事件。".into());
    }
    for w in &extra_warnings {
        notes.push(w.clone());
    }
    if !filter_patterns.is_empty()
        && threads.is_empty()
        && spans.is_empty()
        && parsed_samples.is_empty()
    {
        notes.push(format!(
            "进程名过滤条件「{}」未匹配到任何进程，请检查正则表达式（不区分大小写，按进程名匹配）。",
            filter_patterns.join("、")
        ));
    }
    if target_pid.is_none() && toc.all_processes && toc.schemas.contains("time-profile") {
        let distinct_pids: HashSet<u32> = parsed_samples.iter().map(|s| s.pid).collect();
        if distinct_pids.len() > 1 {
            notes.push(format!(
                "Trace 为全系统录制且未指定目标进程，当前保留全部 {} 个进程的样本；可在导入时填写进程名过滤或指定 targetPid 聚焦目标应用。",
                distinct_pids.len()
            ));
        }
    }
    if !fallback_frames.is_empty() {
        notes.push(format!(
            "有 {} 个十六进制帧未能符号化（二进制不存在或 atos 失败），已回退为「模块+偏移」显示。",
            fallback_frames.len()
        ));
    }
    if !has_samples {
        notes.push("未解析到 CPU 采样调用栈数据：无法定位未插桩函数热点。".into());
    }

    progress("finalizing", 0.98, "生成标准化 Trace 结构...");
    Ok(ParsedTrace {
        platform,
        app_name,
        cpu_cores,
        duration_ms,
        target_fps,
        has_sched_data: has_sched,
        has_cpu_samples: has_samples,
        source_file: source.to_string_lossy().to_string(),
        meta,
        threads,
        spans,
        counters,
        thread_states: states
            .into_iter()
            .map(|s| ParsedThreadState {
                pid: s.pid,
                tid: s.tid,
                start_ms: s.start_ms,
                duration_ms: s.duration_ms,
                state: s.state,
                wait_reason: String::new(),
                cpu_core: s.cpu_core,
            })
            .collect(),
        samples: parsed_samples,
        callstacks: callstacks_map.into_iter().collect(),
        system_metrics,
        frame_janks,
        notes,
    })
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> f64 {
        parse_signpost_timestamp_ms(s).unwrap()
    }

    #[test]
    fn ndjson_sync_nested_spans_and_counter() {
        let start = ts("2026-12-17 17:41:33.000000+0800");
        let content = r#"
Filtering the log data using "category == "PointsOfInterest""
{"eventType":"signpostEvent","signpostType":"begin","signpostName":"Span","eventMessage":"Render:PresentFrame","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","processImagePath":"/private/tmp/app","timestamp":"2026-12-17 17:41:33.100000+0800"}
{"eventType":"signpostEvent","signpostType":"begin","signpostName":"Span","eventMessage":"Parse:ParseLargeDocument","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","processImagePath":"/private/tmp/app","timestamp":"2026-12-17 17:41:33.110000+0800"}
{"eventType":"signpostEvent","signpostType":"end","signpostName":"Span","eventMessage":"Parse:ParseLargeDocument","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","processImagePath":"/private/tmp/app","timestamp":"2026-12-17 17:41:33.140000+0800"}
{"eventType":"signpostEvent","signpostType":"event","signpostName":"Counter","eventMessage":"GPU:FrameGpuTimeUs=12345","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","processImagePath":"/private/tmp/app","timestamp":"2026-12-17 17:41:33.150000+0800"}
{"eventType":"signpostEvent","signpostType":"end","signpostName":"Span","eventMessage":"Render:PresentFrame","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","processImagePath":"/private/tmp/app","timestamp":"2026-12-17 17:41:33.160000+0800"}
{"eventType":"logMessage","category":"PointsOfInterest","timestamp":"2026-12-17 17:41:33.170000+0800"}
"#;
        let (data, warnings) = parse_signposts_ndjson(content, start, 1000.0);
        assert!(warnings.is_empty(), "warnings={warnings:?}");
        assert_eq!(data.spans.len(), 2);
        assert_eq!(data.counters.len(), 1);
        let outer = &data.spans[0];
        assert_eq!(outer.category, "Render");
        assert_eq!(outer.name, "PresentFrame");
        assert!((outer.start_ms - 100.0).abs() < 0.01);
        assert!((outer.duration_ms - 60.0).abs() < 0.01);
        assert!(outer.parent_index.is_none());
        let inner = &data.spans[1];
        assert_eq!(inner.name, "ParseLargeDocument");
        assert_eq!(inner.parent_index, Some(0));
        assert!((inner.duration_ms - 30.0).abs() < 0.01);
        let counter = &data.counters[0];
        assert_eq!((counter.category.as_str(), counter.name.as_str()), ("GPU", "FrameGpuTimeUs"));
        assert!((counter.value - 12345.0).abs() < 0.01);
        assert_eq!(data.process_paths.get(&100).map(String::as_str), Some("app"));
    }

    #[test]
    fn ndjson_async_span_unclosed_and_time_alignment() {
        let start = ts("2026-12-17 17:41:33.000000+0800");
        let content = r#"
{"eventType":"signpostEvent","signpostType":"begin","signpostName":"AsyncSpan","eventMessage":"Async:DecodeImage","signpostID":42,"processID":100,"threadID":201,"category":"PointsOfInterest","timestamp":"2026-12-17 17:41:33.200000+0800"}
{"eventType":"signpostEvent","signpostType":"end","signpostName":"AsyncSpan","eventMessage":"Async:DecodeImage","signpostID":42,"processID":100,"threadID":202,"category":"PointsOfInterest","timestamp":"2026-12-17 17:41:33.250000+0800"}
{"eventType":"signpostEvent","signpostType":"begin","signpostName":"Span","eventMessage":"IO:SleepBlocked","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","timestamp":"2026-12-17 17:41:33.400000+0800"}
{"eventType":"signpostEvent","signpostType":"end","signpostName":"Span","eventMessage":"Other:Noop","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","timestamp":"2026-12-17 17:41:33.450000+0800"}
{"eventType":"signpostEvent","signpostType":"begin","signpostName":"Span","eventMessage":"Other:Stray","signpostID":17216892719917625070,"processID":100,"threadID":200,"category":"PointsOfInterest","timestamp":"2026-12-17 17:41:31.000000+0800"}
"#;
        let (data, warnings) = parse_signposts_ndjson(content, start, 500.0);
        // Stray begin 在 trace 开始 2 秒之前（超出 1s 容忍范围），被时间范围过滤
        let spans: Vec<_> = data.spans.iter().filter(|s| s.name != "Stray").collect();
        assert_eq!(spans.len(), 2);
        assert!(warnings.iter().any(|w| w.contains("时间不在 trace 时间范围内")), "warnings={warnings:?}");
        let async_span = spans.iter().find(|s| s.name == "DecodeImage").unwrap();
        assert_eq!(async_span.span_type, "async");
        assert_eq!(async_span.cookie, Some(42));
        assert!((async_span.duration_ms - 50.0).abs() < 0.01);
        let unclosed = spans.iter().find(|s| s.name == "SleepBlocked").unwrap();
        assert_eq!(data.unmatched_ends, 1);
        assert_eq!(data.unclosed_closed, 1);
        // 开始于 400ms，未闭合，截止到 duration 500ms
        assert!((unclosed.duration_ms - 100.0).abs() < 0.01);
    }

    #[test]
    fn time_profile_xml_id_ref_reuse() {
        let xml = r#"<?xml version="1.0"?>
<trace-query-result>
<node xpath="x"><schema name="time-profile"/><row>
  <sample-time id="1" fmt="00:00.001.000">1000000</sample-time>
  <thread id="2" fmt="Main Thread (0x1c) (MyApp, pid: 123)"><tid id="3" fmt="0x1c">28</tid>
    <process id="4" fmt="MyApp (123)"><pid id="5" fmt="123">123</pid></process>
  </thread>
  <process ref="4"/><core id="6" fmt="CPU 2 (P Core)">2</core>
  <thread-state id="7" fmt="Running">Running</thread-state>
  <weight id="8" fmt="1.00 ms">1000000</weight>
  <tagged-backtrace id="9" fmt="0x1000">
    <backtrace id="10">
      <frame id="11" name="0x100001234" addr="0x100001234"><binary id="12" name="MyApp" UUID="U" arch="arm64" load-addr="0x100000000" path="/tmp/MyApp"/></frame>
      <frame id="13" name="main" addr="0x100002000"><binary ref="12"/></frame>
    </backtrace>
  </tagged-backtrace>
</row>
<row>
  <sample-time id="14" fmt="00:00.002.000">2000000</sample-time>
  <thread ref="2"/><process ref="4"/><core ref="6"/><thread-state ref="7"/><weight ref="8"/>
  <tagged-backtrace ref="9"/>
</row>
<row>
  <sample-time id="15" fmt="00:00.003.000">3000000</sample-time>
  <thread id="16" fmt="Worker (0x1d) (MyApp, pid: 123)"><tid id="17">29</tid><process id="18" fmt="MyApp (123)"><pid id="19">123</pid></process></thread>
  <process ref="18"/><core id="20">3</core>
  <weight id="21">2000000</weight>
  <tagged-backtrace id="22"><backtrace id="23">
    <frame id="24" name="worker_fn" addr="0x100003000"><binary ref="12"/></frame>
    <frame ref="13"/>
  </backtrace></tagged-backtrace>
</row>
</node></trace-query-result>"#;
        let table = parse_time_profile_reader(BufReader::new(xml.as_bytes())).unwrap();
        assert_eq!(table.samples.len(), 3);
        // 复用 thread/process/backtrace ref
        let s0 = &table.samples[0];
        assert_eq!((s0.pid, s0.tid), (123, 28));
        assert_eq!(s0.cpu_core, 2);
        assert!((s0.weight_ms - 1.0).abs() < 1e-6);
        assert!((s0.ts_ms - 1.0).abs() < 1e-6);
        let bt0 = s0.bt.as_ref().unwrap();
        assert_eq!(bt0.frames.len(), 2);
        assert_eq!(bt0.frames[0].binary.as_ref().unwrap().name, "MyApp");
        assert_eq!(bt0.frames[0].binary.as_ref().unwrap().load_addr, Some(0x100000000));
        assert_eq!(bt0.frames[1].name, "main");
        assert_eq!(bt0.frames[1].binary.as_ref().unwrap().name, "MyApp");
        assert_eq!(bt0.frames[1].addr, Some(0x100002000));

        let s1 = &table.samples[1];
        assert_eq!((s1.pid, s1.tid), (123, 28));
        assert_eq!(s1.cpu_core, 2);
        assert_eq!(s1.bt.as_ref().unwrap().frames.len(), 2);
        // 跨行共享同一个 backtrace Rc
        assert!(Rc::ptr_eq(s0.bt.as_ref().unwrap(), s1.bt.as_ref().unwrap()));

        let s2 = &table.samples[2];
        assert_eq!((s2.pid, s2.tid), (123, 29));
        assert_eq!(s2.cpu_core, 3);
        assert!((s2.weight_ms - 2.0).abs() < 1e-6);
        let bt2 = s2.bt.as_ref().unwrap();
        assert_eq!(bt2.frames.len(), 2);
        assert_eq!(bt2.frames[0].name, "worker_fn");
        assert_eq!(bt2.frames[1].name, "main");
        assert_eq!(table.process_names.get(&123).map(String::as_str), Some("MyApp"));
        assert!(table.main_tids.contains(&(123, 28)));
    }

    #[test]
    fn thread_state_inherits_missing_thread() {
        let xml = r#"<?xml version="1.0"?>
<trace-query-result><node xpath="x"><row>
  <start-time id="1" fmt="00:00.000.000">0</start-time>
  <thread id="2" fmt="Main Thread (0x1c) (MyApp, pid: 123)"><tid id="3">28</tid><process id="4"><pid id="5">123</pid></process></thread>
  <thread-state id="6" fmt="Running">Running</thread-state>
  <duration id="7" fmt="2.00 ms">2000000</duration>
  <process ref="4"/><core id="8">1</core>
</row>
<row>
  <start-time id="9" fmt="00:00.002.000">2000000</start-time>
  <thread-state id="10" fmt="Blocked">Blocked</thread-state>
  <duration id="11" fmt="3.00 ms">3000000</duration>
  <process ref="4"/><core ref="8"/><sentinel/><sentinel/>
</row>
<row>
  <start-time ref="9"/><thread ref="2"/><thread-state ref="6"/><duration id="12">1000000</duration>
  <process ref="4"/><core ref="8"/>
</row>
</node></trace-query-result>"#;
        let table = parse_thread_state_reader(BufReader::new(xml.as_bytes())).unwrap();
        assert_eq!(table.states.len(), 3);
        assert_eq!((table.states[0].pid, table.states[0].tid), (123, 28));
        assert_eq!(table.states[0].state, "Running");
        assert!((table.states[0].duration_ms - 2.0).abs() < 1e-6);
        // 第二行缺少 <thread>，继承上一行
        assert_eq!((table.states[1].pid, table.states[1].tid), (123, 28));
        assert_eq!(table.states[1].state, "Blocked");
        assert!((table.states[1].start_ms - 2.0).abs() < 1e-6);
        assert!((table.states[1].duration_ms - 3.0).abs() < 1e-6);
        // 第三行复用 start-time ref 与 thread-state ref
        assert_eq!(table.states[2].state, "Running");
        assert!((table.states[2].start_ms - 2.0).abs() < 1e-6);
        assert!((table.states[2].duration_ms - 1.0).abs() < 1e-6);
    }

    #[test]
    fn toc_parse_and_platform_normalization() {
        let xml = r#"<?xml version="1.0"?>
<trace-toc><run number="1"><info>
  <target>
    <device platform="macOS" model="Mac mini" name="TestMac" os-version="26.5.2" uuid="ABC"/>
    <process type="launched" name="sh" pid="4321" arguments="-c /tmp/app"/>
  </target>
  <summary>
    <start-date>2026-12-17T18:53:21.622+08:00</start-date>
    <end-date>2026-12-17T18:53:28.113+08:00</end-date>
    <duration>6.490820</duration>
    <template-name>Time Profiler</template-name>
  </summary>
</info>
<processes><process name="sh" pid="4321" path="/bin/sh"/><process name="kernel" pid="0" path="/kernel"/></processes>
<data>
  <table schema="time-profile"/>
  <table schema="thread-state"/>
  <table schema="os-signpost" category="PointsOfInterest"/>
</data></run></trace-toc>"#;
        let root = parse_dom_str(xml).unwrap();
        let toc = parse_toc_dom(&root).unwrap();
        assert_eq!(toc.device_platform, "macOS");
        assert_eq!(toc.target_process.as_ref().unwrap().pid, 4321);
        assert!(toc.start_epoch_ms.is_some());
        assert!((toc.duration_ms - 6490.82).abs() < 0.1);
        assert_eq!(toc.template_name, "Time Profiler");
        assert_eq!(toc.processes.len(), 2);
        assert!(toc.schemas.contains("time-profile"));
        assert_eq!(toc.signpost_category.as_deref(), Some("PointsOfInterest"));
        assert_eq!(normalize_platform("macOS"), "macos");
        assert_eq!(normalize_platform("iOS"), "ios");
    }

    #[test]
    fn os_signpost_table_supports_ref_and_rendered_metadata() {
        // 取自真机 xctrace 导出：列名是 signpost-name / os-signpost-identifier /
        // os-log-metadata，且后续行用 ref="N" 复用首行的值。
        let xml = r#"<?xml version="1.0"?>
<trace-query-result><node>
<row>
  <event-time id="1">1000000000</event-time>
  <thread id="2" fmt="Main Thread (0x109e22) (iosApp, pid: 1962)"><tid id="3">1089058</tid><process id="4" fmt="iosApp (1962)"><pid id="5">1962</pid></process></thread>
  <process ref="4"/>
  <event-type id="7" fmt="Begin">Begin</event-type>
  <os-signpost-identifier id="9" fmt="0x3e9">1001</os-signpost-identifier>
  <signpost-name id="10" fmt="AsyncSpan">AsyncSpan</signpost-name>
  <format-string id="11" fmt="Launch:AppLaunch">Launch:AppLaunch</format-string>
  <category id="13" fmt="PointsOfInterest">PointsOfInterest</category>
  <os-log-metadata id="14" fmt="Launch:AppLaunch"><narrative-text id="15" fmt="Launch:AppLaunch">Launch:AppLaunch</narrative-text></os-log-metadata>
</row>
<row>
  <event-time id="17">1182571125</event-time>
  <thread ref="2"/><process ref="4"/>
  <event-type id="18" fmt="End">End</event-type>
  <os-signpost-identifier ref="9"/><signpost-name ref="10"/><format-string ref="11"/>
  <category ref="13"/><os-log-metadata ref="14"/>
</row>
<row>
  <event-time id="19">2749008958</event-time>
  <thread ref="2"/><process ref="4"/>
  <event-type ref="7"/>
  <os-signpost-identifier id="25" fmt="OS_SIGNPOST_ID_EXCLUSIVE">17216892719917625070</os-signpost-identifier>
  <signpost-name id="26" fmt="Span">Span</signpost-name>
  <format-string id="27" fmt="%{public}s:%{public}s">%{public}s:%{public}s</format-string>
  <category ref="13"/>
  <os-log-metadata id="28" fmt="Canvas : FirstFrame"><string id="29" fmt="Canvas">Canvas</string><narrative-text id="30" fmt=":">:</narrative-text><string id="31" fmt="FirstFrame">FirstFrame</string></os-log-metadata>
</row>
<row>
  <event-time id="32">2816583541</event-time>
  <thread ref="2"/><process ref="4"/>
  <event-type ref="18"/>
  <os-signpost-identifier ref="25"/><signpost-name ref="26"/><format-string ref="27"/>
  <category ref="13"/><os-log-metadata ref="28"/>
</row>
</node></trace-query-result>"#;
        let data = parse_os_signpost_reader(BufReader::new(xml.as_bytes()), 3000.0).unwrap();
        assert_eq!(data.spans.len(), 2, "events={} spans={:?}", data.event_count, data.spans);
        let launch = data.spans.iter().find(|s| s.name == "AppLaunch").expect("launch span");
        assert_eq!(launch.category, "Launch");
        assert_eq!(launch.span_type, "async");
        assert!((launch.duration_ms - 182.571125).abs() < 1e-3);
        let frame = data.spans.iter().find(|s| s.name == "FirstFrame").expect("frame span");
        assert_eq!(frame.category, "Canvas");
        assert_eq!(frame.span_type, "sync");
        assert!((frame.duration_ms - 67.574583).abs() < 1e-3);
    }

    #[test]
    fn atos_symbol_cleaning_and_hex_detection() {
        assert!(is_hex_frame_name("0x100523e5d"));
        assert!(!is_hex_frame_name("main"));
        assert_eq!(
            clean_atos_symbol("prof::Init(...) (in perfmark_apple_client) (backend_apple.mm:30)").as_deref(),
            Some("prof::Init(...)")
        );
        assert_eq!(clean_atos_symbol("0x1878c6790 (in libsystem_m.dylib) + 12"), None);
        assert_eq!(clean_atos_symbol("0x123 (in app)"), None);
        assert_eq!(clean_atos_symbol("main"), Some("main".into()));
    }
}
