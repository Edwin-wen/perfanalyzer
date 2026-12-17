import type { LlmConfig, LlmProtocol, LlmProvider, LlmSelection } from '../types';

export const PROTOCOL_LABELS: Record<LlmProtocol, string> = {
  'openai-compatible': 'OpenAI 兼容 (Chat Completions)',
  'openai-chat': 'OpenAI Chat Completions',
  'openai-responses': 'OpenAI Responses',
};

export function isLlmProtocol(value: unknown): value is LlmProtocol {
  return value === 'openai-compatible' || value === 'openai-chat' || value === 'openai-responses';
}

/** 兼容旧配置：早期版本把 Responses API 保存为 "openai"。 */
export function normalizeProtocol(value: unknown): LlmProtocol {
  if (isLlmProtocol(value)) return value;
  if (value === 'openai') return 'openai-responses';
  return 'openai-compatible';
}

/** 把“当前选中的提供商 + 模型”解析成 AI SDK 需要的 LlmConfig。 */
export function resolveLlmConfig(
  providers: LlmProvider[],
  selection: LlmSelection | null,
): LlmConfig | null {
  if (!selection) return null;
  const provider = providers.find((p) => p.id === selection.providerId);
  if (!provider || !provider.models.includes(selection.model)) return null;
  return {
    baseUrl: provider.baseUrl.trim(),
    apiKey: provider.apiKey.trim(),
    model: selection.model,
    protocol: provider.protocol,
  };
}

/** 选中项失效（提供商被删/模型被移除）时，回退到第一个可用模型。 */
export function reconcileSelection(
  providers: LlmProvider[],
  selection: LlmSelection | null,
): LlmSelection | null {
  if (selection) {
    const provider = providers.find((p) => p.id === selection.providerId);
    if (provider && provider.models.includes(selection.model)) return selection;
  }
  for (const provider of providers) {
    if (provider.models.length > 0) {
      return { providerId: provider.id, model: provider.models[0] };
    }
  }
  return null;
}

/** 对话框模型下拉框的 option value 编解码。provider id 不含 "::"。 */
export function modelOptionValue(providerId: string, model: string): string {
  return `${providerId}::${model}`;
}

export function parseModelOptionValue(value: string): LlmSelection | null {
  const idx = value.indexOf('::');
  if (idx <= 0 || idx + 2 >= value.length) return null;
  return { providerId: value.slice(0, idx), model: value.slice(idx + 2) };
}
