import { useCallback, useSyncExternalStore } from 'react';
import type { UiRegistration } from '@/lib/pluginUi';
import { uiToken, type UiRegistry } from '@/lib/pluginUiRegistry';
import { parseResult } from './pluginViewModel';

interface Channel {
  version: number;
  output?: string;
  value?: unknown;
  listeners: Set<() => void>;
}

// 注册快照失效即丢弃整个缓存。只缓存成功的主动发布，不为单纯打开页面启动后台任务。
// 按原文长度限制保留量，超出后淘汰最早的结果，保留版本防止旧请求复活。
const MAX_CACHED_CHARS = 4 * 1024 * 1024;

function createCache() {
  const channels = new Map<string, Channel>();
  const stored = new Set<Channel>();
  let count = 0;
  let sequence = 0;
  function get(key: string) {
    let channel = channels.get(key);
    if (!channel) {
      channel = { version: 0, listeners: new Set() };
      channels.set(key, channel);
    }
    return channel;
  }
  function remove(channel: Channel) {
    stored.delete(channel);
    count -= channel.output?.length ?? 0;
    channel.output = undefined;
    channel.value = undefined;
  }
  function begin(key: string) {
    const channel = get(key);
    const request = ++sequence;
    return (output: string) => {
      if (request <= channel.version) return;
      channel.version = request;
      remove(channel);
      if (output && output.length <= MAX_CACHED_CHARS) {
        while (count + output.length > MAX_CACHED_CHARS) {
          const first = stored.values().next().value!;
          remove(first);
          first.listeners.forEach((listener) => listener());
        }
        stored.add(channel);
        count += output.length;
        channel.output = output;
      }
      channel.listeners.forEach((listener) => listener());
    };
  }
  return { get, begin };
}

const caches = new WeakMap<UiRegistry, ReturnType<typeof createCache>>();

export function widgetChannels(registry: UiRegistry, entry: UiRegistration) {
  if (!registry.byToken.has(uiToken(entry))) return;
  const prefix = entry.pluginId + ':' + entry.revision + ':';
  function cache() {
    let result = caches.get(registry);
    if (!result) {
      result = createCache();
      caches.set(registry, result);
    }
    return result;
  }
  return {
    begin(id: string) {
      return cache().begin(prefix + id);
    },
    subscribe(id: string, listener: () => void) {
      const channel = cache().get(prefix + id);
      channel.listeners.add(listener);
      return () => { channel.listeners.delete(listener); };
    },
    read(id: string) {
      const channel = cache().get(prefix + id);
      if (channel.output === undefined) return;
      if (channel.value === undefined) channel.value = parseResult(channel.output);
      return channel.value;
    },
  };
}

export type WidgetChannels = ReturnType<typeof widgetChannels>;

/** 共享状态仅用于原生控件的展示，不放进表单、模板、上下文和脚本。 */
export function useWidgetResult(channels: WidgetChannels, name?: string) {
  const watch = useCallback((listener: () => void) => {
    if (name && channels) return channels.subscribe(name, listener);
    return () => {};
  }, [name, channels]);
  const read = () => name && channels ? channels.read(name) : undefined;
  return useSyncExternalStore(watch, read, read);
}
