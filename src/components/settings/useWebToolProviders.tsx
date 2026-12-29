import { useEffect, useReducer, useState } from 'react';
import Button from '@/components/ui/Button';
import { getErrorMessage } from '@/lib/errors';
import {
  pluginProviders,
  subscribePluginChanges,
  type ProviderBinding,
} from '@/lib/localPlugins';
import { PluginProviderReset } from './PluginProviderPicker';

interface Snapshot {
  bindings: ProviderBinding[];
  error?: string;
}

/** 两个工具共享本机选择。绑定即时生效，不写回可同步的内置方式、密钥或开关。 */
export function useWebToolProviders(active: boolean) {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [retry, refresh] = useReducer((n: number) => n + 1, 0);

  useEffect(() => {
    if (!active) {
      setSnapshot(null);
      return;
    }
    let generation = 0;
    const load = async () => {
      const id = ++generation;
      try {
        const bindings = await pluginProviders();
        if (id === generation) setSnapshot({ bindings });
      } catch (err) {
        if (id === generation) setSnapshot({ bindings: [], error: getErrorMessage(err) });
      }
    };
    void load();
    const unsubscribe = subscribePluginChanges(() => void load());
    return () => {
      ++generation;
      unsubscribe();
    };
  }, [active, retry]);

  const notice = (kind: 'webSearch' | 'webFetch') => {
    if (!active) return null;
    if (!snapshot) {
      return <p className="text-meta text-fg-secondary" role="status">正在读取本机服务…</p>;
    }
    const binding = snapshot.bindings.find((item) => item.kind === kind);
    if (binding?.pluginId === null) return null;
    if (!binding?.pluginId) {
      return (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p className="text-meta text-red-500 wrap-anywhere" role="alert">
            暂时无法确认本机使用的服务。{snapshot.error}
          </p>
          <Button variant="secondary" size="sm" className="hit-area" onClick={refresh}>重新读取</Button>
        </div>
      );
    }
    return (
      <div className="min-w-0 space-y-2 text-meta leading-relaxed text-fg-secondary wrap-anywhere">
        {binding.revision ? (
          <p className="text-body font-medium text-fg">
            当前使用插件「<bdi>{binding.name || binding.pluginId}</bdi>」
          </p>
        ) : (
          <p role="alert" className="font-medium text-amber-500">
            插件「<bdi>{binding.name || binding.pluginId}</bdi>」已失效。请在「本机插件」重新选择，或切回内置。
          </p>
        )}
        <p>内置配置已保留，切回后生效。插件不可用时不会自动切回。</p>
        <PluginProviderReset binding={binding} onConflict={refresh} />
      </div>
    );
  };
  return { search: notice('webSearch'), fetch: notice('webFetch') };
}
