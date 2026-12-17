import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  KeyboardEvent as ReactKeyboardEvent,
  MouseEvent as ReactMouseEvent,
  PointerEvent as ReactPointerEvent,
} from 'react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { open, save } from '@tauri-apps/plugin-dialog';
import { readTextFile, writeTextFile } from '@tauri-apps/plugin-fs';
import { load as loadStore } from '@tauri-apps/plugin-store';
import type { ModelMessage } from 'ai';
import { api, errText } from './api';
import {
  buildAnchorPrompt,
  buildGlobalCheckupPrompt,
  buildSpanPrompt,
  buildSystemPrompt,
  isConfigComplete,
  streamChatTurn,
} from './ai';
import type {
  AnomalyAnchor,
  ChatTurn,
  DeviceInfo,
  HistoryItem,
  ImportResult,
  LlmConfig,
  LlmProvider,
  LlmSelection,
  MainTrace,
  ReportPreview,
  SpanStat,
  ToastItem,
  ToastKind,
  ToolCapsuleData,
} from './types';
import { baseName, formatDuration } from './lib/format';
import { normalizeProtocol, reconcileSelection, resolveLlmConfig } from './lib/llm';
import LeftPanel from './components/LeftPanel';
import CenterPanel from './components/CenterPanel';
import RightPanel from './components/RightPanel';
import SettingsModal from './components/SettingsModal';

/** 清洗从 settings.json 读出的提供商列表，丢弃结构不合法的项。 */
function sanitizeProviders(raw: unknown): LlmProvider[] {
  if (!Array.isArray(raw)) return [];
  const out: LlmProvider[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const p = item as Record<string, unknown>;
    const id = typeof p.id === 'string' ? p.id.trim() : '';
    if (!id || seen.has(id)) continue;
    const models = Array.isArray(p.models)
      ? Array.from(
          new Set(
            p.models
              .filter((m): m is string => typeof m === 'string' && m.trim().length > 0)
              .map((m) => m.trim()),
          ),
        )
      : [];
    out.push({
      id,
      name: typeof p.name === 'string' && p.name.trim() ? p.name.trim() : id,
      protocol: normalizeProtocol(p.protocol),
      baseUrl: typeof p.baseUrl === 'string' ? p.baseUrl.trim() : '',
      apiKey: typeof p.apiKey === 'string' ? p.apiKey : '',
      models,
    });
    seen.add(id);
  }
  return out;
}

/** 把旧版单配置（store key "llm"）迁移为一个提供商。 */
function migrateLegacyConfig(saved: unknown): { providers: LlmProvider[]; selection: LlmSelection | null } | null {
  if (!saved || typeof saved !== 'object') return null;
  const s = saved as Record<string, unknown>;
  const baseUrl = typeof s.baseUrl === 'string' ? s.baseUrl.trim() : '';
  const apiKey = typeof s.apiKey === 'string' ? s.apiKey : '';
  const model = typeof s.model === 'string' ? s.model.trim() : '';
  if (!baseUrl && !apiKey && !model) return null;
  let name = '默认提供商';
  try {
    name = new URL(baseUrl).hostname || name;
  } catch {
    // 非法 URL 时保留默认名称
  }
  const provider: LlmProvider = {
    id: 'default',
    name,
    protocol: normalizeProtocol(s.protocol),
    baseUrl,
    apiKey,
    models: model ? [model] : [],
  };
  return {
    providers: [provider],
    selection: model ? { providerId: 'default', model } : null,
  };
}

/* ---------------- resizable workspace layout ---------------- */

interface PaneLayout {
  left: number;
  right: number;
}

type TauriResizeDirection =
  | 'North'
  | 'South'
  | 'East'
  | 'West'
  | 'NorthEast'
  | 'NorthWest'
  | 'SouthEast'
  | 'SouthWest';

const LEFT_MIN = 260;
const LEFT_MAX = 520;
const RIGHT_MIN = 340;
const RIGHT_MAX = 640;
const CENTER_MIN = 420;
const RESIZE_HANDLE_TOTAL = 12; // 两条分隔条各 6px
const LAYOUT_LEFT_KEY = 'pa.layout.leftWidth';
const LAYOUT_RIGHT_KEY = 'pa.layout.rightWidth';

function readStoredWidth(key: string, fallback: number): number {
  try {
    const raw = window.localStorage.getItem(key);
    const value = raw == null ? NaN : Number(raw);
    return Number.isFinite(value) && value > 0 ? value : fallback;
  } catch {
    return fallback;
  }
}

function defaultPaneLayout(viewport: number): PaneLayout {
  return {
    left: viewport >= 1280 ? 340 : 320,
    right: viewport >= 1536 ? 460 : 400,
  };
}

function clampLeftWidth(next: number, right: number, viewport: number): number {
  const max = Math.max(
    LEFT_MIN,
    Math.min(LEFT_MAX, viewport - right - CENTER_MIN - RESIZE_HANDLE_TOTAL),
  );
  return Math.max(LEFT_MIN, Math.min(next, max));
}

function clampRightWidth(next: number, left: number, viewport: number): number {
  const max = Math.max(
    RIGHT_MIN,
    Math.min(RIGHT_MAX, viewport - left - CENTER_MIN - RESIZE_HANDLE_TOTAL),
  );
  return Math.max(RIGHT_MIN, Math.min(next, max));
}

