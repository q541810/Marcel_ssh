import { describe, it, expect } from 'vitest';

/**
 * Tauri 命令名三方对账（只读源码做文本比对，手法同 `jobStatus.test.ts`：本仓库
 * 没装 @types/node，测试里不引 node API，用 vite 的 raw glob 读文件）。
 *
 *   Rust 侧 `#[tauri::command]` 标注的函数名
 *   ↔ `lib.rs` 里 `plugin_guarded_handler![…]`（包着 `generate_handler!`）登记的路径末段
 *   ↔ 前端各处 `invoke('名字', …)` 的字面量
 *
 * 三处都是手写字符串，编译器一个都不管：写错一个名字要等运行时才发现。
 * 这里钉四件事，每条失败信息都直接指向该改哪里：
 *   1. 每个 `#[tauri::command]` 后面都解析得出函数名（解析器失灵时宁可判红，不许静默漏数）
 *   2. 前端调用的名字，Rust 都定义了
 *   3. Rust 定义的命令与登记的命令完全一致（两个方向）
 *   4. 定义了却没有任何调用方的命令，必须有人认领：要么在插件命令注册表里，要么在下面的
 *      `KNOWN_UNUSED` 里写明原因
 */
const RUST = import.meta.glob('/src-tauri/src/**/*.rs', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;

const FRONTEND = import.meta.glob(
  ['/src/**/*.ts', '/src/**/*.tsx', '!**/*.test.*', '!**/*.d.ts'],
  { query: '?raw', import: 'default', eager: true },
) as Record<string, string>;

/** 解析结果少到这个数就说明是解析器坏了，而不是仓库真的变小了。 */
const MIN_NAMES = 150;

interface Site {
  name: string;
  file: string;
  line: number;
}

function lineOf(src: string, offset: number): number {
  return src.slice(0, offset).split('\n').length;
}

// ── Rust：`#[tauri::command]` 标注的函数 ──────────────────────────────────────

/**
 * `#[tauri::command]` 与 `fn` 之间可以任意穿插属性（`#[cfg(mobile)]`）、文档注释
 * （`///`）、普通注释——`agent_reject_operation` 就是文档注释夹在中间的写法，
 * 单条正则漏过它一次，所以这里逐步跳过。
 */
function rustCommandAttributes(src: string): { offset: number; name: string | null }[] {
  const found: { offset: number; name: string | null }[] = [];
  const attr = /#\[tauri::command(?:\([^)\n]*\))?\]/g;
  let m: RegExpExecArray | null;
  while ((m = attr.exec(src))) {
    let i = m.index + m[0].length;
    for (;;) {
      const skip = src.slice(i).match(/^(?:\s+|#\[[^\]\n]*\]|\/\/[^\n]*|\/\*[\s\S]*?\*\/)/);
      if (!skip) break;
      i += skip[0].length;
    }
    const fn = src.slice(i).match(/^(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?fn\s+([a-z_][a-z0-9_]*)/);
    found.push({ offset: m.index, name: fn ? fn[1] : null });
  }
  return found;
}

function collectRustSide() {
  const defined = new Map<string, Site[]>();
  const unparsed: string[] = [];
  let attributes = 0;
  for (const [file, src] of Object.entries(RUST)) {
    for (const { offset, name } of rustCommandAttributes(src)) {
      attributes++;
      if (name === null) {
        unparsed.push(`${file}:${lineOf(src, offset)}`);
        continue;
      }
      // `#[cfg(mobile)]` / `#[cfg(desktop)]` 成对同名：名字只有一个，站点都留着方便定位
      defined.set(name, [...(defined.get(name) ?? []), { name, file, line: lineOf(src, offset) }]);
    }
  }
  return { defined, unparsed, attributes };
}

// ── Rust：`plugin_guarded_handler![…]` 登记表 ─────────────────────────────────

function registeredCommandNames(libRs: string): Set<string> {
  const start = libRs.indexOf('plugin_guarded_handler![');
  if (start < 0) throw new Error('lib.rs 里找不到 plugin_guarded_handler![ … ]');
  const end = libRs.indexOf('])', start);
  const names = new Set<string>();
  for (const m of libRs.slice(start, end).matchAll(/\bcommands(?:::[a-z_][a-z0-9_]*)*::([a-z_][a-z0-9_]*)/g)) {
    names.add(m[1]);
  }
  return names;
}

// ── 前端：`invoke<…>('名字'` ──────────────────────────────────────────────────

function skipString(src: string, quoteAt: number): number {
  const quote = src[quoteAt];
  let i = quoteAt + 1;
  while (i < src.length && src[i] !== quote) i += src[i] === '\\' ? 2 : 1;
  return i + 1;
}

function skipWhitespace(src: string, i: number): number {
  while (i < src.length && /\s/.test(src[i])) i++;
  return i;
}

/** 跳过平衡的 `<…>`。泛型里可能有对象类型、函数类型，什么括号都可能有；`=>` 里的 `>` 不算。 */
function skipGeneric(src: string, i: number): number {
  let depth = 0;
  for (let j = i; j < src.length; j++) {
    if (src[j] === '<') depth++;
    else if (src[j] === '>' && src[j - 1] !== '=') {
      depth--;
      if (depth === 0) return j + 1;
    }
  }
  return i;
}

/** 按字符走一遍：跳过注释与字符串内容，只在代码位置上找 `invoke`。 */
function invokedCommandNames(src: string): { name: string; offset: number }[] {
  const found: { name: string; offset: number }[] = [];
  let i = 0;
  while (i < src.length) {
    const c = src[i];
    if (c === '/' && src[i + 1] === '/') {
      const e = src.indexOf('\n', i);
      if (e < 0) break;
      i = e + 1;
    } else if (c === '/' && src[i + 1] === '*') {
      const e = src.indexOf('*/', i + 2);
      if (e < 0) break;
      i = e + 2;
    } else if (c === "'" || c === '"' || c === '`') {
      i = skipString(src, i);
    } else if (/[A-Za-z_$]/.test(c)) {
      let j = i + 1;
      while (j < src.length && /[A-Za-z0-9_$]/.test(src[j])) j++;
      if (src.slice(i, j) === 'invoke') {
        let k = skipWhitespace(src, j);
        if (src[k] === '<') k = skipGeneric(src, k);
        k = skipWhitespace(src, k);
        if (src[k] === '(') {
          k = skipWhitespace(src, k + 1);
          if (src[k] === "'" || src[k] === '"') {
            const literal = src.slice(k + 1, skipString(src, k) - 1);
            if (/^[a-z_][a-z0-9_]*$/.test(literal)) found.push({ name: literal, offset: k });
          }
        }
      }
      i = j;
    } else {
      i++;
    }
  }
  return found;
}

// ── 插件命令注册表：插件经 `invoke(req.cmd)` 动态调用，前端不会出现字面量调用 ────

function pluginBridgeCommandNames(): Set<string> {
  const src = FRONTEND['/src/plugins/ipc/commandRegistry.ts'] ?? '';
  const names = new Set<string>();
  for (const table of src.matchAll(/Record<string, string> = \{([\s\S]*?)\n\};/g)) {
    for (const m of table[1].matchAll(/:\s*'([a-z_][a-z0-9_]*)'/g)) names.add(m[1]);
  }
  return names;
}

/**
 * 定义了、登记了、却没有任何调用方的命令，在这里写明为什么还留着。
 * 删掉命令时要把对应条目一起删（测试会反过来查这张表有没有过期条目）。
 */
const KNOWN_UNUSED: Record<string, string> = {
  mcp_call_tool:
    '2026-12-01 核对：TS、插件命令注册表、测试、文档里都没有调用方。候选删除，待确认。',
  ssh_exec_long:
    '2026-12-01 核对：前端、插件注册表、测试都没有调用方——长任务都走 sftp_compress_archive / 作业 API，' +
    '只剩 ssh_exec_long_cancel 还在用。旧事件协议的残留，候选删除，待确认。',
};

const fmt = (sites: Site[]) => sites.map((s) => `${s.name}  (${s.file}:${s.line})`).join('\n  ');

describe('Tauri 命令名三方对账：Rust 定义 ↔ generate_handler 登记 ↔ 前端 invoke', () => {
  const rust = collectRustSide();
  const libRs = RUST['/src-tauri/src/lib.rs'] ?? '';
  const registered = registeredCommandNames(libRs);
  const invoked = new Map<string, Site[]>();
  for (const [file, src] of Object.entries(FRONTEND)) {
    for (const { name, offset } of invokedCommandNames(src)) {
      invoked.set(name, [...(invoked.get(name) ?? []), { name, file, line: lineOf(src, offset) }]);
    }
  }
  const bridge = pluginBridgeCommandNames();
  const difference = (a: Set<string> | Map<string, Site[]>, b: Set<string> | Map<string, Site[]>) =>
    [...a.keys()].filter((k) => !b.has(k)).sort();
  const asSet = (m: Map<string, Site[]>) => new Set(m.keys());

  it('解析器没失灵：每个 #[tauri::command] 都解析出了函数名，数量也在合理范围', () => {
    expect(rust.unparsed, `这些 #[tauri::command] 后面没解析出函数名：\n  ${rust.unparsed.join('\n  ')}`).toEqual([]);
    expect(rust.attributes).toBeGreaterThanOrEqual(MIN_NAMES);
    expect(rust.defined.size).toBeGreaterThanOrEqual(MIN_NAMES);
    expect(registered.size).toBeGreaterThanOrEqual(MIN_NAMES);
    expect(invoked.size).toBeGreaterThanOrEqual(MIN_NAMES);
    expect(bridge.size).toBeGreaterThan(0);
  });

  it('前端调用的每个命令，Rust 都定义了', () => {
    const unknown = difference(invoked, rust.defined);
    expect(
      unknown,
      `前端 invoke 了 Rust 里不存在的命令（名字写错，或后端删了前端没跟上）：\n  ${fmt(
        unknown.flatMap((n) => invoked.get(n) ?? []),
      )}`,
    ).toEqual([]);
  });

  it('Rust 定义的命令与 generate_handler 登记的完全一致', () => {
    const definedNotRegistered = difference(rust.defined, registered);
    expect(
      definedNotRegistered,
      `定义了但没登记进 lib.rs 的 plugin_guarded_handler![…]（运行时 invoke 会报 command not found）：\n  ${fmt(
        definedNotRegistered.flatMap((n) => rust.defined.get(n) ?? []),
      )}`,
    ).toEqual([]);
    const registeredNotDefined = difference(registered, rust.defined);
    expect(
      registeredNotDefined,
      `登记了但 Rust 里没有对应函数：\n  ${registeredNotDefined.join('\n  ')}`,
    ).toEqual([]);
  });

  it('每个命令都有调用方，或者有人认领', () => {
    const called = new Set([...asSet(invoked), ...bridge]);
    const orphans = difference(rust.defined, called).filter((n) => !(n in KNOWN_UNUSED));
    expect(
      orphans,
      `这些命令定义了却没有任何调用方（前端没 invoke、插件注册表里也没有）：\n  ${fmt(
        orphans.flatMap((n) => rust.defined.get(n) ?? []),
      )}\n  要么接上调用方，要么登记进本文件的 KNOWN_UNUSED 并写明原因`,
    ).toEqual([]);
    const stale = Object.keys(KNOWN_UNUSED).filter((n) => called.has(n) || !rust.defined.has(n));
    expect(
      stale,
      'KNOWN_UNUSED 里这些条目过期了（命令已有调用方，或已被删除），请一并移除：\n  ' + stale.join(', '),
    ).toEqual([]);
  });
});
