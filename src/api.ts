import { Channel, invoke } from '@tauri-apps/api/core';
import type {
  AppleTarget,
  DeviceInfo,
  HistoryItem,
  ImportProgress,
  ImportResult,
  ProcessInfo,
  RecordEngine,
  StartRecordResult,
  StopRecordResult,
  TimelineView,
  TraceSummary,
} from './types';

export interface StartRecordOptions {
  targetPid?: number | null;
  targetProcessName?: string | null;
  engine?: RecordEngine;
  /** 录制开始后执行的启动命令（可选）。 */
  startupCommand?: string | null;
  /** 定时录制秒数；> 0 时后端到点自动停止并发出事件。 */
  durationSecs?: number | null;
  /** 性能文件存放目录；为空时使用应用默认目录。 */
  outputDir?: string | null;
  /** 录制目标：host / sim:<udid> / device:<udid>（Apple）、adb:<serial> / android:<serial>（Android）、hdc:<id> / harmony:<id>（HarmonyOS）。 */
  targetDevice?: string | null;
}

export interface ImportTraceRequest {
  filePath: string;
  pdbSearchPaths: string[];
  /** Android / HarmonyOS 符号目录（unstripped .so 所在目录）；供 llvm-symbolizer 使用。 */
  symbolPaths?: string[];
  /** 可选 llvm-symbolizer 可执行文件路径；为空时自动探测。 */
  llvmSymbolizer?: string | null;
  targetFps?: number | null;
  targetPid?: number | null;
  /** 进程名正则过滤（多个正则 OR 匹配，不区分大小写）；为空表示不过滤。 */
  processNamePatterns?: string[];
}

function withChannel(request: ImportTraceRequest, onProgress: (p: ImportProgress) => void) {
  const progress = new Channel<ImportProgress>();
  progress.onmessage = onProgress;
  return { request, onProgress: progress };
}

/** Thin wrappers around the agreed Tauri backend command contract. */
export const api = {
  getDeviceInfo: () => invoke<DeviceInfo>('get_device_info'),

  listProcesses: (targetDevice?: string | null) =>
    invoke<ProcessInfo[]>('list_processes', { targetDevice: targetDevice ?? null }),

  listAppleTargets: () => invoke<AppleTarget[]>('list_apple_targets'),

  /** 列出全部可录制目标：宿主原生目标 + 已连接的 Android / HarmonyOS 设备。 */
  listRecordTargets: () => invoke<AppleTarget[]>('list_record_targets'),

  startRecord: (options: StartRecordOptions) => invoke<StartRecordResult>('start_record', { options }),

  stopRecord: () => invoke<StopRecordResult>('stop_record'),

  cancelRecord: () => invoke<void>('cancel_record'),

  importTrace: (request: ImportTraceRequest, onProgress: (p: ImportProgress) => void) =>
    invoke<ImportResult>('import_trace', withChannel(request, onProgress)),

  buildMockTrace: () => invoke<ImportResult>('build_mock_trace'),

  getTraceSummary: (dbPath: string) => invoke<TraceSummary>('get_trace_summary', { dbPath }),

  listTraceHistory: () => invoke<HistoryItem[]>('list_trace_history'),

  deleteHistory: (dbPath: string) => invoke<void>('delete_history', { dbPath }),

  analyzeTimeWindow: (args: {
    dbPath: string;
    startMs: number;
    endMs: number;
    threadName?: string;
    pid?: number;
  }) => invoke<unknown>('analyze_time_window', args),

  getSpanBreakdown: (args: { dbPath: string; spanName: string; category?: string }) =>
    invoke<unknown>('get_span_breakdown', args),

  correlateMetricSpike: (args: { dbPath: string; metricType: 'cpu' | 'memory' | 'fps' | 'gpu'; windowMs?: number }) =>
    invoke<unknown>('correlate_metric_spike', args),

  compareTraces: (args: { baselineDb: string; targetDb: string }) => invoke<unknown>('compare_traces', args),

  runReadonlySql: (args: { dbPath: string; sql: string }) => invoke<unknown>('run_readonly_sql', args),

  saveReport: (args: { path: string; content: string }) => invoke<void>('save_report', args),

  readReport: (args: { path: string }) => invoke<string>('read_report', args),

  /** 用 SDK 打点 Span + 性能数据（CPU 采样栈 / 线程等待）生成单文件 HTML 时间线。 */
  getTimelineView: (dbPath: string) => invoke<TimelineView>('get_timeline_view', { dbPath }),

  /** 把时间线 HTML 导出到本地文件。 */
  exportTimelineHtml: (dbPath: string, outPath: string) =>
    invoke<string>('export_timeline_html', { dbPath, outPath }),
};

/** Turn any thrown value (string, Error, Tauri invoke rejection) into display text. */
export function errText(err: unknown): string {
  if (err == null) return '未知错误';
  if (typeof err === 'string') return err;
  if (err instanceof Error) return err.message || String(err);
  if (typeof err === 'object') {
    const anyErr = err as { message?: unknown; error?: unknown };
    if (typeof anyErr.message === 'string' && anyErr.message) return anyErr.message;
    if (anyErr.error != null) {
      try {
        return typeof anyErr.error === 'string' ? anyErr.error : JSON.stringify(anyErr.error);
      } catch {
        return String(anyErr.error);
      }
    }
    try {
      return JSON.stringify(err);
    } catch {
      return String(err);
    }
  }
  return String(err);
}
