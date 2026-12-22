//! Windows 录制器：原生 ETW 双会话（Kernel Logger + PerfMark 用户会话），
//! 并在可用时用 xperf -merge 合并为一个 ETL；不可用时保留两个 ETL 由解析器一并读取。
#![cfg(windows)]

use crate::parser::etw_windows::PERFMARK_GUID;
use crate::storage::models::*;
use anyhow::{bail, Result};
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::Threading::*;

pub const KERNEL_SESSION: &str = "NT Kernel Logger";
pub const USER_SESSION: &str = "PerfAnalyzer_PerfMark";


fn wide_z(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn is_admin() -> bool {
    unsafe {
        // CheckTokenMembership(NULL, ...) 检查当前线程（进程）令牌是否属于 Administrators 组。
        let mut admin_sid: PSID = ptr::null_mut();
        let nt_authority = SID_IDENTIFIER_AUTHORITY { Value: [0, 0, 0, 0, 0, 5] };
        let ok = AllocateAndInitializeSid(
            &nt_authority,
            2,
            32, // SECURITY_BUILTIN_DOMAIN_RID
            544, // DOMAIN_ALIAS_RID_ADMINS
            0, 0, 0, 0, 0, 0,
            &mut admin_sid,
        );
        if ok == 0 {
            return false;
        }
        let mut is_member: i32 = 0;
        let result = CheckTokenMembership(ptr::null_mut(), admin_sid, &mut is_member) != 0
            && is_member != 0;
        FreeSid(admin_sid);
        result
    }
}

fn enable_privilege(name: &str) {
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return;
        }
        let mut luid: LUID = std::mem::zeroed();
        let w = wide_z(name);
        if LookupPrivilegeValueW(ptr::null(), w.as_ptr(), &mut luid) != 0 {
            let mut tp: TOKEN_PRIVILEGES = std::mem::zeroed();
            tp.PrivilegeCount = 1;
            tp.Privileges[0].Luid = luid;
            tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            AdjustTokenPrivileges(token, 0, &tp, 0, ptr::null_mut(), ptr::null_mut());
        }
        CloseHandle(token);
    }
}

pub fn enable_required_privileges() {
    for p in [
        "SeSystemProfilePrivilege",
        "SeProfileSingleProcessPrivilege",
        "SeDebugPrivilege",
    ] {
        enable_privilege(p);
    }
}

fn find_xperf() -> Option<PathBuf> {
    let p = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\Windows Performance Toolkit\xperf.exe");
    if p.exists() {
        return Some(p);
    }
    // 搜索常见位置
    for root in [
        r"C:\Program Files (x86)\Windows Kits\10\Windows Performance Toolkit",
        r"C:\Program Files\Windows Kits\10\Windows Performance Toolkit",
    ] {
        let cand = Path::new(root).join("xperf.exe");
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

pub fn get_device_info() -> DeviceInfo {
    let admin = is_admin();
    let xperf = find_xperf().is_some();
    let wpr = Path::new(r"C:\Windows\System32\wpr.exe").exists();
    DeviceInfo {
        platform: "windows".into(),
        is_admin: admin,
        wpr_usable: admin && wpr,
        wpr_available: wpr,
        xperf_available: xperf,
        xctrace_available: false,
        android_available: false,
        harmony_available: false,
        adb_available: false,
        hdc_available: false,
        supported_extensions: vec!["etl".into()],
        notes: if admin {
            "Windows ETW 已就绪：使用原生 Kernel Logger + PerfMark 用户会话录制，自动合并 ETL。".into()
        } else {
            "当前进程未以管理员身份运行：内核 CSwitch/采样 ETW 会话需要管理员权限，请以管理员身份启动 PerfAnalyzer。".into()
        },
        ..Default::default()
    }
}

pub fn list_processes() -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let name = String::from_utf16_lossy(
                    &entry.szExeFile[..entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len())],
                );
                out.push(ProcessEntry {
                    pid: entry.th32ProcessID,
                    name,
                });
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// 属性缓冲区构造（EVENT_TRACE_PROPERTIES + logger name + log file name）
fn build_properties(session: &str, logfile: &str, mode: u32) -> Vec<u8> {
    let props_size: u32 = 4096;
    let mut buf = vec![0u8; props_size as usize];
    let session_w = wide_z(session);
    let log_w = wide_z(logfile);
    unsafe {
        let props = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
        (*props).Wnode.BufferSize = props_size;
        (*props).Wnode.ClientContext = 1; // QPC 100ns
        (*props).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*props).BufferSize = 256;
        (*props).MinimumBuffers = 32;
        (*props).MaximumBuffers = 512;
        (*props).LogFileMode = mode;
        let base = buf.as_mut_ptr() as usize;
        let logger_off = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() as usize;
        (*props).LoggerNameOffset = logger_off as u32;
        ptr::copy_nonoverlapping(
            session_w.as_ptr(),
            (base + logger_off) as *mut u16,
            session_w.len(),
        );
        let log_off = (logger_off + session_w.len() * 2 + 7) & !7;
        (*props).LogFileNameOffset = log_off as u32;
        ptr::copy_nonoverlapping(log_w.as_ptr(), (base + log_off) as *mut u16, log_w.len());
    }
    buf
}

