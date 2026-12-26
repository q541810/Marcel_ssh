// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import FileTreeSidebar from './FileTreeSidebar';
import { WINDOW_THRESHOLD } from './useFileRowWindow';
import { FILE_TREE_ANIM_MS } from '@/lib/fileTreeModel';
import { treePathAtPoint } from './fileTreeDrop';
import type { TreeCache } from '@/lib/fileTreeModel';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const cache: TreeCache = {
  '/': {
    status: 'loaded',
    dirs: [
      { name: 'etc', path: '/etc', isSymlink: false },
      { name: 'home', path: '/home', isSymlink: false },
    ],
  },
  '/etc': { status: 'loaded', dirs: [] },
  '/home': { status: 'loaded', dirs: [{ name: 'u', path: '/home/u', isSymlink: false }] },
};

let container: HTMLDivElement;
let root: Root;
const handlers = {
  onToggleExpand: vi.fn(),
  onNavigate: vi.fn(),
  onRetry: vi.fn(),
  onContextMenu: vi.fn(),
  onRename: vi.fn(),
  onDelete: vi.fn(),
};

function render(opts: {
  visible?: boolean;
  cache?: TreeCache;
  expanded?: string[];
  selectedPath?: string;
  homePath?: string | null;
  contextPath?: string | null;
  dropHoverPath?: string | null;
} = {}) {
  act(() => {
    root.render(
      <FileTreeSidebar
        visible={opts.visible}
        cache={opts.cache ?? cache}
        expanded={new Set(opts.expanded ?? ['/'])}
        selectedPath={opts.selectedPath ?? '/'}
        homePath={opts.homePath}
        contextPath={opts.contextPath}
        dropHoverPath={opts.dropHoverPath}
        {...handlers}
      />,
    );
  });
}

const row = (path: string, shortcut = false) =>
  Array.from(container.querySelectorAll<HTMLElement>('[role="treeitem"]')).find(
    (el) =>
      el.getAttribute('data-tree-path') === path &&
      (el.dataset.rowKey?.startsWith('home:') ?? false) === shortcut,
  )!;

function key(el: HTMLElement, k: string, init: KeyboardEventInit = {}) {
  act(() => {
    el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...init }));
  });
}

