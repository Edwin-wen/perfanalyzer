# Tauri 桌面端性能分析器与 AI 诊断实施方案（修订版）

> 本文档与仓库中的 `profiler_sdk`（PerfMark 六端打点 SDK）配套，定义桌面端性能分析器 **PerfAnalyzer** 的整体架构、各端录制/解析链路、DuckDB 标准化数据模型、AI 诊断工具与前端交互方案。

---

## 1. 整体架构设计

采用 **“Rust 数据与设备引擎 + 平台原生/Sidecar 解析器 + DuckDB + React/TypeScript AI 交互层”** 的前后端分离架构：

* **职责边界**：不再开发复杂的多泳道时序波形图，核心归因分析交由大模型完成；前端专注**设备与录制控制、解析进度反馈、全局体检卡片、AI 流式对话、工具调用证据折叠展示及 Markdown 报告渲染/导出**。
* **AI 选型决策**：前端采用 **Vercel AI SDK v5 (`ai` + `@ai-sdk/openai-compatible` / `@ai-sdk/openai`)** 驱动 ReAct 循环（支持用户自定义 `baseUrl`、`apiKey` 与 `model`），通过 **`@tauri-apps/plugin-http` 的 `fetch` 代理网络请求以绕过 WebView CORS 限制**，并通过 Tauri `invoke` 呼叫 Rust 后端的 DuckDB 只读查询接口（避免在后端重复引入 Rig 等 Agent 框架，保持单向清晰调用链）。
* **平台能力边界**：本地解析器优先采用系统官方/轻量级稳定方案（Windows 使用 `ProcessTrace` + `DbgHelp`；Android/Linux 使用 Perfetto `trace_processor_shell` Sidecar；macOS/iOS `.trace` 仅在 macOS 宿主端通过 `xcrun xctrace export` 支持，不在非 macOS 平台上硬写私有格式解析器）。

```text
┌─────────────────────────────────────────────────────────────────────────┐
│ Tauri 前端 (React 18 + TypeScript + Tailwind CSS)                       │
│  ├── [设备与录制面板] ──▶ invoke("start_record" / "stop_record")         │
│  ├── [导入与进度监听] ──▶ invoke("import_trace", onProgressChannel)       │
│  ├── [全局体检与锚点] ──▶ 渲染 2KB Summary JSON + 一键发起 AI 诊断       │
│  ├── [AI 专家对话流]  ──▶ Vercel AI SDK v5 (via tauri-plugin-http fetch)│
│  │     └── 5 个诊断 Tools ──▶ invoke("analyze_time_window" 等)           │
│  └── [Markdown 报告]  ──▶ react-markdown + remark-gfm + 导出 .md         │
└────────────────────────────────────┬────────────────────────────────────┘
                                     │ Tauri IPC (JSON / Channel)
┌────────────────────────────────────▼────────────────────────────────────┐
│ Tauri Rust 后端                                                          │
│  ├── 1. Device Controller ：封装 wpr / adb perfetto / hdc / trace-cmd /  │
│  │                          xcrun xctrace（含权限校验与可控启停）       │
│  ├── 2. Trace ETL Engine  ：                                            │
│  │     ├── Windows (.etl)       : #[cfg(windows)] ProcessTrace + TDH    │
│  │     │                          + DbgHelp PDB 符号还原                 │
│  │     ├── Android/Linux (.pftrace): trace_processor_shell Sidecar      │
│  │     │                             + llvm-symbolizer 符号还原          │
│  │     ├── HarmonyOS (.htrace)  : hitrace/hiprofiler 适配器             │
│  │     └── Apple (.trace)       : #[cfg(macos)] xctrace export XML      │
│  ├── 3. DuckDB Storage    ：写入标准化表 + 调用栈去重 + 生成 2KB 体检摘要│
│  └── 4. AI Query Tools    ：ReadOnly 连接池 + 5 个只读查询 + Token 裁剪  │
└─────────────────────────────────────────────────────────────────────────┘
```

---

## 2. 技术栈清单

