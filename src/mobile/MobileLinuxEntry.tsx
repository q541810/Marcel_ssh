import { Check, ChevronRight, Server, Smartphone } from 'lucide-react';
import { groupNameOf, groupValueOf, UNGROUPED_NAME } from '@/lib/connectionOrder';
import type { LinuxPackage, LinuxRuntime } from '@/lib/tauri';
import { useConnectionStore } from '@/stores/connectionStore';
import { useLinuxStore, visibleLinuxEnvironments } from '@/stores/linuxStore';
import { mobileConnectionGroups, useLinuxPositions } from './mobileConnectionOrder';
import MobileSheet from './ui/MobileSheet';

function linuxHint(state: LinuxRuntime['state'] | undefined, apk: LinuxPackage) {
  if (state === 'unreachable') return '打开已安装的运行组件';
  switch (apk.phase) {
    case 'downloading':
      return apk.total
        ? `下载运行组件 · ${Math.floor((100 * (apk.downloaded ?? 0)) / apk.total)}%`
        : '正在下载运行组件…';
    case 'verifying':
      return '正在校验安装包…';
    case 'paused':
      return '继续下载运行组件';
    case 'ready':
      return '组件已就绪，点此安装';
    case 'available':
      if (state === 'ready') return '组件有可用更新';
  }
  if (state === 'ready') return '创建、恢复或管理环境';
  if (state && state !== 'missing') return '查看组件状态';
  return '按需安装，在手机上运行 Debian';
}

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
  const hint = useLinuxStore((s) => linuxHint(s.runtime?.state, s.apk));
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
            <span className="text-meta text-fg-tertiary">{hint}</span>
          </span>
          <ChevronRight size={16} className="text-fg-tertiary" />
        </button>
      </div>
    </MobileSheet>
  );
}

export function LinuxGroupField({
  value,
  onChange,
}: {
  value: string;
  onChange: (value: string) => void;
}) {
  const connections = useConnectionStore((s) => s.connections);
  const environments = useLinuxStore(visibleLinuxEnvironments);
  const groups = mobileConnectionGroups(connections, environments, useLinuxPositions());
  const names = new Set([UNGROUPED_NAME, ...groups.map((group) => group.name)]);
  return (
    <div className="space-y-2">
      <label className="block text-meta text-fg-secondary">
        连接分组
        <input
          className="field mt-1.5 block w-full rounded-lg px-3 py-2.5 text-body text-fg"
          placeholder={UNGROUPED_NAME}
          value={value}
          onChange={(event) => onChange(event.target.value)}
        />
      </label>
      {names.size > 1 && (
        <div className="flex max-h-32 flex-wrap gap-2 overflow-y-auto">
          {[...names].map((name) => {
            const selected = groupNameOf({ group: value }) === name;
            return (
              <button
                key={name}
                type="button"
                aria-pressed={selected}
                onClick={() => onChange(groupValueOf(name) ?? '')}
                className={`pressable flex max-w-full items-center gap-1 rounded-lg px-2.5 py-1.5 text-meta ${
                  selected ? 'bg-indigo-500/15 text-indigo-400' : 'bg-fill-soft text-fg-secondary'
                }`}
              >
                {selected && <Check size={14} className="shrink-0" />}
                <span className="truncate">{name}</span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}
