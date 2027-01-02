import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { FileUp, RotateCw } from 'lucide-react';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { PluginEntryIcon } from '@/components/plugins/PluginEntryIcon';
import { PluginSlot } from '@/components/plugins/PluginSlot';
import Button from '@/components/ui/Button';
import { getErrorMessage } from '@/lib/errors';
import { CATALOG_PUBLISH } from '@/lib/pluginCatalog';
import { NETWORK_REQUEST } from '@/lib/pluginResources';
import { pluginPlatform } from '@/lib/pluginUi';
import {
  activePluginAccount,
  automationPermission,
  canConfigureServices,
  canProvide,
  choosePlugin,
  grantedImporters,
  hasTaskEngine,
  inspectPlugin,
  isModelPluginEnabled,
  listSettingsPlugins,
  MODEL_KEY_UNAVAILABLE,
  MODEL_NETWORK_ROUTE,
  pluginAccountIssue,
  pluginUiServiceState,
  profileHookLabels,
  providerLabels,
  publishPluginList,
  servicePermission,
  subscribePluginUiActions,
  toolPermission,
  type InstalledPlugin,
  type ServiceState,
} from '@/lib/localPlugins';
import { grantedHook, grantedServices } from '@/lib/pluginServiceGrants';
import { getSettingsPage } from '@/lib/settingsCatalog';
import { modelPluginOptions } from '@/lib/useModelPlugins';
import { MobileSettingRow } from '@/mobile/settings/MobileSettingRow';
import { Card, SettingItem } from './helpers';
import { PluginDialog, type PluginControls, type PluginView } from './PluginDialog';
import { PluginCatalogRequestDialog } from './PluginCatalog';
import { NativeExchangePicker, PluginExchangePicker } from './PluginExchangePicker';
import { PluginProviderPicker } from './PluginProviderPicker';
import { PluginLayoutPreference } from './PluginLayoutPreference';
import { PluginResourceGrants } from './PluginResourceGrants';
import { pluginUiPermissions } from './pluginUiPermissions';
import { usePluginCatalog, usePluginCatalogRequests } from './usePluginCatalog';
import { usePluginExchange } from './usePluginExchange';
import { usePluginRequest } from './usePluginRequest';

type SectionView = PluginView | { kind: 'pending'; plugin: InstalledPlugin };

type Props = PluginControls & {
  desktop?: boolean;
  active?: boolean;
  keepAlive?: boolean;
};

