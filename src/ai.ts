import { streamText, tool, stepCountIs } from 'ai';
import type { ModelMessage, Tool } from 'ai';
import { createOpenAICompatible } from '@ai-sdk/openai-compatible';
import { createOpenAI } from '@ai-sdk/openai';
import { z } from 'zod';
import { fetch as tauriFetch } from '@tauri-apps/plugin-http';
import { api, errText } from './api';
import type { LlmConfig, TraceSummary } from './types';

/* ------------------------------------------------------------------ */
/* Provider construction                                               */
/* ------------------------------------------------------------------ */

/**
 * Tauri's plugin-http fetch avoids CORS restrictions inside the WebView.
 * Cast because its signature is structurally compatible with fetch.
 */
const tauriFetchCompat = tauriFetch as unknown as typeof globalThis.fetch;

export function createProvider(config: LlmConfig) {
  if (config.protocol === 'openai-responses' || config.protocol === 'openai-chat') {
    return createOpenAI({
      name: 'custom-llm',
      baseURL: config.baseUrl,
      apiKey: config.apiKey,
      fetch: tauriFetchCompat,
    });
  }
  return createOpenAICompatible({
    name: 'custom-llm',
    baseURL: config.baseUrl,
    apiKey: config.apiKey,
    fetch: tauriFetchCompat,
  });
}

export function resolveModel(config: LlmConfig) {
  if (config.protocol === 'openai-responses') {
    // OpenAI Responses API (/responses)
    return createOpenAI({
      name: 'custom-llm',
      baseURL: config.baseUrl,
      apiKey: config.apiKey,
      fetch: tauriFetchCompat,
    })(config.model);
  }
  if (config.protocol === 'openai-chat') {
    // OpenAI Chat Completions API (/chat/completions)
    return createOpenAI({
      name: 'custom-llm',
      baseURL: config.baseUrl,
      apiKey: config.apiKey,
      fetch: tauriFetchCompat,
    }).chat(config.model);
  }
  return createOpenAICompatible({
    name: 'custom-llm',
    baseURL: config.baseUrl,
    apiKey: config.apiKey,
    fetch: tauriFetchCompat,
  })(config.model);
}

/** 读取网关提供的模型列表（GET {baseUrl}/models）。 */
export async function fetchModelList(config: Pick<LlmConfig, 'baseUrl' | 'apiKey'>): Promise<string[]> {
  const base = config.baseUrl.trim().replace(/\/+$/, '');
  const res = await tauriFetch(`${base}/models`, {
    method: 'GET',
    headers: {
      Authorization: `Bearer ${config.apiKey.trim()}`,
    },
  });
  if (!res.ok) {
    let body = '';
    try {
      body = await res.text();
    } catch {
      // ignore
    }
    throw new Error(`获取模型列表失败 HTTP ${res.status}${body ? `: ${body.slice(0, 200)}` : ''}`);
  }
  const data = (await res.json()) as unknown;
  const list = Array.isArray((data as { data?: unknown[] })?.data)
    ? ((data as { data: Array<{ id?: unknown }> }).data)
    : [];
  return list
    .map((item) => (typeof item?.id === 'string' ? item.id : ''))
    .filter((id) => id.length > 0);
}

export function getModelId(config: LlmConfig): string {
  const provider = resolveModel(config) as unknown as { modelId?: string };
  return provider?.modelId || config.model;
}

export function isConfigComplete(config: LlmConfig | null): boolean {
  return !!config && !!config.baseUrl.trim() && !!config.apiKey.trim() && !!config.model.trim();
}

/* ------------------------------------------------------------------ */
/* Tools                                                               */
/* ------------------------------------------------------------------ */

