import { describe, it, expect } from 'vitest';
import type { SftpFileEntry } from '@/lib/types';
import {
  sortFileEntries,
  compareFileNames,
  joinRemotePath,
  isImageFileName,
  isProbablyTextFileName,
  openFileKind,
  binaryNotEditableMessage,
  imageTooLargeMessage,
  fileTooLargeMessage,
  defaultArchiveTargetPath,
} from './sftpFileOpen';

function entry(
  partial: Partial<SftpFileEntry> & Pick<SftpFileEntry, 'name'>,
): SftpFileEntry {
  return {
    is_dir: false,
    is_file: true,
    is_symlink: false,
    size: 0,
    mode: 0o644,
    ...partial,
  };
}

describe('sortFileEntries', () => {
  it('puts directories first then sorts by name case-insensitively / numerically', () => {
    const input = [
      entry({ name: 'zebra.txt' }),
      entry({ name: 'Docs', is_dir: true, is_file: false }),
      entry({ name: 'alpha.txt' }),
      entry({ name: 'bin', is_dir: true, is_file: false }),
    ];
    expect(sortFileEntries(input).map((e) => e.name)).toEqual([
      'bin',
      'Docs',
      'alpha.txt',
      'zebra.txt',
    ]);
  });

  it('sorts numeric names by value (numeric: true)', () => {
    const input = [
      entry({ name: 'log10.txt' }),
      entry({ name: 'log2.txt' }),
      entry({ name: 'log1.txt' }),
    ];
    expect(sortFileEntries(input).map((e) => e.name)).toEqual([
      'log1.txt',
      'log2.txt',
      'log10.txt',
    ]);
  });

  it('filters hidden entries when showHidden is false', () => {
    const input = [
      entry({ name: '.git', is_dir: true, is_file: false }),
      entry({ name: 'visible.txt' }),
      entry({ name: '.env' }),
    ];
    expect(sortFileEntries(input, false).map((e) => e.name)).toEqual([
      'visible.txt',
    ]);
    expect(sortFileEntries(input, true).map((e) => e.name)).toEqual([
      '.git',
      '.env',
      'visible.txt',
    ]);
  });

  it('按自定义优先级比较大小、修改时间和自然名称，未指定的键不干预同值项', () => {
    const input = [
      { ...entry({ name: 'log10', size: 4 }), mtime: 50 },
      { ...entry({ name: 'log2', size: 4 }), mtime: 50 },
      { ...entry({ name: 'older', size: 4 }), mtime: 0 },
      { ...entry({ name: '.hidden', size: 9 }), mtime: 80 },
      entry({ name: 'unknown', size: 4 }),
      { ...entry({ name: 'docs', size: 3, is_dir: true }), mtime: 100 },
    ];
    expect(sortFileEntries(input, false, [
      { field: 'size', descending: true },
      { field: 'modified', descending: true },
      { field: 'name', descending: false },
    ]).map((e) => e.name)).toEqual(['log2', 'log10', 'older', 'unknown', 'docs']);
    expect(sortFileEntries(input, false, [{ field: 'directory', descending: false }]))
      .toEqual([input[0], input[1], input[2], input[4], input[5]]);
    expect(sortFileEntries(input, true, [{ field: 'modified', descending: false }]).map((e) => e.name))
      .toEqual(['older', 'log10', 'log2', '.hidden', 'docs', 'unknown']);
    expect(input[0].name).toBe('log10');
  });

  it('将缺少大小属性的 SFTP 文件排在真实零字节文件之后', () => {
    const unknown = { ...entry({ name: 'unknown', size: 0 }), size_unknown: true };
    const empty = entry({ name: 'empty', size: 0 });
    const full = entry({ name: 'full', size: 42 });
    const files = [unknown, empty, full];
    expect(sortFileEntries(files, true, [{ field: 'size', descending: false }])).toEqual([empty, full, unknown]);
    expect(sortFileEntries(files, true, [{ field: 'size', descending: true }])).toEqual([full, empty, unknown]);
  });

  it('does not mutate the original array', () => {
    const input = [entry({ name: 'b' }), entry({ name: 'a' })];
    const copy = [...input];
    sortFileEntries(input);
    expect(input).toEqual(copy);
  });

  // 换成共享 Collator 是纯性能改动：顺序必须与旧实现
  // `localeCompare(b, undefined, {sensitivity:'base', numeric:true})` 逐项一致，
  // 否则用户会看到列表顺序莫名其妙变了。含中文 / 大小写 / 数字 / 点文件。
  it('keeps exactly the order the old per-call localeCompare produced', () => {
    const names = [
      'b.log', 'A.log', 'a10.log', 'a2.log', 'a1.log', '文档', '图片', '备份2', '备份10',
      '.env', '.git', 'Zeta', 'zeta2', 'README', 'readme.md', '10', '9', '2024-01',
    ];
    const legacy = [...names].sort((a, b) =>
      a.localeCompare(b, undefined, { sensitivity: 'base', numeric: true }),
    );
    const sorted = sortFileEntries(names.map((name) => entry({ name }))).map((e) => e.name);
    expect(sorted).toEqual(legacy);
  });
});

