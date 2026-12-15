import { useEffect, useState } from 'react';
import { open, save } from '@tauri-apps/plugin-dialog';
import {
  ArchiveRestore,
  Check,
  Download,
  Ellipsis,
  ExternalLink,
  FolderOpen,
  HardDrive,
  Plus,
  SquareTerminal,
} from 'lucide-react';
import { openExternalLink } from '@/lib/externalLinks';
import { UNGROUPED_NAME } from '@/lib/connectionOrder';
import { getErrorMessage } from '@/lib/errors';
import { formatSize, isDialogCancelled } from '@/lib/sftp-helpers';
import { withForegroundKeepAlive } from '@/lib/mobileBridge';
import type { LinuxEnvironment, LinuxRuntime } from '@/lib/tauri';
import { canOpenLinux, useLinuxStore } from '@/stores/linuxStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { environmentStatus } from './sessionUi';
import { setLinuxGroup, useLinuxPositions } from './mobileConnectionOrder';
import { LinuxGroupField } from './MobileLinuxEntry';
import MobileLinuxSharing from './MobileLinuxSharing';
import MobilePhoneFolders from './MobilePhoneFolders';
import MobileSheet from './ui/MobileSheet';
import { useMobileConnect } from './useMobileConnect';

const primary =
  'pressable min-h-10 rounded-xl bg-indigo-600 px-4 py-2 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-50';
const secondary =
  'pressable min-h-10 rounded-xl bg-fill px-3 py-2 text-body text-fg active:bg-state-mid disabled:opacity-50';
const row =
  'pressable flex min-h-12 w-full items-center gap-2 rounded-xl px-3 py-2.5 text-left text-body active:bg-state-mid disabled:opacity-50';
const messages: Partial<Record<LinuxRuntime['state'], string>> = {
  missing:
    '按需安装独立组件，离线使用 Debian 终端和文件，或让 Agent 在本机工作。无需配置 SSH，手机文件由你选择。',
  unsupported: '此设备没有受支持的 64 位处理器，仍可正常使用 SSH。',
  hostUpdate: '运行组件需要新版 Marcel SSH。请先在「关于」里更新主应用。',
  runtimeUpdate: '请更新运行组件。覆盖安装会保留已有环境和文件。',
  untrusted: '检测到同名组件，但签名不匹配。为保护本机文件，已阻止连接和覆盖安装。请检查组件来源。',
};

type Dialog =
  | { type: 'new' | 'uninstall' | 'phone' }
  | { type: 'options' | 'rename' | 'stop' | 'delete' | 'sharing' | 'group'; env: LinuxEnvironment };

function EnvironmentSummary({ env }: { env: LinuxEnvironment }) {
  const measuring = useLinuxStore((s) => s.runtime?.measuring?.includes(env.id));
  return (
    <div className="mt-0.5 text-meta text-fg-tertiary">
      <span className={env.phase === 'running' ? 'text-emerald-400' : ''}>
        {environmentStatus(env)}
      </span>
      {measuring ? (
        <span> · 正在统计…</span>
      ) : (
        env.bytes != null && <span> · {formatSize(env.bytes)}</span>
      )}
    </div>
  );
}

export function MobileLinuxSheet() {
  const sheet = useLinuxStore((s) => s.sheet);
  const target = useLinuxStore((s) =>
    s.runtime?.state === 'ready' && s.sheetEnvId
      ? s.runtime.environments?.find((env) => env.id === s.sheetEnvId)
      : undefined,
  );
  return (
    <MobileSheet
      title={
        target ? (
          <>
            <div className="truncate">{target.name}</div>
            <EnvironmentSummary env={target} />
          </>
        ) : (
          '本机 Linux'
        )
      }
      open={sheet}
      onClose={() => useLinuxStore.getState().show(false)}
    >
      <div className={target ? undefined : 'px-3 pb-4'}>
        <MobileLinuxManager key={target?.id} target={target} />
      </div>
    </MobileSheet>
  );
}

