pub mod mock;
pub mod parser;
pub mod recorder;
pub mod storage;
pub mod timeline;

use crate::recorder as platform_rec;
use crate::storage::db;
use crate::storage::models::*;
use crate::storage::queries;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::ipc::Channel;
use tauri::{Emitter, Manager, State};

pub struct AppState {
    pub active_recording: Arc<Mutex<Option<platform_rec::ActiveRecording>>>,
    pub history_dir: PathBuf,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ------------------- 设备 / 录制 -------------------

#[tauri::command]
fn get_device_info() -> DeviceInfo {
    platform_rec::get_device_info()
}

#[tauri::command]
fn list_processes(target_device: Option<String>) -> Vec<ProcessEntry> {
    platform_rec::list_processes_for(target_device.as_deref())
}

/// 列出可录制目标（macOS 本机 / iOS 模拟器 / iOS 真机）；非 macOS 平台返回空列表。
#[tauri::command]
fn list_apple_targets() -> Vec<AppleTarget> {
    platform_rec::list_apple_targets()
}

/// 列出全部可录制目标：宿主原生目标 + 已连接的 Android / HarmonyOS 设备。
#[tauri::command]
fn list_record_targets() -> Vec<AppleTarget> {
    platform_rec::list_record_targets()
}

/// 在录制开始后执行用户提供的启动命令（Windows 下交给 cmd.exe 解析整条命令行）。
#[cfg(windows)]
fn launch_startup_command(command: &str) -> std::result::Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new("cmd.exe");
    cmd.raw_arg(format!("/d /s /c \"{}\"", command));
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动命令执行失败：{e}"))?;
    // 短暂等待以捕获“命令不存在 / 立即失败”等错误，避免录到一段无效 ETL。
    std::thread::sleep(std::time::Duration::from_millis(250));
    match child.try_wait() {
        Ok(Some(status)) if !status.success() => Err(format!(
            "启动命令执行失败（退出码 {}），请检查命令是否正确：{}",
            status.code().unwrap_or(-1),
            command
        )),
        _ => Ok(()),
    }
}

#[cfg(target_os = "macos")]
fn launch_startup_command(command: &str) -> std::result::Result<(), String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动命令执行失败：{e}"))?;
    // 短暂等待以捕获“命令不存在 / 立即失败”等错误，避免录到一段无效 Trace。
    std::thread::sleep(std::time::Duration::from_millis(250));
    match child.try_wait() {
        Ok(Some(status)) if !status.success() => Err(format!(
            "启动命令执行失败（退出码 {}），请检查命令是否正确：{}",
            status.code().unwrap_or(-1),
            command
        )),
        _ => Ok(()),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn launch_startup_command(command: &str) -> std::result::Result<(), String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动命令执行失败：{e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(250));
    match child.try_wait() {
        Ok(Some(status)) if !status.success() => Err(format!(
            "启动命令执行失败（退出码 {}），请检查命令是否正确：{}",
            status.code().unwrap_or(-1),
            command
        )),
        _ => Ok(()),
    }
}

#[tauri::command]
fn start_record(
    app: tauri::AppHandle,
    state: State<AppState>,
    options: RecordOptions,
) -> std::result::Result<RecordStart, String> {
    let mut guard = state.active_recording.lock().map_err(|e| e.to_string())?;
    if guard.is_some() || platform_rec::is_recording_active() {
        return Err("已有录制会话正在进行，请先停止或取消当前会话。".into());
    }
    let startup_command = options
        .startup_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let duration_secs = options.duration_secs.filter(|secs| *secs > 0);
    let out_dir = match options
        .output_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if !path.is_absolute() {
                let example = if cfg!(windows) { "D:\\perf\\etl" } else { "/tmp/perf" };
                return Err(format!("性能文件存放目录需为绝对路径，例如 {example}。"));
            }
            path
        }
        None => state.history_dir.join("recordings"),
    };
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        return Err(format!("无法创建性能文件存放目录 {}：{e}", out_dir.display()));
    }
    let start = platform_rec::start_record(&out_dir, &options).map_err(|e| e.to_string())?;
    *guard = Some(platform_rec::active_from_start(&start));

    // 录制已开始后再执行启动命令，确保能录到应用启动阶段的事件；
    // 定时录制的倒计时也从命令真正启动的时刻开始计算。
    // macOS 宿主 --launch 由 xctrace 托管启动（startup_command_handled=true），此处不再重复执行。
    let launch_moment = std::time::Instant::now();
    if let Some(command) = startup_command.as_deref() {
        if !platform_rec::startup_command_handled(&options) {
            if let Err(e) = launch_startup_command(command) {
                if let Some(active) = guard.take() {
                    let _ = platform_rec::stop_record(&active);
                } else {
                    platform_rec::cancel_record();
                }
                return Err(e);
            }
        }
    }

    // 定时录制由后端线程计时：即使窗口最小化或被启动的应用遮挡，也会按时停止
    if let Some(seconds) = duration_secs {
        let delay = std::time::Duration::from_secs(seconds).saturating_sub(launch_moment.elapsed());
        let active_map = state.active_recording.clone();
        let app_handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let active = match active_map.lock() {
                Ok(mut guard) => guard.take(),
                Err(poisoned) => poisoned.into_inner().take(),
            };
            let Some(active) = active else {
                // 已被手动停止或取消
                return;
            };
            match platform_rec::stop_record(&active) {
                Ok(stop) => {
                    let _ = app_handle.emit("record-auto-stopped", stop);
                }
                Err(e) => {
                    let _ = app_handle.emit("record-auto-stop-error", e.to_string());
                }
            }
        });
    }

    drop(guard);
    Ok(start)
}

