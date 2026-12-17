import { useState } from 'react';
import type { ToolCapsuleData } from '../types';
import { formatMs } from '../lib/format';
import { Spinner } from './ui';

const TOOL_LABELS: Record<string, string> = {
  analyzeTimeWindow: '窗口分析',
  getSpanBreakdown: 'Span 分段拆解',
  correlateMetricSpike: '指标尖峰关联',
  compareTraces: 'Trace 对比',
  runReadonlySql: '只读 SQL',
};

const MAX_PREVIEW = 4000;

function previewValue(value: unknown): string {
  if (value === undefined) return '（无）';
  let text: string;
  if (typeof value === 'string') {
    text = value;
  } else {
    try {
      text = JSON.stringify(value, null, 2);
    } catch {
      text = String(value);
    }
  }
  if (text.length > MAX_PREVIEW) {
    return `${text.slice(0, MAX_PREVIEW)}\n…（已截断，共 ${text.length} 字符）`;
  }
  return text;
}

function ToolCapsule({ tool }: { tool: ToolCapsuleData }) {
  const [open, setOpen] = useState(false);
  const running = tool.state === 'running';
  const error = tool.state === 'error';
  const label = TOOL_LABELS[tool.name] || tool.name;

  return (
    <div
      className={`rounded-lg border text-[11px] transition ${
        error
          ? 'border-rose-500/40 bg-rose-500/5'
          : running
            ? 'border-sky-500/40 bg-sky-500/5'
            : 'border-slate-700/80 bg-slate-900/70'
      }`}
    >
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="flex w-full items-center gap-2 px-2 py-1.5 text-left"
        aria-expanded={open}
      >
        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded bg-slate-800/80 text-[10px] text-slate-400">
          {running ? (
            <Spinner className="h-3 w-3 text-sky-300" />
          ) : error ? (
            <svg viewBox="0 0 24 24" className="h-3 w-3 text-rose-300" fill="none" stroke="currentColor" strokeWidth="2.2">
              <path d="M12 8v5M12 17h.01" strokeLinecap="round" />
              <circle cx="12" cy="12" r="9" />
            </svg>
          ) : (
            <svg viewBox="0 0 24 24" className="h-3 w-3 text-emerald-300" fill="none" stroke="currentColor" strokeWidth="2.2">
              <path d="M5 13l4 4L19 7" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          )}
        </span>
        <span className="min-w-0 flex-1">
          <span className={`font-mono text-[11px] ${error ? 'text-rose-200' : 'text-slate-200'}`}>{tool.name}</span>
          <span className="ml-1.5 text-[10px] text-slate-500">{label}</span>
        </span>
        <span className={`shrink-0 font-mono text-[10px] ${error ? 'text-rose-300' : running ? 'text-sky-300' : 'text-slate-500'}`}>
          {running ? '运行中…' : error ? '失败' : tool.durationMs != null ? formatMs(tool.durationMs) : '完成'}
        </span>
        <svg
          viewBox="0 0 24 24"
          className={`h-3 w-3 shrink-0 text-slate-500 transition-transform ${open ? 'rotate-90' : ''}`}
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
        >
          <path d="M9 6l6 6-6 6" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>
      {open ? (
        <div className="space-y-1.5 border-t border-slate-800/80 px-2 py-1.5">
          {tool.args !== undefined ? (
            <div>
              <div className="mb-0.5 text-[10px] uppercase tracking-wide text-slate-500">参数</div>
              <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-words rounded bg-slate-950/80 p-1.5 font-mono text-[10px] leading-relaxed text-slate-300">
                {previewValue(tool.args)}
              </pre>
            </div>
          ) : null}
          {error && tool.error ? (
            <div>
              <div className="mb-0.5 text-[10px] uppercase tracking-wide text-rose-400/80">错误</div>
              <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-words rounded bg-rose-950/40 p-1.5 font-mono text-[10px] leading-relaxed text-rose-200">
                {previewValue(tool.error)}
              </pre>
            </div>
          ) : null}
          {!running && !error && tool.result !== undefined ? (
            <div>
              <div className="mb-0.5 text-[10px] uppercase tracking-wide text-slate-500">结果</div>
              <pre className="max-h-64 overflow-auto whitespace-pre-wrap break-words rounded bg-slate-950/80 p-1.5 font-mono text-[10px] leading-relaxed text-slate-300">
                {previewValue(tool.result)}
              </pre>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

export default ToolCapsule;
