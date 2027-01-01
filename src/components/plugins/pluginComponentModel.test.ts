import { describe, expect, it, vi } from 'vitest';
import { uiStoreKeys, type UiComponentNode, type UiNode, type UiRegistration } from '@/lib/pluginUi';
import { buildUiRegistry, hasPage, ownPluginPage, resolveComponent, sameUiRegistry } from '@/lib/pluginUiRegistry';
import { acceptsComponentValue } from './pluginComponentSchema';
import { componentInputs, componentPayload, receiveComponentEvent } from './pluginComponentValues';
import { planComponents, type ComponentPlan } from './pluginComponentPlan';
import { inspectView } from './pluginViewModel';

const registration = (pluginId: string, id: string, view: UiNode, page = false): UiRegistration => ({
  pluginId, pluginName: pluginId, revision: 'r1',
  contribution: { id, label: id, view, slot: page ? 'app.workspace' : 'ui.component', version: page ? undefined : '1.2.0' },
});
const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });
const text = (text: string): UiNode => ({ kind: 'text', text });
const reference = (id: string, version?: string): UiComponentNode => ({ kind: 'component', id, version });
const own = registration('app', 'clock', text('本地'));
const remote = registration('library', 'clock', text('远程'));
const link = { id: 'clock', pluginId: 'library', revision: 'r1', selection: 's1', required: false };
const root = { ...registration('app', 'page', reference('clock', '^1'), true), components: [link] };
const registry = (...entries: UiRegistration[]) => buildUiRegistry(entries, 'windows');

describe('组件目录', () => {
  it('不能按普通位置、页面或快捷入口打开。只有带版本的引用使用同一修订下已确认的外部选择', () => {
    const all = registry(own, remote, root);
    expect(all.all).toEqual([root]);
    expect(all.find('ui.component')).toEqual([]);
    expect(hasPage(own)).toBe(false);
    expect(ownPluginPage(all, root, own.contribution.id)).toBeUndefined();
    expect(resolveComponent(all, root, reference('clock'))?.definition).toBe(own);
    expect(resolveComponent(all, root, reference('clock', '^1'))).toEqual({ definition: remote, selection: 's1' });
    expect(sameUiRegistry(all, registry(remote, root, own))).toBe(true);
    expect(sameUiRegistry(all, registry(root, own))).toBe(false);
    expect(sameUiRegistry(all, registry(own, remote, { ...root, components: [{ ...link, selection: 's2' }] }))).toBe(false);
    expect(sameUiRegistry(all, registry(own, root, { ...remote, components: [link] }))).toBe(false);
    expect(resolveComponent(all, { ...root, revision: 'old' }, reference('clock', '^1'))).toBeUndefined();
    for (const connections of [[], [{ ...link, revision: 'old' }], [{ ...link, pluginId: 'app' }], [{ ...link, selection: '' }]]) {
      const next = registry(own, remote, { ...root, components: connections });
      expect(resolveComponent(next, root, reference('clock', '^1'))).toBeUndefined();
    }
    const unsupported = { ...remote, contribution: { ...remote.contribution, platforms: ['android'] } };
    expect(resolveComponent(registry(own, unsupported, root), root, reference('clock', '^1'))).toBeUndefined();
  });

  it('环只在当前路径截断，菱形可重复使用同一组件，指数放大受整棵树预算约束', () => {
    const first = reference('clock');
    const second = reference('clock');
    const cycle = registration('app', 'clock', reference('clock'));
    const ownPlan = planComponents(registry(cycle, root), root, stack(first, second));
    expect(ownPlan.size).toBe(2);
    expect(ownPlan.get(first)?.children.size).toBe(0);
    const chain = Array.from({ length: 48 }, (_, i) => registration('app', 'c' + i,
      stack(reference('c' + (i + 1)), reference('c' + (i + 1)))));
    const sibling = reference('clock');
    const plan = planComponents(registry(...chain, root, own), root, stack(reference('c0'), sibling));
    expect(plan.has(sibling)).toBe(true);
    function size(map: ReadonlyMap<UiComponentNode, ComponentPlan>): number {
      return [...map.values()].reduce((total, entry) => total + 1 + size(entry.children), 0);
    }
    expect(size(plan)).toBeLessThanOrEqual(4096);
    expect(size(plan)).toBeGreaterThan(chain.length);
  });

  it('只登记引用处明确声明的状态键，包括局部替换，不从参数中的同名对象登记', () => {
    const view: UiComponentNode = { ...reference('clock'), store: 'top', slots: { header: { ...reference('clock'), store: 'header' } },
      fallback: { ...reference('clock'), store: 'bottom' }, props: { nested: { ...reference('clock'), store: 'private' } } };
    expect(uiStoreKeys({ ...root.contribution, view })).toEqual(['top', 'header', 'bottom']);
  });
});

