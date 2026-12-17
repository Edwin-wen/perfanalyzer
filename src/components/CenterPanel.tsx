import { useMemo, useState } from 'react';
import type { AnomalyAnchor, MainTrace, ReportPreview, SpanStat, TraceSummary } from '../types';
import {
  BADGE_TONES,
  formatCount,
  formatDuration,
  formatFixed,
  formatMb,
  formatMs,
  formatPercent,
  kindLabel,
  levelLabel,
  levelTone,
  timeRange,
} from '../lib/format';
import { Badge, Card, EmptyHint } from './ui';
import MarkdownView from './MarkdownView';

interface CenterPanelProps {
  mainTrace: MainTrace | null;
  compareFileLabel: string | null;
  reportPreview: ReportPreview | null;
  onCloseReport: () => void;
  onDiagnoseAnchor: (anchor: AnomalyAnchor) => void;
  onInspectSpan: (span: SpanStat) => void;
  onGlobalCheckup: () => void;
  aiBusy: boolean;
}

function MetricCard({
  label,
  value,
  sub,
  accent = 'text-slate-100',
}: {
  label: string;
  value: string;
  sub?: string;
  accent?: string;
}) {
  return (
    <div className="rounded-lg border border-slate-800/80 bg-slate-900/60 px-2.5 py-2">
      <div className="text-[10px] uppercase tracking-wide text-slate-500">{label}</div>
      <div className={`mt-0.5 truncate font-mono text-base font-semibold leading-tight ${accent}`} title={value}>
        {value}
      </div>
      {sub ? <div className="mt-0.5 truncate text-[10px] text-slate-500">{sub}</div> : null}
    </div>
  );
}

function AvailabilityBadge({ label, ok }: { label: string; ok: boolean }) {
  return (
    <Badge
      className={
        ok
          ? 'border border-emerald-500/30 bg-emerald-500/10 text-emerald-300'
          : 'border border-rose-500/30 bg-rose-500/10 text-rose-300'
      }
      title={ok ? `${label}可用于诊断` : `${label}不可用，AI 会被告知此限制`}
    >
      <span className={`h-1.5 w-1.5 rounded-full ${ok ? 'bg-emerald-400' : 'bg-rose-400'}`} />
      {label} {ok ? '可用' : '不可用'}
    </Badge>
  );
}

