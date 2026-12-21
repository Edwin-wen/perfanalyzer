# Electron PC 三端性能打点示例

`examples/demo/pc/` 是一个最小的 Electron 桌面应用，通过 N-API 原生模块调用仓库内 `profiler_sdk`，在
Windows / macOS / Linux 三端使用同一套代码打点：

- 主进程（`main.js`）：`Launch/AppStart`、`Window/CreateWindow`、`Memory/RssMb`、`Main/FramesDone`
- 渲染进程（preload + `renderer/renderer.js`）：`Launch/RendererStart`、`Render/PresentFrame`（30+ 帧/秒循环）、
  `Parse/ParseDocument`、`IO/SleepBlocked`、`Async/DecodeImage`、`GPU/FrameGpuTimeUs`、`Memory/RssMb`
- 渲染进程启动后运行 **5 秒**（`PC_DEMO_DURATION_MS` 可调整），随后自动退出；设置 `PC_DEMO_KEEP_OPEN=1` 可保持窗口不退出。

## 目录

```text
examples/demo/pc/
  main.js                Electron 主进程（窗口 + 启动 Span）
  preload.js             隔离环境 preload，初始化 renderer 侧 SDK 并暴露 window.pcDemo
  renderer/index.html    简单 UI
  renderer/renderer.js   5 秒帧循环性能负载与打点
  perf-sdk.js            N-API 原生模块加载封装
  native/profiler_node.cc N-API 桥接（init/shutdown/beginSync/endSync/beginAsync/endAsync/counter）
  binding.gyp            node-gyp 构建配置（按 OS 选择 profiler_sdk 后端）
  record_demo.sh         Linux 一键录制（tracebox）+ 导入测试脚本
```

## 构建（三端通用）

要求：Node.js 20+、npm；各平台 C++ 工具链（Linux: `make`/`g++`/`python3`；macOS: Xcode Command Line Tools；Windows: Visual Studio Build Tools C++ 工作负载 + Python）。

```bash
cd examples/demo/pc
npm install                  # 安装 electron / node-gyp（存在 binding.gyp 时 npm 会自动运行 node-gyp）
npm run build:native         # 显式重建原生模块（可选；产物 build/Release/profiler_node.node）
npm start                    # 启动 Electron 应用，约 5 秒后自动退出
```

原生模块使用 N-API（`NAPI_VERSION=8`）稳定 ABI，不需要 `electron-rebuild`。`binding.gyp` 自动选择后端：

| 平台 | profiler_sdk 后端 | 录制/采集方式 |
| --- | --- | --- |
| Linux | `backend_linux.cpp`（写 `trace_marker` atrace 文本） | Perfetto `tracebox`（`linux.ftrace` + `process_stats` + 可选 `linux.perf`） |
| Windows | `backend_win_etw.cpp`（PerfMark ETW Provider，GUID 与 PerfAnalyzer 一致） | PerfAnalyzer Windows 原生 ETW 录制 |
| macOS | `backend_apple.mm`（os_signpost PointsOfInterest） | PerfAnalyzer macOS xctrace + `log stream` 录制 |

Linux 无图形显示环境可使用 `xvfb-run -a npm start`，或运行脚本自动处理；若 Electron 报 sandbox 错误，使用 `--no-sandbox`（`npm run start:linux`）。

## Linux：一键录制启动 + 5 秒并导入

先准备 Perfetto 工具与项目依赖：

```bash
scripts/fetch-perfetto.sh
examples/demo/pc/record_demo.sh /tmp/pc-demo.pftrace --import
```

脚本行为：

1. 启动 `tracebox --background-wait --txt`，配置包含：
   - `linux.ftrace`：`sched/sched_switch`、`sched/sched_waking`、`ftrace/print`（有 tracefs 写权限时）
   - `linux.process_stats`：全进程内存/线程统计
   - `linux.perf`：99Hz 用户态调用栈采样，`scope.target_cmdline: "electron"`（有 perf 权限时）
2. 启动 Electron demo 并等待其自动退出（启动 + 5 秒负载）
3. 停止 `tracebox` 并校验生成非空 `.pftrace`
4. `--import`：运行 `cargo test --test e2e optional_real_pftrace_parse` 解析写入 DuckDB 并打印摘要

