import Toggle from '@/components/ui/Toggle';
import type { UiContribution } from '@/lib/pluginUi';
import { formatPluginShortcut } from '@/lib/pluginUiShortcuts';
import {
  ACCOUNT_USE,
  FILES_READ,
  FILES_WRITE,
  hookPermission,
  MODEL_PROVIDER_PERMISSION,
  providerLabels,
  providerPermission,
  routePermission,
  STORAGE_LOCAL,
  supportsPluginFiles,
  toolPermission,
  type HookEvent,
  type PluginManifest,
  type ProviderKind,
} from '@/lib/localPlugins';
import { PluginAccountDisclosure, PluginModelDisclosure, RouteDisclosure } from './PluginModelDisclosure';
import { uiActions, uiPlatforms, uiPosition, type pluginUiPermissions } from './pluginUiPermissions';

const providerAccess: Record<ProviderKind, string> = {
  memory: '可向 Agent 提供记忆内容，处理查询和新增、修改、删除记忆的请求。内置记忆不会自动导入。',
  webSearch: '接收搜索词和结果数量，搜索结果会交给 Agent。',
  webFetch: '接收待访问的公开网址，包括网址中的查询参数。网页内容会交给 Agent。',
  imageGeneration: '接收绘图描述和尺寸。调用图片服务可能消耗额度或产生费用。',
};

export function ProviderDisclosure({ kind }: { kind: ProviderKind }) {
  return <>{providerAccess[kind]}</>;
}

const hooks: Record<HookEvent, [string, string]> = {
  userMessage: ['发送消息时', '读取本次消息正文，可阻止发送，或改写记录和发给模型的正文。'],
  beforeModel: ['请求模型前', '读取本次消息正文，可补充模型参考内容或阻止请求。'],
  beforeTool: ['执行工具前', '通过审批后读取工具名和参数，可阻止执行，不能改写或放行已拒绝的操作。参数可能包含命令和敏感信息。'],
  afterTool: ['执行工具后', '仅读取工具名和执行成败。'],
  taskFinished: ['任务结束时', '读取任务完成、失败或取消状态，以及最后的公开回复。'],
  conversationEnd: ['会话结束时', '空闲、在同一机器的另一对话发起任务或断开时，读取最近的用户消息、任务状态和最终公开回复。'],
};

function permissionInfo(manifest: PluginManifest, id: string) {
  if (id === 'host.info') return { label: '读取系统类型、处理器架构和 Marcel 版本' };
  if (id === MODEL_PROVIDER_PERMISSION && manifest.modelProvider) {
    return { label: '提供模型服务', detail: <PluginModelDisclosure provider={manifest.modelProvider} /> };
  }
  const { services } = manifest;
  if (!services) return null;
  if (id === ACCOUNT_USE && services.accounts) {
    return { label: '使用插件账号', detail: <PluginAccountDisclosure manifest={manifest} /> };
  }
  if (id === STORAGE_LOCAL) {
    return {
      label: '在本机保存和读取数据',
      detail: <p className="text-meta text-fg-secondary">重启后仍会保留，可在「插件设置」清除。卸载会删除这些数据。</p>,
    };
  }
  const tool = services.tools?.find((item) => toolPermission(item) === id);
  if (tool) {
    return {
      label: `Agent 工具 · ${tool.name} · ${tool.id}`,
      detail: <p className="text-meta text-fg-secondary">插件说明 <bdi>{tool.description}</bdi></p>,
    };
  }
  if (supportsPluginFiles(services)) {
    if (id === FILES_READ) return {
      label: '读取你选择的文件',
      detail: (
        <p className="text-meta text-fg-secondary">
          工具或图片服务只能读取你为本次调用手动选择的文件。
          {!!services.routes.length && '文件内容可能上传到已授权的服务。'}
        </p>
      ),
    };
    if (id === FILES_WRITE) return {
      label: '在本机生成文件',
      detail: <p className="text-meta text-fg-secondary">工具或图片服务可把结果保存为对话附件，占用本机空间。插件不能指定设备路径。</p>,
    };
  }
  const provider = services.providers?.find((item) => providerPermission(item.kind) === id);
  if (provider) return {
    label: `提供服务 · ${providerLabels[provider.kind]}`,
    detail: (
      <p className="text-meta text-fg-secondary">
        在「服务提供方」中手动选用后生效。<ProviderDisclosure kind={provider.kind} />
      </p>
    ),
  };
  const hook = services.hooks?.find((item) => hookPermission(item) === id);
  if (hook) return {
    label: `自动运行 · ${hooks[hook.event][0]}`,
    detail: <p className="text-meta text-fg-secondary">{hooks[hook.event][1]}</p>,
  };
  const route = services.routes.find((item) => routePermission(item) === id);
  if (!route) return null;
  const duplicate = services.routes.some((item) => item.id !== route.id && item.name === route.name);
  return {
    label: `访问服务 · ${route.name}${duplicate ? ' · ' + route.id : ''}`,
    detail: <RouteDisclosure route={route} />,
  };
}

