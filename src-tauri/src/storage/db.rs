use crate::storage::models::*;
use crate::storage::schema::SCHEMA_SQL;
use anyhow::{anyhow, Context, Result};
use duckdb::types::ValueRef;
use duckdb::{params, AccessMode, Appender, Config, Connection};
use serde_json::Value as JsonValue;
use std::fs;
use std::path::{Path, PathBuf};

/// 打开只读 DuckDB 连接（禁用外部文件/网络扩展）。
pub fn open_readonly(db_path: &str) -> Result<Connection> {
    let cfg = Config::default()
        .access_mode(AccessMode::ReadOnly)?
        .enable_external_access(false)?
        .enable_autoload_extension(false)?;
    let conn = Connection::open_with_flags(db_path, cfg)
        .with_context(|| format!("打开只读数据库失败: {db_path}"))?;
    Ok(conn)
}

/// 打开读写 DuckDB 连接（用于创建与导入）。
pub fn open_readwrite(db_path: &str) -> Result<Connection> {
    let cfg = Config::default()
        .access_mode(AccessMode::ReadWrite)?
        .enable_external_access(false)?
        .enable_autoload_extension(false)?;
    let conn = Connection::open_with_flags(db_path, cfg)
        .with_context(|| format!("打开数据库失败: {db_path}"))?;
    Ok(conn)
}

pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL)?;
    Ok(())
}

/// 将解析后的 trace 写入新的 .duckdb 文件。
pub fn write_parsed_trace(db_path: &str, trace: &ParsedTrace) -> Result<()> {
    if Path::new(db_path).exists() {
        let _ = fs::remove_file(db_path);
        for suffix in ["", ".wal"] {
            let p = format!("{db_path}{suffix}");
            if Path::new(&p).exists() {
                let _ = fs::remove_file(&p);
            }
        }
    }
    let conn = open_readwrite(db_path)?;
    init_schema(&conn)?;
    conn.execute_batch("BEGIN TRANSACTION;")?;

    {
        let mut stmt = conn.prepare(
            "INSERT INTO trace_meta (key, value) VALUES (?, ?)",
        )?;
        let mut meta: Vec<(String, String)> = vec![
            ("platform".into(), trace.platform.clone()),
            ("app_name".into(), trace.app_name.clone()),
            ("cpu_cores".into(), trace.cpu_cores.to_string()),
            ("duration_ms".into(), format!("{:.3}", trace.duration_ms)),
            ("target_fps".into(), format!("{:.3}", trace.target_fps)),
            ("has_sched_data".into(), trace.has_sched_data.to_string()),
            ("has_cpu_samples".into(), trace.has_cpu_samples.to_string()),
            ("source_file".into(), trace.source_file.clone()),
        ];
        for (k, v) in &trace.meta {
            meta.push((k.clone(), v.clone()));
        }
        // 解析器产生的数据说明（notes）写入 meta，摘要构建时合并进 data_notes。
        meta.push((
            "data_notes".into(),
            serde_json::to_string(&trace.notes).unwrap_or_else(|_| "[]".into()),
        ));
        for (k, v) in meta {
            stmt.execute(params![k, v])?;
        }
    }

    {
        let mut stmt = conn.prepare(
            "INSERT INTO threads (pid, tid, process_name, thread_name, is_main) VALUES (?, ?, ?, ?, ?)",
        )?;
        for t in &trace.threads {
            stmt.execute(params![
                t.pid as i32,
                t.tid as i32,
                t.process_name,
                t.thread_name,
                t.is_main
            ])?;
        }
    }

    {
        let mut app: Appender = conn.appender("spans")?;
        for s in &trace.spans {
            app.append_row(params![
                s.span_id,
                s.parent_id,
                s.pid as i32,
                s.tid as i32,
                s.span_type,
                s.cookie,
                s.category,
                s.name,
                s.thread_name,
                s.start_ms,
                s.duration_ms,
                s.cpu_time_ms,
                s.wait_time_ms
            ])?;
        }
    }

    {
        let mut app: Appender = conn.appender("counters")?;
        for c in &trace.counters {
            app.append_row(params![
                c.ts_ms,
                c.pid as i32,
                c.tid as i32,
                c.category,
                c.name,
                c.value
            ])?;
        }
    }

    {
        let mut app: Appender = conn.appender("thread_states")?;
        for ts in &trace.thread_states {
            app.append_row(params![
                ts.pid as i32,
                ts.tid as i32,
                ts.start_ms,
                ts.duration_ms,
                ts.state,
                ts.wait_reason,
                ts.cpu_core
            ])?;
        }
    }

    {
        let mut app: Appender = conn.appender("callstacks")?;
        for (stack_id, frames) in &trace.callstacks {
            for (depth, f) in frames.iter().enumerate() {
                app.append_row(params![
                    *stack_id,
                    depth as i32,
                    f.module.clone(),
                    f.symbol.clone(),
                    f.address.clone()
                ])?;
            }
        }
    }

    {
        let mut app: Appender = conn.appender("cpu_samples")?;
        for s in &trace.samples {
            app.append_row(params![
                s.sample_id,
                s.ts_ms,
                s.pid as i32,
                s.tid as i32,
                s.cpu_core,
                s.weight,
                s.stack_id
            ])?;
        }
    }

    {
        let mut app: Appender = conn.appender("system_metrics")?;
        for m in &trace.system_metrics {
            app.append_row(params![
                m.bucket_ms,
                m.pid as i32,
                m.process_cpu_pct,
                m.memory_rss_mb,
                m.gpu_time_ms,
                m.fps
            ])?;
        }
    }

    {
        let mut app: Appender = conn.appender("frame_janks")?;
        for j in &trace.frame_janks {
            app.append_row(params![
                j.frame_id,
                j.pid as i32,
                j.start_ms,
                j.duration_ms,
                j.budget_ms,
                j.dropped_frames,
                j.jank_level
            ])?;
        }
    }

    conn.execute_batch("COMMIT;")?;
    Ok(())
}

