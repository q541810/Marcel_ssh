import type { HostOperation } from './pluginHost';
import type assets from './pluginUiAssets.json';

/** 仅宿主解释的声明。插件无法取得 React、DOM、应用 store 或 IPC。 */
export type UiContext = Readonly<Record<string, string | number | boolean>>;
export type UiValues = Record<string, string | boolean>;
export type UiPresentation = 'dialog' | 'panel' | 'page' | 'float';
export type UiMode = 'add' | 'wrap' | 'replace';
export type UiState = keyof typeof assets.states;
export type UiIcon = keyof typeof assets.icons;
export interface UiThemeContribution {
  bg: string;
  card: string;
  textHeading: string;
  accent: string;
}

export type UiCell = string | number | boolean | null;
export type UiItem = string | { label: string; detail?: UiCell; value?: UiCell; children?: UiItem[] };
export type UiSample = number | { label: string; value: number };

/** 原位内容、频道和结构化状态仅展示，不能回填表单。 */
export type UiWidget = { label: string; path?: string } & (
  | { from?: 'source'; channel?: string; store?: never }
  | { from: 'store'; store: string; channel?: never; data?: never; field?: never; selectKey?: never }
) & (
  | { kind: 'list' | 'tree'; data?: UiItem[]; field?: string }
  | { kind: 'table'; data?: Record<string, UiCell>[]; columns: { label: string; key: string }[]; field?: string; selectKey?: string }
  | { kind: 'chart'; data?: UiSample[]; variant: 'line' | 'bar' }
);

export type UiSchema = Record<string, unknown>;
export interface UiComponentNode {
  kind: 'component';
  id: string;
  /** 省略时仅引用本包。跨包版本要求由宿主按本机选择核对。 */
  version?: string;
  props?: Record<string, unknown>;
  on?: Record<string, { field: string; path?: string }>;
  slots?: Record<string, UiNode>;
  fallback?: UiNode;
  store?: string;
  path?: string;
}

export type UiField = { id: string; label: string; shared?: string; emit?: string } & (
  | { kind: 'input'; placeholder?: string; initial?: string; multiline?: boolean }
  | { kind: 'toggle'; initial?: boolean }
  | { kind: 'select'; options: string[]; initial?: string }
);

export type UiNode =
  | UiWidget
  | UiField
  | UiComponentNode
  | { kind: 'outlet'; id: string; fallback?: UiNode }
  | { kind: 'emit'; label: string; event: string; value?: Record<string, unknown> }
  | { kind: 'stack' | 'row'; children: UiNode[] }
  | { kind: 'state'; signal: UiState }
  | { kind: 'title' | 'text' | 'badge' | 'code'; text: string }
  | { kind: 'shared'; key: string; label: string }
  | { kind: 'store'; key: string; label: string; path?: string }
  | { kind: 'button'; label: string; action: string; input?: string; publish?: string }
  | { kind: 'reset'; label: string }
  | { kind: 'host'; label: string; operation: HostOperation; input?: string; field?: string }
  | { kind: 'open'; label: string }
  | { kind: 'slot'; id: string }
  | { kind: 'pane'; id: string }
  | { kind: 'native'; id: string }
  | { kind: 'source'; path?: string; format?: 'text' | 'code' | 'badge' }
  | { kind: 'content' | 'output' }
  | { kind: 'progress'; label: string; value: string };

export interface UiWebPage {
  html: string;
  css?: string;
  script?: string;
  actions?: string[];
}

export interface UiContribution {
  id: string;
  slot: string;
  label: string;
  icon?: UiIcon;
  theme?: UiThemeContribution;
  platforms?: string[];
  mode?: UiMode;
  order?: number;
  key?: string;
  shortcut?: string;
  presentation?: UiPresentation;
  inline?: UiNode;
  view?: UiNode;
  web?: UiWebPage;
  /** 仅 ui.component 定义使用，不是可供直接打开的页面。 */
  version?: string;
  parameters?: UiSchema;
  events?: Record<string, UiSchema>;
  narrow?: UiNode;
}

export interface UiComponentBinding {
  id: string;
  pluginId: string;
  revision: string;
  selection: string;
  required: boolean;
}

/** 经过本机平台、修订及逐项授权检查的 UI 快照，无账号与设置。 */
export interface UiRegistration {
  pluginId: string;
  pluginName: string;
  revision: string;
  contribution: UiContribution;
  /** 仅含此使用方已确认、双方均已授权的跨包组件绑定。 */
  components?: UiComponentBinding[];
  /** 仅含本入口尚未连接的必需组件名。 */
  missingComponents?: string[];
  /** 仅本机已授权的会话卡片，宿主按来源、修订与卡片类型生成。 */
  cardRenderer?: string;
  /** 宿主只为本入口已声明和获准的状态挂载展示控件。 */
  states?: UiState[];
  /** 当前入口实际获准的宿主操作。旧版和未授权的入口上省略。 */
  hostOperations?: string[];
  /** 当前入口声明但未长期获准的可选操作。只允许由用户点击后临时申请。 */
  requestableOperations?: string[];
}

export interface UiEntry extends UiRegistration {
  id: string;
  label: string;
  shortcutLabel?: string;
  context: UiContext;
  open: () => void;
}

export function uiPermission(id: string) {
  return 'ui:' + id;
}

/** 只允许用户亲自操作的声明式字段联动。只读节点不能作为表单字段。 */
export function uiSharesChoices(item: UiContribution): boolean {
  function shares(node?: UiNode): boolean {
    if (!node) return false;
    if (node.kind === 'stack' || node.kind === 'row') {
      return Array.isArray(node.children) && node.children.some(shares);
    }
    return node.kind === 'shared' || ('shared' in node && !!node.shared);
  }
  return shares(item.inline) || shares(item.view);
}

/** 授权提示与原生展示共用入口实际引用的键。运行时不从表单、脚本或数据拼接键名。 */
export function uiStoreKeys(item: UiContribution): string[] {
  const keys = new Set<string>();
  function visit(node?: UiNode) {
    if (!node) return;
    if (node.kind === 'stack' || node.kind === 'row') {
      if (Array.isArray(node.children)) node.children.forEach(visit);
    } else if (node.kind === 'component') {
      if (typeof node.store === 'string') keys.add(node.store);
      if (node.slots) Object.values(node.slots).forEach(visit);
      visit(node.fallback);
    } else if (node.kind === 'store' && typeof node.key === 'string') keys.add(node.key);
    else if ('from' in node && node.from === 'store' && typeof node.store === 'string') keys.add(node.store);
  }
  visit(item.inline);
  visit(item.view);
  return [...keys];
}

const platforms = new Map([
  ['windows', 'Windows'], ['android', 'Android'], ['macos', 'macOS'], ['linux', 'Linux'], ['ios', 'iOS'],
]);

export function uiPlatformName(name: string) {
  return platforms.get(name) ?? name;
}

/** 原生包按宿主平台过滤。预览、测试和未注入目标的开发环境采用各自默认平台。 */
export function pluginPlatform(mobile: boolean): string {
  return import.meta.env.TAURI_ENV_PLATFORM || import.meta.env.TAURI_PLATFORM ||
    (mobile ? 'android' : 'windows');
}
