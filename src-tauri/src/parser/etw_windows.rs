//! Windows ETW (.etl) 解析器：PerfMark 业务打点 + NT Kernel Logger 调度/采样 + DbgHelp 符号还原。
#![cfg(windows)]

use crate::storage::models::*;
use anyhow::{bail, Result};
use regex::RegexBuilder;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{c_void, OsStr};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::slice;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows_sys::Win32::System::Diagnostics::Debug::*;
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::Win32::System::ProcessStatus::{
    EnumDeviceDrivers, GetDeviceDriverBaseNameW, GetDeviceDriverFileNameW,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use std::sync::OnceLock;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
}

pub const PERFMARK_GUID: GUID = GUID {
    data1: 0x8E9F1A2B,
    data2: 0x1111,
    data3: 0x2222,
    data4: [0x33, 0x33, 0x44, 0x44, 0x55, 0x55, 0x66, 0x66],
};
const THREAD_PROVIDER: GUID = GUID {
    data1: 0x3D6FA8D1,
    data2: 0xFE05,
    data3: 0x11D0,
    data4: [0x9D, 0xDA, 0x00, 0xC0, 0x4F, 0xD7, 0xBA, 0x7C],
};
const PROCESS_PROVIDER: GUID = GUID {
    data1: 0x3D6FA8D0,
    data2: 0xFE05,
    data3: 0x11D0,
    data4: [0x9D, 0xDA, 0x00, 0xC0, 0x4F, 0xD7, 0xBA, 0x7C],
};
const PERFINFO_PROVIDER: GUID = GUID {
    data1: 0xCE1DBFB4,
    data2: 0x137E,
    data3: 0x4DA6,
    data4: [0x87, 0xB0, 0x3F, 0x59, 0xAA, 0x10, 0x2C, 0xBC],
};
const STACKWALK_PROVIDER: GUID = GUID {
    data1: 0xDEF2FE46,
    data2: 0x7BD6,
    data3: 0x4B80,
    data4: [0xBD, 0x94, 0xF5, 0x7F, 0xE2, 0x0D, 0x0C, 0xE3],
};
const IMAGE_PROVIDER: GUID = GUID {
    data1: 0x2CB15D1D,
    data2: 0x5FC1,
    data3: 0x11D2,
    data4: [0xAB, 0xE1, 0x00, 0xA0, 0xC9, 0x11, 0xF5, 0x18],
};

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

