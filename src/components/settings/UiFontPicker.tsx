import { useEffect, useMemo, useRef, useState } from 'react';
import { ChevronDown, Check as LucideCheck } from 'lucide-react';
import { useAnimatedPresence } from '@/hooks/useAnimatedPresence';
import SweepTransition from '@/components/ui/SweepTransition';
import { primaryFontFamily } from '@/lib/fontAvailability';
import { listSystemFontFamilies } from '@/lib/systemFonts';
import { buildUiFontStack, isDefaultUiFont } from '@/lib/uiFont';

const SYSTEM_KEY = '__system';
const CUSTOM_KEY = '__custom';
const FONT_KEY_PREFIX = 'font:';

/** 每行拿自己的字体渲染这一句：中英混排 + 数字 + 标点，界面里最常见的样子。 */
const ROW_SAMPLE = '界面字体 Aa 123 · 你好，世界';

interface Props {
  /** 设置里的 uiFontFamily；空串 = 跟随系统。 */
  value: string;
  onChange: (next: string) => void;
  /**
   * mobile：卡片直接点选，不弹层、不给自定义输入（安卓装不了自定义字体，手输没有意义）；
   * desktop：弹出列表，带搜索与自定义字体栈。
   */
  variant: 'desktop' | 'mobile';
}

interface FontItem {
  key: string;
  /** 界面上显示的名字。 */
  label: string;
  /** 写进设置的值；「跟随系统」是空串。 */
  stack: string;
  hint?: string;
}

/** 当前设置值对应哪一项。 */
function selectedKey(value: string, installed: readonly string[]): string {
  if (isDefaultUiFont(value)) return SYSTEM_KEY;
  const primary = primaryFontFamily(value);
  const hit = installed.find((name) => name.toLowerCase() === primary.toLowerCase());
  return hit ? FONT_KEY_PREFIX + hit : CUSTOM_KEY;
}

function Check() {
  return <LucideCheck size={14} strokeWidth={1.5} aria-hidden />;
}

/**
 * 界面字体预览：一段真实的界面文案（标题 / 正文 / 次要说明 / 按钮），用界面自己的字号与字重
 * 层级渲染 —— 「换字体后层级还立不立得住」只看一行样本看不出来。形态与终端的预览框对齐：
 * 换字体时由 SweepTransition 自左向右扫过旧字体。
 */
function UiFontPreview({ stack }: { stack: string }) {
  return (
    <SweepTransition
      value={stack}
      ariaLabel="界面字体预览"
      className="rounded-xl border border-edge-subtle bg-surface px-4 py-3"
      render={(s) => (
        <div className="flex flex-col gap-1.5" style={{ fontFamily: buildUiFontStack(s) }}>
          <div className="text-title font-semibold text-fg">连接到生产服务器</div>
          <div className="text-read text-fg">Agent 正在执行 3 条命令 · 用时 12s</div>
          <div className="text-meta text-fg-secondary">上次同步 2026-12-07 21:00 · 0O1lI</div>
          <div className="mt-1 flex items-center gap-2">
            <span className="rounded-lg bg-fill-soft px-2 py-1 text-body font-medium text-fg">
              允许
            </span>
            <span className="text-body font-medium text-indigo-400">查看详情</span>
          </div>
        </div>
      )}
    />
  );
}

/** 一行字体：上面是名字，下面是用该字体渲染的样本。 */
function FontRow({
  item,
  selected,
  active,
  onPick,
  onHover,
  roomy,
}: {
  item: FontItem;
  selected: boolean;
  active: boolean;
  onPick: () => void;
  onHover?: () => void;
  roomy?: boolean;
}) {
  return (
    <div
      data-opt
      role="option"
      aria-selected={selected}
      onPointerDown={(e) => {
        e.preventDefault();
        onPick();
      }}
      onPointerEnter={onHover}
      className={`flex cursor-pointer items-center gap-3 rounded-lg px-3 transition-colors duration-100 ${
        roomy ? 'py-3' : 'py-2'
      } ${active ? 'bg-state-mid' : ''} ${selected ? 'text-indigo-400' : 'text-fg'}`}
    >
      <div className="min-w-0 flex-1">
        <div
          className={`flex items-center gap-2 text-caption leading-tight ${
            selected ? 'text-indigo-400' : 'text-fg-tertiary'
          }`}
        >
          <span className="truncate">{item.label}</span>
          {item.hint && (
            <span className="flex-shrink-0 rounded bg-state-soft px-1 py-px text-caption text-fg-secondary">
              {item.hint}
            </span>
          )}
        </div>
        <div
          className="mt-1 truncate text-read leading-snug"
          style={{ fontFamily: buildUiFontStack(item.stack) }}
        >
          {ROW_SAMPLE}
        </div>
      </div>
      <span className={`w-4 flex-shrink-0 ${selected ? 'text-indigo-400' : 'text-transparent'}`}>
        <Check />
      </span>
    </div>
  );
}

