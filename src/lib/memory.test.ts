import { describe, it, expect } from 'vitest';
import {
  MEMORY_CONTENT_MAX,
  MEMORY_TITLE_MAX,
  MEMORY_TITLE_ONLY_CONTENT_MAX,
  buildScopeDirectory,
  contentMaxFor,
  effectiveInject,
  filterMatches,
  injectLocked,
  placeReflectionNotes,
  summarizeOps,
  type MemoryInject,
  type MemoryItem,
  type MemoryOpRecord,
  type ScopeSummary,
} from './memory';
import type { SavedConnection } from './types';

const conn = (id: string, name: string, group?: string): SavedConnection =>
  ({ id, name, host: `${name}.example`, port: 22, username: 'root', authMethod: 'password', group }) as SavedConnection;

const item = (over: Partial<MemoryItem> = {}): MemoryItem => ({
  id: 'm', scope: 'user', scopeKey: '', kind: 'fact', title: 't', content: '',
  pinned: false, inject: 'full', source: 'user', sourceConversationId: null, sourceMessageId: null,
  createdAt: '', updatedAt: '', version: 1, isNew: false,
  ...over,
});

describe('buildScopeDirectory', () => {
  const connections = [conn('a', 'web-01', 'prod'), conn('b', 'db-01', 'prod'), conn('c', 'lab')];

  it('lists every group and connection, even without memories', () => {
    const dir = buildScopeDirectory([], connections);
    expect(dir.groups.map((g) => g.ref.key)).toEqual(['prod']);
    expect(dir.hosts.map((h) => h.ref.key)).toEqual(['a', 'b', 'c']);
    expect(dir.total).toBe(0);
    expect(dir.orphanHosts).toEqual([]);
  });

  it('fills counts and totals from summaries', () => {
    const summaries: ScopeSummary[] = [
      { scope: 'user', key: '', count: 2, newCount: 1 },
      { scope: 'host', key: 'a', count: 3, newCount: 0 },
    ];
    const dir = buildScopeDirectory(summaries, connections);
    expect(dir.global.count).toBe(2);
    expect(dir.hosts[0].count).toBe(3);
    expect(dir.total).toBe(5);
    expect(dir.totalNew).toBe(1);
  });

  it('collects memories of deleted connections and vanished groups as orphans', () => {
    const summaries: ScopeSummary[] = [
      { scope: 'host', key: 'gone', count: 1, newCount: 0 },
      { scope: 'group', key: 'old', count: 2, newCount: 0 },
      { scope: 'host', key: 'gone-empty', count: 0, newCount: 0 },
    ];
    const dir = buildScopeDirectory(summaries, connections);
    expect(dir.orphanHosts.map((e) => e.ref.key)).toEqual(['gone']);
    expect(dir.orphanGroups.map((e) => e.ref.key)).toEqual(['old']);
  });
});

describe('memory source filter', () => {
  it('shows external MCP writes in every scope without mixing in built-in agent writes', () => {
    const external = item({ id: 'mcp', kind: 'lesson', source: 'mcp', isNew: true });
    const dir = buildScopeDirectory([], []);
    expect(filterMatches(external, { kind: 'mcp' }, dir)).toBe(true);
    expect(filterMatches(item({ source: 'agent' }), { kind: 'mcp' }, dir)).toBe(false);
    expect(filterMatches(external, { kind: 'all' }, dir)).toBe(true);
  });
});

describe('注入方式（全文 / 仅标题）', () => {
  const cases: [Partial<MemoryItem>, boolean, MemoryInject][] = [
    [{ kind: 'fact', inject: 'title' }, false, 'title'],
    [{ kind: 'lesson', inject: 'title' }, false, 'title'],
    // 置顶的和偏好（规矩）锁死为全文：开关置灰，实际生效的也是全文。
    [{ kind: 'fact', inject: 'title', pinned: true }, true, 'full'],
    [{ kind: 'preference', inject: 'title' }, true, 'full'],
    [{ kind: 'preference', inject: 'title', pinned: true }, true, 'full'],
    [{ kind: 'fact', inject: 'full', pinned: true }, true, 'full'],
  ];
  it.each(cases)('%j → 锁死=%s，生效=%s', (patch, locked, effective) => {
    expect(injectLocked(item(patch))).toBe(locked);
    expect(effectiveInject(item(patch))).toBe(effective);
  });

  it('正文上限跟着档位走', () => {
    expect(contentMaxFor('full')).toBe(MEMORY_CONTENT_MAX);
    expect(contentMaxFor('title')).toBe(MEMORY_TITLE_ONLY_CONTENT_MAX);
    expect(MEMORY_CONTENT_MAX).toBeLessThan(MEMORY_TITLE_ONLY_CONTENT_MAX);
  });
});

/**
 * 与后端 `src-tauri/src/memory/model.rs` 的契约（手法同 `turnState.test.ts`：读 Rust 原文做
 * 文本比对）。前端的三个上限、两个取值、锁死规则都是手写镜像，后端一改这边必须红。
 */