fn wide_z(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

unsafe fn read_wide_ptr(ptr: *const u16, max: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < max && *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(slice::from_raw_parts(ptr, len))
}

unsafe fn read_wide_buf(buf: &[u8]) -> String {
    if buf.len() < 2 {
        return String::new();
    }
    let wide = slice::from_raw_parts(buf.as_ptr() as *const u16, buf.len() / 2);
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

unsafe fn read_ansi_buf(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).to_string()
}

#[derive(Debug, Clone)]
enum TdhValue {
    Str(String),
    UInt(u64),
    Int(i64),
    None,
}

/// 通过 TDH 解码事件名与指定属性（仅用于 PerfMark 与 Process 事件）。
unsafe fn tdh_extract(
    record: *const EVENT_RECORD,
    wanted: &[&str],
) -> Option<(String, HashMap<String, TdhValue>)> {
    let mut size: u32 = 0;
    let rc = TdhGetEventInformation(record, 0, std::ptr::null(), std::ptr::null_mut(), &mut size);
    if rc != 122 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let rc = TdhGetEventInformation(
        record,
        0,
        std::ptr::null(),
        buf.as_mut_ptr() as *mut TRACE_EVENT_INFO,
        &mut size,
    );
    if rc != 0 {
        return None;
    }
    let info = &*(buf.as_ptr() as *const TRACE_EVENT_INFO);
    let base = buf.as_ptr();
    let event_name = if info.Anonymous1.EventNameOffset != 0 {
        read_wide_ptr(
            base.add(info.Anonymous1.EventNameOffset as usize) as *const u16,
            128,
        )
    } else {
        String::new()
    };
    let mut values = HashMap::new();
    let props = info.EventPropertyInfoArray.as_ptr();
    for i in 0..info.PropertyCount {
        let p = &*props.add(i as usize);
        if p.NameOffset == 0 {
            continue;
        }
        let pname = read_wide_ptr(base.add(p.NameOffset as usize) as *const u16, 128);
        if !wanted.iter().any(|w| *w == pname) {
            continue;
        }
        let in_type = p.Anonymous1.nonStructType.InType;
        let name_ptr = base.add(p.NameOffset as usize) as u64;
        let desc = PROPERTY_DATA_DESCRIPTOR {
            PropertyName: name_ptr,
            ArrayIndex: u32::MAX,
            Reserved: 0,
        };
        let mut psize: u32 = 0;
        if TdhGetPropertySize(record, 0, std::ptr::null(), 1, &desc, &mut psize) != 0 || psize == 0 {
            values.insert(pname, TdhValue::None);
            continue;
        }
        let mut pbuf = vec![0u8; psize as usize];
        if TdhGetProperty(record, 0, std::ptr::null(), 1, &desc, psize, pbuf.as_mut_ptr()) != 0 {
            values.insert(pname, TdhValue::None);
            continue;
        }
        let value = match in_type {
            1 => TdhValue::Str(read_wide_buf(&pbuf)),
            2 => TdhValue::Str(read_ansi_buf(&pbuf)),
            7 => {
                let v = i32::from_le_bytes(pbuf[..4].try_into().unwrap_or([0; 4])) as i64;
                TdhValue::Int(v)
            }
            8 => {
                let v = u32::from_le_bytes(pbuf[..4].try_into().unwrap_or([0; 4])) as u64;
                TdhValue::UInt(v)
            }
            9 => TdhValue::Int(i64::from_le_bytes(pbuf[..8].try_into().unwrap_or([0; 8]))),
            10 | 16 => TdhValue::UInt(u64::from_le_bytes(pbuf[..8].try_into().unwrap_or([0; 8]))),
            6 => {
                let v = u16::from_le_bytes(pbuf[..2].try_into().unwrap_or([0; 2])) as u64;
                TdhValue::UInt(v)
            }
            4 | 5 | 3 | 13 => TdhValue::UInt(pbuf[0] as u64),
            _ => TdhValue::None,
        };
        values.insert(pname, value);
    }
    Some((event_name, values))
}

fn tdh_str(map: &HashMap<String, TdhValue>, key: &str) -> String {
    match map.get(key) {
        Some(TdhValue::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

fn tdh_u64(map: &HashMap<String, TdhValue>, key: &str) -> Option<u64> {
    match map.get(key) {
        Some(TdhValue::UInt(v)) => Some(*v),
        Some(TdhValue::Int(v)) => Some(*v as u64),
        _ => None,
    }
}

fn tdh_i64(map: &HashMap<String, TdhValue>, key: &str) -> Option<i64> {
    match map.get(key) {
        Some(TdhValue::Int(v)) => Some(*v),
        Some(TdhValue::UInt(v)) => Some(*v as i64),
        _ => None,
    }
}

fn wait_reason_name(code: u8) -> String {
    match code {
        0 => "Executive",
        1 => "FreePage",
        2 => "PageIn",
        3 => "PoolAllocation",
        4 => "DelayExecution",
        5 => "Suspended",
        6 => "UserRequest",
        7 => "WrExecutive",
        8 => "WrFreePage",
        9 => "WrPageIn",
        10 => "WrPoolAllocation",
        11 => "WrDelayExecution",
        12 => "WrSuspended",
        13 => "WrUserRequest",
        14 => "WrEventPair",
        15 => "WrQueue",
        16 => "WrLpcReceive",
        17 => "WrLpcReply",
        18 => "WrVirtualMemory",
        19 => "WrPageOut",
        20 => "WrRendezvous",
        21 => "WrKeyedEvent",
        22 => "WrTerminated",
        23 => "WrProcessInSwap",
        24 => "WrCpuRateControl",
        25 => "WrCalloutStack",
        26 => "WrKernel",
        27 => "WrResource",
        28 => "WrPushLock",
        29 => "WrMutex",
        30 => "WrQuantumEnd",
        31 => "WrDispatchInt",
        32 => "WrPreempted",
        33 => "WrYieldExecution",
        34 => "WrFastMutex",
        35 => "WrGuardedMutex",
        36 => "WrRundown",
        37 => "WrAlertByThreadId",
        38 => "WrDeferredPreempt",
        39 => "WrPhysicalFault",
        40 => "WrIoRing",
        41 => "WrMdlWait",
        other => {
            return format!("WaitReason({other:#04X})");
        }
    }
    .to_string()
}

fn classify_wait(reason: u8) -> &'static str {
    match reason {
        1 | 2 | 3 | 8 | 9 | 10 | 18 | 19 | 31 | 39 | 40 | 41 => "IO",
        4 | 5 | 6 | 11 | 12 | 13 | 14 => "Sleep",
        _ => "Blocked",
    }
}

fn file_name_of(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_string()
}

#[derive(Debug, Clone)]
struct ModuleRange {
    base: u64,
    size: u64,
    path: String,
    name: String,
}

fn convert_nt_path(path: &str, nt_prefixes: &[(String, String)]) -> String {
    let lower = path.to_lowercase();
    for (nt, dos) in nt_prefixes {
        let nt_lower = nt.to_lowercase();
        if lower.starts_with(&nt_lower) {
            let rest = &path[nt.len()..];
            return format!("{dos}{rest}");
        }
    }
    path.to_string()
}

/// 从 PE 文件头读取 SizeOfImage，用于内核驱动模块映射和 DbgHelp 加载。
fn pe_size_of_image(path: &str) -> Option<u32> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 0x100 {
        return None;
    }
    let e_lfanew = u32::from_le_bytes(data[0x3C..0x40].try_into().ok()?) as usize;
    if data.len() < e_lfanew + 0x100 || &data[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return None;
    }
    let opt = e_lfanew + 24;
    let magic = u16::from_le_bytes(data[opt..opt + 2].try_into().ok()?);
    if magic != 0x10b && magic != 0x20b {
        return None;
    }
    let size = u32::from_le_bytes(data[opt + 56..opt + 60].try_into().ok()?);
    if size > 0 {
        Some(size)
    } else {
        None
    }
}

/// 枚举当前系统已加载的内核驱动（内核地址是全局映射的，不按 PID 区分）。
fn enumerate_kernel_modules(nt_prefixes: &[(String, String)]) -> Vec<ModuleRange> {
    unsafe {
        let mut needed = 0u32;
        if EnumDeviceDrivers(std::ptr::null_mut(), 0, &mut needed) == 0 || needed == 0 {
            return Vec::new();
        }
        let elem = std::mem::size_of::<*mut c_void>();
        let count = needed as usize / elem;
        let mut bases = vec![std::ptr::null_mut::<c_void>(); count];
        let cb = (bases.len() * elem) as u32;
        if EnumDeviceDrivers(bases.as_mut_ptr(), cb, &mut needed) == 0 {
            return Vec::new();
        }
        let count = (needed as usize / elem).min(bases.len());
        bases.truncate(count);
        let mut out = Vec::with_capacity(count);
        for &b in &bases {
            if b.is_null() {
                continue;
            }
            let base = b as usize as u64;
            let mut name_buf = [0u16; 512];
            let name_len = GetDeviceDriverBaseNameW(b, name_buf.as_mut_ptr(), name_buf.len() as u32) as usize;
            if name_len == 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&name_buf[..name_len.min(name_buf.len())])
                .trim_end_matches('\0')
                .to_string();
            let mut path_buf = [0u16; 1024];
            let path_len = GetDeviceDriverFileNameW(b, path_buf.as_mut_ptr(), path_buf.len() as u32) as usize;
            let raw_path = if path_len > 0 {
                String::from_utf16_lossy(&path_buf[..path_len.min(path_buf.len())])
                    .trim_end_matches('\0')
                    .to_string()
            } else {
                String::new()
            };
            let path = convert_nt_path(&raw_path, nt_prefixes);
            if name.is_empty() && path.is_empty() {
                continue;
            }
            let mut size = pe_size_of_image(&path).unwrap_or(0) as u64;
            if size == 0 {
                let next = bases
                    .iter()
                    .filter_map(|&x| {
                        let v = x as usize as u64;
                        if v > base {
                            Some(v)
                        } else {
                            None
                        }
                    })
                    .min();
                size = next.map(|n| n.saturating_sub(base)).unwrap_or(0x100_0000);
            }
            out.push(ModuleRange {
                base,
                size: size.max(1),
                path,
                name,
            });
        }
        out.sort_by_key(|m| m.base);
        out
    }
}

/* ---------------- 动态加载 DbgHelp（优先 Windows Kits 版本以支持符号服务器） ---------------- */

type SymSetOptionsFn = unsafe extern "system" fn(u32) -> u32;
type SymInitializeWFn = unsafe extern "system" fn(HANDLE, *const u16, i32) -> i32;
type SymSetSearchPathWFn = unsafe extern "system" fn(HANDLE, *const u16) -> i32;
type SymLoadModuleExWFn =
    unsafe extern "system" fn(HANDLE, HANDLE, *const u16, *const u16, u64, u32, *mut c_void, u32) -> u64;
type SymFromAddrWFn = unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFOW) -> i32;
type SymCleanupFn = unsafe extern "system" fn(HANDLE) -> i32;

