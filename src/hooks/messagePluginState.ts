import {
  createContext, useCallback, useContext, useMemo, useRef, useState,
  type Dispatch, type SetStateAction,
} from 'react';
import { MessageViewIdContext, type MessageViewCache } from './messageViewState';
import { useIsomorphicLayoutEffect } from './useStickyFollow';

type Field = 'values' | 'output' | 'stale' | 'feedback';
type RecordFields = Partial<Record<Field, unknown>>;

// 仅限制滚出屏幕后能还原的临时状态，不截断表单、不限制提交。按入口一起淘汰，
// 避免只恢复旧结果却丢掉相应的输入或过期标记。字符预算容纳一份最大输入和输出。
const MAX_VIEWS = 64;
const MAX_CHARS = 2 * 1024 * 1024;

// 表单、结果和操作提示仅有一层字符串字段，避免每次按键序列化整份结果。
function characters(values: RecordFields) {
  let length = 0;
  for (const value of Object.values(values)) {
    if (value && typeof value === 'object') {
      for (const item of Object.values(value)) {
        if (typeof item === 'string') length += item.length;
      }
    }
  }
  return length;
}

/** 与原生展开状态共用列表私有缓存。旁表仅记录淘汰顺序与大小，不持有表单或结果。 */
export function createMessagePluginCache(cache: MessageViewCache) {
  const recent = new Map<string, { id: string; scope: string; chars: number }>();
  let total = 0;
  let live: ReadonlyMap<string, unknown> | undefined;
  const active = (scope: string) => scope.split('/').every((token) => live?.has(token) ?? true);
  const field = (scope: string) => 'plugin:' + scope;
  function drop(key: string) {
    const entry = recent.get(key);
    if (!entry) return;
    total -= entry.chars;
    recent.delete(key);
    const fields = cache.get(entry.id);
    fields?.delete(field(entry.scope));
    if (fields?.size === 0) cache.delete(entry.id);
  }
  function read(id: string, scope: string) {
    return cache.get(id)?.get(field(scope)) as RecordFields | undefined;
  }
  return {
    read,
    write(id: string, scope: string, name: Field, value: unknown) {
      // 撤权的提交与请求清理之间，也不接受旧回包。
      if (!active(scope)) return;
      const previous = read(id, scope);
      if (value == null && previous?.[name] == null) return;
      const key = JSON.stringify([id, scope]);
      const values = { ...previous };
      if (value == null) delete values[name];
      else values[name] = value;
      drop(key);
      if (!Object.keys(values).length) return;
      const chars = characters(values);
      if (chars > MAX_CHARS) return;
      while (total + chars > MAX_CHARS || recent.size >= MAX_VIEWS) {
        drop(recent.keys().next().value!);
      }
      const fields = cache.get(id) ?? new Map<string, unknown>();
      fields.set(field(scope), values);
      cache.set(id, fields);
      recent.set(key, { id, scope, chars });
      total += chars;
    },
    prune(tokens: ReadonlyMap<string, unknown>) {
      live = tokens;
      for (const [key, { id, scope }] of recent) {
        if (!read(id, scope) || !active(scope)) drop(key);
      }
    },
  };
}

type PluginViews = ReturnType<typeof createMessagePluginCache> & { hold: (id: string) => () => void };
export const MessagePluginContext = createContext<PluginViews | null>(null);

/** 一行可以有多个插件操作并行，最后一次收尾后才允许虚拟列表回收这一行。 */
export function useMessagePluginHost(cache: MessageViewCache) {
  const [running, setRunning] = useState<ReadonlyMap<string, number>>(() => new Map());
  const views = useMemo(() => ({
    ...createMessagePluginCache(cache),
    hold(id: string) {
      function count(delta: number) {
        setRunning((previous) => {
          const next = new Map(previous);
          const n = (previous.get(id) ?? 0) + delta;
          if (n > 0) next.set(id, n);
          else next.delete(id);
          return next;
        });
      }
      count(1);
      return () => count(-1);
    },
  }), [cache]);
  return { running, views };
}

export function useMessagePluginRun(busy: boolean) {
  const views = useContext(MessagePluginContext);
  const id = useContext(MessageViewIdContext);
  useIsomorphicLayoutEffect(() => {
    if (busy && id && views) return views.hold(id);
  }, [busy, id, views]);
}

/** 插件修订和父入口路径构成 scope，切换入口时渲染器随 key 重挂。独立页面只用 React 状态。 */
export function useMessagePluginState<T>(
  scope: string | undefined, field: Field, initial: T,
): [T, Dispatch<SetStateAction<T>>] {
  const views = useContext(MessagePluginContext);
  const id = useContext(MessageViewIdContext);
  const [value, setValue] = useState<T>(() => {
    const saved = id && scope ? views?.read(id, scope) : undefined;
    return saved && field in saved ? saved[field] as T : initial;
  });
  const current = useRef(value);
  current.current = value;
  const update = useCallback((action: SetStateAction<T>) => {
    const next = typeof action === 'function'
      ? (action as (previous: T) => T)(current.current)
      : action;
    current.current = next;
    if (id && scope) views?.write(id, scope, field, next);
    setValue(next);
  }, [views, id, scope, field]);
  return [value, id && scope && views ? update : setValue];
}
