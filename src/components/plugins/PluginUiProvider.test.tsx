// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiContribution, UiEntry, UiNode, UiRegistration } from '@/lib/pluginUi';
import { publishPluginList } from '@/lib/localPlugins';
import { PluginUiProvider } from './PluginUiProvider';
import { PluginSlot } from './PluginSlot';
import { usePluginEntries } from './pluginUiRuntime';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...await importOriginal<typeof import('@tauri-apps/api/core')>(), invoke,
}));

function registration(id: string, props: Partial<UiContribution>, pluginId = 'demo'): UiRegistration {
  return {
    pluginId, pluginName: pluginId, revision: pluginId + '-v1',
    contribution: { id, slot: 'agent.input.left', label: id, ...props },
  };
}
const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });
const field: UiNode = { kind: 'input', id: 'note', label: '备注' };
const submit: UiNode = { kind: 'button', label: '保存', action: 'save' };
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}
function find(text: string) {
  const btn = [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text);
  if (!btn) throw new Error('缺少按钮 ' + text);
  return btn;
}
async function click(label: string) {
  await act(async () => {
    find(label).click();
    await import('./DesktopPluginShell');
  });
}

let root: Root;
let data: UiRegistration[];
let target: HTMLDivElement;
let captured: UiEntry | undefined;
beforeEach(() => {
  data = [];
  captured = undefined;
  target = document.createElement('div');
  document.body.appendChild(target);
  root = createRoot(target);
  invoke.mockReset().mockImplementation(async (cmd) => {
    if (cmd === 'plugin_ui_list') return data;
    if (cmd === 'plugin_ui_run') return { output: '已保存' };
    if (cmd === 'plugin_cancel') return true;
    throw new Error('出现额外 IPC ' + cmd);
  });
});
afterEach(() => {
  act(() => root.unmount());
  target.remove();
  vi.restoreAllMocks();
});

async function render(children: ReactNode = <PluginSlot name="agent.input.left" />) {
  await act(async () => root.render(<PluginUiProvider mobile={false}>{children}</PluginUiProvider>));
}
async function update(entries: UiRegistration[]) {
  data = entries;
  await act(async () => publishPluginList([]));
}

