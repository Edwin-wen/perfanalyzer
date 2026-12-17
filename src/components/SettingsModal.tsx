import { useEffect, useState } from 'react';
import type { LlmProtocol, LlmProvider } from '../types';
import { errText } from '../api';
import { fetchModelList, testConnection } from '../ai';
import { PROTOCOL_LABELS } from '../lib/llm';

interface SettingsModalProps {
  open: boolean;
  providers: LlmProvider[];
  onClose: () => void;
  onSave: (providers: LlmProvider[]) => Promise<void>;
}

interface ProviderDraft {
  id: string;
  name: string;
  protocol: LlmProtocol;
  baseUrl: string;
  apiKey: string;
  models: string[];
}

const EMPTY_DRAFT: ProviderDraft = {
  id: '',
  name: '',
  protocol: 'openai-compatible',
  baseUrl: '',
  apiKey: '',
  models: [],
};

const PROVIDER_ID_RE = /^[a-z][a-z0-9_-]*$/;

/**
 * 把网关返回的模型列表应用到当前草稿：
 * 移除已失效的模型；若一个有效模型都不剩，自动补上网关返回的第一个模型。
 */
function applyModelList(current: string[], available: string[]) {
  const unique = Array.from(new Set(available.map((m) => m.trim()).filter((m) => m.length > 0)));
  const availableSet = new Set(unique);
  const valid: string[] = [];
  const removed: string[] = [];
  for (const m of current) {
    if (availableSet.has(m)) {
      if (!valid.includes(m)) valid.push(m);
    } else {
      removed.push(m);
    }
  }
  let models = valid;
  let autoAdded: string | null = null;
  if (models.length === 0 && unique.length > 0) {
    models = [unique[0]];
    autoAdded = unique[0];
  }
  let notice = `已获取 ${unique.length} 个模型`;
  if (removed.length > 0) notice += `，已移除不在列表中的模型「${removed.join('、')}」`;
  if (autoAdded) notice += `，已自动选择「${autoAdded}」`;
  else if (removed.length === 0) notice += '，请勾选需要使用的模型';
  else notice += '，可在下方列表中勾选更多模型';
  return { models, removed, autoAdded, notice, available: unique };
}

