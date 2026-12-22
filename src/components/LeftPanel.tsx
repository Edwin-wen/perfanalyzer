import { useEffect, useMemo, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { listen } from '@tauri-apps/api/event';
import { api, errText } from '../api';
import type {
  AppleTarget,
  DeviceInfo,
  HistoryItem,
  ImportProgress,
  ImportResult,
  MainTrace,
  ProcessInfo,
  RecordEngine,
  StopRecordResult,
  ToastKind,
} from '../types';
import {
  formatBytes,
  formatDuration,
  formatElapsed,
  formatEpoch,
  formatMs,
  platformLabel,
} from '../lib/format';
import { Badge, EmptyHint, IconButton, SectionTitle, Spinner } from './ui';

interface LeftPanelProps {
  device: DeviceInfo | null;
  deviceLoading: boolean;
  onRefreshDevice: () => void;
  mainTrace: MainTrace | null;
  compareDbPath: string | null;
  history: HistoryItem[];
  historyLoading: boolean;
  onRefreshHistory: () => void;
  onSelectMain: (item: HistoryItem) => void;
  onSelectCompare: (dbPath: string | null) => void;
  onDeleteHistory: (item: HistoryItem) => void;
  onTraceLoaded: (result: ImportResult) => void;
  droppedPath: string | null;
  onDroppedConsumed: () => void;
  notify: (kind: ToastKind, text: string) => void;
}

type RecState = 'idle' | 'starting' | 'recording' | 'stopping';

function parsePdbPaths(text: string): string[] {
  return text
    .split(/[;\r\n]+/)
    .map((s) => s.trim().replace(/^"+|"+$/g, ''))
    .filter(Boolean);
}

/** 读取目标所属平台：android / harmony / native。 */
function targetPlatform(target: AppleTarget | null, hostPlatform: string): 'android' | 'harmony' | 'native' {
  if (target) {
    const p = (target.platform || '').toLowerCase();
    if (p === 'android' || target.kind === 'android') return 'android';
    if (p === 'harmony' || p === 'harmonyos' || p === 'ohos' || target.kind === 'harmony') return 'harmony';
    return 'native';
  }
  return 'native';
}

/** 当前录制目标输出文件扩展名（用于文案提示）。 */
function outputLabelOf(kind: 'android' | 'harmony' | 'native', hostPlatform: string): string {
  if (kind === 'android') return '.pftrace';
  if (kind === 'harmony') return '.ftrace';
  if (hostPlatform === 'windows') return 'ETL';
  if (hostPlatform === 'macos') return '.trace';
  if (hostPlatform === 'linux') return '.pftrace / .perf.data';
  return 'Trace';
}

/** 解析进程名正则过滤配置：每行或用分号分隔，多个正则之间为 OR。 */
function parseProcessFilters(text: string): string[] {
  return Array.from(
    new Set(
      text
        .split(/[;\r\n]+/)
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  );
}

function validateProcessFilters(patterns: string[]): string | null {
  for (const pattern of patterns) {
    try {
      new RegExp(pattern, 'i');
    } catch (e) {
      return `进程过滤正则无效「${pattern}」：${e instanceof Error ? e.message : String(e)}`;
    }
  }
  return null;
}

export default function LeftPanel(props: LeftPanelProps) {
  const {
    device,
    deviceLoading,
    onRefreshDevice,
    mainTrace,
    compareDbPath,
    history,
    historyLoading,
    onRefreshHistory,
    onSelectMain,
    onSelectCompare,
    onDeleteHistory,
    onTraceLoaded,
    droppedPath,
    onDroppedConsumed,
    notify,
  } = props;

  /* ---------------- device ---------------- */
  const platform = (device?.platform || '').toLowerCase();
  const isWindows = platform === 'windows';
  const isMacos = platform === 'macos';
  const isLinux = platform === 'linux';
  const nativeSupported = isWindows || isMacos || isLinux;
  const hasMobileTargets = !!(device?.androidAvailable || device?.harmonyAvailable);
  const linuxPerfUsable =
    !!device &&
    !!device.perfAvailable &&
    (device.isAdmin ||
      (typeof device.perfEventParanoid === 'number' &&
        device.perfEventParanoid >= -1 &&
        device.perfEventParanoid <= 2));
  const hostPlatformName = isMacos ? '本机 macOS（host）' : isWindows ? '本机 Windows（host）' : isLinux ? '本机 Linux（host）' : '本机（host）';

  /* ---------------- record targets (macOS host / iOS / Android / HarmonyOS) ---------------- */
  const [appleTargets, setAppleTargets] = useState<AppleTarget[]>([]);
  const [selectedTargetDevice, setSelectedTargetDevice] = useState<string>(() => {
    try {
      return window.localStorage.getItem('pa.record.targetDevice') ?? 'host';
    } catch {
      return 'host';
    }
  });
  const selectedTarget = appleTargets.find((t) => t.id === selectedTargetDevice) ?? null;
  const targetKind = targetPlatform(selectedTarget, platform);
  const outputLabel = outputLabelOf(targetKind, platform);
  const targetIsMobile = targetKind === 'android' || targetKind === 'harmony';
  const platformSupported = nativeSupported || hasMobileTargets || targetIsMobile;

  useEffect(() => {
    try {
      window.localStorage.setItem('pa.record.targetDevice', selectedTargetDevice);
    } catch {
      // localStorage 不可用时仅本次会话生效
    }
  }, [selectedTargetDevice]);

  useEffect(() => {
    if (!device) return;
    if (!nativeSupported && !hasMobileTargets) {
      // 仍然请求一次，避免 Linux 等宿主连接移动设备时列表为空
    }
    let disposed = false;
    void (async () => {
      try {
        let list: AppleTarget[] = [];
        try {
          list = await api.listRecordTargets();
        } catch {
          list = isMacos ? await api.listAppleTargets() : [];
        }
        if (disposed) return;
        const items = Array.isArray(list) ? list : [];
        setAppleTargets(items);
        const hasHost = nativeSupported;
        setSelectedTargetDevice((prev) => {
          const cur = items.find((t) => t.id === prev);
          if (cur && cur.available) return prev;
          if (!prev || prev === 'host' || prev.startsWith('adb:') || prev.startsWith('hdc:')) {
            // 保留 host（若宿主原生支持），否则选择第一个可用目标
            if (hasHost && (prev === 'host' || !prev)) return 'host';
          }
          const host = items.find((t) => t.id === 'host' && t.available);
          if (host) return host.id;
          const avail = items.find((t) => t.available);
          if (avail) return avail.id;
          // 之前选中的移动设备已断开且宿主原生也不可用时，回落为空（不把失效的 adb:/hdc: 传给录制器）。
          if (prev && (prev.startsWith('adb:') || prev.startsWith('hdc:'))) {
            return hasHost ? 'host' : '';
          }
          return prev ?? (hasHost ? 'host' : '');
        });
      } catch (e) {
        if (!disposed) setProcError(`读取录制目标失败：${errText(e)}`);
      }
    })();
    return () => {
      disposed = true;
    };
  }, [device?.platform, device?.androidAvailable, device?.harmonyAvailable, device?.adbAvailable, device?.hdcAvailable, device?.xctraceAvailable, nativeSupported, hasMobileTargets, isMacos]);

  // 目标变化时重置引擎选择为 auto，避免保留不适用于新目标的引擎
  useEffect(() => {
    setEngine('auto');
    setSelectedPid(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedTargetDevice]);

  useEffect(() => {
    if (!device) return;
    const valid = isLinux
      ? ['auto', 'perfetto', 'tracebox', 'trace-cmd', 'perf']
      : isWindows
        ? ['auto', 'wpr', 'xperf']
        : isMacos
          ? ['auto', 'xctrace']
          : ['auto'];
    if (!valid.includes(engine)) setEngine('auto');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [device?.platform]);

  /* ---------------- processes ---------------- */
  const [processes, setProcesses] = useState<ProcessInfo[]>([]);
  const [procLoading, setProcLoading] = useState(false);
  const [procError, setProcError] = useState<string | null>(null);
  const [procFilter, setProcFilter] = useState('');
  const [selectedPid, setSelectedPid] = useState<number | null>(null);
  const [processFilterText, setProcessFilterText] = useState(() => {
    try {
      return window.localStorage.getItem('pa.process.filter') ?? '';
    } catch {
      return '';
    }
  });

  useEffect(() => {
    try {
      window.localStorage.setItem('pa.process.filter', processFilterText);
    } catch {
      // localStorage 不可用时仅本次会话生效
    }
  }, [processFilterText]);

  const loadProcesses = async () => {
    if (!platformSupported && !selectedTarget) {
      setProcesses([]);
      return;
    }
    setProcLoading(true);
    setProcError(null);
    try {
      const target = selectedTargetDevice.trim();
      const list = await api.listProcesses(target || null);
      setProcesses(Array.isArray(list) ? list : []);
    } catch (e) {
      setProcError(errText(e));
    } finally {
      setProcLoading(false);
    }
  };

  useEffect(() => {
    if (!device) return;
    if (platformSupported || selectedTarget) void loadProcesses();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [device?.platform, selectedTargetDevice]);

  const filteredProcesses = useMemo(() => {
    const q = procFilter.trim().toLowerCase();
    const list = q
      ? processes.filter(
          (p) => p.name.toLowerCase().includes(q) || String(p.pid).includes(q),
        )
      : processes;
    return [...list].sort((a, b) => a.name.localeCompare(b.name) || a.pid - b.pid);
  }, [processes, procFilter]);

  const selectedProcess = selectedPid != null ? processes.find((p) => p.pid === selectedPid) : null;
  const activeProcessFilters = parseProcessFilters(processFilterText);

  /* ---------------- recording ---------------- */
  const [engine, setEngine] = useState<RecordEngine>('auto');
  const [recState, setRecState] = useState<RecState>('idle');
  const [sessionStartedAt, setSessionStartedAt] = useState<number | null>(null);
  const [elapsed, setElapsed] = useState(0);
  const [activeEngine, setActiveEngine] = useState<string | null>(null);
  const [outputPath, setOutputPath] = useState<string | null>(null);
  const [lastStop, setLastStop] = useState<StopRecordResult | null>(null);
  const [recError, setRecError] = useState<string | null>(null);
  const [startupCommand, setStartupCommand] = useState(() => {
    try {
      return window.localStorage.getItem('pa.record.command') ?? '';
    } catch {
      return '';
    }
  });
  const [durationText, setDurationText] = useState(() => {
    try {
      return window.localStorage.getItem('pa.record.seconds') ?? '30';
    } catch {
      return '30';
    }
  });
  const [outputDir, setOutputDir] = useState(() => {
    try {
      return window.localStorage.getItem('pa.record.outputDir') ?? '';
    } catch {
      return '';
    }
  });
  /** 定时录制的预计自动停止时间（仅用于前端倒计时展示，实际停止由后端线程执行）。 */
  const [autoStopAt, setAutoStopAt] = useState<number | null>(null);

  useEffect(() => {
    try {
      window.localStorage.setItem('pa.record.command', startupCommand);
      window.localStorage.setItem('pa.record.seconds', durationText);
      window.localStorage.setItem('pa.record.outputDir', outputDir);
    } catch {
      // localStorage 不可用时仅本次会话生效
    }
  }, [startupCommand, durationText, outputDir]);

  /* 接收后端定时录制自动停止的结果事件 */
  useEffect(() => {
    let disposed = false;
    let unlistenStop: (() => void) | undefined;
    let unlistenError: (() => void) | undefined;
    void (async () => {
      try {
        const stopUn = await listen<StopRecordResult>('record-auto-stopped', (event) => {
          const res = event.payload;
          setLastStop(res);
          setOutputPath(res.etlPath);
          setActiveEngine(res.engine);
          setImportFilePath(res.etlPath);
          setElapsed(res.durationMs);
          setRecState('idle');
          setSessionStartedAt(null);
          setAutoStopAt(null);
          notify('success', `定时录制已自动停止（${formatDuration(res.durationMs)}），已生成录制文件`);
        });
        if (disposed) {
          stopUn();
          return;
        }
        unlistenStop = stopUn;
        const errUn = await listen<string>('record-auto-stop-error', (event) => {
          setRecState('idle');
          setSessionStartedAt(null);
          setAutoStopAt(null);
          const message = event.payload || '自动停止录制失败';
          setRecError(message);
          notify('error', `自动停止录制失败：${message}`);
        });
        if (disposed) errUn();
        else unlistenError = errUn;
      } catch (e) {
        // 非 Tauri 环境（如浏览器预览）没有事件系统，忽略即可；
        // Tauri 环境下若监听注册失败则显式提示，避免录制结束后界面卡在“录制中”。
        if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
          setRecError(`自动停止事件监听失败：${errText(e)}`);
        }
      }
    })();
    return () => {
      disposed = true;
      unlistenStop?.();
      unlistenError?.();
    };
  }, [notify]);

  useEffect(() => {
    if (recState !== 'recording' || sessionStartedAt == null) return;
    setElapsed(Date.now() - sessionStartedAt);
    const timer = setInterval(() => setElapsed(Date.now() - sessionStartedAt), 100);
    return () => clearInterval(timer);
  }, [recState, sessionStartedAt]);

  const engineUsable = (e: RecordEngine): boolean => {
    if (!device) return false;
    if (targetKind === 'android') {
      if (e !== 'auto' && e !== 'perfetto') return false;
      return !!(selectedTarget?.available ?? device.androidAvailable);
    }
    if (targetKind === 'harmony') {
      if (e !== 'auto' && e !== 'hitrace' && !e.startsWith('hitrace:')) return false;
      return !!(selectedTarget?.available ?? device.harmonyAvailable);
    }
    if (!nativeSupported) return false;
    if (isMacos) {
      if (e === 'wpr' || e === 'xperf' || e === 'perfetto' || e === 'hitrace') return false;
      return !!device.xctraceAvailable;
    }
    if (isLinux) {
      const ftrace = !!device.ftraceWritable;
      if (e === 'auto') {
        return (
          (ftrace && (!!device.perfettoAvailable || !!device.traceCmdAvailable)) || linuxPerfUsable
        );
      }
      if (e === 'perfetto' || e === 'tracebox') return ftrace && !!device.perfettoAvailable;
      if (e === 'trace-cmd') return ftrace && !!device.traceCmdAvailable;
      if (e === 'perf') return linuxPerfUsable;
      return false;
    }
    if (e === 'auto') return device.wprUsable || device.xperfAvailable;
    if (e === 'wpr') return device.wprUsable;
    if (e === 'xperf') return device.xperfAvailable;
    return false;
  };

  const handleStart = async () => {
    if (!engineUsable(engine)) return;
    const filterError = validateProcessFilters(activeProcessFilters);
    if (filterError) {
      setRecError(filterError);
      return;
    }
    const secondsRaw = durationText.trim();
    const secondsNum = secondsRaw === '' ? 0 : Number(secondsRaw);
    if (!Number.isFinite(secondsNum) || secondsNum < 0 || secondsNum > 3600) {
      setRecError('录制秒数需为 0 ~ 3600 之间的数字（0 表示手动停止）');
      return;
    }
    const durationSecs = Math.round(secondsNum);
    const command = startupCommand.trim();
    const targetDir = outputDir.trim();
    setRecError(null);
    setLastStop(null);
    setRecState('starting');
    try {
      const res = await api.startRecord({
        targetPid: selectedPid,
        targetProcessName: selectedProcess?.name ?? null,
        engine,
        startupCommand: command || null,
        durationSecs: durationSecs > 0 ? durationSecs : null,
        outputDir: targetDir || null,
        targetDevice: selectedTargetDevice.trim() || null,
      });
      setActiveEngine(res.engine);
      setOutputPath(res.outputPath);
      setSessionStartedAt(res.startedAtMs || Date.now());
      setElapsed(0);
      setAutoStopAt(durationSecs > 0 ? Date.now() + durationSecs * 1000 : null);
      setRecState('recording');
      const notes = [`录制已开始（引擎：${res.engine}）`];
      if (command) notes.push('启动命令已执行');
      if (durationSecs > 0) notes.push(`${durationSecs} 秒后自动停止`);
      notify('success', notes.join('，'));
    } catch (e) {
      setRecState('idle');
      setAutoStopAt(null);
      setRecError(errText(e));
      notify('error', `启动录制失败：${errText(e)}`);
    }
  };

  const handleStop = async () => {
    setRecError(null);
    setRecState('stopping');
    try {
      const res = await api.stopRecord();
      setLastStop(res);
      setOutputPath(res.etlPath);
      setActiveEngine(res.engine);
      setRecState('idle');
      setSessionStartedAt(null);
      setAutoStopAt(null);
      notify('success', `录制已停止，时长 ${formatDuration(res.durationMs)}`);
    } catch (e) {
      const message = errText(e);
      if (message.includes('没有正在进行的录制会话')) {
        // 定时录制刚好已由后端自动停止，直接回到空闲状态
        setRecState('idle');
        setSessionStartedAt(null);
        setAutoStopAt(null);
      } else {
        setRecState('recording');
        setRecError(message);
        notify('error', `停止录制失败：${message}`);
      }
    }
  };

  const handleCancel = async () => {
    if (recState !== 'recording') return;
    setRecError(null);
    try {
      await api.cancelRecord();
      notify('info', '录制已取消');
    } catch (e) {
      notify('error', `取消录制失败：${errText(e)}`);
    } finally {
      setRecState('idle');
      setSessionStartedAt(null);
      setElapsed(0);
      setAutoStopAt(null);
    }
  };

  const canStart = engineUsable(engine) && recState === 'idle';
  const canStop = recState === 'recording';
  const canCancel = recState === 'recording';

  /* ---------------- import ---------------- */
  const [importFilePath, setImportFilePath] = useState('');
  const [pdbText, setPdbText] = useState('');
  const [targetFps, setTargetFps] = useState('60');
  const [importing, setImporting] = useState(false);
  const [importProgress, setImportProgress] = useState<ImportProgress | null>(null);
  const [importError, setImportError] = useState<string | null>(null);
  const [mockLoading, setMockLoading] = useState(false);

  const runImport = async (filePathOverride?: string) => {
    const filePath = (filePathOverride ?? importFilePath).trim();
    if (!filePath) {
      notify('error', '请先选择或拖入一个 Trace 文件（.etl / .trace / .pftrace / .ftrace / .htrace）');
      return;
    }
    if (importing) return;
    const filterError = validateProcessFilters(activeProcessFilters);
    if (filterError) {
      setImportError(filterError);
      notify('error', filterError);
      return;
    }
    setImportError(null);
    setImporting(true);
    setImportProgress({ stage: 'preparing', percent: 0, message: '准备导入…' });
    try {
      const fpsNum = Number(targetFps);
      const symbolPaths = parsePdbPaths(pdbText);
      const request = {
        filePath,
        pdbSearchPaths: symbolPaths,
        symbolPaths,
        targetFps: Number.isFinite(fpsNum) && fpsNum > 0 ? fpsNum : null,
        // 填写进程名正则过滤后，以正则过滤为准，忽略上方单选 PID
        targetPid: activeProcessFilters.length > 0 ? null : selectedPid,
        processNamePatterns: activeProcessFilters,
      };
      const result = await api.importTrace(request, (p) => {
        if (p && typeof p === 'object') setImportProgress(p);
      });
      setImportProgress({ stage: 'done', percent: 100, message: '导入完成' });
      onTraceLoaded(result);
      notify('success', 'Trace 导入完成');
    } catch (e) {
      setImportError(errText(e));
      notify('error', `导入失败：${errText(e)}`);
    } finally {
      setImporting(false);
    }
  };

  const pickTraceFile = async () => {
    try {
      const selected = await open({
        multiple: false,
        directory: false,
        title: '选择 Trace 文件',
        filters: [
          { name: '所有支持的 Trace', extensions: ['etl', 'trace', 'pftrace', 'perfetto-trace', 'ftrace', 'htrace'] },
          { name: 'Windows ETW', extensions: ['etl'] },
          { name: 'Android / Linux Perfetto', extensions: ['pftrace', 'perfetto-trace'] },
          { name: 'Linux ftrace / trace-cmd / perf', extensions: ['txt', 'trace', 'dat', 'data', 'perf'] },
          { name: 'HarmonyOS hitrace', extensions: ['ftrace', 'htrace'] },
          { name: 'Apple xctrace（选择 .trace 包内的文件，或使用“选择目录”）', extensions: ['trace'] },
        ],
      });
      if (typeof selected === 'string' && selected) {
        setImportFilePath(selected);
        setImportError(null);
      }
    } catch (e) {
      notify('error', `打开文件选择框失败：${errText(e)}`);
    }
  };

  const pickEtl = async () => {
    try {
      const selected = isMacos
        ? await open({
            multiple: false,
            directory: true,
            title: '选择 .trace 录制包（目录）',
          })
        : await open({
            multiple: false,
            directory: false,
            filters: [{ name: 'Windows ETW', extensions: ['etl'] }],
          });
      if (typeof selected === 'string' && selected) {
        setImportFilePath(selected);
        setImportError(null);
      }
    } catch (e) {
      notify('error', `打开文件选择框失败：${errText(e)}`);
    }
  };

  const addPdbDir = async () => {
    try {
      const selected = await open({ directory: true, multiple: true });
      const dirs = Array.isArray(selected) ? selected : selected ? [selected] : [];
      if (dirs.length === 0) return;
      setPdbText((prev) => {
        const existing = parsePdbPaths(prev);
        const merged = [...existing];
        for (const d of dirs) if (!merged.includes(d)) merged.push(d);
        return merged.join(';');
      });
    } catch (e) {
      notify('error', `选择符号目录失败：${errText(e)}`);
    }
  };

  const pickOutputDir = async () => {
    try {
      const selected = await open({ directory: true, multiple: false });
      if (typeof selected === 'string' && selected) {
        setOutputDir(selected);
        setRecError(null);
      }
    } catch (e) {
      notify('error', `选择存放目录失败：${errText(e)}`);
    }
  };

  useEffect(() => {
    if (!droppedPath) return;
    if (/\.etl\/?$/i.test(droppedPath)) {
      if (!isWindows) {
        notify('error', 'Windows .etl 解析仅在 Windows 宿主端支持');
      } else {
        setImportFilePath(droppedPath.replace(/\/+$/, ''));
        setImportError(null);
        notify('info', '已接收拖入的 ETL 文件，点击「导入并分析」开始解析');
      }
    } else if (/\.trace\/?$/i.test(droppedPath)) {
      if (!isMacos) {
        notify('error', 'Apple .trace 解析仅在 macOS 宿主端支持');
      } else {
        setImportFilePath(droppedPath.replace(/\/+$/, ''));
        setImportError(null);
        notify('info', '已接收拖入的 .trace 录制包，点击「导入并分析」开始解析');
      }
    } else if (/\.(pftrace|perfetto-trace|ftrace|htrace)\/?$/i.test(droppedPath)) {
      setImportFilePath(droppedPath.replace(/\/+$/, ''));
      setImportError(null);
      notify('info', '已接收拖入的 Trace 文件，点击「导入并分析」开始解析');
    } else if (/\.(txt|trace|dat|data)\/?$/i.test(droppedPath) || /\.perf\.data$/i.test(droppedPath)) {
      if (!isLinux) {
        notify('error', 'Linux ftrace 文本 / trace.dat / perf.data 仅在 Linux 宿主端支持解析');
      } else {
        setImportFilePath(droppedPath.replace(/\/+$/, ''));
        setImportError(null);
        notify('info', '已接收拖入的 Linux Trace 文件，点击「导入并分析」开始解析');
      }
    } else {
      notify('error', '仅支持拖入 .etl / .trace / .pftrace / .ftrace / .htrace / .txt / .trace.dat / .perf.data 文件');
    }
    onDroppedConsumed();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [droppedPath]);

  const handleMock = async () => {
    if (mockLoading) return;
    setMockLoading(true);
    try {
      const result = await api.buildMockTrace();
      onTraceLoaded(result);
      notify('success', '示例数据已生成并加载');
    } catch (e) {
      notify('error', `生成示例数据失败：${errText(e)}`);
    } finally {
      setMockLoading(false);
    }
  };

  const remainingSec =
    recState === 'recording' && autoStopAt != null ? Math.max(0, (autoStopAt - Date.now()) / 1000) : null;

  /* ---------------- history ---------------- */
  return (
    <div className="flex h-full flex-col overflow-y-auto">
      {/* ---------- Device ---------- */}
      <div className="border-b border-slate-800/80">
        <SectionTitle
          title="设备环境"
          right={
            <IconButton title="刷新设备信息" onClick={onRefreshDevice} disabled={deviceLoading}>
              {deviceLoading ? (
                <Spinner className="h-3 w-3" />
              ) : (
                <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="2">
                  <path d="M21 12a9 9 0 11-2.64-6.36M21 3v6h-6" strokeLinecap="round" strokeLinejoin="round" />
                </svg>
              )}
            </IconButton>
          }
        />
        <div className="space-y-2 px-3 pb-3">
          {!device ? (
            <div className="flex items-center gap-2 text-xs text-slate-500">
              {deviceLoading ? <Spinner /> : null}
              {deviceLoading ? '正在读取设备信息…' : '尚未获取设备信息'}
            </div>
          ) : (
            <>
              <div className="flex flex-wrap items-center gap-1.5">
                <Badge className="border border-sky-500/30 bg-sky-500/10 text-sky-300">
                  {platformLabel(device.platform)}
                </Badge>
                {isWindows ? (
                  <Badge className="border border-emerald-500/30 bg-emerald-500/10 text-emerald-300">
                    Windows ETL 录制已启用
                  </Badge>
                ) : isMacos ? (
                  <Badge
                    className={
                      device.xctraceAvailable
                        ? 'border border-emerald-500/30 bg-emerald-500/10 text-emerald-300'
                        : 'border border-amber-500/30 bg-amber-500/10 text-amber-300'
                    }
                  >
                    {device.xctraceAvailable ? 'xctrace 录制已启用' : 'xctrace 不可用'}
                  </Badge>
                ) : isLinux ? (
                  <Badge
                    className={
                      device.perfettoUsable
                        ? 'border border-emerald-500/30 bg-emerald-500/10 text-emerald-300'
                        : device.ftraceWritable
                          ? 'border border-amber-500/30 bg-amber-500/10 text-amber-300'
                          : 'border border-slate-700 bg-slate-800 text-slate-400'
                    }
                  >
                    {device.perfettoUsable
                      ? 'Linux Perfetto 录制已启用'
                      : device.ftraceWritable
                        ? 'Linux 录制工具待配置'
                        : 'Linux 录制需要权限'}
                  </Badge>
                ) : (
                  <Badge className="border border-slate-700 bg-slate-800 text-slate-400">宿主原生录制受限</Badge>
                )}
                {device.androidAvailable ? (
                  <Badge className="border border-emerald-500/30 bg-emerald-500/10 text-emerald-300">
                    Android 设备已连接
                  </Badge>
                ) : null}
                {device.harmonyAvailable ? (
                  <Badge className="border border-emerald-500/30 bg-emerald-500/10 text-emerald-300">
                    HarmonyOS 设备已连接
                  </Badge>
                ) : null}
                {device.adbAvailable && !device.androidAvailable ? (
                  <Badge className="border border-amber-500/30 bg-amber-500/10 text-amber-300">adb 已找到</Badge>
                ) : null}
                {device.hdcAvailable && !device.harmonyAvailable ? (
                  <Badge className="border border-amber-500/30 bg-amber-500/10 text-amber-300">hdc 已找到</Badge>
                ) : null}
                {isWindows || isLinux ? (
                  <Badge
                    className={
                      device.isAdmin
                        ? 'border border-emerald-500/30 bg-emerald-500/10 text-emerald-300'
                        : 'border border-slate-700 bg-slate-800 text-slate-400'
                    }
                    title={isLinux ? 'Linux ftrace 录制通常需要 root 或 tracefs 写权限' : '录制 ETW 通常需要管理员权限'}
                  >
                    {isLinux ? (device.isAdmin ? 'root' : '非 root') : device.isAdmin ? '管理员' : '非管理员'}
                  </Badge>
                ) : null}
              </div>
              {isWindows ? (
                <div className="grid grid-cols-2 gap-1.5 text-[11px]">
                  <div className="flex items-center justify-between rounded border border-slate-800 bg-slate-900/60 px-2 py-1">
                    <span className="text-slate-500">WPR</span>
                    <span className={device.wprUsable ? 'text-emerald-300' : device.wprAvailable ? 'text-amber-300' : 'text-rose-300'}>
                      {device.wprUsable ? '可用' : device.wprAvailable ? '存在但不可用' : '不可用'}
                    </span>
                  </div>
                  <div className="flex items-center justify-between rounded border border-slate-800 bg-slate-900/60 px-2 py-1">
                    <span className="text-slate-500">xperf</span>
                    <span className={device.xperfAvailable ? 'text-emerald-300' : 'text-rose-300'}>
                      {device.xperfAvailable ? '可用' : '不可用'}
                    </span>
                  </div>
                </div>
              ) : isMacos ? (
                <div className="grid grid-cols-2 gap-1.5 text-[11px]">
                  <div className="flex items-center justify-between rounded border border-slate-800 bg-slate-900/60 px-2 py-1">
                    <span className="text-slate-500">xctrace</span>
                    <span className={device.xctraceAvailable ? 'text-emerald-300' : 'text-rose-300'}>
                      {device.xctraceAvailable ? '可用' : '不可用'}
                    </span>
                  </div>
                  <div className="flex items-center justify-between rounded border border-slate-800 bg-slate-900/60 px-2 py-1">
                    <span className="text-slate-500">符号化</span>
                    <span className="text-slate-300">atos</span>
                  </div>
                </div>
              ) : isLinux ? (
                <div className="grid grid-cols-2 gap-1.5 text-[11px]">
                  <ToolTile
                    label="tracebox"
                    ok={!!device.perfettoAvailable}
                    text={device.perfettoAvailable ? (device.ftraceWritable ? '可录制' : '需 tracefs 权限') : '未找到'}
                  />
                  <ToolTile
                    label="trace-cmd"
                    ok={!!device.traceCmdAvailable}
                    text={device.traceCmdAvailable ? (device.ftraceWritable ? '可用' : '需 tracefs 权限') : '未找到'}
                  />
                  <ToolTile label="perf" ok={!!device.perfAvailable} text={device.perfAvailable ? '已安装' : '未找到'} />
                  <ToolTile
                    label="trace_processor"
                    ok={!!device.traceProcessorAvailable}
                    text={device.traceProcessorAvailable ? '解析可用' : '未找到'}
                  />
                  <ToolTile
                    label="symbolizer"
                    ok={!!device.symbolizerAvailable}
                    text={device.symbolizerAvailable ? '符号可用' : '未找到'}
                  />
                  <ToolTile
                    label="ftrace"
                    ok={!!device.ftraceWritable}
                    text={device.ftraceWritable ? '可写' : '无权限'}
                  />
                </div>
              ) : null}
              {(device.adbAvailable || device.androidAvailable || device.hdcAvailable || device.harmonyAvailable) ? (
                <div className="grid grid-cols-2 gap-1.5 text-[11px]">
                  {device.adbAvailable || device.androidAvailable ? (
                    <div className="flex items-center justify-between rounded border border-slate-800 bg-slate-900/60 px-2 py-1">
                      <span className="text-slate-500">Android (adb)</span>
                      <span className={device.androidAvailable ? 'text-emerald-300' : 'text-amber-300'}>
                        {device.androidAvailable ? '设备就绪' : '无可用设备'}
                      </span>
                    </div>
                  ) : null}
                  {device.hdcAvailable || device.harmonyAvailable ? (
                    <div className="flex items-center justify-between rounded border border-slate-800 bg-slate-900/60 px-2 py-1">
                      <span className="text-slate-500">HarmonyOS (hdc)</span>
                      <span className={device.harmonyAvailable ? 'text-emerald-300' : 'text-amber-300'}>
                        {device.harmonyAvailable ? '设备就绪' : '无可用设备'}
                      </span>
                    </div>
                  ) : null}
                </div>
              ) : null}
              {device.supportedExtensions?.length > 0 ? (
                <div className="text-[10px] text-slate-500">
                  支持格式：{device.supportedExtensions.map((e) => `.${e.replace(/^\./, '')}`).join(' ')}
                </div>
              ) : null}
              {!platformSupported ? (
                <div className="rounded border border-amber-500/30 bg-amber-500/10 px-2 py-1.5 text-[11px] leading-relaxed text-amber-200">
                  当前宿主无本机原生录制能力：Windows 支持 .etl（ETW），macOS 支持 .trace（xcrun xctrace），Linux 支持 Perfetto .pftrace / perf.data；连接 Android / HarmonyOS 设备后可通过 adb + perfetto / hdc + hitrace 录制。你仍可点击「生成示例数据」体验分析流程。
                </div>
              ) : null}
              {isLinux && !device.ftraceWritable && !linuxPerfUsable ? (
                <div className="rounded border border-amber-500/30 bg-amber-500/10 px-2 py-1.5 text-[11px] leading-relaxed text-amber-200">
                  当前用户既无法写入 tracefs，也无法进行 perf 采样：录制按钮不可用。你可以直接导入已有的 .pftrace / perf.data 文件进行分析；以 root 运行或调整权限后即可录制。
                </div>
              ) : null}
              {device.notes ? (
                <div className="rounded border border-slate-800 bg-slate-900/60 px-2 py-1.5 text-[11px] leading-relaxed text-slate-400">
                  {device.notes}
                </div>
              ) : null}
            </>
          )}
        </div>
      </div>

      {/* ---------- Process ---------- */}
      <div className="border-b border-slate-800/80">
        <SectionTitle
          title="目标进程"
          subtitle={
            activeProcessFilters.length > 0
              ? `进程过滤：${activeProcessFilters.join('；')}`
              : selectedProcess
                ? `已选：${selectedProcess.name} (PID ${selectedProcess.pid})`
                : targetIsMobile
                  ? '未指定进程（录制设备级事件，导入时可按进程过滤）'
                  : '未指定进程（全系统录制）'
          }
          right={
            <IconButton title="刷新进程列表" onClick={() => void loadProcesses()} disabled={procLoading || (!platformSupported && !targetIsMobile)}>
              {procLoading ? (
                <Spinner className="h-3 w-3" />
              ) : (
                <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="2">
                  <path d="M21 12a9 9 0 11-2.64-6.36M21 3v6h-6" strokeLinecap="round" strokeLinejoin="round" />
                </svg>
              )}
            </IconButton>
          }
        />
        <div className="space-y-2 px-3 pb-3">
          {!platformSupported && !targetIsMobile ? (
            <EmptyHint>当前平台不支持进程枚举；请选择 Android / HarmonyOS 设备或使用进程过滤。</EmptyHint>
          ) : (
            <>
              <input
                value={procFilter}
                onChange={(e) => setProcFilter(e.target.value)}
                placeholder="按进程名或 PID 过滤…"
                className="w-full rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 text-xs text-slate-200 placeholder-slate-500 outline-none focus:border-sky-500/70"
              />
              {procError ? (
                <div className="rounded border border-rose-500/30 bg-rose-500/10 px-2 py-1 text-[11px] text-rose-300">
                  进程列表加载失败：{procError}
                </div>
              ) : null}
              <div className="max-h-40 overflow-y-auto rounded border border-slate-800 bg-slate-950/50">
                <button
                  type="button"
                  onClick={() => setSelectedPid(null)}
                  className={`flex w-full items-center justify-between px-2 py-1.5 text-left text-[11px] transition ${
                    selectedPid == null
                      ? 'bg-sky-500/15 text-sky-200'
                      : 'text-slate-400 hover:bg-slate-800/60'
                  }`}
                >
                  <span>
                    {targetKind === 'android'
                      ? '不指定进程（按设备录制，导入时可按进程过滤）'
                      : targetKind === 'harmony'
                        ? '不指定进程（hitrace 为设备级录制，导入时可按进程过滤）'
                        : isMacos
                          ? '不指定进程（全系统录制 / 模拟器请选宿主进程）'
                          : '不指定进程（全系统录制）'}
                  </span>
                  {selectedPid == null ? <span className="text-sky-400">●</span> : null}
                </button>
                {filteredProcesses.map((p) => (
                  <button
                    type="button"
                    key={p.pid}
                    onClick={() => setSelectedPid(p.pid)}
                    className={`flex w-full items-center justify-between gap-2 px-2 py-1 text-left text-[11px] transition ${
                      selectedPid === p.pid
                        ? 'bg-sky-500/15 text-sky-200'
                        : 'text-slate-300 hover:bg-slate-800/60'
                    }`}
                    title={`${p.name} (PID ${p.pid})`}
                  >
                    <span className="truncate">{p.name}</span>
                    <span className="shrink-0 font-mono text-[10px] text-slate-500">{p.pid}</span>
                  </button>
                ))}
                {procLoading && processes.length === 0 ? (
                  <div className="flex items-center gap-2 px-2 py-2 text-[11px] text-slate-500">
                    <Spinner className="h-3 w-3" /> 正在枚举进程…
                  </div>
                ) : null}
                {!procLoading && filteredProcesses.length === 0 && processes.length > 0 ? (
                  <div className="px-2 py-2 text-[11px] text-slate-500">没有匹配的进程</div>
                ) : null}
                {!procLoading && processes.length === 0 && procError == null ? (
                  <div className="px-2 py-2 text-[11px] leading-relaxed text-slate-500">
                    {targetKind === 'harmony'
                      ? '未获取到设备进程列表：hitrace 为设备级录制，可在导入时填写进程名正则过滤。'
                      : '未获取到进程列表：请确认设备已连接且 adb/hdc 可用，或在导入时填写进程名正则过滤。'}
                  </div>
                ) : null}
              </div>
            </>
          )}
        </div>
      </div>

      {/* ---------- Recording ---------- */}
      <div className="border-b border-slate-800/80">
        <SectionTitle
          title="实时录制"
          subtitle={
            targetKind === 'android'
              ? 'adb + perfetto 录制 .pftrace（atrace + sched + 采样），可执行启动命令与定时录制'
              : targetKind === 'harmony'
                ? 'hdc + hitrace 录制 .ftrace（sched + trace_marker），可执行启动命令与定时录制'
                : isMacos
                  ? 'xcrun xctrace 录制 .trace，并可执行启动命令与定时录制'
                  : isLinux
                    ? 'Perfetto tracebox / trace-cmd + perf / perf 采样，可执行启动命令与定时录制'
                    : '可执行启动命令并定时录制，停止后生成 .etl 导入'
          }
        />
        <div className="space-y-2 px-3 pb-3">
          <div className="flex items-center gap-2">
            <label className="w-14 shrink-0 text-[11px] text-slate-500" htmlFor="record-engine">
              录制引擎
            </label>
            <select
              id="record-engine"
              value={engine}
              onChange={(e) => setEngine(e.target.value as RecordEngine)}
              disabled={recState !== 'idle'}
              className="flex-1 rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 text-xs text-slate-200 outline-none focus:border-sky-500/70 disabled:opacity-50"
            >
              {targetKind === 'android' ? (
                <>
                  <option value="auto">perfetto（atrace + sched + 采样）</option>
                  <option value="perfetto">perfetto</option>
                </>
              ) : targetKind === 'harmony' ? (
                <>
                  <option value="auto">hitrace（sched + graphic + ohos + app + ace + binder）</option>
                  <option value="hitrace">hitrace</option>
                  <option value="hitrace:sched,graphic,ohos,app,ace">hitrace: 自定义类别（sched,graphic,ohos,app,ace）</option>
                </>
              ) : isMacos ? (
                <>
                  <option value="auto">xctrace（Time Profiler + POI）</option>
                  <option value="xctrace">xctrace</option>
                </>
              ) : isLinux ? (
                <>
                  <option value="auto">自动（auto：tracebox → trace-cmd → perf）</option>
                  <option value="perfetto">Perfetto tracebox（ftrace + perf）</option>
                  <option value="trace-cmd">trace-cmd + perf（降级）</option>
                  <option value="perf">perf 采样（仅调用栈）</option>
                </>
              ) : (
                <>
                  <option value="auto">自动（auto）</option>
                  <option value="wpr">WPR</option>
                  <option value="xperf">xperf</option>
                </>
              )}
            </select>
          </div>

          {(isMacos || appleTargets.length > 0 || targetIsMobile) ? (
            <div>
              <label className="mb-1 block text-[11px] text-slate-500" htmlFor="record-target-device">
                录制目标
              </label>
              <select
                id="record-target-device"
                value={selectedTargetDevice}
                onChange={(e) => setSelectedTargetDevice(e.target.value)}
                disabled={recState !== 'idle' || appleTargets.length === 0}
                className="w-full rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 text-xs text-slate-200 outline-none focus:border-sky-500/70 disabled:opacity-50"
              >
                {appleTargets.length === 0 ? (
                  <option value="host">
                    {hostPlatformName}
                  </option>
                ) : null}
                {nativeSupported && appleTargets.every((t) => t.id !== 'host') ? (
                  <option value="host">
                    {hostPlatformName}
                  </option>
                ) : null}
                {appleTargets.map((t) => (
                  <option key={t.id} value={t.id} disabled={!t.available}>
                    {t.name}
                    {!t.available ? '（不可用）' : ''}
                  </option>
                ))}
              </select>
              {selectedTarget?.detail ? (
                <p className="mt-1 text-[10px] leading-relaxed text-slate-500">{selectedTarget.detail}</p>
              ) : isMacos ? (
                <p className="mt-1 text-[10px] leading-relaxed text-slate-500">
                  选择本机 macOS、已启动的 iOS 模拟器或已连接的 Android / HarmonyOS 设备；模拟器录制使用宿主 all-processes + simctl 日志，请从上方进程列表选中模拟器内 App 的宿主进程。物理设备需连接并配对（当前功能未验证）。
                </p>
              ) : null}
              {selectedTarget && !selectedTarget.available ? (
                <div className="mt-1 rounded border border-amber-500/30 bg-amber-500/10 px-2 py-1.5 text-[11px] text-amber-200">
                  该目标当前不可用：{selectedTarget.detail || '设备离线或未连接'}
                </div>
              ) : null}
            </div>
          ) : null}

          <div>
            <label className="mb-1 block text-[11px] text-slate-500" htmlFor="record-startup-command">
              启动命令（可选）
            </label>
            <input
              id="record-startup-command"
              value={startupCommand}
              onChange={(e) => setStartupCommand(e.target.value)}
              disabled={recState !== 'idle'}
              placeholder={
                targetKind === 'android'
                  ? '例如：adb -s <serial> shell am start -n com.example.app/.MainActivity'
                  : targetKind === 'harmony'
                    ? '例如：hdc shell aa start -a EntryAbility -b com.example.app'
                    : isMacos
                      ? '例如：/tmp/perfmark_apple_client 或 xcrun simctl launch booted com.example.app'
                      : isLinux
                        ? '例如：/opt/app/bin/app --arg（通过 sh -c 执行）'
                        : '例如："C:\Program Files\App\app.exe" --arg'
              }
              autoComplete="off"
              spellCheck={false}
              className="w-full rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 font-mono text-[11px] text-slate-200 placeholder-slate-500 outline-none focus:border-sky-500/70 disabled:opacity-50"
            />
            <p className="mt-1 text-[10px] leading-relaxed text-slate-500">
              {targetKind === 'android'
                ? '点击「开始录制」后由宿主 sh 执行该命令（如 adb shell am start ... 或 adb shell /data/local/tmp/client）；留空则录制设备级 perfetto Trace。建议先在设备上启动被测应用，再开始录制。'
                : targetKind === 'harmony'
                  ? '点击「开始录制」后由宿主 sh 执行该命令（如 hdc shell aa start ...）；留空则录制设备级 hitrace Trace。'
                  : isMacos
                    ? '宿主目标：由 xctrace --launch -- 直接托管启动（简单路径命令自动 exec）；模拟器/真机目标：通过 /bin/sh -c 执行该命令。留空则按所选目标录制（宿主无目标时全系统）。'
                    : '点击「开始录制」后执行该命令；支持带参数与引号的完整命令行，留空则只录制系统事件。'}
            </p>
          </div>

          <div className="flex items-center gap-2">
            <label className="w-14 shrink-0 text-[11px] text-slate-500" htmlFor="record-duration">
              录制秒数
            </label>
            <input
              id="record-duration"
              type="number"
              min={0}
              max={3600}
              step={1}
              value={durationText}
              onChange={(e) => setDurationText(e.target.value)}
              disabled={recState !== 'idle'}
              className="w-20 rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1 font-mono text-[11px] text-slate-200 outline-none focus:border-sky-500/70 disabled:opacity-50"
            />
            <span className="text-[10px] text-slate-500">秒后自动停止（0 = 手动停止）</span>
          </div>

          <div>
            <label className="mb-1 block text-[11px] text-slate-500" htmlFor="record-output-dir">
              性能文件存放目录（可选）
            </label>
            <div className="flex items-center gap-1.5">
              <input
                id="record-output-dir"
                value={outputDir}
                onChange={(e) => setOutputDir(e.target.value)}
                disabled={recState !== 'idle'}
                placeholder="留空使用默认目录"
                autoComplete="off"
                spellCheck={false}
                className="min-w-0 flex-1 rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 font-mono text-[11px] text-slate-200 placeholder-slate-500 outline-none focus:border-sky-500/70 disabled:opacity-50"
              />
              <button
                type="button"
                onClick={() => void pickOutputDir()}
                disabled={recState !== 'idle'}
                className="shrink-0 rounded border border-slate-700 bg-slate-800/70 px-2 py-1.5 text-[11px] text-slate-200 transition hover:border-sky-500/60 hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
              >
                选择目录
              </button>
            </div>
            <p className="mt-1 text-[10px] leading-relaxed text-slate-500">
              录制的 {targetKind === 'android'
                ? '.pftrace（adb + perfetto 拉取到本地）'
                : targetKind === 'harmony'
                  ? '.ftrace（hdc + hitrace 拉取到本地）'
                  : isMacos
                    ? '.trace 录制包（及同名 .signposts.ndjson / record.json）'
                    : isLinux
                      ? '.pftrace（tracebox）/ .trace.dat + .perf.data（trace-cmd）/ .perf.data（perf）'
                      : '.etl 性能文件'}将保存在此目录；留空使用应用默认目录，支持绝对路径。
            </p>
          </div>

          {!platformSupported ? (
            <div className="rounded border border-slate-800 bg-slate-900/60 px-2 py-1.5 text-[11px] text-slate-500">
              当前平台不支持录制，按钮已禁用。
            </div>
          ) : device && !engineUsable(engine) ? (
            <div className="rounded border border-amber-500/30 bg-amber-500/10 px-2 py-1.5 text-[11px] text-amber-200">
              {targetKind === 'android'
                ? 'Android 录制不可用：请确认已安装 adb、设备已连接并开启 USB 调试、设备上存在 perfetto。'
                : targetKind === 'harmony'
                  ? 'HarmonyOS 录制不可用：请确认已安装 hdc、设备已连接且设备上存在 hitrace。'
                  : isMacos
                    ? 'xcrun xctrace 不可用（请安装 Xcode 或 Command Line Tools）。'
                    : isLinux
                      ? engine === 'perfetto' || engine === 'tracebox'
                        ? device.perfettoAvailable
                          ? 'Perfetto tracebox 已找到，但当前用户无法写入 tracefs；请以 root 运行或开放 tracefs 权限。'
                          : '未找到 Perfetto tracebox；请运行 scripts/fetch-perfetto.sh 下载到 src-tauri/binaries/，或设置 PA_TRACEBOX。'
                        : engine === 'trace-cmd'
                          ? device.traceCmdAvailable
                            ? 'trace-cmd 已找到，但当前用户无法写入 tracefs；请以 root 运行或开放 tracefs 权限。'
                            : '未找到 trace-cmd；请安装 trace-cmd 或改用 Perfetto tracebox。'
                          : engine === 'perf'
                            ? device.perfAvailable
                              ? `当前用户无法进行 perf 采样（perf_event_paranoid=${device.perfEventParanoid ?? '?'}）；请以 root 运行或执行 sudo sysctl kernel.perf_event_paranoid=1。`
                              : '未找到 perf；请安装 linux-tools-common / linux-tools-generic。'
                            : '当前环境无法录制：需要 root / tracefs 权限（或可用的 perf 采样权限）。可运行 scripts/fetch-perfetto.sh 下载 Perfetto 工具。'
                      : engine === 'wpr'
                      ? 'WPR 不可用（可能需要管理员权限或 Windows 版本不支持）。'
                      : engine === 'xperf'
                        ? 'xperf 不可用（请安装 Windows Performance Toolkit）。'
                        : engine === 'perfetto' || (engine && engine.startsWith('hitrace'))
                          ? '请先在「录制目标」中选择可用的 Android / HarmonyOS 设备。'
                          : 'WPR 与 xperf 均不可用，无法录制。'}
            </div>
          ) : null}

          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => void handleStart()}
              disabled={!canStart}
              className="inline-flex flex-1 items-center justify-center gap-1.5 rounded bg-rose-600/90 px-2 py-1.5 text-xs font-medium text-white transition hover:bg-rose-500 disabled:cursor-not-allowed disabled:bg-slate-800 disabled:text-slate-500"
            >
              {recState === 'starting' ? <Spinner className="h-3 w-3" /> : null}
              开始录制
            </button>
            <button
              type="button"
              onClick={() => void handleStop()}
              disabled={!canStop}
              className="inline-flex flex-1 items-center justify-center gap-1.5 rounded bg-sky-600/90 px-2 py-1.5 text-xs font-medium text-white transition hover:bg-sky-500 disabled:cursor-not-allowed disabled:bg-slate-800 disabled:text-slate-500"
            >
              {recState === 'stopping' ? <Spinner className="h-3 w-3" /> : null}
              停止录制
            </button>
            <button
              type="button"
              onClick={() => void handleCancel()}
              disabled={!canCancel}
              className="inline-flex items-center justify-center rounded border border-slate-700 bg-slate-800/60 px-2.5 py-1.5 text-xs text-slate-300 transition hover:border-slate-500 hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
              title="取消录制并丢弃输出"
            >
              取消
            </button>
          </div>

          {recState === 'recording' || recState === 'stopping' ? (
            <div className="flex items-center justify-between rounded border border-rose-500/30 bg-rose-500/10 px-2 py-1.5">
              <span className="flex items-center gap-1.5 text-[11px] text-rose-200">
                <span className="relative flex h-2 w-2">
                  <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-rose-400 opacity-70" />
                  <span className="relative inline-flex h-2 w-2 rounded-full bg-rose-500" />
                </span>
                {recState === 'stopping' || (remainingSec != null && remainingSec <= 0)
                  ? `正在停止并生成 ${outputLabel}…`
                  : '录制中'}
              </span>
              <span className="flex items-baseline gap-2 font-mono text-rose-100">
                <span className="text-sm">{formatElapsed(elapsed)}</span>
                {remainingSec != null ? (
                  <span className="text-[10px] text-rose-200/80">剩余 {remainingSec.toFixed(1)}s</span>
                ) : null}
              </span>
            </div>
          ) : null}

          {recError ? (
            <div className="rounded border border-rose-500/30 bg-rose-500/10 px-2 py-1.5 text-[11px] leading-relaxed text-rose-300">
              {recError}
            </div>
          ) : null}

          {lastStop ? (
            <div className="space-y-1 rounded border border-emerald-500/25 bg-emerald-500/5 px-2 py-1.5 text-[11px]">
              <div className="flex items-center justify-between">
                <span className="font-medium text-emerald-300">录制完成</span>
                <span className="text-slate-400">
                  引擎 {lastStop.engine} · {formatDuration(lastStop.durationMs)} · {formatBytes(lastStop.fileSizeBytes)}
                </span>
              </div>
              <div className="break-all font-mono text-[10px] leading-relaxed text-slate-400">{lastStop.etlPath}</div>
              <button
                type="button"
                onClick={() => {
                  setImportFilePath(lastStop.etlPath);
                  void runImport(lastStop.etlPath);
                }}
                disabled={importing}
                className="inline-flex w-full items-center justify-center gap-1.5 rounded border border-emerald-500/40 bg-emerald-500/15 px-2 py-1 text-xs font-medium text-emerald-200 transition hover:bg-emerald-500/25 disabled:cursor-not-allowed disabled:opacity-40"
              >
                {importing ? <Spinner className="h-3 w-3" /> : null}
                {`导入此 ${outputLabel === '.trace' ? 'Trace' : outputLabel}`}
              </button>
            </div>
          ) : null}

          {recState === 'recording' && activeEngine && outputPath ? (
            <div className="text-[10px] leading-relaxed text-slate-500">
              引擎 {activeEngine} · 输出 <span className="break-all font-mono">{outputPath}</span>
            </div>
          ) : null}
        </div>
      </div>

      {/* ---------- Import ---------- */}
      <div className="border-b border-slate-800/80">
        <SectionTitle
          title="导入 Trace"
          subtitle="选择或拖入 .etl / .trace / .pftrace / .ftrace / .perf.data，配置符号目录与目标帧率"
        />
        <div className="space-y-2 px-3 pb-3">
          <div className="flex items-center gap-1.5">
            <input
              value={importFilePath}
              onChange={(e) => setImportFilePath(e.target.value)}
              placeholder=".etl / .trace / .pftrace / .ftrace / .txt / .trace.dat / .perf.data 文件路径（也可拖入窗口）"
              className="min-w-0 flex-1 rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 font-mono text-[11px] text-slate-200 placeholder-slate-500 outline-none focus:border-sky-500/70"
            />
            <button
              type="button"
              onClick={() => void pickTraceFile()}
              className="shrink-0 rounded border border-slate-700 bg-slate-800/70 px-2 py-1.5 text-[11px] text-slate-200 transition hover:border-sky-500/60 hover:text-white"
            >
              选择文件
            </button>
            {isMacos ? (
              <button
                type="button"
                onClick={() => void pickEtl()}
                className="shrink-0 rounded border border-slate-700 bg-slate-800/70 px-2 py-1.5 text-[11px] text-slate-200 transition hover:border-sky-500/60 hover:text-white"
                title="选择 .trace 录制包目录"
              >
                .trace 目录
              </button>
            ) : null}
          </div>

          <div className="rounded border border-slate-800 bg-slate-900/40 px-2 py-1.5">
            <label
              className="mb-1 block text-[11px] text-slate-400"
              htmlFor="process-name-filter"
            >
              进程名正则过滤（可多个）
            </label>
            <textarea
              id="process-name-filter"
              value={processFilterText}
              onChange={(e) => setProcessFilterText(e.target.value)}
              rows={2}
              placeholder={'例如：^et\\.exe$;^wps\\.exe$;^wpscloudsvr\\.exe$'}
              autoComplete="off"
              spellCheck={false}
              className="w-full rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 font-mono text-[11px] text-slate-200 placeholder-slate-500 outline-none focus:border-sky-500/70"
            />
            <p className="mt-1 text-[10px] leading-relaxed text-slate-500">
              每行或用 ; 分隔，匹配任一正则的进程会被保留（按进程名匹配，不区分大小写）。导入解析时生效，填写后忽略上方「目标进程」中单选的具体进程。例如
              <code className="mx-1 rounded bg-slate-800 px-1 font-mono">^et\.exe$</code>
              与
              <code className="mx-1 rounded bg-slate-800 px-1 font-mono">^wps</code>
              可只保留 et.exe 和 wps 开头的进程；若只想匹配指定程序，可写成
              <code className="mx-1 rounded bg-slate-800 px-1 font-mono">^wps(?:cloudsvr)?\.exe$</code>。
            </p>
          </div>

          {isMacos ? (
            <div className="rounded border border-slate-800 bg-slate-900/40 px-2 py-1.5 text-[10px] leading-relaxed text-slate-500">
              macOS 使用 xcrun xctrace 导出 Time Profiler / Thread State Trace 并调用 atos 符号化，
              无需 PDB 目录；二进制缺失时回退为「模块+偏移」。导入 Android / HarmonyOS Trace 时，下方目录可作为 unstripped .so 搜索目录（llvm-symbolizer 符号化）。
            </div>
          ) : null}
          <div>
            <div className="mb-1 flex items-center justify-between">
              <label className="text-[11px] text-slate-500" htmlFor="pdb-paths">
                {isWindows ? 'PDB 符号目录（; 分隔）' : isLinux ? '符号文件目录（未 strip 二进制所在目录，; 分隔）' : '符号目录（unstripped .so / PDB，; 分隔）'}
              </label>
              <button
                type="button"
                onClick={() => void addPdbDir()}
                className="rounded border border-slate-700 bg-slate-800/60 px-1.5 py-0.5 text-[10px] text-slate-300 transition hover:border-sky-500/60 hover:text-white"
              >
                + 添加目录
              </button>
            </div>
            <textarea
              id="pdb-paths"
              value={pdbText}
              onChange={(e) => setPdbText(e.target.value)}
              rows={2}
              placeholder={
                isWindows
                  ? '例如：C:\Symbols;D:\build\out\Debug'
                  : isLinux
                    ? '例如：/opt/app/unstripped;/usr/lib/myapp'
                    : '例如：/path/to/unstripped-libs（Android/HarmonyOS perf 采样符号化目录）'
              }
              className="w-full rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1.5 font-mono text-[11px] text-slate-200 placeholder-slate-500 outline-none focus:border-sky-500/70"
            />
            {!isWindows ? (
              <p className="mt-1 text-[10px] leading-relaxed text-slate-500">
                {isLinux
                  ? 'Linux 的 perf 采样调用栈会用 llvm-symbolizer 按此目录中的未 strip 二进制（按映射路径/basename/build-id 查找）还原；未找到时回退为「模块+偏移」。支持 .pftrace / ftrace 文本 / trace-cmd trace.dat / perf.data（perf.data 需 Perfetto v59+）。'
                  : 'Android/HarmonyOS 的 perf 采样调用栈若缺少符号，将用 llvm-symbolizer 按此目录中的 unstripped .so（按模块 basename 匹配）还原；未找到时回退为「模块+偏移」。'}
              </p>
            ) : null}
          </div>

          <div className="flex items-center gap-2">
            <label className="w-14 shrink-0 text-[11px] text-slate-500" htmlFor="target-fps">
              目标帧率
            </label>
            <input
              id="target-fps"
              type="number"
              min={1}
              max={1000}
              value={targetFps}
              onChange={(e) => setTargetFps(e.target.value)}
              className="w-20 rounded border border-slate-700/80 bg-slate-900/70 px-2 py-1 font-mono text-[11px] text-slate-200 outline-none focus:border-sky-500/70"
            />
            <span className="text-[10px] text-slate-500">FPS，用于计算卡顿阈值</span>
          </div>

          <button
            type="button"
            onClick={() => void runImport()}
            disabled={importing || !importFilePath.trim()}
            className="inline-flex w-full items-center justify-center gap-1.5 rounded bg-sky-600 px-2 py-1.5 text-xs font-medium text-white transition hover:bg-sky-500 disabled:cursor-not-allowed disabled:bg-slate-800 disabled:text-slate-500"
          >
            {importing ? <Spinner className="h-3 w-3" /> : null}
            {importing ? '正在导入…' : '导入并分析'}
          </button>

          {importProgress ? (
            <div className="space-y-1">
              <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-800">
                <div
                  className={`h-full rounded-full transition-all duration-300 ${
                    importError ? 'bg-rose-500' : importProgress.percent >= 100 ? 'bg-emerald-500' : 'bg-sky-500'
                  }`}
                  style={{ width: `${Math.max(0, Math.min(100, importProgress.percent))}%` }}
                />
              </div>
              <div className="flex items-center justify-between gap-2 text-[10px] text-slate-400">
                <span className="truncate">
                  <span className="mr-1 text-slate-500">[{importProgress.stage}]</span>
                  {importProgress.message}
                </span>
                <span className="shrink-0 font-mono">{Math.round(importProgress.percent)}%</span>
              </div>
            </div>
          ) : null}

          {importError ? (
            <div className="rounded border border-rose-500/30 bg-rose-500/10 px-2 py-1.5 text-[11px] leading-relaxed text-rose-300">
              导入失败：{importError}
            </div>
          ) : null}

          <button
            type="button"
            onClick={() => void handleMock()}
            disabled={mockLoading}
            className="inline-flex w-full items-center justify-center gap-1.5 rounded border border-violet-500/40 bg-violet-500/10 px-2 py-1.5 text-xs font-medium text-violet-200 transition hover:bg-violet-500/20 disabled:cursor-not-allowed disabled:opacity-50"
            title="无需录制与导入，生成一份示例 Trace 用于体验完整分析流程"
          >
            {mockLoading ? <Spinner className="h-3 w-3" /> : null}
            {mockLoading ? '正在生成…' : '生成示例数据'}
          </button>
        </div>
      </div>

      {/* ---------- History ---------- */}
      <div className="flex-1">
        <SectionTitle
          title="历史 Trace"
          subtitle={
            compareDbPath
              ? `对比模式：${history.find((h) => h.dbPath === compareDbPath)?.fileName || compareDbPath.split(/[\\/]/).pop()}`
              : `${history.length} 条记录 · 点击选中主 Trace，勾选「对比」设为基线`
          }
          right={
            <IconButton title="刷新历史记录" onClick={onRefreshHistory} disabled={historyLoading}>
              {historyLoading ? (
                <Spinner className="h-3 w-3" />
              ) : (
                <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="2">
                  <path d="M21 12a9 9 0 11-2.64-6.36M21 3v6h-6" strokeLinecap="round" strokeLinejoin="round" />
                </svg>
              )}
            </IconButton>
          }
        />
        {compareDbPath ? (
          <div className="mx-3 mb-2 flex items-center justify-between gap-2 rounded border border-violet-500/40 bg-violet-500/10 px-2 py-1.5">
            <div className="min-w-0">
              <div className="flex items-center gap-1.5">
                <Badge className="border border-violet-400/40 bg-violet-500/20 text-violet-200">对比模式</Badge>
                <span className="truncate text-[11px] text-violet-100" title={compareDbPath}>
                  {history.find((h) => h.dbPath === compareDbPath)?.fileName || compareDbPath}
                </span>
              </div>
              <div className="mt-0.5 text-[10px] text-violet-300/70">
                对比调用：baseline = 对比文件，target = 当前主 Trace
              </div>
            </div>
            <button
              type="button"
              onClick={() => onSelectCompare(null)}
              className="shrink-0 rounded border border-violet-400/40 px-1.5 py-0.5 text-[10px] text-violet-200 transition hover:bg-violet-500/20"
            >
              清除
            </button>
          </div>
        ) : null}
        <div className="space-y-1 px-2 pb-4">
          {historyLoading && history.length === 0 ? (
            <div className="flex items-center justify-center gap-2 py-6 text-[11px] text-slate-500">
              <Spinner className="h-3 w-3" /> 正在加载历史记录…
            </div>
          ) : null}
          {!historyLoading && history.length === 0 ? (
            <EmptyHint>暂无历史 Trace。导入 Trace 或生成示例数据后会出现在这里。</EmptyHint>
          ) : null}
          {history.map((item) => {
            const isMain = mainTrace?.dbPath === item.dbPath;
            const isCompare = compareDbPath === item.dbPath;
            return (
              <div
                key={item.dbPath}
                onClick={() => onSelectMain(item)}
                role="button"
                tabIndex={0}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') onSelectMain(item);
                }}
                className={`group cursor-pointer rounded-lg border px-2 py-1.5 transition ${
                  isMain
                    ? 'border-sky-500/60 bg-sky-500/10'
                    : isCompare
                      ? 'border-violet-500/50 bg-violet-500/5'
                      : 'border-slate-800 bg-slate-900/40 hover:border-slate-600 hover:bg-slate-800/50'
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      {isMain ? (
                        <Badge className="border border-sky-400/40 bg-sky-500/20 text-sky-200">主 Trace</Badge>
                      ) : null}
                      {isCompare ? (
                        <Badge className="border border-violet-400/40 bg-violet-500/20 text-violet-200">对比基线</Badge>
                      ) : null}
                      <span
                        className={`truncate text-xs font-medium ${isMain ? 'text-sky-100' : 'text-slate-200'}`}
                        title={item.dbPath}
                      >
                        {item.fileName}
                      </span>
                    </div>
                    <div className="mt-0.5 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[10px] text-slate-500">
                      <span>{item.summary?.platform || '未知平台'}</span>
                      <span>· {formatDuration(item.summary?.durationMs)}</span>
                      <span>· {item.summary?.appName || '未知应用'}</span>
                    </div>
                    <div className="mt-0.5 text-[10px] text-slate-600">修改于 {formatEpoch(item.modifiedMs)}</div>
                  </div>
                  <div className="flex shrink-0 flex-col items-end gap-1">
                    <label
                      className="flex cursor-pointer items-center gap-1 text-[10px] text-slate-400 hover:text-violet-200"
                      onClick={(e) => e.stopPropagation()}
                      title="设为对比 Trace（基线），AI 可调用 compareTraces"
                    >
                      <input
                        type="checkbox"
                        checked={isCompare}
                        onChange={(e) => {
                          e.stopPropagation();
                          if (e.target.checked) {
                            if (isMain) {
                              notify('info', '当前主 Trace 不能同时设为对比基线，请选择另一条记录');
                              return;
                            }
                            onSelectCompare(item.dbPath);
                          } else {
                            onSelectCompare(null);
                          }
                        }}
                        className="h-3 w-3 accent-violet-500"
                      />
                      对比
                    </label>
                    <button
                      type="button"
                      title="删除此历史记录"
                      onClick={(e) => {
                        e.stopPropagation();
                        onDeleteHistory(item);
                      }}
                      className="rounded border border-transparent p-0.5 text-slate-500 transition hover:border-rose-500/40 hover:bg-rose-500/10 hover:text-rose-300"
                    >
                      <svg viewBox="0 0 24 24" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.8">
                        <path
                          d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v6M14 11v6"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        />
                      </svg>
                    </button>
                  </div>
                </div>
              </div>
            );
          })}
          {mainTrace ? (
            <div className="mt-2 px-1 text-[10px] leading-relaxed text-slate-600">
              主 Trace：{mainTrace.fileName} · 时长 {formatMs(mainTrace.summary?.durationMs)}
            </div>
          ) : null}
        </div>
      </div>
    </div>
  );
}

function ToolTile({ label, ok, text }: { label: string; ok: boolean; text: string }) {
  return (
    <div className="flex items-center justify-between rounded border border-slate-800 bg-slate-900/60 px-2 py-1">
      <span className="text-slate-500">{label}</span>
      <span className={ok ? 'text-emerald-300' : 'text-rose-300'}>{text}</span>
    </div>
  );
}
