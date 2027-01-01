import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Check, ChevronRight, Layers, Pencil, Plus } from 'lucide-react';
import Button from '@/components/ui/Button';
import type { PluginControls } from '@/components/settings/PluginDialog';
import { getErrorMessage, parseAppError } from '@/lib/errors';
import { modelFullLabel } from '@/lib/llmRegistry';
import {
  canProvide, listSettingsPlugins, pluginProviders, providerLabels, subscribePluginChanges,
  toolProviderLabels, type InstalledPlugin, type ProviderBinding,
} from '@/lib/localPlugins';
import { bindingUnavailable, listPluginExchange, needsExchange } from '@/lib/pluginExchange';
import {
  changeProfile, listProfiles, newProfile, profileIssue, profileKinds, profileModelIssue,
  type PluginProfile, type ProfileCatalog, type ProfileChange, type ProfileDraft, type ProfileState,
} from '@/lib/pluginProfiles';
import type { LlmRegistry } from '@/lib/types';
import { PluginProfilesEditor } from './PluginProfilesEditor';

export interface ProfileSession {
  conversationId: string | null;
  registry: LlmRegistry;
  setConversationModel: (conversationId: string, modelId: string, scope: 'conversationOnly') => Promise<void>;
}

/** 只在模式菜单可见时读本机组合。免得每个常驻对话都去读取插件账号和权限。 */
export function PluginProfilesOption({ conversationId, onClick }: {
  conversationId: string | null; onClick: () => void;
}) {
  const [label, setLabel] = useState('正在读取…');
  useEffect(() => {
    if (!conversationId) return;
    let active = true;
    void listProfiles(conversationId).then(({ activeId, profiles }) => {
      if (!active) return;
      const current = profiles.find((p) => p.id === activeId);
      if (!activeId) setLabel('跟随全局');
      else setLabel(current && !current.problem ? current.name : '组合已失效');
    }).catch(() => { if (active) setLabel('点此重试'); });
    return () => { active = false; };
  }, [conversationId]);
  return (
    <div className="mt-1 shrink-0 border-t border-edge-subtle pt-1">
      <button type="button" aria-label="插件组合" aria-haspopup="dialog" disabled={!conversationId}
        className="pressable focus-ring flex w-full items-center gap-1.5 rounded-lg px-3 py-2.5 text-body text-fg hover:bg-fill-soft active:bg-fill disabled:opacity-50"
        onClick={onClick}>
        <Layers size={15} aria-hidden className="shrink-0 text-fg-secondary" />
        <span className="shrink-0">插件组合</span>
        <bdi className="min-w-0 flex-1 truncate text-right text-meta text-fg-secondary">
          {conversationId ? label : '请先打开对话'}
        </bdi>
        <ChevronRight size={14} aria-hidden className="shrink-0 text-fg-tertiary" />
      </button>
    </div>
  );
}

type Roster = Omit<ProfileCatalog, 'registry'>;
async function readRoster(shared?: InstalledPlugin[]): Promise<Roster> {
  const plugins = shared ?? await listSettingsPlugins();
  const bindings = plugins.some((plugin) => needsExchange(plugin.manifest.services))
    ? await listPluginExchange() : [];
  return { plugins, bindings };
}

function GlobalServices({ rows, roster }: { rows: ProviderBinding[]; roster?: Roster }) {
  const custom = rows.filter((row) => row.pluginId && profileKinds.includes(row.kind));
  if (!custom.length) return null;
  return (
    <div className="mt-1 space-y-1 text-meta text-fg-secondary">
      {custom.map(({ kind, pluginId, revision, name }) => {
        const plugin = roster?.plugins.find((p) => p.manifest.id === pluginId && p.revision === revision);
        const expired = !revision || (!!roster && (!plugin || !canProvide(plugin, kind)));
        const missing = roster?.bindings.some((dep) => dep.consumerId === pluginId && dep.kind !== 'component' && dep.required &&
          bindingUnavailable(dep, revision));
        return (
          <p key={kind}>
            {kind in toolProviderLabels && '替换工具 · '}{providerLabels[kind]} · <bdi>{name || pluginId}</bdi>
            {name && <>（<bdi>{pluginId}</bdi>）</>}
            {(expired || missing) && <span className="text-amber-500">
              {' · '}{expired ? '已失效' : '缺少协作插件'}，请到本机插件设置检查
            </span>}
          </p>
        );
      })}
    </div>
  );
}

