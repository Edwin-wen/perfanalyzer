import { useEffect, useRef, useState } from 'react';
import type { KeyboardEvent as ReactKeyboardEvent } from 'react';
import type { ChatTurn, LlmConfig, LlmProvider, LlmSelection } from '../types';
import { isConfigComplete } from '../ai';
import { modelOptionValue, parseModelOptionValue, PROTOCOL_LABELS } from '../lib/llm';
import MarkdownView from './MarkdownView';
import ToolCapsule from './ToolCapsule';
import { EmptyHint, Spinner } from './ui';

interface RightPanelProps {
  config: LlmConfig | null;
  providers: LlmProvider[];
  selection: LlmSelection | null;
  onSelectModel: (providerId: string, model: string) => void;
  configLoaded: boolean;
  traceReady: boolean;
  mainFileLabel: string | null;
  turns: ChatTurn[];
  streaming: boolean;
  chatError: string | null;
  onDismissError: () => void;
  onSend: (text: string) => void;
  onStop: () => void;
  onOpenSettings: () => void;
  /** 导出某一轮 AI 结论（参数为该轮 turn.id）。 */
  onExportTurn: (turnId: string) => void;
  onOpenReport: () => void;
}

export default function RightPanel({
  config,
  providers,
  selection,
  onSelectModel,
  configLoaded,
  traceReady,
  mainFileLabel,
  turns,
  streaming,
  chatError,
  onDismissError,
  onSend,
  onStop,
  onOpenSettings,
  onExportTurn,
  onOpenReport,
}: RightPanelProps) {
  const [input, setInput] = useState('');
  const scrollRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const [stickToBottom, setStickToBottom] = useState(true);

  const configured = isConfigComplete(config);
  const hasAnyModel = providers.some((p) => p.models.length > 0);
  const activeProvider = selection ? providers.find((p) => p.id === selection.providerId) : undefined;
  const canSend = traceReady && configured && !streaming && input.trim().length > 0;

  /* auto-scroll while streaming if user is near bottom */
  useEffect(() => {
    const el = scrollRef.current;
    if (!el || !stickToBottom) return;
    el.scrollTop = el.scrollHeight;
  }, [turns, streaming, stickToBottom]);

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    setStickToBottom(nearBottom);
  };

  const submit = () => {
    const text = input.trim();
    if (!text || streaming) return;
    if (!traceReady) return;
    if (!configured) return;
    setInput('');
    onSend(text);
    requestAnimationFrame(() => {
      const el = scrollRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    });
  };

  const onKeyDown = (e: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      submit();
    }
  };

  /* auto-resize textarea */
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(160, el.scrollHeight)}px`;
  }, [input]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Header */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-slate-800/80 bg-[#0a101d]/95 px-3 py-2 backdrop-blur">
        <div className="min-w-0">
          <div className="flex min-w-0 items-center gap-1.5">
            <h2 className="shrink-0 text-sm font-semibold text-slate-100">AI 诊断助手</h2>
            {hasAnyModel ? (
              <span className="inline-flex min-w-0 items-center gap-1">
                <span
                  className={`h-1.5 w-1.5 shrink-0 rounded-full ${configured ? 'bg-emerald-400' : 'bg-amber-400'}`}
                />
                <select
                  value={selection ? modelOptionValue(selection.providerId, selection.model) : ''}
                  onChange={(e) => {
                    const next = parseModelOptionValue(e.target.value);
                    if (next) onSelectModel(next.providerId, next.model);
                  }}
                  disabled={streaming}
                  title={
                    configured && config
                      ? `${PROTOCOL_LABELS[config.protocol]} · ${config.baseUrl}（切换后从下一条消息生效）`
                      : '选择当前会话使用的模型'
                  }
                  aria-label="当前会话使用的模型"
                  className="max-w-[210px] rounded-md border border-slate-700 bg-slate-900/80 px-1.5 py-0.5 font-mono text-[10px] text-slate-200 outline-none transition focus:border-sky-500/70 disabled:cursor-not-allowed disabled:opacity-60"
                >
                  {!configured ? <option value="">请选择模型</option> : null}
                  {providers.map((p) =>
                    p.models.length > 0 ? (
                      <optgroup key={p.id} label={p.name}>
                        {p.models.map((m) => (
                          <option key={m} value={modelOptionValue(p.id, m)}>
                            {m}
                          </option>
                        ))}
                      </optgroup>
                    ) : null,
                  )}
                </select>
              </span>
            ) : (
              <span className="inline-flex items-center gap-1 rounded-full border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-300">
                <span className="h-1.5 w-1.5 rounded-full bg-amber-400" />
                未配置模型
              </span>
            )}
          </div>
          <div className="mt-0.5 truncate text-[10px] text-slate-500" title={mainFileLabel || undefined}>
            {traceReady ? `上下文：${mainFileLabel || '当前 Trace'}` : '请先在左侧选择或导入 Trace'}
            {configured && activeProvider ? ` · ${activeProvider.name}` : ''}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            onClick={onOpenReport}
            className="inline-flex items-center gap-1 rounded border border-slate-700 bg-slate-800/60 px-2 py-1 text-[11px] text-slate-300 transition hover:border-sky-500/60 hover:text-white"
            title="在中间区域打开本地 .md 报告并渲染"
          >
            <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.8">
              <path d="M12 5v9m0 0l-4-4m4 4l4-4" strokeLinecap="round" strokeLinejoin="round" />
              <path d="M4 19a2 2 0 002 2h12a2 2 0 002-2V7M8 3h8l4 4" strokeLinecap="round" />
            </svg>
            打开本地报告
          </button>
          <button
            type="button"
            onClick={onOpenSettings}
            className="inline-flex h-7 w-7 items-center justify-center rounded border border-slate-700 bg-slate-800/60 text-slate-300 transition hover:border-sky-500/60 hover:text-white"
            title="AI 模型设置"
          >
            <svg viewBox="0 0 24 24" className="h-4 w-4" fill="none" stroke="currentColor" strokeWidth="1.7">
              <circle cx="12" cy="12" r="3" />
              <path d="M19.4 15a1.65 1.65 0 00.33 1.82l.06.06a2 2 0 11-2.83 2.83l-.06-.06a1.65 1.65 0 00-1.82-.33 1.65 1.65 0 00-1 1.51V21a2 2 0 11-4 0v-.09a1.65 1.65 0 00-1.08-1.51 1.65 1.65 0 00-1.82.33l-.06.06a2 2 0 11-2.83-2.83l.06-.06a1.65 1.65 0 00.33-1.82 1.65 1.65 0 00-1.51-1H3a2 2 0 110-4h.09a1.65 1.65 0 001.51-1.08 1.65 1.65 0 00-.33-1.82l-.06-.06a2 2 0 112.83-2.83l.06.06a1.65 1.65 0 001.82.33h.08a1.65 1.65 0 001-1.51V3a2 2 0 114 0v.09a1.65 1.65 0 001 1.51h.08a1.65 1.65 0 001.82-.33l.06-.06a2 2 0 112.83 2.83l-.06.06a1.65 1.65 0 00-.33 1.82v.08a1.65 1.65 0 001.51 1H21a2 2 0 110 4h-.09a1.65 1.65 0 00-1.51 1z" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        </div>
      </div>

      {!configured && configLoaded ? (
        <div className="mx-3 mt-2 flex items-start justify-between gap-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-2.5 py-2 text-[11px] text-amber-200">
          <span className="leading-relaxed">
            尚未配置 AI 模型。点击右上角齿轮，在「AI 模型设置」中添加模型提供商并选择模型后即可开始诊断。
          </span>
          <button
            type="button"
            onClick={onOpenSettings}
            className="shrink-0 rounded border border-amber-400/40 px-1.5 py-0.5 text-[10px] text-amber-100 transition hover:bg-amber-500/20"
          >
            立即配置
          </button>
        </div>
      ) : null}

      {chatError ? (
        <div className="mx-3 mt-2 flex items-start justify-between gap-2 rounded-lg border border-rose-500/40 bg-rose-500/10 px-2.5 py-2 text-[11px] leading-relaxed text-rose-200">
          <div className="min-w-0">
            <div className="font-medium">AI 请求出错</div>
            <div className="mt-0.5 break-words font-mono text-[10px] opacity-90">{chatError}</div>
          </div>
          <button
            type="button"
            onClick={onDismissError}
            className="shrink-0 rounded p-0.5 text-rose-300 transition hover:bg-rose-500/20"
            title="关闭错误提示"
          >
            <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="2">
              <path d="M6 6l12 12M18 6L6 18" strokeLinecap="round" />
            </svg>
          </button>
        </div>
      ) : null}

      {/* Chat area */}
      <div
        ref={scrollRef}
        onScroll={handleScroll}
        className="min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-3"
      >
        {turns.length === 0 ? (
          <div className="flex h-full flex-col items-center justify-center gap-2 px-4 text-center">
            <div className="flex h-11 w-11 items-center justify-center rounded-xl border border-slate-700 bg-slate-900/70 text-slate-500">
              <svg viewBox="0 0 24 24" className="h-5 w-5" fill="none" stroke="currentColor" strokeWidth="1.5">
                <path d="M21 12a8 8 0 01-8 8H7l-4 3V12a8 8 0 018-8h2a8 8 0 018 8z" strokeLinejoin="round" />
              </svg>
            </div>
            <div className="text-xs text-slate-400">还没有对话</div>
            <p className="max-w-[260px] text-[11px] leading-relaxed text-slate-500">
              {traceReady
                ? '在中间栏点击「让 AI 做全局体检」或某个锚点的「让 AI 诊断此卡顿」，也可以直接在下方输入问题。AI 会自动调用窗口分析、Span 下钻等工具。'
                : '先在左侧导入 Trace、生成示例数据，或在历史中选择一条 Trace。'}
            </p>
          </div>
        ) : null}

        {turns.map((turn) => {
          const hasConclusion = turn.assistant.parts.some(
            (p) => p.type === 'text' && p.text.trim().length > 0,
          );
          return (
            <div key={turn.id} className="space-y-2">
              {/* user bubble */}
              <div className="flex justify-end">
                <div className="max-w-[88%] rounded-xl rounded-br-sm border border-sky-500/30 bg-sky-500/10 px-3 py-2 text-[12px] leading-relaxed text-sky-50">
                  <div className="whitespace-pre-wrap break-words">{turn.user}</div>
                </div>
              </div>
              {/* assistant */}
              <div className="flex justify-start">
                <div className="w-full max-w-[96%] space-y-1.5 rounded-xl rounded-bl-sm border border-slate-800 bg-slate-900/60 px-3 py-2">
                  <div className="flex items-center gap-1.5 text-[10px] text-slate-500">
                    <span className="inline-flex h-4 w-4 items-center justify-center rounded bg-gradient-to-br from-sky-500/30 to-violet-500/30 text-[8px] text-sky-200">
                      AI
                    </span>
                    PerfAnalyzer 助手
                    {turn.assistant.parts.some((p) => p.type === 'tool' && p.state === 'running') ? (
                      <span className="inline-flex items-center gap-1 text-sky-300">
                        <Spinner className="h-2.5 w-2.5" /> 工具运行中
                      </span>
                    ) : null}
                  </div>
                  {turn.assistant.parts.length === 0 ? (
                    <div className="flex items-center gap-2 py-1 text-[11px] text-slate-400">
                      <Spinner className="h-3 w-3" /> 正在思考…
                    </div>
                  ) : null}
                  {turn.assistant.parts.map((part) =>
                    part.type === 'tool' ? (
                      <ToolCapsule key={part.id} tool={part} />
                    ) : (
                      <div key={part.id} className="min-w-0">
                        <MarkdownView content={part.text} />
                      </div>
                    ),
                  )}
                  {hasConclusion ? (
                    <div className="flex items-center justify-end border-t border-slate-800/60 pt-1.5">
                      <button
                        type="button"
                        onClick={() => onExportTurn(turn.id)}
                        disabled={streaming}
                        title={
                          streaming
                            ? '等待当前 AI 输出完成后再导出'
                            : '只导出本轮的 AI 结论为 Markdown 报告'
                        }
                        className="inline-flex items-center gap-1 rounded border border-slate-700 bg-slate-800/60 px-2 py-1 text-[10px] text-slate-300 transition hover:border-sky-500/60 hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
                      >
                        <svg viewBox="0 0 24 24" className="h-3 w-3" fill="none" stroke="currentColor" strokeWidth="1.8">
                          <path d="M12 3v12m0 0l-4-4m4 4l4-4M4 17v2a2 2 0 002 2h12a2 2 0 002-2v-2" strokeLinecap="round" strokeLinejoin="round" />
                        </svg>
                        导出本轮结论
                      </button>
                    </div>
                  ) : null}
                </div>
              </div>
            </div>
          );
        })}
      </div>

      {/* Input */}
      <div className="shrink-0 border-t border-slate-800/80 bg-[#0a101d]/95 px-3 py-2.5">
        {!traceReady ? (
          <div className="mb-1.5 text-[10px] text-slate-500">请先在左侧选择一条 Trace，再向 AI 提问。</div>
        ) : !configured ? (
          <div className="mb-1.5 text-[10px] text-amber-400/80">请先添加模型提供商并选择模型。</div>
        ) : null}
        <div
          className={`flex items-end gap-2 rounded-xl border bg-slate-900/70 px-2.5 py-2 transition ${
            canSend || streaming ? 'border-slate-600' : 'border-slate-800'
          } focus-within:border-sky-500/60`}
        >
          <textarea
            ref={textareaRef}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={onKeyDown}
            rows={1}
            placeholder={
              streaming
                ? 'AI 正在分析，请稍候…'
                : traceReady && configured
                  ? '输入问题，Enter 发送，Shift+Enter 换行…'
                  : '导入 Trace 并配置模型后可提问'
            }
            disabled={streaming || !traceReady || !configured}
            className="max-h-40 min-h-[24px] flex-1 resize-none bg-transparent text-xs leading-relaxed text-slate-100 placeholder-slate-600 outline-none disabled:cursor-not-allowed"
          />
          {streaming ? (
            <button
              type="button"
              onClick={onStop}
              className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-rose-500/50 bg-rose-500/15 px-2.5 py-1.5 text-xs font-medium text-rose-200 transition hover:bg-rose-500/25"
              title="停止生成"
            >
              <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="currentColor">
                <rect x="6" y="6" width="12" height="12" rx="2" />
              </svg>
              停止
            </button>
          ) : (
            <button
              type="button"
              onClick={submit}
              disabled={!canSend}
              className="inline-flex shrink-0 items-center gap-1 rounded-lg bg-sky-600 px-2.5 py-1.5 text-xs font-medium text-white transition hover:bg-sky-500 disabled:cursor-not-allowed disabled:bg-slate-800 disabled:text-slate-500"
              title="发送（Enter）"
            >
              <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="2">
                <path d="M4 12l16-8-6 8 6 8-16-8z" strokeLinejoin="round" />
              </svg>
              发送
            </button>
          )}
        </div>
        <div className="mt-1.5 flex items-center justify-between text-[10px] text-slate-600">
          <span>AI 输出基于真实工具数据，仅供参考</span>
          <span>{streaming ? '生成中…' : 'Enter 发送 · Shift+Enter 换行'}</span>
        </div>
      </div>
    </div>
  );
}