struct DbgHelpApi {
    sym_set_options: SymSetOptionsFn,
    sym_initialize_w: SymInitializeWFn,
    sym_set_search_path_w: SymSetSearchPathWFn,
    sym_load_module_ex_w: SymLoadModuleExWFn,
    sym_from_addr_w: SymFromAddrWFn,
    sym_cleanup: SymCleanupFn,
    supports_sym_srv: bool,
}

unsafe impl Send for DbgHelpApi {}
unsafe impl Sync for DbgHelpApi {}

fn dbghelp_api() -> Option<&'static DbgHelpApi> {
    static API: OnceLock<Option<DbgHelpApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let candidates = [
            std::env::var("PERFANALYZER_DBGHELP").ok(),
            Some(r"C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\dbghelp.dll".to_string()),
            Some(r"C:\Program Files\Windows Kits\10\Debuggers\x64\dbghelp.dll".to_string()),
            std::env::var("SystemRoot").ok().map(|r| format!(r"{r}\System32\dbghelp.dll")),
        ];
        for candidate in candidates.into_iter().flatten() {
            if !Path::new(&candidate).exists() {
                continue;
            }
            let w = wide_z(&candidate);
            let module = LoadLibraryW(w.as_ptr());
            if module.is_null() {
                continue;
            }
            let find = |name: &[u8]| -> *mut c_void { GetProcAddress(module, name.as_ptr()) };
            let p_options = find(b"SymSetOptions\0");
            let p_init = find(b"SymInitializeW\0");
            let p_search = find(b"SymSetSearchPathW\0");
            let p_load = find(b"SymLoadModuleExW\0");
            let p_from = find(b"SymFromAddrW\0");
            let p_cleanup = find(b"SymCleanup\0");
            if [p_options, p_init, p_search, p_load, p_from, p_cleanup]
                .iter()
                .any(|p| p.is_null())
            {
                continue;
            }
            let supports_sym_srv = Path::new(&candidate)
                .parent()
                .map(|dir| dir.join("symsrv.dll").exists())
                .unwrap_or(false);
            return Some(DbgHelpApi {
                sym_set_options: std::mem::transmute(p_options),
                sym_initialize_w: std::mem::transmute(p_init),
                sym_set_search_path_w: std::mem::transmute(p_search),
                sym_load_module_ex_w: std::mem::transmute(p_load),
                sym_from_addr_w: std::mem::transmute(p_from),
                sym_cleanup: std::mem::transmute(p_cleanup),
                supports_sym_srv,
            });
        }
        None
    })
    .as_ref()
}

/// DbgHelp 符号还原器（按进程模块表 / 内核驱动表求 RVA，再映射到 DbgHelp 加载基址）。
struct Symbolizer {
    api: Option<&'static DbgHelpApi>,
    initialized: bool,
    modules_by_pid: HashMap<u32, Vec<ModuleRange>>,
    kernel_modules: Vec<ModuleRange>,
    loaded_images: HashMap<String, u64>,
    cache: HashMap<(u32, u64), (String, String)>,
    nt_prefixes: Vec<(String, String)>,
    windows_dir_lower: String,
    search_local_wide: Vec<u16>,
    search_server_wide: Vec<u16>,
    has_symbol_server: bool,
}

