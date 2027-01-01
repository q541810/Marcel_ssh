import type { MouseEvent, ReactElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { parseWebMarkup } from './pluginWebMarkup';

function bridge() {
  return { pending: false, emit: vi.fn(), notify: vi.fn() };
}

describe('隔离页面里的组件事件', () => {
  it('只有明确的组件按钮接受真实点击，返回当前表单快照或指定 JSON 对象', () => {
    const io = bridge();
    const markup = parseWebMarkup('<button data-emit="submit">提交</button>' +
      `<button data-emit="pick" data-value='{"value":{"row":[3,true]},"title":"李"}'>选择</button>` +
      '<button data-event="next">下一页</button><button data-action="next">运行</button>' +
      '<button data-event="next" data-emit="next">混用</button>' +
      '<button data-action="next" data-emit="next">混用</button>' +
      '<button disabled data-emit="pick">禁用</button>' +
      '<input type="checkbox" name="enabled" checked><input name="value">');
    const click = (index: number, trusted = true, pending = false) => {
      const node = markup.render({ ...io, pending })[index] as ReactElement;
      node.props.onClick({ isTrusted: trusted, stopPropagation: vi.fn() } as unknown as MouseEvent);
    };
    expect(io.emit).not.toHaveBeenCalled();
    click(0, false);
    click(1, true, true);
    for (const i of [3, 4, 5, 6]) click(i);
    expect(io.emit).not.toHaveBeenCalled();
    expect(io.notify).not.toHaveBeenCalled();
    markup.values.value = '东区';
    click(0);
    markup.values.value = '西区';
    click(1);
    click(2);
    expect(io.emit.mock.calls).toEqual([
      ['submit', { value: '东区', enabled: true }],
      ['pick', { value: { row: [3, true] }, title: '李' }],
    ]);
    expect(io.notify.mock.calls).toEqual([['next']]);
  });

  it.each(['', '{', 'null', '[1]', '3', '{"n":1e400}', '{"a":' + '['.repeat(80) + ']'.repeat(80) + '}'])(
    '无效的结构化值不会回退到提交其他表单项：%s', source => {
      const io = bridge();
      const markup = parseWebMarkup(`<button data-emit="pick" data-value='${source}'>选取</button>`);
      const node = markup.render(io)[0] as ReactElement;
      expect(node.props.disabled).toBe(true);
      node.props.onClick({ isTrusted: true, stopPropagation: vi.fn() });
      expect(io.emit).not.toHaveBeenCalled();
    },
  );
});

describe('组件专用图形子集', () => {
  const render = (source: string) => renderToStaticMarkup(<>{parseWebMarkup(source).render(bridge())}</>);

  it('折线、几何图元、文字和路径仅按数值重建，视口跟随容器宽度', () => {
    const content = render(`<svg viewBox="0,0 120 60" aria-label="负载">
      <line x1="1" x2="10" stroke="#abc" stroke-width="1.5"/>
      <circle cx="4" cy="8" r="2.0"/><rect width="2e1" height="12" fill="#00ff11aa"/>
      <ellipse cx="2" cy="1" rx="4" ry="3"/><polygon points="0,0 10,0 4,4"/>
      <polyline points="0,12 10,.5 20,6" fill="none" stroke="currentColor"/>
      <path d="M0,0 L12 10 20 2 Q24 4 25 8 C26 0 30 1 40 4 Z"/>
      <path d="M0,10 A10 10 0 1 1 20 10"/>
      <text x="2" y="3">&lt;b&gt;高&lt;/b&gt;</text></svg>`);
    expect(content).toContain('viewBox="0 0 120 60"');
    expect(content).toContain('width="100%"');
    expect(content).toContain('aria-label="负载"');
    expect(content).toContain('stroke-width="1.5"');
    expect(content).toContain('<circle');
    expect(content).toContain('width="20"');
    expect(content).toContain('fill="#00ff11aa"');
    expect(content).toContain('<ellipse');
    expect(content).toContain('<polygon');
    expect(content).toContain('points="0 12 10 0.5 20 6"');
    expect(content).toContain('d="M 0 0 L 12 10 20 2 Q 24 4 25 8 C 26 0 30 1 40 4 Z"');
    expect(content).toContain('d="M 0 10 A 10 10 0 1 1 20 10"');
    expect(content).toContain('&lt;b&gt;高&lt;/b&gt;');
  });

  it('不透传嵌套内容、外部引用、异常数值、事件、动画和原始路径', () => {
    const content = render(`<svg width="100" height="40" onload="bad()" style="fill:url(/bad)">
      <script>bad()</script><style>@import "/bad"</style><animate attributeName="x"/>
      <image href="https://bad"/><use xlink:href="#bad"/><a href="file://bad"><text>bad</text></a>
      <foreignObject><button data-emit="bad">bad</button></foreignObject>
      <circle id="bad" onclick="bad()" cx="1e400" cy="4" fill="url(/bad)" filter="url(#bad)"/>
      <path d="M0 0L1 url(#bad)"/><path d="M 0 0Q 1"/><path d="M0,10 A10 10 0 2 1 20 10"/>
      <polyline points="NaN,1 2,2"/>
      <rect height="10" width="${'1'.repeat(50000)}px" stroke="url(file://bad)"/>
      </svg>`);
    expect(content).toContain('viewBox="0 0 100 40"');
    expect(content).toContain('<circle cy="4"');
    expect(content).not.toMatch(/bad|href|style=|cx=|url|<use|<path|<polyline|<animate|<button|<image|<foreignObject/i);
    expect(render('<svg viewBox="0 0 1 -3"><circle/></svg>')).toBe('');
  });

  it('普通页面继续忽略画布和组件事件，保留页面自己的授权操作', () => {
    const markup = parseWebMarkup('<svg viewBox="0 0 10 10"><path d="M0 0L1 1"/></svg>' +
      '<button data-emit="pick">组件</button><button data-action="pick">页面</button>');
    const io = { pending: false, actions: ['pick'], run: vi.fn(), output: '' };
    const [svg, emit, run] = markup.render(io);
    expect(svg).toBeNull();
    expect((emit as ReactElement).props.disabled).toBe(true);
    expect((run as ReactElement).props.disabled).toBe(false);
  });
});
