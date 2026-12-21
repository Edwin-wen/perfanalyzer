# Linux 性能打点示例

`main.cpp` 使用 `profiler_sdk` 的 Linux 后端（写 `/sys/kernel/tracing/trace_marker`，atrace 兼容文本协议）产生业务打点：

- 同步 Span：`Launch:AppLaunch`、`Config:LoadSettings`、`Render:PresentFrame`（30 帧）、`Parse:ParseDocument`（30 帧）、`IO:SleepBlocked`
- 异步 Span：`Async:DecodeImage`（cookie 42）
- Counter：`GPU:FrameGpuTimeUs`、`Memory:RssMb`
- 循环末尾有一段 CPU 空转，便于在 `linux.perf` 采样中看到热点

## 构建

在 perfanalyzer 仓库根目录执行：

```bash
g++ -std=c++17 -O1 -g -I profiler_sdk/include \
  -o /tmp/linux-demo examples/linux-demo/main.cpp \
  profiler_sdk/src/profiler_core.cpp profiler_sdk/src/backend_linux.cpp -lpthread
```

也可以参照 `examples/linux-sdk-client/README.md` 用 CMake 构建 `profiler_sdk` 静态库后链接。

## 一键录制并导入测试

先准备 Perfetto 工具（`tracebox` / `trace_processor_shell`）：

```bash
scripts/fetch-perfetto.sh
examples/linux-demo/run_demo.sh /tmp/linux-demo.pftrace --import
```

脚本会编译并运行 demo，用 `tracebox --background-wait --txt` 录制 `/tmp/linux-demo.pftrace`，然后调用
`src-tauri/tests/e2e.rs` 的 `optional_real_pftrace_parse` 将文件解析写入 DuckDB 并打印体检摘要。

权限说明：

- **root / tracefs 可写**：使用 `linux.ftrace`（`sched_switch`、`sched_waking`、`ftrace/print`）+ `linux.process_stats`，在 `perf_event_paranoid <= 2` 时追加 `linux.perf`，可录到业务 Span/Counter、线程调度与 CPU 采样（热点函数）。
- **非 root 且无 tracefs 权限**：脚本自动降级为 `process_stats-only` 配置，仍可生成合法 `.pftrace` 并验证“录制 → 导入 → 摘要”链路，但文件不含业务 Span/调度/采样。需要完整业务打点请以 root 运行（如 `sudo examples/linux-demo/run_demo.sh /tmp/linux-demo.pftrace --import`），或按 README 为 tracefs 授权后重试。

## 手动录制

```bash
# 1) 从 PerfAnalyzer 界面开始录制（Linux 宿主，选择「Perfetto tracebox」或自动）
#    启动命令填 /tmp/linux-demo；或直接使用上面的 run_demo.sh 脚本
# 2) 录制完成后点击「导入此 Trace」，或命令行：
PA_TRACE_PROCESSOR="$PWD/src-tauri/binaries/trace_processor_shell" \
PA_TEST_PFTFILE=/tmp/linux-demo.pftrace \
cargo test --manifest-path src-tauri/Cargo.toml --test e2e optional_real_pftrace_parse -- --nocapture
```

导入后可在 PerfAnalyzer 中看到 `Render/PresentFrame`、`Parse/ParseDocument`、`IO/SleepBlocked`、`Async/DecodeImage`、GPU/内存计数器；在具备 perf 权限时还能看到 CPU 采样热点函数。
