import { useState } from 'react';
import type { ProviderBinding } from '@/lib/localPlugins';
import type { MemorySettings } from '@/lib/types';

export const memoryProviderField = {
  label: 'Agent 使用的记忆库',
  description: '切换后立即生效。原有记忆会保留，不会自动导入新库。',
};

export const memoryModelHint = '供内置记忆库的后台复盘和整理助手使用。留空时跟随会话模型。';
// 这行也是桌面搜索索引，不能随当前分区显隐或加载状态变化。
export const reflectionHint = '仅在使用内置记忆库时生效，切回时沿用原设置。对话停下 10 分钟、连接断开或上下文压缩时，用记忆模型整理值得记住的内容。改动可在对话中撤销。每次会额外调用模型，计入该会话的用量。';
export const assistantTitle = '整理助手 · 内置记忆库';
export const manageTitle = '内置记忆管理';
export const emptyLibraryHint = '内置记忆库里还没有记录。可以点「新增」手动写，或让整理助手从以前的会话里补记。';

/** 服务选择立即生效，复盘偏好仍属于原设置草稿。切换、失效或读取失败都不能改写它。 */
export function useMemoryProviderSettings(settings: MemorySettings) {
  const [binding, setBinding] = useState<ProviderBinding | null>(null);
  const builtin = binding?.pluginId === null;
  return {
    setBinding,
    reflection: {
      checked: builtin && settings.autoReflect,
      disabled: !builtin || !settings.enabled,
      ariaLabel: '后台复盘',
    },
  };
}
