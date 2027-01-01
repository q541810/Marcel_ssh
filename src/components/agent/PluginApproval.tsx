import { Plug } from 'lucide-react';
import { memo } from 'react';
import { PluginQueryDisclosure } from '@/components/plugins/PluginQueryDisclosure';
import { routeCanSend, routeMayWrite, type PluginRouteSnapshot } from '@/lib/pluginNetwork';
import { serviceLabels, type ServiceOperation } from '@/lib/pluginServices';
import {
  isLocalExecutionTool, isPluginApproval, isWorkflowApproval,
  toolLabel, toolSpec, toolTargetHost, workflowApprovalTitles,
} from '@/lib/toolCatalog';
import type { ToolCallInfo } from '@/lib/types';
import { ApprovalTarget } from './ApprovalTarget';
import { PluginRouteApproval } from './PluginRouteApproval';
import { continuationApproval, HIDDEN_FORMATTING, singleLine } from './pluginApprovalLabels';

type PluginApprovalMetadata = {
  kind: 'pluginApproval';
  pluginId: string;
  pluginName: string;
  pluginVersion: string;
  toolId: string;
  toolName: string;
  routes: PluginRouteSnapshot[];
  serviceRequests?: ServiceOperation[];
  storage: boolean;
  filesRead: boolean;
  filesWrite: boolean;
  handoff?: 'data' | 'files';
};

function visibleJson(raw: string) {
  // JSON 不自动转义双向排版控制符，原样显示会重排后面的字段和值。
  return raw.replace(
    HIDDEN_FORMATTING,
    (char) => '\\u' + char.charCodeAt(0).toString(16).padStart(4, '0'),
  );
}

function isRole(value: unknown): value is { name: string; instructions: string; tools: string[] } {
  if (!value || typeof value !== 'object') return false;
  const role = value as Record<string, unknown>;
  return singleLine(role.name) && typeof role.instructions === 'string' &&
    !!role.instructions.trim() && role.instructions.search(HIDDEN_FORMATTING) === -1 &&
    Array.isArray(role.tools) && role.tools.every(singleLine);
}

function TeamStep({ value }: { value: unknown }) {
  if (!value || typeof value !== 'object') return null;
  const { position, total, priority, stopOn } = value as Record<string, unknown>;
  if (typeof position !== 'number' || typeof total !== 'number' || typeof priority !== 'number' ||
      ![position, total, priority].every(Number.isSafeInteger) || position < 1 || total < position) return null;
  const stop = stopOn === 'success' ? '成功后结束队列。'
    : stopOn === 'failure' ? '失败后结束队列。'
      : stopOn === 'never' ? '失败后仍可能申请下一项。' : '';
  return (
    <div className="space-y-1 text-meta leading-relaxed">
      <p className="text-fg">团队任务 {position}/{total} · 优先级 {priority}</p>
      <p className="text-fg-secondary">
        仅批准当前任务。{total > position ? <>余下 {total - position} 项会逐次询问。{stop}</> : '这是最后一项。'}
      </p>
    </div>
  );
}

function delegatedModeNotice(mode: unknown, tools?: string[]) {
  const commands = tools?.some((tool) => toolSpec(tool)?.payload === 'command') ?? true;
  if (mode === 'plan') {
    return commands ? '以 Plan 模式调研，仍可按设置运行命令。' : '以 Plan 模式调研。';
  }
  const edits = tools?.some((tool) => toolSpec(tool)?.payload === 'file-change') ?? true;
  if (edits && commands) return '以 Agent 模式执行，可修改文件和运行命令。';
  if (commands) return '以 Agent 模式执行，可运行命令。';
  if (edits) return '以 Agent 模式执行，可修改文件。';
  return '以 Agent 模式执行。';
}

function readableKeys(keys: unknown, kind: 'query' | 'path' | 'header') {
  if (keys === undefined) return true;
  if (!Array.isArray(keys)) return false;
  const seen = new Set<string>();
  for (const key of keys) {
    if (!singleLine(key) || /^(?:\s|[\u200c-\u200d]|[\ufe00-\ufe0f])+$/u.test(key)) return false;
    if (kind === 'header' && !/^[a-zA-Z0-9-]+$/.test(key)) return false;
    if (kind === 'path' && !/^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/.test(key)) return false;
    const canonical = kind === 'header' ? key.toLowerCase() : key;
    if (seen.has(canonical)) return false;
    seen.add(canonical);
  }
  return true;
}

