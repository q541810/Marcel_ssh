import { useEffect, useMemo, useRef, useState } from 'react';
import Modal from '@/components/ui/Modal';
import Select, { type SelectSource } from '@/components/ui/Select';
import SegmentedControl from '@/components/ui/SegmentedControl';
import Toggle from '@/components/ui/Toggle';
import MobileSheet from '@/mobile/ui/MobileSheet';
import { MobileChoiceGroup } from '@/mobile/ui/MobileChoiceGroup';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { collectPlatformHints, isMobilePlatform } from '@/platform';
import { getErrorMessage } from '@/lib/errors';
import {
  GLOBAL_SCOPE,
  INJECT_HINTS,
  INJECT_LABELS,
  KIND_HINTS,
  KIND_LABELS,
  KIND_ORDER,
  MEMORY_CONTENT_MAX,
  MEMORY_TITLE_MAX,
  MEMORY_TITLE_ONLY_CONTENT_MAX,
  contentMaxFor,
  effectiveInject,
  injectLocked,
  sameScope,
  scopeId,
  scopeLabel,
  scopeOf,
  type MemoryInject,
  type MemoryItem,
  type MemoryKind,
  type MemoryWriteOp,
  type ScopeRef,
} from '@/lib/memory';
import { useConnectionStore } from '@/stores/connectionStore';
import { useMemoryStore } from '@/stores/memoryStore';
import type { PluginLibrary } from './usePluginMemory';

interface Props {
  open: boolean;
  onClose: () => void;
  /** 要改的那条；`null` = 新增。 */
  item: MemoryItem | null;
  /** 历史中的操作卡始终编辑生成这张卡的内置记忆。管理页则显式传当前插件。 */
  plugin?: PluginLibrary;
  /** 新增时预选的作用域（管理页当前筛选的那个）。 */
  defaultScope?: ScopeRef;
  /** 保存成功（返回写入后的那条）。 */
  onSaved?: (item: MemoryItem | null) => void;
}

/** 作用域选项：全局 → 各分组 → 各连接；当前值指向已删除的连接 / 分组时补一项，免得看起来像没选。 */
function useScopeOptions(current: ScopeRef) {
  const connections = useConnectionStore((s) => s.connections);
  return useMemo(() => {
    const groups: string[] = [];
    for (const c of connections) {
      const g = c.group?.trim();
      if (g && !groups.includes(g)) groups.push(g);
    }
    const flat: { ref: ScopeRef; label: string; section: string }[] = [
      { ref: GLOBAL_SCOPE, label: '全局（关于你本人，每台机器都适用）', section: '' },
      ...groups.map((g) => ({ ref: { scope: 'group' as const, key: g }, label: `分组「${g}」`, section: '分组' })),
      ...connections.map((c) => ({ ref: { scope: 'host' as const, key: c.id }, label: c.name, section: '机器' })),
    ];
    if (!flat.some((o) => sameScope(o.ref, current))) {
      flat.push({ ref: current, label: scopeLabel(current, connections), section: '其他' });
    }
    return flat;
  }, [connections, current]);
}

