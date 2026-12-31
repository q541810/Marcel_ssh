import { useState, type ReactNode } from 'react';
import { ChevronDown, Pin, Plus, Search } from 'lucide-react';
import Toggle from '@/components/ui/Toggle';
import MemoryEditDialog from '@/components/memory/MemoryEditDialog';
import MemoryAssistantLauncher from '@/components/memory/MemoryAssistantLauncher';
import { filterKey, type MemoryManager } from '@/components/memory/useMemoryManager';
import { MemoryWorkspace } from '@/components/memory/MemoryWorkspace';
import {
  mcpHint,
  memoryModelHint,
  memoryProviderField,
  memoryProviderSettings,
  reflectionHint,
  subagentHint,
  useMemorySource,
} from '@/components/memory/useMemoryProviderSettings';
import { useSettingsActions } from '@/hooks/SettingsActionsContext';
import { emptyRegistry, modelFullLabel } from '@/lib/llmRegistry';
import {
  KIND_LABELS,
  SOURCE_LABELS,
  effectiveInject,
  injectLocked,
  relativeTime,
  scopeLabel,
  scopeOf,
  type MemoryFilter,
  type MemoryItem,
  type ScopeEntry,
} from '@/lib/memory';
import type { LlmRegistry, MemorySettings } from '@/lib/types';
import { DEFAULT_MEMORY_SETTINGS } from '@/stores/settingsStore';
import { useConnectionStore } from '@/stores/connectionStore';
import MobileSheet from '../ui/MobileSheet';
import MobileSelect from '../ui/MobileSelect';
import { MobileSettingRow } from './MobileSettingRow';
import { MobileModelPickerSheet } from './MobileModelSection';
import { MemoryAccessControl } from '@/components/settings/MemoryAccessControl';
import { PluginProviderPicker } from '@/components/settings/PluginProviderPicker';

/** 手机端「记忆」：开关与记忆模型、整理助手、记忆管理（与桌面 `MemorySection` 同一套逻辑）。 */
export function MobileMemorySection({ active = true }: { active?: boolean }) {
  const { settings, update } = useSettingsActions();
  const ms: MemorySettings = settings.memorySettings ?? DEFAULT_MEMORY_SETTINGS;
  const source = useMemorySource();
  const { reflection, notice, external } = memoryProviderSettings(ms, source.current);
  const registry: LlmRegistry = settings.llmRegistry ?? emptyRegistry();
  const [modelPicker, setModelPicker] = useState(false);
  const setMs = (patch: Partial<MemorySettings>) => update({ memorySettings: { ...ms, ...patch } });
  const memoryModelId = registry.slots.memoryModelId ?? '';

  return (
    <div className="flex flex-col gap-3">
      <MobileSettingRow
        label="启用长期记忆"
        description="关闭后暂停 Agent 记忆、后台复盘和外部访问。已有记忆仍可手动管理。"
        trailing={<Toggle ariaLabel="启用长期记忆" checked={ms.enabled} onChange={(v) => setMs({ enabled: v })} />}
      />
      <MobileSettingRow {...memoryProviderField}>
        <PluginProviderPicker kind="memory" Picker={MobileSelect} active={active} onResolved={source.onResolved} />
        {notice && <p className="mt-2 text-meta leading-relaxed text-fg-secondary">{notice}</p>}
      </MobileSettingRow>
      <MobileSettingRow
        label="后台复盘"
        description={reflectionHint}
        trailing={<Toggle {...reflection} onChange={(v) => setMs({ autoReflect: v })} />}
      />
      <MobileSettingRow
        label="记忆模型"
        description={memoryModelHint}
      >
        <button
          type="button"
          onClick={() => setModelPicker(true)}
          className="mt-2 flex w-full items-center justify-between gap-2 rounded-lg border border-edge bg-fill px-3 py-2.5 text-body text-fg active:bg-state-mid"
        >
          <span className="truncate">{memoryModelId ? modelFullLabel(registry, memoryModelId) : '跟随会话模型'}</span>
          <ChevronDown className="h-4 w-4 flex-shrink-0 text-fg-tertiary" />
        </button>
      </MobileSettingRow>

      <MobileSettingRow
        label="外部 MCP 客户端"
        description={mcpHint}
      >
        <MemoryAccessControl
          mobile
          value={ms.mcpAccess}
          {...external}
          onChange={(mcpAccess) => setMs({ mcpAccess })}
          ariaLabel="外部 MCP 客户端的记忆权限"
        />
      </MobileSettingRow>

      <MobileSettingRow
        label="MCP 远程子 Agent"
        description={subagentHint}
      >
        <MemoryAccessControl
          mobile
          value={ms.mcpSubagentAccess}
          {...external}
          onChange={(mcpSubagentAccess) => setMs({ mcpSubagentAccess })}
          ariaLabel="MCP 远程子 Agent 的记忆权限"
        />
      </MobileSettingRow>

      <MemoryWorkspace source={source} active={active} mobile>
        {(manager, assistant, title) => (
          <>
            {assistant && (
              <>
                <SectionTitle title={assistant} />
                <div className="rounded-xl border border-edge-subtle bg-surface px-3 py-3">
                  <MemoryAssistantLauncher focus={manager.focus} mobile title={assistant} plugin={!!manager.plugin} />
                </div>
              </>
            )}
            <MobileManage manager={manager} title={title} />
          </>
        )}
      </MemoryWorkspace>

      <MobileModelPickerSheet
        open={modelPicker}
        onClose={() => setModelPicker(false)}
        title="选择记忆模型"
        registry={registry}
        value={memoryModelId}
        allowEmpty
        emptyLabel="跟随会话模型"
        onChange={(modelId) => update({ llmRegistry: { ...registry, slots: { ...registry.slots, memoryModelId: modelId } } })}
      />
    </div>
  );
}

