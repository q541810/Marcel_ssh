import { useCallback, useState } from 'react';
import type { InstalledPlugin, ProviderBinding } from '@/lib/localPlugins';
import type { PluginMemoryTarget } from '@/lib/memoryApi';
import type { MemorySettings } from '@/lib/types';
import { useMemoryAssistantStore } from '@/stores/memoryAssistantStore';

export const memoryProviderField = {
  label: '默认记忆库',
  description: '切换立即生效，原有记忆不会自动导入新库。对话可以在插件组合中另选记忆库。',
};

export const memoryModelHint = '供后台复盘和整理助手使用。留空时跟随会话模型。';
// 桌面搜索依赖静态说明，不随授权变化重建索引。
export const reflectionHint = '控制所有对话。停下 10 分钟、断开连接或压缩上下文时，用记忆模型提炼经验，写入各对话所用的记忆库。额外调用计入会话用量。关闭长期记忆时暂停。';
export const mcpHint = 'Claude Code、ZCode 等通过 MCP 访问本机所选记忆库。默认只读。';
export const subagentHint = 'remote_subagent 可读取目标机器的重点记忆并按需搜索，默认可读写。';
export const manageTitle = '内置记忆管理';

export interface MemoryWorkspaceSource {
  binding: ProviderBinding;
  name: string;
  /** 只有选择有效、已授权管理的插件才会有此目标。 */
  target?: PluginMemoryTarget;
  reflection: boolean;
  external: boolean;
  issue?: string;
}

/** 复用插件选择器同一次读取的绑定和实际授权，不单独读取密钥链。 */
export function useMemorySource() {
  const [current, setCurrent] = useState<MemoryWorkspaceSource | null>(null);
  const [error, setError] = useState('');
  const onResolved = useCallback((binding: ProviderBinding | null, plugin?: InstalledPlugin, failure?: string) => {
    setError(failure ?? '');
    if (!binding) {
      setCurrent(null);
      return;
    }
    useMemoryAssistantStore.getState().useTarget(binding);
    const { pluginId, revision, selection } = binding;
    const name = binding.name || pluginId || '内置记忆库';
    const authorized = (grant: string) => !pluginId || !!plugin?.grants.includes(grant);
    const target = pluginId && revision && authorized('memory.manage') ? { selection, revision } : undefined;
    const issue = !pluginId || target ? undefined : !plugin
      ? failure || '原记忆插件已失效，请重新选择记忆库。'
      : '此插件未开放记忆管理，无法使用整理助手或复制内置记忆。';
    setCurrent({
      binding, name, target, issue,
      reflection: authorized('memory.reflect'),
      external: authorized('memory.external'),
    });
  }, []);
  return { current, error, onResolved };
}

export type MemorySource = ReturnType<typeof useMemorySource>;

/** 切换、失效或读取失败都不能改写用户保存的复盘与外部访问偏好。 */
export function memoryProviderSettings(settings: MemorySettings, source: MemoryWorkspaceSource | null) {
  const notice = source?.binding.pluginId ? [
    source.reflection ? '复盘只向记忆插件提交提炼后的记忆。'
      : '仅使用此插件的对话无法复盘，选用其他记忆库的对话仍按全局开关执行。',
    !source.external && '此插件暂不供外部 MCP 和远程子 Agent 使用。',
    (source.reflection || source.target || source.external) && '插件写入不能从内置操作记录撤销。',
    source.binding.revision && (!source.reflection || !source.external) && '可到「本机插件」检查授权。',
  ].filter(Boolean).join('') : '';
  return {
    notice,
    external: {
      disabled: !settings.enabled || !source?.external,
      plugin: !!source?.binding.pluginId,
    },
    reflection: {
      checked: settings.autoReflect,
      ariaLabel: '后台复盘',
    },
  };
}