function buildTools(dbPath: string, compareDbPath: string | null) {
  return {
    analyzeTimeWindow: tool({
      description:
        '分析指定时间窗口 [start_ms, end_ms] 内的 UI 帧、Span、调度（Running/Runnable/Blocked）与 CPU 采样，返回卡顿归因、线程活动、热点调用栈与等待原因。dbPath 已自动注入，无需传入。用于对某个卡顿区间或整段 Trace 做下钻。',
      inputSchema: z.object({
        start_ms: z.number().describe('窗口起始时间（毫秒，相对 Trace 起点）'),
        end_ms: z.number().describe('窗口结束时间（毫秒，相对 Trace 起点）'),
        thread_name: z.string().optional().describe('可选：限定线程名，例如 MainThread'),
        pid: z.number().int().optional().describe('可选：限定进程 PID'),
      }),
      execute: async (args: { start_ms: number; end_ms: number; thread_name?: string; pid?: number }) => {
        try {
          return await api.analyzeTimeWindow({
            dbPath,
            startMs: args.start_ms,
            endMs: args.end_ms,
            threadName: args.thread_name,
            pid: args.pid,
          });
        } catch (e) {
          return { error: `analyze_time_window 调用失败：${errText(e)}` };
        }
      },
    }),

    getSpanBreakdown: tool({
      description:
        '获取某个 Span 的分段耗时拆解（内部子阶段、等待、IO、锁等耗时分布），用于解释某个 Span 为什么慢。dbPath 已自动注入，无需传入。',
      inputSchema: z.object({
        span_name: z.string().describe('Span 名称（通常来自摘要 topSpans 或 analyzeTimeWindow 的结果）'),
        category: z.string().optional().describe('可选：Span 类别'),
      }),
      execute: async (args: { span_name: string; category?: string }) => {
        try {
          return await api.getSpanBreakdown({
            dbPath,
            spanName: args.span_name,
            category: args.category,
          });
        } catch (e) {
          return { error: `get_span_breakdown 调用失败：${errText(e)}` };
        }
      },
    }),

    correlateMetricSpike: tool({
      description:
        '将某个指标（CPU / 内存 / FPS / GPU）的尖峰或异常时间点与 Trace 中的事件、Span、线程活动做关联分析，找出该指标异常期间发生了什么。dbPath 已自动注入，无需传入。',
      inputSchema: z.object({
        metric_type: z.enum(['cpu', 'memory', 'fps', 'gpu']).describe('指标类型'),
        window_ms: z.number().optional().describe('可选：关联分析窗口大小（毫秒）'),
      }),
      execute: async (args: { metric_type: 'cpu' | 'memory' | 'fps' | 'gpu'; window_ms?: number }) => {
        try {
          return await api.correlateMetricSpike({
            dbPath,
            metricType: args.metric_type,
            windowMs: args.window_ms,
          });
        } catch (e) {
          return { error: `correlate_metric_spike 调用失败：${errText(e)}` };
        }
      },
    }),

    compareTraces: tool({
      description:
        '对比两个 Trace（baseline 对比文件 vs 当前主 Trace），返回指标、热点 Span、函数等差异。仅当用户在左侧栏勾选了对比 Trace 时可用；dbPath 与对比文件路径已自动注入，无需传入。',
      inputSchema: z.object({}),
      execute: async () => {
        if (!compareDbPath) {
          return { error: '当前未选中第二个对比文件，请提示用户在左侧栏勾选对比 Trace。' };
        }
        try {
          return await api.compareTraces({ baselineDb: compareDbPath, targetDb: dbPath });
        } catch (e) {
          return { error: `compare_traces 调用失败：${errText(e)}` };
        }
      },
    }),

    runReadonlySql: tool({
      description:
        '在当前 Trace 的 DuckDB 数据库上执行只读 SQL（仅允许 SELECT / WITH 等读取语句），用于验证假设、查询原始表。dbPath 已自动注入，无需传入。请先通过 analyzeTimeWindow 等工具了解表结构，避免查询不存在的表。',
      inputSchema: z.object({
        sql: z.string().describe('只读 SQL 查询语句（SELECT / WITH ...）'),
      }),
      execute: async (args: { sql: string }) => {
        try {
          return await api.runReadonlySql({ dbPath, sql: args.sql });
        } catch (e) {
          return { error: `run_readonly_sql 调用失败：${errText(e)}` };
        }
      },
    }),
  } satisfies Record<string, Tool>;
}