export default function MemoryEditDialog({ open, onClose, item, defaultScope, onSaved, plugin }: Props) {
  const mobile = useMemo(() => isMobilePlatform(collectPlatformHints()), []);
  const [title, setTitle] = useState('');
  const [content, setContent] = useState('');
  const [kind, setKind] = useState<MemoryKind>('fact');
  const [scope, setScope] = useState<ScopeRef>(GLOBAL_SCOPE);
  const [pinned, setPinned] = useState(false);
  const [inject, setInject] = useState<MemoryInject>('full');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const titleRef = useRef<HTMLInputElement>(null);
  const editor = useRef<AbortController>();

  useEffect(() => {
    if (!open) return;
    setTitle(item?.title ?? '');
    setContent(item?.content ?? '');
    setKind(item?.kind ?? 'fact');
    setScope(item ? scopeOf(item) : (defaultScope ?? GLOBAL_SCOPE));
    setPinned(item?.pinned ?? false);
    setInject(item?.inject ?? 'full');
    setError(null);
    setSaving(false);
    // 桌面打开即可输入；手机不抢焦点（会弹键盘挡住表单）。
    if (!mobile) requestAnimationFrame(() => titleRef.current?.focus());
    const session = new AbortController();
    editor.current = session;
    return () => session.abort();
  }, [open, item, defaultScope, mobile]);

  const scopeOptions = useScopeOptions(scope);
  const titleLen = [...title.trim()].length;
  const contentLen = [...content.trim()].length;
  // 置顶的和偏好（规矩）锁死为全文：开关置灰，保存时也按全文提交（与后端归整结果一致）。
  const locked = injectLocked({ pinned, kind });
  const effective = effectiveInject({ pinned, kind, inject });
  const contentMax = contentMaxFor(effective);
  const invalid =
    titleLen === 0 ? '标题不能为空'
    : titleLen > MEMORY_TITLE_MAX ? `标题最多 ${MEMORY_TITLE_MAX} 字`
    : contentLen === 0 ? '内容不能为空'
    : contentLen > contentMax
      ? locked
        ? `${pinned ? '置顶的' : '偏好'}记忆总是全文带给 Agent（最多 ${MEMORY_CONTENT_MAX} 字）：先精简正文${pinned ? '，或者不置顶' : ''}`
        : effective === 'full'
          ? `全文带入最多 ${MEMORY_CONTENT_MAX} 字：精简成结论，或者改成「仅标题」（最多 ${MEMORY_TITLE_ONLY_CONTENT_MAX} 字）`
          : `仅标题最多 ${MEMORY_TITLE_ONLY_CONTENT_MAX} 字`
    : null;

  const save = async () => {
    if (invalid || saving || plugin?.writing) return;
    const session = editor.current;
    if (!session || session.signal.aborted) return;
    setSaving(true);
    setError(null);
    let op: MemoryWriteOp;
    if (item) {
      op = {
        op: 'update',
        id: item.id,
        expectedVersion: item.version,
        title: title.trim(),
        content: content.trim(),
        kind,
        pinned,
        inject: effective,
        ...(sameScope(scope, scopeOf(item)) ? {} : { scope }),
      };
    } else {
      op = {
        op: 'add',
        scope: scope.scope,
        scopeKey: scope.key,
        kind,
        title: title.trim(),
        content: content.trim(),
        pinned,
        inject: effective,
      };
    }
    try {
      if (plugin) await plugin.apply(op, item);
      else {
        const [rec] = await useMemoryStore.getState().apply([op]);
        if (!session.signal.aborted) onSaved?.(rec?.after ?? null);
      }
      if (session.signal.aborted) return;
      onClose();
    } catch (e) {
      if (session.signal.aborted) return;
      setError(getErrorMessage(e));
      setSaving(false);
    }
  };

  const counter = (n: number, max: number) => (
    <span className={`tabular-nums ${n > max ? 'text-red-400' : 'text-fg-tertiary'}`}>{n}/{max}</span>
  );

  const fieldClass = 'field w-full rounded-lg px-3 py-2 text-body text-fg';

  const form = (
    <div className="flex flex-col gap-4">
      {plugin && (
        <p className="text-meta text-fg-secondary wrap-anywhere">
          保存到「<bdi>{plugin.name}</bdi>」，不会修改内置记忆。
        </p>
      )}
      <label className="flex flex-col gap-2">
        <span className="flex items-baseline justify-between text-meta text-fg-secondary">
          <span>标题</span>
          {counter(titleLen, MEMORY_TITLE_MAX)}
        </span>
        <input
          ref={titleRef}
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          placeholder="如「面板保存 500 是目录属主问题」"
          className={fieldClass}
        />
      </label>
      <label className="flex flex-col gap-2">
        <span className="flex items-baseline justify-between text-meta text-fg-secondary">
          <span>内容</span>
          {counter(contentLen, contentMax)}
        </span>
        <textarea
          value={content}
          onChange={(e) => setContent(e.target.value)}
          rows={mobile ? 5 : 4}
          placeholder="写结论，如「/opt/nginx/conf/nginx.conf，改完 nginx -t 再 reload」"
          className={`${fieldClass} resize-none leading-relaxed`}
        />
      </label>
      <div className="flex flex-col gap-2">
        <span className="text-meta text-fg-secondary">种类</span>
        {mobile ? (
          <MobileChoiceGroup
            ariaLabel="种类"
            value={kind}
            onChange={setKind}
            options={KIND_ORDER.map((k) => ({ value: k, label: KIND_LABELS[k] }))}
          />
        ) : (
          <SegmentedControl
            ariaLabel="种类"
            value={kind}
            onChange={setKind}
            options={KIND_ORDER.map((k) => ({ value: k, label: KIND_LABELS[k], title: KIND_HINTS[k] }))}
          />
        )}
        <span className="text-meta text-fg-tertiary">{KIND_HINTS[kind]}</span>
      </div>
      <div className="flex flex-col gap-2">
        <span className="text-meta text-fg-secondary">谁能用到</span>
        {mobile ? (
          <MobileSelect
            ariaLabel="谁能用到"
            value={scopeId(scope)}
            onChange={(id) => {
              const hit = scopeOptions.find((o) => scopeId(o.ref) === id);
              if (hit) setScope(hit.ref);
            }}
            className={fieldClass}
            options={scopeOptions.map((o) => ({
              value: scopeId(o.ref),
              label: o.section ? `${o.section} · ${o.label}` : o.label,
            }))}
          />
        ) : (
          <Select
            value={scopeId(scope)}
            onChange={(v) => {
              const hit = scopeOptions.find((o) => scopeId(o.ref) === v);
              if (hit) setScope(hit.ref);
            }}
            options={groupScopeOptions(scopeOptions)}
            className="w-full"
          />
        )}
      </div>
      <div className="flex flex-col gap-2">
        <span className="text-meta text-fg-secondary">带给 Agent 的内容</span>
        {mobile ? (
          // 锁死时整组置灰：`fieldset[disabled]` 让里面的按钮点不动，视觉上也要看得出来。
          <fieldset disabled={locked} className={`mt-2 ${locked ? 'opacity-60' : ''}`}>
            <MobileChoiceGroup
              ariaLabel="带给 Agent 的内容"
              value={effective}
              onChange={setInject}
              columns={1}
              options={(Object.keys(INJECT_LABELS) as MemoryInject[]).map((v) => ({
                value: v,
                label: INJECT_LABELS[v],
                desc: INJECT_HINTS[v],
              }))}
            />
          </fieldset>
        ) : (
          <SegmentedControl
            ariaLabel="带给 Agent 的内容"
            value={effective}
            onChange={setInject}
            disabled={locked}
            options={(Object.keys(INJECT_LABELS) as MemoryInject[]).map((v) => ({
              value: v,
              label: INJECT_LABELS[v],
              title: INJECT_HINTS[v],
            }))}
          />
        )}
        {locked ? (
          <span className="text-meta text-fg-tertiary">
            {`${pinned ? '置顶的' : '偏好'}记忆总是全文带给 Agent，不能设成仅标题`}
          </span>
        ) : (
          !mobile && <span className="text-meta text-fg-tertiary">{INJECT_HINTS[effective]}</span>
        )}
      </div>
      <div className="flex items-center justify-between">
        <div className="flex flex-col">
          <span className="text-body text-fg">置顶</span>
          <span className="text-meta text-fg-tertiary">置顶的总是全文带给 Agent，排在最前面</span>
        </div>
        <Toggle checked={pinned} onChange={setPinned} />
      </div>
      {(error || (invalid && (titleLen > 0 || contentLen > 0))) && (
        <p role="alert" className="text-meta text-red-400 wrap-anywhere">{error ?? invalid}</p>
      )}
    </div>
  );

  const close = () => {
    editor.current?.abort();
    if (saving && plugin) plugin.stopWriting();
    onClose();
  };
  const actions = (
    <div className="flex justify-end gap-2">
      <button
        type="button"
        onClick={close}
        className="hit-area rounded-lg px-4 py-2 text-body text-fg-secondary hover:bg-state-mid/60 transition"
      >
        {saving && plugin ? '停止写入' : '取消'}
      </button>
      <button
        type="button"
        onClick={() => void save()}
        disabled={!!invalid || saving || plugin?.writing}
        className="hit-area rounded-lg bg-indigo-600 px-4 py-2 text-body font-medium text-white hover:bg-indigo-500 transition disabled:opacity-40"
      >
        {saving ? '保存中…' : '保存'}
      </button>
    </div>
  );

  const heading = plugin
    ? item ? '编辑插件记忆' : '新增插件记忆'
    : item ? '编辑内置记忆' : '新增内置记忆';

  if (mobile) {
    return (
      <MobileSheet open={open} onClose={close} title={heading} footer={actions}>
        <div className="px-4 pb-4">{form}</div>
      </MobileSheet>
    );
  }
  return (
    <Modal open={open} onClose={close} title={heading}>
      <div className="flex flex-col gap-5 px-5 pt-4 pb-5">
        {form}
        {actions}
      </div>
    </Modal>
  );
}

function groupScopeOptions(flat: { ref: ScopeRef; label: string; section: string }[]): SelectSource {
  const out: SelectSource = [];
  const sections = new Map<string, { value: string; label: string }[]>();
  for (const o of flat) {
    const opt = { value: scopeId(o.ref), label: o.label };
    if (!o.section) {
      out.push(opt);
      continue;
    }
    const list = sections.get(o.section);
    if (list) list.push(opt);
    else sections.set(o.section, [opt]);
  }
  for (const [label, options] of sections) out.push({ label, options });
  return out;
}
