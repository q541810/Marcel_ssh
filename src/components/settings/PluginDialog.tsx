import { useLayoutEffect, useRef, useState, type ComponentType, type ReactNode } from 'react';
import { ShieldAlert } from 'lucide-react';
import Button from '@/components/ui/Button';
import { parseAppError } from '@/lib/errors';
import { hasExchange } from '@/lib/pluginExchange';
import { canParticipate } from '@/lib/pluginProfiles';
import { NETWORK_REQUEST } from '@/lib/pluginResources';
import { filterServiceGrants, serviceGrants } from '@/lib/pluginServiceGrants';
import { uiPermission } from '@/lib/pluginUi';
import {
  activePluginAccount,
  canConfigureServices,
  changePlugin,
  CODE_EXECUTE,
  configurePlugin,
  engineTextAccess,
  grantedRoutes,
  hasTaskEngine,
  isModelPluginEnabled,
  listPlugins,
  loginPlugin,
  MODEL_KEY_UNAVAILABLE,
  pluginAccountIssue,
  pluginResourceIssue,
  supportsPluginResource,
  pluginActionOptions,
  pluginKeyPattern,
  publishPluginList,
  routePermission,
  setPluginModelKey,
  type EnabledModelPlugin,
  type InstalledPlugin,
  type PluginChange,
  type PluginImportTarget,
  type PluginPreview,
  type ServiceChange,
} from '@/lib/localPlugins';
import { ModelEndpoint, PluginModelChanges, RouteDisclosure } from './PluginModelDisclosure';
import { PluginCatalogActions, PluginCatalogReview } from './PluginCatalog';
import { usePluginCatalog } from './usePluginCatalog';
import { PluginPermissions } from './PluginPermissions';
import { ProviderInstallReview } from './PluginProviderReview';
import { PluginImportDialog } from './PluginImportDialog';
import { PluginInstallActions } from './PluginInstallActions';
import { PluginIdentity } from './PluginIdentity';
import { pluginHostPermissions, pluginUiPermissions, uiPosition } from './pluginUiPermissions';
import { PluginRunForm } from './PluginRunForm';
import { PluginRuntimeDialog } from './PluginRuntimeDialog';
import { PluginServices } from './PluginServices';
import { usePluginRequest } from './usePluginRequest';

/** 弹层和操作选择器由各端提供。内容、权限选择和调用流程完全共用。 */
export interface PluginControls {
  Sheet: ComponentType<{
    open: boolean;
    onClose: () => void;
    title: string;
    children: ReactNode;
    dismissible: boolean;
  }>;
  Picker: ComponentType<{
    value: string;
    onChange: (value: string) => void;
    ariaLabel: string;
    options: { value: string; label: string; hint?: string; disabled?: boolean }[];
    disabled: boolean;
  }>;
}

type ManagementView =
  | { kind: 'install'; path: string; preview: PluginPreview; importer?: PluginImportTarget }
  | { kind: 'manage' | 'services'; plugin: InstalledPlugin };

export type PluginView = ManagementView | { kind: 'run'; plugin: InstalledPlugin }
  | { kind: 'import'; plugin: InstalledPlugin }
  | { kind: 'runtime'; plugin: InstalledPlugin; incomplete: boolean };

interface DialogProps extends PluginControls {
  view: PluginView;
  installed: InstalledPlugin[];
  platform: string;
  open: boolean;
  keepAlive: boolean;
  onClose: (ran?: boolean) => void;
  onReplace: (path: string, preview: PluginPreview, importer?: PluginImportTarget) => void;
  onServiceChange: (before: InstalledPlugin, next: InstalledPlugin) => void;
  onChanged: (id: string, next: InstalledPlugin | null, message: string) => void;
  onConflict: (message: string) => void;
}

const actionLabels = {
  enable: '启用插件',
  disable: '停用插件',
  remove: '确认卸载',
  rollback: '回退并启用',
};

const successLabels = {
  enable: '已启用',
  permissions: '已更新权限',
  disable: '已停用并撤销权限',
  remove: '已卸载',
  rollback: '已回退并启用',
};

type KeyMode = 'setKey' | 'clearKey';