// ------------------- Generic query helpers -------------------

pub fn rows_to_json(conn: &Connection, sql: &str) -> Result<Vec<JsonValue>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let column_names: Vec<String> = rows
        .as_ref()
        .map(|s| s.column_names())
        .unwrap_or_default();
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut obj = serde_json::Map::new();
        for (i, name) in column_names.iter().enumerate() {
            let v = match row.get_ref(i)? {
                ValueRef::Null => JsonValue::Null,
                ValueRef::Boolean(b) => JsonValue::Bool(b),
                ValueRef::TinyInt(v) => JsonValue::from(v),
                ValueRef::SmallInt(v) => JsonValue::from(v),
                ValueRef::Int(v) => JsonValue::from(v),
                ValueRef::BigInt(v) => JsonValue::from(v),
                ValueRef::UTinyInt(v) => JsonValue::from(v),
                ValueRef::USmallInt(v) => JsonValue::from(v),
                ValueRef::UInt(v) => JsonValue::from(v),
                ValueRef::UBigInt(v) => JsonValue::from(v),
                ValueRef::Float(v) => serde_json::Number::from_f64(v as f64)
                    .map(JsonValue::Number)
                    .unwrap_or(JsonValue::Null),
                ValueRef::Double(v) => serde_json::Number::from_f64(v)
                    .map(JsonValue::Number)
                    .unwrap_or(JsonValue::Null),
                ValueRef::Text(bytes) => JsonValue::String(String::from_utf8_lossy(bytes).to_string()),
                ValueRef::Blob(bytes) => JsonValue::String(format!("<blob {} bytes>", bytes.len())),
                ValueRef::HugeInt(v) => JsonValue::String(v.to_string()),
                ValueRef::UHugeInt(v) => JsonValue::String(v.to_string()),
                ValueRef::Decimal(d) => JsonValue::String(format!("{d}")),
                ValueRef::Timestamp(_, v) => JsonValue::from(v),
                ValueRef::Date32(v) => JsonValue::from(v),
                ValueRef::Time64(_, v) => JsonValue::from(v),
                ValueRef::Interval { .. } => JsonValue::String("<interval>".into()),
                _ => JsonValue::String("<unsupported>".into()),
            };
            obj.insert(name.clone(), v);
        }
        out.push(JsonValue::Object(obj));
    }
    Ok(out)
}

