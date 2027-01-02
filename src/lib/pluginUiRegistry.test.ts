import { describe, expect, it } from 'vitest';
import type { UiContribution, UiNode, UiRegistration } from './pluginUi';
import { buildUiRegistry, composeUi, isLayoutSlot, planUiChildren, sameUiRegistry, slotContext, uiId } from './pluginUiRegistry';
import slots from './pluginUiSlots.json';

function item(pluginId: string, overrides: Partial<UiContribution>, revision = 'r1'): UiRegistration {
  return {
    pluginId, pluginName: pluginId, revision,
    contribution: { id: 'show', slot: 'agent.tool.body', label: '展示', ...overrides },
  };
}
const slot = (id: string): UiNode => ({ kind: 'slot', id });
const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });

describe('本机插件界面目录', () => {
  it('布局、面板和设置分类均无原始上下文，只有对话位置支持当前会话', () => {
    const layouts = ['app.header', 'app.sidebar.body', 'app.workspace.body', 'agent.composer', 'agent.timeline'];
    const pages = ['app.panel.right', 'app.panel.bottom', 'settings.category'];
    expect(Object.keys(slots).filter(isLayoutSlot).sort()).toEqual([...layouts, 'app.navigation'].sort());
    for (const name of [...layouts, ...pages]) {
      const spec = slots[name as keyof typeof slots];
      expect(spec).toMatchObject({ since: '2.7', keyed: false, kind: isLayoutSlot(name) ? 'content' : 'entry' });
      if (name.startsWith('agent.')) expect(spec).toHaveProperty('targets', ['conversation']);
      else expect(spec).not.toHaveProperty('targets');
      expect(slotContext(name, { text: '正文', sessionId: 's1', token: '凭据' })).toEqual({});
    }
  });
  it('主导航从 2.17 起仅公开原生 content，不发布上下文或宿主目标', () => {
    expect(slots['app.navigation']).toEqual({
      label: '主导航', kind: 'content', keyed: false, layout: true, since: '2.17',
      parts: ['content'], partsSince: '2.17',
    });
    expect(slotContext('app.navigation', { role: 'user', model: 'demo', sessionId: 's1' })).toEqual({});
  });
  it('工作区及内嵌位置需要 2.6，不依赖宿主目标或公开任何来源数据', () => {
    const source = { model: 'demo', role: 'user', tool: 'task', extension: 'txt', size: 3, isDirectory: false };
    for (const name of ['app.workspace.tab', 'app.sidebar.inline', 'settings.inline', 'agent.empty'] as const) {
      expect(slots[name]).toMatchObject({ since: '2.6', keyed: false });
      expect(slots[name]).not.toHaveProperty('targets');
      expect(slotContext(name, source)).toEqual({});
    }
  });
  it('一个包只发布本平台入口，平台和类型不匹配的条目不接管，也不占用快捷键', () => {
    const base = item('provider', { mode: 'wrap' });
    const other = item('other', { mode: 'replace', key: 'local_bash' });
    const android = item('example', { id: 'android', key: 'bash', mode: 'replace', platforms: ['android'] });
    const windows = item('example', { id: 'windows', key: 'bash', mode: 'replace', platforms: ['windows'] });
    const snapshot = [base, other, android, windows];
    for (const [platform, expected] of [['android', android], ['windows', windows]] as const) {
      const registry = buildUiRegistry(snapshot, platform);
      const applicable = composeUi(registry.find('agent.tool.body', 'bash'));
      expect(applicable.replacement).toEqual(expected);
      expect(applicable.wraps).toEqual([base]);
      expect(composeUi(registry.find('agent.tool.body', 'other')).replacement).toBeUndefined();
      expect(registry.find('agent.tool.body')).toEqual([base]);
    }
  });

  it('替换、包裹均按显式顺序和分段标识裁定，和扫描顺序无关', () => {
    const winner = item('author', { order: 1, mode: 'replace' });
    const samePriority = item('author.two', { order: 1, mode: 'replace' });
    const later = item('author', { id: 'z', order: 1, mode: 'replace' });
    const first = item('a', { mode: 'replace' });
    const outer = item('b', { mode: 'wrap', order: -1 });
    const inner = item('a', { id: 'inner', mode: 'wrap' });
    const all = [inner, later, samePriority, first, outer, winner];
    const a = buildUiRegistry(all, 'windows');
    const b = buildUiRegistry([...all].reverse(), 'windows');
    expect(sameUiRegistry(a, b)).toBe(true);
    expect(composeUi(a.find('agent.tool.body'))).toEqual({ replacement: winner, wraps: [outer, inner], additions: [] });
    expect(composeUi(buildUiRegistry(all.slice(0, -1), 'windows').all).replacement).toEqual(later);
    expect(sameUiRegistry(a, buildUiRegistry([...all.slice(0, -1), { ...winner, revision: 'r2' }], 'windows'))).toBe(false);
  });

  it('不把未声明的上下文、原始正文、表单或父页面数据送给入口', () => {
    const input = {
      tool: 'bash', role: 'user', raw: '正文', selection: '草稿', path: '/home/test',
      extension: 'zip', isDirectory: false, size: 0, model: 'my-model', cardType: 'report', cardRef: 'week-3',
    };
    expect(slotContext('agent.card', input)).toEqual({ cardType: 'report', cardRef: 'week-3' });
    expect(slotContext('agent.tool.body', input)).toEqual({ tool: 'bash' });
    expect(slotContext('agent.model.label', input)).toEqual({ model: 'my-model' });
    expect(slotContext('files.menu', input)).toEqual({ extension: 'zip', isDirectory: false, size: 0 });
    expect(slotContext('agent.message.after', input)).toEqual({ role: 'user' });
    for (const name of ['plugin:test:tools', 'terminal.tab', 'app.command', 'agent.input.right']) {
      expect(slotContext(name, input)).toEqual({});
    }
  });

  it('嵌套层级按真实父节点展开，循环和菱形引用不能重复挂载或冒用另一个作者的子位置', () => {
    const node = stack(slot('left'), slot('right'));
    const root = item('work', { slot: 'app.workspace', view: node });
    const left = item('addon', { id: 'left', slot: 'plugin:work:left', inline: slot('tools') });
    const right = item('addon', { id: 'right', slot: 'plugin:work:right', inline: slot('tools') });
    const leaf = item('work', { id: 'leaf', slot: 'plugin:addon:tools', inline: slot('left') });
    const foreign = item('unrelated', { slot: 'plugin:other:tools' });
    const registry = buildUiRegistry([root, left, right, leaf, foreign], 'android');
    const plan = planUiChildren(registry, root, node, []);
    expect(plan.get(root)?.get('left')).toEqual([left]);
    expect(plan.get(root)?.get('right')).toEqual([right]);
    expect(plan.get(left)?.get('tools')).toEqual([leaf]);
    expect(plan.get(right)?.get('tools')).toEqual([]);
    expect(plan.get(leaf)?.get('left')).toEqual([]);
    expect(planUiChildren(registry, root, node, [left]).get(root)?.get('left')).toEqual([]);
    expect(uiId(root)).toBe('work:show');
  });
});
