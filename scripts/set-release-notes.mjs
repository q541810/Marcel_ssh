#!/usr/bin/env node
/**
 * 把发布说明写进 latest.json 的 `notes` 字段（Marcel SSH 发版流程用）。
 *
 * 应用检查更新时只读 latest.json；GitHub 发布页上的说明客户端拿不到，所以发版时
 * 要把同一份说明原样放进这里，用户才会在「发现新版本 / 已下载就绪」里看到更新内容。
 * 多行 Markdown 手工转进 JSON 很容易把换行、引号转义写错，这一步交给脚本。
 *
 * 用法（在仓库根目录）：
 *   node scripts/set-release-notes.mjs --desktop <说明文件>          写顶层 notes
 *   node scripts/set-release-notes.mjs --android <说明文件>          写 android.notes
 *   node scripts/set-release-notes.mjs --desktop a.md --android b.md 两个平台一起写
 *
 * 说明文件按 UTF-8 读取，内容原样写入（只去掉首尾空白）。哪个平台本次发版就写哪个，
 * 没发的平台不要动 —— 与 latest.json 的版本号规则一致（见发版文档）。
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function parseArgs(argv) {
  const opts = { desktop: null, android: null };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--desktop' || arg === '--android') {
      const file = argv[i + 1];
      if (!file || file.startsWith('--')) {
        throw new Error(`${arg} 后面要跟说明文件的路径`);
      }
      opts[arg.slice(2)] = file;
      i += 1;
    } else {
      throw new Error(`不认识的参数: ${arg}`);
    }
  }
  if (!opts.desktop && !opts.android) {
    throw new Error('至少要指定 --desktop 或 --android 其中的一个');
  }
  return opts;
}

function readNotes(file) {
  // Windows 上写出的说明文件多半是 CRLF；统一成 LF，latest.json 里不夹带 \r。
  const text = fs
    .readFileSync(path.resolve(REPO_ROOT, file), 'utf8')
    .replace(/\r\n?/g, '\n')
    .trim();
  if (!text) {
    throw new Error(`说明文件是空的: ${file}`);
  }
  return text;
}

export function setReleaseNotes(manifest, { desktop, android }) {
  const next = { ...manifest };
  if (desktop != null) next.notes = desktop;
  if (android != null) {
    if (!manifest.android || typeof manifest.android !== 'object') {
      throw new Error('latest.json 里没有 android 对象：先按发版文档写好 android 的版本字段，再写它的更新说明');
    }
    next.android = { ...manifest.android, notes: android };
  }
  return next;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const manifestPath = path.join(REPO_ROOT, 'latest.json');
  const raw = fs.readFileSync(manifestPath, 'utf8');
  const manifest = JSON.parse(raw);

  const next = setReleaseNotes(manifest, {
    desktop: opts.desktop ? readNotes(opts.desktop) : null,
    android: opts.android ? readNotes(opts.android) : null,
  });

  // 沿用文件原有的缩进与换行风格，避免整份文件因格式变化产生无意义的差异。
  const indent = /^\{\r?\n( +)"/.exec(raw)?.[1] ?? '    ';
  const eol = raw.includes('\r\n') ? '\r\n' : '\n';
  const text = `${JSON.stringify(next, null, indent).replace(/\n/g, eol)}${eol}`;
  fs.writeFileSync(manifestPath, text, 'utf8');

  for (const [platform, target] of [
    ['桌面', next],
    ['安卓', next.android],
  ]) {
    if (target?.notes) {
      const lines = target.notes.split('\n').length;
      console.log(`${platform} ${target.version}：已写入更新说明（${lines} 行，${Buffer.byteLength(target.notes)} 字节）`);
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (err) {
    console.error(err instanceof Error ? err.message : err);
    process.exit(1);
  }
}
