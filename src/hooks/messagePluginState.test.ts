import { expect, it } from 'vitest';
import { createMessagePluginCache } from './messagePluginState';
import type { MessageViewCache } from './messageViewState';

const plugin = 'owner:tool:rev1';
const child = 'child:summary:rev2';
const nested = plugin + '/' + child;

it('插件表单和结果按最近编辑顺序整组淘汰，不动宿主的原生展开状态', () => {
  const cache: MessageViewCache = new Map([['m1', new Map([['tool-expanded', true]])]]);
  const views = createMessagePluginCache(cache);
  for (let i = 0; i < 64; i++) views.write('m' + i, plugin, 'values', { text: '写入' + i });
  views.write('m0', plugin, 'output', { output: '最新结果', resultVersion: 1 });
  views.write('m64', plugin, 'values', { text: '又一行' });
  expect(views.read('m1', plugin)).toBeUndefined();
  expect(cache.get('m1')?.get('tool-expanded')).toBe(true);
  expect(views.read('m0', plugin)).toEqual({
    values: { text: '写入0' }, output: { output: '最新结果', resultVersion: 1 },
  });
});

it('超过字符预算时不恢复半截输入、过期标记或孤立的结果', () => {
  const views = createMessagePluginCache(new Map());
  views.write('m1', plugin, 'values', { text: 'a'.repeat(900_000) });
  views.write('m1', plugin, 'output', { output: 'b'.repeat(900_000), resultVersion: 1 });
  views.write('m1', plugin, 'stale', 1);
  expect(views.read('m1', plugin)?.stale).toBe(1);
  views.write('m2', plugin, 'values', { text: 'c'.repeat(400_000) });
  expect(views.read('m1', plugin)).toBeUndefined();
  views.write('m2', plugin, 'values', { text: 'd'.repeat(3_000_000) });
  expect(views.read('m2', plugin)).toBeUndefined();
});

it('同消息的子插件隔离，父入口换修订会清除嵌套表单并丢弃迟到写入', () => {
  const cache: MessageViewCache = new Map();
  const views = createMessagePluginCache(cache);
  views.prune(new Map([[plugin, true], [child, true]]));
  views.write('m1', nested, 'values', { text: '父位置' });
  views.write('m1', child, 'values', { text: '独立位置' });
  expect(views.read('m1', nested)?.values).toEqual({ text: '父位置' });
  const next = new Map([['owner:tool:rev2', true], [child, true]]);
  views.prune(next);
  views.write('m1', nested, 'output', { output: '旧结果', resultVersion: 1 });
  expect(views.read('m1', nested)).toBeUndefined();
  expect(views.read('m1', child)?.values).toEqual({ text: '独立位置' });
  cache.delete('m1');
  views.prune(next);
  expect(views.read('m1', child)).toBeUndefined();
});
