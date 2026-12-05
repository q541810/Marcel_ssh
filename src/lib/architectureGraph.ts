/**
 * 模块依赖图——架构门卫（`architectureBoundaries.test.ts`）的「眼睛」。纯逻辑、不碰文件系统：
 * 调用方把源码文本（路径 → 内容）喂给 [`buildSourceGraph`]，这里回答「哪个文件引用了哪个文件」。
 *
 * - Rust：`use` 的路径树、写在表达式里的 `crate::` / `super::` 路径，解析到目标文件；
 * - TS / TSX：import / export-from / 动态 import / require 的说明符，解析到目标文件；
 * - 样式、图片、数据文件、第三方包不算模块依赖；注释、字符串、测试代码里的都不算引用。
 *
 * 只给事实、不做判断：谁该依赖谁由 `architecturePolicy.ts` 说了算。
 *
 * 认不出来的内部引用不悄悄丢掉，而是进 `unresolved`——门卫要求它是 0，这样解析器哪天
 * 遇到没见过的写法会当场暴露，而不是少算几条依赖还全绿。
 *
 * 路径一律用根路径相对、`/` 分隔、以 `/` 开头（与 vite `import.meta.glob` 的键一致）。
 * 本文件只被门卫测试引用，不进应用包（它依赖 `typescript` 这个开发期依赖）。
 */
import ts from 'typescript';

export interface FileReference {
  from: string;
  to: string;
}

export interface SourceGraph {
  /** 传入的全部文件（含测试文件）。 */
  files: string[];
  /** 参与依赖统计的生产文件。 */
  production: string[];
  /** 测试文件，以及只在测试时才编进去的文件（不参与依赖统计）。 */
  testOnly: string[];
  /** 生产代码里的文件级引用，含同一模块内部的；自引用已去掉。 */
  references: FileReference[];
  /** 认得出是内部引用、却找不到目标文件的。 */
  unresolved: Array<{ file: string; spec: string }>;
}

const RS_ROOT = '/src-tauri/src';

const isRust = (file: string) => file.endsWith('.rs');
const isTsSource = (file: string) => /\.(ts|tsx)$/.test(file);
const isTsTest = (file: string) => /\.(test|spec)\.(ts|tsx)$/.test(file);
const isRustTestByName = (file: string) => /(^|\/)(tests?|[^/]+_tests?)\.rs$/.test(file) || file.includes('/tests/');

const dirOf = (file: string) => {
  const i = file.lastIndexOf('/');
  return i === -1 ? '' : file.slice(0, i);
};
const baseOf = (file: string) => file.slice(file.lastIndexOf('/') + 1);
const stemOf = (file: string) => baseOf(file).replace(/\.rs$/, '');

// ───────────────────────────── Rust：抹掉不看的东西 ────────────────────────────

function blankRange(out: string[], from: number, to: number) {
  for (let i = from; i < to; i++) if (out[i] !== '\n') out[i] = ' ';
}

