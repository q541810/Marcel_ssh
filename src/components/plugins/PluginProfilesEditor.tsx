import { useState } from 'react';
import { AlertTriangle, Check, Plus, X } from 'lucide-react';
import Button from '@/components/ui/Button';
import type { PluginControls } from '@/components/settings/PluginDialog';
import { PluginAccessSummary } from '@/components/settings/PluginModelDisclosure';
import { ProviderDisclosure } from '@/components/settings/PluginPermissions';
import {
  canProvide, hookPermission, pluginAccountIssue, profileHookLabels, providerLabels, providerPermission, toolPermission,
  type InstalledPlugin, type ProviderKind,
} from '@/lib/localPlugins';
import { modelFullLabel } from '@/lib/llmRegistry';
import {
  canParticipate, profileIssue, profileKinds, profileModelIssue, saveProfile,
  type ProfileCatalog, type ProfileChange, type ProfileDraft, type ProfileMember,
} from '@/lib/pluginProfiles';

function describePlugin({ manifest, grants }: InstalledPlugin) {
  const spec = manifest.services;
  const tools = spec?.tools?.filter((tool) => grants.includes(toolPermission(tool))).length;
  const enabled = spec?.hooks?.filter((hook) => grants.includes(hookPermission(hook))) ?? [];
  const hooks = enabled.filter(({ event }) => !(event in profileHookLabels)).length;
  return [
    tools && tools + ' 项工具', hooks && hooks + ' 类自动处理',
    ...enabled.flatMap(({ event }) => event in profileHookLabels
      ? [profileHookLabels[event as keyof typeof profileHookLabels]] : []),
    grants.some((id) => /^(provide|require|publish|subscribe):/.test(id)) && '插件协作',
    ...spec?.providers?.filter(({ kind }) => profileKinds.includes(kind) && grants.includes(providerPermission(kind)))
      .map(({ kind }) => providerLabels[kind]) ?? [],
  ].filter(Boolean).join(' · ') || '请先在本机插件中授权所需功能';
}

function PluginDetail({ plugin }: { plugin: InstalledPlugin }) {
  const issue = pluginAccountIssue(plugin);
  return (
    <details className="mb-1 px-2 pb-2 text-meta text-fg-secondary">
      <summary className="focus-ring cursor-pointer py-1">查看版本和访问范围</summary>
      <p><bdi>{plugin.manifest.id}</bdi> · {plugin.manifest.version}</p>
      <PluginAccessSummary plugin={plugin} />
      {issue && <p className="text-amber-500">{issue}</p>}
    </details>
  );
}

function builtinLabel(kind: ProviderKind) {
  return kind === 'imageGeneration' ? '不使用' : '内置服务';
}

interface EditorProps {
  Picker: PluginControls['Picker'];
  draft: ProfileDraft;
  onChange: (draft: ProfileDraft) => void;
  catalog: ProfileCatalog;
  inUse: number;
  busy: boolean;
  onSubmit: (change: ProfileChange) => void;
  onCancel: () => void;
}

