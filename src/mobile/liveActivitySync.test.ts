import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as activity from '@/lib/liveActivity';
import type { LiveActivityContent } from '@/lib/liveActivity';
import * as bridge from '@/lib/mobileBridge';
import { useConversationStore } from '@/stores/conversationStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useTaskStore } from '@/stores/taskStore';
import {
  HEARTBEAT_MS,
  MIN_INTERVAL_MS,
  initLiveActivitySync,
  startLiveActivitySync,
  stopLiveActivitySyncForTests,
} from './liveActivitySync';

const running = (text = '正在干活'): LiveActivityContent => ({
  kind: 'running',
  chip: '运行中',
  title: 'T',
  text,
  since: 1,
});

function setup(initial: LiveActivityContent | null) {
  let value = initial;
  let notify: () => void = () => {};
  const push = vi.fn();
  const clear = vi.fn();
  const stop = startLiveActivitySync({
    current: () => value,
    subscribe: (cb) => {
      notify = cb;
      return () => {};
    },
    push,
    clear,
  });
  return {
    push,
    clear,
    stop,
    set(v: LiveActivityContent | null) {
      value = v;
      notify();
    },
  };
}

describe('startLiveActivitySync', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-06T10:00:00Z'));
  });
  afterEach(() => vi.useRealTimers());

  it('启动时有内容就推一次', () => {
    const s = setup(running());
    expect(s.push).toHaveBeenCalledTimes(1);
    s.stop();
  });

  it('启动时没内容什么都不做', () => {
    const s = setup(null);
    expect(s.push).not.toHaveBeenCalled();
    expect(s.clear).not.toHaveBeenCalled();
    s.stop();
  });

  it('内容没变不重推', () => {
    const s = setup(running());
    vi.advanceTimersByTime(MIN_INTERVAL_MS + 1);
    s.set(running());
    expect(s.push).toHaveBeenCalledTimes(1);
    s.stop();
  });

  it('间隔内的变化合并成最后一个，到点才推', () => {
    const s = setup(running());
    s.set(running('A'));
    s.set(running('B'));
    expect(s.push).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(MIN_INTERVAL_MS);
    expect(s.push).toHaveBeenCalledTimes(2);
    expect(s.push).toHaveBeenLastCalledWith(running('B'));
    s.stop();
  });

  it('任务结束立刻撤岛，不等间隔，也丢掉排队中的推送', () => {
    const s = setup(running());
    s.set(running('A'));
    s.set(null);
    expect(s.clear).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(MIN_INTERVAL_MS * 2);
    expect(s.push).toHaveBeenCalledTimes(1);
    s.stop();
  });

  it('有内容时周期性重推，防原生超时把岛收掉', () => {
    const s = setup(running());
    vi.advanceTimersByTime(HEARTBEAT_MS);
    expect(s.push).toHaveBeenCalledTimes(2);
    s.stop();
  });

  it('没内容时不重推', () => {
    const s = setup(null);
    vi.advanceTimersByTime(HEARTBEAT_MS * 2);
    expect(s.push).not.toHaveBeenCalled();
    s.stop();
  });

  it('停止时撤岛并不再响应', () => {
    const s = setup(running());
    s.stop();
    expect(s.clear).toHaveBeenCalledTimes(1);
    s.set(running('X'));
    vi.advanceTimersByTime(MIN_INTERVAL_MS * 2);
    expect(s.push).toHaveBeenCalledTimes(1);
  });
});

describe('initLiveActivitySync', () => {
  const createdAt = '2026-11-06T10:00:00Z';
  const conversation = {
    id: 'c',
    connectionId: 'host',
    createdAt,
    updatedAt: createdAt,
    title: '原题',
  };
  const task = {
    id: 't',
    sessionId: 's',
    conversationId: 'c',
    prompt: '',
    createdAt,
    mode: 'agent',
    status: 'executing',
  } as const;

  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date(createdAt));
    vi.spyOn(bridge, 'isAndroidBridgeAvailable').mockReturnValue(true);
    vi.spyOn(bridge, 'setLiveActivity').mockImplementation(() => {});
    vi.spyOn(bridge, 'clearLiveActivity').mockImplementation(() => {});
    useTaskStore.setState({
      tasks: { t: task },
      taskOutputByConversation: { c: { base: 0, settled: 0, live: 0 } },
    });
    useConversationStore.setState({ conversations: { c: conversation } });
  });

  afterEach(() => {
    stopLiveActivitySyncForTests();
    useTaskStore.setState(useTaskStore.getInitialState(), true);
    useConversationStore.setState(useConversationStore.getInitialState(), true);
    useSettingsStore.setState(useSettingsStore.getInitialState(), true);
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it('不读取无任务的历史标题，流式输出和无关设置不触发重算', () => {
    const readTitle = vi.fn(() => '历史');
    useConversationStore.setState({
      conversations: {
        c: conversation,
        old: {
          ...conversation,
          id: 'old',
          get title() {
            return readTitle();
          },
        },
      },
    });
    const compute = vi.spyOn(activity, 'liveActivityOf');
    initLiveActivitySync();
    useTaskStore.getState().recordOutputTokens('c', 8);
    useConversationStore
      .getState()
      .updateConversationMessages('c', () => [
        { id: 'a', role: 'assistant', content: '正文', timestamp: createdAt },
      ]);
    useSettingsStore.setState(({ settings }) => ({ settings: { ...settings, fontSize: 18 } }));
    expect(compute).toHaveBeenCalledTimes(1);
    expect(readTitle).not.toHaveBeenCalled();
    expect(bridge.setLiveActivity).toHaveBeenCalledWith(expect.objectContaining({ title: '原题' }));
  });

  it('改名和审批状态按原间隔推送，关闭开关或任务结束立即撤掉', () => {
    const toggle = (liveActivityEnabled: boolean) =>
      useSettingsStore.setState(({ settings }) => ({
        settings: {
          ...settings,
          mobileNotificationSettings: {
            ...settings.mobileNotificationSettings,
            liveActivityEnabled,
          },
        },
      }));
    initLiveActivitySync();
    useConversationStore.setState({ conversations: { c: { ...conversation, title: '新题' } } });
    vi.advanceTimersByTime(MIN_INTERVAL_MS);
    expect(bridge.setLiveActivity).toHaveBeenLastCalledWith(
      expect.objectContaining({ title: '新题' }),
    );
    useTaskStore.setState({ tasks: { t: { ...task, status: 'waiting_approval' } } });
    vi.advanceTimersByTime(MIN_INTERVAL_MS);
    expect(bridge.setLiveActivity).toHaveBeenLastCalledWith(
      expect.objectContaining({ kind: 'waiting' }),
    );
    toggle(false);
    expect(bridge.clearLiveActivity).toHaveBeenCalledTimes(1);
    toggle(true);
    vi.advanceTimersByTime(MIN_INTERVAL_MS);
    expect(bridge.setLiveActivity).toHaveBeenCalledTimes(4);
    useTaskStore.setState({ tasks: { t: { ...task, status: 'failed' } } });
    expect(bridge.clearLiveActivity).toHaveBeenCalledTimes(2);
  });
});