pub fn query_scalar_f64(conn: &Connection, sql: &str) -> Result<Option<f64>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        match row.get_ref(0)? {
            ValueRef::Null => Ok(None),
            ValueRef::Float(v) => Ok(Some(v as f64)),
            ValueRef::Double(v) => Ok(Some(v)),
            ValueRef::TinyInt(v) => Ok(Some(v as f64)),
            ValueRef::SmallInt(v) => Ok(Some(v as f64)),
            ValueRef::Int(v) => Ok(Some(v as f64)),
            ValueRef::BigInt(v) => Ok(Some(v as f64)),
            ValueRef::UInt(v) => Ok(Some(v as f64)),
            ValueRef::UBigInt(v) => Ok(Some(v as f64)),
            ValueRef::Text(b) => Ok(String::from_utf8_lossy(b).parse::<f64>().ok()),
            _ => Ok(None),
        }
    } else {
        Ok(None)
    }
}

pub fn query_scalar_i64(conn: &Connection, sql: &str) -> Result<Option<i64>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        match row.get_ref(0)? {
            ValueRef::Null => Ok(None),
            ValueRef::TinyInt(v) => Ok(Some(v as i64)),
            ValueRef::SmallInt(v) => Ok(Some(v as i64)),
            ValueRef::Int(v) => Ok(Some(v as i64)),
            ValueRef::BigInt(v) => Ok(Some(v)),
            ValueRef::UTinyInt(v) => Ok(Some(v as i64)),
            ValueRef::USmallInt(v) => Ok(Some(v as i64)),
            ValueRef::UInt(v) => Ok(Some(v as i64)),
            ValueRef::UBigInt(v) => Ok(Some(v as i64)),
            ValueRef::Double(v) => Ok(Some(v as i64)),
            ValueRef::Float(v) => Ok(Some(v as i64)),
            _ => Ok(None),
        }
    } else {
        Ok(None)
    }
}

pub fn query_scalar_string(conn: &Connection, sql: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        match row.get_ref(0)? {
            ValueRef::Null => Ok(None),
            ValueRef::Text(b) => Ok(Some(String::from_utf8_lossy(b).to_string())),
            _ => Ok(Some(format!("{:?}", row.get_ref(0)?))),
        }
    } else {
        Ok(None)
    }
}