#[tauri::command]
fn stop_record(state: State<AppState>) -> std::result::Result<RecordStop, String> {
    let active = {
        let mut guard = state.active_recording.lock().map_err(|e| e.to_string())?;
        guard.take()
    };
    let Some(active) = active else {
        return Err("当前没有正在进行的录制会话。".into());
    };
    platform_rec::stop_record(&active).map_err(|e| e.to_string())
}

#[tauri::command]
fn cancel_record(state: State<AppState>) -> std::result::Result<(), String> {
    let mut guard = state.active_recording.lock().map_err(|e| e.to_string())?;
    platform_rec::cancel_record();
    *guard = None;
    Ok(())
}

// ------------------- 导入 / 查询 -------------------

#[tauri::command]
fn import_trace(
    state: State<AppState>,
    request: ImportRequest,
    on_progress: Channel<ImportProgress>,
) -> std::result::Result<ImportResult, String> {
    let progress = |stage: &str, percent: f64, message: &str| {
        let _ = on_progress.send(ImportProgress {
            stage: stage.to_string(),
            percent,
            message: message.to_string(),
        });
    };
    progress("prepare", 0.02, "准备解析 Trace 文件...");
    let source = PathBuf::from(&request.file_path);
    if !source.exists() {
        return Err(format!("找不到文件: {}", request.file_path));
    }
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    let scale = |stage: &str, pct: f64| -> f64 {
        match stage {
            "parsing" => 0.02 + pct * 0.6,
            "symbolizing" => 0.40 + pct * 0.5,
            "finalizing" => 0.85 + pct * 0.1,
            _ => pct,
        }
    };
    let mut parsed = match ext.as_str() {
        "etl" => {
            #[cfg(windows)]
            {
                let mut parts = crate::parser::etw_windows::discover_etl_parts(&source);
                // 若用户选择的是本次录制产生的 kernel/user ETL，优先使用已合并的 merged.etl，避免重复解析。
                let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                let base_stem = stem.strip_suffix(".user").unwrap_or(stem);
                let merged_candidate = source.with_file_name(format!("{base_stem}.merged.etl"));
                if merged_candidate.exists() && base_stem.starts_with("rec-") {
                    parts = vec![merged_candidate];
                }
                let opts = crate::parser::etw_windows::ParseOptions {
                    pdb_search_paths: request.pdb_search_paths.clone(),
                    target_fps: request.target_fps,
                    target_pid: request.target_pid,
                    process_name_patterns: request.process_name_patterns.clone(),
                };
                crate::parser::etw_windows::parse_etl_files(&parts, &opts, |stage, pct, msg| {
                    progress(stage, scale(stage, pct).clamp(0.0, 0.95), msg);
                })
                .map_err(|e| e.to_string())?
            }
            #[cfg(not(windows))]
            {
                return Err("Windows .etl 解析仅在 Windows 宿主端支持；macOS 请导入 .trace 录制包。".into());
            }
        }
        "pftrace" | "perfetto-trace" | "ftrace" | "htrace" => {
            // Linux 宿主：本机 tracebox / trace-cmd / ftrace 文本（含 Android 形态的 pftrace，
            // 解析器会按 trace 元数据自动识别 platform）；移动设备 Trace 走 Android/HarmonyOS 解析器。
            let use_linux_parser = cfg!(target_os = "linux")
                && matches!(ext.as_str(), "pftrace" | "perfetto-trace" | "ftrace");
            if use_linux_parser {
                let opts = crate::parser::perfetto_linux::ParseOptions {
                    pdb_search_paths: request.pdb_search_paths.clone(),
                    target_fps: request.target_fps,
                    target_pid: request.target_pid,
                    process_name_patterns: request.process_name_patterns.clone(),
                    symbol_paths: request.symbol_paths.clone(),
                    llvm_symbolizer: request.llvm_symbolizer.clone(),
                };
                let parts = crate::parser::perfetto_linux::discover_parts(&source);
                crate::parser::perfetto_linux::parse_perfetto_files(&parts, &opts, |stage, pct, msg| {
                    progress(stage, scale(stage, pct).clamp(0.0, 0.95), msg);
                })
                .map_err(|e| e.to_string())?
            } else {
                let opts = crate::parser::perfetto::ParseOptions {
                    target_fps: request.target_fps,
                    target_pid: request.target_pid,
                    process_name_patterns: request.process_name_patterns.clone(),
                    symbol_paths: request.symbol_paths.clone(),
                    llvm_symbolizer: request.llvm_symbolizer.clone(),
                };
                crate::parser::perfetto::parse_perfetto_trace(&source, &opts, |stage, pct, msg| {
                    progress(stage, scale(stage, pct).clamp(0.0, 0.95), msg);
                })
                .map_err(|e| e.to_string())?
            }
        }
        // Linux 特有格式（ftrace 文本 / trace-cmd trace.dat / perf.data）：跨宿主的 Linux 解析器。
        "txt" | "dat" | "data" | "perf" | "pb" => {
            let opts = crate::parser::perfetto_linux::ParseOptions {
                pdb_search_paths: request.pdb_search_paths.clone(),
                target_fps: request.target_fps,
                target_pid: request.target_pid,
                process_name_patterns: request.process_name_patterns.clone(),
                symbol_paths: request.symbol_paths.clone(),
                llvm_symbolizer: request.llvm_symbolizer.clone(),
            };
            let parts = crate::parser::perfetto_linux::discover_parts(&source);
            crate::parser::perfetto_linux::parse_perfetto_files(&parts, &opts, |stage, pct, msg| {
                progress(stage, scale(stage, pct).clamp(0.0, 0.95), msg);
            })
            .map_err(|e| e.to_string())?
        }
        "trace" => {
            // Linux 宿主：systrace/ftrace 文本常用 .trace 扩展名（文件）；macOS 上 .trace 为 xctrace 录制包（目录）。
            if cfg!(target_os = "linux") && source.is_file() {
                let opts = crate::parser::perfetto_linux::ParseOptions {
                    pdb_search_paths: request.pdb_search_paths.clone(),
                    target_fps: request.target_fps,
                    target_pid: request.target_pid,
                    process_name_patterns: request.process_name_patterns.clone(),
                    symbol_paths: request.symbol_paths.clone(),
                    llvm_symbolizer: request.llvm_symbolizer.clone(),
                };
                let parts = crate::parser::perfetto_linux::discover_parts(&source);
                crate::parser::perfetto_linux::parse_perfetto_files(&parts, &opts, |stage, pct, msg| {
                    progress(stage, scale(stage, pct).clamp(0.0, 0.95), msg);
                })
                .map_err(|e| e.to_string())?
            } else {
                #[cfg(target_os = "macos")]
                {
                    let opts = crate::parser::xctrace::ParseOptions {
                        target_fps: request.target_fps,
                        target_pid: request.target_pid,
                        process_name_patterns: request.process_name_patterns.clone(),
                        signpost_log: None,
                    };
                    crate::parser::xctrace::parse_trace(&source, &opts, |stage, pct, msg| {
                        progress(stage, scale(stage, pct).clamp(0.0, 0.95), msg);
                    })
                    .map_err(|e| e.to_string())?
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return Err("Apple .trace 录制包仅在 macOS 宿主端支持解析（依赖 xcrun xctrace 与 atos）；Linux ftrace 文本请使用 .txt 扩展名。".into());
                }
            }
        }
        _ => {
            let native = if cfg!(windows) {
                "Windows .etl"
            } else if cfg!(target_os = "macos") {
                "macOS/iOS .trace"
            } else if cfg!(target_os = "linux") {
                "Linux Perfetto .pftrace / ftrace .txt/.trace / trace-cmd .trace.dat / perf.data"
            } else {
                "无本机原生录制"
            };
            return Err(format!(
                "不支持的文件类型 .{ext}；支持：{native}、Android .pftrace/.perfetto-trace、HarmonyOS .ftrace/.htrace、Linux .txt/.trace/.dat/.perf.data。"
            ));
        }
    };

    parsed.source_file = request.file_path.clone();
    // 记录导入时显式指定的目标进程范围（单选 PID 或进程名正则过滤）。
    // 解析器已按该范围过滤 threads / spans / samples / thread_states；把最终命中的
    // PID 集合写入 trace_meta，时间线展示时据此保留“只有 CPU 采样、没有 SDK Span”
    // 的目标进程（例如 wps.exe / wpscloudsvr.exe），而不是只展示有 Span 的进程。
    let has_name_filter = request
        .process_name_patterns
        .iter()
        .any(|p| !p.trim().is_empty());
    if request.target_pid.is_some() || has_name_filter {
        let mut scope_pids: Vec<u32> = parsed
            .threads
            .iter()
            .map(|t| t.pid)
            .filter(|pid| *pid != 0)
            .collect();
        scope_pids.sort_unstable();
        scope_pids.dedup();
        parsed.meta.insert(
            "target_scope_pids".into(),
            serde_json::to_string(&scope_pids).unwrap_or_else(|_| "[]".into()),
        );
        if let Some(pid) = request.target_pid {
            parsed.meta.insert("target_pid".into(), pid.to_string());
        }
        if has_name_filter {
            parsed.meta.insert(
                "process_name_patterns".into(),
                serde_json::to_string(&request.process_name_patterns)
                    .unwrap_or_else(|_| "[]".into()),
            );
        }
    }
    let ts = now_ms();
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("trace")
        .replace(|c: char| !c.is_alphanumeric() && c != '_' && c != '-', "_");
    let db_name = format!("{stem}_{ts}.duckdb");
    db::ensure_dir(&state.history_dir).map_err(|e| e.to_string())?;
    let db_path = state.history_dir.join(db_name);

    progress("storing", 0.90, "正在写入 DuckDB 标准化表...");
    db::write_parsed_trace(&db_path.to_string_lossy(), &parsed).map_err(|e| e.to_string())?;

    progress("summary", 0.95, "正在生成全局性能体检摘要...");
    let conn = db::open_readwrite(&db_path.to_string_lossy()).map_err(|e| e.to_string())?;
    let summary = queries::compute_and_cache_summary(&conn, &request.file_path)
        .map_err(|e| e.to_string())?;
    drop(conn);

    progress("done", 1.0, "导入完成");
    Ok(ImportResult {
        db_path: db_path.to_string_lossy().to_string(),
        source_path: request.file_path,
        summary,
    })
}

