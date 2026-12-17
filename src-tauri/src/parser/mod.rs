#[cfg(windows)]
pub mod etw_windows;

#[cfg(target_os = "macos")]
pub mod xctrace;

/// Android / HarmonyOS Trace（.pftrace / .htrace / .ftrace）统一解析器（跨平台）。
pub mod perfetto;

/// Linux 桌面端 Trace（Perfetto / ftrace 文本 / trace-cmd / perf.data）解析器：
/// 独立于 Android/HarmonyOS 解析器，提供 `perf.data`、`llvm-symbolizer` 地址修正与
/// ELF `PT_LOAD` 符号还原等 Linux 特有能力，跨平台可用（解析本身不依赖宿主 OS）。
pub mod perfetto_linux;
