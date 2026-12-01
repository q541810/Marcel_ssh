import { describe, it, expect } from 'vitest';

/**
 * 文件行数预算——只管新文件（手法同 `designTokens.test.ts`：用 vite 的 raw glob 读源码）。
 *
 * 一个文件越长，读它的人（和 agent）越难在脑子里装下它的全部职责，改动时越容易
 * 只看到自己关心的那一半。上限取 800 行代码，与 ZCode 的 oxlint `max-lines` 同值。
 *
 * 口径：非空、且不是注释的行；测试文件不计；Rust 文件里内联的 `#[cfg(test)] mod` 不计。
 * 注释不计是因为本仓库刻意把「为什么」写进注释，不该拿它惩罚文件大小。
 *
 * 只管新文件：采用预算当天已经超限的存量文件列在 `BASELINE` 里豁免，不要求拆。
 * 棘轮只朝一个方向走——存量文件降到上限以下或被删除时，测试会要求把它的条目移除；
 * 之后再涨回去就算新违规。新文件超限时请按职责拆分，确有理由不拆的再加进 `BASELINE`
 * 并在提交说明里写明。
 */
const LIMIT = 800;

/** 采用预算时（2026-12-01）已超限的存量文件，根路径相对，与 vite glob 的键一致。 */
const BASELINE: readonly string[] = [
  '/src-tauri/src/agent/conversation/messages.rs',
  '/src-tauri/src/agent/manager.rs',
  '/src-tauri/src/agent/tool_dispatcher.rs',
  '/src-tauri/src/agent/tools/browser_cdp.rs',
  '/src-tauri/src/agent/tools/file_ops.rs',
  '/src-tauri/src/agent/tools/history.rs',
  '/src-tauri/src/agent/tools/http_get.rs',
  '/src-tauri/src/agent/tools/mod.rs',
  '/src-tauri/src/agent/tools/sftp_transfer.rs',
  '/src-tauri/src/agent/tools/subagent.rs',
  '/src-tauri/src/command_exec/manager.rs',
  '/src-tauri/src/commands/agent_conversation.rs',
  '/src-tauri/src/commands/sftp.rs',
  '/src-tauri/src/commands/sftp_sysopen.rs',
  '/src-tauri/src/config/settings.rs',
  '/src-tauri/src/lib.rs',
  '/src-tauri/src/llm/openai.rs',
  '/src-tauri/src/mcp_server/tools.rs',
  '/src-tauri/src/memory/assistant.rs',
  '/src-tauri/src/memory/store.rs',
  '/src-tauri/src/ssh/key_store.rs',
  '/src-tauri/src/ssh/manager.rs',
  '/src-tauri/src/sync/engine.rs',
  '/src-tauri/src/sync/streams/conv.rs',
  '/src-tauri/src/sync/streams/sec.rs',
  '/src-tauri/src/updater/mod.rs',
  '/src/App.tsx',
  '/src/components/connection/ConnectionList.tsx',
  '/src/components/sftp/FileManagerPanel.tsx',
  '/src/lib/tauri.ts',
  '/src/lib/types.ts',
  '/src/lib/uiTheme.ts',
  '/src/mobile/MobileAgentHost.tsx',
  '/src/mobile/MobileFilesHost.tsx',
  '/src/mobile/pageMotion.ts',
  '/src/mobile/settings/MobileModelSection.tsx',
  '/src/stores/agentStreamHandlers.ts',
  '/src/stores/conversationStore.ts',
];

const SOURCES = import.meta.glob(
  [
    '/src/**/*.ts',
    '/src/**/*.tsx',
    '/src-tauri/src/**/*.rs',
    '!**/*.test.*',
    '!**/*.spec.*',
    '!**/*.d.ts',
    '!**/test.rs',
    '!**/tests.rs',
    '!**/*_test.rs',
    '!**/*_tests.rs',
  ],
  { query: '?raw', import: 'default', eager: true },
) as Record<string, string>;

/** 解析到的文件数少到这个数就说明 glob 写坏了。 */
const MIN_FILES = 500;

/** 去掉 Rust 文件里内联的 `#[cfg(test)] mod x { … }` 块（花括号配平，跳过字符串与行注释）。 */
function stripInlineRustTests(src: string): string {
  const re = /#\[cfg\(test\)\]\s*(?:pub(?:\(crate\))?\s+)?mod\s+\w+\s*\{/g;
  let out = '';
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(src))) {
    let depth = 0;
    let i = m.index + m[0].length - 1;
    for (; i < src.length; i++) {
      const c = src[i];
      if (c === '/' && src[i + 1] === '/') {
        while (i < src.length && src[i] !== '\n') i++;
      } else if (c === '"') {
        i++;
        while (i < src.length && src[i] !== '"') i += src[i] === '\\' ? 2 : 1;
      } else if (c === '{') {
        depth++;
      } else if (c === '}') {
        depth--;
        if (depth === 0) break;
      }
    }
    out += src.slice(last, m.index);
    last = i + 1;
    re.lastIndex = i + 1;
  }
  return out + src.slice(last);
}