function clampPaneLayout(layout: PaneLayout, viewport: number): PaneLayout {
  let left = Math.max(LEFT_MIN, Math.min(LEFT_MAX, layout.left));
  let right = Math.max(RIGHT_MIN, Math.min(RIGHT_MAX, layout.right));
  const available = viewport - CENTER_MIN - RESIZE_HANDLE_TOTAL;
  if (left + right > available) {
    // 优先压缩较宽的一侧，保证中间区域不小于 CENTER_MIN
    if (right >= left) {
      right = Math.max(RIGHT_MIN, available - left);
      left = Math.max(LEFT_MIN, available - right);
    } else {
      left = Math.max(LEFT_MIN, available - right);
      right = Math.max(RIGHT_MIN, available - left);
    }
  }
  return left === layout.left && right === layout.right ? layout : { left, right };
}

function initialPaneLayout(): PaneLayout {
  const viewport = window.innerWidth;
  const defaults = defaultPaneLayout(viewport);
  const stored: PaneLayout = {
    left: readStoredWidth(LAYOUT_LEFT_KEY, defaults.left),
    right: readStoredWidth(LAYOUT_RIGHT_KEY, defaults.right),
  };
  return clampPaneLayout(stored, viewport);
}

interface ResizeHandleProps {
  side: 'left' | 'right';
  active: boolean;
  onPointerDown: (e: ReactPointerEvent<HTMLDivElement>) => void;
  onKeyDown: (e: ReactKeyboardEvent<HTMLDivElement>) => void;
  onDoubleClick: () => void;
}

function ResizeHandle({ side, active, onPointerDown, onKeyDown, onDoubleClick }: ResizeHandleProps) {
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={side === 'left' ? '调整左侧栏宽度' : '调整右侧栏宽度'}
      tabIndex={0}
      title="拖动调整宽度，双击恢复默认"
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
      onDoubleClick={onDoubleClick}
      className={`group relative z-10 w-1.5 shrink-0 cursor-col-resize touch-none outline-none focus-visible:bg-sky-500/10 ${
        active ? 'bg-sky-500/20' : ''
      }`}
    >
      <div
        className={`pointer-events-none absolute inset-y-0 left-1/2 w-px -translate-x-1/2 transition-colors ${
          active ? 'bg-sky-400' : 'bg-slate-800 group-hover:bg-sky-500/70 group-focus-visible:bg-sky-500/70'
        }`}
      />
      <div
        className={`pointer-events-none absolute left-1/2 top-1/2 h-10 w-1 -translate-x-1/2 -translate-y-1/2 rounded-full transition-colors ${
          active ? 'bg-sky-400' : 'bg-slate-600 group-hover:bg-sky-400 group-focus-visible:bg-sky-400'
        }`}
      />
    </div>
  );
}

