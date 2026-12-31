import type { UiRegistration } from './pluginUi';

/** 声明保留平台无关的 Mod，键帽和实际匹配再映射到同一平台。 */
export function formatPluginShortcut(shortcut: string, platform: string): string {
  if (platform === 'macos') {
    return shortcut.replace('Mod+', '⌘').replace('Alt+', '⌥').replace('Shift+', '⇧');
  }
  return shortcut.replace('Mod+', 'Ctrl+');
}

// Agent 和设置会响应带其他修饰键的查找。常用编辑、窗口和浏览器组合也留给原处理方。
function reserved(key: string, platform: string) {
  if (key.startsWith('Mod+') && key.endsWith('+F')) return true;
  if (/^Mod\+[ACVXYZ]$/.test(key)) return true; // 全选、剪贴板、撤销与重做
  if (/^Mod\+[0-9DEGHJKLNOPQRSTUW]$/.test(key)) return true; // 常用导航和窗口操作
  if (/^Mod\+Shift\+[ABCDIJNORTVWZ]$/.test(key)) return true;
  if (platform === 'macos') return /^(Mod\+M|Mod\+Alt\+[DHIMQUW]|Mod\+Shift\+[345Q])$/.test(key);
  return /^Alt\+[DEF]$/.test(key);
}

/** 使用本机已授权的完整快照。撞键时所有同键入口均保留点击，谁也不截获该键。 */
export function activePluginShortcuts(entries: readonly UiRegistration[], platform: string) {
  const result = new Map<string, UiRegistration>();
  if (platform !== 'windows' && platform !== 'linux' && platform !== 'macos') return result;
  const conflicts = new Set<string>();
  for (const entry of entries) {
    const { slot, shortcut, key, view, web, platforms } = entry.contribution;
    if (!slot.startsWith('app.') || key != null || (!view && !web) ||
        (platforms && !platforms.includes(platform)) || !shortcut ||
        !/^(?:Mod\+(?:Alt\+)?|Alt\+)(?:Shift\+)?[A-Z0-9]$/.test(shortcut) ||
        reserved(shortcut, platform) || conflicts.has(shortcut)) continue;
    if (result.has(shortcut)) {
      result.delete(shortcut);
      conflicts.add(shortcut);
    } else {
      result.set(shortcut, entry);
    }
  }
  return result;
}

/** 识别键位，不消费按键。长按、输入法候选和 AltGr 均由原控件处理。 */
export function pluginShortcutKey(event: KeyboardEvent, platform: string): string | null {
  if (event.defaultPrevented || event.repeat || event.isComposing ||
      event.getModifierState('AltGraph') || event.keyCode === 229 ||
      event.key === 'Dead' || event.key === 'Process') return null;
  const mac = platform === 'macos';
  const mod = mac ? event.metaKey : event.ctrlKey;
  if ((mac ? event.ctrlKey : event.metaKey) || (!mod && !event.altKey)) return null;
  // 优先使用布局实际字符。Shift+数字及部分 Option 组合会生成符号，按键位还原。
  const key = /^[a-zA-Z0-9]$/.test(event.key)
    ? event.key.toUpperCase()
    : /^(?:Key[A-Z]|Digit[0-9])$/.test(event.code) ? event.code.slice(-1) : '';
  if (!key || (event.altKey && event.code.startsWith('Numpad'))) return null;
  return (mod ? 'Mod+' : '') + (event.altKey ? 'Alt+' : '') + (event.shiftKey ? 'Shift+' : '') + key;
}
