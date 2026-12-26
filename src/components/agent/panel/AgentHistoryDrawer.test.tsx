// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import type { AgentConversation, AgentTask } from '@/lib/types';
import { useConversationStore } from '@/stores/conversationStore';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

import { AgentHistoryDrawer } from './AgentHistoryDrawer';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const presence = {
  mounted: true,
  phase: 'enter' as const,
  onAnimationEnd: () => {},
};

/** React 受控输入的原生写入：直接改 .value 不触发 onChange（值追踪去重），必须走原型 setter。 */
function setNativeValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    HTMLInputElement.prototype,
    'value',
  )!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

function conv(overrides: Partial<AgentConversation> = {}): AgentConversation {
  return {
    id: 'conv-1',
    connectionId: 'c1',
    title: '查磁盘',
    createdAt: '2026-10-01T08:00:00.000Z',
    updatedAt: '2026-10-01T09:00:00.000Z',
    pinned: false,
    ...overrides,
  };
}

type DrawerProps = React.ComponentProps<typeof AgentHistoryDrawer>;

const baseProps = (overrides: Partial<DrawerProps> = {}): DrawerProps => ({
  presence,
  onClose: vi.fn(),
  sessionConversations: [conv()],
  activeConversationId: 'conv-1',
  tasks: {},
  unreadCompletedConversations: [],
  onSelect: vi.fn(async () => {}),
  onArchive: vi.fn(async () => {}),
  onPin: vi.fn(async () => {}),
  onRename: vi.fn(async () => {}),
  archivedConversations: [],
  archivedLoading: false,
  onLoadArchived: vi.fn(async () => {}),
  onUnarchive: vi.fn(async () => {}),
  onDeletePermanently: vi.fn(async () => {}),
  ...overrides,
});

async function render(props: DrawerProps) {
  await act(async () => {
    root.render(<AgentHistoryDrawer {...props} />);
  });
}

