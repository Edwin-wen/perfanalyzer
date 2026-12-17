# PerfAnalyzer

客户端性能分析器（Tauri v2 + React + Rust + DuckDB）。支持 **Windows ETW（`.etl`）** 与 **macOS / iOS 模拟器（xcrun xctrace `.trace`）** 的录制、解析、入库与 AI 诊断闭环；Android/Linux/HarmonyOS 保留了界面提示与代码边界，暂未启用。

详细使用说明见 [使用文档.md](./使用文档.md)。

## 平台支持矩阵

| 平台 / 目标 | 录制 | 解析 | 说明 |
| --- | --- | --- | --- |
| Windows 桌面 | ✅ 原生 ETW 双会话 + `xperf -merge` | ✅ `.etl`（DbgHelp 符号化） | 需要管理员权限 |
| macOS 宿主 | ✅ `xcrun xctrace record`（Time Profiler + Points of Interest；单进程目标附加 Thread State Trace）+ `log stream` | ✅ `.trace`（`xcrun xctrace export` + `atos` 符号化） | `xctrace` 需安装 Xcode / Command Line Tools |
| iOS 模拟器 | ✅ 宿主 `--all-processes` + `xcrun simctl spawn <UDID> log stream` | ✅ `.trace`（平台记为 `ios`，按目标宿主进程过滤） | 不启用 Thread State Trace（`--all-processes` 与 TST 在模拟器运行时会导致 trace 无法导出）；需先启动 App 并在进程列表选中其宿主进程 |
| iOS 物理真机 | ⚠️ 已预留 `--device <UDID>` 代码路径 | ✅ 可导入 `.trace` | **未连接真机验证**；离线设备在目标下拉框中置灰 |
| 其他平台 | ❌ | ❌ | 界面与后端返回明确提示 |

## 功能一览

* **Windows ETW 录制**：原生 `StartTraceW/EnableTraceEx2/TraceSetInformation` 启动双会话（`NT Kernel Logger` 内核会话：Process/Thread/CSwitch/SampledProfile/StackWalk/ImageLoad；`PerfAnalyzer_PerfMark` 用户会话：订阅 `profiler_sdk` 的 PerfMark Provider），停止后用 `xperf -merge` 合并为单个 `.etl`；若未找到 xperf 则自动保留两份 ETL，由解析器一并读取。需要管理员权限。
* **macOS / iOS 模拟器录制（Apple）**：`xcrun xctrace record --template 'Time Profiler' --instrument 'Points of Interest' [--instrument 'Thread State Trace'] --output <session>.trace`，同时用宿主 `log stream --style ndjson --signpost --predicate 'category == "PointsOfInterest"'`（模拟器：`xcrun simctl spawn <UDID> log stream ...`）采集 signpost 到同名 `<session>.signposts.ndjson`，并写 `<session>.record.json` sidecar（目标 pid/平台/日志路径）。停止录制向 xctrace 发送 SIGINT 等待写盘。`xctrace` 因本机统一日志系统异常可能以退出码 2 结束，但 `.trace` 仍有效，录制器以 `Trace1.run` 是否生成判定成败。
* **Apple Trace 解析与符号化**：`xcrun xctrace export` 导出 ToC、`time-profile`、`thread-state`、`os-signpost` 表；解析 `<session>.signposts.ndjson`（或 trace 内 `os-signpost` 表）还原同步/异步 Span 与 Counter；对十六进制帧按 binary 的 path/arch/load-addr 调用 `xcrun atos` 批量符号化，缺失二进制时回退 `模块+偏移`。线程状态来自 Thread State Trace（非内核 CSwitch），无 TST 时 CPU% 由采样权重估算。
* **ETL 解析与符号还原**：`ProcessTrace` + 回调解析 PerfMark `Span`/`AsyncSpan`/`Counter`、CSwitch 线程状态、SampledProfile 采样与 StackWalk 栈、ImageLoad 模块；通过 `DbgHelp`（`SymInitializeW`/`SymLoadModuleExW`/`SymFromAddrW`）结合本地 PDB 目录与 `_NT_SYMBOL_PATH` 还原符号，缺失时回退 `module+0xoffset`。
* **DuckDB 标准化入库**：`trace_meta`、`threads`、`spans`、`counters`、`thread_states`、`callstacks`、`cpu_samples`、`system_metrics`、`frame_janks` 共 9 张表，导入完成生成并缓存 2KB 体检摘要 JSON。
* **5 个只读 AI 诊断工具**（全部输出限制在 8KB 以内）：
  * `analyze_time_window`：区间内慢 Span、线程状态占比与等待原因 Top3、Top 10 采样调用栈。
  * `get_span_breakdown`：单个 Span 的 P50/P95/P99/Max、最慢实例与子 Span 占比。
  * `correlate_metric_spike`：CPU/内存/FPS/GPU 异常拐点前后关联 Span、Counter 与调用栈。
  * `compare_traces`：两份 Trace 的 Span 耗时 Delta 与热点函数变化。
  * `run_readonly_sql`：只读 DuckDB SQL 兜底（禁多语句/写操作/外部文件访问，外层包 `LIMIT 50`）。
