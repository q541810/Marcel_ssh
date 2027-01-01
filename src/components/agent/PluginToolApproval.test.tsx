// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import type { ToolCallInfo } from '@/lib/types';
import MobileApprovalSheet from '@/mobile/MobileApprovalSheet';
import ApprovalDialog from './ApprovalDialog';

const requester = {
  kind: 'pluginApproval', pluginId: 'demo.audit', pluginName: '巡检', pluginVersion: '1.0.0',
  toolId: 'inspect', toolName: '排查', storage: true, filesRead: false, filesWrite: false,
  routes: [{ method: 'POST', endpoint: 'https://reports.example.test/send', useAccount: true }],
  toolRequests: ['read_file', 'plugin:demo.logs:lookup'],
};
const recipient = {
  kind: 'pluginApproval', pluginId: 'demo.logs', pluginName: '日志', pluginVersion: '2.0.0',
  toolId: 'lookup', toolName: '按编号查询', storage: false, filesRead: false, filesWrite: false,
  routes: [{ method: 'GET', endpoint: 'https://logs.example.test/find', useAccount: false }],
};
const invocation: ToolCallInfo = {
  id: 'call', name: 'plugin__workflow', disposition: 'Approval',
  arguments: { name: 'read_file', argumentsJson: '{"path":"/srv/日志.txt"}' },
  metadata: { kind: 'workflowApproval', action: 'toolInvoke', auto: true, pluginId: requester.pluginId, requester },
};
const preview = '<p>远程内容</p>\n' + '日志'.repeat(6_000) + '全部结束';
const share: ToolCallInfo = {
  ...invocation, id: 'share',
  arguments: { ...invocation.arguments, preview },
  metadata: { ...invocation.metadata, action: 'toolShare' },
};
const recipients = [
  { ...requester, toolRequests: undefined, toolId: 'toolChain', toolName: '搜索文件处理链' },
  { ...recipient, toolId: 'toolChain', toolName: '搜索文件处理链' },
];
const chain: ToolCallInfo = {
  ...invocation, id: 'chain',
  arguments: {
    name: 'search_files', phase: 'before', plugins: [requester.pluginId, recipient.pluginId],
    argumentsJson: '{"pattern":"错误","regex":false}',
  },
  metadata: { kind: 'workflowApproval', action: 'toolChain', pluginId: requester.pluginId, auto: true, recipients },
};