* **桌面框架**：Tauri v2（附加 `@tauri-apps/plugin-http`、`@tauri-apps/plugin-dialog`、`@tauri-apps/plugin-fs`、`@tauri-apps/plugin-store`）
* **前端技术栈**：React 18 + TypeScript + Vite + Tailwind CSS
* **前端 AI 与报告**：`ai` (`^5.0`)、`@ai-sdk/openai-compatible`、`@ai-sdk/openai`、`zod`、`react-markdown`、`remark-gfm`、`rehype-highlight`
* **后端核心库**：
  * `duckdb`（Rust crate `duckdb` `bundled` 模式，导入用读写连接，查询用 `AccessMode::ReadOnly` 并禁用外部文件/网络扩展）
  * `tokio`（异步子进程管理、设备录制生命周期控制、流式进度推送）
  * `windows` / `ferrisetw`（仅 `#[cfg(target_os = "windows")]` 编译：ETW `ProcessTrace` / TDH / `DbgHelp` 符号还原）
  * `trace_processor_shell`（Perfetto 官方 Sidecar 可执行文件，避免在 Rust 中用 `cxx` 静态编译百万行 Perfetto C++ 源码）

---

## 3. Tauri 后端实施方案

### 3.1 设备控制与录制模块 (`src-tauri/src/recorder/`)

通过 `tokio::process::Command` 封装各端原生录制命令，支持**可控启停（开始 -> 用户复现 -> 停止拉取）**，而非固定时长录制：

* **Windows (`wpr.exe`)**：
  * **动态生成 `.wprp` Profile**：`wpr.exe` 不支持直接在命令行附加自定义 GUID。录制前后端生成临时 `perfmark.wprp` XML，内置 `CPU` / `GPU` / `FileIO` 及 `profiler_sdk` 的固定 Provider（`Name="PerfMark"`，GUID `{8E9F1A2B-1111-2222-3333-444455556666}`，`Level="5"`），执行 `wpr.exe -start <tmp.wprp>!PerfAnalyzerProfile`。
  * **管理员权限检测与提权**：内核级 ETW 会话（`CSwitch`、`SampledProfile`、`FileIO`）需要管理员权限。启动前检测当前进程 Token 是否具备管理员权限；若无，通过 `ShellExecuteW("runas")` 拉起轻量提权录制 Helper 或提示用户授权。
  * **停止**：执行 `wpr.exe -stop <output.etl>`，随后清理临时 `.wprp`。
* **Android (`adb` + `perfetto`)**：
  * **配置文件**：下发包含 `linux.ftrace`（`atrace_categories`、`atrace_apps: ["<target_pkg>"]`、`sched/sched_switch`、`sched/sched_waking`）、`linux.process_stats`，以及在 Android 11+ 设备可选启用 `linux.perf`（采集用户态 CPU 调用栈采样）。
  * **可控启停与权限兼容**：使用 `adb shell perfetto --background -c - --txt -o /data/misc/perfetto-traces/<id>.pftrace` 获取并保存远程 `PID`；停止时执行 `adb shell kill -INT <PID>` 并轮询等待进程退出刷新缓冲；针对部分未 root 量产机 `adb pull` 受 SELinux 限制的问题，优先通过 `adb exec-out cat /data/misc/perfetto-traces/<id>.pftrace > local.pftrace` 回传后删除设备侧临时文件。
* **HarmonyOS (`hdc` + `hitrace` / `hiprofiler_cmd`)**：
  * 修正 `hitrace` 用法：`hitrace --trace_begin` 为环形缓存模式，结束时必须执行 `--trace_dump -o <remote_path>` 和 `--trace_finish` 才会落盘，再通过 `hdc file recv` 拉取。
  * 若需同时采集用户态 CPU 调用栈与业务打点，采用 `hiprofiler_cmd` 下发组合配置（`ftrace-plugin` + `hiperf-plugin`），产出统一的 `.htrace` 容器文件。