* **React 三栏 AI 诊断工作台**：设备与录制、进程选择、ETL 拖拽/选择导入（进度 Channel）、PDB 目录配置、历史记录与对比模式；全局体检卡片与异常锚点一键诊断；基于 Vercel AI SDK v5 的自定义 `baseUrl`/`apiKey`/`model` 多步工具调用，`fullStream` 驱动工具调用折叠胶囊，Markdown 诊断报告渲染、导出与本地打开。
* **合成示例数据**：界面可一键生成 Mock Trace（包含 Sleep 阻塞卡顿、CPU 计算卡顿、异步 Span、计数器、采样栈），无真实录制时也可联调界面与 AI。

## 快速开始

Windows 环境要求：Windows 10/11 x64、Rust stable（项目使用 1.100+ 编译验证）、Node.js 18+、WebView2、管理员权限（录制内核 ETW 需要）。

```powershell
npm install
npm run tauri dev        # 开发运行
npm run tauri build      # 打包（NSIS）
```

macOS 环境要求：macOS 13+（在 macOS 26.5 arm64 / Xcode 26.8 上验证）、Xcode 或 Command Line Tools（提供 `xcrun xctrace`）、Rust stable、Node.js 18+。

```bash
npm install
npm run tauri dev        # 开发运行（需先启动 Vite dev server）
npm run tauri build      # 打包（macOS 平台配置：tauri.macos.conf.json，输出 .app + .dmg）
```

仅前端构建：`npm run build`；仅后端检查：`cd src-tauri && cargo check`。

## macOS / Apple 使用说明

### 录制（macOS 宿主）

1. 在「设备环境」确认 `xctrace` 显示可用；未安装 Xcode / Command Line Tools 时无法录制。
2. 「录制目标」选择 `本机 macOS`。可选填「启动命令」，例如 `/tmp/perfmark_apple_client`——录制器会用 `xctrace record --launch -- <argv>` 托管启动（简单路径命令自动 exec；含 shell 元字符的命令经 `/bin/sh -c` 执行）；不填则按「目标进程」的 PID `--attach`，未选进程则 `--all-processes`。
3. 点击「开始录制」/「停止录制」，得到 `<session>.trace` 录制包及同目录 `<session>.signposts.ndjson`、`<session>.record.json`、`<session>.xctrace.log`。默认存放在应用数据目录的 `traces/recordings`，可在录制区指定绝对路径。
4. 点击「导入此 Trace」（或拖入 `.trace` 目录）解析。

### 录制（iOS 模拟器）

本机实测模拟器 `--device <UDID>` 会挂起、`--attach <宿主 pid>` 会报 `Cannot find process for provided pid`，且 `--all-processes` 叠加 Thread State Trace 会导致 dylib 重叠使 trace 无法导出。因此模拟器录制采用：