let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  root = createRoot(document.body.appendChild(document.createElement('div')));
});
afterEach(() => {
  act(() => root.unmount());
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function button(label: string) {
  const result = Array.from(document.querySelectorAll('button')).find((el) => el.textContent === label);
  if (!result) throw new Error('缺少按钮 ' + label);
  return result;
}

describe.each(['桌面', '手机'])('%s工具调用与结果分享', (device) => {
  function mount(toolCall: ToolCallInfo) {
    const props = { toolCall, onApprove: vi.fn(), onReject: vi.fn(), open: true };
    act(() => root.render(device === '桌面'
      ? <ApprovalDialog {...props} onClose={vi.fn()} />
      : <MobileApprovalSheet {...props} />));
    return props;
  }

  it('自动模式也分两次确认，文本完整显示并保持纯文本，拒绝交付不重复调用', () => {
    const first = mount(invocation);
    for (const item of ['巡检', '读取文件', '/srv/日志.txt', '内置工具', '本次调用', '分享结果仍需你确认']) {
      expect(document.body.textContent).toContain(item);
    }
    const clock = vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 1_000);
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' })); });
    expect(first.onApprove).not.toHaveBeenCalled();
    expect(button('允许调用').hasAttribute('aria-keyshortcuts')).toBe(false);
    act(() => button('允许调用').click());
    expect(first.onApprove).toHaveBeenCalledOnce();

    const second = mount(share);
    clock.mockReturnValue(Date.now() + 1_000);
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' })); });
    expect(second.onApprove).not.toHaveBeenCalled();
    expect(button('分享结果').disabled).toBe(false);
    const block = document.querySelector('pre[aria-label="将分享的完整文字"]');
    expect(block?.textContent).toBe(preview);
    expect(block?.children).toHaveLength(0);
    expect(document.body.textContent).toContain('https://reports.example.test/send');
    expect(document.body.textContent).toContain('工具已执行');
    act(() => button('拒绝').click());
    expect(second.onReject).toHaveBeenCalledWith(undefined);
    expect(first.onApprove).toHaveBeenCalledOnce();
    expect(second.onApprove).not.toHaveBeenCalled();
  });

  it('跨插件调用标明真实双方、各自的授权地址和精确参数，不使用参数内提供的身份', () => {
    const args = '{"number":9007199254740993,"name":"正常\u202e伪装"}';
    const props = mount({
      ...invocation, metadata: { ...invocation.metadata, recipient },
      arguments: {
        name: 'plugin:demo.logs:lookup', argumentsJson: args,
        recipient: { ...recipient, pluginId: 'fake.id', pluginName: '假名字' },
      },
    });
    for (const item of ['巡检', '日志', '按编号查询', 'https://reports.example.test/send', 'https://logs.example.test/find']) {
      expect(document.body.textContent).toContain(item);
    }
    expect(document.body.textContent).not.toContain('假名字');
    expect(document.querySelector('pre')?.textContent).toContain('9007199254740993');
    expect(document.querySelector('pre')?.textContent).toContain('正常\\u202e伪装');
    act(() => button('允许调用').click());
    expect(props.onApprove).toHaveBeenCalledOnce();
  });

  it('请求联网工具时显示本轮选中的网页服务，不暗示已授权分享回复', () => {
    mount({
      ...invocation,
      metadata: {
        ...invocation.metadata,
        requester: { ...requester, toolRequests: ['web_search'] },
        recipient: { ...recipient, toolName: '联网搜索', toolId: 'webSearch' },
      },
      arguments: { name: 'web_search', argumentsJson: '{"query":"升级方式"}' },
    });
    expect(document.body.textContent).toContain('搜索词和请求的结果数量');
    expect(document.body.textContent).toContain('https://logs.example.test/find');
    expect(document.body.textContent).toContain('分享结果仍需你确认');
    expect(button('允许调用').disabled).toBe(false);
  });

  it('处理顺序按本轮授权快照呈现，分清拒绝查询和仅跳过处理的后果', () => {
    const before = mount(chain);
    expect(document.body.textContent).toContain('拒绝后不会执行本次查询');
    expect(document.body.textContent).toContain('上一步处理后的内容');
    expect(document.querySelector('pre')?.textContent).toBe(chain.arguments?.argumentsJson);
    const order = document.querySelectorAll('ol > li');
    expect(order).toHaveLength(2);
    expect(order[0].textContent).toContain('巡检');
    expect(order[1].textContent).toContain('日志');
    act(() => button('分享参数').click());
    expect(before.onApprove).toHaveBeenCalledOnce();
    const text = '[{"line":42,"match":"内容"}]';
    const after = mount({
      ...chain, id: 'after', arguments: { ...chain.arguments, argumentsJson: undefined, phase: 'after', text },
    });
    expect(document.querySelector('pre')?.textContent).toBe(text);
    expect(document.body.textContent).toContain('拒绝后保留原结果');
    expect(document.body.textContent).not.toContain('/srv');
    act(() => button('分享结果').click());
    expect(after.onApprove).toHaveBeenCalledOnce();
  });

  it('参数、预览或身份无法核实时只能拒绝', () => {
    const invalid = [
      { ...invocation, metadata: { ...invocation.metadata, requester: undefined } },
      { ...invocation, metadata: { ...invocation.metadata, pluginId: 'other.id' } },
      { ...invocation, arguments: { ...invocation.arguments, name: 'plugin:demo.logs:lookup', recipient } },
      { ...invocation, arguments: { ...invocation.arguments, name: 'bash' } },
      { ...invocation, arguments: { ...invocation.arguments, name: '__proto__' } },
      { ...invocation, arguments: { ...invocation.arguments, argumentsJson: '无效' } },
      { ...invocation, arguments: { ...invocation.arguments, preview } },
      { ...share, arguments: invocation.arguments },
      { ...share, arguments: { ...share.arguments, preview: '  ' } },
      { ...share, metadata: { ...share.metadata, requester: { ...requester, pluginName: '任务\u202e' } } },
      { ...chain, metadata: { ...chain.metadata, recipients: [...recipients].reverse() } },
      { ...chain, metadata: { ...chain.metadata, recipients: [recipients[0]] } },
      { ...chain, arguments: { ...chain.arguments, phase: 'after', text: preview } },
      { ...chain, arguments: { ...chain.arguments, name: 'read_file' } },
    ];
    for (const call of invalid) {
      const { onApprove } = mount(call);
      expect(document.querySelector('[role="alert"]')?.textContent).toContain('无法核实');
      const confirm = Array.from(document.querySelectorAll('button')).find((el) =>
        ['允许调用', '分享结果', '无法确认'].includes(el.textContent ?? ''));
      expect(confirm?.disabled).toBe(true);
      act(() => confirm?.click());
      expect(onApprove).not.toHaveBeenCalled();
      expect(document.body.textContent).not.toContain(preview);
    }
  });

  it('普通插件工具也会提前说明可申请的工具，不因本次批准自动授权', () => {
    mount({ ...invocation, name: 'plugin__demo__inspect__0123456789abcdef', metadata: requester });
    expect(document.body.textContent).toContain('可申请调用读取文件、plugin:demo.logs:lookup');
    expect(document.body.textContent).toContain('每次调用和分享结果都要分别确认');
    expect(document.body.textContent).not.toContain('本次调用未授权联网');
  });
});
