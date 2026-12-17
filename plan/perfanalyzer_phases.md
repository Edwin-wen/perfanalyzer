# PerfAnalyzer 分阶段实施计划与验收文档

> 本文档对应修订后的 [`plan/perfanalyzer.md`](./perfanalyzer.md)，将客户端性能分析器拆解为 **Phase 0 ~ Phase 3** 共四个可独立验证的交付阶段，明确每个阶段的前置依赖、核心任务、关键技术风险验证（Spike）与验收标准（DoD）。

---

## 阶段总览

| 阶段 | 核心目标 | 覆盖范围 | 预计产出物 |
| :--- | :--- | :--- | :--- |
| **Phase 0** | 工程脚手架与基础契约 | Tauri v2 骨架、DuckDB Schema、Sidecar 验证、LLM 连通性 | 可运行的空白桌面端 + DuckDB 建表模块 + LLM 配置连通测试 |
| **Phase 1** | 双端核心数据引擎闭环 | Windows (`.etl`) + Android (`.pftrace`) 录制/解析/符号/5 个查询工具 | 真实 Trace 入库 `.duckdb` + 2KB 体检摘要 + CLI/Unit 测试验证 |
| **Phase 2** | AI 诊断工作台闭环 | 三栏 UI、导入进度、Vercel AI SDK v5 ReAct、`fullStream` 胶囊、导出 `.md` | 端到端“录制/导入 -> AI 多轮下钻排查 -> 导出报告”可用版本 |
| **Phase 3** | 对比模式与全端扩展发布 | 双文件对比、Linux / HarmonyOS / macOS 适配、稳定性与打包 | 全平台支持矩阵 + 安装包分发 + 回归测试报告 |

---

## Phase 0：工程脚手架与基础契约（第 1 周）

### 目标
在正式写重型解析器前，先把跨端构建、DuckDB 存储契约、Sidecar 调度与 LLM 请求通路跑通，消除环境与选型风险。

### 任务拆解
1. **初始化 Tauri v2 项目骨架**
   * 搭建 `src-tauri`（Rust）与 `src/`（React 18 + TypeScript + Vite + Tailwind CSS）。
   * 集成必备插件：`@tauri-apps/plugin-http`、`@tauri-apps/plugin-dialog`、`@tauri-apps/plugin-fs`、`@tauri-apps/plugin-store`。
   * 配置 `src-tauri/capabilities/` 权限白名单（允许 `http:default` 对用户配置域名发请求，以及允许 Sidecar 执行权限）。
2. **DuckDB 模块与 Schema 固化 (`src-tauri/src/storage/`)**
   * 引入 `duckdb` crate (`bundled` 特性)，实现 `TraceDbManager`：
     * 写模式建库与初始化 8 张核心表（`trace_meta`、`threads`、`spans`、`counters`、`thread_states`、`callstacks`、`cpu_samples`、`system_metrics`、`frame_janks`）。
     * 只读查询连接（`AccessMode::ReadOnly` + `SET enable_external_access = false`）。
   * 编写 `MockTraceBuilder` 测试工具，往 `.duckdb` 写入一份合成的卡顿测试数据（含同步嵌套 Span、异步 Span、阻塞切片与采样栈），供前端和 AI 工具提前联调。
3. **技术 Spike（风险前置验证）**
   * **Spike A（Sidecar）**：下载/放置 Perfetto 官方 `trace_processor_shell` 到 `src-tauri/binaries/`，验证 Tauri `externalBin` 打包与 Rust 启动子进程执行 SQL 查询。
   * **Spike B（LLM 通路）**：实现前端“模型设置弹窗”（`baseUrl` / `apiKey` / `model`），通过 `@ai-sdk/openai-compatible` + `tauriFetch` 发起一次流式测试问答，确认无 CORS 拦截。

### 验收标准 (DoD)
* `cargo tauri dev` 在开发机正常启动，Windows/macOS 编译无报错。
* 单元测试能创建 `.duckdb` 并成功执行 `get_trace_summary` 返回合法 2KB JSON。
* 设置页配置 DeepSeek / OpenAI 兼容接口点击“测试连接”可正常流式返回文本。