export type PerfTools = ReturnType<typeof buildTools>;

/* ------------------------------------------------------------------ */
/* System prompt                                                       */
/* ------------------------------------------------------------------ */

export interface PromptContext {
  summary: TraceSummary | null;
  mainFileLabel: string | null;
  compareDbPath: string | null;
  compareFileLabel: string | null;
}

export function buildSystemPrompt(ctx: PromptContext): string {
  const summaryJson = ctx.summary ? JSON.stringify(ctx.summary, null, 2) : '（无摘要数据）';
  const compareLine = ctx.compareDbPath
    ? `当前处于对比模式：已在左侧勾选对比 Trace「${ctx.compareFileLabel || ctx.compareDbPath}」。当用户询问差异、回归或变慢原因时，优先调用 compareTraces 工具（baseline = 对比 Trace，target = 当前主 Trace）。`
    : '当前未选择对比 Trace（非对比模式）。若用户要求对比，请提示用户在左侧栏勾选对比 Trace；此时 compareTraces 工具会返回错误提示。';

  return `你是 PerfAnalyzer 的性能分析专家，擅长分析 Linux Perfetto（tracebox ftrace/atrace/perf、trace-cmd + perf；trace_processor_shell SQL + llvm-symbolizer 符号化）、Windows ETW / WPR / xperf、macOS xcrun xctrace（Time Profiler + Points of Interest + Thread State Trace，支持 macOS 宿主与 iOS 模拟器录制）、Android Perfetto（adb + perfetto，atrace 业务打点 + sched + linux.perf 采样）与 HarmonyOS hitrace（hdc + hitrace，ftrace 文本 sched + trace_marker）采集的应用 Trace（UI 帧、Span、线程状态、CPU 采样、内存、GPU）。

## 当前 Trace 摘要（JSON）
\`\`\`json
${summaryJson}
\`\`\`

当前主 Trace：${ctx.mainFileLabel || '（未知）'}
${compareLine}

## 数据边界（必须遵守）
- hasSchedData 表示是否存在线程状态/调度数据：Windows 来自内核 CSwitch（含 waitReason）；macOS/iOS 来自 xcrun xctrace 的 Thread State Trace（Running/Runnable/Blocked 等切片，无具体 waitReason）；Android/Linux 来自 perfetto 的 linux.ftrace sched/sched_switch（Linux 宿主映射为 Running/Runnable/Blocked/Sleep，readiness/IO 状态见 wait_reason，CPU 密集度按 Running 占比）；HarmonyOS 来自 hitrace sched_switch。全系统/模拟器录制可能不含 Thread State Trace。
- hasCpuSamples 表示是否存在 CPU 采样数据（函数级样本与调用栈）；Apple .trace 来自 Time Profiler 采样（经 atos 或「模块+偏移」回退符号化）；Android 来自 perfetto 配置中的 linux.perf（perf_sample，经 llvm-symbolizer 符号化，失败时回退「模块+偏移」）；HarmonyOS hitrace 当前不含 CPU 采样（hasCpuSamples=false），热点函数需结合 Span 与调度数据推断。
- Android Trace 的业务 Span 来自 atrace：同步 Span 名称形如「[Category] Name」（来自 thread_execution 切片，可嵌套 parent_id），异步 Span 来自 atrace_async_slice（cookie 为异步 id）；Counter 来自 trace_marker 的 C|pid|name|value（FrameGpuTimeUs 归为 GPU、RssMb 归为 Memory，其余归为 Custom，atrace 的 C 事件不带 category）。若 Android Trace 的 dataNotes 提示未找到 Render/PresentFrame 打点，则 FPS 与卡顿帧为空，不得臆测。
- HarmonyOS Trace 来自 hitrace 的 ftrace 文本：业务 Span 为 HiTrace/atrace 写入 trace_marker 的 B/E（同步）与 S/F（异步），名称带 [Category] Name 形式；Counter 为 C|pid|name|value；Hitrace 文本没有 cmdline，进程名回退取主线程名（tid==pid）或注册线程的 comm。系统 HiTrace 事件（带 [traceId,...]# 前缀）在解析时按噪声过滤，业务打点以 [Category] Name 为准。
- Apple Trace 的业务 Span/Counter 来自 os-signpost（Points of Interest）日志（.signposts.ndjson 或 trace 内 os-signpost 表）；若 dataNotes 提示未找到 signpost 数据，Span/Counter/帧率可能为空，此时不得臆测打点或帧率。
- 如果某项数据不可用（false），必须明确说明结论受该数据缺失限制，绝不可凭空推断不存在的调度或采样细节。
- 所有结论必须严格基于工具返回的真实数据或摘要中的真实数值。工具报错或数据缺失时如实说明，不要编造数字、函数名或时间区间。

## 分析方法（必须区分三类耗时）
- CPU 计算耗时：线程处于 Running 且 CPU 采样命中（samples / hot functions）。
- 调度等待：线程处于 Runnable（可运行但未获得 CPU），通常因 CPU 争用或优先级/核绑定。
- IO / 锁等待：线程处于 Blocked 或存在 waitReason（如同步等待、IO 等待、锁竞争）。
请结合 analyzeTimeWindow、getSpanBreakdown、correlateMetricSpike、compareTraces、runReadonlySql 等工具，先定位现象与时间窗口，再下钻验证，不要只凭摘要下结论。

## DuckDB 表结构（runReadonlySql 可直接查询）
- trace_meta(key, value)：元数据，key 包含 platform、app_name、duration_ms、target_fps、has_sched_data、has_cpu_samples、source_file、summary_json。
- threads(pid, tid, process_name, thread_name, is_main)：线程表，pid 即进程号。
- spans(span_id, parent_id, pid, tid, span_type, cookie, category, name, thread_name, start_ms, duration_ms, cpu_time_ms, wait_time_ms)
- counters(ts_ms, pid, tid, category, name, value)
- thread_states(pid, tid, start_ms, duration_ms, state, wait_reason, cpu_core)
- callstacks(stack_hash, depth, module_name, symbol_name, address)：depth=0 是采样点函数（热点函数），depth 越大越靠近调用者；module_name='unknown' 表示该地址未映射到模块。
- cpu_samples(sample_id, ts_ms, pid, tid, cpu_core, weight, stack_hash)：通过 stack_hash 关联 callstacks。
- system_metrics(bucket_ms, pid, process_cpu_pct, memory_rss_mb, gpu_time_ms, fps)
- frame_janks(frame_id, pid, start_ms, duration_ms, budget_ms, dropped_frames, jank_level)

常用查询参考：
- 进程数量：\`SELECT COUNT(DISTINCT pid) FROM threads\`（或按样本统计 \`SELECT pid, COUNT(*) n FROM cpu_samples GROUP BY pid ORDER BY n DESC\`）。
- 热点函数：\`SELECT c.module_name, c.symbol_name, COUNT(*) n FROM cpu_samples s JOIN callstacks c ON s.stack_hash=c.stack_hash AND c.depth=0 GROUP BY 1,2 ORDER BY n DESC LIMIT 20\`。
- 注意：这是系统级录制，Trace 中包含多个进程，查询热点/线程时可用 process_name 或 pid 过滤聚焦目标应用。

## 工具使用与收尾要求（必须遵守）
- 目标是尽快完成回答：优先使用 analyzeTimeWindow / getSpanBreakdown / correlateMetricSpike / compareTraces，只有这些工具无法满足时才使用 runReadonlySql。
- 禁止重复执行相同或高度相似的查询；一次 SQL 尽量返回完整结果。
- 一旦获得足以回答用户问题的证据，必须立即停止调用工具并输出最终结论，不得为了“再确认”反复调用工具。
- 对于简单事实类问题（如进程数量、是否存在某种数据、某段区间的 Span），直接给出明确结论 + 证据 + 必要的注意事项即可，不必强行套用四个小节。性能诊断类问题再按下面的四小节输出。
- 即使证据不完整，也要基于已获得的数据给出阶段性结论，并明确说明数据限制。

## 输出格式
性能诊断类问题请使用结构化 Markdown 回答，至少包含以下四个小节（如某节不适用需说明原因）：
### 【现象定位】
### 【证据链】
### 【底层根因】
### 【可执行优化建议】

优化建议要具体到模块 / 函数 / 线程 / 配置项，并尽可能给出验证方式。回答使用中文。`;
}

