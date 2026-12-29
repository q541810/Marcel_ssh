import { useLayoutEffect, useRef, useState, type ComponentType, type ReactNode } from 'react';
import { ShieldAlert } from 'lucide-react';
import Button from '@/components/ui/Button';
import Toggle from '@/components/ui/Toggle';
import {
  changePlugin,
  installPlugin,
  isModelPluginEnabled,
  MODEL_KEY_UNAVAILABLE,
  MODEL_PROVIDER_PERMISSION,
  runPlugin,
  setPluginModelKey,
  type EnabledModelPlugin,
  type InstalledPlugin,
  type PluginChange,
  type PluginManifest,
  type PluginPreview,
  type PluginResult,
} from '@/lib/localPlugins';
import { formatSize } from '@/lib/sftp-helpers';
import { ModelEndpoint, PluginModelDisclosure } from './PluginModelDisclosure';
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
    options: { value: string; label: string }[];
    disabled: boolean;
  }>;
}

export type PluginView =
  | { kind: 'install'; path: string; preview: PluginPreview }
  | { kind: 'manage' | 'run'; plugin: InstalledPlugin };

interface DialogProps extends PluginControls {
  view: PluginView;
  open: boolean;
  onClose: () => void;
  onChanged: (id: string, next: InstalledPlugin | null, message: string) => void;
  onConflict: (message: string) => void;
}

const actionLabels = {
  install: '安装并启用',
  enable: '启用插件',
  disable: '停用插件',
  remove: '确认卸载',
  rollback: '回退并启用',
};

const successLabels = {
  install: '已安装并启用',
  enable: '已启用',
  disable: '已停用并撤销权限',
  remove: '已卸载',
  rollback: '已回退并启用',
};

function permissionLabel(id: string) {
  if (id === 'host.info') return '读取系统类型、处理器架构和 Marcel 版本';
  return null;
}

function Permissions({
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
    <section aria-label="插件权限" className="space-y-2">
      <h3 className="text-body font-medium text-fg">{required.length ? '插件权限' : '可选权限'}</h3>
      {required.map((id) => {
        const provider = id === MODEL_PROVIDER_PERMISSION && manifest.modelProvider;
        return (
          <div key={id} className="space-y-2">
            <div className="flex items-center justify-between gap-3 text-body text-fg">
              <span>{provider ? '提供模型服务' : permissionLabel(id) ?? id}</span>
              <span className="shrink-0 text-meta text-fg-secondary">必需</span>
            </div>
            {provider && <PluginModelDisclosure provider={provider} />}
          </div>
        );
      })}
      {optional.map((id) => {
        const name = permissionLabel(id);
        return (
          <div key={id} className="flex items-center justify-between gap-3 py-1 text-body text-fg">
            <span>
              {name ?? id}
              {required.length > 0 && <span className="ml-1 whitespace-nowrap text-meta text-fg-secondary">可选</span>}
            </span>
            {name ? (
              <Toggle
                ariaLabel={name}
                checked={grants.includes(id)}
                onChange={(checked) => onChange(
                  checked ? [...grants, id] : grants.filter((item) => item !== id),
                )}
              />
            ) : (
              <span className="shrink-0 text-meta text-fg-tertiary">当前版本不支持</span>
            )}
          </div>
        );
      })}
    </section>
  );
}

function actionOptions({ actions }: PluginManifest) {
  const distinguish = new Set(actions.map(({ name }) => name)).size !== actions.length;
  return actions.map(({ id, name }) => ({
    value: id, label: distinguish ? `${name} · ${id}` : name,
  }));
}

function Identity({ manifest, digest }: { manifest: PluginManifest; digest?: string }) {
  return (
    <div className="space-y-1">
      <h3 className="text-title text-fg">{manifest.name}</h3>
      <p className="text-meta text-fg-secondary">{manifest.id} · {manifest.version}</p>
      {manifest.description && <p className="text-body text-fg-secondary">{manifest.description}</p>}
      <details className="pt-1 text-meta text-fg-secondary">
        <summary className="cursor-pointer py-1 focus-ring">查看操作、兼容范围和文件摘要</summary>
        {manifest.actions.length > 0 && (
          <p>可用操作 {actionOptions(manifest).map(({ label }) => label).join('、')}</p>
        )}
        <p>适用平台 {manifest.platforms.join('、')}</p>
        <p>插件接口 {manifest.api} · {manifest.runtime}</p>
        {manifest.app && <p>应用版本 {manifest.app}</p>}
        <p className="mt-1 select-text font-mono">
          {digest ? '插件包' : '模块'} SHA-256<br />{digest ?? manifest.moduleSha256}
        </p>
      </details>
    </div>
  );
}

