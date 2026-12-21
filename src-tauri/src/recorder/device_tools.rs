//! 跨平台设备录制/解析共用工具：外部命令探测与执行、设备列表缓存、符号化辅助。
//!
//! Android（adb + perfetto）与 HarmonyOS（hdc + hitrace）录制器共用本模块：
//! - `find_tool` 负责在 PATH、常见 SDK 环境变量与目录中定位 adb / hdc / llvm-symbolizer；
//! - `run_tool` 同步执行命令并返回 stdout/stderr（带超时控制）；
//! - `parse_process_list` / `list_processes_via_tool` 统一解析 `ps -A -o PID,NAME` 输出；
//! - `DeviceRegistry` 以全局缓存维护最近一次枚举到的可录制设备列表（供 get_device_info 与 start_record 共享）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 设备平台类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DevicePlatform {
    #[default]
    Android,
    Harmony,
}

impl DevicePlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            DevicePlatform::Android => "android",
            DevicePlatform::Harmony => "harmony",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            DevicePlatform::Android => "pftrace",
            DevicePlatform::Harmony => "htrace",
        }
    }
}

/// 一个可录制移动设备（Android 或 HarmonyOS）。
#[derive(Debug, Clone, Default)]
pub struct MobileDevice {
    pub id: String,
    pub platform: DevicePlatform,
    pub name: String,
    pub model: String,
    pub os_version: String,
    pub abi: String,
    pub available: bool,
    pub detail: String,
}

/// 全局设备缓存：last_scan 之后固定 2 秒视为有效，避免频繁刷新时反复调用 adb/hdc。
pub struct DeviceRegistry {
    pub scanned_at: Option<Instant>,
    pub devices: Vec<MobileDevice>,
}

static REGISTRY: OnceLock<Mutex<DeviceRegistry>> = OnceLock::new();

fn registry() -> &'static Mutex<DeviceRegistry> {
    REGISTRY.get_or_init(|| {
        Mutex::new(DeviceRegistry {
            scanned_at: None,
            devices: Vec::new(),
        })
    })
}

/// 读取缓存的设备列表；若缓存过期或为空则重新扫描（force=true 强制扫描）。
pub fn list_devices(force: bool) -> Vec<MobileDevice> {
    let mut guard = match registry().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let stale = guard
        .scanned_at
        .map(|t| t.elapsed() > Duration::from_secs(2))
        .unwrap_or(true);
    if force || stale || guard.devices.is_empty() {
        let mut devices = Vec::new();
        devices.extend(scan_android_devices());
        devices.extend(scan_harmony_devices());
        guard.devices = devices;
        guard.scanned_at = Some(Instant::now());
    }
    guard.devices.clone()
}

/// 按设备 id 查找（adb 序列号 / hdc connect key）。
pub fn find_device(id: &str) -> Option<MobileDevice> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    list_devices(false)
        .into_iter()
        .find(|d| d.id == trimmed)
}

/// 当前任一设备平台是否可用（供录制器门面判断）。
pub fn any_device_available(platform: DevicePlatform) -> bool {
    list_devices(false)
        .iter()
        .any(|d| d.platform == platform && d.available)
}