impl Symbolizer {
    fn new(pdb_paths: &[String], modules_by_pid: HashMap<u32, Vec<ModuleRange>>) -> Self {
        let mut user_paths: Vec<String> = pdb_paths
            .iter()
            .map(|s| s.trim().replace('/', "\\"))
            .filter(|s| !s.is_empty())
            .collect();
        if let Ok(env_path) = std::env::var("_NT_SYMBOL_PATH") {
            if !env_path.trim().is_empty() {
                user_paths.push(env_path.trim().to_string());
            }
        }
        let local_search = user_paths.join(";");

        let mut nt_prefixes = Vec::new();
        for drive in b'A'..=b'Z' {
            let drive_str = format!("{}:", drive as char);
            let w: Vec<u16> = wide_z(&drive_str);
            let mut buf = [0u16; 1024];
            let len = unsafe { QueryDosDeviceW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
            if len > 0 {
                let target = String::from_utf16_lossy(&buf[..len as usize]);
                for part in target.split('\0') {
                    if part.starts_with("\\Device\\") {
                        nt_prefixes.push((part.to_string(), drive_str.clone()));
                    }
                }
            }
        }
        let windows_dir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        nt_prefixes.push(("\\SystemRoot".into(), windows_dir.clone()));
        let kernel_modules = enumerate_kernel_modules(&nt_prefixes);

        let api = dbghelp_api();
        let mut server_search = local_search.clone();
        let mut has_symbol_server = false;
        if let Some(api) = api {
            let local_lower = local_search.to_lowercase();
            let explicit_server = local_lower.contains("srv*") || local_lower.contains("://");
            let cache_dir = std::env::var("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|_| std::env::temp_dir())
                .join("PerfAnalyzer")
                .join("symbols");
            if explicit_server {
                // 用户在 PDB 目录或 _NT_SYMBOL_PATH 中显式配置了 srv*.../https://...，按其配置访问符号服务器
                has_symbol_server = true;
            } else if api.supports_sym_srv && cache_dir.is_dir() {
                // 默认只使用本地已下载的符号缓存，不在导入过程中隐式联网（避免网络慢时长时间卡住）
                if !server_search.is_empty() {
                    server_search.push(';');
                }
                server_search.push_str(&format!("srv*{}", cache_dir.to_string_lossy()));
                has_symbol_server = true;
            }
        }

        let search_local_wide = wide_z(&local_search);
        let search_server_wide = wide_z(&server_search);
        let initialized = if let Some(api) = api {
            unsafe {
                (api.sym_set_options)(SYMOPT_DEFERRED_LOADS | SYMOPT_UNDNAME | SYMOPT_FAIL_CRITICAL_ERRORS);
                (api.sym_initialize_w)(
                    GetCurrentProcess(),
                    if local_search.is_empty() {
                        std::ptr::null()
                    } else {
                        search_local_wide.as_ptr()
                    },
                    0,
                ) != 0
            }
        } else {
            false
        };

        let mut by_pid = modules_by_pid;
        for list in by_pid.values_mut() {
            list.sort_by_key(|m| m.base);
        }
        Self {
            api,
            initialized,
            modules_by_pid: by_pid,
            kernel_modules,
            loaded_images: HashMap::new(),
            cache: HashMap::new(),
            nt_prefixes,
            windows_dir_lower: windows_dir.to_lowercase(),
            search_local_wide,
            search_server_wide,
            has_symbol_server,
        }
    }

    fn apply_search_path(&self, use_server: bool) {
        let Some(api) = self.api else {
            return;
        };
        if !self.initialized {
            return;
        }
        let path = if use_server && self.has_symbol_server {
            self.search_server_wide.as_ptr()
        } else {
            self.search_local_wide.as_ptr()
        };
        unsafe {
            let _ = (api.sym_set_search_path_w)(GetCurrentProcess(), path);
        }
    }

    fn module_uses_server(&self, module: &ModuleRange) -> bool {
        if !self.has_symbol_server {
            return false;
        }
        // 只对 Windows 系统模块和内核驱动访问微软符号服务器，避免第三方模块缺失 PDB 时产生大量网络请求
        let path = module.path.to_lowercase();
        path.starts_with(&self.windows_dir_lower) || path.contains("\\windows\\")
    }

    fn module_for(&self, pid: u32, addr: u64) -> Option<&ModuleRange> {
        if let Some(list) = self.modules_by_pid.get(&pid) {
            if let Some(m) = list
                .iter()
                .filter(|m| addr >= m.base && addr < m.base.saturating_add(m.size.max(1)))
                .min_by_key(|m| m.size)
            {
                return Some(m);
            }
        }
        // 内核态采样（地址位于内核空间）不按 PID 划分模块，使用全局内核驱动表
        if addr >= 0xFFFF_8000_0000_0000 {
            return self
                .kernel_modules
                .iter()
                .filter(|m| addr >= m.base && addr < m.base.saturating_add(m.size.max(1)))
                .min_by_key(|m| m.size);
        }
        None
    }

    fn ensure_loaded(&mut self, module: &ModuleRange) -> u64 {
        let dos = convert_nt_path(&module.path, &self.nt_prefixes);
        let key = dos.to_lowercase();
        if let Some(base) = self.loaded_images.get(&key) {
            return *base;
        }
        let Some(api) = self.api else {
            return module.base;
        };
        if !self.initialized {
            return module.base;
        }
        self.apply_search_path(self.module_uses_server(module));
        let exists = Path::new(&dos).exists();
        let w_img = wide_z(&dos);
        let w_name = wide_z(&module.name);
        let loaded = unsafe {
            (api.sym_load_module_ex_w)(
                GetCurrentProcess(),
                std::ptr::null_mut(),
                if exists { w_img.as_ptr() } else { std::ptr::null() },
                w_name.as_ptr(),
                module.base,
                module.size.min(u32::MAX as u64) as u32,
                std::ptr::null_mut(),
                0,
            )
        };
        let base = if loaded != 0 { loaded } else { module.base };
        self.loaded_images.insert(key, base);
        base
    }

    fn symbolize(&mut self, pid: u32, addr: u64) -> (String, String) {
        if let Some((m, s)) = self.cache.get(&(pid, addr)) {
            return (m.clone(), s.clone());
        }
        let module = self.module_for(pid, addr).cloned();
        let mod_name = module
            .as_ref()
            .map(|m| m.name.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let mut symbol = format!("{mod_name}+0x{addr:X}");
        if let Some(m) = module.as_ref() {
            let rva = addr.saturating_sub(m.base);
            symbol = format!("{mod_name}+0x{rva:X}");
            let use_server = self.module_uses_server(m);
            let loaded_base = self.ensure_loaded(m);
            if self.initialized {
                if let Some(api) = self.api {
                    // 延迟加载模式下真正查符号时才读取 PDB，这里再设一次搜索路径
                    self.apply_search_path(use_server);
                    let query_addr = loaded_base.wrapping_add(rva);
                    let mut buf = vec![0u8; std::mem::size_of::<SYMBOL_INFOW>() + 2000 * 2];
                    unsafe {
                        let sym = buf.as_mut_ptr() as *mut SYMBOL_INFOW;
                        (*sym).SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
                        (*sym).MaxNameLen = 2000;
                        let mut disp: u64 = 0;
                        if (api.sym_from_addr_w)(GetCurrentProcess(), query_addr, &mut disp, sym) != 0 {
                            let name = read_wide_ptr((*sym).Name.as_ptr(), 2000);
                            if !name.is_empty() {
                                symbol = if disp > 0 {
                                    format!("{name}+0x{disp:X}")
                                } else {
                                    name
                                };
                            }
                        }
                    }
                }
            }
        }
        self.cache.insert((pid, addr), (mod_name.clone(), symbol.clone()));
        (mod_name, symbol)
    }
}

impl Drop for Symbolizer {
    fn drop(&mut self) {
        if self.initialized {
            if let Some(api) = self.api {
                unsafe {
                    let _ = (api.sym_cleanup)(GetCurrentProcess());
                }
            }
        }
    }
}

#[derive(Default)]
struct RawSample {
    ts_abs: i64,
    ts_ms: f64,
    pid: u32,
    tid: u32,
    cpu_core: i32,
    leaf_ip: u64,
    weight: f64,
}

#[derive(Default)]
struct RawStackWalk {
    ts_abs: i64,
    pid: u32,
    tid: u32,
    addrs: Vec<u64>,
}

struct ParserState {
    base_filetime: i64,
    perf_freq: i64,
    total_cpus: u32,
    max_abs_ts: i64,
    event_count: u64,
    process_names: HashMap<u32, String>,
    thread_pid: HashMap<u32, u32>,
    thread_pairs: HashSet<(u32, u32)>,
    modules_by_pid: HashMap<u32, Vec<ModuleRange>>,
    spans: Vec<ParsedSpan>,
    sync_stacks: HashMap<(u32, u32), Vec<usize>>,
    async_open: HashMap<(u32, i64, String), usize>,
    counters: Vec<ParsedCounter>,
    running: HashMap<u32, (f64, i32)>,
    pending: HashMap<u32, (f64, String, String, i32)>,
    thread_states: Vec<ParsedThreadState>,
    samples: Vec<RawSample>,
    stackwalks: Vec<RawStackWalk>,
}

impl ParserState {
    fn new() -> Self {
        Self {
            base_filetime: 0,
            perf_freq: 10_000_000,
            total_cpus: 0,
            max_abs_ts: 0,
            event_count: 0,
            process_names: HashMap::new(),
            thread_pid: HashMap::new(),
            thread_pairs: HashSet::new(),
            modules_by_pid: HashMap::new(),
            spans: Vec::new(),
            sync_stacks: HashMap::new(),
            async_open: HashMap::new(),
            counters: Vec::new(),
            running: HashMap::new(),
            pending: HashMap::new(),
            thread_states: Vec::new(),
            samples: Vec::new(),
            stackwalks: Vec::new(),
        }
    }

    fn rel_ms(&self, ts: i64) -> f64 {
        let base = if self.base_filetime != 0 { self.base_filetime } else { ts };
        ((ts - base) as f64) / 10_000.0
    }

    fn close_sync(&mut self, pid: u32, tid: u32, ts_ms: f64) {
        if let Some(stack) = self.sync_stacks.get_mut(&(pid, tid)) {
            if let Some(idx) = stack.pop() {
                let dur = (ts_ms - self.spans[idx].start_ms).max(0.0);
                self.spans[idx].duration_ms = dur;
            }
        }
    }

    unsafe fn handle_perfmark(&mut self, r: &EVENT_RECORD) {
        let h = &r.EventHeader;
        let ts_ms = self.rel_ms(h.TimeStamp);
        let pid = h.ProcessId;
        let tid = h.ThreadId;
        let opcode = h.EventDescriptor.Opcode;
        if opcode == 2 && r.UserDataLength == 0 {
            // Span STOP：无负载，按 (pid, tid) 栈顶配对。
            self.close_sync(pid, tid, ts_ms);
            return;
        }
        let wanted = ["Cat", "Name", "Cookie", "Value"];
        let Some((event_name, vals)) = tdh_extract(r, &wanted) else {
            return;
        };
        let category = tdh_str(&vals, "Cat");
        let name = tdh_str(&vals, "Name");
        match (event_name.as_str(), opcode) {
            ("Span", 1) => {
                let parent_id = self
                    .sync_stacks
                    .get(&(pid, tid))
                    .and_then(|s| s.last())
                    .map(|&idx| self.spans[idx].span_id);
                let span_id = self.spans.len() as i64 + 1;
                let idx = self.spans.len();
                let p = ParsedSpan {
                    span_id,
                    parent_id,
                    pid,
                    tid,
                    span_type: "sync".into(),
                    cookie: None,
                    category,
                    name,
                    thread_name: String::new(),
                    start_ms: ts_ms,
                    duration_ms: 0.0,
                    cpu_time_ms: None,
                    wait_time_ms: None,
                };
                self.spans.push(p);
                self.sync_stacks.entry((pid, tid)).or_default().push(idx);
            }
            ("Span", 2) => {
                self.close_sync(pid, tid, ts_ms);
            }
            ("AsyncSpan", 1) => {
                let cookie = tdh_u64(&vals, "Cookie").unwrap_or(0) as i64;
                let span_id = self.spans.len() as i64 + 1;
                let idx = self.spans.len();
                let key = (pid, cookie, name.clone());
                let p = ParsedSpan {
                    span_id,
                    parent_id: None,
                    pid,
                    tid,
                    span_type: "async".into(),
                    cookie: Some(cookie),
                    category,
                    name,
                    thread_name: String::new(),
                    start_ms: ts_ms,
                    duration_ms: 0.0,
                    cpu_time_ms: None,
                    wait_time_ms: None,
                };
                self.spans.push(p);
                self.async_open.insert(key, idx);
            }
            ("AsyncSpan", 2) => {
                let cookie = tdh_u64(&vals, "Cookie").unwrap_or(0) as i64;
                if let Some(idx) = self.async_open.remove(&(pid, cookie, name)) {
                    self.spans[idx].duration_ms = (ts_ms - self.spans[idx].start_ms).max(0.0);
                }
            }
            ("Counter", _) => {
                if let Some(value) = tdh_i64(&vals, "Value") {
                    self.counters.push(ParsedCounter {
                        ts_ms,
                        pid,
                        tid,
                        category,
                        name,
                        value: value as f64,
                    });
                } else if let Some(value) = tdh_u64(&vals, "Value") {
                    self.counters.push(ParsedCounter {
                        ts_ms,
                        pid,
                        tid,
                        category,
                        name,
                        value: value as f64,
                    });
                }
            }
            _ => {}
        }
    }

    unsafe fn handle_thread(&mut self, r: &EVENT_RECORD) {
        let h = &r.EventHeader;
        let opcode = h.EventDescriptor.Opcode;
        let ud = if r.UserData.is_null() || r.UserDataLength == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize)
        };
        if opcode == 36 {
            if ud.len() >= 24 {
                let new_tid = u32::from_le_bytes(ud[0..4].try_into().unwrap());
                let old_tid = u32::from_le_bytes(ud[4..8].try_into().unwrap());
                let old_reason = ud[12];
                let old_state = ud[14];
                let cpu = r.BufferContext.Anonymous.ProcessorIndex as i32;
                let ts_ms = self.rel_ms(h.TimeStamp);
                self.max_abs_ts = self.max_abs_ts.max(h.TimeStamp);
                // 旧线程切出：结束 Running
                if let Some((start, cpu0)) = self.running.remove(&old_tid) {
                    let dur = (ts_ms - start).max(0.0);
                    if dur > 0.0 {
                        let pid = self.thread_pid.get(&old_tid).copied().unwrap_or(0);
                        self.thread_states.push(ParsedThreadState {
                            pid,
                            tid: old_tid,
                            start_ms: start,
                            duration_ms: dur,
                            state: "Running".into(),
                            wait_reason: String::new(),
                            cpu_core: cpu0,
                        });
                    }
                }
                // 新线程切入：结束其等待态
                if let Some((start, state, reason, cpu0)) = self.pending.remove(&new_tid) {
                    let dur = (ts_ms - start).max(0.0);
                    if dur > 0.0 {
                        let pid = self.thread_pid.get(&new_tid).copied().unwrap_or(0);
                        self.thread_states.push(ParsedThreadState {
                            pid,
                            tid: new_tid,
                            start_ms: start,
                            duration_ms: dur,
                            state,
                            wait_reason: reason,
                            cpu_core: cpu0,
                        });
                    }
                }
                // 新线程开始运行
                if new_tid != 0 {
                    self.running.insert(new_tid, (ts_ms, cpu));
                }
                // 旧线程进入等待/就绪
                if old_tid != 0 {
                    let reason = wait_reason_name(old_reason);
                    let state = match old_state {
                        1 | 3 | 6 | 7 => "Runnable",
                        2 => "Runnable",
                        5 | 8 => classify_wait(old_reason),
                        _ => "Sleep",
                    };
                    self.pending.insert(old_tid, (ts_ms, state.to_string(), reason, cpu));
                }
            }
            return;
        }
        // Thread start/dcstart/end/dcend
        if ud.len() >= 8 {
            let pid = u32::from_le_bytes(ud[0..4].try_into().unwrap());
            let tid = u32::from_le_bytes(ud[4..8].try_into().unwrap());
            if tid != 0 {
                self.thread_pid.insert(tid, pid);
                self.thread_pairs.insert((pid, tid));
            }
        }
    }

    unsafe fn handle_process(&mut self, r: &EVENT_RECORD) {
        let h = &r.EventHeader;
        let opcode = h.EventDescriptor.Opcode;
        if !matches!(opcode, 1 | 2 | 3 | 4) {
            return;
        }
        if let Some((_, vals)) = tdh_extract(r, &["ProcessId", "ImageFileName"]) {
            if let Some(pid) = tdh_u64(&vals, "ProcessId") {
                let name = file_name_of(&tdh_str(&vals, "ImageFileName"));
                if !name.is_empty() {
                    self.process_names.insert(pid as u32, name);
                }
            }
        }
    }

    unsafe fn handle_perfinfo(&mut self, r: &EVENT_RECORD) {
        let h = &r.EventHeader;
        let opcode = h.EventDescriptor.Opcode;
        if opcode != 46 && opcode != 47 {
            return;
        }
        let ud = if r.UserData.is_null() || r.UserDataLength < 16 {
            return;
        } else {
            slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize)
        };
        let ip = u64::from_le_bytes(ud[0..8].try_into().unwrap());
        let tid = u32::from_le_bytes(ud[8..12].try_into().unwrap());
        let count = u16::from_le_bytes(ud[12..14].try_into().unwrap()) as f64;
        if tid == 0 {
            return;
        }
        let pid = self.thread_pid.get(&tid).copied().unwrap_or(0);
        if pid == 0 {
            return;
        }
        let cpu = r.BufferContext.Anonymous.ProcessorIndex as i32;
        let ts_ms = self.rel_ms(h.TimeStamp);
        self.max_abs_ts = self.max_abs_ts.max(h.TimeStamp);
        self.samples.push(RawSample {
            ts_abs: h.TimeStamp,
            ts_ms,
            pid,
            tid,
            cpu_core: cpu,
            leaf_ip: ip,
            weight: if count > 0.0 { count } else { 1.0 },
        });
    }

