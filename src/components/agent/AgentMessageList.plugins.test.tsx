// @vitest-environment jsdom
import { act, type ComponentProps, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentMessage } from '@/lib/types';
import type { UiContribution, UiRegistration } from '@/lib/pluginUi';
import * as localPlugins from '@/lib/localPlugins';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import { PluginUiRuntime } from '@/components/plugins/pluginUiRuntime';
import { composeUserInput } from '@/lib/userInput';
import { OutputPage } from '@/lib/liveOutputSegments';
import { useMemoryStore } from '@/stores/memoryStore';
import { storedMessageToAgentMessage } from '@/stores/messageConversion';
import AgentMessageList from './AgentMessageList';
import ToolCallCard from './ToolCallCard';

// 只记录传到宿主的 sourceText 和对外公开的 context，仍然使用真实的插件渲染器。
const sources = vi.hoisted(() => new Map<string, string | (() => string) | undefined>());
vi.mock('@/components/plugins/PluginSlot', async (original) => {
  const actual = await original<typeof import('@/components/plugins/PluginSlot')>();
  return {
    ...actual,
    PluginSlot(props: ComponentProps<typeof actual.PluginSlot>) {
      const { name, slotKey, context, sourceText } = props;
      sources.set(`${name}:${slotKey}`, sourceText);
      return (
        <div data-slot={name} data-key={slotKey} data-context={JSON.stringify(context)}>
          <actual.PluginSlot {...props} />
        </div>
      );
    },
  };
});
vi.mock('./PluginArtifacts', () => ({ default: () => <span>宿主交付的附件</span> }));
vi.mock('./UserMessageAttachments', () => ({ default: () => <span>用户附图</span> }));
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: (selector: (s: unknown) => unknown) =>
    selector({ settings: { foldCompletedTurns: false } }),
}));

const timestamp = '2026-01-01T00:00:00Z';
const user: AgentMessage = {
  id: 'u', role: 'user', content: '用户正文', timestamp,
  pluginMemoryUnavailable: true, imagePaths: ['private.png'],
};
const reply: AgentMessage = { id: 'a', role: 'assistant', content: '回复正文', timestamp };
const tool = (result: Partial<NonNullable<AgentMessage['toolResult']>> = {}): AgentMessage => ({
  id: 't', role: 'tool', content: '', timestamp,
  toolResult: {
    toolName: 'bash', summary: '', result: '工具输出', success: true, blocked: false,
    arguments: { command: '私有命令' }, ...result,
  },
});

let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  sources.clear();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  host = document.createElement('div');
  host.className = 'overflow-y-auto';
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function slots() {
  return Array.from(host.querySelectorAll<HTMLElement>('[data-slot]'), ({ dataset }) =>
    [dataset.slot, dataset.key, JSON.parse(dataset.context!)]);
}

function registration(contribution: UiContribution): UiRegistration {
  return { pluginId: 'test', pluginName: '测试', revision: '1', contribution };
}
const allSlots = ['agent.message.body', 'agent.message.after', 'agent.tool.body', 'agent.tool.after']
  .map((slot) => registration({
    slot, id: slot, label: '测试', mode: slot.endsWith('.body') ? 'replace' : 'add',
    inline: { kind: 'text', text: slot.endsWith('.body') ? '替换正文' : '附加入口' },
  }));

function render(content: ReactNode, mobile = false, entries = allSlots) {
  const registry = buildUiRegistry(entries, mobile ? 'android' : 'windows');
  root.render(
    <PluginUiRuntime.Provider value={{ registry, mobile, show: vi.fn(), reload: vi.fn() }}>
      {content}
    </PluginUiRuntime.Provider>,
  );
}