function RunForm({ plugin, Picker, request }: {
  plugin: InstalledPlugin;
  Picker: PluginControls['Picker'];
  request: ReturnType<typeof usePluginRequest>;
}) {
  const { manifest } = plugin;
  const [action, setAction] = useState(manifest.actions[0].id);
  const [input, setInput] = useState('');
  const [result, setResult] = useState<PluginResult | null>(null);
  const tooLarge = input.length > manifest.bufferBytes ||
    new TextEncoder().encode(input).byteLength > manifest.bufferBytes;
  const clearResult = () => {
    setResult(null);
    request.clear();
  };
  return (
    <>
      <div>
        <h3 className="text-title text-fg">{manifest.name}</h3>
        <p className="mt-0.5 text-meta text-fg-secondary">{manifest.id} · {manifest.version}</p>
      </div>
      <Picker
        ariaLabel="选择插件操作"
        options={actionOptions(manifest)}
        value={action}
        onChange={(next) => { clearResult(); setAction(next); }}
        disabled={request.busy}
      />
      <div className="space-y-2">
        <textarea
          className="field w-full resize-y rounded-lg px-3 py-2 text-body text-fg"
          aria-label="试运行输入"
          aria-invalid={tooLarge}
          spellCheck={false}
          autoComplete="off"
          placeholder="输入要交给插件的文本，可留空"
          rows={4}
          value={input}
          onChange={(e) => { clearResult(); setInput(e.target.value); }}
        />
        {tooLarge && (
          <p role="alert" className="text-meta text-red-500">
            输入超过此插件的上限 {manifest.bufferBytes} 字节，请缩短后再试。
          </p>
        )}
        <p className="text-meta text-fg-secondary">
          仅在本机试运行，临时状态可能随时释放。请勿输入密码或密钥。
        </p>
      </div>
      <div className="flex justify-end">
        <Button
          className="hit-area"
          disabled={tooLarge}
          loading={request.busy}
          onClick={() => {
            setResult(null);
            void request.run((id) => runPlugin(plugin, action, input, id), setResult);
          }}
        >
          {request.busy ? '运行中…' : '运行'}
        </Button>
      </div>
      {result && (
        <div className="space-y-2">
          <p role="status" className="text-meta text-fg-secondary">
            已完成 · {result.elapsedMs.toFixed(2)} ms · 线性内存 {formatSize(result.memoryBytes)}
          </p>
          <pre className="max-h-56 select-text overflow-auto overscroll-contain whitespace-pre-wrap rounded-lg bg-fill-soft p-3 text-body text-fg">
            {result.output || '插件未返回文本'}
          </pre>
        </div>
      )}
    </>
  );
}

type KeyMode = 'setKey' | 'clearKey';
const keyPattern = /^[!-~]+$/;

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
    if (!clearing && (!key || !keyPattern.test(key))) return;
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
                setStatus(!value ? 'empty' : keyPattern.test(value) ? 'ready' : 'invalid');
              }}
            />
          </label>
          {status === 'invalid' && (
            <p role="alert" className="text-meta text-red-500">请仅填写密钥本身，不包含空格、中文或 Bearer 前缀。</p>
          )}
          <p className="text-meta text-fg-secondary">
            保存后立即生效，正在使用此插件的请求会中止。停用、更新、回退或重新授权后需重新填写。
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