    unsafe fn handle_stackwalk(&mut self, r: &EVENT_RECORD) {
        let h = &r.EventHeader;
        if h.EventDescriptor.Opcode != 32 {
            return;
        }
        let ud = if r.UserData.is_null() || r.UserDataLength < 16 {
            return;
        } else {
            slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize)
        };
        let stack_process = u32::from_le_bytes(ud[8..12].try_into().unwrap());
        let stack_thread = u32::from_le_bytes(ud[12..16].try_into().unwrap());
        if stack_thread == 0 {
            return;
        }
        let mut addrs = Vec::new();
        let mut off = 16usize;
        while off + 8 <= ud.len() {
            let a = u64::from_le_bytes(ud[off..off + 8].try_into().unwrap());
            if a != 0 {
                addrs.push(a);
            }
            off += 8;
        }
        if addrs.is_empty() {
            return;
        }
        self.stackwalks.push(RawStackWalk {
            ts_abs: h.TimeStamp,
            pid: stack_process,
            tid: stack_thread,
            addrs,
        });
    }

    unsafe fn handle_image(&mut self, r: &EVENT_RECORD) {
        let h = &r.EventHeader;
        let opcode = h.EventDescriptor.Opcode;
        if !matches!(opcode, 3 | 10) {
            return;
        }
        let ud = if r.UserData.is_null() || r.UserDataLength < 56 {
            return;
        } else {
            slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize)
        };
        let base = u64::from_le_bytes(ud[0..8].try_into().unwrap());
        let size = u64::from_le_bytes(ud[8..16].try_into().unwrap());
        let pid = u32::from_le_bytes(ud[16..20].try_into().unwrap());
        let path = read_wide_buf(&ud[56..]);
        if base == 0 || path.is_empty() || pid == 0 {
            return;
        }
        self.modules_by_pid.entry(pid).or_default().push(ModuleRange {
            base,
            size,
            name: file_name_of(&path),
            path,
        });
    }
}

