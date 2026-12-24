// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, afterAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ChannelConfig, LlmRegistry, ModelEntry } from '@/lib/types';
import { createModel, emptyRegistry } from '@/lib/llmRegistry';
import ChannelEditModal from './ChannelEditModal';

const tauriMocks = vi.hoisted(() => ({
  deleteLlmChannelApiKey: vi.fn(async () => undefined),
}));

vi.mock('@/lib/tauri', () => ({
  getLlmChannelHeaders: vi.fn(async () => ({})),
  saveLlmChannelHeaders: vi.fn(async () => undefined),
  deleteLlmChannelApiKey: tauriMocks.deleteLlmChannelApiKey,
}));

let root: Root;
let host: HTMLDivElement;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  tauriMocks.deleteLlmChannelApiKey.mockClear();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  document.body.querySelectorAll('[role="dialog"]').forEach((el) => el.remove());
  vi.unstubAllGlobals();
});

function button(label: string): HTMLButtonElement {
  return [...document.body.querySelectorAll('button')].find((el) => el.textContent === label) as HTMLButtonElement;
}

const nativeInputValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
function setInputValue(input: HTMLInputElement, value: string) {
  act(() => {
    nativeInputValue.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('渠道 API Key 清除', () => {
  const channel: ChannelConfig = {
    id: 'c1',
    name: 'Kimi',
    baseUrl: 'https://api.kimi.com/v1',
    enabled: true,
  };
  const registry = (): LlmRegistry => ({ ...emptyRegistry(), channels: [channel] });

  it('点「清除」后保存才会删密钥，输入框本身可清空而不是弹回掩码', async () => {
    const saved: ChannelConfig[] = [];
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry()}
        channelHasKey
        onSave={(ch) => saved.push(ch)}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });

    const keyInput = document.querySelector<HTMLInputElement>('input[type="password"]')!;
    expect(keyInput.value).toBe('');
    expect(keyInput.placeholder).toContain('已保存密钥');

    await act(async () => button('清除').click());
    expect(tauriMocks.deleteLlmChannelApiKey).not.toHaveBeenCalled();

    await act(async () => { button('保存渠道').click(); });
    expect(tauriMocks.deleteLlmChannelApiKey).toHaveBeenCalledWith('c1');
    expect(saved[0].apiKey).toBe('');
  });

  it('清除后取消编辑不删密钥', async () => {
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry()}
        channelHasKey
        onSave={() => {}}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });
    await act(async () => button('清除').click());
    await act(async () => button('取消').click());
    expect(tauriMocks.deleteLlmChannelApiKey).not.toHaveBeenCalled();
  });
});

describe('渠道模型草稿重名校验', () => {
  const channel: ChannelConfig = {
    id: 'c1',
    name: 'DeepSeek',
    baseUrl: 'https://api.deepseek.com/v1',
    enabled: true,
  };
  const modelName = 'deepseek-v4.1-flash';

  async function addModel() {
    await act(async () => button('+ 添加模型').click());
    const dialogs = document.body.querySelectorAll<HTMLElement>('[role="dialog"]');
    const dialog = dialogs[dialogs.length - 1];
    setInputValue(dialog.querySelector<HTMLInputElement>('input[type="text"]')!, modelName);
    await act(async () => button('保存').click());
  }

  it('删除草稿模型后可立即添加同名模型并保存', async () => {
    const original = createModel(channel.id, modelName);
    const registry: LlmRegistry = {
      ...emptyRegistry(),
      channels: [channel],
      models: [original],
    };
    const saved: ModelEntry[][] = [];
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry}
        channelHasKey={false}
        onSave={(_, models) => saved.push(models)}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });

    await act(async () => button('删除').click());
    await addModel();
    expect(document.body.textContent).not.toContain(`该渠道下模型「${modelName}」已存在`);
    await act(async () => button('保存渠道').click());
    expect(saved[0]).toHaveLength(1);
    expect(saved[0][0]).toMatchObject({ channelId: channel.id, modelName });
    expect(saved[0][0].id).not.toBe(original.id);
  });

  it('尚未保存渠道的同名模型草稿也不能重复添加', async () => {
    const registry: LlmRegistry = { ...emptyRegistry(), channels: [channel] };
    const saved: ModelEntry[][] = [];
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry}
        channelHasKey={false}
        onSave={(_, models) => saved.push(models)}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });

    await addModel();
    await addModel();
    expect(document.body.textContent).toContain(`该渠道下模型「${modelName}」已存在`);
    await act(async () => button('保存渠道').click());
    expect(saved[0]).toHaveLength(1);
  });
});