export function PluginDialog({
  view, open, Sheet, Picker, onClose, onChanged, onConflict,
}: DialogProps) {
  const request = usePluginRequest(onConflict);
  const current = view.kind === 'install' ? view.preview.current : view.plugin;
  const [mode, setMode] = useState<PluginView['kind'] | 'rollback' | 'remove' | KeyMode>(view.kind);
  const contentRef = useRef<HTMLDivElement>(null);
  // 确认页沿用管理弹层，避免从底部按钮进入时错过插件名和版本。
  useLayoutEffect(() => {
    if (mode === 'rollback' || mode === 'remove' || mode === 'setKey' || mode === 'clearKey') {
      contentRef.current?.scrollIntoView?.({ block: 'start' });
    }
  }, [mode]);
  const rollback = mode === 'rollback';
  const manifest = view.kind === 'install' ? view.preview.manifest
    : rollback && view.plugin.previous ? view.plugin.previous : view.plugin.manifest;
  const digest = view.kind === 'install' ? view.preview.digest : rollback ? undefined : view.plugin.digest;
  const managing = mode === 'manage' && current?.enabled;
  const editing = managing && !current.needsRegrant;
  const keyPlugin = current && isModelPluginEnabled(current) && current.manifest.modelProvider.auth === 'bearer'
    ? current : null;
  const keyRecorded = current?.hasModelKey || current?.modelKeyUnavailable;
  const keyAction = keyRecorded ? '更换密钥' : '设置密钥';
  const changingKey = mode === 'setKey' || mode === 'clearKey';
  const [draft, setDraft] = useState(() =>
    editing ? current.grants : manifest.permissions.required,
  );
  // 回退单独确认权限。取消回退或卸载后仍可继续编辑当前版本的授权。
  const [previousDraft, setPreviousDraft] = useState<string[]>([]);
  const grants = rollback ? previousDraft : draft;
  const downgrade = view.kind === 'install' && view.preview.downgrade;
  const submit = (change: PluginChange | 'install') => {
    const selected = change === 'disable' || change === 'remove' ? [] : grants;
    const label = change === 'enable' && editing ? '已更新权限' : successLabels[change];
    const done = (next: InstalledPlugin | null) =>
      onChanged(manifest.id, next, `${manifest.name} ${manifest.version} ${label}`);
    if (change === 'install') {
      if (view.kind === 'install') {
        void request.run((id) => installPlugin(view.path, view.preview, selected, id), done);
      }
    } else if (current) {
      void request.run((id) => changePlugin(current, change, selected, id), done);
    }
  };
  const title = {
    install: current ? '确认替换插件' : '确认安装插件',
    run: '试运行',
    manage: '管理插件',
    rollback: '确认回退',
    remove: '卸载插件',
    setKey: keyAction,
    clearKey: '清除密钥',
  }[mode];
  const primary = mode === 'install'
    ? current ? '替换并启用' : actionLabels.install
    : rollback ? actionLabels.rollback
    : editing ? '保存权限' : current?.needsRegrant ? '授权并启用' : actionLabels.enable;
  const canConfigure = mode !== 'manage' || !current?.problem || current.needsRegrant;
  const changed = editing && (
    grants.length !== current.grants.length || grants.some((grant) => !current.grants.includes(grant))
  );
  const goBack = () => {
    request.clear();
    setMode('manage');
  };

  return (
    <Sheet open={open} title={title} onClose={onClose} dismissible={!request.busy}>
      <div ref={contentRef} className="space-y-3 px-4 pb-4 wrap-anywhere">
        <fieldset disabled={!open || request.busy} className="min-w-0 space-y-4">
          {view.kind === 'run' ? (
            <RunForm plugin={view.plugin} Picker={Picker} request={request} />
          ) : changingKey && keyPlugin ? (
            <ModelKeyForm
              plugin={keyPlugin}
              mode={mode}
              open={open}
              request={request}
              onCancel={goBack}
              onChanged={onChanged}
            />
          ) : mode === 'remove' ? (
            <>
              <p className="text-body text-fg">
                将从此设备删除「{manifest.name}」及其保留的旧版本，同时撤销授权。原始安装文件不受影响。
                {keyRecorded && '本机保存的模型密钥也会清除。'}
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
              <Identity manifest={manifest} digest={digest} />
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
                    {current?.manifest.modelProvider &&
                      current.manifest.modelProvider.endpoint !== manifest.modelProvider?.endpoint && (
                        <p>
                          {manifest.modelProvider ? '模型请求地址将更改，原地址为' : '此版本不再提供模型服务。原地址为'}
                          <ModelEndpoint endpoint={current.manifest.modelProvider.endpoint} />
                        </p>
                      )}
                    {keyRecorded && <p>确认后会清除当前模型密钥，旧版密钥不会恢复。</p>}
                    <p>本地插件未经签名验证。请确认文件来源可信后再启用。</p>
                  </div>
                </div>
              )}
              {mode === 'manage' && current?.problem && <p className="text-meta text-red-500">{current.problem}</p>}
              {canConfigure && (
                <Permissions
                  manifest={manifest}
                  grants={grants}
                  onChange={rollback ? setPreviousDraft : setDraft}
                />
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
                      {keyRecorded && '保存权限会清除当前模型密钥。'}
                      请先保存或还原权限更改，再管理密钥。
                    </p>
                  )}
                </section>
              )}
              {managing && (
                <p className="text-meta text-fg-secondary">
                  {current.manifest.modelProvider?.auth === 'bearer' ? (
                    '停用会撤销授权。停用、更新、回退或重新授权会清除模型密钥和临时状态。'
                  ) : (
                    <>
                      {changed ? '保存权限或停用都会清除当前插件的临时状态。' : '停用会清除临时状态。'}
                      {current.grants.length > 0 && '停用还会撤销全部权限。'}
                    </>
                  )}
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
                {mode !== 'manage' && (
                  <Button variant="secondary" className="hit-area" onClick={rollback ? goBack : onClose}>
                    取消
                  </Button>
                )}
                {canConfigure && (!editing || changed) && (
                  <Button
                    className="hit-area"
                    onClick={() => submit(rollback ? 'rollback' : mode === 'install' ? 'install' : 'enable')}
                  >
                    {primary}
                  </Button>
                )}
              </div>
            </>
          )}
        </fieldset>
        {request.feedback && (
          <p
            role={request.feedback.error ? 'alert' : 'status'}
            className={request.feedback.error ? 'text-meta text-red-500' : 'text-meta text-fg-secondary'}
          >
            {request.feedback.message}
          </p>
        )}
        {request.busy && !changingKey && (
          <div className="flex items-center justify-between gap-3">
            <p role="status" className="text-meta text-fg-secondary">
              {request.cancelling ? '正在取消…' : '正在处理…'}
            </p>
            <Button
              variant="secondary"
              className="hit-area"
              disabled={request.cancelling}
              onClick={request.cancel}
            >
              取消操作
            </Button>
          </div>
        )}
      </div>
    </Sheet>
  );
}
