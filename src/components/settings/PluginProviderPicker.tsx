import { useEffect, useMemo, useRef, useState } from 'react';
import Button from '@/components/ui/Button';
import { getErrorMessage, parseAppError } from '@/lib/errors';
import { routeCanSend, routeMayWrite } from '@/lib/pluginNetwork';
import { listPluginExchange, needsExchange, type ExchangeBinding } from '@/lib/pluginExchange';
import {
  builtinProviderLabel as builtin,
  canProvide,
  FILES_READ,
  FILES_WRITE,
  grantedRoutes,
  invalidProviderReason,
  listSettingsPlugins,
  pluginAccountIssue,
  pluginProviders,
  pluginResetProviders,
  pluginSelectProvider,
  profileProviderLabels,
  providerDependencyIssue,
  providerLabels,
  subscribePluginChanges,
  toolProviderLabels,
  type InstalledPlugin,
  type ProviderBinding,
  type ProviderKind,
} from '@/lib/localPlugins';
import type { PluginControls } from './PluginDialog';
import { PluginAccessSummary } from './PluginModelDisclosure';
import { ProviderDisclosure } from './PluginPermissions';
import { ResetProvidersReview } from './PluginProviderReview';
import { usePluginRequest } from './usePluginRequest';

interface Props {
  Picker: PluginControls['Picker'];
  kind?: ProviderKind;
  active?: boolean;
  disabled?: boolean;
  /** 插件页复用已载入的清单，避免再次读取密钥链。独立设置页按需读取。 */
  plugins?: InstalledPlugin[];
  exchange?: { rows: ExchangeBinding[] | null; error: string };
  /** 同修订的账号失效、数据写入只更新展示，不影响已选目标或候选项身份。 */
  withSummary?: (plugin: InstalledPlugin) => InstalledPlugin;
  onConflict?: (message: string) => void;
  onBinding?: (binding: ProviderBinding | null) => void;
  /** 与选择器共享同次读取的授权信息，避免单独查清单时撞上切换或换包。 */
  onResolved?: (binding: ProviderBinding | null, plugin?: InstalledPlugin, error?: string) => void;
}

interface Snapshot {
  plugins: InstalledPlugin[];
  bindings: ProviderBinding[];
  exchange?: Props['exchange'];
}

type Draft = { binding: ProviderBinding; target: InstalledPlugin | null } | 'reset' | null;

function ProviderAccess({ kind, plugin }: { kind: ProviderKind; plugin: InstalledPlugin }) {
  const issue = pluginAccountIssue(plugin);
  const routes = grantedRoutes(plugin.manifest, plugin.grants);
  return (
    <div className="space-y-2 text-meta text-fg-secondary">
      <p className="text-fg">
        <bdi>{plugin.manifest.name}</bdi> · <bdi>{plugin.manifest.id}</bdi> · {plugin.manifest.version}
      </p>
      <p><ProviderDisclosure kind={kind} grants={plugin.grants} /></p>
      {kind === 'imageGeneration' && (
        <>
          {plugin.grants.includes(FILES_READ) && <p>可读取你为本次调用手选的文件。{routes.some(routeCanSend) && '文件内容可能上传到以下服务。'}</p>}
          {plugin.grants.includes(FILES_WRITE) && <p>生成的附件保存在本机。</p>}
        </>
      )}
      <PluginAccessSummary plugin={plugin} tools={kind in toolProviderLabels} />
      {routes.some(routeMayWrite) && <p>请求可能在服务端写入或更改数据。</p>}
      {issue && <p className="text-amber-500">{issue}。</p>}
    </div>
  );
}