- 宿主 `xcrun xctrace record --template 'Time Profiler' --instrument 'Points of Interest' --all-processes --output <session>.trace`
- `xcrun simctl spawn <UDID> log stream --style ndjson --signpost --predicate 'category == "PointsOfInterest"'` 写入 `<session>.signposts.ndjson`
- 先启动模拟器并在模拟器内运行 App（例如 `xcrun simctl spawn <UDID> /tmp/perfmark_sim_client`），在左栏「目标进程」列表选中该 App 的宿主进程（命令行即二进制路径，不要选 `simctl spawn` 包装进程）；「录制目标」选 `iPhone ...（模拟器）`。解析时 `record.json` 的 `targetPid` 与 `targetPlatform=ios` 会自动聚焦该进程并把平台标为 iOS。

### 解析外部 `.trace`

- 在「导入 Trace」点击「选择目录」选中 `.trace` 目录，或直接把 `.trace` 拖入窗口，填写目标帧率后「导入并分析」。
- 解析器依次执行：`xctrace export --toc` 读取设备/起止时间/表结构 → 导出 `time-profile`、`thread-state`（若存在）→ 读取同名 `.signposts.ndjson`（或 sidecar 的 `signpostLog`，或 trace 内 `os-signpost` 表）→ 按目标 PID / 进程名正则过滤 → 对保留样本的十六进制帧调用 `xcrun atos -arch <arch> -o <path> -l <load-addr> <addr...>` 批量符号化 → 写入 DuckDB 并生成摘要。
- 若 trace 没有伴随 `.signposts.ndjson` 且 trace 内 `os-signpost` 表为空，解析仍会保留 Time Profiler 采样/热点与 Thread State Trace，notes 会说明 Span/Counter 为空及原因。可用环境变量或直接放置与 trace 同目录同名的 `<stem>.signposts.ndjson`。

### 已知限制（已验证）

- 开发机统一日志系统异常（`log show` 报 `The specified URL did not refer to a valid log archive`，`/var/db/diagnostics` 不存在）：`xctrace record` 总是报该错误并以退出码 2 结束，但 `.trace` 仍正常保存；trace 内 `os-signpost`/`os-log` 表为空，因此 signpost 数据依赖 `log stream` 写入的 `.signposts.ndjson`。`log stream` 本身在本机工作正常。
- `xcrun xctrace symbolicate` 无法对无 dSYM 的 trace 重新符号化（`No dSYMs were found`），因此解析器改为自行调用 `atos`；共享缓存中不存在的系统库（如 `/usr/lib/system/libsystem_m.dylib`）无法用 `-o` 读取，回退为 `模块+0xoffset`。
- Thread State Trace 提供 Running/Runnable/Blocked/Preempted/Idle 等切片，**没有** Windows 内核 CSwitch 的 `waitReason`；Blocked 的 `wait_reason` 为空。全系统/模拟器录制不含 TST，`hasSchedData=false`，CPU% 由采样权重估算并在 notes 说明。
- 物理 iOS 设备（`xcrun xctrace --device <UDID>`）**未连接真机验证**；目标下拉框会列出设备并按配对/隧道状态置灰不可用项。
- 本机模拟器录制 time-profile 对 `perfmark_sim_client` 采样数较少（采样只捕获到少量主线程样本），但 signpost Span/Counter、采样样本、热点函数与 atos 符号化端到端验证通过。

## 录制与导入流程

1. 以管理员身份运行 PerfAnalyzer（界面会显示管理员/ETW 状态）。
2. 左侧选择目标进程（可选“不指定进程”全系统录制），点击“开始录制”。
3. 运行待测程序并通过 `profiler_sdk` 业务打点（见 `examples/windows-sdk-client/`）。
4. 点击“停止录制”，得到 `*.merged.etl`（或 kernel/user 两份 ETL），点击“导入此 ETL”。
5. 必要时在导入前配置本地 PDB 目录并设置目标 FPS，解析完成后查看体检摘要与异常锚点。
6. 右侧配置模型（OpenAI 兼容接口，如 `https://api.deepseek.com/v1`、`deepseek-chat`），点击异常锚点“让 AI 诊断此卡顿”。