function SectionTitle({ title, action }: { title: string; action?: ReactNode }) {
  return (
    <div className="mt-3 flex items-center justify-between px-1">
      <h2 className="min-w-0 line-clamp-2 text-meta font-medium text-fg-tertiary wrap-anywhere">{title}</h2>
      {action}
    </div>
  );
}

function MobileManage({ manager, title }: { manager: MemoryManager; title: string }) {
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<MemoryItem | null>(null);
  const [actionsFor, setActionsFor] = useState<MemoryItem | null>(null);
  const { directory, filter, setFilter } = manager;

  const chips: { key: string; label: string; count: number; fresh: boolean; filter: MemoryFilter }[] = [
    { key: 'all', label: '全部', count: directory.total, fresh: directory.totalNew > 0, filter: { kind: 'all' } },
    ...(manager.mcpCount > 0 ? [{ key: 'mcp', label: 'MCP Agent', count: manager.mcpCount, fresh: manager.mcpNewCount > 0, filter: { kind: 'mcp' } as MemoryFilter }] : []),
    { key: 'user', label: '全局', count: directory.global.count, fresh: directory.global.newCount > 0, filter: { kind: 'scope', ref: directory.global.ref } },
    ...directory.groups.map((e) => chipFor(e, `分组 ${e.ref.key}`)),
    ...directory.hosts.map((e) => chipFor(e, e.label)),
    ...(directory.orphanHosts.length > 0
      ? [{ key: 'orphan-hosts', label: '已删除的连接', count: sum(directory.orphanHosts), fresh: false, filter: { kind: 'orphan-hosts' } as MemoryFilter }]
      : []),
    ...(directory.orphanGroups.length > 0
      ? [{ key: 'orphan-groups', label: '已不存在的分组', count: sum(directory.orphanGroups), fresh: false, filter: { kind: 'orphan-groups' } as MemoryFilter }]
      : []),
  ];
  const activeKey = filterKey(filter);

  return (
    <>
      <SectionTitle
        title={title}
        action={
          <button
            type="button"
            onClick={() => setCreating(true)}
            className="-mr-1 flex shrink-0 items-center gap-1 rounded-lg px-2 py-1.5 text-caption text-indigo-300 active:bg-state-soft hit-area"
          >
            <Plus className="h-3.5 w-3.5" aria-hidden />
            新增
          </button>
        }
      />
      <div className="-mx-3 flex gap-2 overflow-x-auto px-3 pb-1 [scrollbar-width:none]" role="tablist" aria-label="记忆作用域">
        {chips.map((c) => {
          const active = filterKey(c.filter) === activeKey;
          return (
            <button
              key={c.key}
              type="button"
              role="tab"
              aria-selected={active}
              onClick={() => setFilter(c.filter)}
              className={`flex flex-shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border px-3 py-1.5 text-meta pressable ${
                active ? 'border-indigo-500/60 bg-indigo-500/15 text-fg' : 'border-edge-subtle bg-surface text-fg-secondary'
              }`}
            >
              {c.label}
              {c.count > 0 && <span className="tabular-nums text-fg-tertiary">{c.count}</span>}
              {c.fresh && <span className="h-1.5 w-1.5 rounded-full bg-indigo-400" aria-label="有新的" />}
            </button>
          );
        })}
      </div>

      <label className="flex items-center gap-2 rounded-xl border border-edge-subtle bg-surface px-3 py-2.5 focus-within:border-indigo-500/70">
        <Search className="h-4 w-4 shrink-0 text-fg-tertiary" aria-hidden />
        <input
          value={manager.query}
          onChange={(e) => manager.setQuery(e.target.value)}
          placeholder="搜索标题或内容"
          className="min-w-0 flex-1 bg-transparent text-body text-fg placeholder:text-fg-tertiary focus:outline-none"
        />
      </label>

      <MobileFilterHeader manager={manager} />

      {manager.undo && (
        <div className="flex items-center justify-between gap-3 rounded-xl border border-edge bg-surface-raised px-3 py-2 text-meta">
          <span className="min-w-0 truncate text-fg-secondary">{manager.undo.text}</span>
          <button type="button" onClick={() => void manager.undoLast()}
            className="shrink-0 rounded-lg px-2.5 py-1.5 font-medium text-indigo-300 active:bg-indigo-500/10">
            撤销
          </button>
        </div>
      )}
      {manager.actionError && <p role="alert" className="px-1 text-meta text-red-400 wrap-anywhere">{manager.actionError}</p>}

      {!manager.loaded ? (
        <p role="status" className="py-8 text-center text-body text-fg-tertiary wrap-anywhere">{manager.loadError ?? '读取中…'}</p>
      ) : manager.items.length === 0 ? (
        <p className="px-2 py-8 text-center text-body leading-relaxed text-fg-tertiary">
          {manager.query.trim()
            ? `没有匹配「${manager.query.trim()}」的记忆`
            : '当前范围还没有记忆。点「新增」写下第一条。'}
        </p>
      ) : (
        <ul className="flex flex-col gap-2">
          {manager.items.map((m) => (
            <MobileItem key={m.id} item={m} showScope={filter.kind !== 'scope'} onOpen={() => setActionsFor(m)} />
          ))}
        </ul>
      )}

      <MobileSheet open={!!actionsFor} onClose={() => setActionsFor(null)}
        title={actionsFor && <span className="block wrap-anywhere">{actionsFor.title}</span>}>
        {actionsFor && (
          <div className="flex flex-col gap-1 px-4 pb-4">
            <p className="whitespace-pre-wrap break-words pb-2 text-body leading-relaxed text-fg-secondary">{actionsFor.content}</p>
            <SheetAction onClick={() => { const m = actionsFor; setActionsFor(null); setEditing(m); }}>编辑</SheetAction>
            <SheetAction onClick={() => { const m = actionsFor; setActionsFor(null); void manager.togglePin(m); }}>
              {actionsFor.pinned ? '取消置顶' : '置顶'}
            </SheetAction>
            {!injectLocked(actionsFor) && (
              <SheetAction onClick={() => { const m = actionsFor; setActionsFor(null); void manager.toggleInject(m); }}>
                {effectiveInject(actionsFor) === 'title' ? '改成全文带给 Agent' : '改成只带标题'}
              </SheetAction>
            )}
            <SheetAction danger onClick={() => { const m = actionsFor; setActionsFor(null); void manager.remove(m); }}>
              删除
            </SheetAction>
          </div>
        )}
      </MobileSheet>
      <MemoryEditDialog plugin={manager.plugin} open={!!editing} item={editing} onClose={() => setEditing(null)} />
      <MemoryEditDialog plugin={manager.plugin} open={creating} item={null} defaultScope={manager.focus ?? undefined} onClose={() => setCreating(false)} />
    </>
  );
}