* **Linux (`perfetto` / `trace-cmd` + `perf`)** —— 已实现：
  * 独立 Linux 桌面端使用 Perfetto `tracebox`（`--background-wait --txt` + pbtxt，采集 `sched_switch`/`sched_waking`/`ftrace/print`、`process_stats` 与可选 `linux.perf`），停止后产出 `.pftrace`；无 tracebox 时降级 `trace-cmd record -e sched:sched_switch -e sched:sched_waking -e ftrace:print` 配合 `perf record -F 99 -g -k CLOCK_BOOTTIME`，导入 `.trace.dat` 时自动合并同目录 `.perf.data`。ftrace 需 root/tracefs 写权限，perf 需 root 或 `perf_event_paranoid <= 2`；另提供纯 perf 采样引擎。
* **iOS / macOS (`xcrun xctrace`)**：
  * **平台限制**：仅在 **macOS 宿主端**启用。调用 `xcrun xctrace record --template "Time Profiler" --instrument "Points of Interest" --attach <PID> --output output.trace`，确保同时录到 `os_signpost` 业务打点与 CPU 采样栈。在 Windows/Linux 宿主端该设备选项置灰并提示平台限制。

### 3.2 异构文件解析、符号还原与 DuckDB 标准化 Schema (`src-tauri/src/parser/`)

#### 3.2.1 `profiler_sdk` 事件对齐规范
解析器严格按照仓库 `profiler_sdk` 实际输出协议提取数据：
* **Windows ETW (`PerfMark` `{8E9F1A2B-1111-2222-3333-444455556666}`)**：
  * `Span` (`Opcode=1` START 携带 `Cat`/`Name`；`Opcode=2` STOP 无负载字段，按 `(pid, tid)` 栈顶配对计算时长)。
  * `AsyncSpan` (`Opcode=1`/`2` 携带 `Cat`/`Name`/`Cookie`)。
  * `Counter` (携带 `Cat`/`Name`/`Value`)。
* **Android / HarmonyOS / Linux**：提取 `[category] name` 格式的 Sync/Async 区间与 `Counter` 事件。
* **Apple Signpost**：按 `subsystem`（`app_name` 或 `com.company.app`）与 `category="PointsOfInterest"` 提取 `Span` / `AsyncSpan` / `Counter`。
* **帧与 GPU 约定**：识别 `category="Render", name="PresentFrame"` 作为逐帧时间基准；识别 `category="GPU", name="FrameGpuTimeUs"` 作为 GPU 帧耗时基准。

#### 3.2.2 符号还原策略
* **Windows**：利用 ETW `ImageLoad` 事件记录模块基址与 PDB Signature，通过 `DbgHelp.dll`（`SymInitializeW` / `SymLoadModuleExW` / `SymFromAddrW`）结合用户配置的本地 PDB 路径与 `_NT_SYMBOL_PATH` 还原；无 PDB 时降级为 `module.dll+0xoffset`，不阻塞入库。
* **Android / Linux / HarmonyOS**：支持配置 unstripped `.so` 符号目录，导入时调用 `llvm-symbolizer` 或 Perfetto `traceconv symbolize` 离线批量符号化。
* **macOS / iOS**：由 `xctrace export` 在 macOS 端利用本地 dSYM 自动符号化后导出。

