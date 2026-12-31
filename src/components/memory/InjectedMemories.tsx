import { useMemo, useState } from 'react';
import { KIND_LABELS, scopeId, scopeLabel, type InjectedMemories, type ScopeRef } from '@/lib/memory';
import { openMemorySettings } from '@/stores/memoryNav';
import { useConnectionStore } from '@/stores/connectionStore';
import { GROUP_PREVIEW, groupInjected, type InjectedGroup } from './injectedGroups';

interface ListProps {
  data: InjectedMemories | null;
  error: string | null;
  onRetry?: () => void;
  /** 「管理记忆」跳到这台机器的作用域。 */
  focus?: ScopeRef;
  mobile?: boolean;
  onNavigate?: () => void;
}

/**
 * 弹层 / 底部面板里的列表：按作用域分组，只列标题，点「管理记忆」去管理页。
 *
 * 列表区自己滚动，「管理记忆」钉在底部——记忆多了入口也不会被挤到几屏之外。
 * 桌面弹层的高度由外层限定（本组件填满剩余空间）；手机底部面板没有固定高度，所以这里自己限高。
 *
 * 顶上一行报体积（共几条、多少字、全文几条、仅标题几条）：记忆段没有字数预算、带多少全看
 * 各条的档位，体积只能靠看得见来管——涨得离谱时去管理页把条目改成仅标题或删掉。
 */
export function InjectedMemoryList({ data, error, onRetry, focus, mobile = false, onNavigate }: ListProps) {
  const connections = useConnectionStore((s) => s.connections);
  const groups = useMemo(() => groupInjected(data?.provider?.pluginId ? null : data), [data]);

  if (error) {
    return (
      <div className="flex flex-col gap-2">
        <p role="alert" className="text-red-400">{error}</p>
        {onRetry && (
          <button type="button" className="hit-area self-start rounded-lg py-1 text-indigo-300 pressable focus-ring" onClick={onRetry}>
            重新读取
          </button>
        )}
      </div>
    );
  }
  if (!data) return <p className="text-fg-tertiary">读取中…</p>;
  if (!data.enabled) {
    return (
      <div className="flex flex-col gap-2">
        <p className="leading-relaxed text-fg-secondary">长期记忆已关闭，对话不会带上任何记忆，Agent 也不会再记新的。</p>
        <ManageLink focus={focus} mobile={mobile} onNavigate={onNavigate} label="去打开" />
      </div>
    );
  }
  if (data.provider?.pluginId) {
    const { name, pluginId, revision } = data.provider;
    return (
      <div className="flex flex-col gap-2 leading-relaxed text-fg-secondary">
        <p className="line-clamp-2 wrap-anywhere text-fg" title={name || pluginId}>
          记忆插件「<bdi>{name || pluginId}</bdi>」
        </p>
        {revision ? (
          <p>Agent 在对话时向插件读取记忆。打开这里不会调用插件，也不会显示内置记忆。</p>
        ) : (
          <p role="alert" className="text-amber-500">插件已失效，不会自动切回内置记忆库。请在记忆设置里重新选择。</p>
        )}
        <ManageLink mobile={mobile} onNavigate={onNavigate} label="记忆设置" />
      </div>
    );
  }

  const titleCount = groups.reduce((n, g) => n + g.items.filter((e) => e.carried === 'title').length, 0);
  const fullCount = groups.reduce((n, g) => n + g.items.filter((e) => e.carried !== 'title').length, 0);
  const titleOnly = titleCount > 0;

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2">
      <div
        className={`flex flex-col gap-3 overflow-y-auto overscroll-contain ${
          mobile ? 'max-h-[55dvh]' : 'min-h-0 flex-1 pr-1'
        }`}
      >
        <p className="leading-relaxed text-fg-tertiary">
          {data.frozen
            ? '这段对话开始时带给 Agent 的记忆。之后新记的从下一段对话起生效；你手动改的下一轮就生效。'
            : '下一轮（或新对话）起会带给 Agent 的记忆。'}
          {titleOnly && '标「仅标题」的，提示词里只放标题，细节 Agent 需要时再取。'}
        </p>
        {groups.length > 0 && (
          <p className="text-meta text-fg-tertiary">
            共 {data.items.length} 条 · {data.sectionChars} 字（全文 {fullCount} 条
            {titleCount > 0 ? `，仅标题 ${titleCount} 条` : ''}）
          </p>
        )}
        {groups.length === 0 ? (
          <p className="leading-relaxed text-fg-secondary">
            {data.frozen && data.pending > 0
              ? '这段对话开始时还没有记忆，所以一条都没带。'
              : data.elsewhere > 0
                ? '这台机器（和它所在的分组）还没有记忆。'
                : '还没有记忆。Agent 会在对话中记下值得长期记住的东西，你也可以在记忆管理里手动添加。'}
          </p>
        ) : (
          groups.map((g) => (
            <ScopeGroup key={scopeId(g.ref)} group={g} label={scopeLabel(g.ref, connections)} mobile={mobile} />
          ))
        )}
        {data.pending > 0 && (
          <p className="leading-relaxed text-fg-tertiary">
            另有 {data.pending} 条是这段对话开始后才记下的，下一段对话起会带上（压缩上下文后也会刷新）。
          </p>
        )}
        {data.elsewhere > 0 && (
          <p className="leading-relaxed text-fg-tertiary">
            记忆管理里另有 {data.elsewhere} 条属于别的机器或分组，不会带进这段对话。
          </p>
        )}
        {data.removedSince > 0 && (
          <p className="text-fg-tertiary">另有 {data.removedSince} 条已被删除，下一轮起不再带。</p>
        )}
      </div>
      <ManageLink focus={focus} mobile={mobile} onNavigate={onNavigate} label="管理记忆" builtin />
    </div>
  );
}