function readableEndpoint(value: unknown): boolean {
  if (!singleLine(value)) return false;
  try {
    const url = new URL(value);
    return (url.protocol === 'https:' || url.protocol === 'http:') &&
      !url.username && !url.password && !url.search && !url.hash;
  } catch {
    return false;
  }
}

// 只读这次操作的宿主快照。不能从模型参数、截短的注册名、当前已安装的另一版插件补全。
function hasSnapshot(value?: ToolCallInfo['metadata']): value is PluginApprovalMetadata {
  return value?.kind === 'pluginApproval' &&
    [value.pluginId, value.pluginName, value.pluginVersion, value.toolId, value.toolName].every(singleLine) &&
    typeof value.storage === 'boolean' && typeof value.filesRead === 'boolean' &&
    (value.handoff === undefined || value.handoff === 'data' ||
      (value.handoff === 'files' && value.filesRead)) &&
    (value.serviceRequests === undefined || (Array.isArray(value.serviceRequests) &&
      value.serviceRequests.every((op) => typeof op === 'string' && Object.prototype.hasOwnProperty.call(serviceLabels, op)) &&
      new Set(value.serviceRequests).size === value.serviceRequests.length)) &&
    typeof value.filesWrite === 'boolean' && Array.isArray(value.routes) &&
    value.routes.every((route) => route && (route.method === 'GET' || route.method === 'POST') &&
      readableEndpoint(route.endpoint) && typeof route.useAccount === 'boolean' &&
      readableKeys(route.queryKeys, 'query') && readableKeys(route.pathKeys, 'path') &&
      readableKeys(route.headerKeys, 'header') &&
      (route.bodyFormat === undefined || (route.method === 'POST' &&
        (route.bodyFormat === 'binary' || route.bodyFormat === 'form'))) &&
      (route.cookies === undefined || typeof route.cookies === 'boolean') &&
      (route.stream === undefined || (!route.cookies && (route.stream === 'http' ||
        (route.stream === 'websocket' && route.method === 'GET')))));
}

/** 两端收起审批后仍有快捷批准按钮，保留插件来源。 */
export function ApprovalToolName({ name, metadata }: Pick<ToolCallInfo, 'name' | 'metadata'>) {
  if (isWorkflowApproval(name, metadata)) {
    return <>插件 <bdi>{metadata.pluginId}</bdi> / {workflowApprovalTitles[metadata.action]}</>;
  }
  if (!isPluginApproval(name, metadata)) return <>{name}</>;
  if (!hasSnapshot(metadata)) return <>{toolLabel(name)} · 身份待核实</>;
  return <>插件 <bdi>{metadata.pluginName}</bdi> / <bdi>{metadata.toolName}</bdi></>;
}

function PluginPermissions({ snapshot }: { snapshot: PluginApprovalMetadata }) {
  const { routes, storage, filesRead, filesWrite, handoff, serviceRequests } = snapshot;
  const canSend = routes.some(routeCanSend);
  const queryOnly = canSend && !routes.some((route) => routeMayWrite(route) ||
    route.headerKeys?.length || route.pathKeys?.length);
  return (
    <div className="space-y-1 text-meta leading-relaxed text-fg-secondary">
      {routes.length > 0 ? (
        <>
          <p>{canSend ? '可向以下服务发送数据' : '可访问以下服务'}</p>
          <ul className="space-y-1">
            {routes.map((route, index) => (
              <li key={index} className="break-all">
                <code dir="ltr" className="font-mono text-fg">{route.method} {route.endpoint}</code>
                {route.useAccount && <span className="text-amber-300"> · 使用插件当前账号</span>}
                <PluginQueryDisclosure route={route} />
              </li>
            ))}
          </ul>
        </>
      ) : !handoff && !serviceRequests?.length && <p>本次调用未授权联网。</p>}
      {!!serviceRequests?.length && (
        <p className="wrap-anywhere">
          <span className="text-fg">插件还可申请{serviceRequests.map((op) => serviceLabels[op]).join('、')}。</span>
          仍需要你在宿主中处理申请，模型调用可能产生费用。
        </p>
      )}
      {handoff && (
        <p className="text-amber-300">
          {handoff === 'files'
            ? '可将数据和文件交给已关联的其他插件。'
            : '可将数据发给已关联的其他插件。'}
          接收方可能保存或上传这些内容。
        </p>
      )}
      {filesRead && (
        <p>{queryOnly
          ? '可读取你本次手动选择的文件，文件内容可能通过查询参数发给上述服务。'
          : canSend ? '可读取你本次手动选择的文件，并可能上传到上述服务。'
            : '可读取你本次手动选择的文件。'}</p>
      )}
      {filesWrite && <p>可在对话中生成附件。</p>}
      {storage && <p>可读写这个插件在本机保存的数据。</p>}
    </div>
  );
}

