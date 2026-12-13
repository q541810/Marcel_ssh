import {
  ChevronRight,
  HardDrive,
  MonitorCog,
  Server,
  Settings2,
  Smartphone,
  SquareTerminal,
} from 'lucide-react';
import { formatSize } from '@/lib/sftp-helpers';
import type { LinuxEnvironment } from '@/lib/tauri';
import { useLinuxStore, canOpenLinux } from '@/stores/linuxStore';
import { useSessionStore } from '@/stores/sessionStore';
import MobileSheet from './ui/MobileSheet';

import { environmentStatus } from './sessionUi';

export function NewConnectionMenu({
  open,
  close,
  onSSH,
}: {
  open: boolean;
  close: () => void;
  onSSH: () => void;
}) {
  const show = useLinuxStore((s) => s.show);
  const state = useLinuxStore((s) => s.runtime?.state);
  const action =
    'flex w-full items-center gap-3 rounded-xl px-3 py-3 text-left pressable active:bg-state-mid';
  return (
    <MobileSheet open={open} onClose={close} title="新建">
      <div className="px-2 pb-4">
        <button
          className={action}
          type="button"
          onClick={() => {
            close();
            onSSH();
          }}
        >
          <Server size={21} className="text-indigo-400" />
          <span className="min-w-0 flex-1">
            <span className="block text-body font-medium">SSH 连接</span>
            <span className="text-meta text-fg-tertiary">连接远程服务器</span>
          </span>
          <ChevronRight size={16} className="text-fg-tertiary" />
        </button>
        <button
          type="button"
          className={action}
          onClick={() => {
            close();
            show(true);
          }}
        >
          <Smartphone size={21} className="text-indigo-400" />
          <span className="min-w-0 flex-1">
            <span className="block text-body font-medium">本机 Linux</span>
            <span className="text-meta text-fg-tertiary">
              {state === 'unreachable'
                ? '打开已安装的运行组件'
                : state === 'ready'
                  ? '创建、恢复或管理环境'
                  : '按需安装，在手机上运行 Debian'}
            </span>
          </span>
          <ChevronRight size={16} className="text-fg-tertiary" />
        </button>
      </div>
    </MobileSheet>
  );
}

export function LinuxCards({ onConnect }: { onConnect: (env: LinuxEnvironment) => void }) {
  const { runtime, apk, show } = useLinuxStore();
  const sessions = useSessionStore((s) => s.sessions);
  const envs = runtime?.environments ?? [];
  const activeDownload = ['downloading', 'paused', 'verifying', 'ready'].includes(apk.phase);
  if (
    !envs.length &&
    !activeDownload &&
    (!runtime || runtime.state === 'missing' || runtime.state === 'unsupported')
  )
    return null;
  const progress =
    apk.phase === 'downloading' && apk.total
      ? Math.floor((100 * (apk.downloaded ?? 0)) / apk.total)
      : null;
  const subtitle = runtime?.state === 'ready' ? '创建第一个环境' : '查看组件状态';
  return (
    <section className="mb-4" aria-label="本机 Linux">
      <div className="mb-1 flex items-center justify-between px-1">
        <h2 className="text-meta font-medium text-fg-secondary">本机 Linux</h2>
        <button
          className="pressable flex items-center gap-1 py-1 text-meta text-indigo-400"
          onClick={() => show(true)}
        >
          <Settings2 size={15} />
          管理
        </button>
      </div>
      <div className="divide-y divide-edge-subtle overflow-hidden rounded-xl bg-surface-raised">
        {envs.map((env) => {
          const count = Object.values(sessions ?? {}).filter((s) => s.linuxId === env.id).length;
          return (
            <button
              key={env.id}
              className="flex w-full items-center gap-3 px-3 py-3 text-left pressable active:bg-state-mid"
              onClick={() => (canOpenLinux(env) ? onConnect(env) : show(true))}
            >
              <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-indigo-500/10 text-indigo-400">
                <SquareTerminal size={21} strokeWidth={1.7} />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-body font-medium">{env.name}</span>
                <span className="mt-0.5 flex items-center gap-1.5 text-meta text-fg-tertiary">
                  <span className={env.phase === 'running' ? 'text-emerald-400' : ''}>
                    {environmentStatus(env)}
                  </span>
                  {count > 0 ? (
                    <span>· 已打开 {count}</span>
                  ) : (
                    env.bytes != null && <span>· {formatSize(env.bytes)}</span>
                  )}
                </span>
              </span>
              <ChevronRight size={16} className="shrink-0 text-fg-tertiary" />
            </button>
          );
        })}
        {(!envs.length || activeDownload || apk.phase === 'available') && (
          <button
            className="flex w-full items-center gap-3 p-3 text-left text-body pressable active:bg-state-mid"
            onClick={() => show(true)}
          >
            {activeDownload ? <HardDrive size={19} /> : <MonitorCog size={19} />}
            <span className="flex-1">
              {runtime?.state === 'unreachable'
                ? '组件已安装，点此连接'
                : progress != null
                ? `下载运行组件 · ${progress}%`
                : apk.phase === 'ready'
                  ? '组件已就绪，点此安装'
                  : apk.phase === 'paused'
                    ? '继续下载运行组件'
                    : apk.phase === 'verifying'
                      ? '正在校验安装包…'
                      : apk.phase === 'available'
                        ? '组件有可用更新'
                        : subtitle}
            </span>
            <ChevronRight size={16} className="text-fg-tertiary" />
          </button>
        )}
      </div>
    </section>
  );
}
