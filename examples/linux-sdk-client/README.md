# Linux profiler_sdk 测试客户端

Linux 后端通过 `/sys/kernel/tracing/trace_marker`（或 `/sys/kernel/debug/tracing/trace_marker`）
写入与 Android atrace 兼容的文本协议：

| 事件 | trace_marker 文本 |
| --- | --- |
| Sync Span | `B|<pid>|[Category] Name` / `E|<pid>` |
| Async Span | `S|<pid>|[Category] Name|<cookie>` / `F|<pid>|[Category] Name|<cookie>` |
| Counter | `C|<pid>|[Category] Name|<value>`（无 category 时为 `C|<pid>|Name|<value>`） |

PerfAnalyzer 的 Perfetto 解析器会把 `[Category] Name` 拆分为 `category` 与 `name`，
并把 `C` 事件映射到 `counters` 表；`[GPU] FrameGpuTimeUs` 与 `[Memory] RssMb`
分别用于 `gpu_time_ms` 与 `memory_rss_mb` 指标。

## 构建

```bash
cmake -S profiler_sdk -B build-profiler-sdk -DCMAKE_BUILD_TYPE=Release
cmake --build build-profiler-sdk
g++ -std=c++17 -O2 -I profiler_sdk/include examples/linux-sdk-client/main.cpp \
    build-profiler-sdk/libprofiler_sdk.a -lpthread -o perfmark_client
```

也可以直接用 `-DBUILD_SHARED_LIBS=ON` 生成 `libprofiler_sdk.so` 后链接。

## 运行（需 tracefs 写权限，通常为 root）

```bash
# 1) 以 root 启动 PerfAnalyzer 并在界面开始录制；或手动启动 tracebox：
sudo ./tracebox --background-wait --txt -c perf.pbtxt -o /tmp/rec.pftrace
# 2) 运行客户端，复现业务负载
./perfmark_client
# 3) 停止录制后把 /tmp/rec.pftrace 拖入 PerfAnalyzer 导入
```

非 root 且无法写入 tracefs 时，SDK 的写入会被内核拒绝/静默忽略，需要调整权限或使用 root
（或仅在具备 `perf_event_paranoid <= 2` 时使用 `perf` 引擎做纯采样）。