function ScopeGroup({ group, label, mobile }: { group: InjectedGroup; label: string; mobile: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const hidden = Math.max(0, group.items.length - GROUP_PREVIEW);
  const shown = expanded || hidden === 0 ? group.items : group.items.slice(0, GROUP_PREVIEW);
  return (
    <div className="flex flex-col gap-1">
      <div className="font-medium text-fg-secondary">
        {label}
        <span className="ml-2 font-normal text-fg-tertiary">{group.items.length}</span>
      </div>
      <ul className="flex flex-col gap-1">
        {shown.map(({ item: m, carried }) => (
          <li key={m.id} className="flex min-w-0 items-baseline gap-2" title={m.content}>
            <span className="shrink-0 text-fg-disabled">{KIND_LABELS[m.kind]}</span>
            <span className="min-w-0 truncate text-fg-secondary">{m.title}</span>
            {m.pinned && <span className="shrink-0 text-indigo-400/80">置顶</span>}
            {carried === 'title' && <span className="shrink-0 text-fg-disabled">仅标题</span>}
          </li>
        ))}
      </ul>
      {hidden > 0 && (
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          aria-expanded={expanded}
          className={`self-start rounded-md text-fg-tertiary transition hover:text-fg-secondary ${
            mobile ? '-ml-1 px-1 py-1' : '-ml-1 px-1 py-0.5'
          }`}
        >
          {expanded ? '收起' : `还有 ${hidden} 条`}
        </button>
      )}
    </div>
  );
}

function ManageLink({
  focus, mobile, onNavigate, label, builtin,
}: { focus?: ScopeRef; mobile: boolean; onNavigate?: () => void; label: string; builtin?: boolean }) {
  return (
    <button
      type="button"
      onClick={() => {
        onNavigate?.();
        openMemorySettings(focus, builtin ? 'builtin' : 'default');
      }}
      className={`self-start rounded-lg text-indigo-300 hover:bg-indigo-500/10 transition ${
        mobile ? '-ml-2 px-2 py-2' : '-ml-2 px-2 py-0.5'
      }`}
    >
      {label} →
    </button>
  );
}
