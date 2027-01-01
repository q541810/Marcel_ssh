import {
  activePluginAccount,
  FILES_READ,
  FILES_SHARE,
  FILES_WRITE,
  grantedRoutes,
  STORAGE_LOCAL,
  type InstalledPlugin,
  type PluginManifest,
  type ServiceRoute,
} from '@/lib/localPlugins';
import { hasExchange } from '@/lib/pluginExchange';
import { modelProviderTarget, type ModelTarget } from '@/lib/useModelPlugins';
import { PluginQueryDisclosure } from '@/components/plugins/PluginQueryDisclosure';

/** 地址来自已校验的清单。窄屏优先在域名后换行，保留可完整选取的原文。 */
export function ModelEndpoint({ endpoint }: { endpoint: string }) {
  const path = endpoint.indexOf('/', endpoint.indexOf('://') + 3);
  return (
    <bdi dir="ltr" className="block select-text font-mono text-fg wrap-anywhere">
      {path < 0 ? endpoint : <>{endpoint.slice(0, path)}<wbr />{endpoint.slice(path)}</>}
    </bdi>
  );
}

export function RouteDisclosure({ route }: { route: ServiceRoute }) {
  return (
    <div className="text-meta text-fg-secondary">
      <p>{route.method} · {route.useAccount ? '使用当前账号' : '不附加账号凭据'}</p>
      <ModelEndpoint endpoint={route.endpoint} />
      <PluginQueryDisclosure queryKeys={route.queryKeys} />
    </div>
  );
}

/** 替换和回退都按原供应商标识对比。新地址和凭据方式由下方权限区逐项说明。 */
export function PluginModelChanges({ previous, next }: { previous: PluginManifest; next: PluginManifest }) {
  const ids = previous.services?.modelProviders?.map(({ id }) => id) ?? [];
  return [undefined, ...ids].map((id) => {
    const before = modelProviderTarget(previous, id);
    const after = modelProviderTarget(next, id);
    if (!before || (before.endpoint === after?.endpoint && before.auth === after.auth)) return null;
    const name = previous.services?.modelProviders?.find((provider) => provider.id === id)?.name;
    const subject = id ? <>模型供应商「<bdi>{name}</bdi>」<bdi>（{id}）</bdi></>
      : next.services?.modelProviders?.length ? '默认模型服务' : '模型服务';
    return (
      <p key={id ?? ''}>
        {!after ? <>此版本不再提供{subject}。原地址为</>
          : before.endpoint !== after.endpoint ? <>{subject}的请求地址将更改，原地址为</>
            : <>{subject}的凭据使用方式将更改，请核对下方权限。</>}
        <ModelEndpoint endpoint={before.endpoint} />
      </p>
    );
  });
}

function originOf(endpoint: string) {
  try {
    return new URL(endpoint).origin;
  } catch {
    // 回退清单由宿主在提交时重新验证。旧清单已损坏时仍须允许关闭和卸载。
    return null;
  }
}

/** 授权时每个地址另列开关。添加账号时只列已授权且实际能够接收凭据的地址。 */
export function PluginAccountDisclosure({ manifest, grants }: {
  manifest: PluginManifest;
  grants?: string[];
}) {
  const { services } = manifest;
  if (!services?.accounts) return null;
  const spec = services.accounts;
  const { oauth, header, prefix } = spec;
  const targets = (grants ? grantedRoutes(manifest, grants) : services.routes)
    .filter((route) => route.useAccount);
  const model = manifest.modelProvider?.auth === 'account' ? manifest.modelProvider.endpoint : null;
  const endpoints = new Map<string, Set<string>>();
  if (model) endpoints.set(model, new Set());
  for (const { endpoint, queryKeys } of targets) {
    const names = endpoints.get(endpoint) ?? new Set<string>();
    for (const key of queryKeys ?? []) names.add(key);
    endpoints.set(endpoint, names);
  }
  const origins = new Set([...endpoints.keys()].map(originOf));
  const loginOrigin = oauth && originOf(oauth.authorizationEndpoint);
  if (loginOrigin) origins.add(loginOrigin);
  return (
    <div className="space-y-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
      {oauth ? (
        <>
          <p>
            浏览器登录地址
            <ModelEndpoint endpoint={oauth.authorizationEndpoint} />
          </p>
          <p>
            换取和刷新令牌
            <ModelEndpoint endpoint={oauth.tokenEndpoint} />
          </p>
          {oauth.issuer && <p>授权服务器标识<ModelEndpoint endpoint={oauth.issuer} /></p>}
          <p>
            客户端 <bdi className="font-mono">{oauth.clientId}</bdi>
            {oauth.scopes.length > 0 && <> · 申请范围 <bdi>{oauth.scopes.join('、')}</bdi></>}
          </p>
          {originOf(oauth.tokenEndpoint) !== loginOrigin && (
            <p>两个地址跨域。登录和刷新前，Marcel 会读取登录服务的公开配置，核对令牌接收方。</p>
          )}
        </>
      ) : (
        <p>手动输入账号密钥，仅保存在本机。</p>
      )}
      <p>
        Marcel 会把{oauth ? '访问令牌' : '密钥'}放入 <bdi className="font-mono">{header}</bdi> 请求头
        {prefix && <>，前缀为 <bdi className="whitespace-pre-wrap font-mono">{JSON.stringify(prefix)}</bdi></>}。
        插件无法直接读取凭据。
      </p>
      {grants ? (
        endpoints.size > 0 ? (
          <div className="space-y-1">
            <p>当前账号的{oauth ? '访问令牌' : '密钥'}可发送到以下地址</p>
            {[...endpoints].map(([endpoint, keys]) => (
              <div key={endpoint}>
                <ModelEndpoint endpoint={endpoint} />
                <PluginQueryDisclosure queryKeys={[...keys]} />
              </div>
            ))}
          </div>
        ) : <p>当前没有允许使用账号的地址。可在「管理」中授权需要使用账号的服务。</p>
      ) : (
        <p>标有「使用当前账号」的服务获准后可接收此凭据。</p>
      )}
      <p className="text-fg">
        {origins.size > 1 && '涉及不同来源的服务。'}请确认信任所有接收凭据的服务，再继续。
      </p>
    </div>
  );
}

