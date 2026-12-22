export interface DeviceInfo {
  platform: string;
  isAdmin: boolean;
  wprUsable: boolean;
  wprAvailable: boolean;
  xperfAvailable: boolean;
  xctraceAvailable: boolean;
  androidAvailable?: boolean;
  harmonyAvailable?: boolean;
  adbAvailable?: boolean;
  hdcAvailable?: boolean;
  /** Linux：Perfetto tracebox 是否可用（录制）。 */
  perfettoAvailable?: boolean;
  /** Linux：tracebox 录制是否具备权限（root 或 tracefs 可写）。 */
  perfettoUsable?: boolean;
  /** Linux：trace-cmd 是否可用（降级录制）。 */
  traceCmdAvailable?: boolean;
  /** Linux：perf 是否可用（降级录制 / 采样）。 */
  perfAvailable?: boolean;
  /** Linux：trace_processor_shell 是否可用（解析）。 */
  traceProcessorAvailable?: boolean;
  /** Linux：llvm-symbolizer 是否可用（符号还原）。 */
  symbolizerAvailable?: boolean;
  /** Linux：当前是否可写 tracefs（调度 / 业务打点录制）。 */
  ftraceWritable?: boolean;
  /** Linux：perf_event_paranoid 值（-1 表示无法读取）。 */
  perfEventParanoid?: number;
  supportedExtensions: string[];
  notes: string;
}

/** 可录制目标（macOS 本机 / iOS 模拟器 / iOS 真机 / Android 设备 / HarmonyOS 设备）。 */
export interface AppleTarget {
  id: string;
  name: string;
  kind: 'host' | 'ios-simulator' | 'ios-device' | 'android' | 'harmony' | string;
  platform: 'macos' | 'ios' | 'android' | 'harmony' | string;
  udid?: string | null;
  available: boolean;
  detail?: string | null;
}

export interface ProcessInfo {
  pid: number;
  name: string;
}

export type RecordEngine = string;

export interface StartRecordResult {
  sessionId: string;
  startedAtMs: number;
  engine: string;
  outputPath: string;
}

export interface StopRecordResult {
  sessionId: string;
  etlPath: string;
  durationMs: number;
  engine: string;
  fileSizeBytes: number;
}

export interface ImportProgress {
  stage: string;
  percent: number;
  message: string;
}

export interface SpanStat {
  category: string;
  name: string;
  count: number;
  totalMs: number;
  avgMs: number;
  p95Ms: number;
  maxMs: number;
  avgWaitMs: number | null;
}

export interface AnomalyAnchor {
  startMs: number;
  endMs: number;
  kind: 'jank' | 'span' | 'metric' | 'info';
  level: string;
  title: string;
  threadName?: string | null;
  spanName?: string | null;
  detail?: string | null;
}

export interface TraceSummary {
  platform: string;
  appName: string;
  cpuCores: number;
  durationMs: number;
  targetFps: number;
  hasSchedData: boolean;
  hasCpuSamples: boolean;
  sourceFile: string;
  globalMetrics: {
    avgFps: number | null;
    minFps: number | null;
    moderateJanks: number;
    severeJanks: number;
    peakMemoryRssMb: number | null;
    avgProcessCpuPct: number | null;
    totalSamples: number;
  };
  topSpansByTotal: SpanStat[];
  topSpansByMax: SpanStat[];
  topHotFunctions: Array<{ module: string; symbol: string; samples: number; pct: number }>;
  anomalyAnchors: AnomalyAnchor[];
  dataNotes: string[];
}

export interface ImportResult {
  dbPath: string;
  sourcePath: string;
  summary: TraceSummary;
}

/** 后端由 SDK 打点 + 性能数据（ETL 采样/符号化栈/线程状态）生成的内嵌式时间线页面。 */
export interface TimelineView {
  /** 已填充数据、可独立打开或嵌入 iframe 的完整单文件 HTML。 */
  html: string;
  spanCount: number;
  sampleCount: number;
  waitCount: number;
  /** 符号表中唯一帧的数量。 */
  symbolCount: number;
}

export interface HistoryItem {
  dbPath: string;
  fileName: string;
  modifiedMs: number;
  summary: TraceSummary;
}

export interface MainTrace {
  dbPath: string;
  fileName: string;
  summary: TraceSummary;
}

export type LlmProtocol = 'openai-compatible' | 'openai-chat' | 'openai-responses';

export interface LlmConfig {
  baseUrl: string;
  apiKey: string;
  model: string;
  protocol: LlmProtocol;
}

/** 一个模型提供商：一组接口配置 + 该提供商下可用的模型列表。 */
export interface LlmProvider {
  /** 以小写字母开头的唯一标识。 */
  id: string;
  /** 展示名称。 */
  name: string;
  protocol: LlmProtocol;
  baseUrl: string;
  apiKey: string;
  models: string[];
}

/** 当前会话选中的提供商与模型。 */
export interface LlmSelection {
  providerId: string;
  model: string;
}

/** 中间区域展示的 Markdown 报告预览。 */
export interface ReportPreview {
  content: string;
  path: string | null;
}

export interface ToolCapsuleData {
  id: string;
  name: string;
  state: 'running' | 'done' | 'error';
  args?: unknown;
  result?: unknown;
  error?: string;
  startedAt: number;
  durationMs?: number;
}

export type AssistantPart =
  | { type: 'text'; id: string; text: string }
  | ({ type: 'tool' } & ToolCapsuleData);

export interface ChatTurn {
  id: string;
  user: string;
  assistant: {
    parts: AssistantPart[];
  };
}

export type ToastKind = 'info' | 'success' | 'error';

export interface ToastItem {
  id: number;
  kind: ToastKind;
  text: string;
}
