import operations from './pluginHostOperations.json';
import type { UiRegistration } from './pluginUi';
import slots from './pluginUiSlots.json';

export type HostOperation = keyof typeof operations;

export const hostOperationLabels = Object.fromEntries(
  Object.entries(operations).map(([key, spec]) => [key, spec.label]),
) as Record<HostOperation, string>;

const targets = new Map<string, string[]>(
  Object.entries(slots).map(([slot, spec]) => [slot, 'targets' in spec ? spec.targets : []]),
);

export function isLocalHostOperation(operation: HostOperation) {
  return operations[operation]?.target === 'local';
}

/** 与安装检查使用同一份目录。实际选区、任务等临时状态仍由当前目标判断。 */
export function supportsHostOperationAt(slot: string, operation: HostOperation) {
  return isLocalHostOperation(operation) || targets.get(slot)?.includes(operations[operation]?.target) === true;
}

/** 只在可信宿主内部流转。异步选择完成后、实际提交前再核对来源和授权。 */
export interface HostRequest {
  /** 宿主一次性操作凭证。绝不传入 actionInput、模板或自定义页面。 */
  permit?: string;
  input: string;
  signal: AbortSignal;
  entry: UiRegistration;
  verify: () => Promise<void>;
  /** 远程改名已经成功，即将刷新旧路径。不能再用旧文件是否存在来判断是否取消。 */
  onRenamed?: () => void;
}

/** key 区分同一入口的不同目标，不能用作鉴权凭据，也不作为插件模板数据。 */
export interface PluginHost {
  key: string;
  /** 仅供同一连接代次下的对话表单恢复用户选择，不用于操作、审批或插件输入。 */
  choiceScope?: string;
  /** 供宿主复核调用目标的实际对话或连接，不随插件输入变化。 */
  scopeId?: string;
  /** 由操作所属的会话或文件面板维护，不随临时菜单卸载。 */
  signal?: AbortSignal;
  /** 仅用于原生确认中的目标展示，不交给插件。 */
  target?: string | ((operation: HostOperation) => string | undefined);
  /** 用户确认时捕获任务或草稿版本，在真正执行前检查变化。 */
  guard?: (operation: HostOperation) => () => void;
  /** 由实际数据源生成的分享预览，不能采用插件给的描述代替。 */
  preview?: (operation: HostOperation) => string | undefined;
  /** 需要异步确认的目标先固定选择，执行时按同一份快照复核。 */
  prepare?: (operation: HostOperation, signal: AbortSignal, entry: UiRegistration, permit?: string, input?: string) => Promise<{
    target: string;
    /** 宿主预检固定的模型选择。仅供本次请求核对调用次数，不交给插件。 */
    modelSelection?: string;
    perform: (request: HostRequest) => string | Promise<string>;
  } | undefined>;
  /** chat.create 仅供明确选择目标的主动请求，不会变成可在表单上声明的按钮。 */
  actions: Partial<Record<HostOperation | 'chat.create', (request: HostRequest) => string | Promise<string>>>;
}
