# Apple SDK 测试客户端

`main.cpp` 使用 `profiler_sdk` 的 Apple 后端（`os_signpost` Points of Interest）产生测试打点：

- 同步 Span：`Render:PresentFrame`、`Parse:ParseLargeDocument`、`IO:SleepBlocked`
- 异步 Span：`Async:DecodeImage`（cookie 42）
- Counter：`GPU:FrameGpuTimeUs`、`Memory:RssMb`
- 短暂 CPU 忙等（`BusyWaitMs`）便于在 Time Profiler 采样与热点函数中看到业务符号

客户端默认运行 60 秒，录制时由 PerfAnalyzer 的「停止录制」发送 SIGINT 结束（无需 `--short` 参数）。

## 编译

宿主 macOS：

```bash
clang++ -std=c++17 -O1 -g -I profiler_sdk/include \
  -o /tmp/perfmark_apple_client \
  examples/apple-sdk-client/main.cpp \
  profiler_sdk/src/profiler_core.cpp \
  profiler_sdk/src/backend_apple.mm \
  -framework Foundation
```

iOS 模拟器（arm64，iOS 18.2）：

```bash
xcrun -sdk iphonesimulator clang++ -std=c++17 -O1 -g \
  -target arm64-apple-ios18.2-simulator \
  -I profiler_sdk/include \
  -o /tmp/perfmark_sim_client \
  examples/apple-sdk-client/main.cpp \
  profiler_sdk/src/profiler_core.cpp \
  profiler_sdk/src/backend_apple.mm \
  -framework Foundation
```

## 运行

宿主：

```bash
/tmp/perfmark_apple_client
```

模拟器（先用 `xcrun simctl list devices booted` 找到已启动的 UDID）：

```bash
xcrun simctl spawn <UDID> /tmp/perfmark_sim_client
```

在 PerfAnalyzer 中录制模拟器时，先在「目标进程」列表选中该 App 的宿主进程（如 `perfmark_sim_client`），目标设备选对应的模拟器；也可以用 `PA_TEST_SIM_UDID` / `PA_TEST_SIM_CLIENT` 跑端到端测试。