---

## Phase 1：Windows & Android 核心数据引擎闭环（第 2 ~ 4 周）

### 目标
打通最核心的两个平台（Windows 桌面端 + Android 移动端）从“设备录制 -> 异构解析 -> 符号还原 -> 入库 DuckDB -> 5 个 AI 工具查询”的完整后端链路。

### 任务拆解
1. **设备检测与可控录制模块 (`src-tauri/src/recorder/`)**
   * **通用进程检测**：定期扫描本机（Windows）及 `adb devices` 在线设备列表与进程列表。
   * **Windows `wpr.exe` 录制器**（`#[cfg(target_os = "windows")]`）：
     * 根据固定 GUID `{8E9F1A2B-1111-2222-3333-444455556666}` 动态生成 `.wprp` XML Profile（开启 `PerfMark` + `CPU`/`SampledProfile`/`CSwitch`/`FileIO`）。
     * 实现管理员权限校验；非管理员时弹窗引导或通过 `runas` 代理启停 `wpr.exe -start` / `-stop`。
   * **Android `adb` + `perfetto` 录制器**：
     * 构造包含 `atrace_apps`、`sched/sched_switch`、`sched/sched_waking`、`linux.process_stats` 及可选 `linux.perf` 的文本配置。
     * 通过 `perfetto --background` 启动并记录远程 PID；停止时发 `kill -INT`，并用 `adb exec-out cat` 拉取 `.pftrace`。
2. **Windows `.etl` 解析与符号还原 (`src-tauri/src/parser/etl.rs`)**
   * 基于 `ProcessTrace` + TDH（`#[cfg(target_os = "windows")]`）流式读取事件，并通过 Tauri `Channel` 推送解析进度：
     * 解析 `PerfMark` 自描述事件（注意 `Span` STOP 事件无名称字段，需按 `(pid, tid)` 栈顶配对）。
     * 解析内核事件：`Thread/CSwitch` -> `thread_states`，`PerfInfo/SampledProfile` + `StackWalk/Stack` -> `cpu_samples` + `callstacks`，`Image/Load` -> 模块表。
   * **符号还原**：接入 `DbgHelp.dll`（`SymInitializeW` / `SymLoadModuleExW` / `SymFromAddrW`），支持用户传入自定义 PDB 目录与 `_NT_SYMBOL_PATH`，未找到符号时回退 `module!0xoffset`。
   * **区间 CPU/Wait 归因**：结合 `thread_states` 对每个 `spans` 计算精确 `cpu_time_ms` 与 `wait_time_ms`。
3. **Android `.pftrace` 解析与符号还原 (`src-tauri/src/parser/perfetto.rs`)**
   * 启动 `trace_processor_shell` Sidecar 加载 `.pftrace`，通过标准化 SQL 视图提取：`slice`、`track`、`thread`、`process`、`thread_state`、`counter`、`perf_sample`、`stack_profile_frame` / `callsite`。
   * 支持可选 `unstripped .so` 目录配置，调用 `llvm-symbolizer` 对未符号化地址进行批量离线还原。
   * 派生指标入库：由 `Render/PresentFrame` 计算逐帧耗时生成 `frame_janks` 与 `fps`；由 `GPU/FrameGpuTimeUs` 聚合 `gpu_time_ms`。
4. **预计算体检单与 5 个 AI 查询 Command (`src-tauri/src/ai_tools.rs`)**
   * 实现 `get_trace_summary`（含 `has_sched_data` / `has_cpu_samples` 标志、全局指标、Top 10 打点、Top 5 热点函数、异常锚点列表）。
   * 实现 `analyze_time_window`、`get_span_breakdown`、`correlate_metric_spike`、`compare_traces`、`run_readonly_sql`。
   * 为每个接口添加 **SQL 安全校验（禁多语句/外部访问）** 与 **8KB 输出裁剪**。

