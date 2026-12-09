import { describe, it, expect, beforeEach, vi } from 'vitest';
import {
  applyUiFontFamily,
  buildUiFontStack,
  initUiFontEarly,
  isDefaultUiFont,
  readDefaultUiFontStack,
  resetDefaultUiFontStackCache,
} from '@/lib/uiFont';

/** 假装 globals.css 里 `--font-sans` 的值（样式表里的，inline 覆盖读不到它）。 */
const DEFAULT_STACK =
  '"Segoe UI Variable Text", "Segoe UI", "Microsoft YaHei UI", sans-serif, "Segoe UI Emoji"';

/** 节点上的 inline style：uiFont 只用 setProperty / removeProperty / getPropertyValue。 */
function makeStyle() {
  const map = new Map<string, string>();
  return {
    map,
    setProperty: (name: string, value: string) => {
      map.set(name, value);
    },
    removeProperty: (name: string) => {
      map.delete(name);
    },
    getPropertyValue: (name: string) => map.get(name) ?? '',
  };
}

let style: ReturnType<typeof makeStyle>;
const storage = new Map<string, string>();

beforeEach(() => {
  resetDefaultUiFontStackCache();
  style = makeStyle();
  storage.clear();
  vi.stubGlobal('document', { documentElement: { style } });
  vi.stubGlobal('getComputedStyle', () => ({
    getPropertyValue: (name: string) => (name === '--font-sans' ? DEFAULT_STACK : ''),
  }));
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => {
      storage.set(key, value);
    },
  });
});

describe('readDefaultUiFontStack', () => {
  it('读样式表里的默认栈', () => {
    expect(readDefaultUiFontStack()).toBe(DEFAULT_STACK);
  });

  it('已有 inline 覆盖时仍读回默认栈（不把上次选的字体当成默认）', () => {
    applyUiFontFamily('MiSans');
    resetDefaultUiFontStackCache();

    expect(readDefaultUiFontStack()).toBe(DEFAULT_STACK);
    // 读完把覆盖放回去，不能顺手把用户的选择抹掉。
    expect(style.map.get('--font-sans')).toContain('MiSans');
  });
});

describe('buildUiFontStack', () => {
  it('空值 = 默认栈原样', () => {
    expect(buildUiFontStack('')).toBe(DEFAULT_STACK);
    expect(buildUiFontStack(null)).toBe(DEFAULT_STACK);
  });

  it('选中的字体排在最前，默认栈整条兜底在后', () => {
    const stack = buildUiFontStack('MiSans');
    expect(stack.startsWith('MiSans, ')).toBe(true);
    // 缺字与 emoji 的回退一个都不能丢。
    expect(stack).toContain('"Segoe UI Emoji"');
    expect(stack).toContain('sans-serif');
  });

  it('用户栈里已有的字体不重复出现', () => {
    const stack = buildUiFontStack('"Segoe UI", MiSans');
    expect(stack.match(/Segoe UI"/g)?.length).toBe(1);
    expect(stack.startsWith('"Segoe UI", MiSans, ')).toBe(true);
  });

  it('用户自己写的多字体栈保持原顺序', () => {
    const stack = buildUiFontStack('"A", "B"');
    expect(stack.startsWith('"A", "B", ')).toBe(true);
  });
});

describe('isDefaultUiFont', () => {
  it('空串与只有分隔符的栈都算「跟随系统」', () => {
    expect(isDefaultUiFont('')).toBe(true);
    expect(isDefaultUiFont(' , ')).toBe(true);
    expect(isDefaultUiFont(undefined)).toBe(true);
    expect(isDefaultUiFont('MiSans')).toBe(false);
  });
});

describe('applyUiFontFamily', () => {
  it('非空：写 --font-sans 并刷新启动缓存', () => {
    applyUiFontFamily('MiSans');
    expect(style.map.get('--font-sans')).toContain('MiSans');
    expect(storage.get('marcel.uiFontFamily.cache')).toBe('MiSans');
  });

  it('空值：删掉覆盖回到默认栈（缓存也清成空串）', () => {
    applyUiFontFamily('MiSans');
    applyUiFontFamily('');
    expect(style.map.has('--font-sans')).toBe(false);
    expect(storage.get('marcel.uiFontFamily.cache')).toBe('');
  });
});

describe('initUiFontEarly', () => {
  it('有缓存：启动第一帧就用缓存里的字体', () => {
    storage.set('marcel.uiFontFamily.cache', 'MiSans');
    initUiFontEarly();
    expect(style.map.get('--font-sans')).toContain('MiSans');
  });

  it('没缓存：什么都不做，等设置加载', () => {
    initUiFontEarly();
    expect(style.map.has('--font-sans')).toBe(false);
  });
});