/** 桌面搜索会挂载所有设置项来建立索引。只有本段可见才读本机插件清单。 */
export function PluginSection({ desktop = false, active = true, keepAlive = false, Sheet, Picker }: Props) {
  const platform = pluginPlatform(!desktop);
  const pages = usePluginEntries('settings.page');
  const [plugins, setPlugins] = useState<InstalledPlugin[]>([]);
  const [loading, setLoading] = useState(true);
  const [picking, setPicking] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useState('');
  const inspect = usePluginRequest(setError, active);
  const [notice, setNotice] = useState('');
  const [session, setSession] = useState<{ id: number; view: SectionView } | null>(null);
  const [open, setOpen] = useState(false);
  const activeRequest = useRef<AbortController | null>(null);
  const pendingSummaries = useRef(new Map<InstalledPlugin, symbol>());
  const [summaries, setSummaries] = useState(() => new Map<InstalledPlugin, ServiceState>());

  useEffect(() => {
    if (!active) {
      setLoading(true);
      setSession(null);
      setOpen(false);
      setError('');
      setNotice('');
      return;
    }
    const token = new AbortController();
    activeRequest.current = token;
    setLoading(true);
    setPicking(false);
    setOpen(false);
    listSettingsPlugins()
      .then((items) => {
        if (token.signal.aborted) return;
        setPlugins(items);
        if (refresh) publishPluginList(items);
      })
      .catch((err) => {
        if (!token.signal.aborted) setError(getErrorMessage(err));
      })
      .finally(() => {
        if (!token.signal.aborted) setLoading(false);
      });
    return () => token.abort();
  }, [active, refresh]);

  // 只更新发起刷新时的记录。沿用原清单引用，避免重置尚未确认的服务选择或设置草稿。
  useEffect(() => {
    const pending = pendingSummaries.current;
    const watched = new Set(active && !loading ? plugins.filter((item) => item.services) : []);
    for (const item of pending.keys()) if (!watched.has(item)) pending.delete(item);
    setSummaries((prev) => prev.size ? new Map([...prev].filter(([item]) => watched.has(item))) : prev);
    if (!watched.size) return;
    const signal = activeRequest.current?.signal;
    return subscribePluginUiActions((target) => {
      const plugin = plugins.find((item) => item.manifest.id === target.id && item.revision === target.revision);
      if (!plugin || !watched.has(plugin) || signal?.aborted) return;
      const request = Symbol();
      pending.set(plugin, request);
      const current = () => !signal?.aborted && pending.get(plugin) === request;
      void pluginUiServiceState(target).then((services) => {
        if (current()) setSummaries((prev) => new Map(prev).set(plugin, services));
      }).catch((err) => {
        if (current()) setError(getErrorMessage(err));
      }).finally(() => {
        if (current()) pending.delete(plugin);
      });
    });
  }, [active, loading, plugins]);

  const withSummary = (item: InstalledPlugin) => {
    const services = summaries.get(item);
    return services ? { ...item, services } : item;
  };

  const show = (next: SectionView) => {
    inspect.clear();
    setNotice('');
    setError('');
    setSession((prev) => ({ id: (prev?.id ?? 0) + 1, view: next }));
    setOpen(true);
  };

  const pick = async () => {
    const token = activeRequest.current;
    if (!token || token.signal.aborted) return;
    setPicking(true);
    inspect.clear();
    setError('');
    setNotice('');
    try {
      const path = await choosePlugin(!desktop, keepAlive);
      // 用户可能在系统选择器打开期间已离开设置。此时不再读取文件。
      if (!path || token.signal.aborted) return;
      void inspect.run(
        (id) => inspectPlugin(path, id),
        (preview) => show({ kind: 'install', path, preview }),
      );
    } catch (err) {
      if (!token.signal.aborted) setError(getErrorMessage(err));
    } finally {
      if (!token.signal.aborted) setPicking(false);
    }
  };

  const refreshList = () => {
    setError('');
    setNotice('');
    setRefresh((n) => n + 1);
  };
  const onConflict = useCallback((message: string) => {
    setOpen(false);
    setError(message);
    setRefresh((n) => n + 1);
  }, []);
  const onChanged = (id: string, next: InstalledPlugin | null, message: string) => {
    setPlugins((prev) => {
      if (!next) return prev.filter((p) => p.manifest.id !== id);
      if (!prev.some((p) => p.manifest.id === id)) return [next, ...prev];
      return prev.map((p) => p.manifest.id === id ? next : p);
    });
    setNotice(message);
    setOpen(false);
  };
  const exchange = usePluginExchange(plugins, active && !loading, onConflict, withSummary);
  const proposals = usePluginCatalogRequests(plugins, active && !loading);
  const request = usePluginRequest(onConflict, active && !loading);
  const review = usePluginCatalog(active && open && session?.view.kind === 'pending', request, 'pending');
  const modelOptions = useMemo(() => modelPluginOptions(plugins), [plugins]);
  const locked = loading || picking || open || inspect.busy || exchange.busy;
  const hasUnreadableKey = plugins.some((plugin) => plugin.modelKeyUnavailable);
  const size = desktop ? 'md' : 'sm';
  const importButton = inspect.busy ? (
    <Button
      variant="secondary"
      className="hit-area"
      size={size}
      disabled={inspect.cancelling}
      onClick={inspect.cancel}
    >
      {inspect.cancelling ? '正在取消…' : '取消检查'}
    </Button>
  ) : (
    <Button
      variant="secondary"
      className="hit-area"
      size={size}
      disabled={locked}
      loading={picking}
      onClick={pick}
    >
      {!picking && <FileUp size={15} aria-hidden />}
      {picking ? '选择中…' : '导入插件'}
    </Button>
  );
  const description = '支持 .marcel-plugin 和 .zip 文件，插件和授权仅保存在此设备。' +
    (plugins.some((item) => grantedImporters(item).length) ? '其他格式请在对应插件下选择「兼容导入」。' : '');
  const items = (
    <>
      <PluginLayoutPreference desktop={desktop} />
      {(loading || error || notice || hasUnreadableKey) && (
        <div className="flex items-center justify-between gap-3 py-3 text-meta">
          {error ? (
            <p role="alert" className="wrap-anywhere text-red-500">{error}</p>
          ) : (
            <p role="status" className="wrap-anywhere text-fg-secondary">
              {loading ? '正在读取插件…' : notice || '请检查设备密钥存储后刷新列表。'}
            </p>
          )}
          {(error || hasUnreadableKey) && (
            <Button
              size="sm"
              variant="ghost"
              className="hit-area"
              disabled={locked}
              onClick={refreshList}
            >
              <RotateCw size={14} aria-hidden />
              刷新列表
            </Button>
          )}
        </div>
      )}
      {(inspect.busy || inspect.feedback) && (
        <div className="py-3 text-meta wrap-anywhere">
          {inspect.feedback?.error
            ? <p role="alert" className="text-red-500">{inspect.feedback.message}</p>
            : <p role="status" className="text-fg-secondary">
                {inspect.feedback?.message ?? '正在检查插件包…'}
              </p>}
        </div>
      )}
      {(proposals.failed || proposals.stale) && (
        <div className="flex flex-wrap items-center justify-between gap-2 py-3 text-meta">
          <p role="status" className="text-fg-secondary">
            {proposals.failed ? '暂时无法读取待确认的动态能力更新。' : '插件已更改，请刷新列表后核对动态能力更新。'}
          </p>
          <Button size="sm" variant="secondary" className="hit-area" disabled={locked} onClick={refreshList}>刷新列表</Button>
        </div>
      )}
      {pages.map((page) => {
        // 搜索索引也能找到插件页。入口只使用已授权的宿主快照，不解释导入预览中的页面。
        const label = `插件页面 · ${page.label}`;
        const description = `${page.pluginName} · ${page.pluginId}`;
        const launch = (
          <Button
            variant="secondary"
            size={size}
            className="hit-area"
            aria-label={`打开${label} · ${description}`}
            disabled={!active || locked}
            onClick={page.open}
          >
              {page.contribution.icon && <PluginEntryIcon entry={page} size={14} />}
            打开
          </Button>
        );
        return (
          <div className="min-w-0 wrap-anywhere" key={page.id}>
            {desktop ? (
              <SettingItem
                id={`plugin-page-${page.id}`}
                sectionId="settings-plugins"
                label={label}
                description={description}
                density="compact"
              >
                {launch}
              </SettingItem>
            ) : (
              <MobileSettingRow label={label} description={description} trailing={launch} />
            )}
          </div>
        );
      })}
      {plugins.map((original) => {
        const plugin = withSummary(original);
        const { manifest, enabled, problem } = plugin;
        const configurable = canConfigureServices(plugin);
        const account = configurable && activePluginAccount(plugin);
        const issue = configurable && pluginAccountIssue(plugin);
        const tools = manifest.services?.tools;
        const hooks = manifest.services?.hooks?.filter(({ event }) => !(event in profileHookLabels));
        const profileHooks = manifest.services?.hooks?.filter(({ event }) => event in profileHookLabels);
        const requests = manifest.services?.hostOperations;
        const automations = manifest.services?.automations;
        const providers = manifest.services?.providers;
        const grantedProviders = providers?.filter(({ kind }) => canProvide(plugin, kind)) ?? [];
        const modelCount = (manifest.services?.modelProviders?.length ?? 0) + Number(!!manifest.modelProvider);
        const onDemand = manifest.services?.modelProviders?.some(({ route }) => route === MODEL_NETWORK_ROUTE);
        const availableModels = modelCount ? modelOptions.filter(({ pluginId }) => pluginId === manifest.id).length : 0;
        const ready = enabled && !problem && !plugin.needsRegrant;
        const formats = grantedImporters(plugin);
        const incomplete = exchange.incomplete.has(manifest.id);
        const authorized = ready && !!plugin.services;
        const ui = [...pluginUiPermissions(manifest, platform)].filter(([, item]) => item.supported);
        const uiCount = ready ? ui.filter(([id]) => plugin.grants.includes(id)).length : 0;
        const toolCount = authorized ? tools?.filter((item) => plugin.grants.includes(toolPermission(item))).length : 0;
        const hookCount = authorized ? hooks?.filter((item) => grantedHook(plugin, item)).length : 0;
        const profileCount = authorized ? profileHooks?.filter((item) => grantedHook(plugin, item)).length : 0;
        const services = authorized ? [...grantedServices(plugin).values()] : [];
        const callCount = services.filter(({ kind }) => kind === 'call').length;
        const stores = manifest.services?.stores;
        const imports = manifest.services?.storeImports;
        const requestCount = authorized ? requests?.filter((item) => plugin.grants.includes(servicePermission(item))).length : 0;
        const automationCount = authorized ? automations?.filter((item) => plugin.grants.includes(automationPermission(item))).length : 0;
        return (
          <div key={manifest.id} className="flex flex-wrap items-center gap-3 py-3">
            <div className="min-w-0 flex-1 basis-32 wrap-anywhere">
              <p className="text-body font-medium text-fg">
                {manifest.name} <span className="text-meta font-normal text-fg-secondary">{manifest.version}</span>
              </p>
              <p className="mt-0.5 text-meta text-fg-secondary">
                {plugin.needsRegrant ? '待授权' : problem ? '不可用' : !enabled ? '已停用'
                  : incomplete ? '待配置' : '已启用'} · <bdi>{manifest.imported?.sourceId ?? manifest.id}</bdi>
              </p>
              {manifest.imported && (
                <p className="mt-1 text-meta text-fg-secondary">
                  由「<bdi>{manifest.imported.adapterName}</bdi>」转换 · <bdi>{manifest.imported.format}</bdi> · 独立管理
                </p>
              )}
              {ready && !!manifest.services?.importers?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  兼容导入 · 已授权 {formats.length}/{manifest.services.importers.length} 种格式
                  {formats.length < manifest.services.importers.length && '，可在「管理」中授权。'}
                </p>
              )}
              {problem && <p className="mt-1 text-meta text-red-500">{problem}</p>}
              {ready && manifest.services?.catalog && (
                <p className="mt-1 text-meta text-fg-secondary">
                  动态能力 · {plugin.grants.includes(CATALOG_PUBLISH)
                    ? plugin.hasCatalog ? '本机已添加，可在「管理」中刷新或清除。' : '可在「管理」中刷新能力。'
                    : '可在「管理」中授权。'}
                </p>
              )}
              {!!ui.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  界面扩展 · 本机已授权 {uiCount}/{ui.length}
                  {!uiCount && ready && '，可在「管理」中授权。'}
                </p>
              )}
              {!!tools?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  Agent 工具 · 已授权 {toolCount}/{tools.length}
                  {!toolCount && authorized && '，可在「管理」中授权。'}
                </p>
              )}
              {!!hooks?.length && (
                <p className="mt-1 text-meta text-fg-secondary">自动运行 · 已授权 {hookCount}/{hooks.length} 个事件</p>
              )}
              {!!profileHooks?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  对话组合 · 已授权 {profileCount}/{profileHooks.length}
                  {!!profileCount && '，在对话模式菜单的「插件组合」中选用。'}
                  {authorized && manifest.services?.independentEngine && hasTaskEngine(manifest, plugin.grants) &&
                    '此独立任务引擎无需配置应用模型。'}
                </p>
              )}
              {!!requests?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  主动申请 · 已授权 {requestCount}/{requests.length}
                  {!!requestCount && '，每次操作前仍需确认。'}
                </p>
              )}
              {!!manifest.services?.callTools?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  申请调用工具 · 已授权 {callCount}/{manifest.services.callTools.length}
                  {!!callCount && '，执行和分享结果分开确认。'}
                </p>
              )}
              {(!!stores?.length || !!imports?.length) && (
                <p className="mt-1 text-meta text-fg-secondary">
                  插件状态 · {[
                    stores?.length && '读写 ' + services.filter(({ kind }) => kind === 'store').length + '/' + stores.length,
                    stores?.some((s) => s.share) && '共享 ' + services.filter(({ kind }) => kind === 'share').length,
                    imports?.length && '读取共享 ' + services.filter(({ kind }) => kind === 'read').length + '/' + imports.length,
                  ].filter(Boolean).join(' · ')}
                </p>
              )}
              {!!automations?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  本机自动化 · 已授权 {automationCount}/{automations.length}
                  {authorized && '，可在「管理」中查看触发条件。'}
                </p>
              )}
              {ready && !!providers?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  {!!grantedProviders.length && (
                    <>可在下方「服务提供方」中管理{grantedProviders.map(({ kind }) => providerLabels[kind]).join('、')}。</>
                  )}
                  {grantedProviders.length < providers.length && '可在「管理」中授权所需服务。'}
                </p>
              )}
              {issue ? (
                <p className="mt-1 text-meta text-amber-500">{issue}。</p>
              ) : account ? (
                <p className="mt-1 text-meta text-fg-secondary">当前账号 <bdi>{account.label}</bdi></p>
              ) : null}
              {!!manifest.services?.modelProviders?.length && (
                <p className="mt-1 text-meta text-fg-secondary">
                  模型供应商 · {onDemand ? '可选' : '已授权'} {availableModels}/{modelCount}
                  {ready && availableModels < modelCount && '，可在「管理」中授权所需的服务。'}
                  {onDemand && ' 按需渠道的目标地址和请求方法须另行确认。'}
                </p>
              )}
              {availableModels > 0 && (
                <p className="mt-1 text-meta text-fg-secondary">
                  {isModelPluginEnabled(plugin) && (plugin.modelKeyUnavailable ? MODEL_KEY_UNAVAILABLE + '。' :
                    plugin.manifest.modelProvider.auth === 'bearer' && !plugin.hasModelKey &&
                      '使用模型前，请在「管理」中设置密钥。')}
                  在设置的「{getSettingsPage('model')?.title}」页添加渠道，选择「本机插件」。
                </p>
              )}
            </div>
            <div className="ml-auto flex flex-wrap justify-end gap-2">
              {proposals.has(plugin) && (
                <Button
                  className="hit-area"
                  size={size}
                  aria-label={`查看待确认更新 · ${manifest.name} · ${manifest.id}`}
                  disabled={locked}
                  onClick={() => {
                    show({ kind: 'pending', plugin: original });
                    void review.load(plugin);
                  }}
                >
                  查看待确认更新
                </Button>
              )}
              {formats.length > 0 && (
                <Button
                  variant="secondary"
                  className="hit-area"
                  size={size}
                  aria-label={`兼容导入 · ${manifest.name} · ${manifest.id}`}
                  disabled={locked}
                  onClick={() => show({ kind: 'import', plugin: original })}
                >
                  <FileUp size={15} aria-hidden />
                  兼容导入
                </Button>
              )}
              {configurable && (
                <Button
                  variant={issue ? 'primary' : 'secondary'}
                  className="hit-area"
                  size={size}
                  disabled={locked}
                  onClick={() => show({ kind: 'services', plugin: original })}
                >
                  插件设置
                </Button>
              )}
              {ready && manifest.actions.length > 0 && (
                <Button
                  variant="secondary"
                  className="hit-area"
                  size={size}
                  disabled={locked || incomplete}
                  onClick={() => show({ kind: 'run', plugin: original })}
                >
                  试运行
                </Button>
              )}
              <Button
                variant="secondary"
                className="hit-area"
                size={size}
                disabled={locked}
                onClick={() => show({ kind: 'runtime', plugin: original, incomplete })}
              >
                {ready && manifest.services?.jobs?.length ? '任务与诊断' : '运行诊断'}
              </Button>
              <Button
                variant="secondary"
                className="hit-area"
                size={size}
                disabled={locked}
                onClick={() => show({ kind: 'manage', plugin: original })}
              >
                {plugin.needsRegrant ? '重新授权' : !enabled && !problem ? '启用与管理' : '管理'}
              </Button>
            </div>
            {active && !loading && ready && plugin.grants.includes(NETWORK_REQUEST) && (
              <PluginResourceGrants
                key={JSON.stringify([plugin.revision, plugin.services?.activeAccount])}
                id={manifest.id}
                revision={plugin.revision}
                disabled={locked}
              />
            )}
            <PluginExchangePicker
              platform={platform}
              plugin={plugin}
              Picker={Picker}
              exchange={exchange}
              disabled={locked}
              withSummary={withSummary}
              onRefresh={refreshList}
            />
          </div>
        );
      })}
      {active && !loading && (
        <NativeExchangePicker Picker={Picker} exchange={exchange} disabled={locked}
          withSummary={withSummary} onRefresh={refreshList} />
      )}
      <PluginProviderPicker
        Picker={Picker}
        plugins={plugins}
        exchange={exchange}
        withSummary={withSummary}
        active={active && !loading}
        disabled={locked}
        onConflict={onConflict}
      />
      {active && <PluginSlot name="settings.inline" className="min-w-0 divide-y divide-edge-subtle" />}
    </>
  );

  return (
    <>
      {desktop ? (
        <Card id="settings-plugins" title="本机插件">
          <SettingItem
            id="plugin-import"
            sectionId="settings-plugins"
            label="从文件安装"
            description={description}
            keywords={['本机插件', 'WASM', 'WebAssembly', 'plugin', '授权', '回退', '试运行', '模型插件', '模型密钥', '插件设置', '插件账号', '界面扩展', '插件页面', 'OAuth',
              'Agent 工具', '服务提供方', '替换内置工具', '全部恢复默认', '生图', '自动运行', 'Hooks', '插件协作', '插件依赖', '订阅事件', '应用操作',
              '插件组合', ...Object.values(profileHookLabels), '扩展点', '本机自动化', '定时任务', '查询额度',
              '申请调用工具', '共享状态', '插件状态', '申请联网', '联网授权', '撤销联网授权',
              '本机凭据', '响应头', '独立任务引擎', '工具结果', '主动申请', '任务上下文', '工作目录',
              '长任务', '任务与诊断', '运行诊断', '运行记录', '峰值内存', '本机能力', '热重载', 'JavaScript',
              '动态能力', '刷新能力', '清除动态能力', '查看待确认更新', '兼容导入', '转换插件', ...Object.values(providerLabels)]}
            density="compact"
          >
            {importButton}
          </SettingItem>
          {items}
        </Card>
      ) : (
        <section>
          <h2 className="mb-2 px-1 text-meta font-medium text-fg-tertiary">本机插件</h2>
          <div className="divide-y divide-edge-subtle">
            <MobileSettingRow label="从文件安装" description={description} trailing={importButton} />
            {items}
          </div>
        </section>
      )}
      {active && session && (session.view.kind === 'pending' ? (
        <PluginCatalogRequestDialog
          key={session.id}
          Sheet={Sheet}
          open={open}
          catalog={review}
          plugin={withSummary(session.view.plugin)}
          platform={platform}
          onBack={() => setOpen(false)}
          onChanged={onChanged}
        />
      ) : (
        <PluginDialog
          key={session.id}
          installed={plugins}
          Sheet={Sheet}
          Picker={Picker}
          platform={platform}
          keepAlive={keepAlive}
          onReplace={(path, preview, importer) => show({ kind: 'install', path, preview, importer })}
          view={session.view.kind === 'install' ? session.view : {
            ...session.view, plugin: withSummary(session.view.plugin),
          }}
          open={open}
          onClose={(ran) => {
            setOpen(false);
            // 已提交的存储操作不会因后续失败或取消而回滚，账号也可能在运行中失效。
            if (ran && session.view.kind === 'run' && session.view.plugin.services) setRefresh((n) => n + 1);
          }}
          onServiceChange={(before, next) => {
            // 登录完成和关闭可同时发生。已提交结果只更新对应修订，不能重开旧弹层。
            const matches = (item: InstalledPlugin) =>
              item.manifest.id === before.manifest.id && item.revision === before.revision;
            setPlugins((prev) => prev.map((item) => matches(item) ? next : item));
            setSession((prev) => prev === session && prev.view.kind !== 'install' && matches(prev.view.plugin)
              ? { ...prev, view: { ...prev.view, plugin: next } }
              : prev);
          }}
          onChanged={onChanged}
          onConflict={onConflict}
        />
      ))}
    </>
  );
}
