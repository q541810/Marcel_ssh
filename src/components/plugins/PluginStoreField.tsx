import { useContext, type ReactNode } from 'react';
import type { UiRegistration } from '@/lib/pluginUi';
import { usePluginStore } from './pluginStoreReader';
import { PluginUiRuntime } from './pluginUiRuntime';
import { readPointer } from './pluginViewModel';

interface Props {
  entry?: UiRegistration;
  name: string;
  path?: string;
  label: string;
  className?: string;
  children?: (value: unknown) => ReactNode;
}

// 同一状态可以同时出现在多条消息里。JSON 只展开一次，快照释放后一起回收。
const formatted = new WeakMap<object, string>();
function display(value: unknown) {
  if (value === null || typeof value !== 'object') return value === '' ? '空' : String(value);
  const cached = formatted.get(value);
  if (cached !== undefined) return cached;
  const text = JSON.stringify(value);
  formatted.set(value, text);
  return text;
}

/** 数据只交给原生只读展示，不写入表单、动作回执、脚本或子位置。 */
export function PluginStoreField({ entry, name, path, label, className, children }: Props) {
  const { registry } = useContext(PluginUiRuntime);
  const { state, retry } = usePluginStore(registry, entry, name);
  if (!entry) return null;
  function status(message: string, recover?: () => void) {
    return (
      <span role="status" className="inline-flex min-w-0 max-w-full items-center gap-1 text-meta text-fg-secondary">
        <span className="truncate"><bdi>{label}</bdi> · {message}</span>
        {recover && (
          <button type="button" className="focus-ring hit-area pressable shrink-0 rounded-md px-1.5 py-1 text-indigo-400 hover:bg-fill"
            aria-label={'重新读取' + label} onClick={(event) => { event.stopPropagation(); recover(); }}>
            重试
          </button>
        )}
      </span>
    );
  }
  if (state.status === 'loading') return status('读取中…');
  if (state.status === 'error') return status(state.message, retry);
  if (!state.result.exists) return status('未设置');
  const value = readPointer(state.result.value, path);
  if (value === undefined) return status('未找到字段');
  if (children) return children(value);
  return (
    <span className={className}>
      <span className="text-fg-secondary">{label} </span><bdi>{display(value)}</bdi>
    </span>
  );
}
