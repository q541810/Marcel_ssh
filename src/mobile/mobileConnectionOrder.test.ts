// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';
import { applyConnectionOrder, type LinuxEnvironment } from '@/lib/tauri';
import type { SavedConnection } from '@/lib/types';
import { useConnectionStore } from '@/stores/connectionStore';
import {
  mobileConnectionGroups,
  pruneLinuxPositions,
  readLinuxPositions,
  renameMobileGroup,
  reorderMobileGroup,
  setLinuxGroup,
  useLinuxPositions,
} from './mobileConnectionOrder';

vi.mock('@/lib/tauri', () => ({ applyConnectionOrder: vi.fn() }));

function ssh(id: string, group?: string): SavedConnection {
  return { id, group, name: id, host: 'test', port: 22, username: 'user', authMethod: 'Password' };
}
const envs: LinuxEnvironment[] = [
  { id: 'x', name: 'Debian', phase: 'stopped' },
  { id: 'y', name: 'Debian', phase: 'running' },
];
function groups(environments = envs) {
  return mobileConnectionGroups(
    useConnectionStore.getState().connections,
    environments,
    readLinuxPositions(),
  );
}
function layout() {
  return groups().map((g) => [g.name, ...g.items.map((item) => item.id)]);
}

beforeEach(() => {
  localStorage.clear();
  useLinuxPositions.setState([], true);
  useConnectionStore.setState({
    connections: [ssh('a', '开发'), ssh('b'), ssh('c', '开发')],
    error: null,
  });
  vi.mocked(applyConnectionOrder).mockReset().mockResolvedValue(undefined);
});

it('本机环境跟随普通分组，初始排在未分组的服务器后面，不按显示名识别', () => {
  expect(layout()).toEqual([
    ['开发', 'a', 'c'],
    ['未分组', 'b', 'linux:x', 'linux:y'],
  ]);
  setLinuxGroup('y', '  开发  ');
  expect(layout()).toEqual([
    ['开发', 'a', 'c', 'linux:y'],
    ['未分组', 'b', 'linux:x'],
  ]);
  expect(groups([{ ...envs[1], name: '改名' }])[0].items[2].env?.name).toBe('改名');
  expect(applyConnectionOrder).not.toHaveBeenCalled();
});

it('连续两张本机卡片插到同一服务器前，重读布局后顺序不变，不触发 SSH 同步', async () => {
  setLinuxGroup('x', '开发');
  setLinuxGroup('y', '开发');
  await reorderMobileGroup(groups()[0], ['a', 'linux:y', 'linux:x', 'c']);
  expect(layout()[0]).toEqual(['开发', 'a', 'linux:y', 'linux:x', 'c']);
  expect(applyConnectionOrder).not.toHaveBeenCalled();
  useConnectionStore.setState({ connections: [ssh('a', '开发'), ssh('c', '其他')] });
  expect(layout()).toEqual([
    ['开发', 'a', 'linux:y', 'linux:x'],
    ['其他', 'c'],
  ]);
});

it('混排时只写入 SSH 的变动，保持其他组原有的数组位置', async () => {
  setLinuxGroup('x', '开发');
  await reorderMobileGroup(groups()[0], ['c', 'linux:x', 'a']);
  expect(layout()[0]).toEqual(['开发', 'c', 'linux:x', 'a']);
  expect(applyConnectionOrder).toHaveBeenCalledWith([
    { id: 'c', group: '开发' },
    { id: 'b', group: null },
    { id: 'a', group: '开发' },
  ]);
  await renameMobileGroup(groups()[0], '生产');
  expect(layout()[0]).toEqual(['生产', 'c', 'linux:x', 'a']);
  expect(applyConnectionOrder).toHaveBeenLastCalledWith([
    { id: 'c', group: '生产' },
    { id: 'b', group: null },
    { id: 'a', group: '生产' },
  ]);
});

it('仅含本机环境的分组可独立重命名、排序、移回未分组', async () => {
  setLinuxGroup('x', '工作');
  setLinuxGroup('y', '工作');
  await renameMobileGroup(groups()[2], '实验');
  await reorderMobileGroup(groups()[2], ['linux:y', 'linux:x']);
  expect(layout()[2]).toEqual(['实验', 'linux:y', 'linux:x']);
  await renameMobileGroup(groups()[2], ' ');
  expect(layout()[1]).toEqual(['未分组', 'b', 'linux:y', 'linux:x']);
  expect(applyConnectionOrder).not.toHaveBeenCalled();
});

it('混合组改名和重排失败时同时还原服务器与本机位置', async () => {
  setLinuxGroup('x', '开发');
  const original = layout();
  vi.mocked(applyConnectionOrder).mockRejectedValue({ kind: 'Config', message: '写入失败' });
  await renameMobileGroup(groups()[0], '新名称');
  expect(layout()).toEqual(original);
  await reorderMobileGroup(groups()[0], ['linux:x', 'c', 'a']);
  expect(layout()).toEqual(original);
  expect(useConnectionStore.getState().error).toBe('写入失败');
});

it('临时失联不出现占位卡片，删除后同名新环境不继承原布局', () => {
  setLinuxGroup('x', '开发');
  expect(groups([])[0].items.map((row) => row.id)).toEqual(['a', 'c']);
  expect(layout()[0]).toContain('linux:x');
  pruneLinuxPositions([envs[1]]);
  expect(readLinuxPositions()).toEqual([]);
  expect(groups([envs[1]])[1].items.map((row) => row.id)).toEqual(['b', 'linux:y']);
});
