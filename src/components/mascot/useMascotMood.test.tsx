// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { MASCOT_TIMING } from '@/lib/mascot/mood';
import type { AgentConversation, AgentTask } from '@/lib/types';
import { cleanupStreamState, flushLeftoverDeltas, handleTextDelta } from '@/stores/agentStreamHandlers';
import { useConversationStore } from '@/stores/conversationStore';
import { useInteractionStore } from '@/stores/interactionStore';
import { createDefaultStreamHandler } from '@/stores/storeStreamAdapter';
import { newTaskOutputEntry, useTaskStore } from '@/stores/taskStore';
import { useMascotMood } from './useMascotMood';

let root: Root;
let host: HTMLDivElement;

function Mood({ id }: { id: string | null }) {
  return <span>{useMascotMood(id).state}</span>;
}

function task(id: string, status: AgentTask['status'] = 'executing'): AgentTask {
  return { id, conversationId: id, status, sessionId: 's', prompt: '', mode: 'agent', createdAt: '2026-01-01' };
}

function conversation(id: string): AgentConversation {
  return { id, connectionId: 'server', title: id, createdAt: '2026-01-01', updatedAt: '2026-01-01' };
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  host = document.createElement('div');
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  for (const id of Object.keys(useTaskStore.getState().tasks)) cleanupStreamState(id);
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  useTaskStore.setState(useTaskStore.getInitialState(), true);
  useInteractionStore.setState(useInteractionStore.getInitialState(), true);
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('多任务流式写入消息与用量、父组件重绘时不再枚举未变化的两张表', () => {
  const ids = ['a', 'b', 'c'];
  const scans = { conversations: 0, tasks: 0 };
  const conversations = new Proxy(Object.fromEntries(ids.map(id => [id, conversation(id)])), {
    ownKeys(target) { scans.conversations++; return Reflect.ownKeys(target); },
  });
  const tasks = new Proxy(Object.fromEntries(ids.map(id => [id, task(id)])), {
    ownKeys(target) { scans.tasks++; return Reflect.ownKeys(target); },
  });
  useConversationStore.setState({ conversations, messages: {} });
  useTaskStore.setState({
    tasks,
    taskOutputByConversation: Object.fromEntries(ids.map(id => [id, newTaskOutputEntry(id)])),
  });
  const handler = createDefaultStreamHandler();
  const render = () => root.render(<Mood id="a" />);
  act(render);
  expect(host.textContent).toBe('running');
  scans.conversations = scans.tasks = 0;
  for (let frame = 0; frame < 60; frame++) {
    act(() => {
      for (const id of ids) {
        handleTextDelta(handler, id, id, 'loading', { type: 'textDelta', text: 'hello' });
        flushLeftoverDeltas(id);
      }
      render();
    });
  }
  for (const id of ids) {
    expect(useConversationStore.getState().messages[id][0].content).toBe('hello'.repeat(60));
    expect(useTaskStore.getState().taskOutputByConversation[id].live).toBeGreaterThan(0);
  }
  expect(useConversationStore.getState().conversations).toBe(conversations);
  expect(useTaskStore.getState().tasks).toBe(tasks);
  expect(scans).toEqual({ conversations: 0, tasks: 0 });
});

it('任务表不变时也能响应子对话挂接、前台交互和切换对话', () => {
  useTaskStore.setState({ tasks: { a: task('a', 'planning'), child: { ...task('child'), parentTaskId: 'a' } } });
  act(() => root.render(<Mood id="a" />));
  expect(host.textContent).toBe('thinking');
  act(() => { useConversationStore.getState().registerSubConversation('child', 'server', '', 'child', '', 'a'); });
  expect(host.textContent).toBe('running');
  for (const kind of ['approval', 'question'] as const) {
    act(() => useInteractionStore.setState({ currentInteraction: {
      type: 'interactionActive', interactionId: 'i', kind, taskId: 'child', sessionId: 's',
      conversationId: 'child', conversationTitle: 'child', queueLength: 1,
    } }));
    expect(host.textContent).toBe(kind === 'question' ? 'asking' : 'approval');
  }
  act(() => useConversationStore.setState({ conversations: {} }));
  expect(host.textContent).toBe('thinking');
  act(() => root.render(<Mood id="b" />));
  expect(host.textContent).toBe('idle');
  act(() => root.render(<Mood id="a" />));
  expect(host.textContent).toBe('thinking');
  act(() => useTaskStore.getState().updateTaskStatus('a', 'completed'));
  act(() => { vi.advanceTimersByTime(MASCOT_TIMING.leaveBusyAfterMs); });
  expect(host.textContent).toBe('done');
  act(() => root.render(<Mood id={null} />));
  expect(host.textContent).toBe('idle');
});