describe('AgentHistoryDrawer（原 AgentPanel 内联历史抽屉，行为不变）', () => {
  it('快速切换列表只扫一次全表，改名输入与双栏预览不重复计算', async () => {
    const rows = Array.from({ length: 24 }, (_, i) => conv({ id: String(i), title: `会话${i}` }));
    const original = useConversationStore.getState().conversations;
    const scans = vi.fn(Reflect.ownKeys);
    const conversations = new Proxy<typeof original>(Object.fromEntries(rows.map((c) => [c.id, c])), {
      ownKeys: scans,
    });
    useConversationStore.setState({ conversations });
    try {
      const props = baseProps({ sessionConversations: rows });
      await render(props);
      expect.soft(scans).toHaveBeenCalledTimes(1);

      act(() => container.querySelector<HTMLButtonElement>('button[title="重命名会话"]')!.click());
      const input = container.querySelector('input')!;
      act(() => setNativeValue(input, '新'));
      act(() => setNativeValue(input, '新标题'));
      expect.soft(scans).toHaveBeenCalledTimes(1);

      await render({ ...props, expanded: true, children: <div>预览</div>, tasks: {} });
      expect(scans).toHaveBeenCalledTimes(1);
    } finally {
      useConversationStore.setState({ conversations: original });
    }
  });

  it('跨标签子任务归到对应主对话，审批、运行和未读按优先级刷新', async () => {
    const original = useConversationStore.getState().conversations;
    const child = conv({ id: 'child', parentConversationId: 'conv-1' });
    useConversationStore.setState({ conversations: { child } });
    try {
      const running: AgentTask = {
        id: 'run',
        conversationId: 'conv-1',
        sessionId: 'tab-a',
        prompt: '检查',
        mode: 'agent',
        status: 'executing',
        createdAt: child.createdAt,
      };
      const approval: AgentTask = {
        ...running,
        id: 'approval',
        conversationId: child.id,
        sessionId: 'tab-b',
        status: 'waiting_approval',
      };
      const props = baseProps({
        sessionConversations: [conv(), conv({ id: 'other', title: '另一对话' })],
        tasks: { running, approval },
        unreadCompletedConversations: [child.id],
      });
      const marked = (label: string) =>
        container.querySelector(`span[aria-label="${label}"]`)?.closest('button')?.textContent;
      await render(props);
      expect(marked('等待审批')).toContain('查磁盘');
      await render({ ...props, tasks: { running } });
      expect(marked('Agent 运行中')).toContain('查磁盘');
      const finished = { ...props, tasks: {} };
      await render(finished);
      expect(marked('任务已完成')).toContain('查磁盘');
      useConversationStore.setState({ conversations: {} });
      await render(finished);
      expect(marked('任务已完成')).toBeUndefined();
      await render({ ...finished, unreadCompletedConversations: ['other'] });
      expect(marked('任务已完成')).toContain('另一对话');
      expect(container.querySelectorAll('span[aria-label]')).toHaveLength(1);
    } finally {
      useConversationStore.setState({ conversations: original });
    }
  });

  it('渲染分组列表与标题', async () => {
    const props = baseProps();
    await render(props);

    expect(container.textContent).toContain('历史会话');
    expect(container.textContent).toContain('查磁盘');
    expect(props.onClose).toBeDefined();
  });

  it('点击会话行走 onSelect（含跨标签跳转的编排交给父级）', async () => {
    const onSelect = vi.fn(async () => {});
    await render(baseProps({ onSelect }));

    const row = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('查磁盘'),
    )!;
    await act(async () => {
      row.click();
    });

    expect(onSelect).toHaveBeenCalledWith('conv-1');
  });

  it('重命名：点编辑 → 输入框预填 → Enter 确认 → onRename 收到裁剪后的标题', async () => {
    const onRename = vi.fn(async () => {});
    await render(baseProps({ onRename }));

    const editButton = container.querySelector<HTMLButtonElement>('button[title="重命名会话"]')!;
    await act(async () => {
      editButton.click();
    });

    const input = container.querySelector<HTMLInputElement>('input')!;
    expect(input.value).toBe('查磁盘');

    act(() => setNativeValue(input, '  新名字  '));
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });

    expect(onRename).toHaveBeenCalledWith('conv-1', '新名字');
  });

  it('空白标题不提交（与原实现一致：trim 后为空就不调用）', async () => {
    const onRename = vi.fn(async () => {});
    await render(baseProps({ onRename }));

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="重命名会话"]')!.click();
    });
    const input = container.querySelector<HTMLInputElement>('input')!;
    act(() => setNativeValue(input, '   '));
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });

    expect(onRename).not.toHaveBeenCalled();
  });

  it('Escape 取消编辑，onRename 不被调用', async () => {
    const onRename = vi.fn(async () => {});
    await render(baseProps({ onRename }));

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="重命名会话"]')!.click();
    });
    const input = container.querySelector<HTMLInputElement>('input')!;
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });

    expect(onRename).not.toHaveBeenCalled();
    expect(container.querySelector('input')).toBeNull();
  });

  it('置顶按钮：onPin 收到 (id, 目标状态)（当前 false → true）', async () => {
    const onPin = vi.fn(async () => {});
    await render(baseProps({ onPin }));

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="置顶会话"]')!.click();
    });

    expect(onPin).toHaveBeenCalledWith('conv-1', true);
  });

  it('已置顶的会话：按钮文案变为「取消置顶」，onPin 目标为 false', async () => {
    const onPin = vi.fn(async () => {});
    await render(
      baseProps({
        onPin,
        sessionConversations: [conv({ pinned: true })],
      }),
    );

    expect(container.querySelector('button[title="取消置顶"]')).not.toBeNull();
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="取消置顶"]')!.click();
    });
    expect(onPin).toHaveBeenCalledWith('conv-1', false);
  });

  it('归档按钮：onArchive 收到会话 id，且不弹确认（归档可恢复）', async () => {
    const onArchive = vi.fn(async () => {});
    const confirmSpy = vi.spyOn(window, 'confirm');
    await render(baseProps({ onArchive }));

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="归档会话（可恢复）"]')!.click();
    });

    expect(onArchive).toHaveBeenCalledWith('conv-1');
    expect(confirmSpy).not.toHaveBeenCalled();
    confirmSpy.mockRestore();
  });

  it('归档失败：展示后端原因（如任务正在运行），不抛未处理拒绝', async () => {
    const onArchive = vi.fn(async () => {
      throw new Error('该会话正在运行，请先停止任务再归档');
    });
    await render(baseProps({ onArchive }));

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="归档会话（可恢复）"]')!.click();
    });

    expect(container.querySelector('[role="alert"]')?.textContent).toBe(
      '该会话正在运行，请先停止任务再归档',
    );
  });

  it('已归档视图：进入即加载，列表可恢复，永久删除先确认', async () => {
    const onLoadArchived = vi.fn(async () => {});
    const onUnarchive = vi.fn(async () => {});
    const onDeletePermanently = vi.fn(async () => {});
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true);
    await render(
      baseProps({
        onLoadArchived,
        onUnarchive,
        onDeletePermanently,
        archivedConversations: [
          conv({
            id: 'conv-old',
            title: '旧会话',
            archivedAt: '2026-10-02T08:00:00.000Z',
          }),
        ],
      }),
    );

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="查看已归档会话"]')!.click();
    });
    expect(onLoadArchived).toHaveBeenCalledTimes(1);
    expect(container.textContent).toContain('旧会话');

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="恢复到会话列表"]')!.click();
    });
    expect(onUnarchive).toHaveBeenCalledWith('conv-old');

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="永久删除"]')!.click();
    });
    expect(confirmSpy).toHaveBeenCalledTimes(1);
    expect(onDeletePermanently).toHaveBeenCalledWith('conv-old');
    confirmSpy.mockRestore();
  });

  it('归档视图为空时展示空状态', async () => {
    await render(baseProps());
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[title="查看已归档会话"]')!.click();
    });
    expect(container.textContent).toContain('暂无归档会话');
  });

  it('关闭按钮走 onClose', async () => {
    const onClose = vi.fn();
    await render(baseProps({ onClose }));

    const closeButton = container.querySelector<HTMLButtonElement>('button[title="关闭"]')!;
    await act(async () => {
      closeButton.click();
    });

    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('历史抽屉动效', () => {
  const original = Element.prototype.animate;
  const plays: { element: Element; frames: Keyframe[]; animation: Animation; duration: number }[] = [];

  beforeEach(() => {
    plays.length = 0;
    Element.prototype.animate = function (frames, options) {
      const animation = { currentTime: 0, cancel: vi.fn(), onfinish: null } as unknown as Animation;
      const duration = typeof options === 'number' ? options : Number(options?.duration);
      plays.push({ element: this, frames: frames as Keyframe[], animation, duration });
      return animation;
    };
  });

  afterEach(() => {
    if (original) Element.prototype.animate = original;
    else delete (Element.prototype as Partial<Element>).animate;
    vi.unstubAllGlobals();
  });

  it('滑入一半关闭再重开，位置、速度和背景亮度接续，旧回调不能关闭新抽屉', async () => {
    const onEnd = vi.fn();
    const props = baseProps();
    await render(props);
    const [enter, shade] = plays;
    expect(enter.frames[0].transform).toBe('translateX(100%)');
    expect(enter.frames[enter.frames.length - 1].transform).toBe('translateX(0%)');
    enter.animation.currentTime = 50;
    shade.element.setAttribute('style', 'opacity: 0.4');
    await render({ ...props, presence: { ...presence, phase: 'exit', onAnimationEnd: onEnd } });
    const [, , exit, dim] = plays;
    expect(enter.animation.cancel).toHaveBeenCalled();
    expect(exit.frames[0].transform).toBe('translateX(60%)');
    expect(dim.frames[0].opacity).toBe(0.4);
    // 仍有向左的速度，先减速再转向。
    expect(Number(dim.frames[1].opacity)).toBeGreaterThan(0.4);
    expect(dim.frames[dim.frames.length - 1].opacity).toBe(0);
    exit.animation.currentTime = 90;
    dim.element.setAttribute('style', 'opacity: 0.25');
    await render(props);
    expect(plays[4].frames[0].transform).toBe('translateX(75%)');
    expect(plays[5].frames[0].opacity).toBe(0.25);
    expect(exit.animation.onfinish).toBeNull();
    expect(onEnd).not.toHaveBeenCalled();
  });

  it('双栏伸缩可以连续反向，不重播入场和遮罩，也不因结果刷新重新起步', async () => {
    const props = baseProps({ expanded: false });
    const wide = { ...props, expanded: true };
    await render(props);
    expect(plays).toHaveLength(2);
    await render(wide);
    await render({ ...wide, loading: true });
    expect(plays).toHaveLength(3);
    const expand = plays[2];
    expect(expand.frames[0].width).toBeDefined();

    function interrupt(play: (typeof plays)[number]) {
      const index = Math.floor(play.frames.length / 5);
      play.animation.currentTime = (index * play.duration) / (play.frames.length - 1);
      return play.frames[index].width;
    }
    const first = interrupt(expand);
    await render(props);
    const shrink = plays[3];
    expect(expand.animation.cancel).toHaveBeenCalledOnce();
    expect(shrink.frames[0].width).toBe(first);
    expect(shrink.frames[shrink.frames.length - 1].width).toBe(expand.frames[0].width);

    const second = interrupt(shrink);
    await render(wide);
    expect(shrink.animation.cancel).toHaveBeenCalledOnce();
    expect(plays[4].frames[0].width).toBe(second);
    expect(plays).toHaveLength(5);
  });

  it('减少动态效果时切换单双栏不播放宽度动画', async () => {
    vi.stubGlobal('matchMedia', () => ({ matches: true }));
    await render(baseProps({ expanded: true }));
    await render(baseProps({ expanded: false }));
    await render(baseProps({ expanded: true }));
    expect(plays).toHaveLength(2);
  });

  it('减少动态效果时只淡入淡出，完成退出后通知卸载', async () => {
    vi.stubGlobal('matchMedia', () => ({ matches: true }));
    const onEnd = vi.fn();
    await render(baseProps());
    expect(plays[0].frames).toEqual([{ opacity: 0 }, { opacity: 1 }]);
    plays[0].animation.currentTime = 120;
    await render(baseProps({ presence: { ...presence, phase: 'exit', onAnimationEnd: onEnd } }));
    expect(plays[2].frames).toEqual([{ opacity: 1 }, { opacity: 0 }]);
    const exit = plays[2].animation;
    exit.onfinish?.call(exit, new Event('finish') as AnimationPlaybackEvent);
    expect(onEnd).toHaveBeenCalledOnce();
  });
});
