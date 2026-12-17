#[cfg(windows)]
pub mod etw_windows;

#[cfg(target_os = "macos")]
pub mod xctrace;
