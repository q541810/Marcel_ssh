// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { ToolCallInfo } from '@/lib/types';
import MobileApprovalSheet from '@/mobile/MobileApprovalSheet';
import ApprovalDialog from './ApprovalDialog';
import { InteractionFloatingCapsule } from './InteractionFloatingCapsule';

const call: ToolCallInfo = {
  id: 'route-approval',
  name: 'plugin__workflow',
  metadata: { kind: 'workflowApproval', pluginId: 'test.router', action: 'routeModel', auto: true },
  disposition: 'Approval',
  arguments: {
    from: { channel: '旧渠道', model: 'model-1', service: 'https://old.example' },
    to: { channel: '新渠道', model: 'model-2', service: 'https://new.example' },
    phase: 'retry',
    status: 429,
  },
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
});

function switchButton() {
  return Array.from(document.querySelectorAll('button')).find(button => button.textContent === '同意切换')!;
}

it.each(['桌面', '手机'])('%s切换必须展示目标、费用和适用范围，失效快照不能批准', (device) => {
  const onApprove = vi.fn();
  function mount(toolCall: ToolCallInfo) {
    const props = { toolCall, onApprove, open: true, onReject: vi.fn() };
    act(() => root.render(device === '桌面'
      ? <ApprovalDialog {...props} onClose={vi.fn()} />
      : <MobileApprovalSheet {...props} />));
  }

  mount(call);
  for (const item of ['test.router', '限流', '429', '旧渠道', '新渠道', 'model-2', 'https://new.example',
    '历史消息', '可能产生费用', '下次发送仍按原设置', '拒绝将停止本轮']) {
    expect(document.body.textContent).toContain(item);
  }
  expect(switchButton().hasAttribute('aria-keyshortcuts')).toBe(false);
  const clock = vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 1_000);
  act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' })); });
  clock.mockRestore();
  expect(onApprove).not.toHaveBeenCalled();
  act(() => switchButton().click());
  expect(onApprove).toHaveBeenCalledOnce();

  mount({ ...call, arguments: { ...call.arguments, phase: 'initial', status: undefined } });
  expect(document.body.textContent).not.toContain('限流');
  expect(switchButton().disabled).toBe(false);
  mount({ ...call, arguments: { ...call.arguments, to: { channel: '伪装\u202e', model: 'x', service: 'x' } } });
  expect(document.body.textContent).toContain('无法核实');
  expect(switchButton().disabled).toBe(true);
  expect(document.body.textContent).not.toContain('伪装');
});

it.each(['桌面', '手机'])('%s续跑前展示原因和额外费用，不用回车直接批准', device => {
  const onApprove = vi.fn();
  const mount = (reason: string) => {
    const toolCall = {
      ...call, arguments: { reason },
      metadata: { ...call.metadata, action: 'continueTask' },
    };
    const props = { toolCall, onApprove, open: true, onReject: vi.fn() };
    act(() => root.render(device === '桌面'
      ? <ApprovalDialog {...props} onClose={vi.fn()} />
      : <MobileApprovalSheet {...props} />));
    return Array.from(document.querySelectorAll('button')).find(button => button.textContent === '同意继续')!;
  };
  const approve = mount('请再核对一次计算结果');
  for (const item of ['test.router', '请再核对一次计算结果', '额外费用', '保留已有回复']) {
    expect(document.body.textContent).toContain(item);
  }
  expect(approve.hasAttribute('aria-keyshortcuts')).toBe(false);
  const clock = vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 1_000);
  act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' })); });
  clock.mockRestore();
  expect(onApprove).not.toHaveBeenCalled();
  act(() => approve.click());
  expect(onApprove).toHaveBeenCalledOnce();
  expect(mount('重新检查\n第三项').disabled).toBe(false);
  expect(mount('原因\u0001').disabled).toBe(true);
  expect(mount('错误\u202e原因').disabled).toBe(true);
  expect(document.body.textContent).toContain('无法核实');
});

it.each(['routeModel', 'tool', 'subtask', 'resume', 'continueTask', 'toolInvoke', 'toolShare', 'toolChain', 'unknown'])('收起审批时按能否看到目标决定快捷批准 %s', action => {
  act(() => root.render(
    <InteractionFloatingCapsule
      interaction={{
        type: 'interactionActive', kind: 'approval', interactionId: 'test', taskId: 'task',
        sessionId: 'session', conversationId: 'conversation', conversationTitle: 'test', queueLength: 1,
        approval: {
          toolName: call.name, toolCallId: call.id, arguments: call.arguments, disposition: call.disposition,
          metadata: { ...call.metadata, action },
        },
      }}
      onApprove={vi.fn()} onExpand={vi.fn()}
    />,
  ));
  expect(!!document.querySelector('[aria-label="批准"]')).toBe(action === 'resume');
  expect(document.querySelector('[aria-label="展开"]')).not.toBeNull();
});