/// 查找可执行文件：先看环境变量覆盖，再 PATH，再常见 SDK 目录。
pub fn find_tool(name: &str) -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var(format!("PA_{}_PATH", name.to_uppercase())) {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let exe = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    // 只搜索与目标工具对应的 SDK 目录：否则 find_tool("hdc") 会按目录顺序先命中
    // ~/ENV/AndroidSdk/platform-tools/adb 并把它当成 hdc 返回，导致 HarmonyOS 设备扫描失败。
    let envs: Vec<(&str, Vec<&str>)> = match name {
        "adb" => vec![
            ("ANDROID_HOME", vec!["platform-tools"]),
            ("ANDROID_SDK_ROOT", vec!["platform-tools"]),
        ],
        "hdc" => vec![
            ("OHOS_SDK_HOME", vec![]),
            ("HOS_SDK_HOME", vec![]),
            ("DEVECO_SDK_HOME", vec![]),
        ],
        _ => Vec::new(),
    };
    for (var, subdirs) in envs {
        if let Ok(root) = std::env::var(var) {
            let root = PathBuf::from(root);
            for sd in &subdirs {
                candidates.push(root.join(sd).join(&exe));
            }
            if subdirs.is_empty() {
                // HarmonyOS SDK 目录结构通常是 <sdk>/<version>/toolchains/hdc。
                if let Ok(rd) = std::fs::read_dir(&root) {
                    for e in rd.flatten() {
                        candidates.push(e.path().join("toolchains").join(&exe));
                    }
                }
                candidates.push(root.join("toolchains").join(&exe));
            }
        }
    }
    if !home.is_empty() {
        let h = PathBuf::from(&home);
        let rels: Vec<&str> = match name {
            "adb" => vec![
                "ENV/AndroidSdk/platform-tools/adb",
                "Library/Android/sdk/platform-tools/adb",
                "Android/Sdk/platform-tools/adb",
                "AppData/Local/Android/Sdk/platform-tools/adb.exe",
            ],
            "hdc" => vec![
                "ENV/OpenHarmonySdk/26.0.0/toolchains/hdc",
                "OpenHarmonySdk/26.0.0/toolchains/hdc",
                "Library/OpenHarmony/sdk/toolchains/hdc",
            ],
            _ => Vec::new(),
        };
        for rel in rels {
            candidates.push(h.join(rel));
        }
        // 附加：搜索 ~/ENV/OpenHarmonySdk/*/toolchains/hdc 与 ~/ENV/AndroidSdk/platform-tools/adb。
        if name == "hdc" {
            if let Ok(rd) = std::fs::read_dir(h.join("ENV/OpenHarmonySdk")) {
                for e in rd.flatten() {
                    candidates.push(e.path().join("toolchains").join(&exe));
                }
            }
            if let Ok(rd) = std::fs::read_dir(h.join("Library/OpenHarmony/sdk")) {
                for e in rd.flatten() {
                    candidates.push(e.path().join("toolchains").join(&exe));
                }
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 定位 llvm-symbolizer：环境变量 PA_LLVM_SYMBOLIZER > PATH > Android NDK / HarmonyOS 原生工具链。
pub fn find_llvm_symbolizer() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PA_LLVM_SYMBOLIZER") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join("llvm-symbolizer");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let exe = if cfg!(windows) { "llvm-symbolizer.exe" } else { "llvm-symbolizer" };
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    // Android NDK: <sdk>/ndk/<ver>/toolchains/llvm/prebuilt/<host>/bin/llvm-symbolizer
    let mut ndk_roots: Vec<PathBuf> = Vec::new();
    for var in ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"] {
        if let Ok(v) = std::env::var(var) {
            ndk_roots.push(PathBuf::from(v));
        }
    }
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(v) = std::env::var(var) {
            ndk_roots.push(PathBuf::from(&v).join("ndk"));
        }
    }
    if !home.is_empty() {
        ndk_roots.push(PathBuf::from(&home).join("ENV/AndroidSdk/ndk"));
        ndk_roots.push(PathBuf::from(&home).join("Library/Android/sdk/ndk"));
    }
    for root in ndk_roots {
        if let Ok(rd) = std::fs::read_dir(&root) {
            for ndk in rd.flatten() {
                let prebuilt = ndk.path().join("toolchains/llvm/prebuilt");
                if let Ok(hosts) = std::fs::read_dir(&prebuilt) {
                    for host in hosts.flatten() {
                        candidates.push(host.path().join("bin").join(exe));
                    }
                }
            }
        } else {
            let prebuilt = root.join("toolchains/llvm/prebuilt");
            if let Ok(hosts) = std::fs::read_dir(&prebuilt) {
                for host in hosts.flatten() {
                    candidates.push(host.path().join("bin").join(exe));
                }
            }
        }
    }
    // HarmonyOS native toolchain: <sdk>/<ver>/native/llvm/bin/llvm-symbolizer
    for var in ["OHOS_SDK_HOME", "HOS_SDK_HOME"] {
        if let Ok(v) = std::env::var(var) {
            let root = PathBuf::from(v);
            candidates.push(root.join("native/llvm/bin").join(exe));
            if let Ok(rd) = std::fs::read_dir(&root) {
                for e in rd.flatten() {
                    candidates.push(e.path().join("native/llvm/bin").join(exe));
                }
            }
        }
    }
    if !home.is_empty() {
        if let Ok(rd) = std::fs::read_dir(PathBuf::from(&home).join("ENV/OpenHarmonySdk")) {
            for e in rd.flatten() {
                candidates.push(e.path().join("native/llvm/bin").join(exe));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// 同步执行命令（超时 12s），返回 (成功, stdout, stderr)。命令不存在时返回 Err。
pub fn run_tool(program: &Path, args: &[&str], timeout: Duration) -> Result<(bool, String, String), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 {} 失败: {e}", program.display()))?;
    // 并行读取 stdout/stderr 避免子进程输出较大时写满管道阻塞。
    let out_reader = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let err_reader = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = out_reader { let _ = h.join(); }
                    if let Some(h) = err_reader { let _ = h.join(); }
                    return Err(format!("执行 {} 超时（{}s）", program.display(), timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => return Err(format!("等待 {} 退出失败: {e}", program.display())),
        }
    };
    let stdout = out_reader
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let stderr = err_reader
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    Ok((status.success(), stdout, stderr))
}

/// 带设备目标执行命令：在目标参数前插入 `-s <serial>` 或 `-t <key>`。
pub fn run_device_tool(
    program: &Path,
    device_flag: &str,
    id: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(bool, String, String), String> {
    let mut all: Vec<String> = vec![device_flag.to_string(), id.to_string()];
    all.extend(args.iter().map(|s| s.to_string()));
    let refs: Vec<&str> = all.iter().map(|s| s.as_str()).collect();
    run_tool(program, &refs, timeout)
}

fn tool_id_list(program: &Path, args: &[&str]) -> Vec<String> {
    match run_tool(program, args, Duration::from_secs(8)) {
        Ok((ok, out, _)) if ok => parse_adb_devices_output(&out),
        _ => Vec::new(),
    }
}

/// 解析 `adb devices -l` 输出中的在线设备序列号。
fn parse_adb_devices_output(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
            continue;
        }
        let mut it = line.split_whitespace();
        let Some(serial) = it.next() else { continue };
        let Some(state) = it.next() else { continue };
        if state == "device" {
            out.push(serial.to_string());
        }
    }
    out
}

fn adb_device_getprop(adb: &Path, id: &str, prop: &str) -> String {
    run_device_tool(adb, "-s", id, &["shell", "getprop", prop], Duration::from_secs(5))
        .ok()
        .map(|(_, out, _)| out.trim().to_string())
        .unwrap_or_default()
}

fn scan_android_devices() -> Vec<MobileDevice> {
    let Some(adb) = find_tool("adb") else {
        return Vec::new();
    };
    let ids = tool_id_list(&adb, &["devices", "-l"]);
    let mut out = Vec::new();
    for id in ids {
        let model = adb_device_getprop(&adb, &id, "ro.product.model");
        let version = adb_device_getprop(&adb, &id, "ro.build.version.release");
        let abi = adb_device_getprop(&adb, &id, "ro.product.cpu.abi");
        let perfetto = run_device_tool(
            &adb,
            "-s",
            &id,
            &["shell", "command -v perfetto"],
            Duration::from_secs(5),
        )
        .ok()
        .map(|(ok, out, _)| ok && !out.trim().is_empty())
        .unwrap_or(false);
        let available = perfetto;
        let detail = if perfetto {
            format!(
                "Android {version} · {abi} · perfetto 可用（adb -s {id}）"
            )
        } else {
            "设备已连接但未找到 perfetto 可执行文件，无法录制".to_string()
        };
        let name = if model.is_empty() {
            id.clone()
        } else {
            format!("{model}（Android {version}）")
        };
        out.push(MobileDevice {
            id: id.clone(),
            platform: DevicePlatform::Android,
            name,
            model,
            os_version: version,
            abi,
            available,
            detail,
        });
    }
    out
}

fn scan_harmony_devices() -> Vec<MobileDevice> {
    let Some(hdc) = find_tool("hdc") else {
        return Vec::new();
    };
    let (ok, out, _) = match run_tool(&hdc, &["list", "targets"], Duration::from_secs(8)) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    if !ok {
        return Vec::new();
    }
    let mut devices = Vec::new();
    for id in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if id == "[Empty]" || id == "Empty" {
            continue;
        }
        let model = run_device_tool(&hdc, "-t", id, &["shell", "param", "get", "const.product.model"], Duration::from_secs(5))
            .ok()
            .map(|(_, o, _)| o.trim().to_string())
            .filter(|s| !s.is_empty());
        let version = run_device_tool(&hdc, "-t", id, &["shell", "param", "get", "const.ohos.apiversion"], Duration::from_secs(5))
            .ok()
            .map(|(_, o, _)| o.trim().to_string())
            .unwrap_or_default();
        let product = run_device_tool(&hdc, "-t", id, &["shell", "param", "get", "const.product.name"], Duration::from_secs(5))
            .ok()
            .map(|(_, o, _)| o.trim().to_string())
            .unwrap_or_default();
        let hitrace = run_device_tool(
            &hdc,
            "-t",
            id,
            &["shell", "command -v hitrace"],
            Duration::from_secs(5),
        )
        .ok()
        .map(|(ok, o, _)| ok && !o.trim().is_empty())
        .unwrap_or(false);
        let model_s = model.unwrap_or_else(|| id.to_string());
        let detail = if hitrace {
            format!("HarmonyOS {version} · hitrace 可用（hdc -t {id}）")
        } else {
            "设备已连接但未找到 hitrace 可执行文件，无法录制".to_string()
        };
        devices.push(MobileDevice {
            id: id.to_string(),
            platform: DevicePlatform::Harmony,
            name: if product.is_empty() {
                model_s.clone()
            } else {
                format!("{product}（{model_s}）")
            },
            model: model_s,
            os_version: version,
            abi: String::new(),
            available: hitrace,
            detail,
        });
    }
    devices
}

/// 解析通用 `ps -A -o PID,NAME`（Android toybox 与 HarmonyOS toybox 输出格式兼容）。
pub fn parse_process_list(text: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut it = line.splitn(2, char::is_whitespace);
        let Some(pid_s) = it.next() else { continue };
        let Ok(pid) = pid_s.parse::<u32>() else { continue };
        let name = it.next().unwrap_or("").trim().to_string();
        if name.is_empty() {
            continue;
        }
        out.push((pid, name));
    }
    out
}

/// 查询 Android 设备的进程列表（adbd 仅可见自身 uid 能读取的进程；可通过 `ps -A -o PID,NAME` 获取）。
pub fn list_android_processes(adb: &Path, device_id: &str) -> Vec<(u32, String)> {
    // 优先使用 getprop ro.product 来识别，命令本身为 `ps -A -o PID,NAME`。
    if let Ok((ok, out, _)) = run_device_tool(
        adb,
        "-s",
        device_id,
        &["shell", "ps", "-A", "-o", "PID,NAME"],
        Duration::from_secs(8),
    ) {
        if ok {
            return parse_process_list(&out);
        }
    }
    Vec::new()
}

pub fn list_harmony_processes(hdc: &Path, device_id: &str) -> Vec<(u32, String)> {
    if let Ok((ok, out, _)) = run_device_tool(
        hdc,
        "-t",
        device_id,
        &["shell", "ps", "-A", "-o", "PID,NAME"],
        Duration::from_secs(8),
    ) {
        if ok {
            return parse_process_list(&out);
        }
    }
    Vec::new()
}

/// 生成唯一会话编号。
pub fn next_session_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    format!("{prefix}-{ts}-{}-{n}", std::process::id())
}

