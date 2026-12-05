import { describe, it, expect } from 'vitest';

/**
 * 过期措辞表：这些说法曾经是对的，后来代码改了、话没改，留着会把人（和 agent）往沟里带。
 * 出现在「描述当前事实」的文档里就判红，并给出现在的正确说法。
 *
 * 覆盖范围：各目录的 AGENTS.md、docs/ 下的用户文档、README。
 * 注意 AGENTS.md 被 .gitignore 排除、只在本机存在，所以这一半只在本地跑 `pnpm test` 时生效，
 * CI 里只能盯 docs/ 与 README。
 *
 * 发现文档过时时：先把原文改对，再来这里登记一条，防止旧说法被从记忆或别处抄回来。
 */
const DOCS = import.meta.glob(
  [
    '/AGENTS.md',
    '/src/**/AGENTS.md',
    '/src-tauri/src/**/AGENTS.md',
    '/evals/**/AGENTS.md',
    '/docs/**/*.md',
    '/README.md',
    '!**/node_modules/**',
  ],
  { query: '?raw', import: 'default', eager: true },
) as Record<string, string>;

const STALE_PHRASES: { pattern: RegExp; current: string }[] = [
  {
    // 2026-12-01：MobileSheet / MobileFullscreenPage / MobileStackPage 三个原语早已自带登记，
    // 这句旧规矩实际诱导出了同一层登记两次（MobileMultiHostPicker）。
    pattern: /新增浮层[^。\n]{0,40}同步注册[^。\n]{0,16}back handler/,
    current:
      '浮层建在 MobileSheet / MobileFullscreenPage / MobileStackPage 上会自动登记返回键，不要再手动登记；只有手搓浮层才要自己 registerBackHandler。',
  },
  {
    // 2026-12-05：正文上限跟着注入方式走，不再是一刀切的 600 字。
    pattern: /正文最多 600 字/,
    current: '正文上限看档位：全文带入（inject=full）最多 600 字，仅标题（inject=title）最多 2000 字。',
  },
];

describe('文档不过时：已知过期措辞不得再出现在描述当前事实的文档里', () => {
  it('至少读到了 docs 与 README（glob 没坏）', () => {
    const tracked = Object.keys(DOCS).filter((f) => f.startsWith('/docs/') || f === '/README.md');
    expect(tracked.length, 'glob 没读到 docs/ 与 README.md').toBeGreaterThan(0);
  });

  it('过期措辞表里的说法都没有再出现', () => {
    const hits: string[] = [];
    for (const [file, content] of Object.entries(DOCS)) {
      for (const { pattern, current } of STALE_PHRASES) {
        const m = pattern.exec(content);
        if (!m) continue;
        const line = content.slice(0, m.index).split('\n').length;
        hits.push(`${file}:${line}  「${m[0]}」\n      现在的说法：${current}`);
      }
    }
    expect(hits, `文档里出现过期说法，请改成现在的说法：\n  ${hits.join('\n  ')}`).toEqual([]);
  });
});
