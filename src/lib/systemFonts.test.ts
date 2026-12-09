import { describe, it, expect, beforeEach, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import {
  listSystemFontFamilies,
  normalizeFontFamilies,
  resetSystemFontFamiliesCache,
} from '@/lib/systemFonts';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

const mockedInvoke = vi.mocked(invoke);

beforeEach(() => {
  resetSystemFontFamiliesCache();
  mockedInvoke.mockReset();
});

describe('normalizeFontFamilies', () => {
  it('去空、去首尾空白', () => {
    expect(normalizeFontFamilies(['MiSans', '', '  ', ' Inter '])).toEqual(
      expect.arrayContaining(['MiSans', 'Inter']),
    );
    expect(normalizeFontFamilies(['MiSans', '', '  ', ' Inter '])).toHaveLength(2);
  });

  it('大小写不同的同一个字体只留一个（CSS 字体名大小写不敏感）', () => {
    const names = normalizeFontFamilies(['MiSans', 'misans', 'MISANS']);
    expect(names).toHaveLength(1);
    // 保留第一次见到的写法。
    expect(names[0]).toBe('MiSans');
  });

  it('null / undefined 给空数组（Android 与命令失败都走这里）', () => {
    expect(normalizeFontFamilies(null)).toEqual([]);
    expect(normalizeFontFamilies(undefined)).toEqual([]);
  });

  it('不丢任何一项', () => {
    const input = ['Zebra', 'Apple', '微软雅黑', 'MiSans'];
    const names = normalizeFontFamilies(input);
    expect(new Set(names)).toEqual(new Set(input));
    expect(names).toHaveLength(input.length);
  });
});

describe('listSystemFontFamilies', () => {
  it('调后端命令并归一化', async () => {
    mockedInvoke.mockResolvedValue(['MiSans', 'misans', 'Inter']);
    await expect(listSystemFontFamilies()).resolves.toEqual(['Inter', 'MiSans']);
    expect(mockedInvoke).toHaveBeenCalledWith('list_system_font_families');
  });

  it('结果缓存：第二次不再枚举（扫整个字体目录不便宜）', async () => {
    mockedInvoke.mockResolvedValue(['MiSans']);
    await listSystemFontFamilies();
    await listSystemFontFamilies();
    expect(mockedInvoke).toHaveBeenCalledTimes(1);
  });

  it('失败给空数组且不缓存：下次打开选择器会重试', async () => {
    mockedInvoke.mockRejectedValueOnce(new Error('boom'));
    await expect(listSystemFontFamilies()).resolves.toEqual([]);

    mockedInvoke.mockResolvedValueOnce(['MiSans']);
    await expect(listSystemFontFamilies()).resolves.toEqual(['MiSans']);
    expect(mockedInvoke).toHaveBeenCalledTimes(2);
  });

  it('丢缓存后重新枚举', async () => {
    mockedInvoke.mockResolvedValue(['MiSans']);
    await listSystemFontFamilies();
    resetSystemFontFamiliesCache();
    await listSystemFontFamilies();
    expect(mockedInvoke).toHaveBeenCalledTimes(2);
  });
});
