import { pluginActionOptions, type PluginManifest } from '@/lib/localPlugins';
import { uiPermission, type UiContribution, type UiNode } from '@/lib/pluginUi';
import slots from '@/lib/pluginUiSlots.json';

const platforms = new Map([
  ['windows', 'Windows'], ['android', 'Android'], ['macos', 'macOS'], ['linux', 'Linux'], ['ios', 'iOS'],
]);

export function uiPlatforms(names: string[]) {
  return names.map((name) => platforms.get(name) ?? name).join('、');
}

/** 回退、已有授权和新安装都按目标包筛选。旧包预留同名权限不能直接变成可选入口。 */
export function pluginUiPermissions(manifest: PluginManifest, platform: string) {
  return new Map((manifest.ui ?? []).map((item) => [
    uiPermission(item.id),
    {
      item,
      supported: manifest.platforms.includes(platform) && (!item.platforms || item.platforms.includes(platform)),
    },
  ]));
}

export function uiPosition({ slot, mode, key }: UiContribution) {
  const [, plugin, target] = slot.split(':');
  const location = slot.startsWith('plugin:')
    ? `插件「${plugin}」中的「${target}」`
    : slots[slot as keyof typeof slots]?.label ?? slot;
  const where = mode === 'replace' ? '替换' + location : mode === 'wrap' ? '扩展' + location : location;
  if (!key) return where;
  const match = slot.startsWith('agent.message.') ? (key === 'user' ? '用户' : '助手')
    : slot.startsWith('files.') ? (key === 'folder' ? '文件夹' : '.' + key) : key;
  return `${where}（${match}）`;
}

export function uiActions(item: UiContribution, manifest: PluginManifest) {
  const ids = new Set(item.web?.actions);
  const visit = (node?: UiNode) => {
    if (node?.kind === 'button') ids.add(node.action);
    // 回退版本的内容在提交前才由宿主重新校验。
    if ((node?.kind === 'row' || node?.kind === 'stack') && Array.isArray(node.children)) {
      node.children.forEach(visit);
    }
  };
  visit(item.inline);
  visit(item.view);
  return ids.size ? pluginActionOptions(manifest).filter(({ value }) => ids.has(value)) : [];
}
