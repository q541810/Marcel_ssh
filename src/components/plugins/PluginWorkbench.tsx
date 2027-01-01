import { useState, type KeyboardEvent } from 'react';
import { ChevronRight, Search } from 'lucide-react';
import type { UiEntry } from '@/lib/pluginUi';
import { PluginEntryIcon } from './PluginEntryIcon';
import { stopPluginNavigationKey } from './usePluginWorkbench';

interface Props {
  groups: { title: string; entries: readonly UiEntry[] }[];
  onClose: () => void;
  mobile?: boolean;
}

/** 由桌面弹窗和手机抽屉分别承载。选中一项时交回给统一的插件页面管理器。 */
export function PluginWorkbench({ groups, onClose, mobile = false }: Props) {
  const [query, setQuery] = useState('');
  const needle = query.trim().toLowerCase();
  const results = groups
    .map(({ title, entries }) => ({
      title,
      entries: entries.filter((entry) =>
        [entry.label, entry.pluginName, entry.pluginId, entry.shortcutLabel, title].some((field) =>
          field?.toLowerCase().includes(needle),
        ),
      ),
    }))
    .filter(({ entries }) => entries.length);

  function choose(entry: UiEntry) {
    onClose();
    entry.open();
  }

  function navigate(event: KeyboardEvent<HTMLDivElement>) {
    stopPluginNavigationKey(event);
    if (event.nativeEvent.isComposing || event.keyCode === 229 || event.defaultPrevented) return;
    const { key, target, currentTarget } = event;
    if (mobile && key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) window.__marcelHandleBack?.();
      return;
    }
    if (event.altKey || event.metaKey || event.ctrlKey) return;
    if (key === 'Enter' && target instanceof HTMLInputElement && results.length) {
      event.preventDefault();
      if (!event.repeat) choose(results[0].entries[0]);
      return;
    }
    if (key !== 'ArrowDown' && key !== 'ArrowUp') return;
    event.preventDefault();
    const items = Array.from(currentTarget.querySelectorAll<HTMLElement>('input,button'));
    const next = items.indexOf(target as HTMLElement) + (key === 'ArrowDown' ? 1 : -1);
    items[(next + items.length) % items.length]?.focus();
  }

  return (
    <div data-plugin-ui-workbench="true" className="space-y-3 px-4 pb-4 text-fg" onKeyDown={navigate}>
      <div className="relative">
        <Search
          className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-fg-tertiary"
          size={15}
          aria-hidden
        />
        <input
          type="search"
          aria-label="搜索插件和命令"
          placeholder="搜索插件和命令"
          autoFocus={!mobile}
          autoComplete="off"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          className="field h-9 w-full rounded-lg pl-9 pr-3 text-body"
        />
      </div>
      {results.map(({ title, entries }) => (
        <section key={title} aria-label={title}>
          <h3 className="mb-1 px-2 text-caption font-medium text-fg-tertiary">{title}</h3>
          {entries.map((entry) => (
            <button
              key={entry.id}
              type="button"
              onClick={() => choose(entry)}
              className="pressable focus-ring flex w-full items-center gap-3 rounded-lg px-2 py-2 text-left hover:bg-state-soft focus-visible:bg-state-soft active:bg-state-mid"
            >
              {entry.contribution.icon && <PluginEntryIcon entry={entry} className="shrink-0 text-fg-secondary" />}
              <span className="min-w-0 flex-1">
                <span className="block break-words text-body font-medium">{entry.label}</span>
                <span className="block truncate text-caption text-fg-tertiary">
                  {entry.pluginName} · {entry.pluginId}
                </span>
              </span>
              {!mobile && entry.shortcutLabel ? (
                <kbd className="shrink-0 rounded-md border border-edge-subtle bg-surface-sunken px-2 py-1 font-sans text-caption text-fg-secondary">
                  {entry.shortcutLabel}
                </kbd>
              ) : (
                <ChevronRight size={16} className="shrink-0 text-fg-tertiary" aria-hidden />
              )}
            </button>
          ))}
        </section>
      ))}
      {!results.length && (
        <p role="status" className="py-4 text-center text-meta text-fg-secondary">
          没有匹配的插件或命令
        </p>
      )}
    </div>
  );
}