/// 安全生成 8KB 以内的 JSON 字符串：若超限则裁剪数组字段并打上 truncated 标记。
pub fn clamp_json<T: serde::Serialize>(value: &T, max_bytes: usize) -> String {
    let mut v = serde_json::to_value(value).unwrap_or(JsonValue::Null);
    let s = v.to_string();
    if s.len() <= max_bytes {
        return s;
    }
    // 1. 反复裁剪最长数组直至满足限制
    let mut guard = 0;
    while serde_json::to_string(&v).map(|s| s.len() > max_bytes).unwrap_or(false) && guard < 64 {
        guard += 1;
        let mut stack: Vec<(Vec<String>, &JsonValue)> = vec![(Vec::new(), &v)];
        let mut candidates: Vec<(usize, Vec<String>)> = Vec::new();
        while let Some((path, node)) = stack.pop() {
            match node {
                JsonValue::Object(map) => {
                    for (k, child) in map {
                        let mut p = path.clone();
                        p.push(k.clone());
                        stack.push((p, child));
                    }
                }
                JsonValue::Array(arr) => {
                    if arr.len() > 1 {
                        candidates.push((arr.len(), path.clone()));
                    }
                    for (i, child) in arr.iter().enumerate() {
                        let mut p = path.clone();
                        p.push(format!("#{i}"));
                        stack.push((p, child));
                    }
                }
                _ => {}
            }
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        if let Some((_, path)) = candidates.into_iter().next() {
            if let Some(arr) = get_json_array_mut(&mut v, &path) {
                let new_len = (arr.len() / 2).max(1);
                arr.truncate(new_len);
            }
        } else {
            break;
        }
    }
    // 2. 若仍超限，截断最长字符串字段
    let mut guard = 0;
    while serde_json::to_string(&v).map(|s| s.len() > max_bytes).unwrap_or(false) && guard < 64 {
        guard += 1;
        let mut longest: Option<(usize, Vec<String>)> = None;
        let mut stack: Vec<(Vec<String>, &JsonValue)> = vec![(Vec::new(), &v)];
        while let Some((path, node)) = stack.pop() {
            match node {
                JsonValue::Object(map) => {
                    for (k, child) in map {
                        let mut p = path.clone();
                        p.push(k.clone());
                        stack.push((p, child));
                    }
                }
                JsonValue::Array(arr) => {
                    for (i, child) in arr.iter().enumerate() {
                        let mut p = path.clone();
                        p.push(format!("#{i}"));
                        stack.push((p, child));
                    }
                }
                JsonValue::String(s) => {
                    if longest.as_ref().map(|(l, _)| s.len() > *l).unwrap_or(true) {
                        longest = Some((s.len(), path.clone()));
                    }
                }
                _ => {}
            }
        }
        if let Some((len, path)) = longest {
            if len <= 16 {
                break;
            }
            if let Some(s) = get_json_string_mut(&mut v, &path) {
                let new_len = (s.len() / 2).max(16);
                let mut cut = new_len;
                while cut > 0 && !s.is_char_boundary(cut) {
                    cut -= 1;
                }
                s.truncate(cut);
            }
        } else {
            break;
        }
    }
    if let JsonValue::Object(map) = &mut v {
        map.insert("truncated".into(), JsonValue::Bool(true));
    }
    let mut out = v.to_string();
    if out.len() > max_bytes {
        let preview: String = out.chars().take(max_bytes / 2).collect();
        out = serde_json::json!({"truncated": true, "preview": preview}).to_string();
    }
    out
}

fn get_json_array_mut<'a>(v: &'a mut JsonValue, path: &[String]) -> Option<&'a mut Vec<JsonValue>> {
    let mut cur = v;
    for seg in path {
        match cur {
            JsonValue::Object(map) => cur = map.get_mut(seg)?,
            JsonValue::Array(arr) => {
                if let Some(idx) = seg.strip_prefix('#') {
                    let i: usize = idx.parse().ok()?;
                    cur = arr.get_mut(i)?;
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if let JsonValue::Array(arr) = cur {
        Some(arr)
    } else {
        None
    }
}

fn get_json_string_mut<'a>(v: &'a mut JsonValue, path: &[String]) -> Option<&'a mut String> {
    let mut cur = v;
    for seg in path {
        match cur {
            JsonValue::Object(map) => cur = map.get_mut(seg)?,
            JsonValue::Array(arr) => {
                if let Some(idx) = seg.strip_prefix('#') {
                    let i: usize = idx.parse().ok()?;
                    cur = arr.get_mut(i)?;
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if let JsonValue::String(s) = cur {
        Some(s)
    } else {
        None
    }
}
/// 读取 trace_meta 并对摘要执行 SQL。
pub fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare("SELECT value FROM trace_meta WHERE key = ?")?;
    let mut rows = stmt.query(params![key])?;
    if let Some(row) = rows.next()? {
        let v: Option<String> = row.get(0).ok();
        Ok(v)
    } else {
        Ok(None)
    }
}

/// 保存或更新摘要 JSON 到 trace_meta。
pub fn save_summary(conn: &Connection, summary_json: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO trace_meta (key, value) VALUES ('summary_json', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![summary_json],
    )?;
    Ok(())
}

/// 列出历史数据库目录中的 .duckdb 文件。
pub fn list_duckdb_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(read) = fs::read_dir(dir) {
        for entry in read.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("duckdb") {
                files.push(p);
            }
        }
    }
    files
}

/// 通过只读连接生成指定表的 schema 描述（供工具提示）。
pub fn describe_tables(conn: &Connection) -> Result<String> {
    let rows = rows_to_json(
        conn,
        "SELECT table_name, column_name, data_type FROM information_schema.columns WHERE table_schema = 'main' ORDER BY table_name, ordinal_position",
    )?;
    Ok(serde_json::to_string_pretty(&rows)?)
}

/// 将 sql 中的单引号安全转义后作为字面量。
pub fn sql_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    if !path.exists() {
        fs::create_dir_all(path)?;
    }
    Ok(())
}

pub fn validate_db_path(p: &str) -> Result<PathBuf> {
    let path = PathBuf::from(p);
    if !path.exists() {
        return Err(anyhow!("数据库文件不存在: {p}"));
    }
    Ok(path)
}




