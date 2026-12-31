// @vitest-environment jsdom
import { act, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { PluginUiProvider } from '@/components/plugins/PluginUiProvider';
import { useAgentAttachments } from '@/hooks/useAgentAttachments';
import { emptyRegistry } from '@/lib/llmRegistry';
import { publishPluginList } from '@/lib/localPlugins';
import type { UiContribution, UiRegistration } from '@/lib/pluginUi';
import { draftKeyFor, resetAgentDrafts, useAgentDraftStore } from '@/stores/agentDraftStore';
import { AgentComposer } from './AgentComposer';

vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...await importOriginal<typeof import('@tauri-apps/api/core')>(),
  invoke: vi.fn(),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const send = vi.fn();
const onKeyDown = vi.fn();
const setModel = vi.fn(async () => {});
let host: HTMLDivElement;
let root: Root;

function Composer() {
  const attachments = useAgentAttachments({
    conversationId: 'private-chat', sessionId: 'private-session', canInteract: true, visionEnabled: false,
  });
  return (
    <AgentComposer
      attachments={attachments}
      activeConversation={null}
      activeConversationId="private-chat"
      activeSessionStatus="connected"
      canInteract
      commandMenuOpen={false}
      commandMenuRef={useRef(null)}
      inputRef={useRef(null)}
      isCompacting={false}
      isRunning
      isStopping={false}
      mode="agent"
      onCancelCompaction={vi.fn()}
      onCompact={vi.fn()}
      onFork={vi.fn()}
      onInsert={vi.fn()}
      onKeyDown={onKeyDown}
      onPickSkill={vi.fn()}
      onSend={send}
      onStop={vi.fn()}
      registry={{
        ...emptyRegistry(),
        channels: [{ id: 'local', name: '本地', baseUrl: '', enabled: true }],
        models: [
          { id: 'one', channelId: 'local', modelName: 'private-model', displayName: '原模型' },
          { id: 'two', channelId: 'local', modelName: '另一个模型' },
        ],
      }}
      setConversationEffort={vi.fn()}
      setConversationModel={setModel}
      setInput={attachments.setText}
      setMode={vi.fn()}
    />
  );
}

function registration(contribution: UiContribution): UiRegistration {
  return { pluginId: 'example.test', pluginName: '输入扩展', revision: 'sample', contribution };
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetAgentDrafts();
  vi.unstubAllGlobals();
});

it('输入工具只拿到自己的表单。替换名称保留模型选择，撤销插件保留草稿和原生排队', async () => {
  let entries = [
    registration({
      id: 'left', slot: 'agent.input.left', label: '转换',
      inline: { kind: 'button', label: '转换', action: 'convert' },
    }),
    registration({
      id: 'right', slot: 'agent.input.right', label: '余额',
      inline: { kind: 'badge', text: '余额 9' },
    }),
    registration({
      id: 'model', slot: 'agent.model.label', label: '换名', mode: 'replace',
      inline: { kind: 'text', text: '替换名称' },
    }),
  ];
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === 'plugin_ui_list') return entries;
    if (cmd === 'plugin_ui_run') return { output: '完成', elapsedMs: 3, memoryBytes: 0 };
    throw new Error(`未预期的命令 ${cmd}`);
  });
  await act(async () => root.render(<PluginUiProvider mobile={false}><Composer /></PluginUiProvider>));
  const draft = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
  const tools = host.querySelector('[aria-label="输入区插件"]')!;
  const picker = host.querySelector<HTMLButtonElement>('button[aria-label="模型设置：原模型"]')!;
  expect(tools.textContent).toMatch(/转换.*余额 9/);
  expect(picker.textContent).toContain('替换名称');
  expect(picker.querySelector('button,input')).toBeNull();
  act(() => useAgentDraftStore.getState().setText(draftKeyFor('private-chat', null), 'private-draft'));
  await act(async () => tools.querySelector<HTMLButtonElement>('button')!.click());
  expect(invoke).toHaveBeenCalledWith('plugin_ui_run', expect.objectContaining({
    contributionId: 'left', action: 'convert',
  }));
  expect(JSON.stringify(vi.mocked(invoke).mock.calls)).not.toMatch(/private-/);
  expect(send).not.toHaveBeenCalled();
  await act(async () => picker.click());
  const choices = document.querySelectorAll<HTMLButtonElement>('[role="option"]');
  expect(choices[0].textContent).toContain('原模型');
  await act(async () => choices[1].click());
  expect(setModel).toHaveBeenCalledWith('private-chat', 'two');

  entries = [];
  await act(async () => publishPluginList([]));
  expect(tools.childElementCount).toBe(0);
  expect(picker.textContent).toBe('原模型');
  expect(host.querySelector('textarea:not([aria-hidden])')).toBe(draft);
  expect(draft.value).toBe('private-draft');
  act(() => { draft.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
  expect(onKeyDown).toHaveBeenCalledOnce();
  expect(host.querySelector('[aria-label="停止"]')).not.toBeNull();
  act(() => host.querySelector<HTMLButtonElement>('[aria-label="加入队列"]')!.click());
  expect(send).toHaveBeenCalledOnce();
});