describe('组件模板与事件规则', () => {
  it('独立引用保留类型和特殊字段名，拼接只替换一次，不读取宿主结果、共享字段或回填目标', () => {
    const inspect = inspectView(stack(
      { kind: 'host', operation: 'draft.read', label: '读取', field: 'host' },
      { kind: 'input', label: '正文', id: 'host' },
      { kind: 'list', label: '结果', field: 'result' },
      { kind: 'input', label: '结果', id: 'result' },
      { kind: 'input', label: '共享', id: 'shared', shared: 'shared' },
      { kind: 'toggle', label: '详情', id: 'show.more' },
      { kind: 'input', label: '文字', id: 'constructor' },
    ));
    const input = componentInputs(inspect, { host: '正文', result: '操作结果', shared: '共享',
      'show.more': true, constructor: '{{values.host}}' }, { items: [{ done: false }], empty: null, count: 5 });
    expect(componentPayload({ nested: ['{{props.items}}', '{{props.items.0.done}}', '{{props.empty}}', '{{props.count}}'],
      toggle: '{{values.show.more}}', text: '结果 {{values.constructor}} / {{props.count}}' }, input)).toEqual({
      nested: [[{ done: false }], false, null, 5], toggle: true, text: '结果 {{values.host}} / 5',
    });
    for (const field of ['host', 'shared', 'result', 'toString', '__proto__']) {
      expect(componentPayload({ field: `{{values.${field}}}` }, input)).toBeUndefined();
    }
    expect(componentPayload({ field: '{{props.large}}'.repeat(1000) }, { values: {}, props: { large: 'x'.repeat(8000) } })).toBeUndefined();
  });

  it('同后端一样按 Unicode 码点计数，校验布尔子规则、嵌套、上下限、额外属性、联合类型及组合条件', () => {
    const schema = { type: 'object', minProperties: 2, maxProperties: 3, required: ['ok', 'data'],
      properties: {
        ok: { type: 'boolean', const: true },
        data: { type: 'array', items: { oneOf: [
          { type: 'integer', minimum: 1, exclusiveMaximum: 4 },
          { type: ['null', 'string'], minLength: 1, maxLength: 1 },
        ] }, minItems: 1, maxItems: 4 },
        extra: { anyOf: [{ type: 'number', maximum: 1, exclusiveMinimum: 0 }, { enum: [{ x: 'a', y: [1] }] }] },
      }, allOf: [true, { not: { properties: { data: { const: [2] } } } }], additionalProperties: false };
    const valid = { ok: true, data: ['🌏', null, 1, 3] };
    expect(acceptsComponentValue(schema, valid)).toBe(true);
    for (const extra of [1, 0.1, { y: [1], x: 'a' }]) expect(acceptsComponentValue(schema, { ...valid, extra })).toBe(true);
    for (const data of [[], [''], ['中文'], [false], [2], [0], [4], [1.5], [null, 1, 3, 3, '好']]) {
      expect(acceptsComponentValue(schema, { ...valid, data })).toBe(false);
    }
    for (const value of [null, [], 'text', { data: [1] }, { ...valid, ok: false }, { ...valid, bad: 1 },
      { ...valid, extra: 0 }, { ...valid, extra: 2 }, { ...valid, extra: { x: 'b', y: [1] } }]) {
      expect(acceptsComponentValue(schema, value)).toBe(false);
    }
    expect(acceptsComponentValue({ type: 'object', oneOf: [true, true] }, {})).toBe(false);
    expect(acceptsComponentValue({ type: 'object', additionalProperties: { type: 'null' } }, { a: 3 })).toBe(false);
    expect(acceptsComponentValue({ type: 'object', required: ['constructor'] }, {})).toBe(false);
    expect(acceptsComponentValue(undefined, { nested: [NaN] })).toBe(false);
  });

  it('发事件只能通过声明的 JSON Pointer 回填当前表单的可编辑字段，不能触发下一次事件', () => {
    const fields = inspectView(stack(
      { kind: 'input', id: 'query', label: '查询' },
      { kind: 'input', id: 'choice', shared: 'shared', label: '共享' },
      { kind: 'toggle', id: 'enabled', label: '启用' },
      { kind: 'select', id: 'mode', label: '选取', options: ['离线', '实时'] },
    )).fields;
    const events = { change: { type: 'object', required: ['value'], additionalProperties: false, properties: { value: true } } };
    const node = (field: string, path?: string) => ({ ...reference('clock'), on: { change: { field, path } } });
    const update = vi.fn();
    function emit(field: string, value: unknown, path?: string, event = 'change', extra = {}) {
      return receiveComponentEvent({ ...own.contribution, events }, node(field, path), event, { value, ...extra }, fields, update);
    }
    expect(emit('query', { 'a/b': [{ '~': '主机' }] }, '/value/a~1b/0/~0')).toBe(true);
    expect(emit('enabled', true)).toBe(true);
    expect(emit('mode', '实时')).toBe(true);
    expect(emit('mode', '无效')).toBe(false);
    expect(emit('enabled', 'true')).toBe(false);
    expect(emit('query', 'x', '/constructor')).toBe(false);
    expect(emit('query', 'x', undefined, 'toString')).toBe(false);
    expect(emit('missing', 'x')).toBe(false);
    expect(emit('choice', 'x')).toBe(false);
    expect(emit('query', 'x', undefined, 'change', { extra: true })).toBe(false);
    expect(update.mock.calls).toEqual([['query', '主机'], ['enabled', true], ['mode', '实时']]);
  });
});
