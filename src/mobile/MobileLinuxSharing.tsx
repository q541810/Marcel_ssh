import { useState } from 'react';
import { Check, ChevronRight, FolderOpen, FolderPlus } from 'lucide-react';
import Toggle from '@/components/ui/Toggle';
import type { LinuxEnvironment, LinuxShare, LinuxShareMode } from '@/lib/tauri';
import { canOpenLinux, useLinuxStore } from '@/stores/linuxStore';
import MobileFileBrowser from './MobileFileBrowser';
import MobileSheet from './ui/MobileSheet';

import { isLinuxMount, linuxSharePresets as common } from './filesUi';
const row =
  'pressable flex min-h-12 w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left text-body active:bg-state-soft disabled:opacity-50';
const modes: Record<LinuxShareMode, string> = {
  read: '只读',
  write: '可读写',
  off: '不显示',
};

function preset(path: string) {
  return (
    common.find((item) => item.path === path) ?? {
      path,
      name: path.split('/').pop() ?? '',
    }
  );
}
function extraFolders(folders: LinuxShare[]) {
  return folders.filter((f) => !common.some((item) => item.path === f.path));
}

function ShareEditor({
  env,
  path,
  onClose,
}: {
  env: LinuxEnvironment;
  path: string;
  onClose: () => void;
}) {
  const folders = env.sharing?.folders ?? [];
  const existing = folders.find((item) => item.path === path);
  const mounted = isLinuxMount(env, path);
  const [name, setName] = useState(existing?.name ?? preset(path).name);
  const [mode, setMode] = useState<LinuxShareMode>(
    mounted ? 'off' : existing?.writable ? 'write' : 'read',
  );
  const [error, setError] = useState('');
  const busy = useLinuxStore((s) => s.busy);
  const parents = folders.filter(
    (f) => f.path !== path && (f.path === '/' || path.startsWith(f.path + '/')),
  );
  const parent = parents.find((f) => f.writable) ?? parents[0];
  const broad = path === '/root' || path === '/';
  const reEnable = !env.sharing?.enabled && folders.some((f) => f.path !== path);
  async function submit() {
    const result = await useLinuxStore.getState().control({
      action: 'shareFolder',
      id: env.id,
      name: name.trim(),
      path,
      mode,
    });
    if (result) onClose();
    else setError(useLinuxStore.getState().error || '暂时无法更改，请稍后重试');
  }
  return (
    <MobileSheet
      open
      title={existing ? '编辑共享文件夹' : '添加到系统文件'}
      onClose={onClose}
      dismissible={!busy}
    >
      <div className="space-y-3 px-4 pb-4">
        <p className="break-all text-meta text-fg-secondary">
          {env.name} · {path}
        </p>
        <label className="block space-y-1.5 text-meta text-fg-secondary">
          <span>系统文件中的名称</span>
          <input
            className="field w-full"
            value={name}
            disabled={busy || mode === 'off'}
            onChange={(e) => setName(e.target.value)}
          />
        </label>
        <div className="rounded-xl bg-surface-sunken">
          {(['read', 'write', 'off'] as const).map(
            (option) =>
              (existing || option !== 'off') &&
              (!mounted || option === 'off') && (
                <button
                  type="button"
                  className={row}
                  key={option}
                  disabled={busy}
                  aria-pressed={mode === option}
                  onClick={() => setMode(option)}
                >
                  <span className="flex-1">{modes[option]}</span>
                  {mode === option && <Check size={18} className="text-indigo-400" />}
                </button>
              ),
          )}
        </div>
        {mounted && (
          <p className="text-meta text-amber-400">
            此位置已挂载，暂不在系统文件中显示。保留入口会在取消挂载后重新显示原来的 Debian 目录。
          </p>
        )}
        {mode === 'off' ? (
          <p className="text-meta text-fg-secondary">移除此入口，保留 Linux 里的文件。</p>
        ) : (
          <p className="text-meta leading-relaxed text-fg-secondary">
            {mode === 'write'
              ? '获得授权的应用可以新建、修改和删除文件。'
              : '获得授权的应用可以查看和复制文件。'}
            {path === '/' && '只显示 Debian 中的实际文件，挂载和符号链接不在其中。'}
          </p>
        )}
        {broad && mode !== 'off' && (
          <p className="text-meta leading-relaxed text-amber-400">
            此目录可能包含密钥、配置和命令历史。
            {mode === 'write' && '修改系统或启动文件可能导致环境无法使用。'}
          </p>
        )}
        {parent &&
          !mounted &&
          (mode === 'off' ? env.sharing?.enabled : mode === 'read' && parent.writable) && (
            <p className="text-meta text-amber-400">
              通过「{parent.name}」仍可{parent.writable ? '读写' : '查看'}这里的文件。
            </p>
          )}
        {reEnable && mode !== 'off' && (
          <p className="text-meta text-amber-400">保存会同时重新显示此前保留的共享文件夹。</p>
        )}
        {error && (
          <p role="alert" className="text-meta text-red-400">
            {error}
          </p>
        )}
        <button
          className="pressable w-full rounded-xl bg-indigo-600 py-3 text-body font-medium text-white disabled:opacity-50"
          disabled={busy || (mode !== 'off' && !name.trim())}
          onClick={() => void submit()}
        >
          {mode === 'off' ? '移除入口' : reEnable ? '保存并重新显示' : '保存'}
        </button>
      </div>
    </MobileSheet>
  );
}