export function MobileLinuxManager({ target }: { target?: LinuxEnvironment } = {}) {
  const {
    runtime,
    apk,
    refresh,
    control,
    busy,
    error,
    refreshError,
    services,
    package: packageAction,
  } = useLinuxStore();
  const { openLinux, connectingId } = useMobileConnect();
  const keepAlive = useSettingsStore((s) => s.settings.mobileBackgroundSettings.keepAliveEnabled);
  const sessions = useSessionStore((s) => s.sessions);
  const [dialog, setDialog] = useState<Dialog>();
  const [name, setName] = useState('');
  const [group, setGroup] = useState('');
  const [hint, setHint] = useState('');
  const id = dialog && 'env' in dialog ? dialog.env.id : target?.id;
  const currentGroup = useLinuxPositions((positions) => positions.find((p) => p.id === id)?.group);
  const selected = runtime?.environments?.find((e) => e.id === id);
  const close = () => setDialog(undefined);
  const envs = runtime?.environments ?? [];
  const installed = runtime?.state === 'ready';
  const unreachable = runtime?.state === 'unreachable';
  const backups = runtime?.capabilities?.includes('backup');
  const multiple = runtime?.capabilities?.includes('multiEnvironment');
  const fileSharing = runtime?.capabilities?.some(
    (cap) => cap === 'sharedDocuments' || cap === 'phoneMount',
  );
  const update = apk.phase === 'available' || apk.phase === 'paused';
  const ready = apk.phase === 'ready';
  const downloading = apk.phase === 'downloading';
  const working = downloading || apk.phase === 'verifying' || apk.phase === 'checking';
  const progress = apk.total ? Math.min(100, Math.floor(((apk.downloaded ?? 0) * 100) / apk.total)) : 0;
  const count = Object.values(sessions).filter(
    (s) => s.linuxId === id && s.status === 'connected',
  ).length;
  useEffect(() => {
    void refresh();
    if (!target?.id) void packageAction('status');
  }, [refresh, packageAction, target?.id]);

  async function pick(kind: 'backup' | 'restore' | 'import', env?: LinuxEnvironment) {
    close();
    setHint('');
    try {
      const uri = await withForegroundKeepAlive(keepAlive, () =>
        kind === 'backup'
          ? save({
              title: '导出 Linux 备份',
              defaultPath: `Marcel-Linux-${new Date().toLocaleDateString('sv-SE')}.mlinux`,
            })
          : open({
              multiple: false,
              title: kind === 'restore' ? '选择 Marcel Linux 备份' : '选择官方运行组件 APK',
            }),
      );
      if (!uri || typeof uri !== 'string') return;
      if (kind === 'backup' && env) await control({ action: 'backup', id: env.id, uri });
      else if (kind === 'restore') await control({ action: 'restore', name: '恢复的 Debian', uri });
      else if (kind === 'import') await packageAction('import', uri);
    } catch (e) {
      if (!isDialogCancelled(e)) setHint(getErrorMessage(e));
    }
  }

  function edit(env?: LinuxEnvironment) {
    setName(env?.name ?? '');
    setGroup('');
    setDialog(env ? { type: 'rename', env } : { type: 'new' });
  }
  async function submit() {
    const request =
      dialog?.type === 'rename'
        ? { action: 'rename' as const, id: dialog.env.id, name: name.trim() }
        : { action: 'create' as const, name: name.trim() };
    close();
    const changed = await control(request);
    if (request.action === 'create' && changed?.changedId) setLinuxGroup(changed.changedId, group);
  }

  const notice = refreshError || error || hint || (!target && !unreachable && apk.message);
  const allowPackage = installed || runtime?.state === 'missing' || runtime?.state === 'runtimeUpdate';
  const options = selected && (
    <div className="px-2 pb-4">
      {target?.message && (
        <p className="break-words px-3 py-2 text-meta text-fg-secondary">{target.message}</p>
      )}
      <button
        className={row}
        onClick={() => {
          setGroup(currentGroup ?? '');
          setDialog({ type: 'group', env: selected });
        }}
      >
        <span className="shrink-0">分组</span>
        <span className="ml-auto truncate text-meta text-fg-tertiary">
          {currentGroup ?? UNGROUPED_NAME}
        </span>
      </button>
      {canOpenLinux(selected) && (
        <>
          <button className={row} onClick={() => edit(selected)}>
            重命名
          </button>
          {fileSharing && (
            <button className={row} onClick={() => setDialog({ type: 'sharing', env: selected })}>
              <FolderOpen size={16} />
              文件共享与挂载
            </button>
          )}
          {runtime?.defaultId !== selected.id && (
            <button
              className={row}
              onClick={() => {
                close();
                void control({ action: 'default', id: selected.id });
              }}
            >
              设为默认环境
            </button>
          )}
          <button
            className={row}
            onClick={() => {
              close();
              void control({ action: 'measure', id: selected.id });
            }}
          >
            重新计算空间占用
          </button>
          {selected.phase === 'running' ? (
            <button
              className={`${row} text-amber-400`}
              onClick={() => setDialog({ type: 'stop', env: selected })}
            >
              停止环境
            </button>
          ) : (
            backups && (
              <button className={row} onClick={() => void pick('backup', selected)}>
                <Download size={16} />
                备份到手机
              </button>
            )
          )}
        </>
      )}
      {(selected.phase === 'failed' || (canOpenLinux(selected) && selected.phase !== 'running')) && (
        <button
          className={`${row} text-red-400`}
          onClick={() => setDialog({ type: 'delete', env: selected })}
        >
          删除环境
        </button>
      )}
    </div>
  );

  return (
    <div className="flex flex-col gap-3">
      {notice && (
        <div role="alert" className="rounded-xl bg-amber-500/10 px-3 py-2 text-meta text-amber-400">
          {notice}
        </div>
      )}
      {target && options}
      {!target && installed && (
        <>
          <div className="flex items-center justify-between gap-2 px-1">
            <h3 className="text-body font-semibold">我的环境</h3>
            {backups && (!envs.length || multiple) && (
              <button
                className="pressable flex items-center gap-1 py-1 text-meta text-indigo-400"
                disabled={busy}
                onClick={() => void pick('restore')}
              >
                <ArchiveRestore size={15} />
                恢复备份
              </button>
            )}
          </div>
          <div className="divide-y divide-edge-subtle overflow-hidden rounded-xl bg-surface-raised">
            {envs.map((env) => {
              const urls = services[env.id] ?? [];
              const running = env.phase === 'running';
              const canOpen = canOpenLinux(env);
              return (
                <div key={env.id} className="p-3">
                  <div className="flex items-center gap-2.5">
                    <SquareTerminal size={20} className="shrink-0 text-indigo-400" />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5 text-body font-medium">
                        <span className="truncate">{env.name}</span>
                        {runtime.defaultId === env.id && (
                          <span className="shrink-0 rounded bg-state-soft px-1.5 py-0.5 text-caption text-fg-secondary">
                            默认
                          </span>
                        )}
                      </div>
                      <EnvironmentSummary env={env} />
                    </div>
                    {canOpen && (
                      <button
                        className={secondary}
                        disabled={busy || !!connectingId}
                        onClick={() => void openLinux(env)}
                      >
                        打开
                      </button>
                    )}
                    {(canOpen || env.phase === 'failed') && (
                      <button
                        className="hit-area pressable rounded-lg p-2 text-fg-secondary"
                        aria-label={`管理 ${env.name}`}
                        disabled={busy}
                        onClick={() => setDialog({ type: 'options', env })}
                      >
                        <Ellipsis size={19} />
                      </button>
                    )}
                  </div>
                  {env.message && (
                    <p className="mt-2 break-words text-meta text-fg-secondary">{env.message}</p>
                  )}
                  {running &&
                    urls.map((url) => (
                      <button
                        key={url}
                        className="mt-2 flex w-full items-center gap-2 text-left text-meta text-indigo-400"
                        onClick={() => openExternalLink(url)}
                      >
                        <ExternalLink size={14} />
                        {url}
                      </button>
                    ))}
                </div>
              );
            })}
            {!envs.length && (
              <p className="px-4 py-3 text-body leading-relaxed text-fg-secondary">
                组件已安装。创建环境会在本机解压 Debian，首次配置无需联网。
              </p>
            )}
            {(!envs.length || multiple) && (
              <button
                className="pressable flex min-h-12 w-full items-center gap-2 px-4 text-body text-indigo-400 active:bg-state-mid"
                disabled={busy}
                onClick={() => edit()}
              >
                <Plus size={17} />
                创建 Debian 环境
              </button>
            )}
          </div>
          <p className="px-1 text-meta leading-relaxed text-fg-tertiary">
            关闭标签只结束该终端。停止环境会断开它的全部会话。远程 Agent
            使用本机工具时，文件和命令进入默认环境。
          </p>
        </>
      )}

      {!target && (installed || runtime?.hasPhoneFolders) && (
        <button className={`${row} bg-surface-raised`} onClick={() => setDialog({ type: 'phone' })}>
          <FolderOpen size={17} className="text-indigo-400" />
          常用手机文件夹
        </button>
      )}
      {dialog?.type === 'phone' && <MobilePhoneFolders onClose={close} revokeOnly={!installed} />}
      {dialog?.type === 'sharing' && <MobileLinuxSharing id={dialog.env.id} onClose={close} />}
      {!target && <section className="space-y-3 rounded-xl bg-surface-raised p-4">
        <div className="flex items-center gap-2">
          <HardDrive size={19} className="text-indigo-400" />
          <h3 className="min-w-0 flex-1 text-body font-medium">
            {unreachable ? '组件已安装，尚未连接' : installed ? '运行组件' : '在手机上运行 Debian'}
          </h3>
          {runtime?.version && <span className="text-meta text-fg-tertiary">v{runtime.version}</span>}
        </div>
        {!installed && (
          <p className="text-body leading-relaxed text-fg-secondary">
            {runtime
              ? (runtime.issue ?? messages[runtime.state])
              : refreshError
                ? '无法连接到运行组件，请重试。'
                : '正在检查本机环境…'}
          </p>
        )}
        {installed && (
          <p className="text-meta leading-relaxed text-fg-tertiary">
            {runtime.abi} · PRoot · 协议 {runtime.protocol}。检查与下载沿用应用更新设置，安装时由你确认。
          </p>
        )}
        {installed && !fileSharing && (
          <p className="text-meta leading-relaxed text-fg-secondary">
            更新 Marcel Linux 后，可在环境旁的「…」里设置文件共享与挂载。覆盖安装会保留现有环境。
          </p>
        )}
        {unreachable && (
          <>
            {runtime.canActivate && (
              <>
                <p className="text-meta leading-relaxed text-fg-tertiary">
                  点下面的按钮打开 Marcel Linux，连接后会自动返回。若系统询问是否允许打开，请选「允许」。
                </p>
                <button
                  type="button"
                  className={`w-full ${primary}`}
                  disabled={busy}
                  onClick={() => void control({ action: 'activate' })}
                >
                  {busy ? '正在连接…' : '打开并连接'}
                </button>
              </>
            )}
            <button
              type="button"
              className={`w-full ${secondary}`}
              disabled={busy}
              onClick={() => void control({ action: 'status' })}
            >
              重新检查
            </button>
          </>
        )}
        {allowPackage && (
          <>
            {downloading ? (
              <div>
                <div className="mb-1 flex items-center justify-between text-meta text-fg-secondary">
                  <span>正在下载 · {progress}%</span>
                  <button
                    className="pressable py-1 text-indigo-400"
                    onClick={() => void packageAction('pause')}
                  >
                    暂停
                  </button>
                </div>
                <div
                  role="progressbar"
                  aria-valuenow={progress}
                  className="h-1.5 overflow-hidden rounded-full bg-fill"
                >
                  <div className="h-full rounded-full bg-indigo-500" style={{ width: `${progress}%` }} />
                </div>
              </div>
            ) : (
              <>
                {apk.phase === 'unpublished' && (
                  <p className="text-meta text-fg-tertiary">
                    暂时没有适合本机的在线安装包，可以选择已下载的官方 APK。
                  </p>
                )}
                {apk.phase === 'current' && (
                  <p className="flex items-center gap-1 text-meta text-emerald-400">
                    <Check size={15} />
                    已是适用于本机的最新版本
                  </p>
                )}
                {(update || ready) && apk.version && (
                  <div className="text-meta text-fg-secondary">
                    v{apk.version}
                    {apk.total ? ` · ${formatSize(apk.total)}` : ''}
                  </div>
                )}
                {ready && !installed && (
                  <p className="text-meta text-fg-secondary">
                    安装后点「完成」，回到这里创建或恢复环境。运行组件不需要单独打开。
                  </p>
                )}
                {ready && runtime?.busy && (
                  <p className="text-meta text-amber-400">
                    安装包已就绪。请先停止正在运行的环境，完成备份或恢复后再更新。
                  </p>
                )}
                <button
                  className={`w-full ${installed && !update && !ready ? secondary : primary}`}
                  disabled={working || (ready && runtime?.busy)}
                  onClick={async () => {
                    if (ready) await packageAction('install');
                    else if (update || runtime?.state === 'missing') await packageAction('download');
                    else await packageAction('check');
                  }}
                >
                  {apk.phase === 'verifying'
                    ? '正在校验签名…'
                    : apk.phase === 'checking'
                      ? '正在检查…'
                      : ready
                        ? '立即安装'
                        : apk.phase === 'paused'
                          ? '继续下载'
                          : update
                            ? '下载更新'
                            : installed
                              ? '检查组件更新'
                              : '下载运行组件'}
                </button>
              </>
            )}
            <button
              className="pressable w-full text-center text-meta text-indigo-400"
              disabled={working}
              onClick={() => void pick('import')}
            >
              从手机选择 APK
            </button>
          </>
        )}
        {!runtime && (
          <button className={secondary} onClick={() => void refresh()}>
            重试
          </button>
        )}
      </section>}
      {!target && installed && (
        <button
          className="pressable py-2 text-meta text-red-400"
          onClick={() => setDialog({ type: 'uninstall' })}
        >
          卸载运行组件
        </button>
      )}

      <MobileSheet
        open={dialog?.type === 'options' && !!selected}
        onClose={close}
        title={selected?.name}
      >
        {options}
      </MobileSheet>
      <MobileSheet
        open={dialog?.type === 'group' && !!selected}
        onClose={close}
        title="调整分组"
      >
        <form
          className="flex flex-col gap-3 px-4 pb-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (!selected) return;
            setLinuxGroup(selected.id, group);
            close();
            if (target) useLinuxStore.getState().show(false);
          }}
        >
          <LinuxGroupField value={group} onChange={setGroup} />
          <p className="text-meta text-fg-tertiary">分组和排序只保存在这台手机上。</p>
          <button className={primary}>保存</button>
        </form>
      </MobileSheet>
      <MobileSheet
        open={dialog?.type === 'new' || dialog?.type === 'rename'}
        onClose={close}
        title={dialog?.type === 'new' ? '创建 Debian 环境' : '重命名环境'}
      >
        <form
          className="flex flex-col gap-3 px-4 pb-4"
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <input
            className="field rounded-lg px-3 py-2.5 text-body"
            aria-label="环境名称"
            placeholder="Debian"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
          {dialog?.type === 'new' && <LinuxGroupField value={group} onChange={setGroup} />}
          {dialog?.type === 'new' && (
            <p className="text-meta leading-relaxed text-fg-tertiary">
              将使用独立的文件目录，初始约占 150 MB。PRoot 不是安全沙箱，请只运行可信程序。
            </p>
          )}
          <button className={primary} disabled={busy || (dialog?.type === 'rename' && !name.trim())}>
            {dialog?.type === 'new' ? '创建环境' : '保存'}
          </button>
        </form>
      </MobileSheet>
      <MobileSheet
        open={dialog?.type === 'stop' || dialog?.type === 'delete' || dialog?.type === 'uninstall'}
        onClose={close}
        title={
          dialog?.type === 'uninstall'
            ? '卸载运行组件？'
            : `${dialog?.type === 'stop' ? '停止' : '删除'}「${selected?.name ?? ''}」？`
        }
      >
        <div className="space-y-3 px-4 pb-4">
          <p className="text-body leading-relaxed text-fg-secondary">
            {dialog?.type === 'stop'
              ? `将${count ? `断开 ${count} 个会话，` : ''}结束这个环境里的进程和文件传输。已保存的文件会保留。`
              : dialog?.type === 'uninstall'
                ? runtime?.busy
                  ? '请先停止全部环境，等待正在进行的操作完成。'
                  : '系统会删除所有 Linux 环境、已安装的软件和手机互传目录。请先备份环境，并单独移走互传目录里的文件。SSH 连接不受影响。'
                : '这个环境及其中的所有文件都会被永久删除。其他环境不受影响。'}
          </p>
          <div className="flex gap-2">
            <button className={`${secondary} flex-1`} onClick={close}>
              取消
            </button>
            <button
              className={`${secondary} flex-1 text-red-400`}
              disabled={busy || (dialog?.type === 'uninstall' && runtime?.busy)}
              onClick={() => {
                close();
                if (dialog?.type === 'uninstall') void control({ action: 'uninstall' });
                else if (selected && (dialog?.type === 'stop' || dialog?.type === 'delete'))
                  void control({ action: dialog.type, id: selected.id });
              }}
            >
              {dialog?.type === 'stop'
                ? '确认停止'
                : dialog?.type === 'uninstall'
                  ? '继续卸载'
                  : '永久删除'}
            </button>
          </div>
        </div>
      </MobileSheet>
    </div>
  );
}