interface DialogProps extends PluginControls, ProfileSession {
  open: boolean;
  conversationId: string;
  onClose: () => void;
}

function ProfileRow({ profile, registry, active, issue, busy, onEdit, onApply }: {
  profile: PluginProfile;
  registry: LlmRegistry;
  active: boolean;
  issue: string | null;
  busy: boolean;
  onEdit: () => void;
  onApply: () => void;
}) {
  const { name, plugins, providers, modelId } = profile;
  const showIds = new Set(plugins.map((plugin) => plugin.name)).size < plugins.length;
  const services = providers.filter(({ pluginId }) => pluginId);
  return (
    <div className="space-y-1 rounded-xl border border-edge-subtle p-3">
      <div className="flex items-center justify-between gap-3">
        <h3 className="min-w-0 flex-1 font-medium"><bdi>{name}</bdi></h3>
        {active && <span className="inline-flex shrink-0 items-center gap-1 text-meta text-indigo-400">
          <Check size={14} aria-hidden />当前组合
        </span>}
      </div>
      <p className="text-meta text-fg-secondary">
        {plugins.length > 1 ? 'Agent 处理顺序 · ' : plugins.length ? '参与插件 · ' : '不使用 Agent 插件'}
        {plugins.map((plugin, index) => (
          <span key={plugin.id}>
            {index > 0 && ' → '}<bdi>{plugin.name}</bdi>{showIds && <>（<bdi>{plugin.id}</bdi>）</>}
          </span>
        ))}
      </p>
      {services.map(({ kind, pluginId }) => {
        const plugin = plugins.find((member) => member.id === pluginId);
        return (
          <p key={kind} className="text-meta text-fg-secondary">
            {kind in toolProviderLabels && '替换工具 · '}{providerLabels[kind]} · <bdi>{plugin?.name || pluginId}</bdi>
            {showIds && <>（<bdi>{pluginId}</bdi>）</>}
            {!plugin?.revision && <span className="text-amber-500"> · 已失效</span>}
          </p>
        );
      })}
      {!services.length && <p className="text-meta text-fg-secondary">沿用内置服务和工具，图片生成关闭。</p>}
      <p className="text-meta text-fg-secondary">
        {modelId ? <>选用时切换到 <bdi>{modelFullLabel(registry, modelId) || '已移除的模型'}</bdi></> : '保持当前模型'}
      </p>
      {issue && <p className="text-meta text-amber-500">{issue}</p>}
      <div className="flex flex-wrap justify-end gap-2 pt-1">
        <Button type="button" variant="ghost" disabled={busy} aria-label={'编辑组合 ' + name}
          className="hit-area" onClick={onEdit}>
          <Pencil size={14} aria-hidden />编辑
        </Button>
        {(!active || modelId) && <Button type="button" variant="secondary" className="hit-area"
          aria-label={(active ? '重新选用组合 ' : '选用组合 ') + name}
          disabled={busy || !!issue} onClick={onApply}>{active ? '重新选用' : '选用'}</Button>}
      </div>
    </div>
  );
}