unsafe extern "system" fn event_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let r = &*record;
    if r.UserContext.is_null() {
        return;
    }
    let st = &mut *(r.UserContext as *mut ParserState);
    st.event_count += 1;
    let h = &r.EventHeader;
    if st.base_filetime == 0 {
        st.base_filetime = h.TimeStamp;
    }
    st.max_abs_ts = st.max_abs_ts.max(h.TimeStamp);
    let p = &h.ProviderId;
    if guid_eq(p, &PERFMARK_GUID) {
        st.handle_perfmark(r);
    } else if guid_eq(p, &THREAD_PROVIDER) {
        st.handle_thread(r);
    } else if guid_eq(p, &PROCESS_PROVIDER) {
        st.handle_process(r);
    } else if guid_eq(p, &PERFINFO_PROVIDER) {
        st.handle_perfinfo(r);
    } else if guid_eq(p, &STACKWALK_PROVIDER) {
        st.handle_stackwalk(r);
    } else if guid_eq(p, &IMAGE_PROVIDER) {
        st.handle_image(r);
    }
}

unsafe extern "system" fn buffer_callback(logfile: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    if logfile.is_null() {
        return 1;
    }
    let lf = &mut *logfile;
    if lf.Context.is_null() {
        return 1;
    }
    let st = &mut *(lf.Context as *mut ParserState);
    if st.base_filetime == 0 && lf.LogfileHeader.StartTime > 0 {
        st.base_filetime = lf.LogfileHeader.StartTime;
    }
    if st.perf_freq == 0 && lf.LogfileHeader.PerfFreq > 0 {
        st.perf_freq = lf.LogfileHeader.PerfFreq;
    }
    if st.total_cpus == 0 {
        st.total_cpus = lf.LogfileHeader.NumberOfProcessors;
    }
    1
}

fn parse_one_etl(path: &Path, state: &mut ParserState) -> Result<()> {
    let path_str = path.to_string_lossy().to_string();
    let mut w = wide_z(&path_str);
    let mut log: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    log.LogFileName = w.as_mut_ptr();
    log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_EVENT_RECORD;
    log.BufferCallback = Some(buffer_callback);
    log.Anonymous2.EventRecordCallback = Some(event_callback);
    log.Context = state as *mut ParserState as *mut c_void;
    unsafe {
        let handle = OpenTraceW(&mut log);
        if handle.Value == 0 || handle.Value == u64::MAX {
            bail!("无法打开 ETL 文件: {path_str} (错误 {})", GetLastError());
        }
        let rc = ProcessTrace(&handle, 1, std::ptr::null(), std::ptr::null());
        CloseTrace(handle);
        if rc != 0 && rc != 1223 {
            bail!("解析 ETL 事件失败: {path_str} (错误码 {rc})");
        }
    }
    Ok(())
}

pub struct ParseOptions {
    pub pdb_search_paths: Vec<String>,
    pub target_fps: Option<f64>,
    pub target_pid: Option<u32>,
    /// 进程名正则过滤（多个正则之间为 OR，不区分大小写）；为空表示不过滤。
    pub process_name_patterns: Vec<String>,
}

