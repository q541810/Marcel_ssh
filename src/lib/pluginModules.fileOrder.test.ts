// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { requestFileOrder } from './pluginModules';

const name = { field: 'name', descending: false };
const keys = [{ field: 'directory', descending: true }, name];

afterEach(() => { vi.unstubAllGlobals(); });

describe('marcel.files.order 边界', () => {
  it('无宿主保留原实现，宿主允许对空目录返回四个不同的键', async () => {
    const { signal } = new AbortController();
    await expect(requestFileOrder(false, 0, signal)).resolves.toEqual(keys);
    const rules = [...keys, { field: 'size', descending: false }, { field: 'modified', descending: true }];
    const invoke = vi.fn().mockResolvedValue({ keys: rules });
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    await expect(requestFileOrder(true, 0, signal)).resolves.toEqual(rules);
    expect(invoke).toHaveBeenCalledWith('plugin_module_call', {
      id: 'marcel.files.order', arguments: { count: 0, showHidden: true }, requestId: expect.any(String),
    }, undefined);
  });

  it.each([
    { result: null }, { result: keys }, { result: { keys: [] } }, { result: { keys, extra: true } },
    { result: { keys: [{ ...name, unknown: true }] } }, { result: { keys: [name, name] } },
    { result: { keys: [{ ...name, field: 'path' }] } }, { result: { keys: [{ field: 'name' }] } },
    { result: { keys: [{ ...name, descending: 0 }] } }, { result: { keys: [null] } },
    { result: { keys: Array(5).fill(name) } }, { result: { keys: 'name' } },
  ])('拒绝非法规则 $result，不改用内置', async ({ result }) => {
    const invoke = vi.fn().mockResolvedValue(result);
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    await expect(requestFileOrder(false, 3, new AbortController().signal)).rejects.toThrow('规则无效');
    expect(invoke).toHaveBeenCalledTimes(1);
  });
});