function uid(prefix: string): string {
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

function turnToMarkdownReport(
  turn: ChatTurn,
  turnIndex: number,
  mainTrace: MainTrace | null,
  compareItem: HistoryItem | null,
): string {
  const now = new Date();
  const pad = (v: number) => String(v).padStart(2, '0');
  const ts = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())} ${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}`;
  const lines: string[] = [];
  lines.push('# PerfAnalyzer AI 诊断结论');
  lines.push('');
  lines.push(`- 生成时间：${ts}`);
  lines.push(`- 主 Trace：${mainTrace?.fileName ?? '（未选择）'}${mainTrace ? `（${mainTrace.dbPath}）` : ''}`);
  lines.push(
    `- 对比 Trace：${compareItem ? `${compareItem.fileName}（${compareItem.dbPath}）` : '未选择'}`,
  );
  lines.push(`- 对话轮次：第 ${turnIndex + 1} 轮`);
  lines.push('');
  lines.push('## AI 结论');
  lines.push('');
  const conclusion = turn.assistant.parts
    .filter((p) => p.type === 'text')
    .map((p) => (p.type === 'text' ? p.text.trim() : ''))
    .filter((text) => text.length > 0)
    .join('\n\n');
  lines.push(conclusion || '（AI 没有返回文本内容）');
  lines.push('');
  return lines.join('\n');
}

export default function App() {
  const inTauri = isTauri();

  /* ---------------- global state ---------------- */
  const [device, setDevice] = useState<DeviceInfo | null>(null);
  const [deviceLoading, setDeviceLoading] = useState(true);

  const [history, setHistory] = useState<HistoryItem[]>([]);
  const [historyLoading, setHistoryLoading] = useState(false);

  const [mainTrace, setMainTrace] = useState<MainTrace | null>(null);
  const [compareDbPath, setCompareDbPath] = useState<string | null>(null);

  const [droppedPath, setDroppedPath] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const [reportPreview, setReportPreview] = useState<ReportPreview | null>(null);
  const [windowMaximized, setWindowMaximized] = useState(false);

  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const toastIdRef = useRef(1);

  /* ---------------- resizable workspace layout ---------------- */
  const [layout, setLayout] = useState<PaneLayout>(initialPaneLayout);
  const layoutRef = useRef(layout);
  layoutRef.current = layout;
  const [resizingPane, setResizingPane] = useState<'left' | 'right' | null>(null);
  const resizeDragRef = useRef<{
    side: 'left' | 'right';
    startX: number;
    startLeft: number;
    startRight: number;
  } | null>(null);

  useEffect(() => {
    if (!resizingPane) return;
    const onMove = (e: PointerEvent) => {
      const drag = resizeDragRef.current;
      if (!drag) return;
      const delta = e.clientX - drag.startX;
      setLayout((prev) => {
        if (drag.side === 'left') {
          return {
            ...prev,
            left: clampLeftWidth(drag.startLeft + delta, prev.right, window.innerWidth),
          };
        }
        return {
          ...prev,
          right: clampRightWidth(drag.startRight - delta, prev.left, window.innerWidth),
        };
      });
    };
    const finish = () => {
      resizeDragRef.current = null;
      setResizingPane(null);
      document.body.style.userSelect = '';
      document.body.style.cursor = '';
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', finish);
    window.addEventListener('pointercancel', finish);
    return () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', finish);
      window.removeEventListener('pointercancel', finish);
      document.body.style.userSelect = '';
      document.body.style.cursor = '';
    };
  }, [resizingPane]);

  /* 宽度变化后延迟写入 localStorage，避免拖动过程中频繁同步写盘 */
  useEffect(() => {
    const timer = window.setTimeout(() => {
      try {
        window.localStorage.setItem(LAYOUT_LEFT_KEY, String(layout.left));
        window.localStorage.setItem(LAYOUT_RIGHT_KEY, String(layout.right));
      } catch {
        // localStorage 不可用时仅在本次会话生效
      }
    }, 250);
    return () => window.clearTimeout(timer);
  }, [layout]);

  /* 窗口缩放时收缩左右栏，保证中间工作区不小于最小宽度 */
  useEffect(() => {
    const onResize = () => {
      setLayout((prev) => clampPaneLayout(prev, window.innerWidth));
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  /* 切换主 Trace 时退出报告预览，回到新的体检摘要 */
  useEffect(() => {
    setReportPreview(null);
  }, [mainTrace?.dbPath]);

  /* 记录窗口最大化状态：切换按钮图标，并在最大化时禁用边缘拖拽缩放 */
  useEffect(() => {
    if (!inTauri) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    const win = getCurrentWindow();
    void win
      .isMaximized()
      .then((m) => {
        if (!cancelled) setWindowMaximized(m);
      })
      .catch(() => {});
    void win
      .onResized(async () => {
        try {
          const m = await win.isMaximized();
          if (!cancelled) setWindowMaximized(m);
        } catch {
          // 忽略窗口状态查询失败
        }
      })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [inTauri]);

  const notify = useCallback((kind: ToastKind, text: string) => {
    const id = toastIdRef.current++;
    setToasts((prev) => [...prev.slice(-4), { id, kind, text }]);
    window.setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 4500);
  }, []);

  /* ---------------- providers / selection / store ---------------- */
  const [providers, setProviders] = useState<LlmProvider[]>([]);
  const [selection, setSelection] = useState<LlmSelection | null>(null);
  const [configLoaded, setConfigLoaded] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      let loadedProviders: LlmProvider[] = [];
      let loadedSelection: LlmSelection | null = null;
      let migrated = false;
      try {
        const store = await loadStore('settings.json', { autoSave: false });
        const rawProviders = await store.get<unknown>('providers');
        const hasProvidersKey = rawProviders !== undefined && rawProviders !== null;
        loadedProviders = sanitizeProviders(rawProviders);
        const savedSelection = await store.get<unknown>('llmSelection');
        if (savedSelection && typeof savedSelection === 'object') {
          const s = savedSelection as Record<string, unknown>;
          if (typeof s.providerId === 'string' && typeof s.model === 'string') {
            loadedSelection = { providerId: s.providerId, model: s.model };
          }
        }
        if (!hasProvidersKey) {
          // 兼容旧版：把 store key "llm" 里的单份配置迁移为一个默认提供商
          const legacy = migrateLegacyConfig(await store.get<unknown>('llm'));
          if (legacy) {
            loadedProviders = legacy.providers;
            loadedSelection = legacy.selection;
            migrated = true;
          }
        }
        loadedSelection = reconcileSelection(loadedProviders, loadedSelection);
        if (migrated && !cancelled) {
          try {
            await store.set('providers', loadedProviders);
            await store.set('llmSelection', loadedSelection);
            await store.save();
          } catch {
            // 迁移写回失败不影响本次使用，下次保存时会写入新结构
          }
        }
      } catch {
        // Store may be unavailable outside Tauri runtime; keep empty state.
      } finally {
        if (!cancelled) {
          setProviders(loadedProviders);
          setSelection(loadedSelection);
          setConfigLoaded(true);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const saveProviders = useCallback(
    async (nextProviders: LlmProvider[]) => {
      const nextSelection = reconcileSelection(nextProviders, selection);
      try {
        const store = await loadStore('settings.json', { autoSave: false });
        await store.set('providers', nextProviders);
        await store.set('llmSelection', nextSelection);
        await store.save();
      } catch (e) {
        notify('error', `保存配置失败（本地文件可能不可写）：${errText(e)}`);
        throw e;
      }
      setProviders(nextProviders);
      setSelection(nextSelection);
      notify('success', '模型提供商配置已保存');
    },
    [notify, selection],
  );

  const selectModel = useCallback(
    async (providerId: string, model: string) => {
      const provider = providers.find((p) => p.id === providerId);
      if (!provider || !provider.models.includes(model)) return;
      const next: LlmSelection = { providerId, model };
      setSelection(next);
      try {
        const store = await loadStore('settings.json', { autoSave: false });
        await store.set('llmSelection', next);
        await store.save();
      } catch (e) {
        notify('error', `保存当前模型失败：${errText(e)}`);
      }
    },
    [notify, providers],
  );

  /** 当前“提供商 + 模型”解析出的完整接口配置；未配置/失效时为 null。 */
  const resolvedConfig = resolveLlmConfig(providers, selection);

  /* ---------------- device / history ---------------- */
  const loadDevice = useCallback(async () => {
    setDeviceLoading(true);
    try {
      const info = await api.getDeviceInfo();
      setDevice(info);
    } catch (e) {
      notify('error', `读取设备信息失败：${errText(e)}`);
    } finally {
      setDeviceLoading(false);
    }
  }, [notify]);

  const loadHistory = useCallback(async () => {
    setHistoryLoading(true);
    try {
      const items = await api.listTraceHistory();
      setHistory(Array.isArray(items) ? items : []);
    } catch (e) {
      notify('error', `读取历史记录失败：${errText(e)}`);
    } finally {
      setHistoryLoading(false);
    }
  }, [notify]);

  useEffect(() => {
    void loadDevice();
    void loadHistory();
  }, [loadDevice, loadHistory]);

  /* ---------------- drag & drop ---------------- */
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;
    (async () => {
      try {
        const un = await getCurrentWebview().onDragDropEvent((event) => {
          const payload = event.payload;
          if (payload.type === 'enter' || payload.type === 'over') {
            setDragging(true);
          } else if (payload.type === 'leave') {
            setDragging(false);
          } else if (payload.type === 'drop') {
            setDragging(false);
            const paths = payload.paths || [];
            const trace = paths.find((p) => /\.(etl|trace|pftrace|perfetto-trace|ftrace|htrace|txt|dat|data|perf)\/?$/i.test(p) || /\.perf\.data$/i.test(p));
            if (trace) {
              setDroppedPath(trace);
            } else if (paths.length > 0) {
              setDroppedPath(paths[0]);
            }
          }
        });
        if (disposed) un();
        else unlisten = un;
      } catch {
        // Drag-drop event is only available inside Tauri.
      }
    })();
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  /* ---------------- chat state ---------------- */
  const [turns, setTurns] = useState<ChatTurn[]>([]);
  const [streaming, setStreaming] = useState(false);
  const [chatError, setChatError] = useState<string | null>(null);
  const messagesRef = useRef<ModelMessage[]>([]);
  const abortRef = useRef<AbortController | null>(null);
  const streamingRef = useRef(false);
  const turnsRef = useRef<ChatTurn[]>([]);
  turnsRef.current = turns;
  const mainTraceRef = useRef<MainTrace | null>(null);
  mainTraceRef.current = mainTrace;
  const compareRef = useRef<string | null>(null);
  compareRef.current = compareDbPath;
  const configRef = useRef<LlmConfig | null>(resolvedConfig);
  configRef.current = resolvedConfig;

  const resetChat = useCallback(() => {
    messagesRef.current = [];
    turnsRef.current = [];
    setTurns([]);
    setChatError(null);
    abortRef.current?.abort();
    abortRef.current = null;
    setStreaming(false);
    streamingRef.current = false;
  }, []);

  const selectMain = useCallback(
    (next: MainTrace, options?: { keepChat?: boolean }) => {
      const prev = mainTraceRef.current;
      if (prev?.dbPath !== next.dbPath) {
        if (!options?.keepChat) resetChat();
        if (compareRef.current && compareRef.current === next.dbPath) {
          setCompareDbPath(null);
          notify('info', '新的主 Trace 与对比基线相同，已取消对比选择');
        }
      }
      setMainTrace(next);
    },
    [notify, resetChat],
  );

  const handleImportResult = useCallback(
    (result: ImportResult) => {
      if (!result || !result.dbPath) {
        notify('error', '导入结果缺少 dbPath');
        return;
      }
      selectMain({
        dbPath: result.dbPath,
        fileName: baseName(result.sourcePath) || baseName(result.dbPath),
        summary: result.summary,
      });
      void loadHistory();
    },
    [loadHistory, notify, selectMain],
  );

  const handleSelectHistory = useCallback(
    (item: HistoryItem) => {
      selectMain({ dbPath: item.dbPath, fileName: item.fileName, summary: item.summary });
    },
    [selectMain],
  );

  const handleDeleteHistory = useCallback(
    async (item: HistoryItem) => {
      try {
        await api.deleteHistory(item.dbPath);
        if (compareRef.current === item.dbPath) setCompareDbPath(null);
        setHistory((prev) => prev.filter((h) => h.dbPath !== item.dbPath));
        if (mainTraceRef.current?.dbPath === item.dbPath) {
          setMainTrace(null);
          resetChat();
        }
        notify('success', `已删除 ${item.fileName}`);
      } catch (e) {
        notify('error', `删除失败：${errText(e)}`);
      }
    },
    [notify, resetChat],
  );

  /* ---------------- send chat ---------------- */
  const sendMessage = useCallback(
    async (text: string) => {
      const userText = text.trim();
      if (!userText) return;
      if (streamingRef.current) return;
      const trace = mainTraceRef.current;
      const cfg = configRef.current;
      if (!trace) {
        notify('error', '请先选择或导入一条 Trace');
        return;
      }
      if (!cfg || !isConfigComplete(cfg)) {
        notify('error', '请先添加模型提供商，并在对话框顶部选择当前会话使用的模型');
        setSettingsOpen(true);
        return;
      }

      const turnId = uid('turn');
      const newTurn: ChatTurn = {
        id: turnId,
        user: userText,
        assistant: { parts: [] },
      };
      setTurns((prev) => [...prev, newTurn]);
      turnsRef.current = [...turnsRef.current, newTurn];
      setChatError(null);
      setStreaming(true);
      streamingRef.current = true;

      const compareDb = compareRef.current;
      const compareItem = compareDb
        ? (history.find((h) => h.dbPath === compareDb) ?? null)
        : null;
      const compareLabel = compareItem?.fileName ?? (compareDb ? baseName(compareDb) : null);

      const system = buildSystemPrompt({
        summary: trace.summary,
        mainFileLabel: trace.fileName,
        compareDbPath: compareDb,
        compareFileLabel: compareLabel,
      });

      const modelMessages: ModelMessage[] = [...messagesRef.current, { role: 'user', content: userText }];
      messagesRef.current = modelMessages;

      const abort = new AbortController();
      abortRef.current = abort;

      const updateTurnParts = (updater: (parts: ChatTurn['assistant']['parts']) => ChatTurn['assistant']['parts']) => {
        turnsRef.current = turnsRef.current.map((t) =>
          t.id === turnId ? { ...t, assistant: { ...t.assistant, parts: updater(t.assistant.parts) } } : t,
        );
        setTurns(turnsRef.current);
      };

      const assistantText = await streamChatTurn({
        config: cfg,
        system,
        messages: modelMessages,
        dbPath: trace.dbPath,
        compareDbPath: compareDb,
        abortSignal: abort.signal,
        callbacks: {
          onTextDelta: (delta) => {
            updateTurnParts((parts) => {
              const last = parts[parts.length - 1];
              if (last && last.type === 'text') {
                return [...parts.slice(0, -1), { ...last, text: last.text + delta }];
              }
              return [...parts, { type: 'text', id: uid('text'), text: delta }];
            });
          },
          onToolCall: (id, name, input) => {
            updateTurnParts((parts) => {
              const idx = parts.findIndex((p) => p.type === 'tool' && p.id === id);
              const capsule: ToolCapsuleData = {
                id,
                name,
                state: 'running',
                args: input,
                startedAt: Date.now(),
              };
              if (idx >= 0) {
                const next = [...parts];
                next[idx] = { type: 'tool', ...capsule };
                return next;
              }
              const last = parts[parts.length - 1];
              const nextParts =
                last && last.type === 'text' && !last.text.trim() ? parts.slice(0, -1) : parts;
              return [...nextParts, { type: 'tool', ...capsule }];
            });
          },
          onToolResult: (id, _name, output) => {
            updateTurnParts((parts) =>
              parts.map((p) =>
                p.type === 'tool' && p.id === id
                  ? {
                      ...p,
                      state: 'done' as const,
                      result: output,
                      durationMs: Date.now() - p.startedAt,
                    }
                  : p,
              ),
            );
          },
          onToolError: (id, _name, error) => {
            updateTurnParts((parts) =>
              parts.map((p) =>
                p.type === 'tool' && p.id === id
                  ? {
                      ...p,
                      state: 'error' as const,
                      error,
                      durationMs: Date.now() - p.startedAt,
                    }
                  : p,
              ),
            );
          },
          onError: (message) => {
            setChatError(message || 'AI 请求失败');
          },
        },
      });

      const finalText = (assistantText || '').trim();
      if (finalText) {
        messagesRef.current = [...messagesRef.current, { role: 'assistant', content: finalText }];
      }

      abortRef.current = null;
      streamingRef.current = false;
      setStreaming(false);
    },
    [history, notify],
  );

  const handleStop = useCallback(() => {
    abortRef.current?.abort();
  }, []);

  /* ---------------- quick prompts ---------------- */
  const handleDiagnoseAnchor = useCallback(
    (anchor: AnomalyAnchor) => {
      if (!mainTraceRef.current) return;
      void sendMessage(buildAnchorPrompt(anchor));
    },
    [sendMessage],
  );

  const handleGlobalCheckup = useCallback(() => {
    if (!mainTraceRef.current) return;
    void sendMessage(buildGlobalCheckupPrompt());
  }, [sendMessage]);

  const handleInspectSpan = useCallback(
    (span: SpanStat) => {
      if (!mainTraceRef.current) return;
      void sendMessage(buildSpanPrompt(span));
    },
    [sendMessage],
  );

  /* ---------------- report export / open ---------------- */
  const handleExportTurn = useCallback(async (turnId: string) => {
    if (streamingRef.current) {
      notify('info', 'AI 正在生成，请等待本轮结论输出完成后再导出');
      return;
    }
    const turnIndex = turnsRef.current.findIndex((t) => t.id === turnId);
    const turn = turnIndex >= 0 ? turnsRef.current[turnIndex] : null;
    if (!turn) return;
    const hasConclusion = turn.assistant.parts.some(
      (p) => p.type === 'text' && p.text.trim().length > 0,
    );
    if (!hasConclusion) {
      notify('info', '本轮暂无 AI 结论正文，无法导出');
      return;
    }
    try {
      const compareItem = compareDbPath ? (history.find((h) => h.dbPath === compareDbPath) ?? null) : null;
      const content = turnToMarkdownReport(turn, turnIndex, mainTraceRef.current, compareItem);
      const now = new Date();
      const stamp = `${now.getFullYear()}${String(now.getMonth() + 1).padStart(2, '0')}${String(now.getDate()).padStart(2, '0')}-${String(now.getHours()).padStart(2, '0')}${String(now.getMinutes()).padStart(2, '0')}`;
      const path = await save({
        defaultPath: `PerfAnalyzer-第${turnIndex + 1}轮结论-${stamp}.md`,
        filters: [{ name: 'Markdown', extensions: ['md'] }],
      });
      if (!path) return;
      try {
        await writeTextFile(path, content);
      } catch {
        await invoke('save_report', { path, content });
      }
      // 导出完成后自动在中间区域预览本轮结论
      setReportPreview({ content, path });
      notify('success', `第 ${turnIndex + 1} 轮结论已导出，并在中间区域打开预览：${path}`);
    } catch (e) {
      notify('error', `导出本轮结论失败：${errText(e)}`);
    }
  }, [compareDbPath, history, notify]);

  const handleOpenReport = useCallback(async () => {
    try {
      const selected = await open({
        multiple: false,
        directory: false,
        filters: [{ name: 'Markdown', extensions: ['md'] }],
      });
      if (typeof selected !== 'string' || !selected) return;
      let content: string;
      try {
        content = await readTextFile(selected);
      } catch {
        content = await invoke<string>('read_report', { path: selected });
      }
      setReportPreview({ content, path: selected });
      notify('success', '已在中间区域打开报告预览');
    } catch (e) {
      notify('error', `打开报告失败：${errText(e)}`);
    }
  }, [notify]);

  const compareItem = compareDbPath ? history.find((h) => h.dbPath === compareDbPath) : null;
  const compareFileLabel = compareItem?.fileName ?? (compareDbPath ? baseName(compareDbPath) : null);

  /* ---------------- resize handlers ---------------- */
  const beginResize = (side: 'left' | 'right', e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // 忽略不支持 pointer capture 的环境
    }
    resizeDragRef.current = {
      side,
      startX: e.clientX,
      startLeft: layoutRef.current.left,
      startRight: layoutRef.current.right,
    };
    setResizingPane(side);
    document.body.style.userSelect = 'none';
    document.body.style.cursor = 'col-resize';
  };

  const resizeKeyDown = (side: 'left' | 'right', e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
    e.preventDefault();
    const step = e.shiftKey ? 48 : 16;
    const delta = e.key === 'ArrowRight' ? step : -step;
    setLayout((prev) => {
      if (side === 'left') {
        return { ...prev, left: clampLeftWidth(prev.left + delta, prev.right, window.innerWidth) };
      }
      return { ...prev, right: clampRightWidth(prev.right - delta, prev.left, window.innerWidth) };
    });
  };

  const resetLayout = () => {
    setLayout(clampPaneLayout(defaultPaneLayout(window.innerWidth), window.innerWidth));
  };

  /* ---------------- frameless window controls ---------------- */
  const minimizeWindow = () => {
    if (!inTauri) return;
    void getCurrentWindow().minimize().catch(() => {});
  };

  const toggleMaximizeWindow = () => {
    if (!inTauri) return;
    void getCurrentWindow().toggleMaximize().catch(() => {});
  };

  const closeWindow = () => {
    if (!inTauri) return;
    void getCurrentWindow().close().catch(() => {});
  };

  /** 标题栏空白处：按住拖动窗口，双击最大化/还原（交互控件不触发拖动）。 */
  const handleTitlebarMouseDown = (e: ReactMouseEvent<HTMLElement>) => {
    if (e.button !== 0 || !inTauri) return;
    const target = e.target as HTMLElement;
    if (target.closest('button, select, input, textarea, a, [data-no-drag]')) return;
    e.preventDefault();
    const win = getCurrentWindow();
    if (e.detail >= 2) {
      void win.toggleMaximize().catch(() => {});
    } else {
      void win.startDragging().catch(() => {});
    }
  };

  const beginWindowResize = (direction: TauriResizeDirection, e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || !inTauri) return;
    e.preventDefault();
    void getCurrentWindow().startResizeDragging(direction).catch(() => {});
  };

  return (
    <div className={`flex h-full flex-col ${dragging ? 'app-dragging' : ''}`}>
      {/* 沉浸式标题栏：原生窗口边框已隐藏，此栏同时承担窗口拖动 / 双击缩放 / 窗口控制 */}
      <header
        onMouseDown={handleTitlebarMouseDown}
        className="flex h-11 shrink-0 select-none items-center justify-between gap-3 border-b border-white/[0.06] bg-gradient-to-b from-[#0b1324]/95 to-[#080d18]/85 px-3 backdrop-blur-xl"
      >
        <div className="flex min-w-0 items-center gap-2">
          <div className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md bg-gradient-to-br from-sky-500 to-violet-600 text-[10px] font-bold text-white shadow-lg shadow-sky-900/40">
            PA
          </div>
          <div className="min-w-0 leading-tight">
            <div className="truncate text-sm font-semibold tracking-tight text-slate-100">PerfAnalyzer</div>
            <div className="truncate text-[9px] text-slate-500">Windows ETW / macOS xctrace / Linux Perfetto / Android Perfetto / HarmonyOS hitrace · 性能诊断工作台</div>
          </div>
        </div>
        <div className="flex min-w-0 flex-1 items-center justify-center gap-2 text-[11px] text-slate-400">
          {mainTrace ? (
            <span className="hidden max-w-[360px] truncate sm:inline" title={mainTrace.dbPath}>
              当前 Trace：<span className="text-slate-200">{mainTrace.fileName}</span>
              <span className="ml-1.5 text-slate-500">
                {formatDuration(mainTrace.summary?.durationMs)} · 目标 {mainTrace.summary?.targetFps} FPS
              </span>
            </span>
          ) : (
            <span className="text-slate-600">未选择 Trace</span>
          )}
          {compareDbPath ? (
            <span className="inline-flex shrink-0 items-center gap-1 rounded border border-violet-500/40 bg-violet-500/10 px-1.5 py-0.5 text-[10px] text-violet-200">
              对比：{compareFileLabel}
            </span>
          ) : null}
        </div>
        {inTauri ? (
          <div className="flex shrink-0 items-stretch self-stretch" data-no-drag="true">
            <button
              type="button"
              onClick={minimizeWindow}
              title="最小化"
              aria-label="最小化"
              className="flex w-11 items-center justify-center text-slate-400 transition hover:bg-white/10 hover:text-slate-100"
            >
              <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.8">
                <path d="M5 12h14" strokeLinecap="round" />
              </svg>
            </button>
            <button
              type="button"
              onClick={toggleMaximizeWindow}
              title={windowMaximized ? '还原' : '最大化'}
              aria-label={windowMaximized ? '还原' : '最大化'}
              className="flex w-11 items-center justify-center text-slate-400 transition hover:bg-white/10 hover:text-slate-100"
            >
              {windowMaximized ? (
                <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.6">
                  <rect x="7" y="4.5" width="11" height="11" rx="1" />
                  <path d="M10 8.5h6.5a1 1 0 011 1v9a1 1 0 01-1 1H7.5a1 1 0 01-1-1v-8" />
                </svg>
              ) : (
                <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.6">
                  <rect x="5" y="5" width="14" height="14" rx="1" />
                </svg>
              )}
            </button>
            <button
              type="button"
              onClick={closeWindow}
              title="关闭"
              aria-label="关闭"
              className="flex w-11 items-center justify-center text-slate-400 transition hover:bg-[#e81123] hover:text-white"
            >
              <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.8">
                <path d="M6 6l12 12M18 6L6 18" strokeLinecap="round" />
              </svg>
            </button>
          </div>
        ) : null}
      </header>

      {/* 3-column */}
      <div className={`flex min-h-0 flex-1 ${resizingPane ? 'cursor-col-resize select-none' : ''}`}>
        <aside style={{ width: layout.left }} className="shrink-0 bg-[#0a101d]/70">
          <LeftPanel
            device={device}
            deviceLoading={deviceLoading}
            onRefreshDevice={() => void loadDevice()}
            mainTrace={mainTrace}
            compareDbPath={compareDbPath}
            history={history}
            historyLoading={historyLoading}
            onRefreshHistory={() => void loadHistory()}
            onSelectMain={handleSelectHistory}
            onSelectCompare={(db) => {
              if (db && mainTraceRef.current?.dbPath === db) {
                notify('info', '当前主 Trace 不能同时设为对比基线');
                return;
              }
              setCompareDbPath(db);
              if (db) notify('info', '已设为对比基线（对比模式）');
            }}
            onDeleteHistory={(item) => void handleDeleteHistory(item)}
            onTraceLoaded={handleImportResult}
            droppedPath={droppedPath}
            onDroppedConsumed={() => setDroppedPath(null)}
            notify={notify}
          />
        </aside>

        <ResizeHandle
          side="left"
          active={resizingPane === 'left'}
          onPointerDown={(e) => beginResize('left', e)}
          onKeyDown={(e) => resizeKeyDown('left', e)}
          onDoubleClick={resetLayout}
        />

        <main className="min-w-0 flex-1 bg-[#070c16]/40">
          <CenterPanel
            mainTrace={mainTrace}
            compareFileLabel={compareFileLabel}
            reportPreview={reportPreview}
            onCloseReport={() => setReportPreview(null)}
            onDiagnoseAnchor={handleDiagnoseAnchor}
            onInspectSpan={handleInspectSpan}
            onGlobalCheckup={handleGlobalCheckup}
            aiBusy={streaming}
          />
        </main>

        <ResizeHandle
          side="right"
          active={resizingPane === 'right'}
          onPointerDown={(e) => beginResize('right', e)}
          onKeyDown={(e) => resizeKeyDown('right', e)}
          onDoubleClick={resetLayout}
        />

        <aside style={{ width: layout.right }} className="shrink-0 bg-[#0a101d]/70">
          <RightPanel
            config={resolvedConfig}
            providers={providers}
            selection={selection}
            onSelectModel={(providerId, model) => void selectModel(providerId, model)}
            configLoaded={configLoaded}
            traceReady={!!mainTrace}
            mainFileLabel={mainTrace?.fileName ?? null}
            turns={turns}
            streaming={streaming}
            chatError={chatError}
            onDismissError={() => setChatError(null)}
            onSend={(text) => void sendMessage(text)}
            onStop={handleStop}
            onOpenSettings={() => setSettingsOpen(true)}
            onExportTurn={(turnId) => void handleExportTurn(turnId)}
            onOpenReport={() => void handleOpenReport()}
          />
        </aside>
      </div>

      {/* drag overlay */}
      {dragging ? (
        <div className="drop-overlay pointer-events-none fixed inset-0 z-40 flex items-center justify-center bg-sky-950/60 backdrop-blur-sm">
          <div className="rounded-2xl border-2 border-dashed border-sky-400/70 bg-slate-900/80 px-10 py-8 text-center shadow-2xl">
            <div className="text-sm font-medium text-sky-200">松开鼠标以载入 Trace 文件</div>
            <div className="mt-1 text-[11px] text-slate-400">支持 Windows .etl、macOS .trace、Linux .pftrace/.perf.data/.ftrace.txt、Android .pftrace 与 HarmonyOS .ftrace/.htrace</div>
          </div>
        </div>
      ) : null}

      {/* settings modal */}
      <SettingsModal
        open={settingsOpen}
        providers={providers}
        onClose={() => setSettingsOpen(false)}
        onSave={saveProviders}
      />

      {/* 无边框窗口的边缘/角落缩放热区（最大化时隐藏） */}
      {inTauri && !windowMaximized ? (
        <>
          <div
            className="fixed left-2 right-[150px] top-0 z-[70] h-1.5 cursor-ns-resize"
            onPointerDown={(e) => beginWindowResize('North', e)}
          />
          <div
            className="fixed bottom-0 left-2 right-2 z-[70] h-1.5 cursor-ns-resize"
            onPointerDown={(e) => beginWindowResize('South', e)}
          />
          <div
            className="fixed bottom-2 left-0 top-2 z-[70] w-1.5 cursor-ew-resize"
            onPointerDown={(e) => beginWindowResize('West', e)}
          />
          <div
            className="fixed bottom-2 right-0 top-2 z-[70] w-1.5 cursor-ew-resize"
            onPointerDown={(e) => beginWindowResize('East', e)}
          />
          <div
            className="fixed left-0 top-0 z-[71] h-2.5 w-2.5 cursor-nwse-resize"
            onPointerDown={(e) => beginWindowResize('NorthWest', e)}
          />
          <div
            className="fixed right-0 top-0 z-[71] h-2.5 w-2.5 cursor-nesw-resize"
            onPointerDown={(e) => beginWindowResize('NorthEast', e)}
          />
          <div
            className="fixed bottom-0 left-0 z-[71] h-2.5 w-2.5 cursor-nesw-resize"
            onPointerDown={(e) => beginWindowResize('SouthWest', e)}
          />
          <div
            className="fixed bottom-0 right-0 z-[71] h-2.5 w-2.5 cursor-nwse-resize"
            onPointerDown={(e) => beginWindowResize('SouthEast', e)}
          />
        </>
      ) : null}

      {/* toasts */}
      <div className="pointer-events-none fixed bottom-3 right-3 z-[60] flex w-[320px] max-w-[80vw] flex-col gap-2">
        {toasts.map((t) => (
          <div
            key={t.id}
            className={`toast-enter pointer-events-auto flex items-start justify-between gap-2 rounded-lg border px-3 py-2 text-[11px] leading-relaxed shadow-xl backdrop-blur ${
              t.kind === 'success'
                ? 'border-emerald-500/40 bg-emerald-950/90 text-emerald-100'
                : t.kind === 'error'
                  ? 'border-rose-500/40 bg-rose-950/90 text-rose-100'
                  : 'border-sky-500/40 bg-sky-950/90 text-sky-100'
            }`}
          >
            <span className="min-w-0 break-words">{t.text}</span>
            <button
              type="button"
              onClick={() => setToasts((prev) => prev.filter((x) => x.id !== t.id))}
              className="shrink-0 rounded p-0.5 opacity-60 transition hover:opacity-100"
              title="关闭"
            >
              <svg viewBox="0 0 24 24" className="h-3 w-3" fill="none" stroke="currentColor" strokeWidth="2">
                <path d="M6 6l12 12M18 6L6 18" strokeLinecap="round" />
              </svg>
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}