describe('compareFileNames', () => {
  it('is case-insensitive, numeric-aware, and consistent for equal-ish names', () => {
    expect(compareFileNames('a2', 'a10')).toBeLessThan(0);
    expect(compareFileNames('B', 'a')).toBeGreaterThan(0);
    expect(compareFileNames('Readme', 'README')).toBe(0);
  });
});

describe('joinRemotePath', () => {
  it('joins under root without double slash', () => {
    expect(joinRemotePath('/', 'etc')).toBe('/etc');
  });

  it('joins under nested directory', () => {
    expect(joinRemotePath('/home/user', 'docs')).toBe('/home/user/docs');
  });

  it('strips trailing slash on parent (path bar edit can submit one)', () => {
    expect(joinRemotePath('/home/', 'user')).toBe('/home/user');
    expect(joinRemotePath('/var/log///', 'app.log')).toBe('/var/log/app.log');
  });

  it('treats empty parent as root', () => {
    expect(joinRemotePath('', 'x')).toBe('/x');
  });
});

describe('openFileKind (and its predicates)', () => {
  it('prefers image over binary for image extensions', () => {
    expect(openFileKind('logo.png')).toBe('image');
    expect(isImageFileName('photo.PNG')).toBe(true);
  });

  it('returns text for editable names including extensionless files', () => {
    expect(openFileKind('main.rs')).toBe('text');
    expect(openFileKind('Makefile')).toBe('text');
    expect(isProbablyTextFileName('notes')).toBe(true);
  });

  it('returns binary for non-editable files', () => {
    expect(openFileKind('app.dll')).toBe('binary');
    expect(openFileKind('data.sqlite')).toBe('binary');
  });
});

describe('拒绝打开的统一文案', () => {
  it('binary message carries the lowercased dotted extension', () => {
    expect(binaryNotEditableMessage('app.dll')).toBe(
      '无法编辑二进制文件 (.dll)，请使用下载功能',
    );
    expect(binaryNotEditableMessage('APP.DLL')).toBe(
      '无法编辑二进制文件 (.dll)，请使用下载功能',
    );
  });

  it('binary message degrades to empty parens without extension', () => {
    expect(binaryNotEditableMessage('noext')).toBe(
      '无法编辑二进制文件 ()，请使用下载功能',
    );
  });

  it('size messages share formatSize wording with both platforms', () => {
    expect(imageTooLargeMessage(60 * 1024 * 1024)).toBe(
      '图片过大 (60.0 MB)，预览上限为 50.0 MB，请使用下载功能',
    );
    expect(fileTooLargeMessage(3 * 1024 * 1024)).toBe(
      '文件过大 (3.0 MB)，编辑器限制为 2.0 MB，请使用下载功能',
    );
  });
});

describe('defaultArchiveTargetPath', () => {
  it('targets parent dir with basename + format ext', () => {
    expect(defaultArchiveTargetPath('/home/user/foo', 'tar.gz')).toBe(
      '/home/user/foo.tar.gz',
    );
    expect(defaultArchiveTargetPath('/home/user/foo', 'zip')).toBe(
      '/home/user/foo.zip',
    );
  });

  it('handles root-level dirs and trailing slashes', () => {
    expect(defaultArchiveTargetPath('/foo', 'tar.gz')).toBe('/foo.tar.gz');
    expect(defaultArchiveTargetPath('/home/user/foo/', 'zip')).toBe(
      '/home/user/foo.zip',
    );
  });
});
