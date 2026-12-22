import { useEffect, useState } from 'react';
import { save } from '@tauri-apps/plugin-dialog';
import { api, errText } from '../api';
import type { MainTrace, ReportPreview, TimelineView, ToastKind } from '../types';
import { BADGE_TONES, formatCount } from '../lib/format';
import { Badge, Card, Spinner } from './ui';
import MarkdownView from './MarkdownView';

interface CenterPanelProps {
  mainTrace: MainTrace | null;
  compareFileLabel: string | null;
  reportPreview: ReportPreview | null;
  onCloseReport: () => void;
  notify: (kind: ToastKind, text: string) => void;
}

const toolbarButton =
  'inline-flex shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1.5 text-[11px] font-medium transition disabled:cursor-not-allowed disabled:opacity-45';

export default function CenterPanel({
  mainTrace,
  compareFileLabel,
  reportPreview,
  onCloseReport,
  notify,
}: CenterPanelProps) {
  const tracePath = mainTrace?.dbPath ?? null;
  const [timeline, setTimeline] = useState<TimelineView | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadTick, setReloadTick] = useState(0);
  const [exporting, setExporting] = useState(false);

  // 选中 Trace 后，由后端从标准化数据（SDK 打点 + CPU 采样/符号化栈 + 线程状态）
  // 组装 timeline JSON 并填充本地 HTML 模板，中间区域以 iframe 原样呈现该单文件页面。
  useEffect(() => {
    if (!tracePath) {
      setTimeline(null);
      setError(null);
      setLoading(false);
      return;
    }
    let cancelled = false;
    setTimeline(null);
    setError(null);
    setLoading(true);
    api
      .getTimelineView(tracePath)
      .then((view) => {
        if (!cancelled) setTimeline(view);
      })
      .catch((e) => {
        if (!cancelled) setError(errText(e));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [tracePath, reloadTick]);

  const handleExport = async () => {
    if (!tracePath || exporting) return;
    try {
      const stem = (mainTrace?.fileName || 'trace').replace(/\.[^.]+$/, '');
      const target = await save({
        defaultPath: `${stem}-timeline.html`,
        filters: [{ name: 'HTML 时间线页面', extensions: ['html'] }],
      });
      if (typeof target !== 'string' || !target) return;
      setExporting(true);
      const saved = await api.exportTimelineHtml(tracePath, target);
      notify('success', `时间线页面已导出：${saved}`);
    } catch (e) {
      notify('error', `导出时间线页面失败：${errText(e)}`);
    } finally {
      setExporting(false);
    }
  };

  if (reportPreview) {
    return (
      <div className="flex h-full min-h-0 flex-col">
        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-slate-800/80 bg-[#0a101d]/95 px-3 py-2.5 backdrop-blur">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <h2 className="text-sm font-semibold text-slate-100">Markdown 报告预览</h2>
              <Badge className={BADGE_TONES.sky}>中间区域预览</Badge>
            </div>
            <div className="mt-0.5 truncate font-mono text-[10px] text-slate-500" title={reportPreview.path || undefined}>
              {reportPreview.path || '未保存到本地文件'}
            </div>
          </div>
          <button
            type="button"
            onClick={onCloseReport}
            className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-slate-700 bg-slate-800/60 px-2.5 py-1.5 text-[11px] text-slate-300 transition hover:border-sky-500/60 hover:text-white"
            title="关闭报告预览，返回本地 HTML 时间线"
          >
            <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="2">
              <path d="M6 6l12 12M18 6L6 18" strokeLinecap="round" />
            </svg>
            关闭预览
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">
          <div className="mx-auto max-w-4xl rounded-xl border border-slate-800/80 bg-slate-900/40 px-5 py-4">
            <MarkdownView content={reportPreview.content} />
          </div>
        </div>
      </div>
    );
  }

  if (!mainTrace || !tracePath) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-4 px-8 text-center">
        <div className="flex h-14 w-14 items-center justify-center rounded-2xl border border-slate-700 bg-slate-900/70 text-slate-500">
          <svg viewBox="0 0 24 24" className="h-7 w-7" fill="none" stroke="currentColor" strokeWidth="1.5">
            <path
              d="M3 17l4-8 4 5 3-9 4 8 3-4"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
            <path d="M3 21h18" strokeLinecap="round" />
          </svg>
        </div>
        <div>
          <h2 className="text-base font-semibold text-slate-200">等待载入性能时间线</h2>
          <p className="mt-1.5 max-w-md text-xs leading-relaxed text-slate-500">
            在左侧选择一条历史 Trace，或导入/录制本地 <span className="font-mono text-slate-400">.etl</span> 等性能数据文件；
            没有录制环境时也可以点击「生成示例数据」体验。
          </p>
        </div>
        <div className="grid grid-cols-3 gap-2 text-[11px] text-slate-500">
          <div className="rounded-lg border border-slate-800 bg-slate-900/50 px-3 py-2">
            <div className="font-medium text-slate-300">① 录制 / 导入</div>
            <div className="mt-0.5">SDK 打点 + ETL 解析入库</div>
          </div>
          <div className="rounded-lg border border-slate-800 bg-slate-900/50 px-3 py-2">
            <div className="font-medium text-slate-300">② 本地 HTML 时间线</div>
            <div className="mt-0.5">Span / CPU 采样栈 / 阻塞等待</div>
          </div>
          <div className="rounded-lg border border-slate-800 bg-slate-900/50 px-3 py-2">
            <div className="font-medium text-slate-300">③ AI 深入诊断</div>
            <div className="mt-0.5">工具调用 + 根因建议</div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 flex-col bg-[#070c16]/40">
      {/* 中间区域工具栏：只负责选择/刷新/导出，展示内容完全由后端填充的 HTML 模板负责 */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-slate-800/80 bg-[#0a101d]/95 px-3 py-1.5 backdrop-blur">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          <h2 className="max-w-[240px] truncate text-xs font-semibold text-slate-100" title={mainTrace.fileName}>
            {mainTrace.fileName}
          </h2>
          <Badge className={BADGE_TONES.sky} title="单文件本地 HTML，由 SDK 打点 Span、CPU 采样调用栈与线程调度状态填充">
            本地 HTML 时间线
          </Badge>
          <Badge className={BADGE_TONES.emerald} title="Span 来自 profiler_sdk 通过 PerfMark Provider 写入 ETL 的打点">
            SDK 打点
          </Badge>
          {compareFileLabel ? (
            <Badge className={BADGE_TONES.violet} title="已在左侧选择对比基线（AI 对比分析使用）">
              基线 {compareFileLabel}
            </Badge>
          ) : null}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {timeline ? (
            <span
              className="hidden font-mono text-[10px] text-slate-400 xl:inline"
              title={`${timeline.spanCount} 个 SDK Span / ${timeline.sampleCount} 个 CPU 采样 / ${timeline.waitCount} 段阻塞等待 / ${timeline.symbolCount} 个唯一符号帧`}
            >
              {formatCount(timeline.spanCount)} span · {formatCount(timeline.sampleCount)} 采样 ·{' '}
              {formatCount(timeline.waitCount)} 等待
            </span>
          ) : null}
          <button
            type="button"
            onClick={() => setReloadTick((v) => v + 1)}
            disabled={loading}
            className={`${toolbarButton} border-slate-700 bg-slate-800/60 text-slate-300 hover:border-sky-500/60 hover:text-white`}
            title="按当前 Trace 数据重新生成时间线页面"
          >
            <svg viewBox="0 0 24 24" className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} fill="none" stroke="currentColor" strokeWidth="1.8">
              <path d="M20 11a8 8 0 10-2.3 5.7M20 4v7h-7" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
            刷新
          </button>
          <button
            type="button"
            onClick={() => void handleExport()}
            disabled={!timeline || loading || exporting}
            className={`${toolbarButton} border-sky-500/50 bg-sky-500/15 text-sky-200 hover:bg-sky-500/25`}
            title="将当前时间线保存为可双击独立打开的本地 HTML 文件"
          >
            <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.8">
              <path d="M12 4v11m0 0l-4-4m4 4l4-4M5 19h14" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
            {exporting ? '导出中…' : '导出 HTML'}
          </button>
        </div>
      </div>

      <div className="relative min-h-0 flex-1">
        {timeline ? (
          <iframe
            key={tracePath}
            title="本地 HTML 时间线查看器"
            srcDoc={timeline.html}
            sandbox="allow-scripts"
            className="h-full w-full border-0 bg-[#f6f6f6]"
          />
        ) : null}

        {loading ? (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-[#0b1220]/85 px-6 text-center">
            <Spinner className="h-6 w-6 text-sky-400" />
            <div className="text-xs text-slate-300">正在生成时间线页面…</div>
            <div className="max-w-sm text-[11px] leading-relaxed text-slate-500">
              从 Trace 数据库读取 SDK 打点 Span、CPU 采样与符号化调用栈、线程调度等待，并填充到 HTML 模板
            </div>
          </div>
        ) : null}

        {error && !loading ? (
          <div className="absolute inset-0 flex items-center justify-center overflow-y-auto p-6">
            <Card className="max-w-lg px-5 py-5 text-center">
              <div className="text-sm font-semibold text-rose-300">时间线页面生成失败</div>
              <div className="mt-2 whitespace-pre-wrap break-words text-left font-mono text-[11px] leading-relaxed text-slate-400">
                {error}
              </div>
              <div className="mt-3 text-[11px] leading-relaxed text-slate-500">
                请确认该 Trace 已完成导入（DuckDB 可读）且包含 SDK 打点或 CPU 采样数据。
              </div>
              <button
                type="button"
                onClick={() => setReloadTick((v) => v + 1)}
                className="mt-4 inline-flex items-center gap-1.5 rounded-lg border border-sky-500/50 bg-sky-500/15 px-3 py-1.5 text-[11px] font-medium text-sky-200 transition hover:bg-sky-500/25"
              >
                重新生成
              </button>
            </Card>
          </div>
        ) : null}
      </div>
    </div>
  );
}
