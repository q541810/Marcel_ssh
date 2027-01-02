import { useState } from 'react';
import Button from '@/components/ui/Button';
import Toggle from '@/components/ui/Toggle';
import { installPlugin, STORAGE_LOCAL, type InstalledPlugin, type Services } from '@/lib/localPlugins';
import type { PluginView } from './PluginDialog';
import type { usePluginRequest } from './usePluginRequest';

interface Props {
  view: Extract<PluginView, { kind: 'install' }>;
  open: boolean;
  grants: string[];
  disabled: boolean;
  request: ReturnType<typeof usePluginRequest>;
  onCancel: () => void;
  onChanged: (id: string, next: InstalledPlugin, message: string) => void;
}

/** 从文件替换和变更包热重载共用这份预览；版本范围由宿主在交出旧数据前复核。 */
export function PluginInstallActions({ view, open, grants, disabled, request, onCancel, onChanged }: Props) {
  const { path, preview, importer } = view;
  const { manifest, current, digest } = preview;
  const migration = manifest.services?.migration;
  const eligible = preview.migrationCompatible === true && migration && (migration.keys?.length || migration.settings?.length) &&
    current?.enabled && !current.problem && !current.needsRegrant &&
    current.manifest.id === manifest.id && current.digest !== digest &&
    !importer && !current.manifest.imported && !manifest.imported &&
    current.grants.includes(STORAGE_LOCAL) && grants.includes(STORAGE_LOCAL);

  function install(migrate?: true) {
    if (disabled || (migrate && !eligible)) return;
    const result = migrate ? '已迁移数据并启用' : '已安装并启用';
    void request.run(
      (id) => migrate
        ? installPlugin(path, preview, grants, id, importer, true)
        : installPlugin(path, preview, grants, id, importer),
      (next) => onChanged(manifest.id, next, `${manifest.name} ${manifest.version} ${result}`),
    );
  }

  // 关闭动画期间弹层仍挂载。重新打开、换包或改变授权时，不能沿用上一次的选择或确认。
  return (
    <InstallReview
      key={JSON.stringify([open, path, manifest.id, current?.revision, current?.digest, digest, grants, eligible])}
      migration={eligible ? migration : null} replacing={!!current} disabled={disabled}
      clear={request.clear} onCancel={onCancel} onInstall={install}
    />
  );
}

function Names({ label, names }: { label: string; names?: string[] }) {
  if (!names?.length) return null;
  return (
    <div className="flex flex-wrap items-baseline gap-1">
      <span>{label}：</span>
      {names.map((name) => (
        <bdi key={name} className="max-w-full select-text rounded-sm bg-fill px-1 font-mono text-fg">{name}</bdi>
      ))}
    </div>
  );
}

function InstallReview({ migration, replacing, disabled, clear, onCancel, onInstall }: {
  migration: Services['migration'];
  replacing: boolean;
  disabled: boolean;
  clear: () => void;
  onCancel: () => void;
  onInstall: (migrate?: true) => void;
}) {
  const [step, setStep] = useState<'off' | 'selected' | 'confirm'>('off');
  const confirming = step === 'confirm';
  return (
    <>
      {migration && (
        <section className="w-full space-y-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary" aria-label="旧版数据迁移">
          <div className="flex items-center justify-between gap-3">
            <h4 className="text-body font-medium text-fg" aria-live="polite">
              {confirming ? '允许新代码读取这些旧版数据吗？' : '迁移旧版数据'}
            </h4>
            {!confirming && (
              <Toggle ariaLabel="迁移旧版数据" checked={step === 'selected'} disabled={disabled}
                onChange={(checked) => { clear(); setStep(checked ? 'selected' : 'off'); }} />
            )}
          </div>
          <p>旧版本符合迁移范围 <bdi>{migration.from}</bdi>。单独确认后，新代码会读取旧包中以下项目的值，可能包含敏感信息。</p>
          <Names label="全局键名" names={migration.keys} />
          <Names label="设置名" names={migration.settings} />
          <p>不迁移账号、凭据和授权。迁移失败会保留旧版本，也可以不迁移直接替换。</p>
        </section>
      )}
      {confirming ? (
        <>
          <Button key="back" autoFocus variant="secondary" className="hit-area" onClick={() => setStep('off')}>返回</Button>
          <Button key="migrate" className="hit-area" disabled={disabled} onClick={() => { setStep('off'); onInstall(true); }}>
            确认迁移并替换
          </Button>
        </>
      ) : (
        <>
          <Button variant="secondary" className="hit-area" onClick={onCancel}>取消</Button>
          <Button className="hit-area" disabled={disabled}
            onClick={() => step === 'selected' ? setStep('confirm') : onInstall()}>
            {replacing ? '替换并启用' : '安装并启用'}
          </Button>
        </>
      )}
    </>
  );
}
