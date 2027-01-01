import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Check, ExternalLink, Plus } from 'lucide-react';
import Button from '@/components/ui/Button';
import Toggle from '@/components/ui/Toggle';
import {
  activePluginAccount,
  canConfigureServices,
  pluginKeyPattern,
  STORAGE_LOCAL,
  type AccountInfo,
  type InstalledPlugin,
  type ServiceChange,
  type ServiceState,
  type SettingField,
  type SettingValues,
} from '@/lib/localPlugins';
import { canQueryPluginQuota } from '@/lib/pluginQuota';
import { PluginAccountQuota } from './PluginAccountQuota';
import type { PluginControls } from './PluginDialog';
import { PluginAccountDisclosure } from './PluginModelDisclosure';

interface Props {
  plugin: InstalledPlugin;
  open: boolean;
  busy: boolean;
  Picker: PluginControls['Picker'];
  onConfigure: (change: ServiceChange) => Promise<boolean>;
  onLogin: (label: string) => Promise<boolean>;
  onDraftChange?: () => void;
}

const fieldClass = 'field mt-1.5 block w-full min-w-0 rounded-lg px-3 py-2 text-body text-fg';

// 手填密钥的 IPC 错误不能回显。提交前就指出别名问题，保留尚未提交的密钥。
function aliasError(label: string, existing?: AccountInfo) {
  if (existing && !existing.needsLogin) return '此别名已在使用，请换一个。';
  if (/[\p{Cc}\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff]/u.test(label)) {
    return '账号别名不能含控制字符。';
  }
  if (/^(?:\s|[\u200c-\u200d]|[\ufe00-\ufe0f])+$/u.test(label)) return '请填写可见的账号别名。';
  return '';
}

function AccountForm({
  plugin, open, busy, onConfigure, onLogin, initialLabel, accounts, onCancel,
}: Omit<Props, 'Picker'> & {
  initialLabel: string;
  accounts: AccountInfo[];
  onCancel: () => void;
}) {
  const oauth = !!plugin.manifest.services?.accounts?.oauth;
  const [alias, setAlias] = useState(initialLabel);
  const [keyStatus, setKeyStatus] = useState<'empty' | 'invalid' | 'ready'>('empty');
  const input = useRef<HTMLInputElement>(null);
  const label = alias.trim();
  const same = accounts.find((a) => a.label === label);
  const labelError = aliasError(label, same);
  const canSubmit = !busy && open && label && !labelError && (oauth || keyStatus === 'ready');

  // 密钥只在密码框和这一次提交中出现，不进入普通设置、React 草稿或关闭动画。
  useLayoutEffect(() => {
    const field = input.current;
    return () => { if (field) field.value = ''; };
  }, [open]);

  function submit() {
    if (!canSubmit) return;
    if (oauth) {
      void onLogin(label);
      return;
    }
    const key = input.current?.value.trim();
    if (!key || !pluginKeyPattern.test(key)) return;
    if (input.current) input.current.value = '';
    setKeyStatus('empty');
    void onConfigure({ type: 'addKey', label, key });
  }

  return (
    <div className="space-y-3">
      <PluginAccountDisclosure manifest={plugin.manifest} grants={plugin.grants} />
      <label className="block text-body text-fg">
        账号别名
        <input
          className={fieldClass}
          value={alias}
          disabled={busy}
          autoComplete="off"
          placeholder="例如 个人、工作"
          aria-invalid={!!labelError}
          onChange={(e) => setAlias(e.target.value)}
        />
      </label>
      {labelError && <p role="alert" className="text-meta text-red-500">{labelError}</p>}
      {!oauth && (
        <label className="block text-body text-fg">
          账号密钥
          <input
            ref={input}
            type="password"
            className={fieldClass}
            disabled={busy}
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            placeholder="仅填写密钥，无需鉴权前缀"
            aria-invalid={keyStatus === 'invalid'}
            onChange={(e) => {
              const key = e.target.value.trim();
              setKeyStatus(!key ? 'empty' : pluginKeyPattern.test(key) ? 'ready' : 'invalid');
            }}
          />
        </label>
      )}
      {keyStatus === 'invalid' && (
        <p role="alert" className="text-meta text-red-500">密钥不能包含空格、中文或鉴权前缀。</p>
      )}
      <p className="text-meta text-fg-secondary">
        {same?.needsLogin && '成功后会替换同名失效账号，清除该账号的本机插件数据。'}
        {oauth ? '授权' : '保存'}成功后会切换到此账号。别名和凭据仅保存在本机。
      </p>
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="secondary" className="hit-area" disabled={busy} onClick={onCancel}>
          {initialLabel ? '取消' : '取消添加'}
        </Button>
        <Button className="hit-area" disabled={!canSubmit} onClick={submit}>
          {oauth && <ExternalLink size={14} aria-hidden />}
          {oauth ? '在浏览器登录' : '保存密钥'}
        </Button>
      </div>
    </div>
  );
}

