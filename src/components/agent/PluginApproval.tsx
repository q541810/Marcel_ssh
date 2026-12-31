import { Plug } from 'lucide-react';
import { memo } from 'react';
import { isPluginApproval, toolLabel, toolSpec } from '@/lib/toolCatalog';
import type { ToolCallInfo } from '@/lib/types';

type PluginApprovalMetadata = {
  kind: 'pluginApproval';
  pluginId: string;
  pluginName: string;
  pluginVersion: string;
  toolId: string;
  toolName: string;
  routes: { method: string; endpoint: string; useAccount: boolean }[];
  storage: boolean;
  filesRead: boolean;
  filesWrite: boolean;
  handoff?: 'data' | 'files';
};

// 对齐宿主的清单标签校验。保留正常的双向文本和表情组合字符。
const HIDDEN_FORMATTING = /[\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff]/gu;

function singleLine(value: unknown): value is string {
  return typeof value === 'string' && !!value.trim() && !/\p{Cc}/u.test(value) &&
    value.search(HIDDEN_FORMATTING) === -1;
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
    typeof value.filesWrite === 'boolean' && Array.isArray(value.routes) &&
    value.routes.every((route) => route && (route.method === 'GET' || route.method === 'POST') &&
      readableEndpoint(route.endpoint) && typeof route.useAccount === 'boolean');
}

/** 两端收起审批后仍有快捷批准按钮，保留插件来源。 */
export function ApprovalToolName({ name, metadata }: Pick<ToolCallInfo, 'name' | 'metadata'>) {
  if (!isPluginApproval(name, metadata)) return <>{name}</>;
  if (!hasSnapshot(metadata)) return <>{toolLabel(name)} · 身份待核实</>;
  return <>插件 <bdi>{metadata.pluginName}</bdi> / <bdi>{metadata.toolName}</bdi></>;
}

function PluginPermissions({ snapshot }: { snapshot: PluginApprovalMetadata }) {
  const { routes, storage, filesRead, filesWrite, handoff } = snapshot;
  const canUpload = routes.some((route) => route.method === 'POST');
  return (
    <div className="space-y-1 text-meta leading-relaxed text-fg-secondary">
      {routes.length > 0 ? (
        <>
          <p>{canUpload ? '可向以下服务发送数据' : '可访问以下服务'}</p>
          <ul className="space-y-1">
            {routes.map(({ method, endpoint, useAccount }, index) => (
              <li key={index} className="break-all">
                <code dir="ltr" className="font-mono text-fg">{method} {endpoint}</code>
                {useAccount && <span className="text-amber-300"> · 使用插件当前账号</span>}
              </li>
            ))}
          </ul>
        </>
      ) : !handoff && <p>本次调用未授权联网。</p>}
      {handoff && (
        <p className="text-amber-300">
          {handoff === 'files'
            ? '可将数据和文件交给已关联的其他插件。'
            : '可将数据发给已关联的其他插件。'}
          接收方可能保存或上传这些内容。
        </p>
      )}
      {filesRead && (
        <p>{canUpload
          ? '可读取你本次手动选择的文件，并可能上传到上述服务。'
          : '可读取你本次手动选择的文件。'}</p>
      )}
      {filesWrite && <p>可在对话中生成附件。</p>}
      {storage && <p>可读写这个插件在本机保存的数据。</p>}
    </div>
  );
}

/** 输入拒绝理由时无需重复处理长参数和路由列表。 */
export const PluginApproval = memo(function PluginApproval({ toolCall }: { toolCall: ToolCallInfo }) {
  const { metadata } = toolCall;
  const inputNotice = toolSpec(toolCall.name)?.pluginInputNotice;
  // 进入 WebView 时大整数可能已被舍入。直接显示宿主序列化的 JSON，不解析后重排。
  // 旧快照才从参数对象生成，模型自己传的 argumentsJson 始终只是一项普通参数。
  const original = metadata?.kind === 'pluginApproval' ? metadata.argumentsJson : undefined;
  const rawArgs = typeof original === 'string' && original.trim()
    ? original
    : JSON.stringify(toolCall.arguments ?? {}, null, 2);
  // JSON 不自动转义双向排版控制符，原样显示会重排后面的字段和值。
  const args = rawArgs.replace(
    HIDDEN_FORMATTING,
    (char) => '\\u' + char.charCodeAt(0).toString(16).padStart(4, '0'),
  );
  return (
    <div className="min-w-0 space-y-3 [overflow-wrap:anywhere]">
      {hasSnapshot(metadata) ? (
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
      ) : (
        <p role="alert" className="text-meta text-amber-300">
          无法核实插件身份和权限，建议拒绝后重试。
        </p>
      )}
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