function chipFor(e: ScopeEntry, label: string) {
  return { key: `${e.ref.scope}:${e.ref.key}`, label, count: e.count, fresh: e.newCount > 0, filter: { kind: 'scope', ref: e.ref } as MemoryFilter };
}

function sum(entries: ScopeEntry[]) {
  return entries.reduce((n, e) => n + e.count, 0);
}

function MobileFilterHeader({ manager }: { manager: MemoryManager }) {
  if (manager.plugin) return null;
  const { filter, directory, selectedEntry } = manager;
  let text: string | null = null;
  let clearable: ScopeEntry | null = null;
  if (filter.kind === 'orphan-hosts') {
    text = '这些机器的连接已经删掉了，记忆还留着。确认用不上就删掉。';
    if (directory.orphanHosts.length === 1) clearable = directory.orphanHosts[0];
  } else if (filter.kind === 'orphan-groups') {
    text = '这些分组已经不存在了。还有用的可以编辑改到别的作用域，没用的删掉。';
    if (directory.orphanGroups.length === 1) clearable = directory.orphanGroups[0];
  } else if (selectedEntry && selectedEntry.count > 0) {
    clearable = selectedEntry;
  }
  if (!text && !clearable) return null;
  return (
    <div className="flex items-center justify-between gap-3 px-1 text-meta text-fg-tertiary">
      <span className="min-w-0">{text}</span>
      {clearable && (
        <button
          type="button"
          onClick={() => void manager.clearScope(clearable!)}
          className="shrink-0 rounded-lg px-2.5 py-1.5 text-fg-secondary active:bg-red-500/10 active:text-red-300"
        >
          清空 {clearable.label}
        </button>
      )}
    </div>
  );
}