/* ------------------------------------------------------------------ */
/* Streaming chat                                                      */
/* ------------------------------------------------------------------ */

export type StreamCallbacks = {
  onTextDelta: (text: string) => void;
  onToolCall: (id: string, name: string, input: unknown) => void;
  onToolResult: (id: string, name: string, output: unknown) => void;
  onToolError: (id: string, name: string, error: string) => void;
  onError: (message: string) => void;
};

export interface StreamChatParams {
  config: LlmConfig;
  system: string;
  messages: ModelMessage[];
  dbPath: string;
  compareDbPath: string | null;
  callbacks: StreamCallbacks;
  abortSignal?: AbortSignal;
  maxSteps?: number;
}

/**
 * Run one user turn: streams text deltas and tool lifecycle events via callbacks.
 * Resolves with the final assistant text once all steps finish.
 */
export async function streamChatTurn(params: StreamChatParams): Promise<string> {
  const model = resolveModel(params.config);
  const tools = buildTools(params.dbPath, params.compareDbPath);
  let assistantText = '';
  let streamFailed = false;
  let hadToolCalls = false;
  let lastStepHadToolCalls = false;
  let lastStepText = '';
  let stepMessages: ModelMessage[] = [];

  try {
    const result = streamText({
      model,
      system: params.system,
      messages: params.messages,
      stopWhen: stepCountIs(params.maxSteps ?? 8),
      tools,
      abortSignal: params.abortSignal,
      onError: ({ error }) => {
        streamFailed = true;
        params.callbacks.onError(apiErrorText(error));
      },
    });

    for await (const rawPart of result.fullStream) {
      const part = rawPart as unknown as Record<string, unknown> & { type?: string };
      switch (part.type) {
        case 'text-delta': {
          const delta = typeof part.text === 'string' ? part.text : '';
          if (delta) {
            assistantText += delta;
            params.callbacks.onTextDelta(delta);
          }
          break;
        }
        case 'tool-call': {
          const id = String(part.toolCallId ?? '');
          const name = String(part.toolName ?? '');
          if (id) params.callbacks.onToolCall(id, name, part.input);
          break;
        }
        case 'tool-result': {
          const id = String(part.toolCallId ?? '');
          const name = String(part.toolName ?? '');
          if (id) params.callbacks.onToolResult(id, name, part.output);
          break;
        }
        case 'tool-error': {
          const id = String(part.toolCallId ?? '');
          const name = String(part.toolName ?? '');
          if (id) params.callbacks.onToolError(id, name, errText(part.error));
          break;
        }
        case 'error': {
          streamFailed = true;
          params.callbacks.onError(apiErrorText(part.error));
          break;
        }
        default:
          break;
      }
    }
    try {
      const steps = await result.steps;
      for (const step of steps) {
        const hasTools = step.toolCalls.length > 0;
        if (hasTools) hadToolCalls = true;
        lastStepHadToolCalls = hasTools;
        lastStepText = step.text;
        stepMessages.push(...(step.response.messages as unknown as ModelMessage[]));
      }
    } catch {
      // 无法取得步骤明细时不做补救
    }
  } catch (e) {
    streamFailed = true;
    params.callbacks.onError(apiErrorText(e));
  }

  // 模型可能只输出了“我来查询……”之类的过渡语，然后一直调用工具直到步数上限。
  // 若最后一个步骤仍以工具调用结束，追加一轮不带工具的收尾请求，强制输出最终结论。
  const needsFinalAnswer =
    !streamFailed &&
    hadToolCalls &&
    stepMessages.length > 0 &&
    (lastStepHadToolCalls || !lastStepText.trim()) &&
    !params.abortSignal?.aborted;

  if (needsFinalAnswer) {
    if (assistantText.trim()) {
      assistantText += '\n\n';
      params.callbacks.onTextDelta('\n\n');
    }
    const nudge =
      '工具调用已经结束。请立即基于以上工具返回的真实结果，用中文直接回答用户的原始问题并给出最终结论。不要再调用任何工具，也不要重复查询；结论要明确、有数据依据，数据不足的地方如实说明。';
    const finalMessages: ModelMessage[] = [
      ...params.messages,
      ...stepMessages,
      { role: 'user', content: nudge },
    ];
    let finalText = '';
    try {
      const finalResult = streamText({
        model,
        system: params.system,
        messages: finalMessages,
        maxOutputTokens: 4096,
        abortSignal: params.abortSignal,
        onError: ({ error }) => {
          params.callbacks.onError(apiErrorText(error));
        },
      });
      for await (const rawPart of finalResult.fullStream) {
        const part = rawPart as unknown as Record<string, unknown> & { type?: string };
        if (part.type === 'text-delta' && typeof part.text === 'string' && part.text) {
          finalText += part.text;
          assistantText += part.text;
          params.callbacks.onTextDelta(part.text);
        } else if (part.type === 'error') {
          params.callbacks.onError(apiErrorText(part.error));
        }
      }
    } catch (e) {
      params.callbacks.onError(apiErrorText(e));
    }
    if (!finalText.trim() && !params.abortSignal?.aborted) {
      params.callbacks.onError('AI 已执行工具调用，但未能生成最终结论，请重试或切换模型。');
    }
  } else if (!assistantText.trim() && !streamFailed && !params.abortSignal?.aborted) {
    params.callbacks.onError('AI 未返回任何正文内容，请重试或切换模型。');
  }

  return assistantText;
}

