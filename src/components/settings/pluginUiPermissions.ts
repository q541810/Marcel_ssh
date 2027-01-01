import { pluginActionOptions, type PluginManifest } from '@/lib/localPlugins';
import { hostOperationLabels, supportsHostOperationAt } from '@/lib/pluginHost';
import { uiPermission, uiPlatformName, type UiContribution, type UiNode } from '@/lib/pluginUi';
import slots from '@/lib/pluginUiSlots.json';
import assets from '@/lib/pluginUiAssets.json';

export function uiPlatforms(names: string[]) {
  return names.map(uiPlatformName).join('、');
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
  if (slot === 'ui.component') return '可复用组件';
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

function visitButtons(item: UiContribution, callback: (node: UiNode) => void) {
  const visit = (node?: UiNode) => {
    if (!node) return;
    callback(node);
    if (node.kind === 'component') Object.values(node.slots ?? {}).forEach(visit);
    if (node.kind === 'component' || node.kind === 'outlet') visit(node.fallback);
    // 回退版本的内容在提交前才由宿主重新校验。
    if ((node.kind === 'row' || node.kind === 'stack') && Array.isArray(node.children)) {
      node.children.forEach(visit);
    }
  };
  visit(item.inline);
  visit(item.view);
  visit(item.narrow);
}

export function uiActions(item: UiContribution, manifest: PluginManifest) {
  const ids = new Set(item.web?.actions);
  visitButtons(item, (node) => {
    if (node.kind === 'button') ids.add(node.action);
  });
  return ids.size ? pluginActionOptions(manifest).filter(({ value }) => ids.has(value)) : [];
}

const hostLabels = new Map<string, string>(Object.entries(hostOperationLabels));
const stateLabels = new Map<string, string>(Object.entries(assets.states));

/** 分享同一操作权限的多个入口中至少有一个适配本机。预留权限和页面脚本都不算入口。 */
export function pluginHostPermissions(ui: ReturnType<typeof pluginUiPermissions>) {
  const result = new Map<string, { label: string; supported: boolean; entries: Set<string> }>();
  for (const { item, supported } of ui.values()) {
    visitButtons(item, (node) => {
      if (node.kind !== 'host' && node.kind !== 'state') return;
      const label = node.kind === 'state' ? stateLabels.get(node.signal) : hostLabels.get(node.operation);
      if (!label) return;
      const id = node.kind === 'state' ? 'state:' + node.signal : 'host:' + node.operation;
      const info = result.get(id) ?? { label, supported: false, entries: new Set<string>() };
      if (supported && (node.kind === 'state' || supportsHostOperationAt(item.slot, node.operation))) {
        info.supported = true;
        info.entries.add(item.label);
      }
      result.set(id, info);
    });
  }
  return result;
}