beforeEach(() => {
  Object.values(handlers).forEach((h) => h.mockReset());
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('大目录树按需挂载', () => {
  const largeTree: TreeCache = {
    '/': {
      status: 'loaded',
      dirs: Array.from({ length: 10_000 }, (_, i) => ({
        name: `d${i}`, path: `/d${i}`, isSymlink: false,
      })),
    },
  };
  const tree = () => container.querySelector<HTMLElement>('[role="tree"]')!;
  const rootDirs: TreeCache = {
    '/': { status: 'loaded', dirs: ['etc', 'srv'].map((name) => ({ name, path: '/' + name, isSymlink: false })) },
    '/etc': { status: 'loading', dirs: [] },
  };
  const childrenOf = (parent: string): TreeCache[string] => ({
    status: 'loaded',
    dirs: Array.from({ length: 500 }, (_, i) => ({
      name: `d${i}`, path: `${parent}/d${i}`, isSymlink: false,
    })),
  });
  const withChildren: TreeCache = { ...rootDirs, '/etc': childrenOf('/etc') };
  const count = () => container.querySelectorAll('[role="treeitem"]').length;
  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      disconnect() {}
    });
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(280);
  });

  it('定位和键盘导航能跨屏，滚出焦点仍能继续导航；拖放与菜单使用真实路径', () => {
    render({ cache: largeTree, selectedPath: '/d6000', dropHoverPath: '/d6001' });
    expect(count()).toBeLessThan(100);
    expect(tree().scrollTop).toBeGreaterThan(160_000);
    expect(row('/d6000').getAttribute('aria-selected')).toBe('true');
    expect(row('/d6000').getAttribute('aria-posinset')).toBe('6001');
    expect(row('/d6000').getAttribute('aria-setsize')).toBe('10000');
    expect(row('/d6001').className).toContain('ring-indigo-400');
    expect(treePathAtPoint({ x: 0, y: 0 }, () => row('/d6001').querySelector('path'))).toBe('/d6001');
    key(row('/d6000'), 'End');
    expect(document.activeElement).toBe(row('/d9999'));
    key(row('/d9999'), 'ContextMenu');
    expect(handlers.onContextMenu).toHaveBeenCalledWith('/d9999', 24, 0);
    act(() => {
      tree().scrollTop = 0;
      tree().dispatchEvent(new Event('scroll'));
    });
    expect(document.activeElement).toBe(row('/d9999'));
    expect(row('/d0')).toBeDefined();
    expect(container.querySelectorAll('[role="treeitem"][tabindex="0"]')).toHaveLength(1);
    key(row('/d9999'), 'ArrowUp');
    expect(document.activeElement).toBe(row('/d9998'));
    key(row('/d9998'), 'Home');
    expect(document.activeElement).toBe(row('/'));
    expect(count()).toBeLessThan(100);
    render({ cache: largeTree, selectedPath: '/d8700' });
    expect(row('/d8700').getAttribute('aria-selected')).toBe('true');
    expect(row('/').tabIndex).toBe(0);
  });

  it('初始隐藏不挂大列表；收起过渡可打断，关闭后只留占位，重新展开恢复原视口', () => {
    vi.useFakeTimers();
    const show = (visible: boolean) => render({ cache: largeTree, visible });
    show(false);
    expect(count()).toBe(0);
    show(true);
    act(() => {
      tree().scrollTop = 28 * 2345;
      tree().dispatchEvent(new Event('scroll'));
    });
    expect(row('/d2345')).toBeDefined();
    show(false);
    expect(row('/d2345')).toBeDefined();
    show(true);
    act(() => { vi.advanceTimersByTime(FILE_TREE_ANIM_MS); });
    expect(row('/d2345')).toBeDefined();
    show(false);
    act(() => { vi.advanceTimersByTime(FILE_TREE_ANIM_MS); });
    expect(count()).toBe(0);
    show(true);
    expect(tree().scrollTop).toBe(28 * 2345);
    expect(row('/d2345')).toBeDefined();
  });

  it('焦点在非当前行的展开按钮时，滚动也保留真实焦点', () => {
    render({ cache: largeTree });
    const button = row('/d2').querySelector('button')!;
    act(() => { button.focus(); });
    act(() => {
      tree().scrollTop = 28 * 5000;
      tree().dispatchEvent(new Event('scroll'));
    });
    expect(document.activeElement).toBe(button);
    key(button, 'ArrowDown');
    expect(document.activeElement).toBe(row('/d3'));
  });

  it('收起小树仍保留原生滚动锚点和焦点；后台插入目录跨过虚拟化阈值才卸载', () => {
    vi.useFakeTimers();
    const dirs = largeTree['/'].dirs.slice(0, 80);
    const prepend = (n: number, visible: boolean) => render({
      visible,
      cache: { '/': { status: 'loaded', dirs: [
        ...Array.from({ length: n }, (_, i) => ({ name: `a${i}`, path: `/a${i}`, isSymlink: false })),
        ...dirs,
      ] } },
    });
    prepend(0, true);
    const original = row('/d50');
    act(() => {
      original.focus();
      tree().scrollTop = 1407;
      tree().dispatchEvent(new Event('scroll'));
    });
    prepend(0, false);
    act(() => { vi.advanceTimersByTime(FILE_TREE_ANIM_MS); });
    prepend(27, false);
    expect(row('/d50')).toBe(original);
    expect(document.activeElement).toBe(original);
    prepend(27, true);
    expect(row('/d50')).toBe(original);
    expect(document.activeElement).toBe(original);
    prepend(WINDOW_THRESHOLD - dirs.length - 1, false);
    act(() => { vi.advanceTimersByTime(FILE_TREE_ANIM_MS); });
    expect(count()).toBe(WINDOW_THRESHOLD);
    prepend(WINDOW_THRESHOLD - dirs.length, false);
    expect(count()).toBe(0);
    prepend(WINDOW_THRESHOLD - dirs.length, true);
    expect(row('/d50').tabIndex).toBe(0);
  });

  it('大树收起后只保留高度，后台更新跳过大分支；展开后恢复焦点行、视口和最新路径', () => {
    vi.useFakeTimers();
    const options = { cache: largeTree, expanded: ['/', '/d0'], selectedPath: '/d6000' };
    render(options);
    key(row('/d6000'), 'ArrowDown');
    act(() => {
      tree().scrollTop = 28 * 1000 + 7;
      tree().dispatchEvent(new Event('scroll'));
    });
    const list = tree().firstElementChild as HTMLElement;
    Object.defineProperty(list, 'offsetHeight', { value: 280032 });
    render({ ...options, visible: false });
    act(() => { vi.advanceTimersByTime(FILE_TREE_ANIM_MS); });
    expect(list.style.height).toBe('280032px');
    const branch = childrenOf('/d0');
    const read = vi.fn(() => branch);
    const updated = { ...options, cache: { ...largeTree, get '/d0'() { return read(); } } };
    render({ ...updated, visible: false });
    expect(read).not.toHaveBeenCalled();
    render(updated);
    expect(list.style.height).toBe('');
    expect(tree().scrollTop).toBe(28 * 1500 + 7);
    expect(row('/d6001').tabIndex).toBe(0);
    render({ ...updated, visible: false });
    act(() => { vi.advanceTimersByTime(FILE_TREE_ANIM_MS); });
    render({ ...updated, visible: false, selectedPath: '/d0/d300' });
    render({ ...updated, selectedPath: '/d0/d300' });
    expect(row('/d0/d300').getAttribute('aria-selected')).toBe('true');
    expect(row('/d6001').tabIndex).toBe(0);
  });

  it('切换隐藏文件后根目录先返回，已展开的兄弟目录迟到时仍能看到当前目录', () => {
    const options = { selectedPath: '/srv', expanded: ['/', '/etc', '/srv'] };
    render({ ...options, cache: {} });
    render({ ...options, cache: rootDirs });
    expect(row('/srv').getAttribute('aria-selected')).toBe('true');
    render({ ...options, cache: withChildren });
    expect(tree().scrollTop + tree().clientHeight).toBeGreaterThanOrEqual(503 * 28);
    expect(tree().scrollTop).toBeLessThanOrEqual(502 * 28);
    expect(row('/etc/d499')).toBeDefined();
  });

  it.each(['点击', '方向键'])('用户通过%s展开当前目录之前的分支，子项到达时不跳回当前目录', (method) => {
    const options = { selectedPath: '/srv', expanded: ['/', '/etc', '/srv'] };
    render({ selectedPath: '/srv', cache: rootDirs });
    if (method === '点击') act(() => { row('/etc').querySelector('button')!.click(); });
    else key(row('/etc'), 'ArrowRight');
    expect(handlers.onToggleExpand).toHaveBeenCalledWith('/etc');
    render({ ...options, cache: rootDirs });
    render({ ...options, cache: withChildren });
    expect(tree().scrollTop).toBe(0);
    expect(row('/etc/d0')).toBeDefined();
  });

  it('手动上翻后其他分支补齐，保留视口起始目录及行内偏移', () => {
    const options = { selectedPath: '/d6000', expanded: ['/', '/d0'] };
    render({ ...options, cache: largeTree });
    act(() => {
      tree().scrollTop = 28 * 1000 + 7;
      tree().dispatchEvent(new Event('scroll'));
    });
    render({ ...options, cache: { ...largeTree, '/d0': childrenOf('/d0') } });
    expect(tree().scrollTop).toBe(28 * 1500 + 7);
    expect(row('/d999')).toBeDefined();
  });

  it('主目录异步出现后，原先刚好在视口底边的选中行仍完整可见', () => {
    const options = { cache: largeTree, selectedPath: '/d6000' };
    render(options);
    expect(tree().scrollTop + tree().clientHeight).toBe(6002 * 28);
    render({ ...options, homePath: '/home/u' });
    expect(tree().scrollTop + tree().clientHeight).toBe(6003 * 28);
    expect(row('/d6000').getAttribute('aria-selected')).toBe('true');
  });

  it('主目录出现时保留手动滚动位置，不跳回屏外的选中目录', () => {
    const options = { cache: largeTree, selectedPath: '/d6000' };
    render(options);
    act(() => {
      tree().scrollTop = 28 * 1000 + 7;
      tree().dispatchEvent(new Event('scroll'));
    });
    render({ ...options, homePath: '/home/u' });
    expect(tree().scrollTop).toBe(28 * 1001 + 7);
    render({ ...options, homePath: '/home/u' });
    expect(tree().scrollTop).toBe(28 * 1001 + 7);
  });

  it('主目录插入时已在顶部，只在选中行被挤出视口时才向下滚动', () => {
    const options = { cache: largeTree, selectedPath: '/d8' };
    render(options);
    expect(tree().scrollTop).toBe(0);
    render({ ...options, homePath: '/home/u' });
    expect(tree().scrollTop).toBe(28);
  });

  it('用户已滚回顶部，侧栏隐藏期间到达的主目录不应抢回选中行', () => {
    const options = { cache: largeTree, selectedPath: '/d6000' };
    render(options);
    act(() => {
      tree().scrollTop = 0;
      tree().dispatchEvent(new Event('scroll'));
    });
    render({ ...options, visible: false, homePath: '/home/u' });
    render({ ...options, homePath: '/home/u' });
    expect(tree().scrollTop).toBe(0);
    expect(row('/home/u', true)).toBeDefined();
  });

  it('首次加载按实际小数行高露出完整一行，清缓存后相同选择再次出现也能重新定位', () => {
    const getStyle = window.getComputedStyle.bind(window);
    vi.spyOn(window, 'getComputedStyle').mockImplementation((el) => (
      el.hasAttribute('data-row-key') ? { height: '31.5px' } as CSSStyleDeclaration : getStyle(el)
    ));
    const options = { cache: largeTree, selectedPath: '/d8300' };
    render(options);
    const expected = Math.ceil(8302 * 31.5 - 280);
    expect(tree().scrollTop).toBe(expected);
    render({ ...options, cache: {} });
    tree().scrollTop = 0;
    render(options);
    expect(tree().scrollTop).toBe(expected);
  });
});