#[tauri::command]
fn build_mock_trace(state: State<AppState>) -> std::result::Result<ImportResult, String> {
    db::ensure_dir(&state.history_dir).map_err(|e| e.to_string())?;
    let db_path = state.history_dir.join(format!("mock_{}.duckdb", now_ms()));
    crate::mock::build_and_store_mock(&db_path.to_string_lossy(), 60.0).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_trace_summary(db_path: String) -> std::result::Result<TraceSummary, String> {
    queries::get_trace_summary(&db_path).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_trace_history(state: State<AppState>) -> Vec<HistoryItem> {
    let mut items = Vec::new();
    for p in db::list_duckdb_files(&state.history_dir) {
        let db_path = p.to_string_lossy().to_string();
        let modified_ms = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if let Ok(summary) = queries::get_trace_summary(&db_path) {
            items.push(HistoryItem {
                db_path,
                file_name: p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("trace.duckdb")
                    .to_string(),
                modified_ms,
                summary,
            });
        }
    }
    items.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
    items
}

#[tauri::command]
fn delete_history(state: State<AppState>, db_path: String) -> std::result::Result<(), String> {
    let target = PathBuf::from(&db_path);
    // 仅允许删除历史目录内的文件
    let canon_target = target.canonicalize().map_err(|e| format!("目标文件不存在: {e}"))?;
    let canon_dir = state
        .history_dir
        .canonicalize()
        .map_err(|e| format!("历史目录不可用: {e}"))?;
    if !canon_target.starts_with(&canon_dir) {
        return Err("仅允许删除 PerfAnalyzer 历史目录内的分析文件。".into());
    }
    std::fs::remove_file(&canon_target).map_err(|e| e.to_string())?;
    Ok(())
}

// ------------------- AI 查询工具 -------------------

#[tauri::command]
fn analyze_time_window(
    db_path: String,
    start_ms: f64,
    end_ms: f64,
    thread_name: Option<String>,
    pid: Option<u32>,
) -> std::result::Result<String, String> {
    queries::analyze_time_window(&db_path, start_ms, end_ms, thread_name.as_deref(), pid)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_span_breakdown(
    db_path: String,
    span_name: String,
    category: Option<String>,
) -> std::result::Result<String, String> {
    queries::get_span_breakdown(&db_path, &span_name, category.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
fn correlate_metric_spike(
    db_path: String,
    metric_type: String,
    window_ms: Option<f64>,
) -> std::result::Result<String, String> {
    queries::correlate_metric_spike(&db_path, &metric_type, window_ms).map_err(|e| e.to_string())
}

#[tauri::command]
fn compare_traces(baseline_db: String, target_db: String) -> std::result::Result<String, String> {
    queries::compare_traces(&baseline_db, &target_db).map_err(|e| e.to_string())
}

#[tauri::command]
fn run_readonly_sql(db_path: String, sql: String) -> std::result::Result<String, String> {
    queries::run_readonly_sql(&db_path, &sql).map_err(|e| e.to_string())
}

// ------------------- 报告读取/写入兜底 -------------------

#[tauri::command]
fn save_report(path: String, content: String) -> std::result::Result<(), String> {
    std::fs::write(&path, content).map_err(|e| e.to_string())
}

#[tauri::command]
fn read_report(path: String) -> std::result::Result<String, String> {
    std::fs::read_to_string(&path).map_err(|e| e.to_string())
}

// ------------------- 本地 HTML 时间线（SDK 打点 + 性能数据） -------------------

/// 从已入库的 Trace 生成中间区域展示用的单文件 HTML 时间线。
#[tauri::command]
fn get_timeline_view(db_path: String) -> std::result::Result<timeline::TimelineView, String> {
    timeline::render_timeline_view(&db_path).map_err(|e| e.to_string())
}

/// 把当前 Trace 的时间线 HTML 导出到用户指定路径。
#[tauri::command]
fn export_timeline_html(db_path: String, out_path: String) -> std::result::Result<String, String> {
    timeline::export_timeline_html(&db_path, &out_path).map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_store::Builder::default().build())
        .setup(|app| {
            let dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("traces");
            let _ = std::fs::create_dir_all(&dir);
            app.manage(AppState {
                active_recording: Arc::new(Mutex::new(None)),
                history_dir: dir,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_device_info,
            list_processes,
            start_record,
            stop_record,
            cancel_record,
            list_apple_targets,
            list_record_targets,
            import_trace,
            build_mock_trace,
            get_trace_summary,
            list_trace_history,
            delete_history,
            analyze_time_window,
            get_span_breakdown,
            correlate_metric_spike,
            compare_traces,
            run_readonly_sql,
            save_report,
            read_report,
            get_timeline_view,
            export_timeline_html
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(all(test, target_os = "macos"))]
mod startup_command_tests_mac {
    use super::launch_startup_command;

    #[test]
    fn quick_failure_is_reported() {
        let err = launch_startup_command("exit 7").unwrap_err();
        assert!(err.contains("退出码 7"), "unexpected error: {err}");
    }

    #[test]
    fn command_is_executed_via_sh() {
        let path = std::env::temp_dir().join(format!("pa_sh_test_{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let command = format!("echo ok > \"{}\"", path.display());
        launch_startup_command(&command).expect("command should launch");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        assert_eq!(content.trim(), "ok");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod startup_command_tests_linux {
    use super::launch_startup_command;

    #[test]
    fn quick_failure_is_reported() {
        let err = launch_startup_command("exit 7").unwrap_err();
        assert!(err.contains("退出码 7"), "unexpected error: {err}");
    }

    #[test]
    fn command_is_executed_via_sh() {
        let path = std::env::temp_dir().join(format!("pa_linux_sh_test_{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let command = format!("sleep 0.4; echo ok > \"{}\"", path.display());
        launch_startup_command(&command).expect("command should launch");
        std::thread::sleep(std::time::Duration::from_millis(900));
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        assert_eq!(content.trim(), "ok");
    }
}

#[cfg(all(test, windows))]
mod startup_command_tests {
    use super::launch_startup_command;

    #[test]
    fn quick_failure_is_reported() {
        let err = launch_startup_command("cmd.exe /c exit 7").unwrap_err();
        assert!(err.contains("退出码 7"), "unexpected error: {err}");
    }

    #[test]
    fn quoted_command_line_is_executed() {
        let path = std::env::temp_dir().join(format!("pa_cmd_test_{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let command = format!("echo ok > \"{}\"", path.display());
        launch_startup_command(&command).expect("command should launch");
        std::thread::sleep(std::time::Duration::from_millis(150));
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        assert_eq!(content.trim(), "ok");
    }
}
