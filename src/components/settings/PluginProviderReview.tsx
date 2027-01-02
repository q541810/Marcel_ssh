import { componentExchange } from '@/lib/pluginExchange';
import Button from '@/components/ui/Button';
import {
  builtinProviderLabel, canProvide, hasTaskEngine, providerLabels, requiredDependencies,
  type InstalledPlugin, type PluginManifest, type ProviderBinding,
} from '@/lib/localPlugins';

/** 安装前不得运行待安装包。沿用列表里本机已有的声明和授权，不猜测安装后的选择。 */
export function ProviderInstallReview({ manifest, installed, platform, nativeProvides }: {
  platform: string;
  manifest: PluginManifest;
  installed: InstalledPlugin[];
  nativeProvides?: string[];
}) {
  const existing = installed.filter((item) => item.manifest.id !== manifest.id);
  const overlaps = manifest.services?.providers?.flatMap(({ kind }) => {
    const others = existing.filter((item) => canProvide(item, kind));
    return others.length ? [{ kind, others }] : [];
  });
  const required = [
    ...requiredDependencies(manifest),
    ...Array.from(componentExchange(manifest.ui, platform).imports, ([id, version]) => ({ id, name: id, version, kind: 'component' as const }))
      .filter(({ id }) => manifest.permissions.required.includes('component.use:' + id)),
  ];
  const engines = hasTaskEngine(manifest, [...manifest.permissions.required, ...manifest.permissions.optional])
    ? existing.filter((item) => item.enabled && !item.problem && !item.needsRegrant &&
      item.services && hasTaskEngine(item.manifest, item.grants))
    : [];
  if (!overlaps?.length && !required.length && !engines.length) return null;
  return (
    <div className="space-y-1">
      {!!overlaps?.length && (
        <>
          <p>本机已有同类插件。安装后请在「服务提供方」中手动选择，每项只能选一个。</p>
          {overlaps.map(({ kind, others }) => (
            <p className="text-fg-secondary" key={kind}>
              {providerLabels[kind]} · {others.map((item) => (
                <bdi key={item.manifest.id}>「{item.manifest.name}」</bdi>
              ))}
            </p>
          ))}
        </>
      )}
      {!!engines.length && (
        <p>
          {engines.map((item) => <bdi key={item.manifest.id}>「{item.manifest.name}」</bdi>)}
          也能接管任务流程。每个对话组合只能启用一个任务引擎。
        </p>
      )}
      {required.map((item) => {
        const declared = existing.some(({ manifest: { services, ui, permissions } }) => item.kind === 'component'
          ? componentExchange(ui, platform, permissions).offers.some(({ id }) => id === item.id)
          : item.kind === 'capability'
          ? services?.provides?.some(({ id }) => id === item.id)
          : services?.publishes?.some(({ id, dispatch }) => id === item.id && dispatch === item.dispatch));
        return (
          <p key={item.kind + ':' + item.id}>
            必需项<bdi>「{item.name} · {item.version}」</bdi>
            {item.kind === 'capability' && nativeProvides?.includes(item.id)
              ? '安装后可在「插件协作」中选择「Marcel 内置实现」并确认。'
              : item.kind === 'event' && item.dispatch === 'around'
              ? declared ? '请在「插件协作」中检查接口版本，核对双方授权并选择发起方。'
                : '缺少支持环绕调用的发起方，请先安装对应插件，再在「插件协作」中连接。'
              : declared ? '请在「插件协作」中检查版本和授权并连接。' : '缺少提供方，请先安装对应插件，再在「插件协作」中连接。'}
          </p>
        );
      })}
    </div>
  );
}

export function ResetProvidersReview({ bindings, disabled, onCancel, onConfirm }: {
  bindings: ProviderBinding[];
  disabled: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <div className="space-y-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
      <p className="font-medium text-fg">恢复本机的 {bindings.length} 项服务设置？</p>
      <ul className="space-y-1">
        {bindings.map((binding) => (
          <li key={binding.kind}>
            {providerLabels[binding.kind]} · <bdi>{binding.name || binding.pluginId}</bdi>
            {' → '}{builtinProviderLabel(binding.kind)}
          </li>
        ))}
      </ul>
      <p>切换会中止使用原服务的请求。保留插件、账号和数据，不更改对话的插件组合。</p>
      <div className="flex flex-wrap justify-end gap-2 pt-1">
        <Button variant="secondary" size="sm" className="hit-area" disabled={disabled} onClick={onCancel}>
          取消
        </Button>
        <Button size="sm" className="hit-area" disabled={disabled} onClick={onConfirm}>
          确认全部恢复
        </Button>
      </div>
    </div>
  );
}