function Capture({ size }: { size: number }) {
  [captured] = usePluginEntries('files.menu', 'zip', { size, extension: 'zip', path: '不应传递的路径' });
  return captured ? <button type="button" onClick={captured.open}>当前文件</button> : null;
}
function edit(input: HTMLInputElement, text: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, text);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('界面插件管理器的真实入口', () => {
  it('安装和启动只拉取授权入口，迟到的刷新不会让停用的项再出现', async () => {
    const first = deferred<UiRegistration[]>();
    invoke.mockReturnValueOnce(first.promise);
    await render();
    expect(invoke.mock.calls).toEqual([['plugin_ui_list']]);
    await update([]);
    await act(async () => first.resolve([registration('失效入口', { view: field })]));
    expect(target.childElementCount).toBe(0);
    await update([registration('新入口', { view: field })]);
    expect(find('新入口')).toBeTruthy();
    expect(invoke.mock.calls.map(([cmd]) => cmd)).toEqual(Array(3).fill('plugin_ui_list'));
  });

  it('切包或停用时撤销在途请求，换包后不继承草稿和旧结果', async () => {
    const old = registration('edit', { inline: stack(field, submit, { kind: 'output' }) });
    data = [old];
    await render();
    edit(target.querySelector('input')!, '旧修订的草稿');
    const pending = deferred<{output: string}>();
    invoke.mockReturnValueOnce(pending.promise);
    await click('保存');
    const call = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_ui_run')![1];
    expect(call).toEqual({
      id: 'demo', contributionId: 'edit', action: 'save', revision: 'demo-v1',
      input: JSON.stringify({ context: {}, values: { note: '旧修订的草稿' } }), requestId: expect.any(String),
    });
    await update([{ ...old, revision: 'demo-v2' }]);
    expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: call.requestId });
    await act(async () => pending.resolve({ output: '过期回复' }));
    expect(target.querySelector('input')?.value).toBe('');
    expect(target.textContent).not.toContain('过期回复');
    await click('保存');
    expect(target.textContent).toContain('已保存');
    await update([]);
    expect(target.childElementCount).toBe(0);
  });

  it('插件向另一个插件开放子位置，子插件拿不到父表单、上下文和源文本', async () => {
    const parent = registration('details', {
      slot: 'agent.tool.body', mode: 'wrap', key: 'status',
      inline: stack(field, { kind: 'source', path: '/meta~1data/status' }, { kind: 'slot', id: 'more' }, { kind: 'content' }),
    });
    const child = registration('button', {
      slot: 'plugin:demo:more', inline: stack(submit, { kind: 'slot', id: 'again' }),
    }, 'other');
    const cycle = registration('nested', {
      slot: 'plugin:other:again', inline: stack({ kind: 'badge', text: '第二层' }, { kind: 'slot', id: 'more' }),
    });
    data = [parent, child, cycle];
    await render(<PluginSlot name="agent.tool.body" slotKey="status" context={{ tool: 'status' }}
      sourceText='{"meta/data":{"status":"主机正常"},"private":"不传递"}'><b>原展示</b></PluginSlot>);
    expect(target.textContent).toContain('主机正常');
    expect(target.textContent).toContain('第二层');
    expect(target.querySelectorAll('button')).toHaveLength(1);
    edit(target.querySelector('input')!, '父级内容');
    await click('保存');
    expect(invoke).toHaveBeenCalledWith('plugin_ui_run', expect.objectContaining({
      id: 'other', action: 'save', contributionId: 'button', revision: 'other-v1',
      input: '{"context":{},"values":{}}',
    }));
    await update([child, cycle]);
    expect(target.innerHTML).toBe('<b>原展示</b>');
  });

  it('侧栏换选文件后更新公开上下文，撤权后旧菜单不能重新打开', async () => {
    data = [registration('preview', {
      slot: 'files.menu', presentation: 'panel',
      view: stack({ kind: 'text', text: '{{context.size}} 字节' }, field, submit),
    })];
    await render(<Capture size={11} />);
    const stale = captured!;
    await click('当前文件');
    expect(document.body.textContent).toContain('11 字节');
    edit(document.querySelector('input')!, '文件 A');
    await render(<Capture size={22} />);
    await click('当前文件');
    expect(document.body.textContent).toContain('22 字节');
    expect(document.body.textContent).not.toContain('11 字节');
    expect(document.querySelector('input')?.value).toBe('');
    await click('保存');
    const call = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_ui_run')![1];
    expect(JSON.parse(call.input).context).toEqual({ size: 22, extension: 'zip' });
    await update([]);
    act(() => stale.open());
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
  });

  it('重新激活悬浮插件时，另一个非模态页面仍保留输入', async () => {
    data = [
      registration('浮窗', { presentation: 'float', view: { kind: 'text', text: '浮窗正文' } }),
      registration('面板', { presentation: 'panel', view: field }),
    ];
    await render();
    await click('浮窗');
    await click('面板');
    edit(document.querySelector('input')!, '未交付的草稿');
    await click('浮窗');
    expect(document.querySelectorAll('[data-plugin-ui-shell]')).toHaveLength(2);
    expect(document.querySelector('input')?.value).toBe('未交付的草稿');
  });

  it('子页面已打开时撤销父插件授权，连同子窗口一起收回', async () => {
    const page = registration('工作台', { view: { kind: 'slot', id: 'tools' } });
    const child = registration('计算', { slot: 'plugin:demo:tools', view: field }, 'child');
    data = [page, child];
    await render();
    await click('工作台');
    await click('计算');
    expect(document.querySelectorAll('[data-plugin-ui-shell]')).toHaveLength(2);
    await update([child]);
    expect(document.querySelectorAll('[data-plugin-ui-shell]')).toHaveLength(0);
  });

  it('不匹配的 JSON Pointer 回退到实际原文，不把任意原文发给执行环境', async () => {
    data = [registration('card', {
      slot: 'agent.message.body', mode: 'replace', inline: { kind: 'source', path: '/constructor' },
    })];
    await render(<PluginSlot name="agent.message.body" sourceText='{"text":"user"}'>可核对的原文</PluginSlot>);
    expect(target.textContent).toContain('可核对的原文');
    expect(invoke).toHaveBeenCalledTimes(1);
  });
});
