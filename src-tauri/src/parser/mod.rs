#[cfg(windows)]
pub mod etw_windows;

#[cfg(target_os = "macos")]
pub mod xctrace;

/// Android / HarmonyOS Trace（.pftrace / .htrace / .ftrace）统一解析器（跨平台）。
pub mod perfetto;
