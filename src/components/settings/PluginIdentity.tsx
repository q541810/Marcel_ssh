import { pluginActionOptions, type PluginManifest } from '@/lib/localPlugins';
import { runtimeFeatureLabel, runtimeLabel } from '@/lib/pluginRuntime';
import { uiPlatforms } from './pluginUiPermissions';

export function PluginIdentity({ manifest, digest }: { manifest: PluginManifest; digest?: string }) {
  const source = manifest.imported;
  return (
    <div className="space-y-1">
      <h3 className="text-title text-fg">{manifest.name}</h3>
      <p className="text-meta text-fg-secondary">{source ? <bdi>{source.sourceId}</bdi> : manifest.id} · {manifest.version}</p>
      {source && (
        <div className="rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
          <p className="text-fg">由「<bdi>{source.adapterName}</bdi>」{source.adapterVersion} 在本机转换</p>
          <p><bdi>{source.adapterId}</bdi> · 格式 <bdi>{source.format}</bdi></p>
          <p>此插件单独管理权限、账号和数据。停用转换插件不会停用它。</p>
        </div>
      )}
      {manifest.description && <p className="text-body text-fg-secondary">{manifest.description}</p>}
      <details className="pt-1 text-meta text-fg-secondary">
        <summary className="cursor-pointer py-1 focus-ring">查看操作、兼容范围和文件摘要</summary>
        {manifest.actions.length > 0 && (
          <p>可用操作 {pluginActionOptions(manifest).map(({ label }) => label).join('、')}</p>
        )}
        <p>适用平台 {uiPlatforms(manifest.platforms)}</p>
        <p>插件接口 {manifest.api} · {runtimeLabel(manifest.runtime)}</p>
        {!!manifest.runtimeFeatures?.length && (
          <p>所需功能 {manifest.runtimeFeatures.map(runtimeFeatureLabel).join('、')}</p>
        )}
        {manifest.app && <p>应用版本 {manifest.app}</p>}
        {source && (
          <>
            <p className="select-text">本机插件标识 <bdi>{manifest.id}</bdi></p>
            <p className="mt-1 select-text font-mono">原始文件 SHA-256<br />{source.sourceDigest}</p>
          </>
        )}
        {(digest || manifest.moduleSha256) && (
          <p className="mt-1 select-text font-mono">
            {source && '转换后'}{digest ? '插件包' : '模块'} SHA-256<br />{digest ?? manifest.moduleSha256}
          </p>
        )}
      </details>
    </div>
  );
}