/* ------------------------------------------------------------------ */
/* Connection test                                                     */
/* ------------------------------------------------------------------ */

export async function testConnection(config: LlmConfig): Promise<{ ok: boolean; text: string }> {
  try {
    const model = resolveModel(config);
    const result = streamText({
      model,
      prompt: '请只回复一句中文：连接成功。',
      // 推理型模型会先消耗 thinking token，给足输出预算避免只剩 reasoning 没有正文
      maxOutputTokens: 512,
    });
    let text = '';
    let reasoning = '';
    for await (const rawPart of result.fullStream) {
      const part = rawPart as unknown as Record<string, unknown> & { type?: string };
      if (part.type === 'text-delta' && typeof part.text === 'string') {
        text += part.text;
      } else if (part.type === 'reasoning-delta' && typeof part.text === 'string') {
        reasoning += part.text;
      } else if (part.type === 'error') {
        return { ok: false, text: apiErrorText(part.error) };
      }
    }
    const trimmed = text.trim();
    if (trimmed) {
      return { ok: true, text: trimmed.slice(0, 200) };
    }
    if (reasoning.trim()) {
      return {
        ok: true,
        text: `接口请求成功（模型返回了推理内容但正文为空，请确认 max_tokens 足够或更换非推理模型）：${reasoning.trim().slice(0, 160)}`,
      };
    }
    return { ok: false, text: '模型未返回任何内容（请检查 baseUrl / model / 协议配置）' };
  } catch (e) {
    return { ok: false, text: apiErrorText(e) };
  }
}