#### 3.2.3 DuckDB 标准化 Schema
```sql
-- 0. Trace 元信息与解析上下文
CREATE TABLE trace_meta (
    key   VARCHAR PRIMARY KEY,
    value VARCHAR
);
-- 必存键：platform, app_name, cpu_cores, duration_ms, target_fps (默认 60),
--         has_sched_data ('true'|'false'), has_cpu_samples ('true'|'false'), source_file

-- 1. 进程与线程维表（解决同名线程冲突与主线程识别）
CREATE TABLE threads (
    pid          INTEGER,
    tid          INTEGER,
    process_name VARCHAR,
    thread_name  VARCHAR,
    is_main      BOOLEAN,
    PRIMARY KEY (pid, tid)
);

-- 2. 业务打点与区间表（支持同步嵌套与异步跨线程）
CREATE TABLE spans (
    span_id      BIGINT PRIMARY KEY,
    parent_id    BIGINT,          -- 同线程同步嵌套父节点；异步打点为 NULL
    pid          INTEGER,
    tid          INTEGER,
    span_type    VARCHAR,         -- 'sync' | 'async'
    cookie       BIGINT,          -- 异步 span 关联 ID，同步为 NULL
    category     VARCHAR,         -- 如 'Render', 'Network', 'IO'
    name         VARCHAR,         -- 如 'PresentFrame', 'ParseLargeDocument'
    thread_name  VARCHAR,         -- 冗余可读线程名，便于 AI 快速查询
    start_ms     DOUBLE,          -- 相对录制开始的毫秒数
    duration_ms  DOUBLE,          -- 总墙钟耗时
    cpu_time_ms  DOUBLE,          -- 仅当 has_sched_data=true 时由调度切片交集计算，否则 NULL
    wait_time_ms DOUBLE           -- 仅当 has_sched_data=true 时计算，否则 NULL（禁止用 duration 冒充阻塞）
);

-- 3. 自定义计数器表（对应 PROF_COUNTER，如 GPU 帧耗时、内存水位、队列积压）
CREATE TABLE counters (
    ts_ms    DOUBLE,
    pid      INTEGER,
    tid      INTEGER,
    category VARCHAR,
    name     VARCHAR,
    value    DOUBLE
);

-- 4. 线程调度与阻塞状态切片（用于准确区分 Running / Runnable / IO Wait）
CREATE TABLE thread_states (
    pid         INTEGER,
    tid         INTEGER,
    start_ms    DOUBLE,
    duration_ms DOUBLE,
    state       VARCHAR,          -- 'Running' | 'Runnable' | 'Blocked' | 'IO' | 'Sleep'
    wait_reason VARCHAR,          -- 平台原始等待原因（如 WrUserRequest / DiskIO / Futex）
    cpu_core    INTEGER
);

-- 5. 去重调用栈字典 + CPU 采样事件表（覆盖未插桩代码的瓶颈排查）
CREATE TABLE callstacks (
    stack_hash  BIGINT,
    depth       INTEGER,          -- 0 为栈顶（最内层热点函数）
    module_name VARCHAR,
    symbol_name VARCHAR,
    address     VARCHAR,
    PRIMARY KEY (stack_hash, depth)
);

CREATE TABLE cpu_samples (
    sample_id  BIGINT PRIMARY KEY,
    ts_ms      DOUBLE,
    pid        INTEGER,
    tid        INTEGER,
    cpu_core   INTEGER,
    weight     DOUBLE,            -- 采样权重（如 1.0 或实际周期 ms）
    stack_hash BIGINT
);

-- 6. 系统硬件指标时间序列（按 100ms 桶 + 进程聚合；缺失指标填 NULL）
CREATE TABLE system_metrics (
    bucket_ms       BIGINT,
    pid             INTEGER,
    process_cpu_pct DOUBLE,
    memory_rss_mb   DOUBLE,
    gpu_time_ms     DOUBLE,       -- 优先从 FrameGpuTimeUs/1000 聚合，缺失填 NULL
    fps             DOUBLE,       -- 优先从 PresentFrame 间隔派生，缺失填 NULL
    PRIMARY KEY (bucket_ms, pid)
);

-- 7. 异常卡顿帧记录表（按动态帧预算计算，而非写死 32ms）
CREATE TABLE frame_janks (
    frame_id       BIGINT PRIMARY KEY,
    pid            INTEGER,
    start_ms       DOUBLE,
    duration_ms    DOUBLE,
    budget_ms      DOUBLE,        -- 由 target_fps 计算（60Hz=16.67ms, 120Hz=8.33ms）
    dropped_frames DOUBLE,        -- GREATEST(0, duration_ms / budget_ms - 1)
    jank_level     VARCHAR        -- 'Moderate' (> 2 * budget_ms) / 'Severe' (> 6 * budget_ms 或 > 100ms)
);
```

