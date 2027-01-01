import { useState } from 'react';
import Button from '@/components/ui/Button';
import { activePluginAccount, grantedRoutes, STORAGE_LOCAL, type InstalledPlugin } from '@/lib/localPlugins';
import { CATALOG_PUBLISH, type CatalogPreview } from '@/lib/pluginCatalog';
import { PluginAccessSummary, PluginModelChanges, RouteDisclosure } from './PluginModelDisclosure';
import { PluginPermissions } from './PluginPermissions';
import { pluginHostPermissions, pluginUiPermissions } from './pluginUiPermissions';
import type { usePluginCatalog } from './usePluginCatalog';

export function PluginCatalogActions({ plugin, changed, onPreview }: {
  plugin: InstalledPlugin;
  changed: boolean;
  onPreview: (reset: boolean) => void;
}) {
  if (!plugin.manifest.services?.catalog || !plugin.grants.includes(CATALOG_PUBLISH)) return null;
  return (
    <section aria-label="动态能力" className="space-y-2">
      <h3 className="text-body font-medium text-fg">动态能力</h3>
      <p className="text-meta text-fg-secondary">
        {changed ? '请先保存或还原权限更改，再管理动态能力。'
          : <>刷新会运行插件，可能访问已授权的服务{plugin.grants.includes(STORAGE_LOCAL) && '或更改插件数据'}。确认后才会更新本机的能力列表。</>}
      </p>
      {!changed && grantedRoutes(plugin.manifest, plugin.grants).length > 0 && (
        <details className="text-meta text-fg-secondary">
          <summary className="cursor-pointer py-1 focus-ring">查看已授权的服务地址</summary>
          <PluginAccessSummary plugin={plugin} />
        </details>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        {plugin.hasCatalog && (
          <Button variant="ghost" className="hit-area" disabled={changed} onClick={() => onPreview(true)}>
            清除动态能力
          </Button>
        )}
        <Button variant="secondary" className="hit-area" disabled={changed} onClick={() => onPreview(false)}>
          刷新能力
        </Button>
      </div>
    </section>
  );
}

function CatalogChanges({ preview }: { preview: CatalogPreview }) {
  const { added, changed, removed } = preview.changes;
  return ([['新增', added], ['变更', changed], ['移除', removed]] as const).map(([label, items]) =>
    items.length > 0 && (
      <section key={label} className="space-y-1">
        <h3 className="text-body font-medium text-fg">{label} {items.length} 项</h3>
        <ul className="space-y-1 text-meta text-fg-secondary">
          {items.map((item) => <li key={item}><bdi>{item}</bdi></li>)}
        </ul>
      </section>
    ),
  );
}

function CatalogReview({ plugin, preview, reset, platform, onBack, onApply }: {
  plugin: InstalledPlugin;
  preview: CatalogPreview;
  reset: boolean;
  platform: string;
  onBack: () => void;
  onApply: (grants: string[]) => void;
}) {
  const { manifest, dynamicPermissions } = preview;
  const ui = pluginUiPermissions(manifest, platform);
  const host = pluginHostPermissions(new Map([...ui].filter(([id]) => dynamicPermissions.includes(id))));
  const [grants, setGrants] = useState(() => preview.grants.filter((id) =>
    !dynamicPermissions.includes(id) || !id.startsWith('ui:') || ui.get(id)?.supported === true,
  ));
  const changed = Object.values(preview.changes).some((items) => items.length);
  const routes = grantedRoutes(plugin.manifest, plugin.grants);
  const account = routes.some((route) => route.useAccount) && activePluginAccount(plugin);
  return (
    <>
      {changed ? (
        <>
          <CatalogChanges preview={preview} />
          <div className="space-y-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
            <PluginModelChanges previous={plugin.manifest} next={manifest} />
            {reset ? (
              <p>清除时不会运行插件。插件包自带的能力、账号和设置会保留。</p>
            ) : (
              <>
                {dynamicPermissions.length > 0 && <p>请勾选要启用的动态能力，其他权限可返回「管理」调整。</p>}
                {account && <p>当前账号 <bdi>{account.label}</bdi>{account.needsLogin && '（已失效）'}</p>}
                {routes.length > 0 && <p>插件仍可访问下列已授权的服务。</p>}
                {routes.map((route) => {
                  const models = manifest.services?.modelProviders?.filter((provider) => provider.route === route.id);
                  return (
                    <div key={route.id}>
                      <bdi className="text-fg">{route.name}</bdi>
                      {models?.map(({ id, name }) => (
                        <p key={id}>模型供应商 · <bdi>{name}（{id}）</bdi>，选用后可接收对话和工具信息。</p>
                      ))}
                      <RouteDisclosure route={route} />
                    </div>
                  );
                })}
                {[...host].map(([id, item]) => item.supported && (
                  <p key={id}>
                    「<bdi>{[...item.entries].join('」、「')}</bdi>」启用后
                    {id.startsWith('state:')
                      ? grants.includes(id) ? '可显示状态' : '需另行授权才可显示状态'
                      : grants.includes(id) ? '可由你点击使用已授权的操作' : '可在点击时申请使用操作'}
                    「{item.label}」。
                  </p>
                ))}
              </>
            )}
            <p>确认后会中止当前插件请求。此前选用此插件的服务、协作和对话组合需要重新选择。</p>
            {!!plugin.manifest.services?.jobs?.length && (
              <p className="text-amber-500">确认后也会停止并清除此插件的长任务和进度。</p>
            )}
          </div>
          {!reset && (
            <PluginPermissions
              catalogOnly
              dynamicPermissions={dynamicPermissions}
              manifest={manifest}
              grants={grants}
              platform={platform}
              ui={ui}
              host={host}
              onChange={setGrants}
            />
          )}
        </>
      ) : <p role="status" className="text-body text-fg-secondary">动态能力没有变化。</p>}
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="secondary" className="hit-area" onClick={onBack}>返回管理</Button>
        {changed && (
          <Button variant={reset ? 'danger' : 'primary'} className="hit-area" onClick={() => onApply(grants)}>
            {reset ? '确认清除' : '确认更新'}
          </Button>
        )}
      </div>
    </>
  );
}

export function PluginCatalogReview({ catalog, plugin, platform, onBack, onChanged }: {
  catalog: ReturnType<typeof usePluginCatalog>;
  plugin: InstalledPlugin;
  platform: string;
  onBack: () => void;
  onChanged: (id: string, next: InstalledPlugin, message: string) => void;
}) {
  const { preview, reset } = catalog;
  const { name, id } = plugin.manifest;
  return (
    <>
      <p className="text-body font-medium text-fg"><bdi>{name}</bdi> · <bdi>{id}</bdi></p>
      {preview ? (
        <CatalogReview
          plugin={plugin}
          preview={preview}
          reset={reset}
          platform={platform}
          onBack={onBack}
          onApply={(grants) => void catalog.apply(plugin, grants, (next) =>
            onChanged(id, next, name + (reset ? ' 已清除动态能力' : ' 已更新动态能力')),
          )}
        />
      ) : !catalog.busy && (
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="secondary" className="hit-area" onClick={onBack}>返回管理</Button>
          <Button className="hit-area" onClick={() => void catalog.load(plugin, reset)}>重新预览</Button>
        </div>
      )}
    </>
  );
}