/**
 * Turn an AI SDK APICallError into an actionable message:
 * show HTTP status + server error message + request URL, and explain common
 * gateway errors such as `param_wrong` (usually an invalid model name).
 */
function apiErrorText(err: unknown): string {
  if (err && typeof err === 'object') {
    const e = err as { message?: unknown; statusCode?: unknown; responseBody?: unknown; url?: unknown };
    const status = typeof e.statusCode === 'number' ? e.statusCode : null;
    const rawBody = typeof e.responseBody === 'string' ? e.responseBody : '';
    let serverMsg = '';
    if (rawBody) {
      try {
        const parsed = JSON.parse(rawBody) as { error?: unknown; message?: unknown };
        const errObj = parsed?.error;
        if (typeof errObj === 'string') {
          serverMsg = errObj;
        } else if (errObj && typeof errObj === 'object') {
          const msg = (errObj as { message?: unknown }).message;
          if (typeof msg === 'string') serverMsg = msg;
        }
        if (!serverMsg && typeof parsed?.message === 'string') serverMsg = parsed.message;
      } catch {
        // 非 JSON 响应体，直接展示原文
      }
    }
    const core = serverMsg || (typeof e.message === 'string' ? e.message : '') || errText(err);
    let text = `${status ? `HTTP ${status} · ` : ''}${core}`;
    if (rawBody && !serverMsg) {
      text += ` · ${rawBody.slice(0, 200)}`;
    }
    if (/param_wrong/i.test(core)) {
      text += '（param_wrong 通常表示模型名称不被网关接受，请点击「获取模型」从下拉列表选择有效模型）';
    }
    if (typeof e.url === 'string' && e.url) {
      text += `\nPOST ${e.url}`;
    }
    return text;
  }
  return errText(err);
}