describe('FileTreeSidebar 语义与键盘', () => {
  it('role=tree / treeitem，带 aria-expanded / aria-selected / data-tree-path', () => {
    render({ expanded: ['/', '/home'], selectedPath: '/home' });
    expect(container.querySelector('[role="tree"]')).not.toBeNull();
    expect(row('/').getAttribute('aria-expanded')).toBe('true');
    expect(row('/home').getAttribute('aria-selected')).toBe('true');
    expect(row('/home').getAttribute('aria-expanded')).toBe('true');
    expect(row('/home/u').getAttribute('aria-level')).toBe('3');
  });

  it('已加载且没有子目录的叶子：不带 aria-expanded、箭头隐藏', () => {
    render();
    const etc = row('/etc');
    expect(etc.hasAttribute('aria-expanded')).toBe(false);
    expect(etc.querySelector('button')!.className).toContain('text-transparent');
    // 没加载过的节点先当作有子目录
    expect(row('/home').hasAttribute('aria-expanded')).toBe(true);
  });

  it('漫游 tabindex：只有当前目录那一行可 Tab 停靠', () => {
    render({ selectedPath: '/etc' });
    const stops = Array.from(container.querySelectorAll('[role="treeitem"]')).filter(
      (el) => el.getAttribute('tabindex') === '0',
    );
    expect(stops).toHaveLength(1);
    expect(stops[0].getAttribute('data-tree-path')).toBe('/etc');
  });

  it('上下键移动焦点；右键展开 / 进入首个子节点；左键收起 / 回父节点', () => {
    render({ expanded: ['/'], selectedPath: '/' });
    key(row('/'), 'ArrowDown');
    expect(document.activeElement).toBe(row('/etc'));
    key(row('/etc'), 'ArrowDown');
    expect(document.activeElement).toBe(row('/home'));

    // 右：未展开 → 请求展开
    key(row('/home'), 'ArrowRight');
    expect(handlers.onToggleExpand).toHaveBeenCalledWith('/home');

    // 已展开再按右 → 焦点到第一个子节点
    render({ expanded: ['/', '/home'], selectedPath: '/' });
    key(row('/home'), 'ArrowRight');
    expect(document.activeElement).toBe(row('/home/u'));

    // 左：子节点 → 父节点；已展开的父节点 → 收起
    key(row('/home/u'), 'ArrowLeft');
    expect(document.activeElement).toBe(row('/home'));
    handlers.onToggleExpand.mockClear();
    key(row('/home'), 'ArrowLeft');
    expect(handlers.onToggleExpand).toHaveBeenCalledWith('/home');
  });

  it('Enter 导航，F2 重命名，Delete 删除；根目录不响应 F2 / Delete', () => {
    render({ expanded: ['/'] });
    key(row('/etc'), 'Enter');
    expect(handlers.onNavigate).toHaveBeenCalledWith('/etc');
    key(row('/etc'), 'F2');
    expect(handlers.onRename).toHaveBeenCalledWith('/etc');
    key(row('/etc'), 'Delete');
    expect(handlers.onDelete).toHaveBeenCalledWith('/etc');

    handlers.onRename.mockClear();
    handlers.onDelete.mockClear();
    key(row('/'), 'F2');
    key(row('/'), 'Delete');
    expect(handlers.onRename).not.toHaveBeenCalled();
    expect(handlers.onDelete).not.toHaveBeenCalled();
  });

  it('右键只触发菜单回调、不导航', () => {
    render();
    act(() => {
      row('/etc').dispatchEvent(
        new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 60 }),
      );
    });
    expect(handlers.onContextMenu).toHaveBeenCalledWith('/etc', 40, 60);
    expect(handlers.onNavigate).not.toHaveBeenCalled();
  });

  it('右键菜单打开时目标行高亮；拖拽悬停的行有落点高亮', () => {
    render({ contextPath: '/etc', dropHoverPath: '/home' });
    expect(row('/etc').className).toContain('bg-state-mid');
    expect(row('/home').className).toContain('ring-indigo-400');
  });

  it('主目录快捷项：置顶、只导航、不响应 F2 / Delete，且不与树里同路径节点撞行', () => {
    render({ homePath: '/home/u', expanded: ['/', '/home'] });
    const items = Array.from(container.querySelectorAll('[role="treeitem"]'));
    expect(items[0].getAttribute('data-row-key')).toBe('home:/home/u');
    expect(items[0].textContent).toContain('主目录');
    key(row('/home/u', true), 'F2');
    key(row('/home/u', true), 'Delete');
    expect(handlers.onRename).not.toHaveBeenCalled();
    expect(handlers.onDelete).not.toHaveBeenCalled();
    key(row('/home/u', true), 'Enter');
    expect(handlers.onNavigate).toHaveBeenCalledWith('/home/u');
  });

  it('主目录就是根目录时不放快捷项', () => {
    render({ homePath: '/' });
    expect(container.querySelectorAll('[data-row-key^="home:"]')).toHaveLength(0);
  });

  it('当前目录变化时把对应行滚进视野', () => {
    const scroll = vi.fn();
    (HTMLElement.prototype as unknown as { scrollIntoView: unknown }).scrollIntoView = scroll;
    render({ expanded: ['/', '/home'], selectedPath: '/home/u' });
    expect(scroll).toHaveBeenCalledWith({ block: 'nearest' });
    delete (HTMLElement.prototype as unknown as { scrollIntoView?: unknown }).scrollIntoView;
  });
});
