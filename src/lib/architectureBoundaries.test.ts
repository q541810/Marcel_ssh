import { describe, expect, it } from 'vitest';
import { buildSourceGraph, type SourceGraph } from './architectureGraph';
import { ARCHITECTURE, type Module, type Side } from './architecturePolicy';

/**
 * 架构门卫——读 `architecturePolicy.ts`（图纸）核对真实代码，防止「另开一条路」再次长出来。
 *
 * 六道规矩，图纸文件顶部有「测试红了怎么办」：
 * 1. 解析器没失灵（防空跑：没有认不出的引用，规模也没有塌缩）；
 * 2. 清单自洽（id、层号、根目录、引用到的模块都成立）；
 * 3. 每个文件都有归属；
 * 4. 下层不许依赖上层（历史欠账登记在 `upward`，只许减）；
 * 5. 枢纽模块的依赖不出封闭清单 `requires`；
 * 6. facade 模块只能从正门进（历史欠账登记在 `deepAccess`，只许减）。
 *
 * 手法同其它守卫：用 vite 的 raw glob 读源码；只依赖 vitest 与 `typescript`，不碰文件系统。
 */
const RUST = import.meta.glob('/src-tauri/src/**/*.rs', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;
const WEB = import.meta.glob('/src/**/*.{ts,tsx}', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;

const SIDES: Side[] = ['backend', 'frontend'];
const RS = '/src-tauri/src';
const isFileRoot = (root: string) => /\.(rs|tsx?)$/.test(root);
const sideOf = (file: string): Side => (file.startsWith(`${RS}/`) ? 'backend' : 'frontend');
const edgeKey = (side: Side, from: string, to: string) => `${side}|${from}->${to}`;

/** 文件属于哪个模块：最长匹配的根说了算（子目录模块盖住父目录模块）。 */
function moduleOf(side: Side, file: string): Module | null {
  let best: { mod: Module; len: number } | null = null;
  for (const mod of ARCHITECTURE[side].modules) {
    for (const root of mod.roots) {
      if (file === root || (!isFileRoot(root) && file.startsWith(`${root}/`))) {
        if (!best || root.length > best.len) best = { mod, len: root.length };
      }
    }
  }
  return best?.mod ?? null;
}

/** facade 模块的正门：文件型根就是它本身，目录型根是它的 `mod.rs`。 */
const entryFiles = (mod: Module) => mod.roots.map((root) => (isFileRoot(root) ? root : `${root}/mod.rs`));

interface Edge {
  side: Side;
  from: Module;
  to: Module;
  /** 引用次数，只给报错信息提供量级。 */
  count: number;
  example: string;
}

const GRAPH: SourceGraph = buildSourceGraph({ ...RUST, ...WEB });
const EDGES = new Map<string, Edge>();
for (const { from, to } of GRAPH.references) {
  const side = sideOf(from);
  const a = moduleOf(side, from);
  const b = moduleOf(side, to);
  if (!a || !b || a.id === b.id) continue;
  const key = edgeKey(side, a.id, b.id);
  const edge = EDGES.get(key) ?? { side, from: a, to: b, count: 0, example: `${from} → ${to}` };
  edge.count++;
  EDGES.set(key, edge);
}

const isUpward = (e: Edge) => e.from.layer !== 'shared' && e.to.layer !== 'shared' && e.from.layer < e.to.layer;
const upwardDebt = (side: Side) => new Set(ARCHITECTURE[side].upward.map((d) => edgeKey(side, d.from, d.to)));

// ───────────────────── 解析器：人造小例子，每种写法钉一条 ─────────────────────

const refsFrom = (g: SourceGraph, file: string) => g.references.filter((r) => r.from === file).map((r) => r.to).sort();

describe('依赖图解析', () => {
  it('Rust：use 路径树、行内路径、相对路径、super 都能解析到目标文件', () => {
    const g = buildSourceGraph({
      [`${RS}/lib.rs`]: 'pub mod agent;\npub mod util;\npub struct AppState;\n',
      [`${RS}/util.rs`]: '',
      [`${RS}/agent/mod.rs`]: [
        'pub mod conversation;',
        'pub use conversation::Conversation;',
        'use crate::AppState;',
        'fn f(c: &crate::agent::conversation::Conversation) {}',
      ].join('\n'),
      [`${RS}/agent/templates.rs`]: '',
      [`${RS}/agent/conversation/mod.rs`]: 'pub mod plans;\nuse crate::agent::{AgentManager, templates::TemplateManager};\n',
      [`${RS}/agent/conversation/plans.rs`]: [
        'use super::super::AgentManager;',
        'use crate::{agent::task::AgentMode, util::missing::Y};',
        'use self::x::Z;',
      ].join('\n'),
    });
    expect(refsFrom(g, `${RS}/agent/mod.rs`)).toEqual([
      `${RS}/agent/conversation/mod.rs`,
      `${RS}/agent/conversation/mod.rs`,
      `${RS}/lib.rs`,
    ]);
    expect(refsFrom(g, `${RS}/agent/conversation/mod.rs`)).toEqual([`${RS}/agent/mod.rs`, `${RS}/agent/templates.rs`]);
    expect(refsFrom(g, `${RS}/agent/conversation/plans.rs`)).toEqual([
      `${RS}/agent/mod.rs`,
      `${RS}/agent/mod.rs`, // `crate::agent::task` 没有这个文件：归到最深的真实模块 agent
      `${RS}/util.rs`,
    ]);
    expect(g.unresolved).toEqual([]);
  });

  it('Rust：注释、字符串、原始字符串、字符字面量里的都不算引用，测试代码不算', () => {
    const g = buildSourceGraph({
      [`${RS}/lib.rs`]: [
        '// use crate::ghost::A;',
        '/* use crate::ghost::B; /* nested crate::ghost::C */ */',
        'pub struct AppState;',
        'pub mod a;',
        'pub const S: &str = "use crate::ghost::D; crate::ghost::D";',
        'pub const RAW: &str = r#"{"skills":[{"name":"只有名字"}]}"#;',
        'pub const R2: &str = r"crate::ghost::E";',
        'pub const BR: &[u8] = br#"{"a":1}"#;',
        "pub fn braces() { let open = '{'; let close = '}'; let q = '\"'; let esc = '\\''; }",
        "fn lifetime<'a>(x: &'a str) -> &'a str { x }",
        '#[cfg(test)]',
        'mod config_backup_tests {',
        '    use super::*;',
        '    use crate::ghost::F;',
        '    fn t() { let _ = crate::a::TEST_ONLY; }',
        '}',
        '#[cfg(not(test))]',
        'pub fn only_in_prod() { let _ = crate::a::A; }',
        '#[cfg(test)]',
        'pub fn test_only_fn() { let _ = crate::ghost::H; }',
        '#[cfg(test)]',
        'pub(crate) mod helper;',
        '#[cfg(test)]',
        'use crate::ghost::I;',
      ].join('\n'),
      [`${RS}/a/mod.rs`]: 'pub struct A;',
      [`${RS}/helper.rs`]: 'use crate::ghost::J;',
    });
    expect(refsFrom(g, `${RS}/lib.rs`)).toEqual([`${RS}/a/mod.rs`]);
    expect(g.unresolved).toEqual([]);
    expect(g.testOnly).toEqual([`${RS}/helper.rs`]);
    expect(g.production).not.toContain(`${RS}/helper.rs`);
  });

  it('Rust：只在测试时才编进去的文件不参与依赖统计', () => {
    const g = buildSourceGraph({
      [`${RS}/lib.rs`]: 'pub mod agent;\npub mod sync;\n#[cfg(test)]\nmod eval_runner;\n',
      [`${RS}/agent/mod.rs`]: '#[cfg(test)]\nmod test_support;\n#[cfg(test)]\nmod tests {\n    use crate::agent::test_support::helper;\n}\n',
      [`${RS}/agent/test_support.rs`]: 'pub fn helper() {}\nuse crate::agent::AgentManager;\n',
      [`${RS}/eval_runner.rs`]: 'use crate::agent::AgentManager;',
      [`${RS}/sync/mod.rs`]: '',
      [`${RS}/sync/tests.rs`]: 'mod live;\n',
      [`${RS}/sync/tests/live.rs`]: 'use crate::sync::Engine;\n',
    });
    expect(g.testOnly).toEqual([
      `${RS}/agent/test_support.rs`,
      `${RS}/eval_runner.rs`,
      `${RS}/sync/tests.rs`,
      `${RS}/sync/tests/live.rs`,
    ]);
    expect(g.references).toEqual([]);
    expect(g.unresolved).toEqual([]);
  });

  it('认不出的内部引用进 unresolved，不悄悄丢掉', () => {
    const g = buildSourceGraph({
      [`${RS}/lib.rs`]: 'pub mod a;\n',
      [`${RS}/a.rs`]: 'use super::super::X;\nuse crate::AppState;\n',
    });
    expect(g.unresolved).toEqual([{ file: `${RS}/a.rs`, spec: 'super::super::X' }]);
    expect(refsFrom(g, `${RS}/a.rs`)).toEqual([`${RS}/lib.rs`]);
  });

  it('TS：四种 import 都算，样式 / 图片 / 数据 / 第三方包 / 带查询参数的不算，大小写不敏感，测试文件不算', () => {
    const g = buildSourceGraph({
      '/src/lib/a.ts': [
        "import { x } from './b';",
        "export * from './c';",
        "import type { T } from '@/hooks/d';",
        "const m = () => import('../stores/e');",
        "const r = require('./F');",
        "import '@/stores';",
        "import './g.css';",
        "import logo from '@/assets/logo.svg';",
        "import data from './data.json';",
        "import { useCallback } from 'react';",
        "import { invoke } from '@tauri-apps/api/core';",
        "import style from './h.css?inline';",
      ].join('\n'),
      '/src/lib/b.ts': '',
      '/src/lib/c.tsx': '',
      '/src/hooks/d.ts': '',
      '/src/stores/e.ts': '',
      '/src/stores/index.ts': '',
      '/src/lib/F.tsx': '',
    });
    expect(refsFrom(g, '/src/lib/a.ts')).toEqual([
      '/src/hooks/d.ts',
      '/src/lib/F.tsx',
      '/src/lib/b.ts',
      '/src/lib/c.tsx',
      '/src/stores/e.ts',
      '/src/stores/index.ts',
    ]);
    expect(g.unresolved).toEqual([]);

    const missing = buildSourceGraph({
      '/src/lib/a.ts': "import x from './missing';\nimport z from './there';",
      '/src/lib/there.ts': '',
      '/src/lib/a.test.ts': "import './b';\nimport './only-in-test';",
    });
    expect(missing.unresolved).toEqual([{ file: '/src/lib/a.ts', spec: './missing' }]);
    expect(missing.production).toEqual(['/src/lib/a.ts', '/src/lib/there.ts']);
  });
});

// ───────────────────── 对真实代码：六道规矩 ─────────────────────

describe('架构门卫', () => {
  it('解析器没失灵：没有认不出的引用，规模也没有塌缩', () => {
    expect(GRAPH.unresolved).toEqual([]);
    expect(GRAPH.files.length).toBeGreaterThan(1100);
    expect(GRAPH.production.length).toBeGreaterThan(800);
    expect(GRAPH.references.filter((r) => r.from.endsWith('.rs')).length).toBeGreaterThan(2500);
    expect(EDGES.size).toBeGreaterThan(190);
    expect(EDGES.has(edgeKey('backend', 'commands', 'skills'))).toBe(true);
    expect(EDGES.has(edgeKey('frontend', 'components', 'stores'))).toBe(true);
  });

  it('清单自洽：id 不重复、层号有效、根目录下还有文件、引用到的模块都存在', () => {
    const problems: string[] = [];
    for (const side of SIDES) {
      const { modules, layers, upward, deepAccess } = ARCHITECTURE[side];
      const byId = new Map(modules.map((mod) => [mod.id, mod]));
      if (byId.size !== modules.length) problems.push(`${side}：模块 id 有重复`);
      for (const mod of modules) {
        if (mod.layer !== 'shared' && !(Number.isInteger(mod.layer) && mod.layer >= 0 && mod.layer < layers.length)) {
          problems.push(`${side}：模块 ${mod.id} 的层号 ${String(mod.layer)} 无效`);
        }
        if (mod.roots.length === 0) problems.push(`${side}：模块 ${mod.id} 没有根`);
        for (const root of mod.roots) {
          const owned = GRAPH.files.some((f) => f === root || (!isFileRoot(root) && f.startsWith(`${root}/`)));
          if (!owned) problems.push(`${side}：模块 ${mod.id} 的根 ${root} 下面已经没有文件，改个名字或删掉这条根`);
        }
        for (const root of mod.roots) {
          if (mod.facade && !isFileRoot(root) && !GRAPH.files.includes(`${root}/mod.rs`)) {
            problems.push(`${side}：模块 ${mod.id} 标了 facade，但 ${root}/mod.rs 不存在`);
          }
        }
        for (const target of mod.requires ?? []) {
          const to = byId.get(target);
          if (!to) problems.push(`${side}：模块 ${mod.id} 的 requires 引用了不存在的模块 ${target}`);
          else if (to.layer === 'shared') problems.push(`${side}：shared 模块 ${target} 谁都能用，不该写进 ${mod.id} 的 requires`);
        }
      }
      for (const d of upward) {
        const from = byId.get(d.from);
        const to = byId.get(d.to);
        if (!from || !to) problems.push(`${side}：upward 里的 ${d.from} → ${d.to} 引用了不存在的模块`);
        else if (from.layer === 'shared' || to.layer === 'shared' || !(from.layer < to.layer)) {
          problems.push(`${side}：upward 里的 ${d.from} → ${d.to} 并不是「下层依赖上层」`);
        }
      }
      for (const d of deepAccess) {
        const owner = moduleOf(side, d.file);
        if (!byId.has(d.module)) problems.push(`${side}：deepAccess 里的 ${d.module} 不是模块`);
        if (!owner?.facade) problems.push(`${side}：deepAccess 里的 ${d.file} 不在任何 facade 模块里`);
        else if (owner.id === d.module) problems.push(`${side}：deepAccess 里的 ${d.module} 引用的是自己模块里的文件`);
        else if (entryFiles(owner).includes(d.file)) problems.push(`${side}：deepAccess 里的 ${d.file} 已经是正门，请删掉这条`);
      }
    }
    expect(problems).toEqual([]);
  });

  it('每个文件都有归属', () => {
    const orphans = GRAPH.files.filter((file) => !moduleOf(sideOf(file), file));
    expect(orphans, '这些文件不属于任何模块：在 architecturePolicy.ts 里给它所在的目录登记一个模块，或把它挪进已有模块').toEqual([]);
  });

  it('下层不许依赖上层（登记在 upward 里的历史欠账除外）', () => {
    const violations: string[] = [];
    for (const side of SIDES) {
      const debt = upwardDebt(side);
      for (const e of EDGES.values()) {
        if (e.side !== side || !isUpward(e) || debt.has(edgeKey(side, e.from.id, e.to.id))) continue;
        violations.push(
          `「${e.from.id}」（第 ${e.from.layer} 层）依赖了更高层的「${e.to.id}」（第 ${e.to.layer} 层），例如 ${e.example}。` +
            '把共用的东西下沉到两者都能用的模块；确实要保留，就在 architecturePolicy.ts 的 upward 里登记并写清原因。',
        );
      }
    }
    expect(violations).toEqual([]);
  });

  it('upward 欠账表里的条目都必须还真实存在', () => {
    const stale = SIDES.flatMap((side) =>
      ARCHITECTURE[side].upward
        .filter((d) => !EDGES.has(edgeKey(side, d.from, d.to)))
        .map((d) => `${side}：${d.from} → ${d.to} 已经不存在，请从 upward 里删掉`),
    );
    expect(stale).toEqual([]);
  });

  it('枢纽模块的依赖不出封闭清单', () => {
    const violations: string[] = [];
    for (const side of SIDES) {
      const debt = upwardDebt(side);
      for (const mod of ARCHITECTURE[side].modules) {
        if (!mod.requires) continue;
        for (const e of EDGES.values()) {
          if (e.side !== side || e.from.id !== mod.id) continue;
          if (e.to.layer === 'shared' || debt.has(edgeKey(side, mod.id, e.to.id)) || mod.requires.includes(e.to.id)) continue;
          violations.push(
            `枢纽模块「${mod.id}」新增了对「${e.to.id}」的依赖（${e.example}）。` +
              '它被很多模块使用，不该随意再长出新依赖；确认需要就在 architecturePolicy.ts 的 requires 里加上，不需要就换条路。',
          );
        }
      }
    }
    expect(violations).toEqual([]);
  });

  it('封闭清单里没有过期条目', () => {
    const stale = SIDES.flatMap((side) =>
      ARCHITECTURE[side].modules.flatMap((mod) =>
        (mod.requires ?? [])
          .filter((target) => !EDGES.has(edgeKey(side, mod.id, target)))
          .map((target) => `${side}：${mod.id} 已经不依赖 ${target} 了，请从 requires 里删掉`),
      ),
    );
    expect(stale).toEqual([]);
  });

  it('facade 模块只能从正门进（登记在 deepAccess 里的历史欠账除外）', () => {
    const violations: string[] = [];
    for (const { from, to } of GRAPH.references) {
      const side = sideOf(from);
      const owner = moduleOf(side, to);
      const fromMod = moduleOf(side, from);
      if (!owner?.facade || !fromMod || fromMod.id === owner.id) continue;
      if (entryFiles(owner).includes(to)) continue;
      if (ARCHITECTURE[side].deepAccess.some((d) => d.module === fromMod.id && d.file === to)) continue;
      violations.push(
        `「${fromMod.id}」直接引用了「${owner.id}」的内部文件 ${to}（${from}）。` +
          '请改用它的 mod.rs 里转出来的名字，或在它的 mod.rs 里加一行转出。',
      );
    }
    expect(violations).toEqual([]);
  });

  it('deepAccess 欠账表里的条目都必须还真实存在', () => {
    const live = new Set(
      GRAPH.references
        .map(({ from, to }) => {
          const side = sideOf(from);
          const fromMod = moduleOf(side, from);
          return fromMod ? `${side}|${fromMod.id}|${to}` : null;
        })
        .filter((k): k is string => k !== null),
    );
    const stale = SIDES.flatMap((side) =>
      ARCHITECTURE[side].deepAccess
        .filter((d) => !live.has(`${side}|${d.module}|${d.file}`))
        .map((d) => `${side}：${d.module} 已经不直接引用 ${d.file} 了，请从 deepAccess 里删掉`),
    );
    expect(stale).toEqual([]);
  });
});