const RUST = import.meta.glob(['/src-tauri/src/memory/model.rs'], {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;

describe('注入方式与后端 memory/model.rs 的对齐', () => {
  const source = RUST['/src-tauri/src/memory/model.rs'] ?? '';
  const constValue = (name: string): number => {
    const m = source.match(new RegExp(`pub const ${name}: usize = ([0-9_]+);`));
    return m ? Number(m[1].replaceAll('_', '')) : Number.NaN;
  };

  it('后端源码能被读到（glob 路径写错时整组测试会变成空转）', () => {
    expect(source.length).toBeGreaterThan(0);
  });

  it('三个上限逐一对应', () => {
    expect(constValue('TITLE_MAX_CHARS')).toBe(MEMORY_TITLE_MAX);
    expect(constValue('CONTENT_MAX_CHARS')).toBe(MEMORY_CONTENT_MAX);
    expect(constValue('TITLE_ONLY_CONTENT_MAX_CHARS')).toBe(MEMORY_TITLE_ONLY_CONTENT_MAX);
  });

  it('Inject 序列化成 full / title，与前端取值一致', () => {
    const start = source.indexOf('pub enum Inject {');
    expect(start, '找不到 `pub enum Inject`').toBeGreaterThan(-1);
    const body = source.slice(start, source.indexOf('\n}', start));
    const variants = [...body.matchAll(/^\s{4}([A-Z][A-Za-z0-9]*),?\s*$/gm)].map((m) => m[1].toLowerCase());
    expect(variants).toEqual(['full', 'title']);
    expect(source.slice(Math.max(0, start - 200), start)).toContain('serde(rename_all = "lowercase")');
    // 默认（老数据、没写 inject 的调用方）是全文。
    expect(body).toMatch(/#\[default\]\s+Full,/);
  });

  it('锁死规则与后端 effective_inject 是同一条：置顶的、偏好', () => {
    expect(source).toMatch(/pub fn effective_inject\(inject: Inject, pinned: bool, kind: Kind\) -> Inject/);
    expect(source).toMatch(/if pinned \|\| kind == Kind::Preference \{\s*Inject::Full/);
  });
});

describe('summarizeOps', () => {
  const rec = (op: MemoryOpRecord['op'], reverted = false): MemoryOpRecord => ({
    id: 1,
    batchId: 'b',
    memoryId: 'm',
    op,
    before: null,
    after: null,
    source: 'agent',
    conversationId: null,
    createdAt: '2026-01-01T00:00:00Z',
    reverted,
  });

  it('counts per kind in add/update/delete order', () => {
    expect(summarizeOps([rec('delete'), rec('add'), rec('add'), rec('update')])).toBe('记住 2 条、更新 1 条、删除 1 条');
  });

  it('skips reverted ops and returns empty when all are reverted', () => {
    expect(summarizeOps([rec('add', true), rec('update')])).toBe('更新 1 条');
    expect(summarizeOps([rec('add', true)])).toBe('');
  });
});

describe('placeReflectionNotes', () => {
  const messages = [
    { id: 'm1', timestamp: '2026-01-01T10:00:00Z' },
    { id: 'm2', timestamp: '2026-01-01T10:01:00Z' },
    { id: 'm3', timestamp: '2026-01-01T10:02:00Z' },
    { id: 'm4', timestamp: '2026-01-01T10:03:00Z' },
  ];
  const note = (anchorMessageId: string, createdAt = '2026-01-01T11:00:00Z') => ({ anchorMessageId, createdAt });

  it('attaches to the row holding the anchor message', () => {
    const rows = [
      { key: 'r1', messageIds: ['m1'] },
      { key: 'r2', messageIds: ['m2'] },
    ];
    const n = note('m1');
    expect(placeReflectionNotes(messages, rows, [n]).get('r1')).toEqual([n]);
  });

  it('attaches to the folded row that stands in for a hidden anchor', () => {
    const rows = [
      { key: 'turn', messageIds: ['m1', 'm2', 'm3'] },
      { key: 'tail', messageIds: ['m4'] },
    ];
    const n = note('m2');
    // m2 is folded into the turn row; the row reach (m3) is later than the anchor, so it
    // falls back to the last row whose reach is not after the anchor — none here.
    expect(placeReflectionNotes(messages, rows, [n]).size).toBe(0);
    const rows2 = [
      { key: 'turn', messageIds: ['m1', 'm2'] },
      { key: 'tail', messageIds: ['m4'] },
    ];
    expect(placeReflectionNotes(messages, rows2, [note('m2')]).get('turn')).toHaveLength(1);
  });

  it('falls back to timestamps when the anchor id is unknown (live messages)', () => {
    const rows = [
      { key: 'r1', messageIds: ['m1'] },
      { key: 'r2', messageIds: ['m2'] },
      { key: 'r3', messageIds: ['m3'] },
    ];
    const n = note('db-id-not-in-window', '2026-01-01T10:01:30Z');
    expect(placeReflectionNotes(messages, rows, [n]).get('r2')).toEqual([n]);
  });

  it('drops notes that predate every loaded message', () => {
    const rows = [{ key: 'r1', messageIds: ['m1'] }];
    expect(placeReflectionNotes(messages, rows, [note('missing', '2025-12-31T00:00:00Z')]).size).toBe(0);
  });

  it('returns an empty map without notes or rows', () => {
    expect(placeReflectionNotes(messages, [], [note('m1')]).size).toBe(0);
    expect(placeReflectionNotes(messages, [{ key: 'r', messageIds: ['m1'] }], []).size).toBe(0);
  });
});