export function PluginProfilesEditor({
  Picker, draft, onChange, catalog, inUse, busy, onSubmit, onCancel,
}: EditorProps) {
  const [removing, setRemoving] = useState(false);
  const current = catalog.plugins.filter(canParticipate);
  const active = current.filter((p) => draft.plugins.some((m) =>
    m.id === p.manifest.id && m.revision === p.revision));
  const invalid = draft.plugins.filter((m) => !active.some((p) => p.manifest.id === m.id));
  const providers = draft.providers.filter(({ kind, pluginId }) => profileKinds.includes(kind) &&
    (pluginId || active.some((plugin) => canProvide(plugin, kind))));
  const issue = profileIssue(draft, catalog);
  const update = (next: Partial<ProfileDraft>) => onChange({ ...draft, ...next });
  const pick = (id: string, add?: InstalledPlugin) => {
    const plugins: ProfileMember[] = draft.plugins.filter((p) => p.id !== id);
    if (add) plugins.push({ id, name: add.manifest.name, revision: add.revision });
    // 服务仍保留原目标。只有用户明确切换后，才把内置或其他插件写入组合。
    update({ plugins });
  };
  const modelOptions = catalog.registry.models.map(({ id }) => {
    const issue = profileModelIssue(id, catalog);
    return {
      value: id, label: modelFullLabel(catalog.registry, id),
      disabled: !!issue, hint: issue || undefined,
    };
  });
  const { id, revision } = draft;
  if (removing && id && revision) {
    return (
      <div className="space-y-3">
        <p>确定删除「<bdi>{draft.name}</bdi>」？插件、账号和数据都会保留。</p>
        {inUse > 0 && (
          <p className="text-amber-500">
            正在使用它的 {inUse} 个对话将恢复全局插件和服务设置，各对话的模型保持不变。
          </p>
        )}
        <div className="flex flex-wrap justify-end gap-2">
          <Button type="button" disabled={busy} variant="secondary" onClick={() => setRemoving(false)}>取消</Button>
          <Button type="button" variant="danger" loading={busy}
            onClick={() => onSubmit({ op: 'remove', id, revision, detach: inUse > 0 })}>
            {inUse ? '恢复全局并删除' : '确认删除'}
          </Button>
        </div>
      </div>
    );
  }
  return (
    <div className="min-w-0 space-y-4">
      <label className="block">
        组合名称
        <input type="text" placeholder="例如，服务器巡检" className="field mt-1 h-9 w-full rounded-lg px-3"
          disabled={busy} value={draft.name} onChange={(e) => update({ name: e.target.value })} />
      </label>
      <section className="space-y-1">
        <p>选择组合时使用的模型</p>
        <Picker ariaLabel="组合模型" disabled={busy}
          value={draft.modelId ?? ''} onChange={(value) => update({ modelId: value || null })}
          options={[
            { label: '保持当前模型', value: '' },
            ...(draft.modelId && !modelOptions.some((o) => o.value === draft.modelId)
              ? [{ label: '原模型已移除', value: draft.modelId, disabled: true }] : []),
            ...modelOptions,
          ]} />
        <p className="text-meta text-fg-secondary">只在选用时切换本对话的模型，之后可以手动更改。</p>
      </section>
      <section>
        <h3 className="font-medium">参与对话的插件 · {active.length}</h3>
        <p className="mt-1 text-meta text-fg-secondary">
          勾选后，已授权的工具和自动处理一起生效。需要配合使用的插件请一并勾选。
          不选则本对话关闭这些扩展。模型渠道和界面入口单独管理。
        </p>
        <p className="mt-1 text-meta text-fg-secondary">
          对话服务在组合中单独选择，默认使用内置服务，图片生成默认关闭。文件、历史搜索、通知和任务排序沿用本机设置。
        </p>
        {invalid.map((p) => (
          <div key={p.id} className="mt-2 flex items-center gap-2 rounded-lg bg-amber-500/10 p-2 text-meta">
            <AlertTriangle className="shrink-0 text-amber-500" size={14} aria-hidden />
            <span className="min-w-0 flex-1"><bdi>{p.name}</bdi> · 已失效，移除或在下方重选</span>
            <Button type="button" size="sm" variant="secondary" disabled={busy}
              aria-label={'移除失效插件 ' + p.name} onClick={() => pick(p.id)}>
              <X size={14} aria-hidden />移除
            </Button>
          </div>
        ))}
        {!current.length && <p className="mt-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
          暂无可用的 Agent 插件。可到设置里的「本机插件」安装并授权。
        </p>}
        <div className="mt-2 divide-y divide-edge-subtle">
          {current.map((plugin) => {
            const selected = active.includes(plugin);
            const { name, id } = plugin.manifest;
            return (
              <div key={id}>
                <button type="button" className="pressable focus-ring flex w-full items-center gap-3 rounded-lg p-2 text-left hover:bg-fill-soft active:bg-fill disabled:opacity-50"
                  role="checkbox" aria-label={name + ' · ' + id} aria-checked={selected} disabled={busy}
                  onClick={() => pick(id, selected ? undefined : plugin)}>
                  <span className="min-w-0 flex-1">
                    <bdi className="block font-medium">{name}</bdi>
                    <bdi className="block text-meta text-fg-secondary">{id} · {plugin.manifest.version}</bdi>
                    <span className="mt-1 block text-meta text-fg-secondary">{describePlugin(plugin)}</span>
                  </span>
                  {selected
                    ? <Check size={17} aria-hidden className="shrink-0 text-indigo-400" />
                    : <Plus size={17} aria-hidden className="shrink-0 text-fg-tertiary" />}
                </button>
                {selected && <PluginDetail plugin={plugin} />}
              </div>
            );
          })}
        </div>
      </section>
      {!!providers.length && <section className="space-y-3">
        <div>
          <h3 className="font-medium">服务提供方</h3>
          <p className="mt-1 text-meta text-fg-secondary">可选择上方已勾选且获授权的插件。仍遵守各项服务的总开关。</p>
        </div>
        {providers.map(({ kind, pluginId }) => {
          const candidates = active.filter((p) => canProvide(p, kind));
          const selected = candidates.find((p) => p.manifest.id === pluginId);
          const label = providerLabels[kind];
          return (
            <div className="space-y-1" key={kind}>
              <p>{label}</p>
              <Picker ariaLabel={label} disabled={busy} value={pluginId ?? ''}
                onChange={(value) => update({
                  providers: draft.providers.map((item) => item.kind === kind
                    ? { kind, pluginId: value || null } : item),
                })}
                options={[
                  ...(pluginId && !selected
                    ? [{ label: '原选择不可用，请重选', value: pluginId, disabled: true }] : []),
                  { value: '', label: builtinLabel(kind) },
                  ...candidates.map(({ manifest }) => ({
                    value: manifest.id, label: manifest.name, hint: manifest.id + ' · ' + manifest.version,
                  })),
                ]}
              />
              {selected && <p className="text-meta text-fg-secondary">
                <ProviderDisclosure kind={kind} grants={selected.grants} />
              </p>}
            </div>
          );
        })}
      </section>}
      {inUse > 0 && <p className="text-meta text-amber-500">
        保存会更新使用此组合的 {inUse} 个对话。模型仅在重新选用时切换。
      </p>}
      {issue && <p role="status" className="text-meta text-amber-500">{issue}</p>}
      <div className="flex flex-wrap items-center justify-end gap-2">
        {id && <Button type="button" variant="ghost" className="mr-auto text-red-500"
          disabled={busy} onClick={() => setRemoving(true)}>删除组合</Button>}
        <Button type="button" variant="secondary" disabled={busy} onClick={onCancel}>取消</Button>
        <Button type="button" loading={busy} disabled={!draft.name.trim() || !!issue}
          onClick={() => onSubmit(saveProfile(draft))}>保存组合</Button>
      </div>
    </div>
  );
}