/// 平台字符串 -> 设备平台。
pub fn platform_of_str(s: &str) -> Option<DevicePlatform> {
    match s.trim().to_lowercase().as_str() {
        "android" => Some(DevicePlatform::Android),
        "harmony" | "harmonyos" | "ohos" | "openharmony" => Some(DevicePlatform::Harmony),
        _ => None,
    }
}

/// 一个可供 Android 录制使用的目标进程/包名软过滤（通过 atrace_apps 影响系统 atrace）。
pub fn normalize_atrace_app(app: &str) -> Option<String> {
    let t = app.trim();
    if t.is_empty() || t == "*" {
        return None;
    }
    Some(t.to_string())
}

pub type ProcessMap = HashMap<u32, String>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toybox_process_list() {
        let text = "  PID NAME\n    1 init\n 1234 com.example.app\n 9999 [kworker/0:1]\n";
        let list = parse_process_list(text);
        assert_eq!(list, vec![(1, "init".into()), (1234, "com.example.app".into()), (9999, "[kworker/0:1]".into())]);
    }

    #[test]
    fn parses_adb_devices_output() {
        let text = "List of devices attached\nemulator-5554\tdevice product:sdk_gphone64_arm64 model:sdk_gphone64_arm64 device:emu64a transport_id:1\nR58M123\tunauthorized\n\n";
        assert_eq!(parse_adb_devices_output(text), vec!["emulator-5554".to_string()]);
    }

    #[test]
    fn target_kind_prefix_parsing() {
        // 通过 recorder::target_kind 的逻辑验证前缀解析（设备工具模块本身不依赖 recorder 门面）。
        assert_eq!(platform_of_str("Android"), Some(DevicePlatform::Android));
        assert_eq!(platform_of_str("harmonyos"), Some(DevicePlatform::Harmony));
        assert_eq!(platform_of_str("macos"), None);
        assert_eq!(DevicePlatform::Android.extension(), "pftrace");
        assert_eq!(DevicePlatform::Harmony.extension(), "htrace");
    }

    #[test]
    fn find_tool_returns_matching_binary() {
        // 回归：find_tool("hdc") 曾把 ~/ENV/AndroidSdk/platform-tools/adb 当成 hdc 返回。
        for name in ["adb", "hdc"] {
            if let Some(p) = find_tool(name) {
                let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                let stem = fname.strip_suffix(".exe").unwrap_or(fname);
                assert_eq!(stem, name, "find_tool({name}) 返回了其他工具: {}", p.display());
            }
        }
    }
}