fn start_kernel_session(etl: &Path) -> Result<()> {
    let session_w = wide_z(KERNEL_SESSION);
    let etl_str = etl.to_string_lossy().to_string();
    let mut buf = build_properties(KERNEL_SESSION, &etl_str, EVENT_TRACE_FILE_MODE_SEQUENTIAL);
    unsafe {
        let props = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
        (*props).EnableFlags = 0x00000001 | 0x00000002 | 0x00000004 | 0x00000010 | 0x01000000 | 0x00000020;
        let mut handle: CONTROLTRACE_HANDLE = std::mem::zeroed();
        let mut rc = StartTraceW(&mut handle, session_w.as_ptr(), props);
        if rc == 183 {
            // 已有同名会话（上次残留或其它工具），停止后重试一次
            let _ = stop_session(KERNEL_SESSION, "");
            std::thread::sleep(std::time::Duration::from_millis(200));
            buf = build_properties(KERNEL_SESSION, &etl_str, EVENT_TRACE_FILE_MODE_SEQUENTIAL);
            let props2 = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
            (*props2).EnableFlags = 0x00000001 | 0x00000002 | 0x00000004 | 0x00000010 | 0x01000000 | 0x00000020;
            handle = std::mem::zeroed();
            rc = StartTraceW(&mut handle, session_w.as_ptr(), props2);
        }
        if rc != 0 {
            bail!("启动内核 ETW 会话失败（错误码 {rc}），请确认以管理员身份运行且无其他内核跟踪会话占用。");
        }
        #[repr(C)]
        struct ClassicEventId {
            event_guid: GUID,
            event_type: u8,
            reserved: [u8; 7],
        }
        let classic = [
            ClassicEventId {
                event_guid: GUID {
                    data1: 0xce1dbfb4,
                    data2: 0x137e,
                    data3: 0x4da6,
                    data4: [0x87, 0xb0, 0x3f, 0x59, 0xaa, 0x10, 0x2c, 0xbc],
                },
                event_type: 46,
                reserved: [0; 7],
            },
            ClassicEventId {
                event_guid: GUID {
                    data1: 0x3d6fa8d1,
                    data2: 0xfe05,
                    data3: 0x11d0,
                    data4: [0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c],
                },
                event_type: 36,
                reserved: [0; 7],
            },
        ];
        let _ = TraceSetInformation(
            handle,
            TraceStackTracingInfo,
            classic.as_ptr() as *const c_void,
            (classic.len() * std::mem::size_of::<ClassicEventId>()) as u32,
        );
    }
    Ok(())
}

fn start_user_session(etl: &Path) -> Result<()> {
    let session_w = wide_z(USER_SESSION);
    let etl_str = etl.to_string_lossy().to_string();
    let mut buf = build_properties(USER_SESSION, &etl_str, EVENT_TRACE_FILE_MODE_SEQUENTIAL);
    unsafe {
        let props = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
        (*props).EnableFlags = 0;
        let mut handle: CONTROLTRACE_HANDLE = std::mem::zeroed();
        let mut rc = StartTraceW(&mut handle, session_w.as_ptr(), props);
        if rc == 183 {
            let _ = stop_session(USER_SESSION, "");
            std::thread::sleep(std::time::Duration::from_millis(200));
            buf = build_properties(USER_SESSION, &etl_str, EVENT_TRACE_FILE_MODE_SEQUENTIAL);
            let props2 = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
            (*props2).EnableFlags = 0;
            handle = std::mem::zeroed();
            rc = StartTraceW(&mut handle, session_w.as_ptr(), props2);
        }
        if rc != 0 {
            bail!("启动 PerfMark 用户 ETW 会话失败（错误码 {rc}）。");
        }
        let mut params: ENABLE_TRACE_PARAMETERS = std::mem::zeroed();
        params.Version = ENABLE_TRACE_PARAMETERS_VERSION;
        let rc2 = EnableTraceEx2(
            handle,
            &PERFMARK_GUID,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            5,
            u64::MAX,
            0,
            0,
            &params,
        );
        if rc2 != 0 {
            let _ = stop_session(USER_SESSION, "");
            bail!("启用 PerfMark Provider 失败（错误码 {rc2}）。");
        }
    }
    Ok(())
}

pub fn stop_session(session: &str, logfile: &str) -> Result<()> {
    let session_w = wide_z(session);
    let mut buf = build_properties(session, logfile, 0);
    unsafe {
        let props = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
        let rc = ControlTraceW(
            std::mem::zeroed(),
            session_w.as_ptr(),
            props,
            EVENT_TRACE_CONTROL_STOP,
        );
        if rc != 0 && rc != 4201 && rc != 4202 {
            bail!("停止 ETW 会话 {session} 失败（错误码 {rc}）。");
        }
    }
    Ok(())
}