/**
 * 把注释换成空格（换行保留），字符串、原始字符串、字符字面量原样保留。
 * `lang` 为 `'rs'` 时认识生命周期（`'a` 不是字符字面量）与原始字符串（`r#"…"#`）。
 */
function blankComments(src: string, lang: 'ts' | 'rs'): string {
  let out = '';
  let i = 0;
  const n = src.length;
  while (i < n) {
    const c = src[i];
    if (c === '/' && src[i + 1] === '/') {
      while (i < n && src[i] !== '\n') {
        out += ' ';
        i++;
      }
    } else if (c === '/' && src[i + 1] === '*') {
      i += 2;
      out += '  ';
      while (i < n && !(src[i] === '*' && src[i + 1] === '/')) {
        out += src[i] === '\n' ? '\n' : ' ';
        i++;
      }
      if (i < n) {
        out += '  ';
        i += 2;
      }
    } else if (
      lang === 'rs' &&
      c === 'r' &&
      !/[A-Za-z0-9_$]/.test(src[i - 1] ?? '') &&
      (src[i + 1] === '"' || src[i + 1] === '#')
    ) {
      let j = i + 1;
      let hashes = 0;
      while (src[j] === '#') {
        hashes++;
        j++;
      }
      if (src[j] === '"') {
        const close = '"' + '#'.repeat(hashes);
        const end = src.indexOf(close, j + 1);
        const stop = end < 0 ? n : end + close.length;
        out += src.slice(i, stop);
        i = stop;
      } else {
        out += c;
        i++;
      }
    } else if (lang === 'rs' && c === "'" && !(src[i + 1] === '\\' || src[i + 2] === "'")) {
      out += c;
      i++;
    } else if (c === '"' || c === "'" || c === '`') {
      const quote = c;
      out += c;
      i++;
      while (i < n && src[i] !== quote) {
        if (src[i] === '\\' && i + 1 < n) {
          out += src[i] + src[i + 1];
          i += 2;
          continue;
        }
        if (src[i] === '\n' && quote !== '`') break;
        out += src[i];
        i++;
      }
      if (i < n && src[i] === quote) {
        out += quote;
        i++;
      }
    } else {
      out += c;
      i++;
    }
  }
  return out;
}

function countCodeLines(src: string, lang: 'ts' | 'rs'): number {
  const code = blankComments(lang === 'rs' ? stripInlineRustTests(src) : src, lang);
  let count = 0;
  for (const line of code.split('\n')) if (line.trim() !== '') count++;
  return count;
}

describe('文件行数预算：新文件不超过 800 行代码', () => {
  const sizes = Object.entries(SOURCES).map(([file, src]) => ({
    file,
    lines: countCodeLines(src, file.endsWith('.rs') ? 'rs' : 'ts'),
  }));
  const baseline = new Set(BASELINE);
  const linesOf = new Map(sizes.map((s) => [s.file, s.lines]));

  it('统计器没失灵：文件数足够多，基线里没有重复条目', () => {
    expect(sizes.length).toBeGreaterThanOrEqual(MIN_FILES);
    expect(new Set(BASELINE).size).toBe(BASELINE.length);
    // 两边都得统计到，不能漏掉一整棵树
    expect(sizes.filter((s) => s.file.endsWith('.rs')).length).toBeGreaterThan(100);
    expect(sizes.filter((s) => !s.file.endsWith('.rs')).length).toBeGreaterThan(100);
  });

  it('不在基线里的文件都不超过上限', () => {
    const offenders = sizes.filter((s) => !baseline.has(s.file) && s.lines > LIMIT);
    expect(
      offenders,
      `这些文件超过 ${LIMIT} 行代码，请按职责拆分；确有理由不拆的，加进本测试的 BASELINE 并在提交说明里写明：\n  ` +
        offenders.map((s) => `${s.file}  (${s.lines} 行)`).join('\n  '),
    ).toEqual([]);
  });

  it('基线条目都还有存在的必要', () => {
    const gone = BASELINE.filter((file) => !linesOf.has(file));
    expect(gone, `基线里这些文件已经不存在，请移除条目：\n  ${gone.join('\n  ')}`).toEqual([]);
    const shrunk = BASELINE.filter((file) => (linesOf.get(file) ?? 0) <= LIMIT);
    expect(
      shrunk,
      `基线里这些文件已降到 ${LIMIT} 行以下，请移除条目（之后再涨回去就算新违规）：\n  ` +
        shrunk.map((file) => `${file}  (${linesOf.get(file)} 行)`).join('\n  '),
    ).toEqual([]);
  });
});