/** 手动操作和渠道配置共用，避免把可联网、可持久存储的操作描述成单纯的本机处理。 */
export function PluginAccessSummary({ plugin, model = false, modelRouteId }: {
  plugin: InstalledPlugin;
  model?: boolean;
  modelRouteId?: string;
}) {
  const { manifest, grants } = plugin;
  if (!manifest.services) return null;
  const routes = grantedRoutes(manifest, grants).filter(({ id }) => id !== modelRouteId);
  const account = activePluginAccount(plugin);
  const exchange = hasExchange(manifest.services);
  const canForward = manifest.services.requires?.some(({ id }) => grants.includes('require:' + id)) ||
    manifest.services.publishes?.some(({ id }) => grants.includes('publish:' + id));
  return (
    <div className="space-y-2 text-meta text-fg-secondary">
      {account && (
        <p>当前账号 <bdi className="text-fg">{account.label}</bdi>{account.needsLogin && '（已失效）'}</p>
      )}
      {routes.length > 0 && (
        <>
          <p>{model
            ? '获取模型列表和发送消息时，插件还可访问以下已授权地址。请求内容可能发给这些服务。'
            : '运行时，插件可访问以下已授权地址。输入和设置可能发给这些服务。'}</p>
          {routes.map((route) => <RouteDisclosure key={route.id} route={route} />)}
        </>
      )}
      {grants.includes(STORAGE_LOCAL) && <p>插件可在本机保存和读取数据。</p>}
      {exchange && grants.includes(FILES_READ) && <p>可读取本次调用交给它的文件。</p>}
      {exchange && grants.includes(FILES_WRITE) && <p>可在本机生成文件。</p>}
      {canForward && (
        <p>可向已选的协作插件转发数据{grants.includes(FILES_SHARE) && '和文件'}。
          对方可按自己的权限保存或发送到联网服务。</p>
      )}
    </div>
  );
}

/** 安装、回退、管理和绑定模型渠道时，同步说明将发送的数据和确切目的地。 */
export function PluginModelDisclosure({ provider, hasModelKey, plugin }: {
  provider: ModelTarget;
  hasModelKey?: boolean;
  plugin?: InstalledPlugin;
}) {
  return (
    <div className="space-y-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
      <p>
        插件会处理模型请求和回复，可能包括对话历史、系统提示、工具结果、图片、命令审批和摘要材料。
      </p>
      <p>
        Marcel 将转换后的请求发往
        <ModelEndpoint endpoint={provider.endpoint} />
      </p>
      <PluginQueryDisclosure queryKeys={provider.route?.queryKeys} />
      <p>
        {provider.auth === 'none' ? 'Marcel 不会附加密钥或账号凭据。' : provider.auth === 'account' ? (
          '使用当前账号。Marcel 会向此地址发送该账号的凭据。'
        ) : (
          <>
            Marcel 会向此地址发送专属密钥（Bearer），插件无法读取密钥。
            {hasModelKey === false && '可先获取模型列表，发送消息前需设置插件密钥。'}
            {hasModelKey === true && '此设备已保存密钥。'}
          </>
        )}
      </p>
      {plugin && <PluginAccessSummary plugin={plugin} model modelRouteId={provider.route?.id} />}
    </div>
  );
}