function UiDisclosure({ item, manifest, platform }: {
  item: UiContribution;
  manifest: PluginManifest;
  platform: string;
}) {
  const actions = uiActions(item, manifest);
  const mobile = platform === 'android' || platform === 'ios';
  const replaces = item.mode === 'replace';
  return (
    <div className="space-y-0.5 text-meta text-fg-secondary">
      <p>
        {uiPlatforms(item.platforms ?? manifest.platforms)}
        {' · '}{replaces ? '优先级' : '顺序'} {item.order ?? 0}
        {' · '}<bdi>{item.id}</bdi>
      </p>
      {item.shortcut && (
        <p>
          {mobile ? '桌面快捷键' : '快捷键'}{' '}
          <kbd>{formatPluginShortcut(item.shortcut, platform)}</kbd>
        </p>
      )}
      {replaces && (
        <p className="text-amber-500">
          {item.slot === 'agent.model.label'
            ? '插件可改变显示的模型名称。请在选择菜单中确认实际模型。'
            : '原内容可能被隐藏。多个插件替换同一位置时，优先级高的生效。'}
        </p>
      )}
      {item.mode === 'wrap' && <p>保留现有内容，在周围添加插件界面。</p>}
      {item.web?.script && <p>打开页面时运行插件脚本，可处理页面输入和操作结果。</p>}
      {actions.length > 0 && (
        <p>可点击运行 {actions.map(({ value, label }) => <bdi key={value}>「{label}」</bdi>)}</p>
      )}
    </div>
  );
}

export function PluginPermissions({
  manifest,
  grants,
  platform,
  ui,
  onChange,
}: {
  manifest: PluginManifest;
  grants: string[];
  platform: string;
  ui: ReturnType<typeof pluginUiPermissions>;
  onChange: (grants: string[]) => void;
}) {
  const { required, optional } = manifest.permissions;
  if (!required.length && !optional.length) {
    return <p className="text-meta text-fg-secondary">此插件无需额外权限。</p>;
  }
  return (
    <section aria-label="插件权限" className="min-w-0 space-y-3 wrap-anywhere">
      <h3 className="text-body font-medium text-fg">{required.length ? '插件权限' : '可选权限'}</h3>
      {!!manifest.services?.routes.length && (
        <p className="text-meta text-fg-secondary">
          插件可以把输入、设置{manifest.modelProvider ? '和模型请求内容' : ''}发送给获准访问的服务。请逐项核对地址。
          {manifest.services.routes.some(({ method }) => method === 'POST') &&
            '发送请求可能在服务端写入或更改数据。'}
        </p>
      )}
      {!!manifest.services?.hooks?.length && (
        <p className="text-meta text-fg-secondary">
          启用后，已授权的事件会在你的 Agent 主任务中自动触发，无需逐次确认。
          {manifest.services.hooks.some(({ event }) => ['userMessage', 'beforeModel', 'conversationEnd'].includes(event)) &&
            '消息正文可能包含你粘贴的敏感信息。'}
          {!!manifest.services.routes.length && '事件内容可能发送给已授权的服务。'}
        </p>
      )}
      {!!manifest.services?.tools?.length && (
        <p className="text-meta text-fg-secondary">
          Agent 可按当前审批规则调用已授权的工具。插件会收到调用参数，可能包含对话内容。
        </p>
      )}
      {ui.size > 0 && (
        <p className="text-meta text-fg-secondary">
          插件可按位置获得模型名、工具名、文件类型等信息。界面授权不提供消息原文或文件内容。
          请勿在插件页面输入密码或密钥。
          {manifest.ui?.some(({ shortcut }) => shortcut) && '桌面快捷键冲突时可通过原入口打开。'}
          {manifest.ui?.some(({ slot }) => slot.startsWith('plugin:')) &&
            '其他插件内的入口仅在对应插件提供该位置时出现。'}
        </p>
      )}
      {[...required, ...optional].map((id) => {
        const entry = ui.get(id);
        const info = entry ? {
          label: `界面 · ${uiPosition(entry.item)} · ${entry.item.label}`,
          detail: <UiDisclosure item={entry.item} manifest={manifest} platform={platform} />,
        } : permissionInfo(manifest, id);
        const mandatory = required.includes(id);
        return (
          <div key={id} className="space-y-1">
            <div className="flex items-center justify-between gap-3 text-body text-fg">
              <span className="min-w-0">
                <span dir="auto">{info?.label ?? id}</span>
                {!mandatory && required.length > 0 && <span className="ml-1 whitespace-nowrap text-meta text-fg-secondary">可选</span>}
              </span>
              {entry && !entry.supported ? (
                <span className="shrink-0 text-meta text-fg-tertiary">本机不支持</span>
              ) : mandatory ? (
                <span className="shrink-0 text-meta text-fg-secondary">必需</span>
              ) : info ? (
                <Toggle
                  ariaLabel={info.label}
                  checked={grants.includes(id)}
                  onChange={(checked) => onChange(
                    checked ? [...grants, id] : grants.filter((item) => item !== id),
                  )}
                />
              ) : (
                <span className="shrink-0 text-meta text-fg-tertiary">当前版本不支持</span>
              )}
            </div>
            {info?.detail}
          </div>
        );
      })}
    </section>
  );
}