function ConfirmAction({ children, title, busy, onCancel, onConfirm }: {
  children: ReactNode;
  title: string;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <div className="space-y-3 rounded-lg bg-fill-soft p-3">
      <p className="text-body text-fg">{children}</p>
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="secondary" className="hit-area" disabled={busy} onClick={onCancel}>取消</Button>
        <Button variant="danger" className="hit-area" disabled={busy} onClick={onConfirm}>{title}</Button>
      </div>
    </div>
  );
}

function Accounts({
  state, plugin, open, busy, onLogin, onConfigure,
}: Omit<Props, 'Picker'> & { state: ServiceState }) {
  const { accounts } = state;
  const oauth = !!plugin.manifest.services?.accounts?.oauth;
  const [editor, setEditor] = useState<string | null>(accounts.length ? null : '');
  const [removing, setRemoving] = useState<string | null>(null);
  const active = activePluginAccount(plugin);
  return (
    <section aria-label="插件账号" className="space-y-2">
      <div className="flex items-center justify-between gap-3">
        <h3 className="text-body font-medium text-fg">
          {editor === null ? '账号' : editor ? (oauth ? '重新登录' : '更换密钥') : '添加账号'}
        </h3>
        {editor === null && (
          <Button
            size="sm"
            variant="secondary"
            className="hit-area"
            disabled={busy}
            onClick={() => { setRemoving(null); setEditor(''); }}
          >
            <Plus size={14} aria-hidden />添加账号
          </Button>
        )}
      </div>
      {editor !== null ? (
        <AccountForm
          initialLabel={editor}
          accounts={accounts}
          plugin={plugin}
          open={open}
          busy={busy}
          onLogin={onLogin}
          onConfigure={onConfigure}
          onCancel={() => setEditor(null)}
        />
      ) : (
        <>
          {!active && (
            <p className="text-meta text-fg-secondary">
              {!accounts.length ? '添加账号后才能使用需要鉴权的服务。'
                : accounts.some((account) => !account.needsLogin) ? '尚未选择账号，请切换到可用账号。'
                : oauth ? '所有账号均已失效，请重新登录或添加账号。' : '所有密钥均已失效，请更换密钥或添加账号。'}
            </p>
          )}
          <ul className="divide-y divide-edge-subtle">
            {accounts.map((account) => (
              <li key={account.id} className="py-2">
                {removing === account.id ? (
                  <ConfirmAction
                    title="确认移除"
                    busy={busy}
                    onCancel={() => setRemoving(null)}
                    onConfirm={() => void onConfigure({ type: 'removeAccount', accountId: account.id })}
                  >
                    移除「<bdi>{account.label}</bdi>」会删除本机凭据和该账号的插件数据。
                    {account === active && accounts.length > 1 && '移除后请手动选择其他账号。'}
                  </ConfirmAction>
                ) : (
                  <div className="flex flex-wrap items-center gap-2">
                    <div className="min-w-0 flex-1 basis-24 text-body text-fg">
                      <bdi>{account.label}</bdi>
                      {account === active && (
                        <span className="ml-2 inline-flex items-center gap-1 text-meta text-indigo-400">
                          <Check size={13} aria-hidden />当前账号
                        </span>
                      )}
                      {account.needsLogin && (
                        <p className="text-meta text-amber-500">{oauth ? '登录已失效' : '密钥已失效'}</p>
                      )}
                    </div>
                    <div className="ml-auto flex gap-2">
                      {account.needsLogin ? (
                        <Button
                          size="sm" variant="secondary" className="hit-area" disabled={busy}
                          onClick={() => { setRemoving(null); setEditor(account.label); }}
                        >
                          {oauth ? '重新登录' : '更换密钥'}
                        </Button>
                      ) : account !== active && (
                        <Button
                          size="sm" variant="secondary" className="hit-area" disabled={busy}
                          aria-label={`切换到${account.label}`}
                          onClick={() => void onConfigure({ type: 'selectAccount', accountId: account.id })}
                        >
                          切换
                        </Button>
                      )}
                      <Button
                        size="sm" variant="ghost" className="hit-area" disabled={busy}
                        aria-label={`移除${account.label}`}
                        onClick={() => setRemoving(account.id)}
                      >
                        移除
                      </Button>
                    </div>
                    {open && !busy && account === active && canQueryPluginQuota(plugin, account.id) && (
                      <PluginAccountQuota plugin={plugin} accountId={account.id} />
                    )}
                  </div>
                )}
              </li>
            ))}
          </ul>
        </>
      )}
    </section>
  );
}

