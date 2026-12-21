# macOS 性能打点示例

`main.cpp` 使用 `profiler_sdk` 的 Apple 后端（`os_signpost` Points of Interest）产生业务打点：

- 同步 Span：`Launch:AppLaunch`、`Config:LoadSettings`、`Render:PresentFrame`（30 帧）、`Parse:ParseDocument`（30 帧）、`IO:SleepBlocked`
- 异步 Span：`Async:DecodeImage`
- Counter：`GPU:FrameGpuTimeUs`、`Memory:RssMb`

## 编译

在 perfanalyzer 仓库根目录执行：

```bash
clang++ -std=c++17 -O1 -g -I profiler_sdk/include \
  -o /tmp/mac-demo examples/mac-demo/main.cpp \
  profiler_sdk/src/profiler_core.cpp profiler_sdk/src/backend_apple.mm \
  -framework Foundation
```

## 运行与录制

直接运行：

```bash
/tmp/mac-demo
```

在 PerfAnalyzer 中录制时：

1. 录制目标选择本机 macOS（`host`）
2. 启动命令填写 `/tmp/mac-demo`
3. 引擎选择 `xctrace`
4. 点击「开始录制」，等待 demo 运行结束（约 6 秒）后「停止录制」

PerfAnalyzer 会用 `xcrun xctrace record --template 'Time Profiler' --instrument 'Points of Interest' --instrument 'Thread State Trace' --launch -- /tmp/mac-demo` 录制 `.trace`，同时用宿主 `log stream --signpost` 采集 `PointsOfInterest` signpost 日志（同名 `.signposts.ndjson`）。导入 `.trace` 后可在 PerfAnalyzer 中看到上述业务 Span、Counter 与 CPU 采样热点。