function ModelKeyForm({ plugin, mode, open, request, onCancel, onChanged }: {
  plugin: EnabledModelPlugin;
  mode: KeyMode;
  open: boolean;
  request: ReturnType<typeof usePluginRequest>;
  onCancel: () => void;
  onChanged: DialogProps['onChanged'];
}) {
  const { manifest } = plugin;
  const clearing = mode === 'clearKey';
  const input = useRef<HTMLInputElement>(null);
  const [status, setStatus] = useState<'empty' | 'invalid' | 'ready'>('empty');
  // 密钥只留在密码输入框里。取消、切换页面、关闭动画开始或提交时立即清空。
  useLayoutEffect(() => {
    const field = input.current;
    return () => { if (field) field.value = ''; };
  }, [open]);

  const submit = () => {
    const key = clearing ? null : input.current?.value.trim();
    if (!clearing && (!key || !pluginKeyPattern.test(key))) return;
    if (input.current) input.current.value = '';
    setStatus('empty');
    void request.run(
      () => setPluginModelKey(plugin, key ?? null),
      (next) => onChanged(manifest.id, next, manifest.name + (clearing ? ' 已清除密钥' : ' 已保存密钥')),
      { cancellable: false },
    );
  };
  return (
    <>
      <div className="space-y-1">
        <h3 className="text-title text-fg">{manifest.name}</h3>
        <p className="text-meta text-fg-secondary">{manifest.id} · {manifest.version}</p>
      </div>
      <p className="text-meta text-fg-secondary">
        密钥仅保存在本机。请确认信任接收密钥的服务。
        <ModelEndpoint endpoint={manifest.modelProvider.endpoint} />
      </p>
      {clearing ? (
        <p className="text-body text-fg">
          清除后，使用本插件的渠道都将停止请求。重新设置密钥即可恢复。
          {plugin.modelKeyUnavailable && '若设备暂时无法删除密钥，会立即撤销旧密钥的使用权限，下次读取插件列表时重试删除。'}
        </p>
      ) : (
        <div className="space-y-2">
          <label className="block text-body text-fg">
            模型密钥
            <input
              ref={input}
              type="password"
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              placeholder="输入密钥，无需 Bearer 前缀"
              aria-invalid={status === 'invalid'}
              className="field mt-1.5 w-full min-w-0 rounded-lg px-3 py-2 text-body text-fg"
              onChange={(e) => {
                request.clear();
                const value = e.target.value.trim();
                setStatus(!value ? 'empty' : pluginKeyPattern.test(value) ? 'ready' : 'invalid');
              }}
            />
          </label>
          {status === 'invalid' && (
            <p role="alert" className="text-meta text-red-500">请仅填写密钥本身，不包含空格、中文或 Bearer 前缀。</p>
          )}
          <p className="text-meta text-fg-secondary">
            保存后立即生效，正在使用此插件的请求会中止。停用、换包、回退或修复损坏的授权后需重新填写。
          </p>
        </div>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="secondary" className="hit-area" onClick={onCancel}>取消</Button>
        <Button
          variant={clearing ? 'danger' : 'primary'}
          className="hit-area"
          loading={request.busy}
          disabled={!clearing && status !== 'ready'}
          onClick={submit}
        >
          {clearing ? '确认清除' : '保存密钥'}
        </Button>
      </div>
    </>
  );
}

const serviceSuccess: Record<ServiceChange['type'], string> = {
  addKey: '已添加账号',
  selectAccount: '已切换账号',
  removeAccount: '已移除账号',
  settings: '已保存设置',
  clearData: '已清除插件数据',
};

function endsServiceRequest(error: unknown) {
  const { kind } = parseAppError(error);
  return kind === 'Cancelled' || kind === 'PluginConflict';
}

function RequestFeedback({ request, showProgress }: {
  request: ReturnType<typeof usePluginRequest>;
  showProgress: boolean;
}) {
  const { feedback, busy, login, cancelling, cancel } = request;
  if (!feedback && !(busy && showProgress)) return null;
  return (
    <div className="space-y-2">
      {feedback && (
        <p
          role={feedback.error ? 'alert' : 'status'}
          className={feedback.error ? 'text-meta text-red-500' : 'text-meta text-fg-secondary'}
        >
          {feedback.message}
        </p>
      )}
      {busy && showProgress && (
        <div className="flex items-center justify-between gap-3">
          <p role="status" className="text-meta text-fg-secondary">
            {cancelling ? '正在取消…' : login
              ? '请在浏览器完成授权后返回。最多等待 5 分钟，关闭此页会取消登录。'
              : request.cancellable ? '正在处理…' : '正在刷新插件状态…'}
          </p>
          {request.cancellable && (
            <Button variant="secondary" className="hit-area" disabled={cancelling} onClick={cancel}>
              {login ? '取消登录' : '取消操作'}
            </Button>
          )}
        </div>
      )}
    </div>
  );
}

function PluginRunDialog({
  plugin, open, Sheet, Picker, initialAction, onClose, onConflict,
}: PluginControls & {
  plugin: InstalledPlugin;
  initialAction?: string;
  open: boolean;
  onClose: (ran: boolean) => void;
  onConflict: DialogProps['onConflict'];
}) {
  const request = usePluginRequest(onConflict, open);
  const ran = useRef(false);
  return (
    <Sheet
      open={open}
      title={initialAction ? '插件操作' : '试运行'}
      dismissible={!request.busy}
      onClose={() => onClose(ran.current)}
    >
      <div className="space-y-3 px-4 pb-4 wrap-anywhere">
        {(request.feedback || request.busy) && (
          <div className="sticky top-0 z-10 rounded-lg bg-surface-raised p-3">
            <RequestFeedback request={request} showProgress />
          </div>
        )}
        <fieldset disabled={!open || request.busy} className="min-w-0 space-y-4">
          <PluginRunForm
            plugin={plugin}
            Picker={Picker}
            request={request}
            initialAction={initialAction}
            onRun={() => { ran.current = true; }}
          />
        </fieldset>
      </div>
    </Sheet>
  );
}

export function PluginDialog(props: DialogProps) {
  if (props.view.kind === 'import') {
    return <PluginImportDialog {...props} plugin={props.view.plugin} />;
  }
  if (props.view.kind === 'runtime') {
    return <PluginRuntimeDialog {...props} plugin={props.view.plugin} incomplete={props.view.incomplete} />;
  }
  if (props.view.kind === 'run') {
    return <PluginRunDialog {...props} plugin={props.view.plugin} />;
  }
  return <PluginEditor {...props} view={props.view} />;
}

function PluginEditor({
  view, installed, open, Sheet, Picker, keepAlive, platform, onClose: dismiss, onChanged, onServiceChange, onConflict,
}: Omit<DialogProps, 'view'> & { view: ManagementView }) {
  const onClose = () => dismiss();
  const request = usePluginRequest(onConflict, open);
  const current = view.kind === 'install' ? view.preview.current : view.plugin;
  const [mode, setMode] = useState<ManagementView['kind'] | 'catalog' | 'rollback' | 'remove' | 'regrant' | 'deactivate' | 'grantRoutes' | KeyMode>(view.kind);
  const catalog = usePluginCatalog(open, request);
  const [operation, setOperation] = useState<{ id: string; seq: number; open: boolean } | null>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  // 确认页沿用管理弹层，避免从底部按钮进入时错过插件名和版本。
  useLayoutEffect(() => {
    if (mode !== 'manage' && mode !== 'install') {
      contentRef.current?.scrollIntoView?.({ block: 'start' });
    }
  }, [mode]);
  const rollback = mode === 'rollback';
  const manifest = view.kind === 'install' ? view.preview.manifest
    : rollback && view.plugin.previous ? view.plugin.previous : view.plugin.manifest;
  const digest = view.kind === 'install' ? view.preview.digest : rollback ? undefined : view.plugin.digest;
  const managing = mode === 'manage' && current?.enabled;
  const editing = managing && !current.problem && !current.needsRegrant;
  const keyPlugin = current && isModelPluginEnabled(current) && current.manifest.modelProvider.auth === 'bearer'
    ? current : null;
  const keyRecorded = current?.hasModelKey || current?.modelKeyUnavailable;
  // 授权损坏时，列表不再探测模型密钥，不能以“未读到”推断没有凭据。
  const hiddenKey = current?.enabled && (current.problem || current.needsRegrant) &&
    (current.manifest.modelProvider?.auth === 'bearer' || current.manifest.formatVersion === 0);
  const keyWarning = keyRecorded ? '会清除当前模型密钥。' : hiddenKey ? '如已保存模型密钥，将一并清除。' : '';
  const keyAction = keyRecorded ? '更换密钥' : '设置密钥';
  const changingKey = mode === 'setKey' || mode === 'clearKey';
  const configuring = mode === 'services';
  const stickyStatus = configuring || mode === 'catalog';
  const hiddenAccounts = current?.enabled && !current.services &&
    (current.manifest.services?.accounts || current.manifest.formatVersion === 0);
  const hasAccounts = !!(current?.services?.accounts.length || hiddenAccounts);
  const choices = [
    !!current?.manifest.services?.providers?.length && '「服务提供方」',
    hasExchange(current?.manifest.services, current?.manifest.ui) && '「插件协作」',
    current && canParticipate(current) && '「插件组合」',
    current?.manifest.ui?.some((item) => item.slot === 'app.theme') && '「应用主题」',
  ].filter(Boolean).join('、');
  const selectionWarning = choices && `如果在${choices}中用到了此插件，原选择将失效，需要重新选择。`;
  const accountWarning = hiddenAccounts
    ? '如已保存账号，将一并移除本机账号、凭据和账号数据。回退不会恢复账号。'
    : '将从本机移除此插件的全部账号、凭据和账号数据。回退不会恢复账号。';
  const [draft, setDraft] = useState(() =>
    editing ? current.grants : manifest.permissions.required,
  );
  // 回退单独确认权限。取消回退或卸载后仍可继续编辑当前版本的授权。
  const [previousDraft, setPreviousDraft] = useState<string[]>([]);
  const ui = pluginUiPermissions(manifest, platform);
  const host = pluginHostPermissions(ui);
  const canGrantUi = (key: string) => key.startsWith('ui:') ? ui.get(key)?.supported === true
    : (!key.startsWith('host:') && !key.startsWith('state:')) || host.get(key)?.supported === true;
  const resourceIssue = pluginResourceIssue(manifest);
  const missingRequiredUi = manifest.permissions.required.some((key) => !canGrantUi(key));
  const missingRequiredEngine = manifest.permissions.required.some((id) => engineTextAccess.has(id)) &&
    !hasTaskEngine(manifest, manifest.permissions.required);
  const services = serviceGrants(manifest, editing ? current.dynamicPermissions : undefined, platform);
  const { required } = manifest.permissions;
  const missingRequiredServices = filterServiceGrants(services, required).length !== required.length;
  const missingRequired = !!resourceIssue || missingRequiredUi || missingRequiredEngine || missingRequiredServices;
  const chosen = rollback ? previousDraft : draft;
  const engine = hasTaskEngine(manifest, chosen);
  const grants = filterServiceGrants(services, chosen.filter((id) => {
    if (id === CODE_EXECUTE || id === NETWORK_REQUEST) return supportsPluginResource(manifest, id);
    return canGrantUi(id) && (engine || !engineTextAccess.has(id));
  }));
  // 原包保存权限会保留账号。已有凭据可发送到新的服务时，单独列出新增的接收方。
  const addedRoutes = current && hasAccounts ? grantedRoutes(manifest, grants)
    .filter((route) => route.useAccount && !current.grants.includes(routePermission(route))) : [];
  const account = current && activePluginAccount(current);
  const oldUi = current?.manifest.ui?.filter(({ id }) => current.grants.includes(uiPermission(id)));
  const downgrade = view.kind === 'install' && view.preview.downgrade;
  const submit = (change: PluginChange) => {
    if (missingRequired && change !== 'disable' && change !== 'remove') return;
    const selected = change === 'disable' || change === 'remove' ? [] : grants;
    if (change === 'permissions' && managing && addedRoutes.length) {
      request.clear();
      setMode('grantRoutes');
      return;
    }
    if ((hasAccounts || keyWarning) && managing && (change === 'enable' || change === 'disable')) {
      request.clear();
      setMode(change === 'enable' ? 'regrant' : 'deactivate');
      return;
    }
    const label = change === 'enable' && current?.needsRegrant ? '已重新授权并启用' : successLabels[change];
    const done = (next: InstalledPlugin | null) =>
      onChanged(manifest.id, next, `${manifest.name} ${manifest.version} ${label}`);
    if (current) void request.run((id) => changePlugin(current, change, selected, id), done);
  };
  const title = {
    install: current ? '确认替换插件' : '确认安装插件',
    manage: '管理插件',
    catalog: catalog.reset ? '清除动态能力' : '预览动态能力',
    rollback: '确认回退',
    remove: '卸载插件',
    services: '插件设置',
    regrant: '确认重新授权',
    grantRoutes: '确认新增账号访问地址',
    deactivate: '确认停用插件',
    setKey: keyAction,
    clearKey: '清除密钥',
  }[mode];
  const primary = rollback ? actionLabels.rollback
    : editing ? '保存权限' : current?.needsRegrant ? '授权并启用' : actionLabels.enable;
  const canConfigure = mode !== 'manage' || !current?.problem || current.needsRegrant;
  const changed = editing && (
    grants.length !== current.grants.length || grants.some((grant) => !current.grants.includes(grant))
  );
  const goBack = () => {
    if (mode === 'catalog') catalog.discard();
    // 只有权限未改动时才能进入插件设置。切换账号可能已清除上一账号的动态能力。
    if (mode === 'services' && current) setDraft(current.grants);
    request.clear();
    setMode('manage');
  };
  // 操作可能写入数据，账号也可能在设置页打开期间失效。只更新同一修订的摘要，
  // 不切换账号或重建设置表单。由 request.run 在确认弹层仍有效后调用。
  const applySummary = (before: InstalledPlugin, items: InstalledPlugin[]) => {
    const next = items.find((item) => item.manifest.id === before.manifest.id);
    if (!next || next.revision !== before.revision || !next.services) {
      throw { kind: 'PluginConflict', message: '插件已更改，请重新打开插件设置。' };
    }
    onServiceChange(before, next);
    publishPluginList(items);
  };
  const configure = (before: InstalledPlugin, change: ServiceChange) => request.run(
    async (id) => {
      try {
        return { updated: await configurePlugin(before, change, id) };
      } catch (error) {
        if (change.type !== 'selectAccount' || endsServiceRequest(error)) throw error;
        // 切换失败时账号可能已过期，重读以立即提供同名重登入口。读取失败仍保留切换原因。
        const items = await listPlugins().catch((readError) => {
          throw endsServiceRequest(readError) ? readError : error;
        });
        return { items, error };
      }
    },
    (result) => {
      if (result.items) {
        applySummary(before, result.items);
        throw result.error;
      }
      onServiceChange(before, result.updated);
    },
    { success: serviceSuccess[change.type] },
  );
  const closeOperation = (ran: boolean) => {
    setOperation((previous) => previous && { ...previous, open: false });
    if (!ran || !current) return;
    void request.run(listPlugins, (items) => applySummary(current, items), { cancellable: false });
  };

  return (
    <Sheet open={open} title={title} onClose={onClose} dismissible={!request.busy || request.login}>
      <div ref={contentRef} className="space-y-3 px-4 pb-4 wrap-anywhere">
        {stickyStatus && (request.busy || request.feedback) && (
          <div className="sticky top-0 z-10 rounded-lg bg-surface-raised p-3">
            <RequestFeedback request={request} showProgress />
          </div>
        )}
        <fieldset
          disabled={!open || request.busy || operation?.open}
          className="min-w-0 space-y-4"
          onChange={configuring ? request.clear : undefined}
        >
          {mode === 'catalog' && current ? (
            <PluginCatalogReview
              catalog={catalog}
              plugin={current}
              platform={platform}
              onBack={goBack}
              onChanged={onChanged}
            />
          ) : configuring && current ? (
            <>
              <p className="text-body font-medium text-fg">
                {manifest.name} <span className="text-meta font-normal text-fg-secondary">{manifest.version}</span>
              </p>
              {current.hasCatalog && manifest.services?.accounts && (
                <p className="text-meta text-fg-secondary">切换账号会清除当前动态能力，相关服务、协作和对话组合需要重新选择。可在「管理」中为新账号刷新能力。</p>
              )}
              <PluginServices
                key={current.digest}
                plugin={current}
                Picker={Picker}
                open={open}
                busy={request.busy}
                onDraftChange={request.clear}
                onConfigure={(change) => configure(current, change)}
                onLogin={(label) => request.run(
                  // 关闭会取消浏览器回调。若宿主已提交，仍把新的本机修订交回列表。
                  (id) => loginPlugin(current, label, id, keepAlive).then((next) => onServiceChange(current, next)),
                  () => {},
                  { login: true, success: '已登录' },
                )}
              />
              {manifest.actions.length > 0 && (
                <section className="space-y-2" aria-label="插件操作">
                  <h3 className="text-body font-medium text-fg">插件操作</h3>
                  <p className="text-meta text-fg-secondary">选择操作后可核对输入，再使用已保存的设置运行。</p>
                  <div className="flex flex-wrap gap-2">
                    {pluginActionOptions(manifest).map(({ value, label }) => (
                      <Button
                        key={value}
                        className="hit-area max-w-full"
                        variant="secondary"
                        onClick={() => {
                          request.clear();
                          setOperation((prev) => ({ id: value, seq: (prev?.seq ?? 0) + 1, open: true }));
                        }}
                      >
                        <span className="truncate">{label}</span>
                      </Button>
                    ))}
                  </div>
                </section>
              )}
              <div className="flex justify-end">
                <Button
                  variant="secondary"
                  className="hit-area"
                  onClick={view.kind === 'services' ? onClose : goBack}
                >
                  {view.kind === 'services' ? '返回插件列表' : '返回管理'}
                </Button>
              </div>
            </>
          ) : changingKey && keyPlugin ? (
            <ModelKeyForm
              plugin={keyPlugin}
              mode={mode}
              open={open}
              request={request}
              onCancel={goBack}
              onChanged={onChanged}
            />
          ) : mode === 'grantRoutes' ? (
            <>
              <p className="text-body text-fg">
                允许「<bdi>{manifest.name}</bdi>」向以下服务发送所选账号的{manifest.services?.accounts?.oauth ? '访问令牌' : '密钥'}。
                {account && <>当前账号为「<bdi>{account.label}</bdi>」。</>}切换账号后此权限仍然有效。
              </p>
              <div className="space-y-2 rounded-lg bg-fill-soft p-3">
                {addedRoutes.map((route) => (
                  <div key={route.id}>
                    <bdi className="text-body text-fg">{route.name}</bdi>
                    <RouteDisclosure route={route} />
                  </div>
                ))}
              </div>
              <p className="text-meta text-fg-secondary">
                保存后会中止当前请求，保留账号、凭据和账号数据。
                {selectionWarning}
              </p>
              <div className="flex flex-wrap justify-end gap-2">
                <Button variant="secondary" className="hit-area" onClick={goBack}>取消</Button>
                <Button className="hit-area" onClick={() => submit('permissions')}>允许并保存</Button>
              </div>
            </>
          ) : mode === 'regrant' || mode === 'deactivate' ? (
            <>
              <p className="text-body text-fg">
                {mode === 'regrant' ? '重新授权' : '停用'}「{manifest.name}」会中止正在进行的请求。
                {hasAccounts && accountWarning}
                {keyWarning}
                {selectionWarning}
              </p>
              <div className="flex justify-end gap-2">
                <Button variant="secondary" className="hit-area" onClick={goBack}>取消</Button>
                <Button
                  variant="danger"
                  className="hit-area"
                  onClick={() => submit(mode === 'regrant' ? 'enable' : 'disable')}
                >
                  {mode === 'regrant' ? '确认重新授权' : '确认停用'}
                </Button>
              </div>
            </>
          ) : mode === 'remove' ? (
            <>
              <p className="text-body text-fg">
                将从此设备删除「{manifest.name}」及保留的旧版本，并撤销授权。
                {keyWarning}
                {(hiddenAccounts || manifest.services || current?.previous?.services) && '插件的账号、凭据、设置和内部数据也会删除。'}
                {selectionWarning}
              </p>
              <p className="text-body text-fg">
                原始安装文件和已生成的附件会保留。可在「设备存储 → 本机插件附件」中移除附件。
              </p>
              <p className="text-meta text-fg-secondary">{manifest.id} · {manifest.version}</p>
              <div className="flex justify-end gap-2">
                <Button variant="secondary" className="hit-area" onClick={goBack}>取消</Button>
                <Button variant="danger" className="hit-area" onClick={() => submit('remove')}>
                  {actionLabels.remove}
                </Button>
              </div>
            </>
          ) : (
            <>
              <PluginIdentity manifest={manifest} digest={digest} />
              {!!current?.manifest.services?.jobs?.length && (
                <p className="text-meta text-amber-500">
                  保存权限、停用或更换插件包都会停止并清除原有长任务和进度。
                </p>
              )}
              {(mode === 'install' || rollback) && (
                <div className="flex items-start gap-2 rounded-lg bg-fill-soft p-3 text-meta text-fg">
                  <ShieldAlert size={16} className="shrink-0 text-amber-500" aria-hidden />
                  <div className="space-y-1">
                    {current && (
                      <p>
                        {downgrade ? '将降级' : rollback ? '将回退' : '将替换'}「{current.manifest.name}」
                        {current.manifest.version} → {manifest.version}，请重新核对权限。
                      </p>
                    )}
                    {current && <PluginModelChanges previous={current.manifest} next={manifest} />}
                    <ProviderInstallReview manifest={manifest} installed={installed} platform={platform}
                      nativeProvides={view.kind === 'install' ? view.preview.nativeProvides : undefined} />
                    {current?.manifest.imported && manifest.imported &&
                      current.manifest.imported.adapterVersion !== manifest.imported.adapterVersion && (
                        <p>转换插件版本 {current.manifest.imported.adapterVersion} → {manifest.imported.adapterVersion}</p>
                    )}
                    {!!oldUi?.length && (
                      <p>
                        当前授权的界面扩展将关闭，本次仅启用下方确认的项目。
                        {oldUi.filter((item) => item.mode === 'replace').map((item) => (
                          <span key={item.id} className="block">原先允许<bdi>{uiPosition(item)}</bdi>。</span>
                        ))}
                      </p>
                    )}
                    {keyWarning && <p>{keyWarning}旧版密钥不会恢复。</p>}
                    {hasAccounts && <p>{accountWarning}</p>}
                    {selectionWarning && <p>{selectionWarning}</p>}
                    <p>本地插件未经签名验证。请确认文件来源可信后再启用。</p>
                  </div>
                </div>
              )}
              {mode === 'manage' && current?.problem && <p className="text-meta text-red-500">{current.problem}</p>}
              {editing && (
                <PluginCatalogActions
                  plugin={current}
                  changed={!!changed}
                  onPreview={(reset) => {
                    setMode('catalog');
                    void catalog.load(current, reset);
                  }}
                />
              )}
              {managing && canConfigureServices(current) && (
                <section className="space-y-2">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="text-meta text-fg-secondary">
                      {pluginAccountIssue(current) ?? (hasAccounts ? '管理账号和设置' : '管理此插件的本机配置')}
                    </span>
                    <Button
                      variant="secondary"
                      className="hit-area"
                      disabled={changed}
                      onClick={() => { request.clear(); setMode('services'); }}
                    >
                      插件设置
                    </Button>
                  </div>
                  {changed && <p className="text-meta text-fg-secondary">请先保存或还原权限更改，再打开插件设置。</p>}
                </section>
              )}
              {canConfigure && (
                <PluginPermissions
                  manifest={manifest}
                  services={services}
                  dynamicPermissions={editing ? current.dynamicPermissions : undefined}
                  grants={grants}
                  platform={platform}
                  ui={ui}
                  host={host}
                  onChange={(next) => {
                    request.clear();
                    if (rollback) setPreviousDraft(next);
                    else setDraft(next);
                  }}
                />
              )}
              {canConfigure && resourceIssue && <p role="alert" className="text-meta text-red-500">{resourceIssue}</p>}
              {canConfigure && missingRequiredUi && (
                <p role="alert" className="text-meta text-red-500">
                  本机不支持这个版本必需的界面扩展，请选择兼容的插件版本。
                </p>
              )}
              {canConfigure && missingRequiredEngine && (
                <p role="alert" className="text-meta text-red-500">
                  此版本要求任务引擎读取正文，却未将「接管任务流程」列为必需权限。请选择兼容的插件版本。
                </p>
              )}
              {canConfigure && missingRequiredServices && (
                <p role="alert" className="text-meta text-red-500">
                  此版本缺少必需的工具或状态声明，或未将依赖项列为必需权限。请选择兼容的插件版本。
                </p>
              )}
              {managing && keyPlugin && (
                <section className="space-y-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="mr-auto text-body text-fg">
                      {keyPlugin.modelKeyUnavailable ? MODEL_KEY_UNAVAILABLE :
                        keyPlugin.hasModelKey ? '密钥已保存' : '尚未设置密钥'}
                    </span>
                    {keyRecorded && (
                      <Button
                        variant="ghost"
                        className="hit-area"
                        disabled={changed}
                        onClick={() => { request.clear(); setMode('clearKey'); }}
                      >
                        清除密钥
                      </Button>
                    )}
                    <Button
                      variant="secondary"
                      className="hit-area"
                      disabled={changed}
                      onClick={() => { request.clear(); setMode('setKey'); }}
                    >
                      {keyAction}
                    </Button>
                  </div>
                  {changed && (
                    <p className="text-meta text-fg-secondary">
                      {keyRecorded && '保存权限会保留当前模型密钥。'}
                      请先保存或还原权限更改，再管理密钥。
                    </p>
                  )}
                </section>
              )}
              {managing && (
                <p className="text-meta text-fg-secondary">
                  {current.manifest.modelProvider?.auth === 'bearer' ? (
                    '停用、换包、回退或修复损坏的授权会清除模型密钥。保存权限或停用都会中止当前请求。'
                  ) : current.manifest.services ? (
                    <>
                      {editing && hasAccounts && '保存权限会保留账号、凭据和账号数据。'}
                      保存权限或停用都会中止当前请求。
                      {current.manifest.services.accounts && '停用、换包、回退或修复损坏的授权会移除本机保存的账号、凭据和账号数据。'}
                    </>
                  ) : (
                    <>
                      {changed ? '保存权限或停用都会清除当前插件的临时状态。' : '停用会清除临时状态。'}
                      {current.grants.length > 0 && '停用还会撤销全部权限。'}
                    </>
                  )}
                  {selectionWarning && '停用或保存权限后，' + selectionWarning}
                  {!!oldUi?.length && '撤销界面授权或停用后，对应入口会关闭。'}
                </p>
              )}
              <div className="flex flex-wrap justify-end gap-2">
                {mode === 'manage' && (
                  <>
                    <Button
                      variant="ghost"
                      className="hit-area mr-auto"
                      onClick={() => { request.clear(); setMode('remove'); }}
                    >
                      卸载
                    </Button>
                    {current?.previous && (
                      <Button
                        variant="secondary"
                        className="hit-area"
                        onClick={() => {
                          request.clear();
                          setPreviousDraft(current.previous!.permissions.required);
                          setMode('rollback');
                        }}
                      >
                        回退版本
                      </Button>
                    )}
                    {managing && (
                      <Button variant="secondary" className="hit-area" onClick={() => submit('disable')}>
                        {actionLabels.disable}
                      </Button>
                    )}
                  </>
                )}
                {mode === 'install' && view.kind === 'install' ? (
                  <PluginInstallActions
                    view={view} open={open} grants={grants} disabled={missingRequired}
                    request={request} onCancel={onClose} onChanged={onChanged}
                  />
                ) : (
                  <>
                    {mode !== 'manage' && (
                      <Button variant="secondary" className="hit-area" onClick={rollback ? goBack : onClose}>
                        取消
                      </Button>
                    )}
                    {canConfigure && (!editing || changed) && (
                      <Button className="hit-area" disabled={missingRequired}
                        onClick={() => submit(rollback ? 'rollback' : editing ? 'permissions' : 'enable')}>
                        {primary}
                      </Button>
                    )}
                  </>
                )}
              </div>
            </>
          )}
        </fieldset>
        {!stickyStatus && <RequestFeedback request={request} showProgress={!changingKey} />}
        {configuring && current && operation && (
          <PluginRunDialog
            key={operation.seq}
            Sheet={Sheet}
            Picker={Picker}
            open={open && operation.open}
            plugin={current}
            initialAction={operation.id}
            onClose={closeOperation}
            onConflict={onConflict}
          />
        )}
      </div>
    </Sheet>
  );
}
