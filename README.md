# PerfAnalyzer

客户端性能分析器（Tauri v2 + React + Rust + DuckDB）。本版本 **仅实现并验证 Windows 平台 ETL 录制与分析闭环**，其他平台（Android/Linux/HarmonyOS/Apple）保留了界面提示与代码边界，暂不启用。

详细使用说明见 [使用文档.md](./使用文档.md)。

## 功能一览

* **Windows ETW 录制**：原生 `StartTraceW/EnableTraceEx2/TraceSetInformation` 启动双会话（`NT Kernel Logger` 内核会话：Process/Thread/CSwitch/SampledProfile/StackWalk/ImageLoad；`PerfAnalyzer_PerfMark` 用户会话：订阅 `profiler_sdk` 的 PerfMark Provider），停止后用 `xperf -merge` 合并为单个 `.etl`；若未找到 xperf 则自动保留两份 ETL，由解析器一并读取。需要管理员权限。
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

环境要求：Windows 10/11 x64、Rust stable（项目使用 1.100+ 编译验证）、Node.js 18+、WebView2、管理员权限（录制内核 ETW 需要）。

```powershell
npm install
npm run tauri dev        # 开发运行
npm run tauri build      # 打包（NSIS）
```

仅前端构建：`npm run build`；仅后端检查：`cd src-tauri && cargo check`。

## 录制与导入流程

1. 以管理员身份运行 PerfAnalyzer（界面会显示管理员/ETW 状态）。
2. 左侧选择目标进程（可选“不指定进程”全系统录制），点击“开始录制”。
3. 运行待测程序并通过 `profiler_sdk` 业务打点（见 `examples/windows-sdk-client/`）。
4. 点击“停止录制”，得到 `*.merged.etl`（或 kernel/user 两份 ETL），点击“导入此 ETL”。
5. 必要时在导入前配置本地 PDB 目录并设置目标 FPS，解析完成后查看体检摘要与异常锚点。
6. 右侧配置模型（OpenAI 兼容接口，如 `https://api.deepseek.com/v1`、`deepseek-chat`），点击异常锚点“让 AI 诊断此卡顿”。

## 测试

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

Windows profiler_sdk 测试客户端示例见 `examples/windows-sdk-client/`。

## 目录结构

```text
plan/                       需求与分阶段文档
profiler_sdk/               六端打点 SDK（已有）
examples/windows-sdk-client/ Windows 测试客户端源码
src/                        React 前端（三栏工作台、AI 流式诊断、报告）
src-tauri/                  Tauri Rust 后端
  src/recorder/windows.rs   Windows ETW 录制器
  src/parser/etw_windows.rs ETL 解析与 DbgHelp 符号还原
  src/storage/              DuckDB schema/写入/摘要与 5 个查询工具
  src/mock.rs               合成示例 Trace
  tests/                    后端测试
```

## 说明与限制

* 本版本仅支持 Windows `.etl`；非 Windows 平台与 Android/Linux/HarmonyOS/Apple 录制在界面置灰或返回明确提示。
* 录制前若系统已有其它工具创建的 `NT Kernel Logger` 会话，程序会尝试停止并重试一次；仍失败时请关闭冲突工具（如 WPR/xperf/WPA 实时录制）后重试。
* 在部分环境（如 WPR 报 `Cannot change thread mode after it is set`）下 `wpr.exe` 无法正常启停，因此本实现改用原生 ETW API 双会话 + `xperf -merge`，该路径已在 Windows 10 19045 上验证通过。
* 未采集到调度（CSwitch）或 CPU 采样数据时，摘要会在 `dataNotes` 明确标注，AI 系统提示要求模型不得臆测缺失维度。