function SpanTable({
  title,
  rows,
  emptyText,
  limit,
  onInspect,
}: {
  title: string;
  rows: SpanStat[];
  emptyText: string;
  limit?: number;
  onInspect?: (span: SpanStat) => void;
}) {
  const shown = limit ? rows.slice(0, limit) : rows;
  return (
    <Card className="overflow-hidden">
      <div className="flex items-center justify-between border-b border-slate-800/80 px-2.5 py-1.5">
        <span className="text-[11px] font-semibold text-slate-300">{title}</span>
        <span className="text-[10px] text-slate-500">{rows.length} 条</span>
      </div>
      {shown.length === 0 ? (
        <EmptyHint>{emptyText}</EmptyHint>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full min-w-[560px] border-collapse text-[11px]">
            <thead>
              <tr className="bg-slate-900/70 text-[10px] uppercase tracking-wide text-slate-500">
                <th className="px-2 py-1.5 text-left font-medium">类别</th>
                <th className="px-2 py-1.5 text-left font-medium">名称</th>
                <th className="px-2 py-1.5 text-right font-medium">次数</th>
                <th className="px-2 py-1.5 text-right font-medium">总耗时</th>
                <th className="px-2 py-1.5 text-right font-medium">均值</th>
                <th className="px-2 py-1.5 text-right font-medium">P95</th>
                <th className="px-2 py-1.5 text-right font-medium">最大</th>
                <th className="px-2 py-1.5 text-right font-medium">等待</th>
                {onInspect ? <th className="px-2 py-1.5" /> : null}
              </tr>
            </thead>
            <tbody>
              {shown.map((s, i) => (
                <tr
                  key={`${s.category}-${s.name}-${i}`}
                  className="border-t border-slate-800/50 text-slate-300 transition hover:bg-slate-800/40"
                >
                  <td className="px-2 py-1 align-top">
                    <span className="rounded bg-slate-800 px-1 py-0.5 text-[9px] text-slate-400">{s.category || '—'}</span>
                  </td>
                  <td className="max-w-[220px] px-2 py-1 align-top">
                    <span className="line-clamp-2 break-all font-mono text-[10px] text-slate-200" title={s.name}>
                      {s.name}
                    </span>
                  </td>
                  <td className="px-2 py-1 text-right font-mono tabular-nums">{formatCount(s.count)}</td>
                  <td className="px-2 py-1 text-right font-mono tabular-nums text-sky-200">{formatMs(s.totalMs)}</td>
                  <td className="px-2 py-1 text-right font-mono tabular-nums">{formatMs(s.avgMs)}</td>
                  <td className="px-2 py-1 text-right font-mono tabular-nums">{formatMs(s.p95Ms)}</td>
                  <td
                    className={`px-2 py-1 text-right font-mono tabular-nums ${
                      s.maxMs >= 100 ? 'text-amber-300' : s.maxMs >= 16 ? 'text-slate-200' : ''
                    }`}
                  >
                    {formatMs(s.maxMs)}
                  </td>
                  <td className="px-2 py-1 text-right font-mono tabular-nums text-violet-200/80">
                    {s.avgWaitMs == null ? '—' : formatMs(s.avgWaitMs)}
                  </td>
                  {onInspect ? (
                    <td className="px-2 py-1 text-right">
                      <button
                        type="button"
                        onClick={() => onInspect(s)}
                        title="让 AI 下钻该 Span 的分段耗时"
                        className="whitespace-nowrap rounded border border-slate-700 px-1.5 py-0.5 text-[10px] text-slate-300 transition hover:border-sky-500/60 hover:text-sky-200"
                      >
                        AI
                      </button>
                    </td>
                  ) : null}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Card>
  );
}

export default function CenterPanel({
  mainTrace,
  compareFileLabel,
  reportPreview,
  onCloseReport,
  onDiagnoseAnchor,
  onInspectSpan,
  onGlobalCheckup,
  aiBusy,
}: CenterPanelProps) {
  const [anchorFilter, setAnchorFilter] = useState<'all' | 'jank' | 'other'>('all');
  const summary: TraceSummary | null = mainTrace?.summary ?? null;

  const anchors = useMemo(() => {
    const list = summary?.anomalyAnchors ?? [];
    if (anchorFilter === 'all') return list;
    if (anchorFilter === 'jank') return list.filter((a) => a.kind === 'jank');
    return list.filter((a) => a.kind !== 'jank');
  }, [summary, anchorFilter]);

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
            title="关闭报告预览，返回 Trace 摘要"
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

  if (!mainTrace || !summary) {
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
          <h2 className="text-base font-semibold text-slate-200">尚未选择 Trace</h2>
          <p className="mt-1.5 max-w-sm text-xs leading-relaxed text-slate-500">
            在左侧选择一条历史 Trace，或导入本地 <span className="font-mono text-slate-400">.etl</span> / <span className="font-mono text-slate-400">.trace</span> / <span className="font-mono text-slate-400">.pftrace</span> / <span className="font-mono text-slate-400">.ftrace</span> 文件；
            没有录制环境时也可以点击「生成示例数据」直接体验完整的 AI 诊断流程。
          </p>
        </div>
        <div className="grid grid-cols-3 gap-2 text-[11px] text-slate-500">
          <div className="rounded-lg border border-slate-800 bg-slate-900/50 px-3 py-2">
            <div className="font-medium text-slate-300">① 导入 / 生成</div>
            <div className="mt-0.5">Trace 解析入库</div>
          </div>
          <div className="rounded-lg border border-slate-800 bg-slate-900/50 px-3 py-2">
            <div className="font-medium text-slate-300">② 查看健康摘要</div>
            <div className="mt-0.5">指标 / Span / 热点</div>
          </div>
          <div className="rounded-lg border border-slate-800 bg-slate-900/50 px-3 py-2">
            <div className="font-medium text-slate-300">③ AI 深入诊断</div>
            <div className="mt-0.5">工具调用 + 根因建议</div>
          </div>
        </div>
      </div>
    );
  }

  const g = summary.globalMetrics;

  return (
    <div className="flex h-full flex-col overflow-y-auto">
      {/* Header strip */}
      <div className="sticky top-0 z-10 border-b border-slate-800/80 bg-[#0a101d]/95 px-3 py-2.5 backdrop-blur">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <h2 className="truncate text-sm font-semibold text-slate-100" title={mainTrace.fileName}>
                {mainTrace.fileName}
              </h2>
              <Badge className={BADGE_TONES.sky}>{summary.platform || '未知平台'}</Badge>
              {compareFileLabel ? (
                <Badge className={BADGE_TONES.violet} title="已在左侧选择对比基线">
                  对比模式 · 基线 {compareFileLabel}
                </Badge>
              ) : null}
            </div>
            <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-slate-400">
              <span>应用：{summary.appName || '未知'}</span>
              <span>时长：{formatDuration(summary.durationMs)}</span>
              <span>CPU 核数：{summary.cpuCores}</span>
              <span>目标帧率：{summary.targetFps} FPS</span>
            </div>
          </div>
          <button
            type="button"
            onClick={onGlobalCheckup}
            disabled={aiBusy}
            className="inline-flex shrink-0 items-center gap-1.5 rounded-lg bg-gradient-to-r from-sky-600 to-violet-600 px-3 py-1.5 text-xs font-medium text-white shadow-lg shadow-sky-900/30 transition hover:from-sky-500 hover:to-violet-500 disabled:cursor-not-allowed disabled:opacity-50"
            title="把当前摘要交给 AI 做全面健康检查"
          >
            <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.8">
              <path d="M12 3l1.9 4.6L18.5 9.5l-4.6 1.9L12 16l-1.9-4.6L5.5 9.5l4.6-1.9L12 3z" strokeLinejoin="round" />
              <path d="M19 15l.8 2 2 .8-2 .8-.8 2-.8-2-2-.8 2-.8.8-2z" strokeLinejoin="round" />
            </svg>
            {aiBusy ? 'AI 分析中…' : '让 AI 做全局体检'}
          </button>
        </div>
        <div className="mt-2 flex flex-wrap items-center gap-1.5">
          <AvailabilityBadge label="调度数据" ok={summary.hasSchedData} />
          <AvailabilityBadge label="CPU 采样数据" ok={summary.hasCpuSamples} />
          <Badge className={BADGE_TONES.slate} title={summary.sourceFile}>
            源文件：{summary.sourceFile || '—'}
          </Badge>
        </div>
      </div>

      <div className="space-y-4 p-3">
        {/* Metric cards */}
        <section>
          <div className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider text-slate-400">核心指标</div>
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-5">
            <MetricCard
              label="平均 FPS"
              value={formatFixed(g.avgFps, 1)}
              accent={
                g.avgFps == null
                  ? 'text-slate-500'
                  : g.avgFps >= summary.targetFps * 0.9
                    ? 'text-emerald-300'
                    : g.avgFps >= summary.targetFps * 0.7
                      ? 'text-amber-300'
                      : 'text-rose-300'
              }
              sub={`目标 ${summary.targetFps} FPS`}
            />
            <MetricCard
              label="最低 FPS"
              value={formatFixed(g.minFps, 1)}
              accent={
                g.minFps == null
                  ? 'text-slate-500'
                  : g.minFps >= summary.targetFps * 0.75
                    ? 'text-emerald-300'
                    : g.minFps >= summary.targetFps * 0.5
                      ? 'text-amber-300'
                      : 'text-rose-300'
              }
              sub="帧率下限"
            />
            <MetricCard
              label="中度卡顿"
              value={formatCount(g.moderateJanks)}
              accent={g.moderateJanks > 0 ? 'text-amber-300' : 'text-emerald-300'}
              sub="帧时间超标"
            />
            <MetricCard
              label="严重卡顿"
              value={formatCount(g.severeJanks)}
              accent={g.severeJanks > 0 ? 'text-rose-300' : 'text-emerald-300'}
              sub="明显掉帧"
            />
            <MetricCard
              label="峰值 RSS"
              value={formatMb(g.peakMemoryRssMb)}
              accent={g.peakMemoryRssMb == null ? 'text-slate-500' : 'text-sky-200'}
              sub="进程常驻内存"
            />
            <MetricCard
              label="进程平均 CPU"
              value={formatPercent(g.avgProcessCpuPct, 1)}
              accent={g.avgProcessCpuPct == null ? 'text-slate-500' : 'text-sky-200'}
              sub="进程占用"
            />
            <MetricCard label="时长" value={formatDuration(summary.durationMs)} sub="Trace 总时长" />
            <MetricCard label="CPU 核数" value={String(summary.cpuCores ?? '—')} sub="逻辑处理器" />
            <MetricCard label="目标帧率" value={`${summary.targetFps} FPS`} sub="分析配置" />
            <MetricCard label="总采样数" value={formatCount(g.totalSamples)} sub="CPU 采样点" />
          </div>
        </section>

        {/* Tables */}
        <section className="space-y-3">
          <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400">热点 Span 与函数</div>
          <SpanTable
            title="Top 10 Span · 按总耗时"
            rows={summary.topSpansByTotal ?? []}
            emptyText="没有 Span 统计数据"
            limit={10}
            onInspect={onInspectSpan}
          />
          <SpanTable
            title="Top Span · 按最大耗时"
            rows={summary.topSpansByMax ?? []}
            emptyText="没有按最大耗时的 Span 数据"
            limit={10}
          />
          <Card className="overflow-hidden">
            <div className="flex items-center justify-between border-b border-slate-800/80 px-2.5 py-1.5">
              <span className="text-[11px] font-semibold text-slate-300">Top 5 热点函数</span>
              <span className="text-[10px] text-slate-500">{summary.topHotFunctions?.length ?? 0} 条</span>
            </div>
            {(summary.topHotFunctions ?? []).length === 0 ? (
              <EmptyHint>没有 CPU 采样函数数据（可能缺少符号或未启用 CPU 采样）</EmptyHint>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full min-w-[420px] border-collapse text-[11px]">
                  <thead>
                    <tr className="bg-slate-900/70 text-[10px] uppercase tracking-wide text-slate-500">
                      <th className="px-2 py-1.5 text-left font-medium">模块</th>
                      <th className="px-2 py-1.5 text-left font-medium">符号</th>
                      <th className="px-2 py-1.5 text-right font-medium">采样数</th>
                      <th className="px-2 py-1.5 text-right font-medium">占比</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(summary.topHotFunctions ?? []).slice(0, 5).map((f, i) => (
                      <tr key={`${f.module}-${f.symbol}-${i}`} className="border-t border-slate-800/50 text-slate-300">
                        <td className="max-w-[120px] truncate px-2 py-1 font-mono text-[10px] text-slate-400" title={f.module}>
                          {f.module || '—'}
                        </td>
                        <td className="max-w-[280px] px-2 py-1">
                          <span className="line-clamp-2 break-all font-mono text-[10px] text-slate-200" title={f.symbol}>
                            {f.symbol}
                          </span>
                        </td>
                        <td className="px-2 py-1 text-right font-mono tabular-nums">{formatCount(f.samples)}</td>
                        <td className="px-2 py-1 text-right">
                          <div className="flex items-center justify-end gap-1.5">
                            <div className="h-1.5 w-14 overflow-hidden rounded-full bg-slate-800">
                              <div
                                className="h-full rounded-full bg-gradient-to-r from-sky-500 to-violet-500"
                                style={{ width: `${Math.max(0, Math.min(100, f.pct))}%` }}
                              />
                            </div>
                            <span className="w-10 text-right font-mono tabular-nums text-sky-200">
                              {f.pct.toFixed(1)}%
                            </span>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </Card>
        </section>

        {/* Anchors */}
        <section>
          <div className="mb-1.5 flex flex-wrap items-center justify-between gap-2">
            <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400">
              异常锚点 <span className="ml-1 font-normal normal-case text-slate-500">({anchors.length})</span>
            </div>
            <div className="flex items-center gap-1">
              {(
                [
                  ['all', '全部'],
                  ['jank', '卡顿'],
                  ['other', '其他'],
                ] as const
              ).map(([key, label]) => (
                <button
                  key={key}
                  type="button"
                  onClick={() => setAnchorFilter(key)}
                  className={`rounded px-2 py-0.5 text-[10px] transition ${
                    anchorFilter === key
                      ? 'bg-sky-500/20 text-sky-200 ring-1 ring-sky-500/40'
                      : 'text-slate-500 hover:bg-slate-800/70 hover:text-slate-300'
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>
          {anchors.length === 0 ? (
            <Card>
              <EmptyHint>
                {(summary.anomalyAnchors ?? []).length === 0
                  ? '未检测到异常锚点，Trace 表现平稳。'
                  : '当前筛选条件下没有锚点。'}
              </EmptyHint>
            </Card>
          ) : (
            <div className="space-y-1.5">
              {anchors.map((a, i) => {
                const tone = levelTone(a.level);
                return (
                  <div
                    key={`${a.startMs}-${a.endMs}-${i}`}
                    className="rounded-lg border border-slate-800/80 bg-slate-900/50 px-2.5 py-2 transition hover:border-slate-700"
                  >
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="font-mono text-[10px] text-sky-300/90">{timeRange(a.startMs, a.endMs)}</span>
                          <Badge className={BADGE_TONES[tone]} title={`level: ${a.level}`}>
                            {levelLabel(a.level)}
                          </Badge>
                          <Badge className={BADGE_TONES.slate}>{kindLabel(a.kind)}</Badge>
                          <span className="text-xs font-medium text-slate-200">{a.title}</span>
                        </div>
                        <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-[10px] text-slate-500">
                          {a.threadName ? (
                            <span>
                              线程：<span className="text-slate-400">{a.threadName}</span>
                            </span>
                          ) : null}
                          {a.spanName ? (
                            <span>
                              Span：<span className="font-mono text-slate-400">{a.spanName}</span>
                            </span>
                          ) : null}
                        </div>
                        {a.detail ? (
                          <div className="mt-1 whitespace-pre-wrap break-words text-[11px] leading-relaxed text-slate-400">
                            {a.detail}
                          </div>
                        ) : null}
                      </div>
                      <button
                        type="button"
                        onClick={() => onDiagnoseAnchor(a)}
                        disabled={aiBusy}
                        className="inline-flex shrink-0 items-center gap-1 rounded border border-sky-500/40 bg-sky-500/10 px-2 py-1 text-[11px] font-medium text-sky-200 transition hover:bg-sky-500/20 disabled:cursor-not-allowed disabled:opacity-50"
                      >
                        让 AI 诊断此卡顿
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </section>

        {/* dataNotes */}
        {(summary.dataNotes ?? []).length > 0 ? (
          <section>
            <div className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider text-slate-400">数据说明</div>
            <Card className="px-2.5 py-2">
              <ul className="list-disc space-y-1 pl-4 text-[11px] leading-relaxed text-slate-400">
                {(summary.dataNotes ?? []).map((n, i) => (
                  <li key={i}>{n}</li>
                ))}
              </ul>
            </Card>
          </section>
        ) : null}
      </div>
    </div>
  );
}