describe('渠道接口协议', () => {
  // `ui/Select` 展开后会把当前项滚进视野；jsdom 没有这个方法，补一个空实现。
  beforeAll(() => {
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
      configurable: true,
      value: vi.fn(),
    });
  });
  afterAll(() => {
    delete (HTMLElement.prototype as Partial<HTMLElement>).scrollIntoView;
  });

  // 老渠道：没有 apiProtocol 字段
  const channel: ChannelConfig = {
    id: 'c1',
    name: 'OpenAI',
    baseUrl: 'https://api.openai.com/v1/',
    enabled: true,
  };
  const registry = (): LlmRegistry => ({ ...emptyRegistry(), channels: [channel] });

  async function openEditor(saved: ChannelConfig[], savedModels: ModelEntry[][] = [], initial = channel) {
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={initial}
        registry={{ ...registry(), channels: [initial] }}
        channelHasKey={false}
        onSave={(ch, models) => {
          saved.push(ch);
          savedModels.push(models);
        }}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });
  }

  const protocolTrigger = () =>
    document.body.querySelector<HTMLButtonElement>('button[aria-label="接口协议"]')!;

  it('老渠道显示默认的 Chat Completions，并让人看到请求会发到哪；保存时写上默认值', async () => {
    const saved: ChannelConfig[] = [];
    await openEditor(saved);
    expect(protocolTrigger().textContent).toContain('Chat Completions');
    expect(document.querySelector('[aria-label="连接预热"]')).toBeNull();
    expect(document.body.textContent).toContain('https://api.openai.com/v1/chat/completions');
    await act(async () => { button('保存渠道').click(); });
    expect(saved[0].apiProtocol).toBe('chat-completions');
  });

  it('Responses 高级设置默认关闭，重新打开渠道后可以单独关闭预热', async () => {
    const saved: ChannelConfig[] = [];
    await openEditor(saved, [], { ...channel, apiProtocol: 'responses' });
    const advanced = document.body.querySelector('details:has([aria-label="Lite 工具增量声明"])')!;
    await act(async () => { advanced.querySelector('summary')!.click(); });
    for (const label of ['Lite 工具增量声明', '连接预热']) {
      const toggle = advanced.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!;
      expect(toggle.getAttribute('aria-checked')).toBe('false');
      await act(async () => { toggle.click(); });
    }
    await act(async () => { button('保存渠道').click(); });
    expect(saved[0].responsesWs).toEqual({ liteTools: true, prewarm: true });

    await openEditor(saved, [], saved[0]);
    const prewarm = document.querySelector<HTMLButtonElement>('[aria-label="连接预热"]')!;
    expect(prewarm.getAttribute('aria-checked')).toBe('true');
    await act(async () => { prewarm.click(); });
    for (const index of [0, 1]) {
      await act(async () => { protocolTrigger().click(); });
      const option = document.querySelectorAll<HTMLElement>('[role="option"]')[index];
      await act(async () => { option.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); });
      expect(Boolean(document.querySelector('[aria-label="连接预热"]'))).toBe(index === 1);
    }
    await act(async () => { button('保存渠道').click(); });
    expect(saved[1].responsesWs).toEqual({ liteTools: true, prewarm: false });
  });

  it('切到 Responses 后，用渠道草稿协议为新增的 GPT-6 自动填表', async () => {
    const saved: ChannelConfig[] = [];
    const savedModels: ModelEntry[][] = [];
    await openEditor(saved, savedModels);
    await act(async () => { protocolTrigger().click(); });
    const options = [...document.body.querySelectorAll<HTMLElement>('[role="option"]')];
    expect(options.map((el) => el.getAttribute('aria-selected'))).toEqual(['true', 'false']);
    // `ui/Select` 的选项在 pointerdown 时选中（和 `QuickCommandPanel` 的测试同一个手法）
    await act(async () => { options[1].dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); });
    expect(protocolTrigger().textContent).toContain('Responses');
    expect(document.body.textContent).toContain('https://api.openai.com/v1/responses');

    await act(async () => button('+ 添加模型').click());
    const dialogs = document.body.querySelectorAll<HTMLElement>('[role="dialog"]');
    const modelForm = dialogs[dialogs.length - 1];
    setInputValue(modelForm.querySelector<HTMLInputElement>('input[type="text"]')!, 'gpt-6.2-sol');
    await act(async () => button('保存').click());
    await act(async () => { button('保存渠道').click(); });
    expect(saved[0].apiProtocol).toBe('responses');
    expect(savedModels[0][0]).toMatchObject({
      modelName: 'gpt-6.2-sol',
      contextWindow: 1_050_000,
      vision: true,
      reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'],
    });
  });
});