export default function MobileLinuxSharing({
  id,
  initialPath,
  onClose,
}: {
  id: string;
  initialPath?: string;
  onClose: () => void;
}) {
  const { runtime, busy, control } = useLinuxStore();
  const env = runtime?.environments?.find((item) => item.id === id);
  const [editing, setEditing] = useState(initialPath);
  const [browsing, setBrowsing] = useState(false);
  const [issue, setIssue] = useState('');
  if (!env || !canOpenLinux(env))
    return (
      <MobileSheet open title="文件共享与挂载" onClose={onClose}>
        <p role="alert" className="px-4 pb-4 text-body text-fg-secondary">
          环境暂时不可用，请返回检查状态。
        </p>
      </MobileSheet>
    );
  const enabled = !!env.sharing?.enabled;
  const folders = env.sharing?.folders ?? [];
  const documents = runtime?.capabilities?.includes('sharedDocuments');
  const mount = runtime?.capabilities?.includes('phoneMount');
  const change = async (action: 'showDocuments' | 'phoneMount', value: boolean) => {
    setIssue('');
    const result = await control({ action, id, enabled: value });
    if (!result) setIssue(useLinuxStore.getState().error || '暂时无法更改，请稍后重试');
  };
  return (
    <>
      <MobileSheet
        open={!initialPath && !editing && !browsing}
        onClose={onClose}
        title="文件共享与挂载"
      >
        <div className="space-y-4 px-4 pb-5">
          {documents && (
            <section>
              <div className="flex min-h-12 items-center gap-3">
                <h3 className="flex-1 text-body font-medium">在系统文件中显示</h3>
                <Toggle
                  checked={enabled}
                  disabled={busy}
                  ariaLabel="在系统文件中显示"
                  onChange={(value) => void change('showDocuments', value)}
                />
              </div>
              <p className="break-all text-meta leading-relaxed text-fg-secondary">
                {enabled
                  ? `在系统文件选择器侧栏打开「Marcel Linux」→「${env.name}」。停止环境后仍能访问，关闭此开关会撤销原来的访问授权。`
                  : folders.length
                    ? `重新开启会恢复显示「${folders.map((f) => f.name).join('」「')}」，其他应用需要重新授权。`
                    : '开启后只显示 /root/Shared，允许读写。其他目录由你逐个添加。'}
              </p>
              {enabled && (
                <div className="mt-3 rounded-xl bg-surface-sunken">
                  {[...common, ...extraFolders(folders)].map((item) => {
                    const folder = folders.find((f) => f.path === item.path);
                    return (
                      <button
                        key={item.path}
                        type="button"
                        className={row}
                        onClick={() => setEditing(item.path)}
                        disabled={busy}
                      >
                        <span className="min-w-0 flex-1">
                          <span className="block truncate">{folder?.name ?? item.name}</span>
                          <span className="block truncate text-caption text-fg-tertiary">
                            {item.path}
                          </span>
                        </span>
                        <span
                          className={`text-meta ${folder ? 'text-indigo-400' : 'text-fg-tertiary'}`}
                        >
                          {isLinuxMount(env, item.path)
                            ? '挂载中，暂不显示'
                            : folder
                              ? folder.writable
                                ? modes.write
                                : modes.read
                              : modes.off}
                        </span>
                        <ChevronRight size={15} className="text-fg-tertiary" />
                      </button>
                    );
                  })}
                  <button
                    type="button"
                    className={`${row} text-indigo-400`}
                    disabled={busy}
                    onClick={() => setBrowsing(true)}
                  >
                    <FolderPlus size={17} />
                    添加其他文件夹
                    {env.phase !== 'running' && (
                      <span className="ml-auto text-caption text-fg-tertiary">会启动环境</span>
                    )}
                  </button>
                </div>
              )}
            </section>
          )}
          {mount && (
            <section className="border-t border-edge-subtle pt-2">
              <div className="flex min-h-12 items-center gap-2">
                <FolderOpen size={17} className="text-fg-secondary" />
                <h3 className="flex-1 text-body font-medium">挂载手机互传目录</h3>
                <Toggle
                  checked={!!env.phoneMounted}
                  disabled={busy || env.phase === 'running'}
                  ariaLabel="挂载手机互传目录"
                  onChange={(value) => void change('phoneMount', value)}
                />
              </div>
              <div className="space-y-1.5 break-all text-meta leading-relaxed text-fg-secondary">
                <p>内部存储 / Android/media/com.marcel.ssh.linux/Marcel</p>
                <p>
                  在 Debian 里访问 /mnt/phone。所有开启挂载的环境及其中的程序和 Agent
                  都能读写同一批文件。
                </p>
                <p className="text-amber-400">
                  此目录不随环境备份，卸载组件会删除。
                  {env.phase === 'running' && '请先停止环境再更改挂载。'}
                </p>
              </div>
            </section>
          )}
          {issue && (
            <p role="alert" className="text-meta text-red-400">
              {issue}
            </p>
          )}
        </div>
      </MobileSheet>
      {editing && (
        <ShareEditor
          env={env}
          path={editing}
          onClose={() => (initialPath ? onClose() : setEditing(undefined))}
        />
      )}
      {browsing && (
        <MobileFileBrowser
          location={{ kind: 'linux', env }}
          sessionId=""
          mode="directory"
          onClose={() => setBrowsing(false)}
          onDirectory={(path) => {
            setBrowsing(false);
            setEditing(path);
          }}
        />
      )}
    </>
  );
}