/// 用 xperf 将内核 ETL 与用户 ETL 合并为一个文件；失败返回 None。
fn merge_with_xperf(kernel_etl: &Path, user_etl: &Path, merged_etl: &Path) -> Option<()> {
    let xperf = find_xperf()?;
    if merged_etl.exists() {
        let _ = std::fs::remove_file(merged_etl);
    }
    let output = std::process::Command::new(xperf)
        .arg("-merge")
        .arg(kernel_etl)
        .arg(user_etl)
        .arg(merged_etl)
        .output()
        .ok()?;
    if output.status.success() && merged_etl.exists() {
        Some(())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct ActiveRecording {
    pub session_id: String,
    pub started_at_ms: i64,
    pub kernel_etl: PathBuf,
    pub user_etl: PathBuf,
    pub merged_etl: Option<PathBuf>,
}

/// 从 start_record 的结果重建活动录制句柄（由平台门面暴露给 lib.rs）。
pub fn active_from_start(start: &RecordStart) -> ActiveRecording {
    let base = PathBuf::from(&start.output_path);
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("trace");
    let user_etl = base.with_file_name(format!("{stem}.user.etl"));
    let merged_etl = base.with_file_name(format!("{stem}.merged.etl"));
    ActiveRecording {
        session_id: start.session_id.clone(),
        started_at_ms: start.started_at_ms,
        kernel_etl: base,
        user_etl,
        merged_etl: Some(merged_etl),
    }
}

/// Windows 下启动命令由 lib.rs 通过 cmd.exe 执行，录制器不接管。
pub fn startup_command_handled(_options: &RecordOptions) -> bool {
    false
}

/// macOS 录制目标在 Windows 上恒为空。
pub fn list_apple_targets() -> Vec<AppleTarget> {
    Vec::new()
}

static RECORDING_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn is_recording_active() -> bool {
    RECORDING_ACTIVE.load(Ordering::SeqCst)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn start_record(out_dir: &Path, options: &RecordOptions) -> Result<RecordStart> {
    if is_recording_active() {
        bail!("已有录制会话正在进行，请先停止当前会话。");
    }
    if !is_admin() {
        bail!("启动内核 ETW 录制需要管理员权限，请以管理员身份运行 PerfAnalyzer。");
    }
    enable_required_privileges();
    let _ = std::fs::create_dir_all(out_dir);
    let session_id = format!("rec-{}-{}", now_ms(), std::process::id());
    let base = out_dir.join(&session_id);
    let kernel_etl = base.with_extension("etl");
    let user_etl = base.with_extension("user.etl");
    let _merged_etl = base.with_extension("merged.etl");

    start_kernel_session(&kernel_etl)?;
    if let Err(e) = start_user_session(&user_etl) {
        let _ = stop_session(KERNEL_SESSION, "");
        return Err(e);
    }
    RECORDING_ACTIVE.store(true, Ordering::SeqCst);
    let engine = options
        .engine
        .clone()
        .filter(|e| !e.is_empty() && e != "auto")
        .unwrap_or_else(|| "etw-native".into());
    Ok(RecordStart {
        session_id,
        started_at_ms: now_ms(),
        engine,
        output_path: kernel_etl.to_string_lossy().to_string(),
    })
}

pub fn stop_record(active: &ActiveRecording) -> Result<RecordStop> {
    let mut first_err: Option<anyhow::Error> = None;
    if let Err(e) = stop_session(USER_SESSION, &active.user_etl.to_string_lossy()) {
        first_err = Some(e);
    }
    if let Err(e) = stop_session(KERNEL_SESSION, &active.kernel_etl.to_string_lossy()) {
        if first_err.is_none() {
            first_err = Some(e);
        }
    }
    RECORDING_ACTIVE.store(false, Ordering::SeqCst);
    // 等待文件刷盘
    std::thread::sleep(std::time::Duration::from_millis(400));
    if let Some(e) = first_err {
        // 若两个 ETL 都生成了就继续，否则报错
        if !active.kernel_etl.exists() {
            return Err(e);
        }
    }
    let mut result_path = active.kernel_etl.clone();
    let merged_path = active.merged_etl.clone().unwrap_or_else(|| {
        active
            .kernel_etl
            .with_file_name(format!(
                "{}.merged.etl",
                active
                    .kernel_etl
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("trace")
            ))
    });
    if active.user_etl.exists() {
        if let Some(()) = merge_with_xperf(&active.kernel_etl, &active.user_etl, &merged_path) {
            result_path = merged_path;
        }
    }
    let duration_ms = (now_ms() - active.started_at_ms) as f64;
    let file_size_bytes = std::fs::metadata(&result_path).map(|m| m.len()).unwrap_or(0);
    if file_size_bytes == 0 {
        // 尝试不带日志文件名参数的 stop
        let _ = stop_session(KERNEL_SESSION, "");
    }
    Ok(RecordStop {
        session_id: active.session_id.clone(),
        etl_path: result_path.to_string_lossy().to_string(),
        duration_ms,
        engine: "etw-native".into(),
        file_size_bytes,
    })
}

pub fn cancel_record() {
    let _ = stop_session(USER_SESSION, "");
    let _ = stop_session(KERNEL_SESSION, "");
    RECORDING_ACTIVE.store(false, Ordering::SeqCst);
}