function ProviderConfirmation({ binding, target, disabled, onCancel, onConfirm }: {
  binding: ProviderBinding;
  target: InstalledPlugin | null;
  disabled: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { kind, pluginId } = binding;
  const label = providerLabels[kind];
  return (
    <div className="space-y-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
      <p className="font-medium text-fg">
        {target?.manifest.id === pluginId ? (
          <>重新选择「<bdi>{target.manifest.name}</bdi>」提供{label}</>
        ) : (
          <>将{label}从「<bdi>{binding.name || pluginId || builtin(kind)}</bdi>
            {binding.name && target?.manifest.name === binding.name && <> · <bdi>{pluginId}</bdi></>}
            」切换为「<bdi>{target?.manifest.name ?? builtin(kind)}</bdi>」</>
        )}
      </p>
      {target && <ProviderAccess kind={kind} plugin={target} />}
      {kind in profileProviderLabels && <p>已选用插件组合的对话仍按组合中的{label}设置执行。</p>}
      <p>切换会中止正在使用原服务的请求。已有数据原样保留，不会自动迁移。</p>
      <div className="flex flex-wrap justify-end gap-2 pt-1">
        <Button variant="secondary" size="sm" className="hit-area" disabled={disabled} onClick={onCancel}>
          取消
        </Button>
        <Button size="sm" className="hit-area" disabled={disabled} onClick={onConfirm}>
          确认切换
        </Button>
      </div>
    </div>
  );
}

interface ResetProps {
  binding: ProviderBinding;
  onConflict?: () => void;
}

/** 内置工具设置已有当前选择。切回时不需要读取插件清单或探测模型密钥。 */
export function PluginProviderReset(props: ResetProps) {
  const { kind, pluginId, selection, revision } = props.binding;
  if (!pluginId || kind === 'imageGeneration') return null;
  return <ResetAction key={kind + ':' + selection + ':' + revision} {...props} />;
}

function ResetAction({ binding, onConflict }: ResetProps) {
  const [pending, setPending] = useState(false);
  const [conflict, setConflict] = useState('');
  const request = usePluginRequest((message) => {
    setPending(false);
    setConflict(message);
    onConflict?.();
  });
  const error = conflict || request.feedback?.message;
  const edit = (next: boolean) => {
    request.clear();
    setConflict('');
    setPending(next);
  };
  return (
    <div className="min-w-0 space-y-2 wrap-anywhere">
      {pending ? (
        <ProviderConfirmation
          binding={binding}
          target={null}
          disabled={request.busy}
          onCancel={() => edit(false)}
          onConfirm={() => void request.run(
            () => pluginSelectProvider(binding.kind, binding.selection, null),
            () => setPending(false),
            { cancellable: false },
          )}
        />
      ) : (
        <Button variant="secondary" size="sm" className="hit-area" onClick={() => edit(true)}>
          切回内置
        </Button>
      )}
      {request.busy && <p role="status" className="text-meta text-fg-secondary">正在切换…</p>}
      {error && <p role="alert" className="text-meta text-red-500">{error}</p>}
    </div>
  );
}

function ProviderRow({ binding, plugins, issues, Picker, disabled, showLabel, draft, setDraft, onConfirm, withSummary }: {
  binding: ProviderBinding;
  plugins: InstalledPlugin[];
  issues: Map<string, string>;
  Picker: Props['Picker'];
  disabled: boolean;
  showLabel: boolean;
  withSummary?: Props['withSummary'];
  draft?: InstalledPlugin | null;
  setDraft: (target?: InstalledPlugin | null) => void;
  onConfirm: () => void;
}) {
  const { kind, pluginId, revision } = binding;
  const label = providerLabels[kind];
  const candidates = plugins.filter((plugin) => canProvide(plugin, kind));
  const blocked = candidates.filter((item) => issues.has(item.manifest.id));
  const current = candidates.find((item) => item.manifest.id === pluginId && item.revision === revision);
  const invalid = !!pluginId && !current;
  // 失效项与同名重装后的候选项分开。两端点选当前项都不会触发 onChange。
  const currentKey = invalid ? 'invalid' : current ? 'plugin:' + pluginId : 'builtin';
  const options = [
    ...(invalid ? [{ label: '原选择已失效', value: 'invalid', disabled: true }] : []),
    { label: builtin(kind), value: 'builtin' },
    ...candidates.map(({ manifest }) => ({
      value: 'plugin:' + manifest.id,
      label: '插件 · ' + manifest.name,
      hint: manifest.id + ' · ' + manifest.version + (issues.has(manifest.id) ? ' · 依赖未就绪' : ''),
      disabled: issues.has(manifest.id),
    })),
  ];
  const change = (value: string) => {
    if (disabled || value === 'invalid') return;
    if (value === currentKey) setDraft(undefined);
    else if (value === 'builtin') setDraft(null);
    else setDraft(candidates.find((item) => 'plugin:' + item.manifest.id === value && !issues.has(item.manifest.id)));
  };
  return (
    <div className="min-w-0 space-y-2">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5">
        {showLabel && <span className="mr-auto text-body font-medium text-fg">{label}</span>}
        {options.length === 1 ? (
          <span className="text-body text-fg-secondary">{builtin(kind)}</span>
        ) : (
          <div className="min-w-0 max-w-full flex-1 basis-48">
            <Picker
              ariaLabel={label + '提供方'}
              disabled={disabled}
              value={draft === undefined ? currentKey : draft ? 'plugin:' + draft.manifest.id : 'builtin'}
              options={options}
              onChange={change}
            />
          </div>
        )}
      </div>
      {candidates.length > 1 && (
        <p className="text-meta text-fg-secondary">
          {candidates.length} 个插件提供这项服务，仅使用选定的一项。
        </p>
      )}
      {blocked.map(({ manifest }) => (
        <p key={manifest.id} role={manifest.id === pluginId ? 'alert' : undefined} className="text-meta text-amber-500">
          <bdi>{manifest.name}</bdi> · <bdi>{manifest.id}</bdi> · {issues.get(manifest.id)}
        </p>
      ))}
      {invalid && (
        <p role="alert" className="text-meta text-amber-500">
          <bdi>{binding.name || pluginId}</bdi>{binding.name && <> · <bdi>{pluginId}</bdi></>} 已失效。
          <bdi>{invalidProviderReason(binding, plugins)}</bdi>
          {kind === 'imageGeneration' ? '暂时无法生成图片。' : '不会自动切回内置服务。'}
          请重新选择。
        </p>
      )}
      {!candidates.length && (
        <p className="text-meta text-fg-secondary">可在「本机插件」中启用插件并授予「提供服务 · {label}」权限。</p>
      )}
      {draft === undefined && current && (
        <details className="text-meta text-fg-secondary">
          <summary className="cursor-pointer py-1 focus-ring">
            查看权限与服务地址 · <bdi>{current.manifest.id}</bdi>
          </summary>
          <ProviderAccess kind={kind} plugin={withSummary?.(current) ?? current} />
        </details>
      )}
      {draft !== undefined && (
        <ProviderConfirmation
          binding={binding}
          target={draft && withSummary ? withSummary(draft) : draft}
          disabled={disabled}
          onCancel={() => setDraft(undefined)}
          onConfirm={onConfirm}
        />
      )}
    </div>
  );
}

/** 插件页和独立记忆设置共用。仅在用户确认后提交绑定，绝不按候选顺序自动选择。 */
export function PluginProviderPicker({
  Picker, kind, active = true, disabled, plugins, exchange, onConflict, onBinding, onResolved, withSummary,
}: Props) {
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [draft, setDraft] = useState<Draft>(null);
  const [failure, setFailure] = useState('');
  const [message, setMessage] = useState<{ text: string; error?: boolean; reset?: boolean } | null>(null);
  const [refresh, setRefresh] = useState(0);
  const [saving, setSaving] = useState(false);
  const request = useRef<AbortController | null>(null);
  const retryDependencies = useRef<((plugins: InstalledPlugin[]) => Promise<void>) | null>(null);

  useEffect(() => {
    setSaving(false);
    if (!active) {
      setSnapshot(null);
      setDraft(null);
      setFailure('');
      setMessage(null);
      return;
    }
    let generation = 0;
    const load = async (shared?: InstalledPlugin[]) => {
      const id = ++generation;
      setSnapshot(null);
      // 刷新可能在同一帧内完成。即使绑定令牌没变，旧授权或旧版本也不能沿用。
      setDraft(null);
      setFailure('');
      try {
        const [bindings, items] = await Promise.all([pluginProviders(), shared ?? plugins ?? listSettingsPlugins()]);
        if (generation !== id) return;
        // 本机插件页已有整份协作列表。独立记忆页按需读取，失败仍允许切回内置。
        const next: Snapshot = { bindings, plugins: items };
        if (kind && items.some((item) => canProvide(item, kind) && needsExchange(item.manifest.services))) {
          next.exchange = await listPluginExchange().then(
            (rows) => ({ rows, error: '' }),
            (err) => ({ rows: null, error: getErrorMessage(err) }),
          );
        }
        if (generation === id) setSnapshot(next);
      } catch (err) {
        if (generation === id) setFailure(getErrorMessage(err));
      }
    };
    retryDependencies.current = load;
    void load();
    const unsubscribe = subscribePluginChanges((items) => {
      // 自己提交时直接用宿主返回的结果，避免重复加载和密钥链提示。
      if (!request.current) {
        setMessage(null);
        void load(items);
      }
    });
    return () => {
      ++generation;
      retryDependencies.current = null;
      request.current?.abort();
      request.current = null;
      unsubscribe();
    };
  }, [active, plugins, refresh, kind]);

  const dependencies = snapshot?.exchange ?? exchange;
  const issues = useMemo(() => {
    const result = new Map<string, string>();
    for (const item of snapshot?.plugins ?? []) {
      if (!item.manifest.services?.providers?.length) continue;
      const issue = providerDependencyIssue(item, dependencies?.rows ?? null, dependencies?.error);
      if (issue) result.set(item.manifest.id, issue);
    }
    return result;
  }, [snapshot, dependencies?.rows, dependencies?.error]);

  const selected = active && snapshot?.bindings.find((row) => row.kind === kind);
  useEffect(() => { onBinding?.(selected || null); }, [selected, onBinding]);
  useEffect(() => () => onResolved?.(null), [onResolved]);
  useEffect(() => {
    if (!onResolved) return;
    const plugin = selected && selected.pluginId ? snapshot?.plugins.find((item) =>
      item.manifest.id === selected.pluginId && item.revision === selected.revision &&
      canProvide(item, selected.kind)) : undefined;
    const issue = plugin && issues.get(plugin.manifest.id);
    onResolved(selected || null, issue ? undefined : plugin, active ? issue || failure : undefined);
  }, [active, selected, snapshot, failure, onResolved, issues]);

  const confirm = async () => {
    if (request.current || !active || disabled || !snapshot || !draft) return;
    if (draft === 'reset' ? !!kind : !snapshot.bindings.includes(draft.binding)) return;
    const { binding, target } = draft === 'reset' ? { binding: null, target: null } : draft;
    if (target && issues.has(target.manifest.id)) return;
    const token = new AbortController();
    request.current = token;
    setSaving(true);
    setMessage(null);
    try {
      const bindings = binding
        ? await pluginSelectProvider(binding.kind, binding.selection, target && {
          id: target.manifest.id, revision: target.revision,
        })
        : await pluginResetProviders(snapshot.bindings);
      if (token.signal.aborted) return;
      setSnapshot({ ...snapshot, bindings });
      setDraft(null);
      setMessage({ reset: !binding, text: binding
        ? providerLabels[binding.kind] + '已切换为「' + (target?.manifest.name ?? builtin(binding.kind)) + '」。'
        : '本机服务已全部恢复默认。' });
    } catch (err) {
      if (token.signal.aborted) return;
      const { kind: code, message: text } = parseAppError(err);
      if (code === 'PluginConflict' && onConflict) onConflict(text);
      else {
        setMessage({ text, error: true, reset: !binding });
        if (code === 'PluginConflict') setRefresh((n) => n + 1);
      }
    } finally {
      if (!token.signal.aborted) {
        request.current = null;
        setSaving(false);
      }
    }
  };

  if (!active) return null;
  const rows = snapshot?.bindings.filter((row) => kind ? kind === row.kind : row.pluginId ||
    snapshot.plugins.some((plugin) => canProvide(plugin, row.kind)));
  if (!kind && !rows?.length && !failure && !message) return null;
  const chosen = kind ? [] : rows?.filter((row) => row.pluginId) ?? [];
  const resetFeedback = draft === 'reset' || message?.reset;
  const feedback = saving ? (
    <p role="status" className="text-meta text-fg-secondary">正在切换…</p>
  ) : message && (
    <p role={message.error ? 'alert' : 'status'} className={`text-meta ${message.error ? 'text-red-500' : 'text-fg-secondary'}`}>
      {message.text}
    </p>
  );
  return (
    <section aria-label="服务提供方" className={`min-w-0 space-y-3 wrap-anywhere ${kind ? '' : 'py-3'}`}>
      <div className="space-y-0.5">
        {!kind && (
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-body font-medium text-fg">服务提供方</h3>
            {!!chosen.length && draft !== 'reset' && (
              <Button variant="secondary" size="sm" className="hit-area" disabled={disabled || saving}
                onClick={() => { setMessage(null); setDraft('reset'); }}>
                全部恢复默认
              </Button>
            )}
          </div>
        )}
        <p className="text-meta text-fg-secondary">仅在此设备生效。安装或授权插件后，仍需手动选择。</p>
      </div>
      {draft === 'reset' && !!chosen.length && (
        <ResetProvidersReview bindings={chosen} disabled={!!disabled || saving}
          onCancel={() => { setMessage(null); setDraft(null); }} onConfirm={() => void confirm()} />
      )}
      {resetFeedback && feedback}
      {snapshot?.exchange?.error && (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p role="alert" className="text-meta text-red-500">{snapshot.exchange.error}</p>
          <Button variant="secondary" size="sm" disabled={disabled || saving} className="hit-area"
            onClick={() => void retryDependencies.current?.(snapshot.plugins)}>
            重新检查依赖
          </Button>
        </div>
      )}
      {failure ? (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p role="alert" className="text-meta text-red-500">{failure}</p>
          <Button variant="secondary" size="sm" className="hit-area" onClick={() => setRefresh((n) => n + 1)}>
            重新读取
          </Button>
        </div>
      ) : !snapshot ? (
        <p role="status" className="text-meta text-fg-secondary">正在读取服务提供方…</p>
      ) : rows?.map((binding) => (
        <ProviderRow
          key={binding.kind + ':' + binding.selection}
          binding={binding}
          plugins={snapshot.plugins}
          issues={issues}
          withSummary={withSummary}
          Picker={Picker}
          disabled={!!disabled || saving || draft === 'reset'}
          showLabel={!kind}
          draft={draft !== 'reset' && draft?.binding === binding ? draft.target : undefined}
          setDraft={(target) => {
            setMessage(null);
            setDraft(target === undefined ? null : { binding, target });
          }}
          onConfirm={() => void confirm()}
        />
      ))}
      {!resetFeedback && feedback}
    </section>
  );
}