### 验收标准 (DoD)
* 使用 `profiler_sdk` 编写的测试程序在 Windows 和 Android 上各录制 1 份真实 Trace（含人为构造的 Sleep 阻塞和 CPU 空转死循环）：
  * 导入过程可通过进度回调完成，生成 `.duckdb` 文件。
  * `get_trace_summary` 能准确列出卡顿锚点与热点。
  * 分别调用 5 个查询 Command，返回结构合法、大小 <= 8KB，且能准确区分出“CPU 密集卡顿”与“阻塞等待卡顿”。

---

## Phase 2：AI 诊断工作台前端闭环（第 5 ~ 6 周）

### 目标
完成三栏桌面端工作台，让用户可以在界面内完成“录制/导入 -> 查看体检指标 -> 一键触发 AI 多轮下钻诊断 -> 导出报告”的完整体验。

### 任务拆解
1. **左栏：设备、录制与文件管理**
   * 设备/平台选择器、目标进程/包名输入框、PDB / `.so` 符号目录配置入口。
   * “开始录制 / 停止录制”状态机（含录制计时器、取消与错误恢复）。
   * 本地 Trace 文件拖拽/选择导入，订阅 Tauri `Channel` 展示阶段进度条（如 *“正在解析 ETW 事件 64% -> 正在还原 PDB 符号 -> 生成体检摘要”*）。
   * 历史 `.duckdb` 分析记录列表：支持点击切换主文件，以及勾选第 2 个文件激活“对比模式”。
2. **中栏：全局体检卡片与异常锚点**
   * 展示关键指标卡片（平均/最低 FPS、掉帧次数、峰值 RSS、CPU 均值、采样/调度数据可用状态 Badge）。
   * 展示 Top 10 耗时打点与 Top 5 采样函数简表。
   * 异常时间锚点列表：每个锚点附 **`[让 AI 诊断此卡顿]`** 按钮，点击后自动拼装上下文 Prompt（含起止毫秒与线程名）发送给右栏 AI。
3. **右栏：AI 专家对话流与报告渲染**
   * 集成 Vercel AI SDK v5 (`streamText` + `stepCountIs(8)` + 5 个工具定义)。
   * 消费 `result.fullStream`，实现 **工具调用折叠胶囊组件**：
     * `start`：展示动态描述（如 *“正在分析 14200ms~14410ms 线程阻塞与调用栈...”*）。
     * `finish`：展示工具执行耗时，支持点击展开原始请求参数与返回的 JSON 证据。
     * `error`：明确报错但不中断对话崩溃。
   * 使用 `react-markdown` + `remark-gfm` + `rehype-highlight` 渲染诊断报告。
   * 实现 **`[导出为 Markdown 报告]`**（调用系统保存对话框写 `.md`）与 **`[打开本地报告]`** 内置阅读器弹窗。

### 验收标准 (DoD)
* 针对 Phase 1 录制的真实卡顿样本，在界面点击异常锚点的 `[让 AI 诊断此卡顿]` 按钮，AI 能自主发起 2~5 轮工具调用并给出准确的根因分析与代码建议。
* 勾选两份 Trace（优化前/后）提问“对比性能变化”，AI 能调用 `compareTraces` 并输出对比表格。
* 导出的 `.md` 报告在外部编辑器打开格式完整无乱码。

---

## Phase 3：全端扩展、稳定化与打包发布（第 7 ~ 8 周）

### 目标
补齐剩余 3 个平台（Linux、HarmonyOS、macOS/iOS）的录制与解析能力，完成极限大文件测试与跨平台发布打包。

