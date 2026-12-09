/**
 * 界面字体的唯一来源：默认栈读取、选中字体的栈构造、应用到 `<html>`、启动早期应用。
 *
 * 写法与 `uiTheme.ts` 同构：写 `<html>` 的 CSS 变量 + 写 localStorage 缓存，启动第一帧由
 * `main.tsx` 的 `initUiFontEarly` 兜底（否则每次启动都先闪一下默认字体再跳成用户选的）。
 * 运行时挂载点是 `hooks/useUiFont.ts`（订阅设置，preview 优先）。
 *
 * 覆盖方式是「前置 + 保留原栈」而不是替换：用户选的字体排在最前，缺字（生僻字、emoji）
 * 仍由 `globals.css` 的默认栈兜住 —— 所以选错字体名也只是回退，不会变成豆腐块。
 *
 * 界面字体只作用于 `body`（`globals.css` 里 `font-family: var(--font-sans)`）；终端与代码
 * 编辑器各有自己的字体栈，不受这里影响。
 */
import { parseFontFamilies } from '@/lib/terminalFont';

const CACHE_KEY = 'marcel.uiFontFamily.cache';

let cachedDefaultStack: string | null = null;

/** 去掉引号并小写，用于比较两个字体族是不是同一个（CSS 字体名大小写不敏感）。 */
function normalizeFamily(token: string): string {
  return token.replace(/^["']|["']$/g, '').trim().toLowerCase();
}

/**
 * 默认界面字体栈：读 `globals.css` 的 `--font-sans`。
 *
 * 不在这里抄第二份：设计令牌里的「界面字体」只在 globals.css 定义一次，抄一份必然漂移
 * （改了 CSS 忘了改这里，用户选字体后的回退栈就旧了）。
 */
export function readDefaultUiFontStack(): string {
  if (cachedDefaultStack) return cachedDefaultStack;
  if (typeof document === 'undefined') return '';
  const root = document.documentElement;
  // 我们自己的覆盖写在 inline style 上；不摘掉就会把「上次选的字体」当成默认栈读回来。
  const override = root.style.getPropertyValue('--font-sans');
  if (override) root.style.removeProperty('--font-sans');
  const raw = getComputedStyle(root).getPropertyValue('--font-sans').trim();
  if (override) root.style.setProperty('--font-sans', override);
  // 样式表还没加载完时会读到空串：不缓存，等下次再读。
  if (raw) cachedDefaultStack = raw;
  return raw;
}

/**
 * 把设置值（单个字体名，或用户自己写的完整 CSS 栈）拼成最终栈：用户栈在前，默认栈兜底在后。
 * 空值返回默认栈原样（调用方据此决定是「删掉覆盖」还是「写回默认」）。
 */
export function buildUiFontStack(value: string | null | undefined): string {
  const fallback = readDefaultUiFontStack();
  const picked = parseFontFamilies(value ?? '');
  if (picked.length === 0) return fallback;

  const merged = [...picked];
  const seen = new Set(merged.map(normalizeFamily));
  for (const token of parseFontFamilies(fallback)) {
    const key = normalizeFamily(token);
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(token);
  }
  return merged.join(', ');
}

/** 设置值是否等于「跟随系统」（空串）。 */
export function isDefaultUiFont(value: string | null | undefined): boolean {
  return parseFontFamilies(value ?? '').length === 0;
}

/** 只写 DOM：应用器的落点，缓存由调用方负责。 */
function writeUiFontToDom(value: string | null | undefined): void {
  const root = document.documentElement;
  const clean = (value ?? '').trim();
  if (!clean) {
    root.style.removeProperty('--font-sans');
    return;
  }
  root.style.setProperty('--font-sans', buildUiFontStack(clean));
}

/**
 * 应用界面字体：空值 = 删掉覆盖（回到 globals.css 的默认栈），非空 = 写 `--font-sans`。
 * 同时刷新 localStorage 缓存，供下次启动的 `initUiFontEarly` 用。
 */
export function applyUiFontFamily(value: string | null | undefined): void {
  if (typeof document === 'undefined') return;
  try {
    localStorage.setItem(CACHE_KEY, (value ?? '').trim());
  } catch {
    // 存储不可用（隐私 WebView）时跳过缓存，设置加载后会再应用一次。
  }
  writeUiFontToDom(value);
}

/**
 * 启动早期同步应用（在 React 挂载前跑，避免用户选的字体被默认栈闪一帧）。
 * 只信缓存里的值；设置加载后 `useUiFont` 会以真实设置覆盖。
 */
export function initUiFontEarly(): void {
  if (typeof document === 'undefined' || typeof localStorage === 'undefined') return;
  try {
    const cached = localStorage.getItem(CACHE_KEY);
    if (!cached) return;
    applyUiFontFamily(cached);
  } catch {
    // 缓存损坏就忽略，等设置加载。
  }
}

/** 清掉默认栈缓存（单测用：换掉 `<html>` 上的 `--font-sans` 后需要重新读）。 */
export function resetDefaultUiFontStackCache(): void {
  cachedDefaultStack = null;
}