/**
 * 界面字体选择器（桌面设置页与手机外观页共用）。
 *
 * - 列表是**本机已安装的全部字体**（后端 `list_system_font_families` 枚举），不是候选表：
 *   界面字体是比例字体，没有「必须等宽」的约束，装了就能选。
 * - 预览框显示**已选**字体在界面层级下的样子（与终端选择器同一形态）；列表里每一行再用
 *   自己的字体渲染一句样本，划过去就能比。
 */
export function UiFontPicker({ value, onChange, variant }: Props) {
  const desktop = variant === 'desktop';

  // null = 还在读；[] = 读到了但一个都没有（Android 上恒为空）。
  const [families, setFamilies] = useState<string[] | null>(null);
  useEffect(() => {
    let alive = true;
    void listSystemFontFamilies().then((names) => {
      if (alive) setFamilies(names);
    });
    return () => {
      alive = false;
    };
  }, []);

  // 包进 useMemo：否则每次渲染都是新数组，items 的 useMemo 依赖等于一直在变。
  const installed = useMemo(() => families ?? [], [families]);
  const key = selectedKey(value, installed);
  const [open, setOpen] = useState(false);
  const presence = useAnimatedPresence(open);
  const [query, setQuery] = useState('');
  const [activeKey, setActiveKey] = useState<string | null>(null);
  const [customOpen, setCustomOpen] = useState(false);
  const [draft, setDraft] = useState(value);

  const containerRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  /** 只有键盘导航 / 刚打开才滚动到高亮项；鼠标悬停改高亮不该滚动列表。 */
  const scrollToActive = useRef(false);

  useEffect(() => setDraft(value), [value]);

  const items = useMemo<FontItem[]>(() => {
    const list: FontItem[] = [
      { key: SYSTEM_KEY, label: '跟随系统', stack: '', hint: '默认' },
    ];
    for (const name of installed) {
      list.push({ key: FONT_KEY_PREFIX + name, label: name, stack: name });
    }
    return list;
  }, [installed]);

  const visible = useMemo(() => {
    const q = query.trim().toLowerCase();
    return q ? items.filter((i) => i.label.toLowerCase().includes(q)) : items;
  }, [items, query]);

  useEffect(() => {
    if (!open) return;
    setQuery('');
    setActiveKey(key);
    scrollToActive.current = true;
    // 只在「打开」那一刻定位高亮；之后 key 变化（选中）会随即关闭
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // 面板由 useAnimatedPresence 在打开后的下一次渲染才挂载，搜索框要等它出现再聚焦
  useEffect(() => {
    if (open && presence.mounted) searchRef.current?.focus({ preventScroll: true });
  }, [open, presence.mounted]);

  useEffect(() => {
    if (!open || !scrollToActive.current || !activeKey || !listRef.current) return;
    const idx = visible.findIndex((i) => i.key === activeKey);
    const el = listRef.current.querySelectorAll('[data-opt]')[idx] as HTMLElement | undefined;
    el?.scrollIntoView({ block: 'nearest' });
    scrollToActive.current = false;
  }, [open, activeKey, visible]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      if (!containerRef.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener('pointerdown', onPointerDown);
    return () => document.removeEventListener('pointerdown', onPointerDown);
  }, [open]);

  const pick = (item: FontItem) => {
    setCustomOpen(false);
    setOpen(false);
    // 自定义栈不在这条路径里提交（走下面的输入框）
    if (item.key !== CUSTOM_KEY) onChange(item.stack);
  };

  const onListKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      setOpen(false);
      return;
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const cur = visible.findIndex((i) => i.key === activeKey);
      const next = Math.max(
        0,
        Math.min(visible.length - 1, cur + (e.key === 'ArrowDown' ? 1 : -1)),
      );
      if (visible[next]) {
        scrollToActive.current = true;
        setActiveKey(visible[next].key);
      }
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const item = visible.find((i) => i.key === activeKey) ?? visible[0];
      if (item) pick(item);
    }
  };

  const commitDraft = () => {
    const next = draft.trim();
    if (!next) {
      setDraft(value);
      return;
    }
    if (next !== value) onChange(next);
  };

  const showCustom = desktop && (customOpen || key === CUSTOM_KEY);
  const current = items.find((i) => i.key === key);

  const hint = showCustom ? (
    <p className="text-meta leading-relaxed text-fg-tertiary">
      多个字体用逗号隔开，靠前的优先；回车或点别处生效。找不到的字体名会回退到系统默认栈
    </p>
  ) : (
    <p className="text-meta leading-relaxed text-fg-tertiary">
      {families === null
        ? '正在读取本机字体…'
        : installed.length === 0
          ? '这台设备读不到已安装的字体，只能跟随系统'
          : `本机共 ${installed.length} 款字体；装完新字体重启应用后出现在这里`}
    </p>
  );

  // ---- 手机：卡片直接点选 ----
  if (!desktop) {
    return (
      <div className="mt-2 flex flex-col gap-3">
        <UiFontPreview stack={value} />
        <div
          role="listbox"
          className="flex flex-col gap-1 rounded-xl border border-edge-subtle bg-surface-sunken p-1"
        >
          {items.map((item) => (
            <FontRow
              key={item.key}
              item={item}
              selected={item.key === key}
              active={false}
              onPick={() => pick(item)}
              roomy
            />
          ))}
        </div>
        {hint}
      </div>
    );
  }

  // ---- 桌面：预览框 + 触发按钮 + 弹出列表 ----
  return (
    <div className="flex w-full max-w-md flex-col gap-3">
      <UiFontPreview stack={value} />
      <div ref={containerRef} className="relative">
        <button
          type="button"
          aria-haspopup="listbox"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
          className={`flex w-full items-center gap-2 rounded-xl border bg-surface-raised px-4 py-2 text-left transition-[border-color,transform] duration-100 focus:outline-none ${
            open
              ? 'border-indigo-500'
              : 'border-edge hover:border-edge-strong focus-visible:border-indigo-500'
          }`}
        >
          <span
            className="flex-1 truncate text-read text-fg"
            style={{ fontFamily: buildUiFontStack(value) }}
          >
            {current?.label ?? (primaryFontFamily(value) || '跟随系统')}
          </span>
          {key === CUSTOM_KEY && (
            <span className="flex-shrink-0 rounded bg-state-soft px-2 py-px text-caption text-fg-secondary">
              自定义
            </span>
          )}
          <ChevronDown
            size={16}
            strokeWidth={1.5}
            className={`flex-shrink-0 text-fg-tertiary transition-transform duration-200 ${
              open ? 'rotate-180' : ''
            }`}
            aria-hidden
          />
        </button>

        {presence.mounted && (
          <div
            onKeyDown={onListKeyDown}
            onAnimationEnd={presence.onAnimationEnd}
            className={`absolute left-0 right-0 top-full z-50 mt-2 overflow-hidden rounded-xl border border-edge bg-surface-raised shadow-raised ${
              presence.phase === 'exit'
                ? 'dropdown-exit pointer-events-none'
                : 'dropdown-enter'
            }`}
          >
            <div className="border-b border-edge-subtle p-2">
              <input
                ref={searchRef}
                type="text"
                value={query}
                onChange={(e) => {
                  setQuery(e.target.value);
                  const first = items.find((i) =>
                    i.label.toLowerCase().includes(e.target.value.trim().toLowerCase()),
                  );
                  setActiveKey(first?.key ?? null);
                }}
                placeholder="搜索字体"
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                className="w-full rounded-lg bg-surface/60 px-3 py-2 text-body text-fg placeholder:text-fg-tertiary focus-ring"
              />
            </div>
            <div ref={listRef} role="listbox" className="max-h-80 overflow-auto p-1 !animate-none">
              {visible.map((item) => (
                <FontRow
                  key={item.key}
                  item={item}
                  selected={item.key === key}
                  active={item.key === activeKey}
                  onPick={() => pick(item)}
                  onHover={() => {
                    scrollToActive.current = false;
                    setActiveKey(item.key);
                  }}
                />
              ))}
              {visible.length === 0 && (
                <div className="px-3 py-4 text-center text-meta text-fg-tertiary">
                  {families === null
                    ? '正在读取本机字体…'
                    : '没有匹配的字体，可在下方选「自定义字体栈」手输'}
                </div>
              )}
            </div>
            <div className="border-t border-edge-subtle p-1">
              <div
                role="option"
                aria-selected={key === CUSTOM_KEY}
                onPointerDown={(e) => {
                  e.preventDefault();
                  setOpen(false);
                  setCustomOpen(true);
                }}
                className="cursor-pointer rounded-lg px-3 py-2 text-body text-fg-secondary transition-colors duration-100 hover:bg-state-mid"
              >
                自定义字体栈…
              </div>
            </div>
          </div>
        )}
      </div>

      {showCustom && (
        <input
          type="text"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onBlur={commitDraft}
          onKeyDown={(e) => {
            if (e.key === 'Enter') e.currentTarget.blur();
            if (e.key === 'Escape') {
              setDraft(value);
              e.currentTarget.blur();
            }
          }}
          placeholder='例如 "MiSans", "HarmonyOS Sans SC"'
          autoFocus={customOpen && key !== CUSTOM_KEY}
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          aria-label="自定义界面字体栈"
          className="w-full rounded-xl field px-4 py-2 font-mono text-body text-fg"
        />
      )}

      {hint}
    </div>
  );
}
