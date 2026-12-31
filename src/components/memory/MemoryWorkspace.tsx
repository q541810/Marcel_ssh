import { useEffect, useState, type ReactNode } from 'react';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import MobileSheet from '@/mobile/ui/MobileSheet';
import { useMemoryStore } from '@/stores/memoryStore';
import { useMemoryManager, type MemoryManager } from './useMemoryManager';
import { manageTitle, type MemorySource, type MemoryWorkspaceSource } from './useMemoryProviderSettings';
import type { ManagedPlugin } from './usePluginMemory';
import MemoryCopyDialog from './MemoryCopyDialog';

interface Props {
  source: MemorySource;
  active: boolean;
  mobile?: boolean;
  children: (manager: MemoryManager, assistant: string | null, title: string) => ReactNode;
}

/** 不直接把可见的内置备份当成 Agent 选择。用户可以查看它，但整理助手始终只操作当前库。 */
export function MemoryWorkspace({ source, active, mobile = false, children }: Props) {
  if (!active) return null;
  const library = source.current;
  if (!library && !source.error) return (
    <p role="status" className="text-body text-fg-secondary">正在确认记忆库…</p>
  );
  const key = library ? JSON.stringify([library.binding.selection, library.binding.revision]) : 'unknown';
  return (
    <Library key={key} source={library} mobile={mobile}>
      {children}
    </Library>
  );
}

interface LibraryProps {
  source: MemoryWorkspaceSource | null;
  mobile: boolean;
  children: Props['children'];
}

function Library({ source, mobile, children }: LibraryProps) {
  const pending = useMemoryStore((s) => s.pendingFocus);
  const plugin = source?.target && source.binding.pluginId
    ? { id: source.binding.pluginId, target: source.target, name: source.name } : undefined;
  const builtin = source && !source.binding.pluginId;
  const [viewBackup, setBackup] = useState(!builtin && !!pending?.builtin);
  // 先决定打开哪个库，再让该库的管理器消费筛选。内置计数跳转时不向插件发请求。
  const backup = !builtin && (pending?.builtin ?? viewBackup);
  useEffect(() => {
    if (!pending || pending !== useMemoryStore.getState().pendingFocus) return;
    // 外部 store 的清空是同步的，先等本地视图切换完成，避免短暂挂回默认库。
    if (viewBackup !== backup) {
      setBackup(backup);
      return;
    }
    useMemoryStore.getState().setPendingFocus(undefined);
  }, [pending, backup, viewBackup]);
  return (
    <>
      {!builtin && (
        <div className="flex min-w-0 flex-wrap items-center gap-3">
          <p className="min-w-0 flex-auto basis-40 text-meta leading-relaxed text-fg-secondary wrap-anywhere">
            {backup ? '正在查看内置库。这里的改动不会写入插件。'
              : !source ? '无法确认当前记忆库，请在记忆设置中重新读取。'
              : source.issue ?? <>当前管理「<bdi>{source.name}</bdi>」。也可单独查看原有的内置记忆。</>}
          </p>
          <Button variant="secondary" type="button" size="sm" className="hit-area"
            onClick={() => setBackup(!backup)}>
            {backup ? plugin ? '返回插件记忆' : '收起内置库' : '查看内置记忆'}
          </Button>
        </div>
      )}
      {(backup || builtin || plugin) && (
        <Management key={backup ? 'backup' : 'active'} plugin={backup ? undefined : plugin}
          mobile={mobile} assistant={!source || backup ? null : '整理助手 · ' + source.name}>
          {children}
        </Management>
      )}
    </>
  );
}

function Management({ plugin, mobile, assistant, children }: {
  plugin?: ManagedPlugin;
  mobile: boolean;
  assistant: string | null;
  children: Props['children'];
}) {
  const manager = useMemoryManager(plugin);
  return (
    <>
      {plugin && (
        <div className="flex min-w-0 flex-wrap items-center gap-3">
          <MemoryCopyDialog plugin={plugin} mobile={mobile} disabled={!!manager.plugin?.writing} />
          {manager.reloading ? (
            <Button type="button" size="sm" variant="ghost" className="hit-area" onClick={manager.stopReading}>
              停止读取
            </Button>
          ) : (
            <Button type="button" size="sm" variant="ghost" className="hit-area" onClick={manager.reload}>
              {manager.loadError ? '重新读取' : '刷新插件记忆'}
            </Button>
          )}
          {manager.plugin?.writing && (
            <Button type="button" size="sm" variant="ghost" className="hit-area" onClick={manager.plugin.stopWriting}>
              停止写入
            </Button>
          )}
          {manager.plugin?.stopped && (
            <p role="status" className="text-meta text-fg-secondary">
              已请求停止写入。已保存的改动会保留，请刷新插件记忆核对。
            </p>
          )}
          <ConfirmDelete manager={manager} mobile={mobile} />
        </div>
      )}
      {children(manager, assistant, plugin ? '记忆管理 · ' + plugin.name : manageTitle)}
    </>
  );
}

function ConfirmDelete({ manager, mobile }: { manager: MemoryManager; mobile: boolean }) {
  const title = '删除插件记忆';
  const actions = (
    <div className={`flex flex-wrap justify-end gap-3 ${mobile ? '' : 'px-4 pb-4 pt-2'}`}>
      <Button variant="secondary" type="button" className="hit-area" onClick={manager.cancelDelete}>取消</Button>
      <Button variant="danger" type="button" className="hit-area" disabled={manager.plugin?.writing}
        onClick={manager.confirmDelete}>确认删除</Button>
    </div>
  );
  const body = (
    <p className="px-4 py-3 text-body leading-relaxed text-fg-secondary wrap-anywhere">
      将从「<bdi>{manager.plugin?.name}</bdi>」删除「<bdi>{manager.deleting?.title}</bdi>」。此操作无法在内置库撤销。
    </p>
  );
  return mobile ? (
    <MobileSheet open={!!manager.deleting} title={title} onClose={manager.cancelDelete} footer={actions}>
      {body}
    </MobileSheet>
  ) : (
    <Modal open={!!manager.deleting} title={title} onClose={manager.cancelDelete}>
      {body}{actions}
    </Modal>
  );
}