/// 解析一个或多个 ETL 文件（内核 ETL + PerfMark 用户会话 ETL），输出标准化 ParsedTrace。
pub fn parse_etl_files<F: FnMut(&str, f64, &str)>(
    paths: &[PathBuf],
    opts: &ParseOptions,
    mut progress: F,
) -> Result<ParsedTrace> {
    let mut state = ParserState::new();

    for (i, p) in paths.iter().enumerate() {
        progress("parsing", 0.05 + 0.25 * i as f64, &format!("读取 ETL 事件: {}", p.display()));
        parse_one_etl(p, &mut state)?;
    }

    // 关闭未结束的同步/异步 Span
    let base = state.base_filetime;
    let duration_ms = if state.max_abs_ts > base {
        ((state.max_abs_ts - base) as f64) / 10_000.0
    } else {
        1.0
    };
    let duration_ms = duration_ms.max(1.0);
    progress("parsing", 0.32, &format!("事件读取完成（{} 个事件），整理区间与线程状态...", state.event_count));

    // 关闭剩余同步栈
    let wait_for_close: Vec<(u32, u32, usize)> = state
        .sync_stacks
        .iter()
        .flat_map(|(&(pid, tid), stack)| stack.iter().map(move |&idx| (pid, tid, idx)))
        .collect();
    for (_, _, idx) in wait_for_close {
        if state.spans[idx].duration_ms == 0.0 {
            state.spans[idx].duration_ms = (duration_ms - state.spans[idx].start_ms).max(0.0);
        }
    }
    for (_, idx) in state.async_open.drain() {
        if state.spans[idx].duration_ms == 0.0 {
            state.spans[idx].duration_ms = (duration_ms - state.spans[idx].start_ms).max(0.0);
        }
    }
    // 关闭 Running / pending
    let running_left: Vec<(u32, (f64, i32))> = state.running.drain().collect();
    for (tid, (start, cpu)) in running_left {
        let dur = (duration_ms - start).max(0.0);
        if dur > 0.0 {
            let pid = state.thread_pid.get(&tid).copied().unwrap_or(0);
            state.thread_states.push(ParsedThreadState {
                pid,
                tid,
                start_ms: start,
                duration_ms: dur,
                state: "Running".into(),
                wait_reason: String::new(),
                cpu_core: cpu,
            });
        }
    }
    let pending_left: Vec<(u32, (f64, String, String, i32))> = state.pending.drain().collect();
    for (tid, (start, st, reason, cpu)) in pending_left {
        let dur = (duration_ms - start).max(0.0);
        if dur > 0.0 {
            let pid = state.thread_pid.get(&tid).copied().unwrap_or(0);
            state.thread_states.push(ParsedThreadState {
                pid,
                tid,
                start_ms: start,
                duration_ms: dur,
                state: st,
                wait_reason: reason,
                cpu_core: cpu,
            });
        }
    }

    // 过滤目标 PID / 进程名正则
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
                .map_err(|e| anyhow::anyhow!("进程名过滤正则无效「{pattern}」：{e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let matched_pids: Option<HashSet<u32>> = if filter_regexes.is_empty() {
        None
    } else {
        Some(
            state
                .process_names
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
    let mut spans = std::mem::take(&mut state.spans);
    spans.retain(|s| keep_pid(s.pid));
    let mut counters = std::mem::take(&mut state.counters);
    counters.retain(|c| keep_pid(c.pid));
    let mut states = std::mem::take(&mut state.thread_states);
    states.retain(|s| keep_pid(s.pid));
    let mut samples = std::mem::take(&mut state.samples);
    samples.retain(|s| keep_pid(s.pid));
    let mut stackwalks = std::mem::take(&mut state.stackwalks);
    stackwalks.retain(|s| keep_pid(s.pid));
    let mut thread_pairs: Vec<(u32, u32)> = state
        .thread_pairs
        .iter()
        .copied()
        .filter(|(pid, _)| keep_pid(*pid))
        .collect();
    // 补充来自 Span/State/Sample 的线程
    let mut pair_set: HashSet<(u32, u32)> = thread_pairs.iter().copied().collect();
    for s in &spans {
        if pair_set.insert((s.pid, s.tid)) {
            thread_pairs.push((s.pid, s.tid));
        }
    }
    for s in &states {
        if pair_set.insert((s.pid, s.tid)) {
            thread_pairs.push((s.pid, s.tid));
        }
    }
    for s in &samples {
        if pair_set.insert((s.pid, s.tid)) {
            thread_pairs.push((s.pid, s.tid));
        }
    }
    thread_pairs.sort();

    // 识别主线程：有 PresentFrame 的线程优先，否则 tid == pid，否则每个 pid 第一个线程
    let mut main_tid_by_pid: HashMap<u32, u32> = HashMap::new();
    for s in &spans {
        if s.name == "PresentFrame" {
            main_tid_by_pid.entry(s.pid).or_insert(s.tid);
        }
    }
    for &(pid, tid) in &thread_pairs {
        let entry = main_tid_by_pid.entry(pid).or_insert(tid);
        if tid == pid {
            *entry = tid;
        }
    }

    let process_name_of = |pid: u32| -> String {
        state
            .process_names
            .get(&pid)
            .cloned()
            .unwrap_or_else(|| format!("pid-{pid}"))
    };
    let thread_name_map: HashMap<(u32, u32), String> = thread_pairs
        .iter()
        .map(|&(pid, tid)| ((pid, tid), format!("{}!{}", process_name_of(pid), tid)))
        .collect();

    for s in &mut spans {
        if let Some(tn) = thread_name_map.get(&(s.pid, s.tid)) {
            s.thread_name = tn.clone();
        } else {
            s.thread_name = format!("pid-{}!{}", s.pid, s.tid);
        }
    }

    // 区间 CPU/Wait 归因
    let has_sched = !states.is_empty();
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

    // 计算系统指标（100ms 桶）、帧卡顿
    let target_fps = opts.target_fps.unwrap_or(60.0).clamp(1.0, 1000.0);
    let budget_ms = 1000.0 / target_fps;
    let bucket_ms: i64 = 100;

    // 帧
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

    // 指标桶：cpu 来自 Running 状态，gpu/memory 来自计数器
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
    // 计数器聚合到桶
    let mut gpu_acc: HashMap<(i64, u32), (f64, f64)> = HashMap::new();
    let mut mem_acc: HashMap<(i64, u32), (f64, f64)> = HashMap::new();
    for c in &counters {
        let b = (c.ts_ms / bucket_ms as f64).floor() as i64;
        if c.category == "GPU" && c.name == "FrameGpuTimeUs" {
            let e = gpu_acc.entry((b, c.pid)).or_insert((0.0, 0.0));
            e.0 += c.value / 1000.0;
            e.1 += 1.0;
        } else if c.name.eq_ignore_ascii_case("RssMb") || c.name.eq_ignore_ascii_case("MemoryRssMb") {
            let e = mem_acc.entry((b, c.pid)).or_insert((0.0, 0.0));
            e.0 += c.value;
            e.1 += 1.0;
        }
    }
    for ((b, pid), (sum, _cnt)) in gpu_acc {
        let e = touch_metric(&mut metrics, b, pid, bucket_ms);
        e.gpu_time_ms = Some(sum);
    }
    for ((b, pid), (sum, cnt)) in mem_acc {
        let e = touch_metric(&mut metrics, b, pid, bucket_ms);
        e.memory_rss_mb = Some(if cnt > 0.0 { sum / cnt } else { 0.0 });
    }
    let system_metrics: Vec<ParsedSystemMetric> = metrics.into_values().collect();

    // 符号还原 + 调用栈去重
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

    let has_samples = !samples.is_empty();
    let mut parsed_samples: Vec<ParsedSample> = Vec::new();
    let mut callstacks_map: HashMap<i64, Vec<SymbolFrame>> = HashMap::new();
    if has_samples {
        progress("symbolizing", 0.40, "正在使用 DbgHelp 还原符号并构建调用栈...");
        let modules_filtered: HashMap<u32, Vec<ModuleRange>> = state
            .modules_by_pid
            .into_iter()
            .filter(|(pid, _)| keep_pid(*pid))
            .collect();
        let mut symbolizer = Symbolizer::new(&opts.pdb_search_paths, modules_filtered);
        // 按 (pid, tid) 组织 stackwalk，按时间戳排序
        let mut sw_by_tid: HashMap<(u32, u32), Vec<&RawStackWalk>> = HashMap::new();
        for sw in &stackwalks {
            sw_by_tid.entry((sw.pid, sw.tid)).or_default().push(sw);
        }
        for v in sw_by_tid.values_mut() {
            v.sort_by_key(|s| s.ts_abs);
        }
        let mut used_sw: HashSet<usize> = HashSet::new();
        for (i, s) in samples.iter().enumerate() {
            let mut stack_addrs: Vec<u64> = Vec::new();
            if let Some(sws) = sw_by_tid.get(&(s.pid, s.tid)) {
                // 找时间上最接近且在 sample 之后（允许小幅提前）的未使用 stackwalk
                let mut best: Option<(usize, &RawStackWalk, i64)> = None;
                for (j, sw) in sws.iter().enumerate() {
                    let _ = j;
                    if used_sw.contains(&sw_idx(sw)) {
                        continue;
                    }
                    let diff = sw.ts_abs - s.ts_abs;
                    if diff < -10_000 || diff > 200_000 {
                        continue;
                    }
                    let abs_diff = diff.abs();
                    if best.map(|(_, _, d)| abs_diff < d).unwrap_or(true) {
                        best = Some((sw_idx(sw), sw, abs_diff));
                    }
                }
                if let Some((idx, sw, _)) = best {
                    used_sw.insert(idx);
                    stack_addrs.extend_from_slice(&sw.addrs);
                }
            }
            if stack_addrs.is_empty() {
                stack_addrs.push(s.leaf_ip);
            }
            let mut frames = Vec::with_capacity(stack_addrs.len());
            let mut hasher = DefaultHasher::new();
            for addr in stack_addrs {
                let (module, symbol) = symbolizer.symbolize(s.pid, addr);
                module.hash(&mut hasher);
                symbol.hash(&mut hasher);
                frames.push(SymbolFrame {
                    module,
                    symbol,
                    address: format!("0x{addr:X}"),
                });
            }
            let stack_hash = hasher.finish() as i64;
            let stack_hash = if stack_hash == 0 { 1 } else { stack_hash };
            callstacks_map.entry(stack_hash).or_insert_with(|| frames.clone());
            parsed_samples.push(ParsedSample {
                sample_id: i as i64 + 1,
                ts_ms: s.ts_ms,
                pid: s.pid,
                tid: s.tid,
                cpu_core: s.cpu_core,
                weight: s.weight,
                stack_id: stack_hash,
                stack: frames,
            });
            if i % 2000 == 0 {
                progress(
                    "symbolizing",
                    0.40 + 0.40 * (i as f64 / samples.len().max(1) as f64),
                    &format!("符号还原中 {}/{}...", i + 1, samples.len()),
                );
            }
        }
    }

    // 选择 app_name：优先目标 pid 的进程名，其次含 PresentFrame 或样本最多的进程
    let app_name = if let Some(pid) = target_pid {
        process_name_of(pid)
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
        let chosen = pids
            .first()
            .copied()
            .or_else(|| {
                counts
                    .iter()
                    .max_by_key(|(_, c)| **c)
                    .map(|(p, _)| *p)
            })
            .unwrap_or(0);
        if chosen == 0 {
            "Windows ETW Trace".into()
        } else {
            process_name_of(chosen)
        }
    };

    let mut notes = Vec::new();
    if !filter_patterns.is_empty() && threads.is_empty() && spans.is_empty() && parsed_samples.is_empty() {
        notes.push(format!(
            "进程名过滤条件「{}」未匹配到任何进程，请检查正则表达式（不区分大小写，按进程名匹配）。",
            filter_patterns.join("、")
        ));
    }
    if spans.is_empty() {
        notes.push("未解析到 PerfMark 业务打点（Span/Counter）：请确认录制时包含用户态 PerfMark Provider 会话。".into());
    }
    if !has_sched {
        notes.push("未解析到线程调度（CSwitch）数据：无法计算 cpu_time_ms/wait_time_ms。".into());
    }
    if !has_samples {
        notes.push("未解析到 CPU 采样调用栈数据：无法定位未插桩函数热点。".into());
    }

    let callstacks: Vec<(i64, Vec<SymbolFrame>)> = callstacks_map.into_iter().collect();
    let cpu_cores = if state.total_cpus > 0 {
        state.total_cpus
    } else {
        std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1)
    };

    progress("finalizing", 0.82, "正在写入 DuckDB 并生成体检摘要...");
    Ok(ParsedTrace {
        platform: "windows".into(),
        app_name,
        cpu_cores,
        duration_ms,
        target_fps,
        has_sched_data: has_sched,
        has_cpu_samples: has_samples,
        source_file: String::new(),
        meta: HashMap::new(),
        threads,
        spans,
        counters,
        thread_states: states,
        samples: parsed_samples,
        callstacks,
        system_metrics,
        frame_janks,
        notes,
    })
}

fn sw_idx(sw: &RawStackWalk) -> usize {
    sw as *const RawStackWalk as usize
}

/// 解析一个主 ETL 文件，并自动附带同目录同名的 `.user.etl`（若有）。
pub fn discover_etl_parts(main: &Path) -> Vec<PathBuf> {
    let mut parts = vec![main.to_path_buf()];
    let stem = main.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    for suffix in [".user.etl", ".perfmark.etl"] {
        let sibling = main.with_file_name(format!("{stem}{suffix}"));
        if sibling.exists() {
            parts.push(sibling);
        }
    }
    parts
}