权限说明：

- 当前用户具备 tracefs 写权限（通常为 root，或已开放 `/sys/kernel/tracing` + `perf_event_paranoid <= 2`）时，可录制到 SDK 业务 Span/Counter、线程调度与 CPU 采样；脚本会额外设置 `PA_TEST_EXPECT_PC_DEMO=1` 校验 `Launch/AppStart`、`Render/PresentFrame`、`Parse/ParseDocument`、`IO/SleepBlocked`、`Async/DecodeImage`、`GPU/FrameGpuTimeUs`、`Memory/RssMb`。
- 非 root 且无 tracefs 权限时自动降级为 `process_stats-only`（仅进程/内存统计），仍会生成合法 `.pftrace` 并验证录制 → 导入 → DuckDB/摘要链路，但不会包含业务 Span/调度/采样。完整录制请以 root 运行：
  ```bash
  sudo examples/demo/pc/record_demo.sh /tmp/pc-demo-full.pftrace --import
  ```
  sudo 下脚本会：以 root 运行 tracebox/Electron（SDK 需要写 tracefs），但把 `npm` / `cargo` 构建与导入测试切回原用户执行（避免 `cargo` 不在 root PATH、以及 target 目录出现 root 属主文件），并把生成的 `.pftrace` 设为可读（0644）。Electron 以 root 运行时可能打印 D-Bus / X11 授权 / GPU 进程告警，这些在本环境中非致命，demo 仍会完成 268 帧并按预期自动退出；脚本成功时默认不输出 Electron stderr，设 `PC_DEMO_VERBOSE=1` 可查看全部日志。录制器对 Electron 加了 `--no-sandbox --disable-gpu` 以降低 root 下的环境噪声。

手动导入已有文件（或使用 PerfAnalyzer GUI 导入）：

```bash
PA_TRACE_PROCESSOR="$PWD/src-tauri/binaries/trace_processor_shell" \
PA_TEST_PFTFILE=/tmp/pc-demo.pftrace \
cargo test --manifest-path src-tauri/Cargo.toml --test e2e optional_real_pftrace_parse -- --nocapture
```

## Windows / macOS 录制说明

其他平台编译时先在对应平台执行 `npm install && npm run build:native`，再使用 PerfAnalyzer 对应原生录制器采集：

- **Windows**：以管理员运行 PerfAnalyzer，选择 Windows ETW 引擎，先点击「开始录制」，然后运行 `npm start`（或把启动命令设为对应命令行）；等待 demo 约 5 秒后自动退出，停止录制，导入生成的 `.etl`。PerfMark Provider 由 Electron 主进程与 renderer 进程共同写入 ETW。
- **macOS**：选择本机 macOS（host），可先点击「开始录制」（xctrace `--all-processes` + signpost `log stream`），再在终端运行 `npm start`；等待 demo 自动退出后停止录制并导入 `.trace`。也可把 Electron 可执行文件路径作为启动命令交给 xctrace `--launch`（路径含空格时建议用 `/bin/sh -c` 形式）。

预期能看到的打点与 Linux 一致：`Launch/AppStart`、`Window/CreateWindow`、`Render/PresentFrame`、`Parse/ParseDocument`、`IO/SleepBlocked`、`Async/DecodeImage` 以及 `GPU/FrameGpuTimeUs`、`Memory/RssMb` 计数器。

## 说明

- 录制时 SDK 在每个 Electron 进程（main / renderer）中独立 `init`；Linux 通过 `trace_marker` 的 pid 区分进程，Windows 通过 ETW Provider 全局采集，macOS 通过 `os_signpost` subsystem `PcDemo` 写入统一日志。
- 5 秒负载循环使用 `setTimeout(8ms)` + 8ms `Render/PresentFrame` 忙等 + 2ms `Parse/ParseDocument` 忙等，约 270 帧；同时在第 1.5 秒打开 100ms 的异步 `Async/DecodeImage`（cookie 42），第 2.5 秒插入 120ms `IO/SleepBlocked`，便于覆盖各类 Span/线程状态。
- 帧循环中的 `GPU/FrameGpuTimeUs` 取当前 JS 帧耗时（微秒），`Memory/RssMb` 取 renderer 进程 RSS。
