import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { createElement } from 'react';
import { PluginEntryIcon } from '@/components/plugins/PluginEntryIcon';
import type { PluginHost } from '@/lib/pluginHost';
import type { ContextMenuItem } from '@/components/ui/ContextMenu';
import { filePluginInfo } from './fileActionModel';

/** 目录树与右表共用 folder，目录路径和名称只留在宿主。 */
const folder = filePluginInfo('', true);

export function useFolderPluginItems(host?: PluginHost): ContextMenuItem[] {
  const entries = usePluginEntries('files.menu', folder.slotKey, folder.context, host);
  return entries.map((entry) => ({
    label: entry.label,
    icon: entry.contribution.icon && createElement(PluginEntryIcon, { entry, size: 14 }),
    description: `插件 · ${entry.pluginName}`,
    onClick: entry.open,
  }));
}