export function PluginProfiles({
  Sheet, Picker, open, onClose, conversationId, registry, setConversationModel,
}: DialogProps) {
  const [profiles, setProfiles] = useState<ProfileState>();
  const [roster, setRoster] = useState<Roster>();
  const [globalServices, setGlobalServices] = useState<ProviderBinding[]>();
  const [globalError, setGlobalError] = useState('');
  const [draft, setDraft] = useState<ProfileDraft>();
  const [editorOpen, setEditorOpen] = useState(false);
  const [fetching, setFetching] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const version = useRef(0);
  const invalidate = useCallback(() => ++version.current, []);
  const saving = useRef(false);
  const stale = useRef(false);
  const currentRegistry = useRef(registry);
  useLayoutEffect(() => { currentRegistry.current = registry; }, [registry]);
  const catalog = roster && { ...roster, registry };

  const reload = useCallback((shared?: InstalledPlugin[]) => {
    if (saving.current) {
      stale.current = true;
      return;
    }
    const token = invalidate();
    setFetching(true);
    setMessage('');
    setError('');
    void Promise.allSettled([listProfiles(conversationId), readRoster(shared), pluginProviders()])
      .then(([state, list, services]) => {
        if (token !== version.current) return;
        // 插件清单不可读时，仍允许明确恢复全局选择。
        setProfiles(state.status === 'fulfilled' ? state.value : undefined);
        setRoster(list.status === 'fulfilled' ? list.value : undefined);
        setGlobalServices(services.status === 'fulfilled' ? services.value : undefined);
        setGlobalError(services.status === 'rejected' ? getErrorMessage(services.reason) : '');
        if (state.status === 'rejected') setError(getErrorMessage(state.reason));
        else if (list.status === 'rejected') setError(getErrorMessage(list.reason));
        setFetching(false);
      });
  }, [conversationId, invalidate]);

  useLayoutEffect(() => {
    if (!open) return;
    setDraft(undefined);
    setEditorOpen(false);
    reload();
    const unsubscribe = subscribePluginChanges(reload);
    return () => { unsubscribe(); invalidate(); };
  }, [open, reload, invalidate]);

  function edit(next?: ProfileDraft) {
    if (next) setDraft(next);
    setEditorOpen(!!next);
    setMessage('');
    setError('');
  }

  async function submit(change: ProfileChange) {
    if (!open || !profiles || saving.current || fetching) return;
    const token = invalidate();
    saving.current = true;
    let modelIssue = '';
    setBusy(true);
    setMessage('');
    setError('');
    try {
      const state = await changeProfile(conversationId, change);
      if (token !== version.current) return;
      setProfiles(state);
      setEditorOpen(false);
      if (change.op === 'select') {
        const selected = state.profiles.find((p) => p.id === change.id);
        if (selected?.modelId && roster) {
          // 两次写入各自有结果。组合已生效而模型写入失败时明确提示，不冒用备用模型。
          const issue = profileModelIssue(selected.modelId, { ...roster, registry: currentRegistry.current });
          if (issue || stale.current) {
            modelIssue = '组合已切换，模型未更改。' + (issue || '插件已变化，请核对后重新选用。');
            return;
          }
          try {
            await setConversationModel(conversationId, selected.modelId, 'conversationOnly');
          } catch (reason) {
            modelIssue = '组合已切换，模型切换失败，请重试或手动选择模型。' + getErrorMessage(reason);
            return;
          }
          if (token !== version.current) return;
        }
        setMessage(selected ? '已选用「' + selected.name + '」' : '本对话已恢复全局设置');
      } else {
        setMessage(change.op === 'remove' ? '已删除组合'
          : change.profile.id ? '已保存组合' : '已保存，请点「选用」应用到本对话');
      }
    } catch (reason) {
      if (token !== version.current) return;
      const { kind, message } = parseAppError(reason);
      if (kind === 'PluginConflict') {
        setEditorOpen(false);
        stale.current = true;
      }
      setError(message);
    } finally {
      saving.current = false;
      if (token === version.current) {
        setBusy(false);
        if (stale.current) {
          stale.current = false;
          reload();
          setError('插件或组合已发生变化，请核对后重新选择。');
        }
        if (modelIssue) setError(modelIssue);
      }
    }
  }

  const disabled = busy || fetching;
  const editing = profiles?.profiles.find((p) => p.id === draft?.id);
  const select = (profile?: PluginProfile) => profiles && void submit({
    op: 'select', id: profile?.id ?? null, revision: profile?.revision ?? null, selection: profiles.selection,
  });
  const feedback = (
    <div aria-live="polite" className="space-y-2 empty:hidden">
      {error && <div className="flex items-center gap-2 text-red-500">
        <p role="alert" className="min-w-0 flex-1">{error}</p>
        {(!editorOpen || !roster) && <Button type="button" variant="secondary" disabled={disabled} onClick={() => reload()}>刷新</Button>}
      </div>}
      {message && <p role="status" className="text-indigo-400">{message}</p>}
      {disabled && <p role="status" className="text-meta text-fg-secondary">{busy ? '正在保存…' : '正在读取…'}</p>}
    </div>
  );
  return (
    <>
      <Sheet title="插件组合" open={open} onClose={onClose} dismissible={!busy}>
        <div className="min-w-0 space-y-3 px-4 pb-4 text-body text-fg wrap-anywhere">
          <p className="text-meta leading-relaxed text-fg-secondary">
            组合只保存在本机，不改变全局插件设置。新任务生效，中途插话仍使用原任务的插件。
          </p>
          {!editorOpen && feedback}
          {profiles && (
            <>
              <div className="flex items-center gap-2 rounded-lg bg-fill-soft p-3">
                <div className="min-w-0 flex-1">
                  <p className="font-medium">跟随全局</p>
                  <p className="mt-1 text-meta text-fg-secondary">使用本机插件设置，保持当前模型。</p>
                  {globalServices && <GlobalServices rows={globalServices} roster={roster} />}
                  {globalError && <p className="mt-1 text-meta text-amber-500">
                    全局服务读取失败，{globalError}
                    <Button type="button" variant="ghost" size="sm" className="hit-area"
                      disabled={disabled} onClick={() => reload()}>重新读取</Button>
                  </p>}
                </div>
                {profiles.activeId === null
                  ? <Check aria-label="当前跟随全局" className="shrink-0 text-indigo-400" size={16} />
                  : <Button type="button" variant="secondary" className="hit-area" onClick={() => select()}
                      disabled={disabled}>恢复全局</Button>}
              </div>
              <div className="flex items-center justify-between gap-2">
                <h3 className="font-medium">本机组合</h3>
                <Button type="button" className="hit-area" variant="secondary" disabled={disabled || !catalog}
                  onClick={() => edit(newProfile())}><Plus size={15} aria-hidden />新建组合</Button>
              </div>
              {profiles.profiles.length === 0 && <p className="py-3 text-center text-meta text-fg-secondary">
                还没有组合。可以为日常聊天、巡检等场景分别创建。
              </p>}
              {profiles.profiles.map((profile) => (
                <ProfileRow key={profile.id} profile={profile} registry={registry}
                  busy={disabled || !catalog} active={profiles.activeId === profile.id}
                  issue={profile.problem || (catalog ? profileIssue(profile, catalog)?.message ?? null : null)}
                  onEdit={() => edit(profile)} onApply={() => select(profile)}
                />
              ))}
            </>
          )}
        </div>
      </Sheet>
      <Sheet title={draft?.id ? '编辑插件组合' : '新建插件组合'}
        open={open && editorOpen} onClose={() => edit()} dismissible={!busy}>
        <div className="space-y-3 px-4 pb-4 text-body text-fg wrap-anywhere [contain:inline-size]">
          {draft && catalog && (
            <PluginProfilesEditor key={draft.id} Picker={Picker} draft={draft} catalog={catalog}
              inUse={editing?.inUse ?? 0} busy={disabled || !editorOpen} onChange={setDraft}
              onSubmit={(change) => void submit(change)} onCancel={() => edit()} />
          )}
          {editorOpen && feedback}
        </div>
      </Sheet>
    </>
  );
}