function MobileItem({ item, showScope, onOpen }: { item: MemoryItem; showScope: boolean; onOpen: () => void }) {
  const connections = useConnectionStore((s) => s.connections);
  return (
    <li>
      <button
        type="button"
        onClick={onOpen}
        className="w-full rounded-xl border border-edge-subtle bg-surface px-3 py-3 text-left pressable"
      >
        <div className="flex min-w-0 items-center gap-2">
          {item.pinned && <Pin className="h-3 w-3 shrink-0 text-indigo-400" aria-label="置顶" />}
          <span className="min-w-0 flex-1 truncate text-body font-medium text-fg">{item.title}</span>
          {item.isNew && <span className="shrink-0 rounded bg-indigo-500/20 px-1.5 py-px text-caption text-indigo-300">新</span>}
          {effectiveInject(item) === 'title' && (
            <span
              className="shrink-0 rounded bg-surface-raised px-1.5 py-px text-caption text-fg-tertiary"
              aria-label="只带标题：提示词里只带这一行，细节由 Agent 需要时再取"
            >
              仅标题
            </span>
          )}
          <span className="shrink-0 rounded bg-surface-raised px-1.5 py-px text-caption text-fg-secondary">{KIND_LABELS[item.kind]}</span>
        </div>
        <p className="mt-1 line-clamp-2 break-words text-meta leading-relaxed text-fg-secondary">{item.content}</p>
        <div className="mt-1 text-caption text-fg-disabled wrap-anywhere">
          {showScope && <>{scopeLabel(scopeOf(item), connections)} · </>}
          {SOURCE_LABELS[item.source]}记的{item.updatedAt && ' · ' + relativeTime(item.updatedAt)}
        </div>
      </button>
    </li>
  );
}

function SheetAction({ children, onClick, danger = false }: { children: ReactNode; onClick: () => void; danger?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`rounded-xl px-4 py-3 text-left text-body active:bg-state-soft ${danger ? 'text-red-400' : 'text-fg'}`}
    >
      {children}
    </button>
  );
}