### 3.3 预计算“全局性能体检单” (`get_trace_summary`)
导入 DuckDB 完成后关闭写连接，切换为只读连接执行聚合 SQL，生成 **1.5KB ~ 2KB 的 JSON 摘要**（并缓存进 `trace_meta`），作为 AI 对话的初始上下文：
* **基础与数据完备性**：目标平台、CPU 核数、录制总时长、目标帧率、**`has_sched_data` 与 `has_cpu_samples` 标志**（明确告知 AI 当前 Trace 是否具备调度态与调用栈数据，避免盲目下钻）。
* **全局指标**：平均/最低 FPS（缺失则标 `null`）、Moderate/Severe 掉帧次数、峰值 RSS 内存、平均进程 CPU。
* **Top 10 耗时业务打点**：按总耗时和 P95/Max 单次耗时排序，附带平均 `wait_time_ms` 占比。
* **Top 5 热点采样函数**（若 `has_cpu_samples=true`）：全局 CPU 采样命中率最高的函数，弥补未插桩区域盲区。
* **自动异常锚点列表**：如 `[14200ms - 14410ms] Severe Jank 210ms (MainThread)`，供中栏 UI 渲染快捷诊断按钮。

### 3.4 暴露给 AI 的 Tauri Commands (`src-tauri/src/ai_tools.rs`)
后端通过全局 `TraceDbManager`（以 `AccessMode::ReadOnly` 打开且执行 `SET enable_external_access = false`）暴露 **5 个高内聚只读查询命令**，所有返回 JSON 严格限制在 **8KB 以内**（超长自动 Top-K 截断并附 `truncated: true` 提示）：

1. `analyze_time_window(db_path, start_ms, end_ms, thread_name?, pid?)`：
   * 返回区间内 Top 20 耗时打点（含 `cpu_time_ms` / `wait_time_ms`）。
   * 聚合 `thread_states` 占比（Running vs Runnable 调度排队 vs IO/Blocked 等待原因 Top 3）。
   * 聚合 `cpu_samples` + `callstacks` 的 Top 10 热点调用栈（含折叠后完整路径）。
2. `get_span_breakdown(db_path, span_name, category?)`：
   * 返回该打点的调用次数、P50/P95/P99/Max 耗时、最慢 3 次实例的 `(pid, tid, start_ms, duration_ms)`，以及通过 `parent_id` 聚合的 Top 10 子打点耗时占比。
3. `correlate_metric_spike(db_path, metric_type, window_ms?)`：
   * 定位 `cpu`、`memory`、`fps` 或 `gpu` 的异常拐点（峰值或骤降点），关联前后默认 `[-1000ms, +500ms]`（覆盖延迟触发的前置原因）内的 `spans`、`counters` 与热点采样栈。
4. `compare_traces(baseline_db, target_db)`：
   * 对齐两份性能文件的同 `(category, name)` 打点及核心全局指标，返回 P95/Avg 耗时变化超过 10% 或绝对差值 > 2ms 的回归/优化 Delta 列表，以及新增/消失的采样热点对比。
5. `run_readonly_sql(db_path, sql)`：
   * 兜底只读查询接口。后端强校验：禁止多语句分号 `;`、只允许 `SELECT` 或 `WITH ... SELECT` 开头、禁用文件/网络扩展，并在外层包裹 `SELECT * FROM (<sql>) AS _q LIMIT 50`（避免用户 SQL 已带 `LIMIT` 或 `ORDER BY` 时直接拼接导致语法报错）。

---

## 4. Tauri 前端实施方案 (React + Vercel AI SDK v5)

### 4.1 接入自定义 `baseUrl` / `apiKey`、CORS 代理与全流式 Tool 调用
* **API Key 安全持久化**：通过 `@tauri-apps/plugin-store` 保存配置；界面支持配置 `baseUrl`、`apiKey`、`model` 与接口协议模式（`openai-compatible` Chat Completions / `openai` Responses）。
* **绕过 CORS 限制**：使用 `@tauri-apps/plugin-http` 提供的 `fetch` 传入 Provider，让底层 Rust 网络栈代发 LLM 请求，解决 `tauri://localhost` 跨域被拦截问题。
* **完整注册 5 个 Tools 与 `fullStream` 消费**：

