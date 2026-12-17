/** Display formatting helpers shared across panels. */

export function baseName(path: string): string {
  if (!path) return '';
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

export function formatMs(ms: number | null | undefined): string {
  if (ms == null || Number.isNaN(ms)) return '—';
  const abs = Math.abs(ms);
  if (abs >= 1000) return `${(ms / 1000).toFixed(2)} s`;
  if (abs >= 100) return `${ms.toFixed(0)} ms`;
  if (abs >= 10) return `${ms.toFixed(1)} ms`;
  return `${ms.toFixed(2)} ms`;
}

export function formatDuration(ms: number | null | undefined): string {
  if (ms == null || Number.isNaN(ms)) return '—';
  if (ms >= 60_000) {
    const minutes = Math.floor(ms / 60_000);
    const seconds = Math.round((ms % 60_000) / 1000);
    return `${minutes} 分 ${seconds} 秒`;
  }
  if (ms >= 1000) return `${(ms / 1000).toFixed(2)} s`;
  return `${Math.round(ms)} ms`;
}

export function formatElapsed(ms: number): string {
  const total = Math.max(0, ms);
  const minutes = Math.floor(total / 60_000);
  const seconds = Math.floor((total % 60_000) / 1000);
  const tenths = Math.floor((total % 1000) / 100);
  return `${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}.${tenths}`;
}

export function formatFixed(value: number | null | undefined, digits = 1): string {
  if (value == null || Number.isNaN(value)) return '—';
  return value.toFixed(digits);
}

export function formatPercent(value: number | null | undefined, digits = 1): string {
  if (value == null || Number.isNaN(value)) return '—';
  return `${value.toFixed(digits)}%`;
}

export function formatMb(value: number | null | undefined): string {
  if (value == null || Number.isNaN(value)) return '—';
  if (Math.abs(value) >= 1024) return `${(value / 1024).toFixed(2)} GB`;
  return `${value.toFixed(1)} MB`;
}

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes == null || Number.isNaN(bytes)) return '—';
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(2)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
}

export function formatCount(n: number | null | undefined): string {
  if (n == null || Number.isNaN(n)) return '—';
  return n.toLocaleString('en-US');
}

export function formatEpoch(ms: number | null | undefined): string {
  if (ms == null || Number.isNaN(ms) || ms <= 0) return '—';
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return '—';
  const pad = (v: number) => String(v).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function timeRange(startMs: number, endMs: number): string {
  return `${formatMs(startMs)} ~ ${formatMs(endMs)}`;
}

export function clampPercent(p: number): number {
  if (!Number.isFinite(p)) return 0;
  return Math.max(0, Math.min(100, p));
}

const LEVEL_LABELS: Record<string, string> = {
  critical: '严重',
  fatal: '致命',
  high: '高',
  severe: '严重',
  error: '错误',
  medium: '中',
  moderate: '中',
  warn: '警告',
  warning: '警告',
  low: '低',
  info: '信息',
};

export function levelLabel(level: string): string {
  if (!level) return '未知';
  return LEVEL_LABELS[level.trim().toLowerCase()] ?? level;
}

export type Tone = 'rose' | 'amber' | 'emerald' | 'violet' | 'sky' | 'slate';

export function levelTone(level: string): Tone {
  const l = (level || '').toLowerCase();
  if (/(critical|fatal|severe|error|high|严重|高)/.test(l)) return 'rose';
  if (/(warn|medium|moderate|中|警)/.test(l)) return 'amber';
  if (/(info|low|normal|ok|信息|低)/.test(l)) return 'sky';
  return 'slate';
}

export const BADGE_TONES: Record<Tone, string> = {
  rose: 'bg-rose-500/15 text-rose-300 border border-rose-500/30',
  amber: 'bg-amber-500/15 text-amber-300 border border-amber-500/30',
  emerald: 'bg-emerald-500/15 text-emerald-300 border border-emerald-500/30',
  violet: 'bg-violet-500/15 text-violet-300 border border-violet-500/30',
  sky: 'bg-sky-500/15 text-sky-300 border border-sky-500/30',
  slate: 'bg-slate-800/80 text-slate-300 border border-slate-700/70',
};

export function kindLabel(kind: string): string {
  switch (kind) {
    case 'jank':
      return '卡顿';
    case 'span':
      return 'Span';
    case 'metric':
      return '指标';
    case 'info':
      return '信息';
    default:
      return kind || '未知';
  }
}

export function platformLabel(platform: string): string {
  if (!platform) return '未知平台';
  switch (platform.toLowerCase()) {
    case 'windows':
      return 'Windows';
    case 'linux':
      return 'Linux';
    case 'macos':
      return 'macOS';
    case 'ios':
      return 'iOS';
    case 'android':
      return 'Android';
    case 'harmony':
    case 'harmonyos':
    case 'ohos':
      return 'HarmonyOS';
    default:
      return platform;
  }
}