/** 工作流也可能直接调用另一个插件，接收方只认宿主提供的本轮快照。 */
function PluginRecipient({ metadata }: Pick<ToolCallInfo, 'metadata'>) {
  if (!hasSnapshot(metadata)) {
    return (
      <p role="alert" className="text-meta text-amber-300">
        无法核实插件身份和权限，建议拒绝后重试。
      </p>
    );
  }
  return (
    <>
      <div className="flex items-start gap-2">
        <Plug aria-hidden className="mt-0.5 h-4 w-4 shrink-0 text-fg-secondary" />
        <div className="min-w-0 space-y-1">
          <div className="text-body font-medium text-fg">
            <bdi>{metadata.toolName}</bdi> · <bdi>{metadata.pluginName}</bdi>
          </div>
          <div className="text-meta text-fg-secondary">
            本机插件 <bdi>{metadata.pluginId}</bdi> · <bdi>{metadata.pluginVersion}</bdi>
            {' / '}<bdi>{metadata.toolId}</bdi>
          </div>
        </div>
      </div>
      <PluginPermissions snapshot={metadata} />
    </>
  );
}

/** 输入拒绝理由时无需重复处理长参数和路由列表。 */
export const PluginApproval = memo(function PluginApproval({
  toolCall, localLabel,
}: { toolCall: ToolCallInfo; localLabel?: string }) {
  const { metadata } = toolCall;
  if (isWorkflowApproval(toolCall.name, metadata)) {
    const heading = (
      <div className="text-body font-medium text-fg">
        <ApprovalToolName name={toolCall.name} metadata={metadata} />
      </div>
    );
    if (metadata.action === 'routeModel') {
      return <div className="min-w-0 space-y-2 [overflow-wrap:anywhere]">
        {heading}
        <PluginRouteApproval toolCall={toolCall} />
      </div>;
    }
    if (metadata.action === 'continueTask') {
      const continuation = continuationApproval(toolCall);
      return (
        <div className="min-w-0 space-y-2 [overflow-wrap:anywhere]">
          {heading}
          {continuation ? (
            <>
              <p className="text-meta leading-relaxed text-amber-300">
                模型已经回复。继续后可能再次调用模型并产生额外费用。
              </p>
              <div className="text-meta text-fg-secondary">继续原因</div>
              <pre dir="auto" className="max-h-60 overflow-auto whitespace-pre-wrap rounded-lg border border-edge bg-surface-sunken p-3 text-read leading-relaxed text-fg">
                {continuation.reason}
              </pre>
              <p className="text-meta text-fg-secondary">拒绝将停止本轮并保留已有回复。</p>
            </>
          ) : <p className="text-meta text-amber-300">无法核实继续原因，请拒绝本次申请。</p>}
        </div>
      );
    }
    const subtask = metadata.action === 'subtask';
    const { description, prompt, mode, reason, role: rawRole, name, argumentsJson, host } = toolCall.arguments ?? {};
    if (metadata.action === 'tool' && singleLine(name) && typeof argumentsJson === 'string' && argumentsJson.trim()) {
      const label = toolLabel(name);
      const spec = toolSpec(name);
      const showRecipient = spec?.approvalView === 'plugin' ||
        (spec?.approvalView === 'provider' && metadata.recipient !== undefined);
      return (
        <div className="min-w-0 space-y-2 [overflow-wrap:anywhere]">
          {heading}
          <div className="text-read text-fg">
            {label !== name && <>{label} · </>}<bdi>{name}</bdi>
          </div>
          <ApprovalTarget
            notice={spec?.approvalNotice}
            targetHost={toolTargetHost(name, singleLine(host) ? host : '').trim()}
            targetIsContext={spec?.approvalView === 'provider'}
            isLocalTool={isLocalExecutionTool(name)}
            isLocalSubagent={false}
            localLabel={localLabel}
          />
          {showRecipient && (
            <div className="space-y-2 rounded-lg border border-edge p-3">
              <div className="text-meta text-fg-secondary">由以下插件处理</div>
              <PluginRecipient metadata={metadata.recipient} />
              {spec.pluginInputNotice && (
                <p className="text-meta leading-relaxed text-fg">{spec.pluginInputNotice}</p>
              )}
            </div>
          )}
          <p className="text-meta leading-relaxed text-amber-300">
            批准后仍按当前规则检查工具权限和命令风险。
            {metadata.auto ? '当前为自动模式，允许的操作可能直接执行。' : '符合规则的操作可能不会再次询问。'}
          </p>
          <div className="text-meta text-fg-secondary">本次工具参数</div>
          <pre dir="ltr" className="max-h-60 overflow-auto whitespace-pre-wrap rounded-lg border border-edge bg-surface-sunken p-3 font-mono text-meta leading-relaxed text-fg">
            {visibleJson(argumentsJson)}
          </pre>
          <p className="text-meta text-fg-secondary">拒绝将停止本轮。</p>
        </div>
      );
    }
    const text = subtask ? prompt : reason;
    const role = isRole(rawRole) ? rawRole : undefined;
    const valid = metadata.action !== 'tool' &&
      typeof text === 'string' && !!text.trim() && text.search(HIDDEN_FORMATTING) === -1 &&
      (!subtask || (singleLine(description) && (mode === 'agent' || mode === 'plan') &&
        (rawRole === undefined || !!role)));
    if (valid) {
      return (
        <div className="min-w-0 space-y-2 [overflow-wrap:anywhere]">
          {heading}
          {subtask && (
            <>
              <TeamStep value={toolCall.arguments?.team} />
              <div className="text-read text-fg"><bdi>{String(description)}</bdi></div>
              {role && (
                <div className="space-y-1 text-meta leading-relaxed text-fg-secondary">
                  <div>临时角色 · <bdi className="text-fg">{role.name}</bdi></div>
                  <pre dir="auto" className="max-h-40 overflow-auto whitespace-pre-wrap text-read text-fg">{role.instructions}</pre>
                  <p>{role.tools.length > 0
                    ? <>仅可使用当前权限内的这些工具 · <bdi>{role.tools.join('、')}</bdi></>
                    : '只可交回结果，不能调用操作工具。'}</p>
                  <p>后续追问这个子任务时仍受此限制。</p>
                </div>
              )}
              <p className="text-meta leading-relaxed text-amber-300">
                在当前会话的机器上{delegatedModeNotice(mode, role?.tools)}
                {(!role || role.tools.length > 0) && (metadata.auto
                  ? '当前为自动模式，允许的操作可能不会再次询问。'
                  : '按当前审批设置，部分操作可能不会再次询问。')}
                子任务会使用当前模型，可能产生额外费用。
              </p>
            </>
          )}
          <div className="text-meta text-fg-secondary">{subtask ? '子任务指令' : '暂停原因'}</div>
          <pre dir="auto" className="max-h-60 overflow-auto whitespace-pre-wrap rounded-lg border border-edge bg-surface-sunken p-3 text-read leading-relaxed text-fg">
            {text}
          </pre>
          <p className="text-meta text-fg-secondary">
            {subtask ? '批准后仍会按现有工具权限检查。' : '批准后继续当前任务。'}拒绝将停止本轮。
          </p>
        </div>
      );
    }
  }
  const inputNotice = toolSpec(toolCall.name)?.pluginInputNotice;
  // 进入 WebView 时大整数可能已被舍入。直接显示宿主序列化的 JSON，不解析后重排。
  // 旧快照才从参数对象生成，模型自己传的 argumentsJson 始终只是一项普通参数。
  const original = metadata?.kind === 'pluginApproval' ? metadata.argumentsJson : undefined;
  const rawArgs = typeof original === 'string' && original.trim()
    ? original
    : JSON.stringify(toolCall.arguments ?? {}, null, 2);
  const args = visibleJson(rawArgs);
  return (
    <div className="min-w-0 space-y-3 [overflow-wrap:anywhere]">
      <PluginRecipient metadata={metadata} />
      <div className="space-y-1">
        {inputNotice && <p className="text-meta leading-relaxed text-fg">{inputNotice}</p>}
        <div className="text-meta text-fg-secondary">
          {inputNotice ? '本次工具参数' : '发送给插件的参数'}
        </div>
        <pre dir="ltr" className="max-h-60 overflow-auto whitespace-pre-wrap rounded-lg border border-edge bg-surface-sunken p-3 font-mono text-meta leading-relaxed text-fg">
          {args}
        </pre>
      </div>
    </div>
  );
});