/** 花括号配平（输入里的字符串与注释必须已经抹掉）。 */
function matchingBrace(text: string, open: number) {
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === '{') depth++;
    else if (text[i] === '}') {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

const RAW_STRING_PREFIX = /^(b?r)(#*)"/;

/** 把注释和字符串字面量抹成空格（保留换行）。 */
function blankRust(src: string): string {
  const out = src.split('');
  const n = src.length;
  let i = 0;
  while (i < n) {
    const c = src[i];
    if (c === '/' && src[i + 1] === '/') {
      let end = src.indexOf('\n', i);
      if (end === -1) end = n;
      blankRange(out, i, end);
      i = end;
    } else if (c === '/' && src[i + 1] === '*') {
      let depth = 1;
      let j = i + 2;
      while (j < n && depth > 0) {
        if (src[j] === '/' && src[j + 1] === '*') {
          depth++;
          j += 2;
        } else if (src[j] === '*' && src[j + 1] === '/') {
          depth--;
          j += 2;
        } else j++;
      }
      blankRange(out, i, j);
      i = j;
    } else if (c === '"') {
      let j = i + 1;
      while (j < n && src[j] !== '"') {
        if (src[j] === '\\') j++;
        j++;
      }
      blankRange(out, i, j + 1);
      i = j + 1;
    } else if (
      (c === 'r' || c === 'b') &&
      !/[\w$"]/.test(src[i - 1] ?? '') &&
      RAW_STRING_PREFIX.test(src.slice(i, i + 10))
    ) {
      // 原始字符串 `r"…"` / `r#"…"#` / `br#"…"#`：结束符是引号加同样多的井号。
      const [, prefix, hashes] = RAW_STRING_PREFIX.exec(src.slice(i, i + 10))!;
      const close = `"${hashes}`;
      let end = src.indexOf(close, i + prefix.length);
      if (end === -1) end = n;
      else end += close.length;
      blankRange(out, i, end);
      i = end;
    } else if (c === "'") {
      // 字符字面量与生命周期：`'\…'`、`'x'` 是字符，其余是生命周期，不当成字符串起点。
      let close = -1;
      if (src[i + 1] === '\\') {
        let j = i + 2;
        if (src[j] === 'u' && src[j + 1] === '{') {
          while (j < n && src[j] !== '}') j++;
        }
        j++;
        if (src[j] === "'") close = j + 1;
      } else if (src[i + 2] === "'") close = i + 3;
      if (close !== -1) {
        blankRange(out, i, close);
        i = close;
      } else i++;
    } else i++;
  }
  return out.join('');
}

function splitTopLevel(text: string, sep: string) {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '(' || c === '{') depth++;
    else if (c === ')' || c === '}') depth--;
    else if (c === sep && depth === 0) {
      parts.push(text.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(text.slice(start));
  return parts.map((part) => part.trim()).filter(Boolean);
}

/** `#[cfg(...)]` 的条件是否「只在测试时成立」。`any(test, …)` 不算（非测试构建也可能成立）。 */
function isTestOnlyCfg(content: string): boolean {
  const c = content.trim();
  if (c === 'test') return true;
  const m = /^(all|any)\((.*)\)$/s.exec(c);
  if (!m) return false;
  const args = splitTopLevel(m[2], ',').map(isTestOnlyCfg);
  return m[1] === 'all' ? args.some(Boolean) : args.every(Boolean);
}

const CFG_ATTR = /#\[\s*cfg\s*\(([^\]]*)\)\s*\]/g;

/** 抹掉测试代码（保留行号）：带「只在测试时成立」条件的条目，以及没打标记、但名字就叫 tests 的内联模块。 */
function blankRustTests(stripped: string): string {
  const out = stripped.split('');
  let m: RegExpExecArray | null;
  CFG_ATTR.lastIndex = 0;
  while ((m = CFG_ATTR.exec(stripped))) {
    if (!isTestOnlyCfg(m[1])) continue;
    let p = m.index + m[0].length;
    // 属性后面可能还跟着别的属性。
    for (;;) {
      const more = /^\s*(#\[[^\]]*\])/.exec(stripped.slice(p, p + 400));
      if (!more) break;
      p += more[0].length;
    }
    let q = p;
    while (q < stripped.length && stripped[q] !== '{' && stripped[q] !== ';') q++;
    const end = stripped[q] === '{' ? matchingBrace(stripped, q) : q;
    if (end !== -1) {
      blankRange(out, m.index, end + 1);
      CFG_ATTR.lastIndex = Math.max(CFG_ATTR.lastIndex, end + 1);
    }
  }
  const once = out.join('');
  const modRe = /\bmod\s+([A-Za-z_]\w*)\s*\{/g;
  while ((m = modRe.exec(once))) {
    if (!/^(tests?|\w+_tests?)$/.test(m[1])) continue;
    const close = matchingBrace(once, m.index + m[0].length - 1);
    if (close !== -1) {
      blankRange(out, m.index, close + 1);
      modRe.lastIndex = close + 1;
    }
  }
  return out.join('');
}

// ───────────────────────────── Rust：路径 → 文件 ────────────────────────────

/** `a::{b::{c, d}, e}` → 完整路径数组。 */
function expandUseTree(text: string): string[] {
  const s = text.replace(/\s+/g, ' ').trim();
  const open = s.indexOf('{');
  if (open === -1) return [s.replace(/\s+as\s+[\w<>]+.*$/, '').trim()];
  const close = matchingBrace(s, open);
  if (close === -1) return [];
  let prefix = s.slice(0, open).trim();
  if (prefix.endsWith('::')) prefix = prefix.slice(0, -2);
  const out: string[] = [];
  for (const part of splitTopLevel(s.slice(open + 1, close), ',')) {
    if (part === '*') out.push(`${prefix}::*`);
    else out.push(...expandUseTree(`${prefix}::${part}`));
  }
  return out;
}

/** 文件对应的模块路径段（`mod.rs` 是目录模块；根上是 `lib.rs`）。 */
function rustModuleSegments(file: string): string[] {
  const r = file.slice(RS_ROOT.length + 1);
  if (r === 'lib.rs' || r === '') return [];
  const parts = r.split('/');
  const last = parts.pop()!;
  if (last !== 'mod.rs') parts.push(last.replace(/\.rs$/, ''));
  return parts;
}

/**
 * 路径 → 目标文件。取「最深的、真实存在的模块前缀」所在的文件：路径尾部可能是条目
 * （类型 / 函数），也可能是在父文件里内联声明的模块，它们都归属于那个最深的模块文件。
 */
function resolveRustPath(full: string, fromFile: string, known: Set<string>): string | null {
  const segs = full.replace(/\s+/g, '').split('::').filter(Boolean);
  const mine = rustModuleSegments(fromFile);
  let base: string[];
  if (segs[0] === 'crate') {
    base = [];
    segs.shift();
  } else {
    let ups = 0;
    while (segs[0] === 'super') {
      ups++;
      segs.shift();
    }
    if (segs[0] === 'self') segs.shift();
    if (ups > mine.length) return null;
    base = mine.slice(0, mine.length - ups);
  }
  const path = [...base, ...segs.filter((s) => s !== '*')];
  for (let j = path.length; j >= 0; j--) {
    const joined = path.slice(0, j).join('/');
    if (j === 0) return `${RS_ROOT}/lib.rs`;
    if (known.has(`${RS_ROOT}/${joined}.rs`)) return `${RS_ROOT}/${joined}.rs`;
    if (known.has(`${RS_ROOT}/${joined}/mod.rs`)) return `${RS_ROOT}/${joined}/mod.rs`;
  }
  return null;
}

/** 一个文件引用的全部内部路径（已去掉测试代码、注释、字符串）。 */
function rustPaths(noTests: string): string[] {
  const refs: string[] = [];
  const rest = noTests.split('');
  const useRe = /\buse\s+([^;]+);/g;
  let m: RegExpExecArray | null;
  while ((m = useRe.exec(noTests))) {
    refs.push(...expandUseTree(m[1]));
    blankRange(rest, m.index, m.index + m[0].length);
  }
  const pathRe = /\b(crate|super|self)\s*(::\s*[A-Za-z_]\w*)+/g;
  while ((m = pathRe.exec(rest.join('')))) refs.push(m[0]);
  return refs;
}

/** 父模块的文件：`a/b/c.rs` 的父是 `a/b/mod.rs` 或 `a/b.rs`；`a/b/mod.rs` 的父是 `a/mod.rs` 或 `a.rs`；根上的文件归 `lib.rs`。 */
function parentModuleFile(file: string, known: Set<string>): string | null {
  const dir = dirOf(file);
  if (dir === RS_ROOT) return known.has(`${RS_ROOT}/lib.rs`) ? `${RS_ROOT}/lib.rs` : null;
  const up = dirOf(dir);
  const candidates =
    baseOf(file) === 'mod.rs' ? [`${up}/mod.rs`, `${up}/${baseOf(dir)}.rs`] : [`${dir}/mod.rs`, `${up}/${baseOf(dir)}.rs`];
  return candidates.find((c) => known.has(c)) ?? null;
}

/** 父模块是不是用「只在测试时成立」的条件声明了它（`#[cfg(test)] mod x;`）。 */
function declaredTestOnly(parent: string, file: string, stripped: Map<string, string>): boolean {
  const name = baseOf(file) === 'mod.rs' ? baseOf(dirOf(file)) : stemOf(file);
  const source = stripped.get(parent);
  if (source === undefined) return false;
  const m = new RegExp(`((?:#\\[[^\\]]*\\]\\s*)*)(?:pub(?:\\([^)]*\\))?\\s+)?mod\\s+${name}\\s*;`).exec(source);
  if (!m) return false;
  let hit: RegExpExecArray | null;
  CFG_ATTR.lastIndex = 0;
  while ((hit = CFG_ATTR.exec(m[1]))) if (isTestOnlyCfg(hit[1])) return true;
  return false;
}

/** Rust 侧哪些文件不算生产代码：名字是测试、父模块用测试条件声明了它、或它的父文件本身是测试。 */
function rustTestOnlyFiles(rustFiles: string[], stripped: Map<string, string>): Set<string> {
  const known = new Set(rustFiles);
  const testOnly = new Set(rustFiles.filter(isRustTestByName));
  for (let changed = true; changed; ) {
    changed = false;
    for (const file of rustFiles) {
      if (testOnly.has(file)) continue;
      const parent = parentModuleFile(file, known);
      if (parent && (testOnly.has(parent) || declaredTestOnly(parent, file, stripped))) {
        testOnly.add(file);
        changed = true;
      }
    }
  }
  return testOnly;
}

// ───────────────────────────── TS：说明符 → 文件 ────────────────────────────

const TS_EXTENSIONS = ['.ts', '.tsx', '.js', '.jsx'];
const ASSET = /\.(css|scss|json|svg|png|jpe?g|gif|webp|woff2?|ttf|otf|mp4|webm|wasm|txt|md|hbs)$/i;

function tsSpecifiers(file: string, src: string): string[] {
  const sourceFile = ts.createSourceFile(file, src, ts.ScriptTarget.Latest, true);
  const out: string[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isImportDeclaration(node) && ts.isStringLiteral(node.moduleSpecifier)) out.push(node.moduleSpecifier.text);
    else if (ts.isExportDeclaration(node) && node.moduleSpecifier && ts.isStringLiteral(node.moduleSpecifier)) {
      out.push(node.moduleSpecifier.text);
    } else if (
      ts.isCallExpression(node) &&
      (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
        (ts.isIdentifier(node.expression) && node.expression.text === 'require'))
    ) {
      const arg = node.arguments[0];
      if (arg && ts.isStringLiteral(arg)) out.push(arg.text);
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  return out;
}

type TsTarget = { kind: 'outside' } | { kind: 'unresolved'; spec: string } | { kind: 'file'; file: string };

/** 相对路径与 `@/` 别名解析到真实文件（大小写不敏感，Windows 上写错大小写也能对上）。 */
function resolveTsSpec(fromFile: string, spec: string, knownLower: Map<string, string>): TsTarget {
  const clean = spec.replace(/[?#].*$/, '');
  if (ASSET.test(clean) || (!clean.startsWith('.') && !clean.startsWith('@/'))) return { kind: 'outside' };
  const base = clean.startsWith('@/') ? `/src/${clean.slice(2)}` : `${dirOf(fromFile)}/${clean}`;
  const normalized = simplifyPath(base);
  const candidates = [normalized, ...TS_EXTENSIONS.map((e) => normalized + e), ...TS_EXTENSIONS.map((e) => `${normalized}/index${e}`)];
  for (const c of candidates) {
    const real = knownLower.get(c.toLowerCase());
    if (real) return { kind: 'file', file: real };
  }
  return { kind: 'unresolved', spec };
}

function simplifyPath(p: string) {
  const out: string[] = [];
  for (const part of p.split('/')) {
    if (part === '..') out.pop();
    else if (part !== '.' && part !== '') out.push(part);
  }
  return `/${out.join('/')}`;
}

// ───────────────────────────── 入口 ────────────────────────────

export function buildSourceGraph(sources: Record<string, string>): SourceGraph {
  const files = Object.keys(sources).sort();
  const rustFiles = files.filter(isRust);
  const tsFiles = files.filter(isTsSource);
  const references: FileReference[] = [];
  const unresolved: SourceGraph['unresolved'] = [];

  const stripped = new Map<string, string>();
  for (const file of rustFiles) stripped.set(file, blankRust(sources[file]));
  const rustKnown = new Set(rustFiles);
  const testOnly = rustTestOnlyFiles(rustFiles, stripped);
  const production = [...rustFiles.filter((file) => !testOnly.has(file)), ...tsFiles.filter((file) => !isTsTest(file))].sort();

  for (const file of rustFiles) {
    if (testOnly.has(file)) continue;
    for (const spec of rustPaths(blankRustTests(stripped.get(file)!))) {
      const target = resolveRustPath(spec, file, rustKnown);
      if (!target) unresolved.push({ file, spec });
      else if (target !== file && !testOnly.has(target)) references.push({ from: file, to: target });
    }
  }

  const tsKnownLower = new Map<string, string>();
  for (const file of tsFiles) tsKnownLower.set(file.toLowerCase(), file);
  for (const file of tsFiles) {
    if (isTsTest(file)) continue;
    for (const spec of tsSpecifiers(file, sources[file])) {
      const target = resolveTsSpec(file, spec, tsKnownLower);
      if (target.kind === 'unresolved') unresolved.push({ file, spec });
      else if (target.kind === 'file' && target.file !== file) references.push({ from: file, to: target.file });
    }
  }

  return { files, production, testOnly: [...testOnly].sort(), references, unresolved };
}
