import {
  activePluginAccount,
  CODE_EXECUTE,
  ENGINE_TOOL_RESULTS,
  FILES_READ,
  FILES_SHARE,
  FILES_WRITE,
  grantedRoutes,
  hasTaskEngine,
  STORAGE_LOCAL,
  supportsPluginGrant,
  type InstalledPlugin,
  type PluginManifest,
  type ServiceRoute,
} from '@/lib/localPlugins';
import { exchangeAccess, hasExchange } from '@/lib/pluginExchange';
import { grantedServices } from '@/lib/pluginServiceGrants';
import { CREDENTIALS_LOCAL, NETWORK_REQUEST, NETWORK_RESPONSE_HEADERS } from '@/lib/pluginResources';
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
      <PluginQueryDisclosure route={route} />
    </div>
  );
}

/** 替换和回退都按原供应商标识对比。新地址和凭据方式由下方权限区逐项说明。 */
export function PluginModelChanges({ previous, next }: { previous: PluginManifest; next: PluginManifest }) {
  const ids = previous.services?.modelProviders?.map(({ id }) => id) ?? [];
  return [undefined, ...ids].map((id) => {
    const before = modelProviderTarget(previous, id);
    const after = modelProviderTarget(next, id);
    if (!before || (after && before.endpoint === after.endpoint && before.auth === after.auth)) return null;
    const name = previous.services?.modelProviders?.find((provider) => provider.id === id)?.name;
    const subject = id ? <>模型供应商「<bdi>{name}</bdi>」<bdi>（{id}）</bdi></>
      : next.services?.modelProviders?.length ? '默认模型服务' : '模型服务';
    if (before.onDemand) {
      return <p key={id}>{!after ? <>此版本不再提供{subject}。</> : <>
        {subject}将从按需联网改为固定地址，请核对下方地址和凭据。
      </>}</p>;
    }
    return (
      <p key={id ?? ''}>
        {!after ? <>此版本不再提供{subject}。原地址为</>
          : after.onDemand ? <>{subject}将改为由插件按需选择请求地址。原地址为</>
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

function OAuthParams({ label, params }: { label: string; params?: Record<string, string> }) {
  if (!params) return null;
  return (
    <p>
      {label}
      {Object.entries(params).map(([key, value]) => (
        <bdi key={key} dir="ltr" className="block select-text font-mono text-fg wrap-anywhere">
          {key} = {value}
        </bdi>
      ))}
    </p>
  );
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
  // 同地址可有不同路径范围、请求方式和 Cookie 策略，不能把各项权限合成一条。
  const endpoints = new Map<string, ServiceRoute[]>();
  if (model) endpoints.set(model, []);
  for (const route of targets) {
    const routes = endpoints.get(route.endpoint) ?? [];
    routes.push(route);
    endpoints.set(route.endpoint, routes);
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
          <OAuthParams label="登录页附加参数" params={oauth.authorizationParams} />
          <p>
            换取和刷新令牌
            <ModelEndpoint endpoint={oauth.tokenEndpoint} />
          </p>
          <OAuthParams label="换取和刷新令牌时的附加参数" params={oauth.tokenParams} />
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
            {[...endpoints].map(([endpoint, routes]) => (
              <div key={endpoint} className="min-w-0 space-y-1 wrap-anywhere">
                <ModelEndpoint endpoint={endpoint} />
                {routes.map((route) => (
                  <div key={route.id}>
                    {routes.length > 1 && <p>{route.method} · <bdi>{route.name}</bdi></p>}
                    <PluginQueryDisclosure route={route} />
                  </div>
                ))}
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
export function PluginAccessSummary({ plugin, model = false, modelRouteId, tools = false }: {
  plugin: InstalledPlugin;
  model?: boolean;
  modelRouteId?: string;
  tools?: boolean;
}) {
  const { manifest, grants } = plugin;
  if (!manifest.services) return null;
  const granted = (id: string) => grants.includes(id) && supportsPluginGrant(manifest, id, grants);
  const routes = grantedRoutes(manifest, grants).filter(({ id }) => id !== modelRouteId);
  const account = activePluginAccount(plugin);
  const exchange = hasExchange(manifest.services);
  const { forward } = exchangeAccess(manifest.services, grants);
  const access = [...grantedServices(plugin)];
  const calls = tools ? access.filter(([, item]) => item.kind === 'call') : [];
  const stores = access.filter(([, item]) =>
    item.kind === 'store' || item.kind === 'share' || item.kind === 'read');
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
      {grants.includes(CODE_EXECUTE) && <p>插件可以执行外部代码，并向它提供本插件获准的能力。</p>}
      {granted(NETWORK_REQUEST) && (
        <p>插件可申请访问其他网址。获准后，插件可把输入和设置发往该来源下的任意路径。
          {granted(NETWORK_RESPONSE_HEADERS) && '还可按名称读取响应头，包括可能含有凭据的 Set-Cookie。'}
        </p>
      )}
      {granted(CREDENTIALS_LOCAL) && <p>插件可在本机读写和删除自己的凭据。另行授权并选用账号后，也可管理该账号下的凭据。</p>}
      {tools && manifest.services.independentEngine && hasTaskEngine(manifest, grants) && (
        <p>在对话组合中启用此独立任务引擎后，主任务只由插件处理，无需配置应用模型。</p>
      )}
      {tools && granted(ENGINE_TOOL_RESULTS) && (
        <p>任务引擎可接收以下工具经提供方允许分享的公开文字：
          <bdi className="select-text font-mono wrap-anywhere">{manifest.services.engineTools?.join('、')}</bdi>
        </p>
      )}
      {grants.includes(STORAGE_LOCAL) && <p>插件可在本机保存和读取数据。</p>}
      {stores.map(([id, item]) => <p key={id}><bdi>{item.label}</bdi>。{item.detail}</p>)}
      {!!calls.length && (
        <div>
          <p>主任务中可发起以下申请。每次调用和分享结果分开确认。</p>
          {calls.map(([id, item]) => <p key={id}><bdi>{item.label}</bdi>。{item.detail}</p>)}
        </div>
      )}
      {exchange && grants.includes(FILES_READ) && <p>可读取本次调用交给它的文件。</p>}
      {exchange && grants.includes(FILES_WRITE) && <p>可在本机生成文件。</p>}
      {forward && (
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
      {provider.onDemand ? (
        <p>插件决定请求地址和鉴权方式。发送前会按来源和请求方法申请联网，已有有效授权时不再询问。</p>
      ) : (
        <p>
          Marcel 将转换后的请求发往
          <ModelEndpoint endpoint={provider.endpoint} />
        </p>
      )}
      {provider.route && <PluginQueryDisclosure route={provider.route} />}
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