```typescript
import { createOpenAICompatible } from '@ai-sdk/openai-compatible';
import { streamText, tool, stepCountIs } from 'ai';
import { fetch as tauriFetch } from '@tauri-apps/plugin-http';
import { z } from 'zod';
import { invoke } from '@tauri-apps/api/core';

export type ToolEvent =
  | { phase: 'start'; toolCallId: string; toolName: string; args: unknown }
  | { phase: 'finish'; toolCallId: string; toolName: string; result: unknown }
  | { phase: 'error'; toolCallId: string; toolName: string; error: string };

export async function askPerformanceAI(
  config: { baseUrl: string; apiKey: string; model: string },
  dbPath: string,
  compareDbPath: string | null,
  summaryJson: string,
  messages: any[],
  onChunk: (text: string) => void,
  onToolEvent: (ev: ToolEvent) => void
) {
  // 使用 openai-compatible 走标准 /chat/completions，兼容 DeepSeek/Qwen/Ollama/OpenAI 代理
  const provider = createOpenAICompatible({
    name: 'custom-llm',
    baseURL: config.baseUrl,
    apiKey: config.apiKey,
    fetch: tauriFetch,
  });

  const result = streamText({
    model: provider(config.model),
    system: `你是一名资深的客户端底层性能优化专家。
当前主分析文件的全局体检摘要如下：
${summaryJson}
${compareDbPath ? `\n当前处于【双文件对比模式】，已挂载基准/对比文件，可按需调用 compareTraces。` : ''}

分析准则：
1. 严格基于工具返回的真实数据回答，严禁编造函数名、耗时或指标。
2. 若摘要中 has_sched_data=false 或 has_cpu_samples=false，不得强行臆测线程阻塞或未采样函数，需明确说明数据边界。
3. 遇到具体卡顿时间点或指标异常时，主动调用工具下钻，区分“CPU 计算密集（Running + 高采样命中）”、“调度抢占排队（Runnable 占比高）”与“I/O/锁阻塞（Blocked/WaitReason）”。
4. 输出结构化 Markdown 报告，包含【现象定位】、【证据链】、【底层根因】和【可执行优化建议】。`,
    messages,
    stopWhen: stepCountIs(8),
    tools: {
      analyzeTimeWindow: tool({
        description: '分析指定时间窗口内的线程调度状态、阻塞原因、业务打点及热点 CPU 调用栈',
        inputSchema: z.object({
          start_ms: z.number().describe('起始时间(毫秒)'),
          end_ms: z.number().describe('结束时间(毫秒)'),
          thread_name: z.string().optional().describe('可选线程名过滤，如 MainThread'),
          pid: z.number().int().optional().describe('可选进程 ID 过滤'),
        }),
        execute: async (args) => invoke('analyze_time_window', { dbPath, ...args }),
      }),
      getSpanBreakdown: tool({
        description: '拆解某个具体业务打点(PROF_SCOPE)的 P50/P95/Max 分布与内部子调用树',
        inputSchema: z.object({
          span_name: z.string().describe('打点名称'),
          category: z.string().optional().describe('可选打点分类'),
        }),
        execute: async (args) => invoke('get_span_breakdown', { dbPath, ...args }),
      }),
      correlateMetricSpike: tool({
        description: '定位 CPU、内存、FPS 或 GPU 异常拐点，并关联前后窗口的业务事件与采样栈',
        inputSchema: z.object({
          metric_type: z.enum(['cpu', 'memory', 'fps', 'gpu']),
          window_ms: z.number().optional().describe('前后关联窗口宽度，默认 1000ms'),
        }),
        execute: async (args) => invoke('correlate_metric_spike', { dbPath, ...args }),
      }),
      compareTraces: tool({
        description: '对比当前主 Trace 与对比 Trace 的打点耗时 Delta 及热点变化',
        inputSchema: z.object({}),
        execute: async () => {
          if (!compareDbPath) {
            return { error: '当前未选中第二个对比文件，请提示用户在左侧栏勾选对比 Trace。' };
          }
          return invoke('compare_traces', { baselineDb: compareDbPath, targetDb: dbPath });
        },
      }),
      runReadonlySql: tool({
        description: '兜底只读 DuckDB SQL 查询（仅支持单条 SELECT/WITH，自动限制最多返回 50 行）',
        inputSchema: z.object({
          sql: z.string().describe('只读 SELECT 查询语句'),
        }),
        execute: async (args) => invoke('run_readonly_sql', { dbPath, ...args }),
      }),
    },
  });

  // 使用 fullStream 统一捕获文本流、工具调用起止态和工具返回证据
  for await (const part of result.fullStream) {
    if (part.type === 'text-delta') {
      onChunk(part.text);
    } else if (part.type === 'tool-call') {
      onToolEvent({
        phase: 'start',
        toolCallId: part.toolCallId,
        toolName: part.toolName,
        args: part.input,
      });
    } else if (part.type === 'tool-result') {
      onToolEvent({
        phase: 'finish',
        toolCallId: part.toolCallId,
        toolName: part.toolName,
        result: part.output,
      });
    } else if (part.type === 'tool-error') {
      onToolEvent({
        phase: 'error',
        toolCallId: part.toolCallId,
        toolName: part.toolName,
        error: String(part.error),
      });
    }
  }
}
```