## 测试

Windows：

```powershell
cd src-tauri
cargo test --test e2e                     # Mock 闭环 + 安全校验 + 8KB 裁剪
# 可选：真实 ETL 解析测试
$env:PA_TEST_ETL = 'D:\path\to\trace.etl'
cargo test --test e2e optional_real_etl_parse -- --nocapture
# 可选：真实录制端到端测试（需管理员 + 编译好的 profiler_sdk 客户端）
$env:PA_TEST_CLIENT = 'D:\path\to\perfmark_client.exe'
cargo test --test recorder_e2e -- --nocapture
```

macOS（应用目录内命令）：

```bash
cd src-tauri
cargo test                                  # 单元测试 + Mock 闭环 + Apple 存储/工具测试
# 可选：解析已有 .trace（可再指定 PA_TEST_XCTRACE_SIGNPOSTS）
PA_TEST_XCTRACE=/path/to/record.trace cargo test --test apple_e2e optional_real_xctrace_parse -- --nocapture
# 可选：宿主录制端到端（需先编译示例客户端，见 examples/apple-sdk-client/README.md）
PA_TEST_APPLE_CLIENT=/tmp/perfmark_apple_client cargo test --test apple_e2e optional_host_recording_e2e -- --nocapture
# 可选：iOS 模拟器录制端到端（需已启动的模拟器 UDID）
PA_TEST_SIM_UDID=54A021FD-0982-4B0E-AAA5-74356CFC4267 PA_TEST_SIM_CLIENT=/tmp/perfmark_sim_client \
  cargo test --test apple_e2e optional_simulator_recording_e2e -- --nocapture
```

Windows profiler_sdk 测试客户端示例见 `examples/windows-sdk-client/`；Apple 测试客户端见 `examples/apple-sdk-client/`。

## 目录结构

```text
plan/                       需求与分阶段文档
profiler_sdk/               六端打点 SDK（已有）
examples/windows-sdk-client/ Windows 测试客户端源码
examples/apple-sdk-client/  Apple（macOS/iOS 模拟器）测试客户端源码
src/                        React 前端（三栏工作台、AI 流式诊断、报告）
src-tauri/                  Tauri Rust 后端
  src/recorder/mod.rs       平台录制器门面
  src/recorder/windows.rs   Windows ETW 录制器
  src/recorder/apple.rs     macOS / iOS 模拟器 xctrace 录制器
  src/parser/etw_windows.rs ETL 解析与 DbgHelp 符号还原
  src/parser/xctrace.rs     .trace 解析（xctrace export / signpost / atos 符号化）
  src/storage/              DuckDB schema/写入/摘要与 5 个查询工具
  src/mock.rs               合成示例 Trace
  tests/                    后端测试
```

## 说明与限制

* 平台支持范围见上方矩阵：Windows `.etl` 与 macOS/iOS 模拟器 `.trace` 已验证；iOS 物理真机录制未验证；Android/Linux/HarmonyOS 未启用。
* 录制前若系统已有其它工具创建的 `NT Kernel Logger` 会话，程序会尝试停止并重试一次；仍失败时请关闭冲突工具（如 WPR/xperf/WPA 实时录制）后重试。
* 在部分环境（如 WPR 报 `Cannot change thread mode after it is set`）下 `wpr.exe` 无法正常启停，因此本实现改用原生 ETW API 双会话 + `xperf -merge`，该路径已在 Windows 10 19045 上验证通过。
* 未采集到调度（CSwitch）或 CPU 采样数据时，摘要会在 `dataNotes` 明确标注，AI 系统提示要求模型不得臆测缺失维度。
