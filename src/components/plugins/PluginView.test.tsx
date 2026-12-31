// @vitest-environment jsdom
import { act, type ComponentProps } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import Select from '@/components/ui/Select';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import type { UiNode } from '@/lib/pluginUi';
import { PluginView } from './PluginView';
import { actionInput, readResultPath, viewTemplate } from './pluginViewModel';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const run = vi.fn();
const open = vi.fn();
const scope = { role: 'assistant', size: 0, isDirectory: false };
const form: UiNode = {
  kind: 'stack',
  children: [
    { kind: 'title', text: '{{context.role}} · {{context.size}}' },
    { kind: 'text', text: '当前 {{values.name.first}} {{values.details}}' },
    { kind: 'input', id: 'name.first', label: '署名', placeholder: '来自 {{context.role}}' },
    { kind: 'input', id: 'body', label: '正文', initial: '原文', multiline: true },
    { kind: 'select', id: 'section', label: '分组', options: ['学习', '工作'] },
    { kind: 'toggle', id: 'details', label: '详情' },
    { kind: 'row', children: [
      { kind: 'button', label: '保存', action: 'save' },
      { kind: 'open', label: '打开页面' },
    ] },
    { kind: 'progress', label: '已用', value: '{{result.data.0.percent}}' },
    { kind: 'output' },
  ],
};
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.clearAllMocks();
  resetBackHandlers();
});

function view(props: Partial<ComponentProps<typeof PluginView>> = {}) {
  return (
    <PluginView
      node={form} context={scope} output="" busy={false}
      run={run} open={open} renderSlot={() => null} {...props}
    />
  );
}

function render(props: Partial<ComponentProps<typeof PluginView>> = {}) {
  act(() => root.render(view(props)));
}

function button(label: string) {
  const target = Array.from(host.querySelectorAll('button')).find(
    (node) => node.textContent === label || node.getAttribute('aria-label') === label,
  );
  expect(target, label).toBeDefined();
  return target!;
}

function click(label: string) {
  act(() => button(label).click());
}

