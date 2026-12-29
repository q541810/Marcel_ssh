import Toggle from '@/components/ui/Toggle';
import {
  ACCOUNT_USE,
  MODEL_PROVIDER_PERMISSION,
  routePermission,
  STORAGE_LOCAL,
  type PluginManifest,
} from '@/lib/localPlugins';
import { PluginAccountDisclosure, PluginModelDisclosure, RouteDisclosure } from './PluginModelDisclosure';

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
  const route = services.routes.find((item) => routePermission(item) === id);
  if (!route) return null;
  const duplicate = services.routes.some((item) => item.id !== route.id && item.name === route.name);
  return {
    label: `访问服务 · ${route.name}${duplicate ? ' · ' + route.id : ''}`,
    detail: <RouteDisclosure route={route} />,
  };
}

export function PluginPermissions({
  manifest,
  grants,
  onChange,
}: {
  manifest: PluginManifest;
  grants: string[];
  onChange: (grants: string[]) => void;
}) {
  const { required, optional } = manifest.permissions;
  if (!required.length && !optional.length) {
    return <p className="text-meta text-fg-secondary">此插件无需额外权限。</p>;
  }
  return (
    <section aria-label="插件权限" className="space-y-3">
      <h3 className="text-body font-medium text-fg">{required.length ? '插件权限' : '可选权限'}</h3>
      {!!manifest.services?.routes.length && (
        <p className="text-meta text-fg-secondary">
          插件可以把输入、设置{manifest.modelProvider ? '和模型请求内容' : ''}发送给获准访问的服务。请逐项核对地址。
        </p>
      )}
      {[...required, ...optional].map((id) => {
        const info = permissionInfo(manifest, id);
        const mandatory = required.includes(id);
        return (
          <div key={id} className="space-y-1">
            <div className="flex items-center justify-between gap-3 text-body text-fg">
              <span className="min-w-0">
                <span dir="auto">{info?.label ?? id}</span>
                {!mandatory && required.length > 0 && <span className="ml-1 whitespace-nowrap text-meta text-fg-secondary">可选</span>}
              </span>
              {mandatory ? (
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