### 4.2 界面布局与交互细节
1. **三栏极简工作台**：
   * **左栏（设备、录制与历史记录）**：显示已连接设备（含权限/平台可用性状态提示）、目标进程/包名输入框与“开始/停止录制”按钮；支持直接拖入本地 `.etl` / `.pftrace` / `.htrace` / `.trace` 文件，通过 Tauri `Channel` 展示解析进度条；下方列出历史 `.duckdb` 记录，支持勾选主文件 + 对比文件进入对比模式。
   * **中栏（全局体检卡片与异常锚点）**：展示解析后的核心指标卡片（平均/最低 FPS、严重掉帧数、峰值内存、Top 热点采样函数），并在每个“异常时间锚点”旁放置 **`[让 AI 诊断此卡顿]`** 按钮，一键注入时间区间 Prompt 触发分析。
   * **右栏（AI 专家对话与报告流）**：
     * **工具调用折叠胶囊**：基于 `onToolEvent` 状态机，实时展示 *运行中（spinner）-> 已完成（展示工具耗时与可展开原始 JSON 证据）-> 错误（红色告警）*。
     * **Markdown 报告渲染与导出**：使用 `react-markdown` + `remark-gfm` + `rehype-highlight` 渲染；提供 **`[导出为 Markdown 报告]`**（`@tauri-apps/plugin-dialog` + `plugin-fs` 保存 `.md`）与 **`[打开本地报告]`** 预览视图。

---

## 5. 分阶段落地里程碑（概要）

> 详细的任务拆解、技术验证点（Spike）与验收标准（DoD）见 `plan/perfanalyzer_phases.md`。

* **Phase 0（工程脚手架与 DuckDB Schema 定型）**：初始化 Tauri v2 + React + Rust 工作区，完成 DuckDB 标准化 Schema、只读连接池、`trace_processor_shell` Sidecar 集成及前端 LLM 设置页（验证 `plugin-http` 连通性）。
* **Phase 1（Windows `.etl` 与 Android `.pftrace` 数据闭环）**：实现 Windows WPR 录制 + `ProcessTrace` + `DbgHelp` 符号解析，以及 Android `adb perfetto` 录制 + `trace_processor_shell` 导入，跑通 `get_trace_summary` 与 5 个诊断查询接口。
* **Phase 2（AI 诊断工作台闭环）**：实现三栏 UI、异常锚点快捷诊断、Vercel AI SDK v5 `fullStream` 多轮 ReAct 问答、工具折叠证据胶囊与 Markdown 报告导出。
* **Phase 3（双 Trace 对比与剩余端扩展）**：补齐 `compare_traces` 完整对比流、Linux（`perfetto` / `trace-cmd`）、HarmonyOS（`hitrace` / `hiprofiler_cmd`）及 macOS 宿主侧 `xctrace export` 适配，并完成端到端真实业务场景压测与打包发布。