describe('对话消息和工具卡的插件展示边界', () => {
  const toolName = 'plugin__test__inspect__0123456789abcdef';
  const renderer = 'a'.repeat(64);
  const card = {
    type: 'report', ref: 'week-3', title: '巡检报告', text: '当前负载正常',
    fields: { load: 42, healthy: true, trend: [{ label: '昨天', value: 2 }] },
    toolName, pluginId: 'test', renderer,
  };
  const entry = { cardRenderer: renderer, ...registration({
    id: 'report', slot: 'agent.card', key: 'report', mode: 'replace', label: '巡检',
    inline: { kind: 'stack', children: [
      { kind: 'source', path: '/fields/load', format: 'badge' },
      { kind: 'chart', from: 'source', path: '/fields/trend', variant: 'line', label: '趋势' },
      { kind: 'button', label: '再检查', action: 'check' },
    ] },
  }) };

  it.each([false, true])('只有原插件同一修订的入口能展示会话卡，触屏模式 %s', async (mobile) => {
    const run = vi.spyOn(localPlugins, 'runPluginUi').mockResolvedValue({ output: '检查通过', elapsedMs: 0, memoryBytes: 0 });
    // 从同步或分叉后的真实历史格式重新打开，卡片和附件可以同时交付。
    const message = storedMessageToAgentMessage({
      id: 't', conversationId: 'copy', timestamp, createdAt: timestamp, role: 'tool', content: '工具输出',
      toolCallsJson: JSON.stringify({
        id: 'inspect', name: toolName, arguments: { private: '工具参数' }, success: true, blocked: false,
        metadata: { kind: 'pluginArtifacts', card, files: [{ id: '5ab6f2de-753a-4b1c-a0ab-234543678abc' }] },
      }),
    });
    const view = <AgentMessageList messages={[message]} />;
    const other = [
      { ...entry, pluginId: 'other' },
      { ...entry, revision: '2', cardRenderer: 'b'.repeat(64) },
      { ...entry, contribution: { ...entry.contribution, id: 'wildcard', key: undefined } },
      { ...entry, contribution: { ...entry.contribution, id: 'wrong-kind', key: 'daily' } },
      registration({ ...entry.contribution, id: 'no-binding' }),
    ];
    act(() => render(view, mobile, [...other, entry]));
    expect(host.textContent).toContain('巡检报告');
    expect(host.textContent).toContain('宿主交付的附件');
    expect(host.textContent).toContain('42');
    expect(host.querySelector('svg[role="img"]')).not.toBeNull();
    expect(host.textContent).not.toContain('当前负载正常');
    const source = sources.get('agent.card:test:report:' + renderer);
    expect(typeof source === 'function' && JSON.parse(source())).toEqual({
      type: card.type, title: card.title, text: card.text, fields: card.fields,
    });
    const buttons = Array.from(host.querySelectorAll<HTMLButtonElement>('[data-plugin-ui-inline] button'))
      .filter((button) => button.textContent === '再检查');
    expect(buttons).toHaveLength(1);
    await act(async () => buttons[0].click());
    expect(run).toHaveBeenCalledOnce();
    expect(run.mock.calls[0][0].pluginId).toBe('test');
    expect(run.mock.calls[0][1]).toBe('check');
    expect(JSON.parse(run.mock.calls[0][2])).toEqual({ context: { cardType: 'report', cardRef: 'week-3' }, values: {} });
    act(() => host.querySelector<HTMLButtonElement>('button[aria-pressed]')!.click());
    expect(host.textContent).toContain('当前负载正常');
    expect(host.textContent).not.toContain('再检查');
    act(() => host.querySelector<HTMLButtonElement>('button[aria-pressed]')!.click());
    expect(host.textContent).toContain('再检查');
    for (const entries of [other, []]) {
      act(() => render(view, mobile, entries));
      expect(host.textContent).toContain('当前负载正常');
      expect(host.textContent).not.toContain('再检查');
    }
    act(() => render(<ToolCallCard message={message} searchKeyword="工具输出" />, mobile, [entry]));
    expect(host.textContent).toContain('当前负载正常');
    expect(host.textContent).not.toContain('再检查');
  });

  it('损坏、冒名、异常的历史工具结果不能挂载卡片', () => {
    const metadata = { kind: 'pluginCard', card };
    for (const message of [
      tool({ metadata }), tool({ metadata, toolName: 'generate_image' }),
      tool({ metadata, toolName, success: false }), tool({ metadata, toolName, blocked: true }),
      tool({ metadata, toolName, wasAborted: true }), tool({ metadata, toolName, wasTimeout: true }),
      ...[{ pluginId: 'fake' }, { renderer: 'fake' }, { title: '冒\u202e名' }, { ref: '../foreign' },
        { fields: { data: [{ handle: 'private' }] } }, { fields: { data: [null] } }]
        .map((bad) => tool({ toolName, metadata: { ...metadata, card: { ...card, ...bad } } })),
    ]) {
      act(() => render(<ToolCallCard message={message} autoExpand />, false, [entry]));
      expect(host.querySelector('section[aria-label="巡检报告"]')).toBeNull();
      expect(host.textContent).not.toContain('再检查');
      expect(host.textContent).toContain('工具输出');
    }
  });

  it.each([false, true])('仅替换用户与助手正文，复制与撤回使用原消息，触屏模式 %s', (mobile) => {
    const copy = vi.fn();
    const rollback = vi.fn();
    act(() => render(
      <AgentMessageList
        messages={[user, { id: 's', role: 'system', content: '系统警告', timestamp }, reply]}
        onCopy={copy} onRollback={rollback} alwaysShowActions={mobile}
      />, mobile,
    ));
    expect(slots()).toEqual([
      ['agent.message.body', 'user', { role: 'user' }],
      ['agent.message.after', 'user', { role: 'user' }],
      ['agent.message.body', 'assistant', { role: 'assistant' }],
      ['agent.message.after', 'assistant', { role: 'assistant' }],
    ]);
    expect(host.textContent).not.toMatch(/用户正文|回复正文/);
    expect(sources.get('agent.message.body:user')).toBe(user.content);
    expect(sources.get('agent.message.body:assistant')).toBe(reply.content);
    expect(sources.get('agent.message.after:user')).toBeUndefined();
    expect(host.textContent).toContain('用户附图');
    expect(host.textContent).toContain('本轮未加载插件记忆');
    expect(host.textContent).toContain('系统警告');
    act(() => {
      host.querySelector<HTMLButtonElement>('[title="复制消息"]')!.click();
      host.querySelector<HTMLButtonElement>('[title="撤回到这条消息"]')!.click();
    });
    expect(copy).toHaveBeenCalledWith(user);
    expect(rollback).toHaveBeenCalledWith(user);
  });

  it.each([false, true])('消息内可排列原正文、时间与署名，操作只收到角色，搜索仍能定位原文（手机 %s）', async (mobile) => {
    const run = vi.spyOn(localPlugins, 'runPluginUi').mockResolvedValue({ output: '', elapsedMs: 0, memoryBytes: 0 });
    const layout = registration({
      slot: 'agent.message.body', id: 'text', label: '列表', mode: 'replace',
      inline: { kind: 'stack', children: [
        { kind: 'row', children: [{ kind: 'native', id: 'time' }, { kind: 'native', id: 'author' }] },
        { kind: 'native', id: 'body' },
        { kind: 'text', text: '字段=[{{context.time}}{{context.body}}{{values.time}}{{values.body}}]' },
        { kind: 'button', label: '自定义操作', action: 'check' },
      ] },
    });
    const messages = [user, { ...reply, reasoningContent: '内部思考' }];
    act(() => render(<AgentMessageList messages={messages} alwaysShowActions={mobile} />, mobile, [layout]));
    expect(host.querySelectorAll('[data-plugin-message-time]')).toHaveLength(2);
    for (const [message, author] of [[user, '我'], [reply, '助手']] as const) {
      const body = host.querySelector('[data-slot="agent.message.body"][data-key="' + message.role + '"]')!;
      expect(body.querySelector('time')!.dateTime).toBe(new Date(timestamp).toISOString());
      expect(body.textContent).toContain(author + message.content + '字段=[]');
      expect(body.textContent).not.toContain('内部思考');
      const action = Array.from(body.querySelectorAll('button')).find((item) => item.textContent === '自定义操作')!;
      await act(async () => action.click());
      expect(JSON.parse(run.mock.calls[run.mock.calls.length - 1][2])).toEqual({ context: { role: message.role }, values: {} });
    }
    expect(run).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain('用户附图');
    expect(host.textContent).toContain('本轮未加载插件记忆');
    const userBody = host.querySelector('[data-slot="agent.message.body"][data-key="user"]')!;
    act(() => userBody.querySelector<HTMLButtonElement>('button[aria-pressed]')!.click());
    expect(userBody.textContent).toContain(user.content);
    expect(userBody.querySelector('time')).toBeNull();
    expect(userBody.textContent).not.toContain('自定义操作');
    act(() => render(
      <AgentMessageList messages={messages} searchKeyword="正文" matchedMessageIds={['u', 'a']} />, mobile, [layout],
    ));
    expect(host.querySelector('[data-plugin-message-time]')).toBeNull();
    expect(host.querySelector('mark')!.textContent).toBe('正文');
  });

  it('宿主正文数据不带附件、引用或思考内容', () => {
    const userInput = {
      version: 1 as const, text: '普通正文',
      textAttachments: [{ id: 'f', name: '附件.txt', content: '附件内容' }],
      replyTo: { toolCallId: 'q', question: '私有引用' },
    };
    act(() => render(<AgentMessageList messages={[
      { ...user, userInput, content: composeUserInput(userInput) },
      { ...reply, reasoningContent: '内部思考' },
    ]} />));
    expect(sources.get('agent.message.body:user')).toBe('普通正文');
    expect(sources.get('agent.message.body:assistant')).toBe(reply.content);
  });

  it('搜索命中原消息和工具输出时显示原文高亮，附加入口仍在', () => {
    act(() => render(
      <AgentMessageList messages={[user, tool()]} searchKeyword="正文 输出" matchedMessageIds={['u', 't']} />,
    ));
    expect(Array.from(host.querySelectorAll('mark'), (mark) => mark.textContent)).toEqual(['正文', '输出']);
    expect(slots().map(([name]) => name)).toEqual(['agent.message.after', 'agent.tool.after']);
  });

  it('换对话不沿用相同消息标识的取消提示，未完成的操作在离开时取消', async () => {
    vi.spyOn(useMemoryStore.getState(), 'loadNotes').mockResolvedValue(undefined);
    let finish!: (value: localPlugins.PluginResult) => void;
    const run = vi.spyOn(localPlugins, 'runPluginUi')
      .mockRejectedValueOnce({ kind: 'Cancelled', message: '撤销' })
      .mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    const cancel = vi.spyOn(localPlugins, 'cancelPendingPluginRequest').mockImplementation(() => {});
    const entries = [registration({
      id: 'task', slot: 'agent.message.after', label: '查询',
      inline: { kind: 'button', label: '查询', action: 'run' },
    })];
    const change = (id: string) => act(() => render(
      <AgentMessageList conversationId={id} messages={[user]} />, false, entries,
    ));
    const button = () => host.querySelector<HTMLButtonElement>('[data-plugin-ui-inline] button')!;
    change('first');
    await act(async () => button().click());
    expect(host.textContent).toContain('已取消');
    change('second');
    expect(host.textContent).not.toContain('已取消');
    await act(async () => button().click());
    expect(run).toHaveBeenCalledTimes(2);
    change('first');
    expect(cancel).toHaveBeenCalledOnce();
    await act(async () => finish({ output: '旧对话结果', elapsedMs: 0, memoryBytes: 0 }));
    expect(host.textContent).not.toMatch(/已取消|运行中|旧对话结果/);
  });

  it('成功的工具展开后可替换结果，宿主的审批提示和已交付附件一直可见', () => {
    const message = tool({
      toolName: 'generate_image',
      metadata: { kind: 'pluginArtifacts', files: [{ id: '5ab6f2de-753a-4b1c-a0ab-234543678abc' }] },
    });
    message.modelApproval = { status: 'done', decision: 'route_to_human', reasons: ['核对用量'] };
    act(() => render(<AgentMessageList messages={[message]} />));
    const after = ['agent.tool.after', 'generate_image', { tool: 'generate_image' }];
    expect(slots()).toEqual([after]);
    act(() => host.querySelector<HTMLButtonElement>('button[aria-expanded="false"]')!.click());
    expect(slots()).toEqual([['agent.tool.body', 'generate_image', { tool: 'generate_image' }], after]);
    expect(host.textContent).toContain('核对用量');
    expect(host.textContent).toContain('宿主交付的附件');
    expect(sources.get('agent.tool.body:generate_image')).toBeUndefined();
    expect(host.textContent).not.toContain('工具输出');
  });

  it('按工具名提取 JSON 字段，原文随时可查，撤权立即还原', () => {
    const entry = registration({
      id: 'quota', label: '剩余额度', slot: 'agent.tool.body', key: 'bash', mode: 'replace',
      inline: { kind: 'source', path: '/quota', format: 'badge' },
    });
    const data = '{"quota":42,"other":"完整信息"}';
    const card = <ToolCallCard message={tool({ result: data })} autoExpand />;
    act(() => render(card, true, [entry]));
    expect(host.textContent).toContain('42');
    expect(host.textContent).not.toContain('完整信息');
    const reveal = host.querySelector<HTMLButtonElement>('button[aria-pressed]')!;
    act(() => reveal.click());
    expect(host.querySelector('pre')?.textContent).toBe(data);
    act(() => reveal.click());
    expect(host.textContent).not.toContain('完整信息');
    act(() => render(card, true, []));
    expect(host.querySelector('pre')?.textContent).toBe(data);
    expect(host.querySelector('button[aria-pressed]')).toBeNull();
  });

  it.each([false, true])('插件加工结果仅由宿主展示，原文仍在，触屏模式 %s', (mobile) => {
    const text = '<img src="private">本轮模型文本';
    const pluginOutput = { plugins: ['first', 'second.plugin'], text };
    const message = tool({ toolName: 'job_list', metadata: { pluginOutput } });
    const card = <ToolCallCard message={message} autoExpand />;
    act(() => render(card, mobile, []));
    expect(host.textContent).toContain('工具输出');
    expect(host.textContent).toContain('插件已加工');
    const details = host.querySelector('details')!;
    const summary = details.querySelector('summary')!;
    expect(summary.textContent).toContain('first → second.plugin');
    expect(details.open).toBe(false);
    act(() => summary.click());
    expect(details.open).toBe(true);
    expect(details.querySelector('pre')?.textContent).toBe(text);
    expect(details.querySelector('img')).toBeNull();
    act(() => render(card, mobile));
    expect(host.textContent).toContain('替换正文');
    expect(host.textContent).toContain(text);
    expect(slots()).toEqual([['agent.tool.body', 'job_list', { tool: 'job_list' }]]);
    expect(sources.get('agent.tool.body:job_list')).toBe('工具输出');
  });

  it('跨设备历史校验加工记录，跳过旧记录、附件、异常状态和不受支持的工具', () => {
    const pluginOutput = { plugins: ['demo'], text: '只给模型' };
    const valid = { toolName: 'job_list', metadata: { pluginOutput } };
    for (const patch of [
      { metadata: {} }, { metadata: { files: [], pluginOutput } },
      { success: false }, { blocked: true }, { wasAborted: true }, { wasTimeout: true },
      { toolName: 'bash' }, { toolName: 'plugin__no__share' },
      { metadata: { pluginOutput: { ...pluginOutput, plugins: ['无效'] } } },
      { metadata: { pluginOutput: { ...pluginOutput, text: '禁止\u202e反向' } } },
    ]) {
      act(() => render(<ToolCallCard message={tool({ ...valid, ...patch })} autoExpand />, true, []));
      expect(host.textContent).not.toMatch(/插件已加工|只给模型|禁止/);
    }
    const shared = tool({
      toolName: 'plugin__source__tool__0123456789abcdef',
      metadata: { pluginOutput, publicText: '仅可分享' },
    });
    act(() => render(<ToolCallCard message={shared} autoExpand />, true, []));
    expect(host.textContent).toContain('只给模型');
    expect(host.textContent).not.toContain('仅可分享');
  });

  it('长日志按需读取完整文本，不因显示或替换卡片而提前解压', () => {
    const page = new OutputPage('上一段\n');
    const read = vi.spyOn(page, 'read');
    const result = tool({ outputPages: [page], result: '最后一段' });
    act(() => render(<ToolCallCard message={result} autoExpand />));
    expect(read).not.toHaveBeenCalled();
    expect(slots()).toEqual([['agent.tool.body', 'bash', { tool: 'bash' }]]);
    const source = sources.get('agent.tool.body:bash');
    expect(typeof source === 'function' && source()).toBe('上一段\n最后一段');
    expect(read).toHaveBeenCalledOnce();
  });

  it.each([{ success: false }, { blocked: true }, { wasAborted: true }, { wasTimeout: true }])(
    '异常情况 %o 不能被插件替换',
    (result) => {
      act(() => render(<ToolCallCard message={tool(result)} autoExpand />));
      expect(slots()).toEqual([]);
      expect(host.textContent).toContain('工具输出');
    },
  );

  it('等待回答、思考和模型审批阶段没有扩展，专有提问卡结束后只允许追加入口', () => {
    const question = tool({ toolName: 'ask_user' });
    act(() => render(<AgentMessageList messages={[
      { ...reply, content: '', reasoningDisplay: '内部思考', isThinking: true },
      { ...question, isExecuting: true },
      { ...tool(), id: 't2', modelApproval: { status: 'checking' } },
    ]} />));
    expect(slots()).toEqual([]);
    expect(host.textContent).toContain('等待你的回答');
    act(() => render(<AgentMessageList messages={[question]} />));
    expect(host.textContent).toContain('已回答');
    expect(slots()).toEqual([['agent.tool.after', 'ask_user', { tool: 'ask_user' }]]);
  });
});
