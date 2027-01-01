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
import { AgentPluginScope } from '../AgentPluginScope';
import { AgentComposer } from './AgentComposer';

vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...await importOriginal<typeof import('@tauri-apps/api/core')>(),
  invoke: vi.fn(),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const send = vi.fn();
const stop = vi.fn();
const cancelCompaction = vi.fn();
const onKeyDown = vi.fn();
const setModel = vi.fn(async () => {});
let host: HTMLDivElement;
let root: Root;

function Composer({ running = true, compacting = false }: { running?: boolean; compacting?: boolean }) {
  const attachments = useAgentAttachments({
    conversationId: 'private-chat', sessionId: 'private-session', canInteract: true, visionEnabled: false,
  });
  const inputRef = useRef<HTMLTextAreaElement>(null);
  return (
    <AgentPluginScope session={{
      id: 'private-session', connectionId: 'private-server', configId: 'private-host',
      status: 'connected', createdAt: '2026-12-31T09:00:00Z', connectionEpoch: 1,
    }} enabled attachments={attachments} inputRef={inputRef} userJustSentRef={useRef(false)}>
      <AgentComposer
        attachments={attachments}
        activeConversation={null}
        activeConversationId="private-chat"
        activeSessionStatus="connected"
        canInteract
        commandMenuOpen={false}
        commandMenuRef={useRef(null)}
        inputRef={inputRef}
        isCompacting={compacting}
        isRunning={running}
        isStopping={false}
        mode="agent"
        onCancelCompaction={cancelCompaction}
        onCompact={vi.fn()}
        onFork={vi.fn()}
        onInsert={vi.fn()}
        onKeyDown={onKeyDown}
        onPickSkill={vi.fn()}
        onSend={send}
        onStop={stop}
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
    </AgentPluginScope>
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

it('插件可重排真实编辑器和模型工具，表单拿不到草稿，替换、包裹与撤权不重建编辑器', async () => {
  const entry = registration({
    id: 'composer', slot: 'agent.composer', label: '紧凑输入', mode: 'replace',
    inline: { kind: 'stack', children: [
      { kind: 'native', id: 'tools' },
      { kind: 'button', label: '操作', action: 'convert' },
      { kind: 'native', id: 'editor' },
    ] },
  });
  let entries = [entry];
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === 'plugin_ui_list') return entries;
    if (cmd === 'plugin_ui_run') return { output: '完成', elapsedMs: 3, memoryBytes: 0 };
    throw new Error(`未预期的命令 ${cmd}`);
  });
  const draw = async (running = true, compacting = false) => {
    await act(async () => root.render(
      <PluginUiProvider mobile={false}><Composer running={running} compacting={compacting} /></PluginUiProvider>,
    ));
  };
  await draw();
  const button = (label: string) => host.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`);
  const draft = () => host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])');
  const toggle = () => host.querySelector<HTMLButtonElement>('[data-plugin-layout-toggle]')!;
  const picker = button('模型设置：原模型')!;
  const editor = draft()!;
  expect(picker.compareDocumentPosition(editor) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  act(() => useAgentDraftStore.getState().setText(draftKeyFor('private-chat', null), 'private-draft'));
  editor.setSelectionRange(1, 4);
  await act(async () => [...host.querySelectorAll('button')].find((b) => b.textContent === '操作')!.click());
  expect(invoke).toHaveBeenCalledWith('plugin_ui_run', expect.objectContaining({
    contributionId: 'composer', input: JSON.stringify({ context: {}, values: {} }),
  }));
  expect(JSON.stringify(vi.mocked(invoke).mock.calls)).not.toContain('private-');
  expect(button('停止')!.closest('[data-plugin-ui-inline]')).toBeNull();
  act(() => button('加入队列')!.click());
  expect(send).toHaveBeenCalledOnce();
  await act(async () => toggle().click());
  expect(draft()).toBe(editor);
  expect(editor.compareDocumentPosition(picker) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(editor.selectionStart).toBe(1);
  expect(editor.selectionEnd).toBe(4);
  await act(async () => toggle().click());
  entries = [{ ...entry, revision: 'replace-all', contribution: {
    ...entry.contribution, inline: { kind: 'text', text: '自定义表单' },
  } }];
  await act(async () => publishPluginList([]));
  expect(host.textContent).toContain('自定义表单');
  expect(draft()).toBeNull();
  expect(button('加入队列')).toBeNull();
  act(() => button('停止')!.click());
  expect(stop).toHaveBeenCalledOnce();
  await draw(false);
  expect(button('发送')).toBeNull();
  await draw(false, true);
  act(() => button('取消压缩')!.click());
  expect(cancelCompaction).toHaveBeenCalledOnce();
  await draw();
  entries = [{ ...entry, revision: 'wrap', contribution: {
    ...entry.contribution, mode: 'wrap', inline: { kind: 'stack', children: [
      { kind: 'content' }, { kind: 'text', text: '补充表单' },
    ] },
  } }];
  await act(async () => publishPluginList([]));
  expect(host.textContent).toContain('补充表单');
  expect(draft()).toBe(editor);
  expect(host.querySelectorAll('[aria-label="停止"]')).toHaveLength(1);
  expect(button('停止')!.closest('[data-plugin-ui-inline]')).toBeNull();
  editor.focus();
  editor.setSelectionRange(3, 6);
  entries = [];
  await act(async () => publishPluginList([]));
  expect(toggle()).toBeNull();
  expect(draft()).toBe(editor);
  expect(document.activeElement).toBe(editor);
  expect(editor.value).toBe('private-draft');
  expect([editor.selectionStart, editor.selectionEnd]).toEqual([3, 6]);
  expect(button('模型设置：原模型')).toBe(picker);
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