### 任务拆解
1. **Linux 平台适配 (`src-tauri/src/recorder/linux.rs` & `parser/perfetto_linux.rs`) —— 已完成（本机验证范围见下）**
   * 录制支持：优先走 Perfetto `tracebox`（`linux.ftrace` sched_switch/sched_waking/ftrace/print + `linux.process_stats` + 有权限时 `linux.perf`），产出 `.pftrace`；无 tracebox 时降级 `trace-cmd record` + `perf record -k CLOCK_BOOTTIME`，导入 `.trace.dat` 时自动合并同目录 `.perf.data`；仅有 perf 权限时提供 `perf` 纯采样引擎。
   * 解析：独立 Linux 解析器 `parser/perfetto_linux.rs` 通过 `trace_processor_shell` 单条 SQL 提取 slice/counter/thread_state/perf_sample/callstack，`llvm-symbolizer` 按 Perfetto `LocalSymbolizer` 地址修正公式还原符号，缺失回退 `module+0xoffset`；支持 `.pftrace`、ftrace 文本、trace-cmd `.trace.dat`、`perf.data`（v59+）；按 metadata 自动识别 Android/Linux 形态。
   * 权限边界：ftrace 录制需要 root 或 tracefs 写权限；perf 采样需 root 或 `perf_event_paranoid <= 2`；无权限时 `get_device_info` / 录制接口返回明确原因，不静默失败。
   * 已完成测试：`cargo test --lib`（ELF 地址修正、CSV 解析、tracebox 配置、startup 命令等）、`cargo test --test e2e`（合成 ftrace 全链路 + PID/正则过滤 + 入库摘要 8KB）；可选真实 `callstack_sampling.pftrace`、AOSP `perf.data`（还原出 `GlobalFunc`/`CalledFunc`）与 tracebox `process_stats` 录制（非 root）。
   * 本机限制：当前环境 `perf_event_paranoid=4`、tracefs 仅 root 可写，未能以非 root 验证真实 ftrace/perf 录制；完整录制需在 root / 具备权限的环境复验。
2. **HarmonyOS 平台适配 (`src-tauri/src/recorder/harmony.rs` & `parser/htrace.rs`)**
   * 录制支持：`hdc` 封装 `hiprofiler_cmd`（或 `hitrace --trace_begin / --trace_dump / --trace_finish`），拉取 `.htrace`。
   * 解析支持：实现 `.htrace` 容器解析（提取 ftrace 文本/Protobuf 事件及 hiperf 栈）映射至标准化 DuckDB 表。
3. **macOS / iOS 平台适配（仅 macOS 宿主端）(`src-tauri/src/recorder/apple.rs` & `parser/xctrace.rs`)**
   * 录制支持：`#[cfg(target_os = "macos")]` 封装 `xcrun xctrace record`（含 `Time Profiler` 与 `Points of Interest`）。
   * 解析支持：调用 `xcrun xctrace export --toc` 与 `--xpath` 流式解析 XML 导出结果（提取 `os-signpost` 区间与 `time-profile` 符号化调用栈）写入 DuckDB。
   * 非 macOS 端 UI 做友好的能力不可用提示，支持打开在 macOS 上导出的 `.duckdb` 分析结果文件。
4. **性能压测与工程收口**
   * **大文件压测**：测试 1GB+ `.etl` / 500MB+ `.pftrace` 导入时的内存峰值（目标控制在 < 1.5GB）与导入耗时，验证 DuckDB 批量 `Appender` 写入优化。
   * **异常边界测试**：断连设备、无管理员权限、无 PDB 符号、LLM 返回异常/超长上下文截断、非法 SQL 注入拦截。
   * **构建发布**：配置 Windows (`.msi`/`.nsis`) 与 macOS (`.dmg`) 打包脚本，确保 `trace_processor_shell` Sidecar 随安装包正确签名与打包。

### 验收标准 (DoD)
* 6 端接入 `profiler_sdk` 的示例 Trace 均能在对应支持宿主端导入分析并产出诊断报告（`.duckdb` 文件可在任意端跨平台打开复查）。
* 1GB 级 Trace 导入不 OOM、不卡死 UI，可正常取消或完成入库。
* 全套自动化测试（Rust 单元测试 + SQL 安全注入测试 + 前端关键组件测试）通过，产出可安装桌面客户端。
