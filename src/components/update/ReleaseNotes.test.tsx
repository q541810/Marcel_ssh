// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const mocks = vi.hoisted(() => ({ openExternalLink: vi.fn() }));

vi.mock('@/lib/externalLinks', () => ({
  openExternalLink: mocks.openExternalLink,
  RELEASES_URL: 'https://example.com/releases',
}));

import ReleaseNotes from './ReleaseNotes';

const NOTES = '## 桌面端 + 移动端\n\n### 新功能\n\n- 支持显示更新内容\n- **加粗**的条目';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function render(props: React.ComponentProps<typeof ReleaseNotes>) {
  await act(async () => {
    root.render(<ReleaseNotes {...props} />);
  });
}

function body(): HTMLElement {
  const el = container.querySelector<HTMLElement>('[data-release-notes-body]');
  expect(el, '没找到更新内容的正文区').toBeTruthy();
  return el!;
}

describe('ReleaseNotes 更新内容', () => {
  it('把更新说明按标题和列表排版，并标出这份说明属于哪个版本', async () => {
    await render({ notes: NOTES, version: '1.18.0' });

    const text = container.textContent ?? '';
    expect(text).toContain('桌面端 + 移动端');
    expect(text).toContain('新功能');
    expect(text).toContain('支持显示更新内容');
    expect(text).toContain('加粗的条目');
    expect(text).toContain('更新内容');
    expect(text).toContain('v1.18.0');
    // 列表项要真的是列表项（Tailwind 的预置样式会清掉列表圆点，必须显式声明）
    expect(body().querySelectorAll('li')).toHaveLength(2);
    expect(body().querySelector('ul')?.className).toContain('list-disc');
  });

  it('固定提示「只显示最新一版」，并把更早版本指向发布页', async () => {
    await render({ notes: NOTES, version: '1.18.0' });

    expect(container.textContent).toContain('只显示最新一版的更新内容');

    const link = [...container.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('发布页'),
    );
    expect(link, '没找到「发布页」入口').toBeTruthy();
    await act(async () => {
      link!.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    // 文案里让人「到发布页查看」，就必须真的点得到，不能是一句死路
    expect(mocks.openExternalLink).toHaveBeenCalledWith('https://example.com/releases');
  });

  it('没有说明时什么都不渲染（界面与加入更新内容之前完全一致）', async () => {
    for (const notes of [undefined, null, '', '   \n ']) {
      await render({ notes, version: '1.18.0' });
      expect(container.innerHTML).toBe('');
    }
  });

  it('说明里的网页代码只当文字显示，不会变成真的页面元素', async () => {
    const hostile = '<img src=x onerror="window.__pwned=1">\n\n<script>window.__pwned=1</script>';
    await render({ notes: hostile, version: '1.18.0' });

    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('script')).toBeNull();
    expect(container.textContent).toContain('<img src=x');
    expect((window as unknown as { __pwned?: number }).__pwned).toBeUndefined();
  });

  it('说明里的链接只经应用的外部链接出口打开，危险协议打不开', async () => {
    await render({
      notes: '[官网](https://example.com/about)\n\n[坏链接](javascript:alert(1))',
      version: '1.18.0',
    });

    const links = [...body().querySelectorAll('a')];
    expect(links).toHaveLength(2);

    // cancelable 必须显式给：脚本造的点击事件默认不可取消，preventDefault 会静默失效，
    // 测不出「链接会不会把应用自己带走」。
    const first = new MouseEvent('click', { bubbles: true, cancelable: true });
    await act(async () => {
      links[0].dispatchEvent(first);
    });
    expect(first.defaultPrevented).toBe(true);
    expect(mocks.openExternalLink).toHaveBeenCalledTimes(1);
    expect(mocks.openExternalLink).toHaveBeenCalledWith('https://example.com/about');

    const second = new MouseEvent('click', { bubbles: true, cancelable: true });
    await act(async () => {
      links[1].dispatchEvent(second);
    });
    expect(second.defaultPrevented).toBe(true);
    expect(mocks.openExternalLink).toHaveBeenCalledTimes(1);
    expect(links[1].getAttribute('href')).toBeFalsy();
  });

  it('很长的行内代码要能换行，代码块按块排版（实测里撑破过气泡）', async () => {
    await render({
      notes: [
        '- 路径：`C:\\Users\\someone\\AppData\\Local\\com.marcel.ssh\\update\\pending.json`',
        '',
        '- 命令：',
        '',
        '  ```bash',
        '  cargo test --lib commands::update',
        '  ```',
      ].join('\n'),
      version: '1.18.0',
    });

    const inline = body().querySelector('li code');
    expect(inline?.className, '行内代码').toContain('break-words');

    const pre = body().querySelector('pre');
    expect(pre?.className, '代码块').toContain('overflow-x-auto');
    expect(pre?.textContent).toContain('cargo test --lib commands::update');
    // 代码块里的 code 不再套行内代码的底色（外层已经有块底色）
    expect(pre?.querySelector('code')?.className).not.toContain('bg-fill-soft');

    expect(body().className).toContain('break-words');
  });

  it('只有浮层里（scrollable）才给内容区限高滚动，页面里交给外层滚动', async () => {
    await render({ notes: NOTES, version: '1.18.0' });
    expect(body().className).not.toContain('overflow-y-auto');

    await render({ notes: NOTES, version: '1.18.0', scrollable: true });
    expect(body().className).toContain('overflow-y-auto');
  });
});