function type(selector: string, value: string) {
  const field = host.querySelector<HTMLInputElement | HTMLTextAreaElement>(selector)!;
  const prototype = field instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
  const set = Object.getOwnPropertyDescriptor(prototype, 'value')!.set!;
  act(() => {
    set.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('声明式插件界面', () => {
  const layouts = [[false, false], [false, true], [true, false], [true, true]];
  it.each(layouts)('用户点按提交表单，忙碌时保留草稿并禁用操作（手机 %s，紧凑 %s）', (mobile, compact) => {
    const Picker = mobile ? MobileSelect : Select;
    render({ Picker, compact });
    expect(host.textContent).toContain('assistant · 0');
    const field = host.querySelector('input')!.closest('label')!;
    const picker = host.querySelector('[data-plugin-ui-picker]')!;
    expect(field.classList.contains('flex-col')).toBe(!compact);
    expect(picker.classList.contains('flex-col')).toBe(!compact);
    expect(host.querySelector('textarea')!.closest('label')!.classList.contains('flex-col')).toBe(true);
    expect(host.querySelector('progress')!.hasAttribute('value')).toBe(false);
    expect(host.querySelector('input')!.placeholder).toBe('来自 assistant');
    expect(host.querySelector('textarea')!.value).toBe('原文');
    expect(host.querySelector('[role=switch]')!.getAttribute('aria-checked')).toBe('false');
    const name = '<img src=x>{{output}}';
    const body = '一行\n第二行 🌐';
    type('input', name);
    type('textarea', body);
    click('详情');
    const scroll = Element.prototype.scrollIntoView;
    try {
      Element.prototype.scrollIntoView = vi.fn();
      click(mobile ? '分组（当前学习）' : '分组');
      act(() => {
        if (mobile) document.querySelectorAll<HTMLButtonElement>('[role=radio]')[1].click();
        else document.querySelectorAll('[role=option]')[1].dispatchEvent(new Event('pointerdown', { bubbles: true }));
      });
    } finally {
      Element.prototype.scrollIntoView = scroll;
    }
    expect(host.textContent).toContain('当前 ' + name + ' true');
    expect(host.querySelector('img')).toBeNull();
    click('打开页面');
    expect(open).toHaveBeenCalledOnce();
    expect(run).not.toHaveBeenCalled();
    click('保存');
    expect(run.mock.calls).toEqual([['save', JSON.stringify({
      context: scope, values: { 'name.first': name, body, section: '工作', details: true },
    })]]);
    render({ Picker, compact, busy: true });
    expect([...host.querySelectorAll('input,textarea,button')].every((field) => field.matches(':disabled'))).toBe(true);
    click('保存');
    expect(run).toHaveBeenCalledOnce();
    const output = '{"data":[{"percent":90}],"note":"<script>alert(0)</script>"}';
    render({ Picker, compact, output });
    expect(host.querySelector('input')!.value).toBe(name);
    expect(host.querySelector('textarea')!.value).toBe(body);
    expect(host.querySelector('progress')!.value).toBe(90);
    expect(host.querySelector('[role=status]')!.textContent).toBe(output);
    expect(host.querySelector('script')).toBeNull();
  });

  it('模型名称包裹在宿主按钮内部，保持行内内容和原交互', () => {
    const choose = vi.fn();
    const node: UiNode = {
      kind: 'stack',
      children: [
        { kind: 'badge', text: '免费' },
        { kind: 'content' },
        { kind: 'title', text: '余额' },
        { kind: 'code', text: '{{context.size}}' },
      ],
    };
    act(() => root.render(
      <button onClick={choose}>{view({ node, compact: true, singleLine: true, content: '当前模型' })}</button>,
    ));
    expect(host.querySelectorAll('button')).toHaveLength(1);
    expect(host.querySelector('div,h3,pre,.flex-col')).toBeNull();
    expect(host.querySelector('.flex-1.truncate')?.textContent).toBe('当前模型');
    expect(host.textContent).toBe('免费当前模型余额0');
    act(() => host.querySelector('code')!.click());
    expect(choose).toHaveBeenCalledOnce();
  });

  it('包裹多层后保持原内容可见，宿主内容与子入口字段都不能成为父操作参数', () => {
    const child = vi.fn();
    const childNode: UiNode = {
      kind: 'row',
      children: [
        { kind: 'input', label: '子表单', id: 'name', initial: '子字段' },
        { kind: 'button', label: '子操作', action: 'submit' },
      ],
    };
    const source: UiNode = { kind: 'source', path: '/title', format: 'text' };
    const node: UiNode = {
      kind: 'stack',
      children: [
        { kind: 'row', children: [{ kind: 'content' }] },
        source,
        { kind: 'input', id: 'name', label: '父表单', initial: '父字段' },
        { kind: 'slot', id: 'footer' },
        { kind: 'button', label: '父操作', action: 'send' },
      ],
    };
    const renderSource = vi.fn(() => '宿主来源');
    const renderSlot = vi.fn(() => view({ node: childNode, run: child, context: {} }));
    render({ node, renderSource, renderSlot, content: <canvas className="flex-1" /> });
    expect(renderSource).toHaveBeenCalledWith(source);
    expect(renderSlot).toHaveBeenCalledWith('footer');
    expect(host.textContent).toContain('宿主来源');
    const row = host.querySelector('canvas')!.parentElement!;
    for (const wrapper of [row, row.parentElement!]) {
      expect(wrapper.classList.contains('flex-1')).toBe(true);
      expect(wrapper.classList.contains('min-h-0')).toBe(true);
    }
    click('父操作');
    click('子操作');
    expect(run.mock.calls).toEqual([['send', JSON.stringify({ context: scope, values: { name: '父字段' } })]]);
    expect(child.mock.calls).toEqual([['submit', JSON.stringify({ context: {}, values: { name: '子字段' } })]]);
  });

  it('插值按自有属性读取，按路径读取返回 JSON，文本与空输入保持原文', () => {
    const node: UiNode = {
      kind: 'row',
      children: [
        { kind: 'input', id: 'constructor', initial: '{{output}}', label: '名称' },
        { kind: 'button', label: '查值', action: 'read', input: '{{values.constructor}} {{result.nested.0.ok}} {{context.isDirectory}} {{values.__proto__}}' },
        { kind: 'button', label: '清空', action: 'clear', input: '' },
        { kind: 'button', label: '重用', action: 'reuse', input: '{{result}}' },
      ],
    };
    render({ node, output: '{"nested":[{"ok":true}]}' });
    click('查值');
    click('清空');
    render({ node, output: '非 JSON {{values.constructor}}' });
    click('重用');
    expect(run.mock.calls).toEqual([
      ['read', '{{output}} true false '], ['clear', ''], ['reuse', '非 JSON {{values.constructor}}'],
    ]);
    const getter = vi.fn(() => '禁止调用');
    const fields = Object.defineProperty(Object.create({ inherited: 10 }), 'number', { get: getter });
    expect(readResultPath(fields, 'number')).toBeUndefined();
    expect(readResultPath(fields, 'inherited')).toBeUndefined();
    expect(readResultPath(fields, 'constructor.constructor')).toBeUndefined();
    expect(getter).not.toHaveBeenCalled();
  });

  it('改动输入后保留可链用的旧结果，取消不清提示，下次成功即使结果相同也清提示', () => {
    const node: UiNode = {
      kind: 'stack',
      children: [
        { kind: 'input', id: 'name', label: '编号' },
        { kind: 'button', label: '计算', action: 'calc', input: '{{values.name}} · {{result.total}}' },
        { kind: 'text', text: '合计 {{result.total}}' },
      ],
    };
    const completed = { node, output: '{"total":5}', resultVersion: 1 };
    render(completed);
    expect(host.textContent).not.toContain('上次结果');
    type('input', '新版');
    expect(host.textContent).toContain('上次结果');
    click('计算');
    expect(run.mock.calls).toEqual([['calc', '新版 · 5']]);
    render({ ...completed, busy: true });
    render(completed);
    expect(host.textContent).toContain('上次结果');
    expect(host.textContent).toContain('合计 5');
    click('计算');
    render({ ...completed, resultVersion: 2 });
    expect(host.textContent).not.toContain('上次结果');
    expect(host.querySelector('input')!.value).toBe('新版');
  });

  it('过大的展开内容不会截断后发送，可编辑草稿再重试', () => {
    const node: UiNode = {
      kind: 'stack',
      children: [
        { kind: 'input', id: 'x', label: '测试' },
        { kind: 'button', label: '提交', action: 'run', input: '{{values.x}}'.repeat(512) },
      ],
    };
    render({ node });
    const large = '插值'.repeat(400);
    type('input', large);
    click('提交');
    expect(run).not.toHaveBeenCalled();
    expect(host.querySelector('input')!.value).toBe(large);
    expect(host.querySelector('[role=alert]')!.textContent).toContain('输入过长');
    type('input', '短');
    expect(host.querySelector('[role=alert]')).toBeNull();
    click('提交');
    expect(run.mock.calls).toEqual([['run', '短'.repeat(512)]]);
    const data = { values: {}, context: {}, output: 'A'.repeat(1024 * 1024), result: '' };
    expect(actionInput('{{output}}{{output}}', data)).toBeNull();
    expect(() => viewTemplate(data)('{{output}}'.repeat(1000))).toThrow('文本过长');
  });
});