export default function SettingsModal({ open, providers, onClose, onSave }: SettingsModalProps) {
  const [mode, setMode] = useState<'list' | 'form'>('list');
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draft, setDraft] = useState<ProviderDraft>(EMPTY_DRAFT);

  const [showKey, setShowKey] = useState(false);
  const [availModels, setAvailModels] = useState<string[]>([]);
  const [fetchingModels, setFetchingModels] = useState(false);
  const [modelsNotice, setModelsNotice] = useState<string | null>(null);
  const [modelsError, setModelsError] = useState<string | null>(null);

  const [addingModel, setAddingModel] = useState(false);
  const [customModel, setCustomModel] = useState('');

  const [formError, setFormError] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);

  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [listError, setListError] = useState<string | null>(null);

  const resetTransient = () => {
    setShowKey(false);
    setAvailModels([]);
    setFetchingModels(false);
    setModelsNotice(null);
    setModelsError(null);
    setAddingModel(false);
    setCustomModel('');
    setFormError(null);
    setTestResult(null);
    setTesting(false);
  };

  useEffect(() => {
    if (!open) return;
    setMode('list');
    setEditingId(null);
    setDraft(EMPTY_DRAFT);
    setConfirmDeleteId(null);
    setListError(null);
    resetTransient();
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (mode === 'form') {
        setMode('list');
        setEditingId(null);
        resetTransient();
        return;
      }
      onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, mode, onClose]);

  if (!open) return null;

  const isEditing = editingId != null;

  const startAdd = () => {
    setEditingId(null);
    setDraft({ ...EMPTY_DRAFT });
    setFormError(null);
    resetTransient();
    setMode('form');
  };

  const startEdit = (provider: LlmProvider) => {
    setEditingId(provider.id);
    setDraft({
      id: provider.id,
      name: provider.name,
      protocol: provider.protocol,
      baseUrl: provider.baseUrl,
      apiKey: provider.apiKey,
      models: [...provider.models],
    });
    setFormError(null);
    resetTransient();
    setMode('form');
  };

  const cancelForm = () => {
    setMode('list');
    setEditingId(null);
    setFormError(null);
    resetTransient();
  };

  const updateDraft = (patch: Partial<ProviderDraft>) => {
    setDraft((d) => ({ ...d, ...patch }));
    setFormError(null);
    setTestResult(null);
  };

  const resetAvailableModels = () => {
    setAvailModels([]);
    setModelsError(null);
    setModelsNotice(null);
  };

  const validateDraft = (requireModel: boolean): string | null => {
    const id = draft.id.trim();
    if (!id) return '请填写 Provider ID';
    if (id.length > 64) return 'Provider ID 不能超过 64 个字符';
    if (!PROVIDER_ID_RE.test(id)) {
      return 'Provider ID 需以小写字母开头，只能包含小写字母、数字、- 和 _';
    }
    if (providers.some((p) => p.id === id && p.id !== editingId)) {
      return `Provider ID「${id}」已存在，请更换`;
    }
    if (!draft.name.trim()) return '请填写显示名称';
    const baseUrl = draft.baseUrl.trim();
    if (!baseUrl) return '请填写 API 地址';
    if (!/^https?:\/\//i.test(baseUrl)) return 'API 地址需以 http:// 或 https:// 开头';
    if (!draft.apiKey.trim()) return '请填写 API 密钥';
    if (requireModel && draft.models.length === 0) {
      return '请至少添加一个模型（可点击「获取可用模型」或「添加模型」）';
    }
    return null;
  };

  /* ---------------- 表单操作 ---------------- */

  const handleFetchAvailable = async () => {
    const base = draft.baseUrl.trim();
    const key = draft.apiKey.trim();
    if (!base || !/^https?:\/\//i.test(base)) {
      setModelsError('请先填写以 http:// 或 https:// 开头的 API 地址');
      return;
    }
    if (!key) {
      setModelsError('请先填写 API 密钥');
      return;
    }
    setFetchingModels(true);
    setModelsError(null);
    setModelsNotice(null);
    setTestResult(null);
    try {
      const list = await fetchModelList({ baseUrl: base, apiKey: key });
      const unique = Array.from(new Set(list));
      if (unique.length === 0) {
        setAvailModels([]);
        setModelsError('接口返回的模型列表为空');
        return;
      }
      const result = applyModelList(draft.models, unique);
      setAvailModels(result.available);
      setDraft((d) => ({ ...d, models: result.models }));
      setModelsNotice(result.notice);
    } catch (e) {
      setAvailModels([]);
      setModelsError(errText(e));
    } finally {
      setFetchingModels(false);
    }
  };

  const toggleModel = (model: string) => {
    setDraft((d) => ({
      ...d,
      models: d.models.includes(model)
        ? d.models.filter((m) => m !== model)
        : [...d.models, model],
    }));
    setTestResult(null);
    setFormError(null);
  };

  const removeModel = (model: string) => {
    setDraft((d) => ({ ...d, models: d.models.filter((m) => m !== model) }));
    setTestResult(null);
    setFormError(null);
  };

  const addCustomModel = () => {
    const name = customModel.trim();
    if (!name) {
      setModelsError('请输入模型名称');
      return;
    }
    if (draft.models.includes(name)) {
      setModelsError(`模型「${name}」已在列表中`);
      return;
    }
    setDraft((d) => ({ ...d, models: [...d.models, name] }));
    setCustomModel('');
    setAddingModel(false);
    setModelsError(null);
    setTestResult(null);
    setFormError(null);
    if (availModels.length > 0 && !availModels.includes(name)) {
      setModelsNotice(`已手动添加「${name}」，该模型不在网关返回的模型列表中`);
    } else {
      setModelsNotice(`已添加「${name}」`);
    }
  };

  const handleTestProvider = async () => {
    const err = validateDraft(true);
    if (err) {
      setFormError(err);
      return;
    }
    setTesting(true);
    setFormError(null);
    setTestResult(null);
    try {
      let avail = availModels;
      // 还没拉取过可用模型时先拉一次，用网关模型列表校验（并自动纠正无效模型名）
      if (avail.length === 0) {
        try {
          const list = await fetchModelList({
            baseUrl: draft.baseUrl.trim(),
            apiKey: draft.apiKey.trim(),
          });
          avail = Array.from(new Set(list));
          if (avail.length > 0) setAvailModels(avail);
        } catch {
          avail = [];
        }
      }

      let effectiveModels = draft.models;
      let autoNote = '';
      if (avail.length > 0) {
        const result = applyModelList(draft.models, avail);
        effectiveModels = result.models;
        setModelsNotice(result.notice);
        if (result.models.length !== draft.models.length || result.removed.length > 0 || result.autoAdded) {
          setDraft((d) => ({ ...d, models: result.models }));
        }
        const notes: string[] = [];
        if (result.removed.length > 0) {
          notes.push(`已移除不在网关列表中的模型「${result.removed.join('、')}」`);
        }
        if (result.autoAdded) notes.push(`已自动改用「${result.autoAdded}」`);
        if (notes.length > 0) autoNote = `${notes.join('，')}。\n`;
      }
      if (effectiveModels.length === 0) {
        setFormError('请至少添加一个模型');
        return;
      }

      const res = await testConnection({
        baseUrl: draft.baseUrl.trim(),
        apiKey: draft.apiKey.trim(),
        model: effectiveModels[0],
        protocol: draft.protocol,
      });
      setTestResult(res.ok ? { ok: true, text: autoNote + res.text } : res);
    } finally {
      setTesting(false);
    }
  };

  const handleSaveProvider = async () => {
    const err = validateDraft(false);
    if (err) {
      setFormError(err);
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const id = draft.id.trim();
      const provider: LlmProvider = {
        id,
        name: draft.name.trim(),
        protocol: draft.protocol,
        baseUrl: draft.baseUrl.trim().replace(/\/+$/, ''),
        apiKey: draft.apiKey.trim(),
        models: Array.from(new Set(draft.models)),
      };
      const next = isEditing
        ? providers.map((p) => (p.id === editingId ? provider : p))
        : [...providers, provider];
      await onSave(next);
      setMode('list');
      setEditingId(null);
      setDraft(EMPTY_DRAFT);
      resetTransient();
    } catch (e) {
      setFormError(errText(e));
    } finally {
      setSaving(false);
    }
  };

  const handleDeleteProvider = async (id: string) => {
    setListError(null);
    try {
      await onSave(providers.filter((p) => p.id !== id));
      setConfirmDeleteId(null);
    } catch (e) {
      setListError(errText(e));
    }
  };

  /* ---------------- 渲染 ---------------- */

  const fieldClass =
    'w-full rounded-lg border border-slate-700 bg-slate-900/80 px-2.5 py-2 text-xs text-slate-100 placeholder-slate-600 outline-none focus:border-sky-500/70';

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-sm"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      {mode === 'list' ? (
        <div className="flex max-h-[88vh] w-full max-w-xl animate-fade-in flex-col rounded-xl border border-slate-700/80 bg-[#0d1424] shadow-2xl shadow-black/60">
          <div className="flex items-start justify-between gap-2 border-b border-slate-800 px-4 py-3">
            <div className="min-w-0">
              <h3 className="text-sm font-semibold text-slate-100">AI 模型设置</h3>
              <p className="mt-1 text-[11px] leading-relaxed text-slate-400">
                管理模型提供商；当前会话使用的模型在右侧「AI 诊断助手」顶部下拉框中切换。
              </p>
            </div>
            <button
              type="button"
              onClick={onClose}
              className="shrink-0 rounded p-1 text-slate-400 transition hover:bg-slate-800 hover:text-white"
              title="关闭"
            >
              <svg viewBox="0 0 24 24" className="h-4 w-4" fill="none" stroke="currentColor" strokeWidth="2">
                <path d="M6 6l12 12M18 6L6 18" strokeLinecap="round" />
              </svg>
            </button>
          </div>

          <div className="min-h-0 flex-1 space-y-2.5 overflow-y-auto px-4 py-3">
            {providers.length === 0 ? (
              <div className="rounded-xl border border-dashed border-slate-700 bg-slate-900/40 px-4 py-8 text-center">
                <div className="text-xs text-slate-300">还没有模型提供商</div>
                <p className="mx-auto mt-1 max-w-[340px] text-[11px] leading-relaxed text-slate-500">
                  点击下方「添加提供商」，填写 Provider ID、显示名称、API 协议、API 地址与 API
                  密钥，并添加需要使用的模型。
                </p>
              </div>
            ) : (
              providers.map((p) => (
                <div key={p.id} className="rounded-xl border border-slate-700/80 bg-slate-900/40 px-3 py-2.5">
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="truncate text-xs font-medium text-slate-100">{p.name}</span>
                        <span className="shrink-0 font-mono text-[10px] text-slate-500">{p.id}</span>
                      </div>
                      <div className="mt-0.5 truncate text-[10px] text-slate-500" title={`${PROTOCOL_LABELS[p.protocol]} · ${p.baseUrl}`}>
                        {PROTOCOL_LABELS[p.protocol]} · {p.baseUrl}
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      <button
                        type="button"
                        onClick={() => startEdit(p)}
                        className="rounded border border-slate-700 bg-slate-800/60 px-2 py-1 text-[10px] text-slate-300 transition hover:border-sky-500/60 hover:text-white"
                      >
                        编辑
                      </button>
                      {confirmDeleteId === p.id ? (
                        <>
                          <button
                            type="button"
                            onClick={() => void handleDeleteProvider(p.id)}
                            className="rounded border border-rose-500/50 bg-rose-500/15 px-2 py-1 text-[10px] text-rose-200 transition hover:bg-rose-500/25"
                          >
                            确认删除
                          </button>
                          <button
                            type="button"
                            onClick={() => setConfirmDeleteId(null)}
                            className="rounded border border-slate-700 bg-slate-800/60 px-2 py-1 text-[10px] text-slate-300 transition hover:text-white"
                          >
                            取消
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          onClick={() => setConfirmDeleteId(p.id)}
                          className="rounded border border-slate-700 bg-slate-800/60 px-2 py-1 text-[10px] text-slate-400 transition hover:border-rose-500/50 hover:text-rose-200"
                        >
                          删除
                        </button>
                      )}
                    </div>
                  </div>
                  <div className="mt-2">
                    {p.models.length === 0 ? (
                      <span className="text-[10px] text-amber-400/80">暂无模型，点击「编辑」获取或添加模型</span>
                    ) : (
                      <div className="flex flex-wrap gap-1">
                        {p.models.map((m) => (
                          <span
                            key={m}
                            title={m}
                            className="max-w-full truncate rounded border border-slate-700 bg-slate-900/80 px-1.5 py-0.5 font-mono text-[10px] text-slate-300"
                          >
                            {m}
                          </span>
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              ))
            )}
            {listError ? (
              <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-2.5 py-1.5 text-[11px] text-rose-200">
                {listError}
              </div>
            ) : null}
          </div>

          <div className="flex items-center justify-between gap-2 border-t border-slate-800 px-4 py-3">
            <button
              type="button"
              onClick={startAdd}
              className="inline-flex items-center gap-1 rounded-lg bg-sky-600 px-3 py-1.5 text-xs font-medium text-white transition hover:bg-sky-500"
            >
              <span className="text-sm leading-none">＋</span> 添加提供商
            </button>
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border border-slate-700 bg-slate-800/60 px-3 py-1.5 text-xs text-slate-300 transition hover:border-slate-500 hover:text-white"
            >
              关闭
            </button>
          </div>
        </div>
      ) : (
        <div className="flex max-h-[90vh] w-full max-w-xl animate-fade-in flex-col rounded-xl border border-slate-700/80 bg-[#0d1424] shadow-2xl shadow-black/60">
          <div className="flex items-start justify-between gap-2 border-b border-slate-800 px-4 py-3">
            <div className="min-w-0">
              <h3 className="text-sm font-semibold text-slate-100">{isEditing ? '编辑提供商' : '添加提供商'}</h3>
              <p className="mt-1 text-[11px] leading-relaxed text-slate-400">
                连接中转站、自部署服务或其他兼容 OpenAI 协议的接口，需填写 API 地址、协议和模型。
              </p>
            </div>
            <button
              type="button"
              onClick={onClose}
              className="shrink-0 rounded p-1 text-slate-400 transition hover:bg-slate-800 hover:text-white"
              title="关闭"
            >
              <svg viewBox="0 0 24 24" className="h-4 w-4" fill="none" stroke="currentColor" strokeWidth="2">
                <path d="M6 6l12 12M18 6L6 18" strokeLinecap="round" />
              </svg>
            </button>
          </div>

          <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-4 py-4">
            <div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block text-[11px] font-medium text-slate-400" htmlFor="provider-id">
                    Provider ID
                  </label>
                  <input
                    id="provider-id"
                    value={draft.id}
                    onChange={(e) => updateDraft({ id: e.target.value })}
                    placeholder="acme-gateway"
                    autoComplete="off"
                    spellCheck={false}
                    className={`${fieldClass} font-mono`}
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] font-medium text-slate-400" htmlFor="provider-name">
                    显示名称
                  </label>
                  <input
                    id="provider-name"
                    value={draft.name}
                    onChange={(e) => updateDraft({ name: e.target.value })}
                    placeholder="显示名称"
                    autoComplete="off"
                    spellCheck={false}
                    className={fieldClass}
                  />
                </div>
              </div>
              <p className="mt-1.5 text-[10px] leading-relaxed text-slate-500">
                以小写字母开头的唯一标识，在请求中标识该提供商，并用于在设置中区分不同提供商。
              </p>
            </div>

            <div className="grid grid-cols-2 gap-3">
              <div>
                <label className="mb-1 block text-[11px] font-medium text-slate-400" htmlFor="provider-protocol">
                  API 协议
                </label>
                <select
                  id="provider-protocol"
                  value={draft.protocol}
                  onChange={(e) => updateDraft({ protocol: e.target.value as LlmProtocol })}
                  className={fieldClass}
                >
                  <option value="openai-compatible">{PROTOCOL_LABELS['openai-compatible']}</option>
                  <option value="openai-chat">{PROTOCOL_LABELS['openai-chat']}</option>
                  <option value="openai-responses">{PROTOCOL_LABELS['openai-responses']}</option>
                </select>
              </div>
              <div>
                <label className="mb-1 block text-[11px] font-medium text-slate-400" htmlFor="provider-baseurl">
                  API 地址
                </label>
                <input
                  id="provider-baseurl"
                  value={draft.baseUrl}
                  onChange={(e) => {
                    updateDraft({ baseUrl: e.target.value });
                    resetAvailableModels();
                  }}
                  placeholder="https://gateway.example/v1"
                  autoComplete="off"
                  spellCheck={false}
                  className={`${fieldClass} font-mono`}
                />
              </div>
            </div>

            <div>
              <label className="mb-1 block text-[11px] font-medium text-slate-400" htmlFor="provider-apikey">
                API 密钥
              </label>
              <div className="flex items-center gap-1.5">
                <input
                  id="provider-apikey"
                  type={showKey ? 'text' : 'password'}
                  value={draft.apiKey}
                  onChange={(e) => {
                    updateDraft({ apiKey: e.target.value });
                    resetAvailableModels();
                  }}
                  placeholder="输入 API 密钥"
                  autoComplete="off"
                  spellCheck={false}
                  className={`${fieldClass} min-w-0 flex-1 font-mono`}
                />
                <button
                  type="button"
                  onClick={() => setShowKey((s) => !s)}
                  className="shrink-0 rounded-lg border border-slate-700 bg-slate-800/60 px-2 py-2 text-[11px] text-slate-300 transition hover:border-slate-500 hover:text-white"
                >
                  {showKey ? '隐藏' : '显示'}
                </button>
              </div>
            </div>

            <div className="border-t border-slate-800/80 pt-3">
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs font-medium text-slate-300">模型</span>
                <button
                  type="button"
                  onClick={() => void handleFetchAvailable()}
                  disabled={fetchingModels}
                  title="从 GET {API 地址}/models 拉取可用模型"
                  className="shrink-0 rounded-lg border border-slate-700 bg-slate-800/60 px-2.5 py-1 text-[11px] text-slate-300 transition hover:border-sky-500/60 hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {fetchingModels ? '获取中…' : '获取可用模型'}
                </button>
              </div>

              {modelsError ? (
                <p className="mt-1.5 break-words text-[10px] text-rose-300">{modelsError}</p>
              ) : modelsNotice ? (
                <p className="mt-1.5 break-words text-[10px] text-emerald-300">{modelsNotice}</p>
              ) : (
                <p className="mt-1.5 text-[10px] text-slate-500">
                  可点击「获取可用模型」从网关拉取并勾选，也可以手动添加模型。
                </p>
              )}

              {availModels.length > 0 ? (
                <div className="mt-2 rounded-lg border border-slate-700 bg-slate-900/60">
                  <div className="flex items-center justify-between gap-2 border-b border-slate-800 px-2.5 py-1.5 text-[10px] text-slate-500">
                    <span>可用模型（{availModels.length}），勾选后加入本提供商</span>
                    <button
                      type="button"
                      onClick={() => setAvailModels([])}
                      className="shrink-0 text-slate-400 transition hover:text-white"
                    >
                      收起列表
                    </button>
                  </div>
                  <div className="max-h-44 overflow-y-auto py-1">
                    {availModels.map((m) => {
                      const checked = draft.models.includes(m);
                      return (
                        <label
                          key={m}
                          className="flex cursor-pointer items-center gap-2 px-2.5 py-1 font-mono text-[11px] transition hover:bg-slate-800/60"
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={() => toggleModel(m)}
                            className="h-3.5 w-3.5 shrink-0 accent-sky-500"
                          />
                          <span className={`min-w-0 truncate ${checked ? 'text-sky-200' : 'text-slate-300'}`} title={m}>
                            {m}
                          </span>
                        </label>
                      );
                    })}
                  </div>
                </div>
              ) : null}

              <div className="mt-2">
                {draft.models.length > 0 ? (
                  <div className="flex flex-wrap gap-1.5">
                    {draft.models.map((m) => (
                      <span
                        key={m}
                        className="inline-flex max-w-full items-center gap-1 rounded-md border border-slate-700 bg-slate-900/70 px-2 py-1 font-mono text-[11px] text-slate-200"
                      >
                        <span className="truncate" title={m}>
                          {m}
                        </span>
                        <button
                          type="button"
                          onClick={() => removeModel(m)}
                          title="移除模型"
                          className="shrink-0 text-slate-500 transition hover:text-rose-300"
                        >
                          ×
                        </button>
                      </span>
                    ))}
                  </div>
                ) : (
                  <div className="text-[10px] text-slate-600">尚未添加模型</div>
                )}
              </div>

              <div className="mt-2">
                {addingModel ? (
                  <div className="flex items-center gap-1.5">
                    <input
                      value={customModel}
                      onChange={(e) => setCustomModel(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter') {
                          e.preventDefault();
                          addCustomModel();
                        }
                      }}
                      placeholder="输入模型名称，如 deepseek-chat"
                      autoComplete="off"
                      spellCheck={false}
                      autoFocus
                      className={`${fieldClass} min-w-0 flex-1 font-mono`}
                    />
                    <button
                      type="button"
                      onClick={addCustomModel}
                      className="shrink-0 rounded-lg border border-sky-500/40 bg-sky-500/10 px-2.5 py-1.5 text-[11px] text-sky-200 transition hover:bg-sky-500/20"
                    >
                      添加
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setAddingModel(false);
                        setCustomModel('');
                      }}
                      className="shrink-0 rounded-lg border border-slate-700 bg-slate-800/60 px-2 py-1.5 text-[11px] text-slate-300 transition hover:text-white"
                    >
                      取消
                    </button>
                  </div>
                ) : (
                  <button
                    type="button"
                    onClick={() => {
                      setAddingModel(true);
                      setModelsError(null);
                    }}
                    className="inline-flex items-center gap-1 rounded-lg border border-slate-700 bg-slate-800/60 px-2.5 py-1.5 text-[11px] text-slate-300 transition hover:border-sky-500/60 hover:text-white"
                  >
                    <span className="text-sm leading-none">＋</span> 添加模型
                  </button>
                )}
              </div>
            </div>

            {testResult ? (
              <div
                className={`rounded-lg border px-2.5 py-2 text-[11px] leading-relaxed ${
                  testResult.ok
                    ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-200'
                    : 'border-rose-500/40 bg-rose-500/10 text-rose-200'
                }`}
              >
                <div className="font-medium">{testResult.ok ? '连接成功' : '连接失败'}</div>
                <div className="mt-0.5 break-words whitespace-pre-wrap font-mono text-[10px] opacity-90">
                  {testResult.text}
                </div>
              </div>
            ) : null}

            {formError ? (
              <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-2.5 py-1.5 text-[11px] text-rose-200">
                {formError}
              </div>
            ) : null}
          </div>

          <div className="flex items-center justify-between gap-2 border-t border-slate-800 px-4 py-3">
            <button
              type="button"
              onClick={() => void handleTestProvider()}
              disabled={testing}
              className="inline-flex items-center gap-1.5 rounded-lg border border-sky-500/40 bg-sky-500/10 px-3 py-1.5 text-xs font-medium text-sky-200 transition hover:bg-sky-500/20 disabled:cursor-not-allowed disabled:opacity-50"
              title="测试该提供商的第一个模型（会先校验模型列表）"
            >
              {testing ? '测试中…' : '测试连接'}
            </button>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={cancelForm}
                className="rounded-lg border border-slate-700 bg-slate-800/60 px-3 py-1.5 text-xs text-slate-300 transition hover:border-slate-500 hover:text-white"
              >
                取消
              </button>
              <button
                type="button"
                onClick={() => void handleSaveProvider()}
                disabled={saving}
                className="inline-flex items-center gap-1.5 rounded-lg bg-slate-100 px-3 py-1.5 text-xs font-medium text-slate-900 transition hover:bg-white disabled:cursor-not-allowed disabled:opacity-50"
              >
                {saving ? '保存中…' : isEditing ? '保存修改' : '创建提供商'}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