function SettingsEditor({
  fields, saved, hasAccounts, Picker, busy, onConfigure, onDraftChange,
}: Pick<Props, 'Picker' | 'busy' | 'onConfigure' | 'onDraftChange'> & {
  fields: SettingField[];
  saved: SettingValues;
  hasAccounts: boolean;
}) {
  const [draft, replaceDraft] = useState(saved);
  const setDraft: typeof replaceDraft = (values) => {
    onDraftChange?.();
    replaceDraft(values);
  };
  const distinguish = new Set(fields.map((field) => field.label)).size !== fields.length;
  const changed = fields.some(({ id }) => saved[id] !== draft[id]);
  const custom = fields.some((field) => field.default !== draft[field.id]);
  return (
    <section aria-label="自定义设置" className="space-y-3">
      <div>
        <h3 className="text-body font-medium text-fg">自定义设置</h3>
        <p className="mt-1 text-meta text-fg-secondary">
          {hasAccounts && '同一插件包的所有账号共用这些设置。'}
          插件可以读取下面的内容，请勿填写密码或密钥。
        </p>
      </div>
      {fields.map((field) => {
        const label = distinguish ? `${field.label} · ${field.id}` : field.label;
        const current = draft[field.id];
        const update = (value: string | boolean) =>
          setDraft((values) => ({ ...values, [field.id]: value }));
        if (field.kind === 'toggle') {
          return (
            <div key={field.id} className="flex items-center justify-between gap-3 py-1 text-body text-fg">
              <span>{label}</span>
              <Toggle ariaLabel={label} checked={current === true} onChange={update} disabled={busy} />
            </div>
          );
        }
        if (field.kind === 'select') {
          return (
            <div key={field.id} className="space-y-1.5 text-body text-fg">
              <p>{label}</p>
              <Picker
                ariaLabel={label}
                value={String(current)}
                options={field.options.map((value) => ({ value, label: value }))}
                onChange={update}
                disabled={busy}
              />
            </div>
          );
        }
        return (
          <label key={field.id} className="block text-body text-fg">
            {label}
            <textarea
              className={`${fieldClass} resize-y`}
              rows={2}
              value={String(current)}
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => update(e.target.value)}
              disabled={busy}
            />
          </label>
        );
      })}
      <div className="flex flex-wrap items-center justify-end gap-2">
        {changed && <span className="mr-auto text-meta text-fg-secondary">有未保存的修改</span>}
        {changed ? (
          <Button variant="ghost" className="hit-area" disabled={busy} onClick={() => setDraft(saved)}>
            撤销修改
          </Button>
        ) : custom && (
          <Button
            variant="ghost" className="hit-area" disabled={busy}
            onClick={() => setDraft(Object.fromEntries(fields.map((field) => [field.id, field.default])))}
          >
            恢复默认
          </Button>
        )}
        <Button
          className="hit-area"
          disabled={busy || !changed}
          onClick={() => void onConfigure({ type: 'settings', values: draft })}
        >
          保存设置
        </Button>
      </div>
    </section>
  );
}

function StorageSection({
  plugin, busy, onConfigure,
}: Pick<Props, 'plugin' | 'busy' | 'onConfigure'>) {
  const [confirming, setConfirming] = useState(false);
  const hasData = plugin.services?.hasData;
  const spec = plugin.manifest.services;
  const retained = [spec?.accounts && '账号', spec?.settings.length && '自定义设置'].filter(Boolean).join('和');
  return (
    <section aria-label="本机数据" className="space-y-2">
      <div className="flex items-center justify-between gap-3">
        <h3 className="text-body font-medium text-fg">本机数据</h3>
        {!hasData ? (
          <span className="text-meta text-fg-secondary">暂无数据</span>
        ) : !confirming && (
          <Button variant="secondary" className="hit-area" disabled={busy} onClick={() => setConfirming(true)}>
            清除数据
          </Button>
        )}
      </div>
      {hasData && confirming && (
        <ConfirmAction
          title="确认清除"
          busy={busy}
          onCancel={() => setConfirming(false)}
          onConfirm={() => void onConfigure({ type: 'clearData' })}
        >
          将清除{plugin.previous?.services ? '当前版本和回退版本' : '此插件'}在本机保存的全部数据，无法恢复。
          {spec?.accounts && '这会影响所有账号。'}
          {retained && `${retained}会保留。`}
        </ConfirmAction>
      )}
    </section>
  );
}

/** 两端共用。切换账号时保留未保存的普通设置，重置涉及凭据和删除确认的操作。 */
export function PluginServices({ plugin, open, busy, Picker, onConfigure, onLogin, onDraftChange }: Props) {
  const spec = plugin.manifest.services;
  const state = plugin.services;
  if (!spec || !state || !canConfigureServices(plugin)) return null;
  return (
    <>
      <p className="text-meta text-fg-secondary">
        更改会中断正在使用此插件的请求。{!!spec.jobs?.length && '原有长任务和进度也会被清除。'}
      </p>
      {spec.accounts && (
        <Accounts
          key={plugin.revision}
          plugin={plugin}
          state={state}
          busy={busy}
          open={open}
          onLogin={onLogin}
          onConfigure={onConfigure}
        />
      )}
      {spec.settings.length > 0 && (
        <SettingsEditor
          key={plugin.digest}
          fields={spec.settings}
          saved={state.settings}
          hasAccounts={!!spec.accounts}
          Picker={Picker}
          busy={busy}
          onConfigure={onConfigure}
          onDraftChange={onDraftChange}
        />
      )}
      {(state.hasData || plugin.grants.includes(STORAGE_LOCAL)) && (
        <StorageSection
          key={`storage-${plugin.revision}`}
          plugin={plugin}
          busy={busy}
          onConfigure={onConfigure}
        />
      )}
    </>
  );
}
