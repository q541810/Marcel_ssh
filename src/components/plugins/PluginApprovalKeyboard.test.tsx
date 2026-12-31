// @vitest-environment jsdom
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import Modal from '@/components/ui/Modal';
import ApprovalDialog from '@/components/agent/ApprovalDialog';
import type { UiEntry } from '@/lib/pluginUi';
import { PluginWorkbench } from './PluginWorkbench';
import DesktopPluginShell from './DesktopPluginShell';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const approve = vi.fn();
const minimize = vi.fn();
const open = vi.fn();
const entry: UiEntry = {
  pluginId: 'demo.app', pluginName: '计算器', revision: 'r1', id: 'demo.app:panel',
  label: '估算', context: {}, open,
  contribution: { slot: 'app.workspace', id: 'panel', label: '估算', view: { kind: 'text', text: '估算' } },
};
let root: Root;
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  const div = document.createElement('div');
  document.body.append(div);
  root = createRoot(div);
});
afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  vi.useRealTimers();
  vi.clearAllMocks();
});

function Fixture({ kind }: { kind: 'workbench' | 'dialog' | 'page' }) {
  const [shown, setShown] = useState(true);
  return (
    <>
      <ApprovalDialog toolCall={{ id: 'pending', name: 'bash', disposition: 'ForceApproval', arguments: { command: 'hostname' } }}
        open onApprove={approve} onReject={vi.fn()} onClose={vi.fn()} onMinimize={minimize} />
      {kind === 'workbench' ? (
        <Modal open={shown} title="插件工作台" onClose={() => setShown(false)}>
          <PluginWorkbench groups={[{ title: '常用', entries: [entry] }]} onClose={() => setShown(false)} />
        </Modal>
      ) : shown && (
        <DesktopPluginShell title="估算" pluginName="计算器" presentation={kind} onClose={() => setShown(false)}>
          <input />
        </DesktopPluginShell>
      )}
    </>
  );
}

function key(target: EventTarget, key: string) {
  act(() => { target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })); });
}

describe('插件键盘操作和后台命令审批', () => {
  it('搜索框回车打开首个入口，后台审批不响应', () => {
    act(() => root.render(<Fixture kind="workbench" />));
    vi.setSystemTime(Date.now() + 1000);
    key(document.querySelector('input[type=search]')!, 'Enter');
    expect(open).toHaveBeenCalledOnce();
    expect(approve).not.toHaveBeenCalled();
  });

  it.each(['workbench', 'dialog', 'page'] as const)('%s 的标题或空白区域获得焦点时 Enter / Esc 不应传给审批', (kind) => {
    act(() => root.render(<Fixture kind={kind} />));
    vi.setSystemTime(Date.now() + 1000);
    const button = document.querySelector('[aria-modal="true"] [aria-label="关闭"]')!;
    expect(button).not.toBeNull();
    key(button, 'Enter');
    key(document, 'Enter');
    key(document, 'Escape');
    expect(approve).not.toHaveBeenCalled();
    expect(minimize).not.toHaveBeenCalled();
  });
});