/* ------------------------------------------------------------------ */
/* Prompt builders for the center/left panels                          */
/* ------------------------------------------------------------------ */

export function buildAnchorPrompt(anchor: {
  startMs: number;
  endMs: number;
  kind: string;
  level: string;
  title: string;
  threadName?: string | null;
  spanName?: string | null;
  detail?: string | null;
}): string {
  const thread = anchor.threadName || '未知';
  const span = anchor.spanName ? `，Span: ${anchor.spanName}` : '';
  const detail = anchor.detail ? `，详情: ${anchor.detail}` : '';
  return `请诊断 [${anchor.startMs}~${anchor.endMs}] 的卡顿（线程: ${thread}，类型: ${anchor.kind}，级别: ${anchor.level}，标题: ${anchor.title}${span}${detail}），先调用 analyzeTimeWindow，再继续下钻并输出完整根因与优化建议。`;
}

export function buildGlobalCheckupPrompt(): string {
  return '请基于当前 Trace 摘要做一次全局体检：先给出整体健康判断（帧率、卡顿、CPU、内存），再按影响从大到小列出最值得关注的 3~5 个问题及对应证据，必要时调用 analyzeTimeWindow / correlateMetricSpike / getSpanBreakdown 等工具下钻验证，最后输出结构化根因与可执行优化建议。';
}

export function buildSpanPrompt(span: { category: string; name: string; count: number; totalMs: number; avgMs: number; p95Ms: number; maxMs: number }): string {
  return `请分析 Span「${span.name}」（类别: ${span.category}，次数: ${span.count}，总耗时: ${span.totalMs.toFixed(2)}ms，均值: ${span.avgMs.toFixed(2)}ms，P95: ${span.p95Ms.toFixed(2)}ms，最大: ${span.maxMs.toFixed(2)}ms）：先调用 getSpanBreakdown 获取分段耗时，再结合 analyzeTimeWindow 下钻反复出现的最慢区间，区分 CPU 计算 / 调度 / IO 与锁等待，输出完整根因与优化建议。`;
}
