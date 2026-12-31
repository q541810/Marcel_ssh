import {
  activePluginAccount,
  FILES_READ,
  FILES_SHARE,
  FILES_WRITE,
  grantedRoutes,
  STORAGE_LOCAL,
  type InstalledPlugin,
  type PluginManifest,
  type PluginModelProvider,
  type ServiceRoute,
} from '@/lib/localPlugins';
import { hasExchange } from '@/lib/pluginExchange';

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
    </div>
  );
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
  const endpoints = [...new Set([...(model ? [model] : []), ...targets.map(({ endpoint }) => endpoint)])];
  const origins = new Set(endpoints.map(originOf));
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
        endpoints.length > 0 ? (
          <div className="space-y-1">
            <p>当前账号的{oauth ? '访问令牌' : '密钥'}可发送到以下地址</p>
            {endpoints.map((endpoint) => <ModelEndpoint key={endpoint} endpoint={endpoint} />)}
          </div>
        ) : <p>当前没有允许使用账号的地址。保存权限后需要重新添加账号。</p>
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
export function PluginAccessSummary({ plugin, model = false }: { plugin: InstalledPlugin; model?: boolean }) {
  const { manifest, grants } = plugin;
  if (!manifest.services) return null;
  const routes = grantedRoutes(manifest, grants);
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
  provider: PluginModelProvider;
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
      <p>
        {provider.auth === 'none' ? 'Marcel 不会附加密钥。' : provider.auth === 'account' ? (
          '使用当前账号。Marcel 会向此地址发送该账号的凭据。'
        ) : (
          <>
            Marcel 会向此地址发送专属密钥（Bearer），插件无法读取密钥。
            {hasModelKey === false && '可先获取模型列表，发送消息前需设置插件密钥。'}
            {hasModelKey === true && '此设备已保存密钥。'}
          </>
        )}
      </p>
      {plugin && <PluginAccessSummary plugin={plugin} model />}
    </div>
  );
}
