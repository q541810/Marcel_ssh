import { describe, expect, it } from 'vitest';
import {
  defaultFileAction,
  fileLinkActionItems,
  findConnectionByHost,
  inlineCodeFileRef,
  parseFileLink,
  relativeCandidates,
  relativePathUnder,
  resolveFileMachine,
  toolFileRefs,
  type MachineContext,
} from './fileLink';
import { decideOpen } from './sftpFileOpen';

describe('parseFileLink', () => {
  it('parses remote paths and ignores other schemes', () => {
    expect(parseFileLink('remote:/data/out.csv')).toEqual({ side: 'remote', host: null, path: '/data/out.csv', isDir: undefined });
    expect(parseFileLink('https://x.com/a')).toBeNull();
    expect(parseFileLink('remote:relative/path')).toBeNull();
    expect(parseFileLink('remote://hostonly')).toBeNull();
    expect(parseFileLink(undefined)).toBeNull();
  });

  it('decodes percent-encoded paths (spaces, CJK) as emitted by the markdown library', () => {
    expect(parseFileLink('remote:/data/%E6%8A%A5%E5%91%8A%20v2.md')?.path).toBe('/data/报告 v2.md');
    expect(parseFileLink('remote:/a/100%/x')?.path).toBe('/a/100%/x');
  });

  it('takes the host from remote://<id>/ including :n suffix and encoded names', () => {
    expect(parseFileLink('remote://web-1/var/log/a.log')).toMatchObject({ host: 'web-1', path: '/var/log/a.log' });
    expect(parseFileLink('remote://web-1:2/etc/hosts')).toMatchObject({ host: 'web-1:2', path: '/etc/hosts' });
    expect(parseFileLink('remote://%E6%B5%8B%E8%AF%95%20%E6%9C%BA/tmp/x')).toMatchObject({ host: '测试 机', path: '/tmp/x' });
    expect(parseFileLink('remote:///tmp/x')).toMatchObject({ host: null, path: '/tmp/x' });
  });

  it('marks trailing slash as directory and trims it', () => {
    expect(parseFileLink('remote:/srv/app/')).toMatchObject({ path: '/srv/app', isDir: true });
    expect(parseFileLink('remote:/')).toMatchObject({ path: '/' });
  });

  it('parses local windows and posix paths', () => {
    expect(parseFileLink('local:C:/Users/me/a.txt')).toMatchObject({ side: 'local', path: 'C:/Users/me/a.txt' });
    expect(parseFileLink('local:/C:/Users/me/a.txt')?.path).toBe('C:/Users/me/a.txt');
    expect(parseFileLink('local:/home/me/a.txt')?.path).toBe('/home/me/a.txt');
    expect(parseFileLink('local:C:/Users/%E6%88%91/a%20b.txt')?.path).toBe('C:/Users/我/a b.txt');
    expect(parseFileLink('local:relative.txt')).toBeNull();
  });
});

describe('relativePathUnder', () => {
  it('returns the part below the base', () => {
    expect(relativePathUnder('/srv/app/src/a.ts', '/srv/app')).toBe('src/a.ts');
    expect(relativePathUnder('/srv/app/src/a.ts', '/srv/app/')).toBe('src/a.ts');
    expect(relativePathUnder('/a', '/')).toBe('a');
  });
  it('is null when equal to the base or outside it', () => {
    expect(relativePathUnder('/srv/app', '/srv/app')).toBeNull();
    expect(relativePathUnder('/srv/app/', '/srv/app')).toBeNull();
    expect(relativePathUnder('/srv/application/a', '/srv/app')).toBeNull();
    expect(relativePathUnder('/etc/hosts', '/srv/app')).toBeNull();
    expect(relativePathUnder('/a', null)).toBeNull();
  });
  it('writes ~/… for the home form', () => {
    expect(relativePathUnder('/home/u/a/b', '/home/u', { tilde: true })).toBe('~/a/b');
    expect(relativePathUnder('/home/u', '/home/u', { tilde: true })).toBeNull();
    expect(relativePathUnder('/a', '/', { tilde: true })).toBeNull();
  });
  it('handles windows separators and drive case', () => {
    expect(relativePathUnder('C:/proj/src/a.ts', 'c:\\proj')).toBe('src/a.ts');
  });
});

describe('relativeCandidates', () => {
  const bases = [
    { id: 'fileManager' as const, dir: '/home/u/proj/src' },
    { id: 'project' as const, dir: '/home/u/proj' },
    { id: 'home' as const, dir: '/home/u' },
  ];
  it('lists every base the path is under, nearest first, with the copied text', () => {
    expect(relativeCandidates('/home/u/proj/src/a.ts', bases)).toEqual([
      { id: 'fileManager', label: '相对文件管理当前目录', text: 'a.ts' },
      { id: 'project', label: '相对项目根目录', text: 'src/a.ts' },
      { id: 'home', label: '相对家目录', text: '~/proj/src/a.ts' },
    ]);
  });
  it('skips bases the path is not under or equals', () => {
    expect(relativeCandidates('/home/u/proj', bases).map((c) => c.id)).toEqual(['home']);
    expect(relativeCandidates('/etc/hosts', bases)).toEqual([]);
  });
});

describe('actions', () => {
  it('offers open for text and images only, never a second name for the same action', () => {
    const ids = (path: string, isDir = false) =>
      fileLinkActionItems({ side: 'remote', path, isDir }).map((i) => i.id);
    expect(ids('/a/b.md')).toContain('open');
    expect(ids('/a/b.png')).toContain('open');
    for (const path of ['/a/b.md', '/a/b.png', '/a/b.zip']) {
      expect(ids(path)).not.toContain('editor');
      expect(ids(path)).not.toContain('preview');
    }
    expect(ids('/a/b.zip')).not.toContain('open');
    expect(ids('/a', true)).not.toContain('open');
  });
  it('keeps the first level short and puts terminal / relative paths below a divider', () => {
    const ids = (path: string, opts = {}, isDir = false) =>
      fileLinkActionItems({ side: 'remote', path, isDir }, opts).map((i) => i.id);
    const relative = [{ id: 'home' as const, label: '相对家目录', text: '~/b.md' }];
    expect(ids('/a/b.md', { relative })).toEqual([
      'open', 'reveal', 'copyPath', 'divider', 'cd', 'copyRelative',
    ]);
    expect(ids('/a/b.png')).toEqual(['open', 'reveal', 'copyPath', 'divider', 'cd']);
    // 二进制 / 目录的「打开」就是在文件管理中显示，不重复列
    expect(ids('/a/b.zip')).toEqual(['reveal', 'copyPath', 'divider', 'cd']);
    expect(ids('/a', {}, true)).toEqual(['reveal', 'copyPath', 'divider', 'cd']);
  });
  it('hides every file-manager item when the bottom panel has nowhere to show it', () => {
    const ids = fileLinkActionItems({ side: 'remote', path: '/a/b.md' }, { fileManager: false }).map((i) => i.id);
    expect(ids).toEqual(['copyPath', 'divider', 'cd']);
  });
  it('local files only get reveal and copy; unresolved machines only copy', () => {
    expect(fileLinkActionItems({ side: 'local', path: 'C:/a.txt' }).map((i) => i.id)).toEqual(['reveal', 'copyPath']);
    expect(fileLinkActionItems({ side: 'remote', path: '/a.txt' }, { unresolved: true }).map((i) => i.id)).toEqual(['copyPath']);
  });
  it('shows the exact copied text as hints and a relative submenu only when there are candidates', () => {
    const items = fileLinkActionItems(
      { side: 'remote', path: '/a/b.md' },
      { relative: [{ id: 'home', label: '相对家目录', text: '~/b.md' }] },
    );
    expect(items.find((i) => i.id === 'copyPath')?.hint).toBe('/a/b.md');
    expect(items.find((i) => i.id === 'copyRelative')?.children?.[0].text).toBe('~/b.md');
    expect(fileLinkActionItems({ side: 'remote', path: '/a/b.md' }).some((i) => i.id === 'copyRelative')).toBe(false);
  });
  it('default action opens text/images and reveals everything else', () => {
    expect(defaultFileAction({ side: 'remote', path: '/a.md' })).toBe('open');
    expect(defaultFileAction({ side: 'remote', path: '/a.zip' })).toBe('reveal');
    expect(defaultFileAction({ side: 'remote', path: '/a', isDir: true })).toBe('reveal');
    expect(defaultFileAction({ side: 'local', path: 'C:/a.md' })).toBe('reveal');
  });
});

describe('toolFileRefs', () => {
  it('reads path and host structurally, local tools are local', () => {
    expect(toolFileRefs('write_file', { path: '/a/b.md', host: 'web' })).toEqual([
      { side: 'remote', host: 'web', path: '/a/b.md', isDir: undefined },
    ]);
    expect(toolFileRefs('local_edit_file', { path: 'C:/x.ts' })[0]).toMatchObject({ side: 'local', host: null });
    expect(toolFileRefs('upload_file', { remote_path: '/srv/', local_path: 'C:/x.zip' }).map((r) => r.side)).toEqual(['remote', 'local']);
    expect(toolFileRefs('view_image', { path: '/a.png' })[0]).toMatchObject({ side: 'remote', path: '/a.png' });
    expect(toolFileRefs('bash', { path: '/a' })).toEqual([]);
    expect(toolFileRefs('write_file', { path: 'relative' })).toEqual([]);
  });
});

describe('resolveFileMachine', () => {
  const sessions: MachineContext['sessions'] = {
    s1: { id: 's1', status: 'connected', configId: 'c1', createdAt: '2026-01-01' },
    s2: { id: 's2', status: 'connected', configId: 'c2', createdAt: '2026-01-02' },
    s3: { id: 's3', status: 'disconnected', configId: 'c3', createdAt: '2026-01-03' },
  };
  const connections = [
    { id: 'c1', name: 'web' },
    { id: 'c2', name: 'web' },
    { id: 'c3', name: 'db' },
  ];
  const ctx = (bound: string | null): MachineContext => ({ boundSessionId: bound, sessions, connections });

  it('本机文件链接按环境 id 打开，缺少原环境时不落到默认环境', () => {
    const phone = {
      ...ctx('s1'),
      mobile: true,
      linux: [
        { id: 'a', name: '默认' },
        { id: 'b', name: '工作环境' },
      ],
      sessions: {
        ...sessions,
        guest: { id: 'guest', status: 'connected' as const, configId: 'linux:b', createdAt: '' },
      },
    };
    const file = { side: 'local' as const, host: null, linuxId: 'b', path: '/home/me/a.txt' };
    expect(resolveFileMachine(file, phone)).toEqual({
      ok: true,
      sessionId: 'guest',
      label: '工作环境',
      linuxId: 'b',
    });
    expect(resolveFileMachine({ ...file, linuxId: 'lost' }, phone)).toMatchObject({ ok: false });
    expect(resolveFileMachine({ ...file, linuxId: undefined }, phone)).toEqual({
      ok: true,
      sessionId: null,
      label: '选择本机 Linux',
    });
    expect(
      resolveFileMachine({ ...file, linuxId: undefined }, { ...phone, boundSessionId: 'guest' }),
    ).toMatchObject({ sessionId: 'guest', linuxId: 'b' });
    expect(resolveFileMachine(file, ctx(null))).toMatchObject({ ok: false });
  });

  it.each(['//root/a.txt', '/C:/cache/log.txt'])('仅在工具结果明确给出 Linux 环境时按原路径打开 %s', (path) => {
    const phone = { ...ctx(null), mobile: true, linux: [{ id: 'a', name: 'Debian' }] };
    const [file] = toolFileRefs('local_read_file', { path }, { path, linux_id: 'a' });
    expect(file.path).toBe(path);
    expect(resolveFileMachine(file, phone)).toMatchObject({ ok: true, linuxId: 'a' });
    expect(resolveFileMachine({ ...file, linuxId: 'lost' }, phone)).toMatchObject({ ok: false });
    const [unmarked] = toolFileRefs('local_read_file', { path });
    expect(resolveFileMachine(unmarked, phone)).toMatchObject({ ok: false });
  });

  it.each(['C:/cache/log.txt', 'D:\\data\\a.txt', '\\\\host\\share\\a.txt'])(
    '即使结果带 Linux 标识也不在手机打开 Windows 路径 %s',
    (path) => {
      const [file] = toolFileRefs('local_read_file', { path }, { linux_id: 'a' });
      const phone = { ...ctx(null), mobile: true, linux: [{ id: 'a', name: 'Debian' }] };
      expect(resolveFileMachine(file, phone)).toMatchObject({ ok: false, reason: expect.stringContaining('原设备') });
    },
  );

  it.each([
    'local:C:/Users/me/a.txt',
    'local:///d:%5Cdata%5Ca.txt',
    'local:\\\\host\\share\\a.txt',
    'local://host/share/a.txt',
  ])('手机不为桌面路径 %s 复用已绑定的 Debian，也不提示选环境', (href) => {
    const file = parseFileLink(href)!;
    const phone: MachineContext = {
      ...ctx('guest'),
      mobile: true,
      linux: [{ id: 'a', name: 'Debian' }, { id: 'b', name: '工作环境' }],
      sessions: { guest: { id: 'guest', status: 'connected', configId: 'linux:a', createdAt: '' } },
    };
    expect(resolveFileMachine(file, phone)).toMatchObject({ ok: false, reason: expect.stringContaining('原设备') });
    expect(resolveFileMachine(file, { ...phone, boundSessionId: null })).toMatchObject({ ok: false });
    expect(resolveFileMachine(file, ctx(null))).toMatchObject({ ok: true, label: '本机' });
  });

  const remote = { side: 'remote' as const, host: null, path: '/tmp/a.txt' };
  it('uses the bound session when no host is given', () => {
    expect(resolveFileMachine(remote, ctx('s1'))).toMatchObject({ ok: true, sessionId: 's1' });
    expect(resolveFileMachine(remote, ctx(null))).toMatchObject({ ok: false });
    expect(resolveFileMachine(remote, ctx('s3'))).toMatchObject({ ok: false });
  });
  it('matches host by name with :n disambiguation, and never falls back to another machine', () => {
    expect(findConnectionByHost(connections, 'web')?.id).toBe('c1');
    expect(findConnectionByHost(connections, 'web:1')?.id).toBe('c2');
    expect(resolveFileMachine({ ...remote, host: 'web:1' }, ctx('s1'))).toMatchObject({ ok: true, sessionId: 's2' });
    expect(resolveFileMachine({ ...remote, host: 'db' }, ctx('s1'))).toMatchObject({ ok: false });
    expect(resolveFileMachine({ ...remote, host: 'nope' }, ctx('s1'))).toMatchObject({ ok: false });
  });
  it('本机 Linux 路径仍能自动选中唯一可用环境', () => {
    const file = parseFileLink('local:/home/me/a.txt')!;
    const phone = { ...ctx(null), mobile: true };
    expect(resolveFileMachine(file, ctx(null))).toMatchObject({ ok: true, sessionId: null });
    expect(resolveFileMachine(file, phone)).toMatchObject({ ok: false });
    expect(resolveFileMachine(file, { ...phone, linux: [{ id: 'a', name: 'Debian' }] })).toMatchObject({
      ok: true, linuxId: 'a', sessionId: null,
    });
  });
});

describe('decideOpen', () => {
  it('previews images, edits text, refuses binaries and oversized files', () => {
    expect(decideOpen('a.png', 10)).toEqual({ kind: 'preview' });
    expect(decideOpen('a.md', 10)).toEqual({ kind: 'editor' });
    expect(decideOpen('a.zip', 10).kind).toBe('refuse');
    expect(decideOpen('a.md', 1e9).kind).toBe('refuse');
    expect(decideOpen('a.md', 10, 'preview').kind).toBe('refuse');
    expect(decideOpen('a.png', 10, 'editor').kind).toBe('refuse');
  });
});

describe('inlineCodeFileRef（行内代码路径兜底）', () => {
  it('认出带常见系统顶层目录或带扩展名的绝对路径，当作对话所在服务器上的文件', () => {
    expect(inlineCodeFileRef('/opt/1panel/openresty/conf/nginx.conf')).toEqual({
      side: 'remote', host: null, path: '/opt/1panel/openresty/conf/nginx.conf', isDir: undefined,
    });
    expect(inlineCodeFileRef('/opt/1panel/db/1panel.db')?.path).toBe('/opt/1panel/db/1panel.db');
    expect(inlineCodeFileRef('/srv/app/main.go')?.path).toBe('/srv/app/main.go');
    expect(inlineCodeFileRef('/home/ubuntu/.bashrc')?.path).toBe('/home/ubuntu/.bashrc');
  });

  it('目录靠结尾斜杠或常见顶层目录认出，并带上 isDir', () => {
    expect(inlineCodeFileRef('/data/backup/wb2api-reqbody-2026-11-07/')).toEqual({
      side: 'remote', host: null, path: '/data/backup/wb2api-reqbody-2026-11-07', isDir: true,
    });
    expect(inlineCodeFileRef('/var/log/nginx')?.path).toBe('/var/log/nginx');
    expect(inlineCodeFileRef('/etc/')?.path).toBe('/etc');
  });

  it('接口路由、URL、命令片段、占位符一律不认，避免点了才发现不是文件', () => {
    for (const text of [
      '/admin/requests',
      '/admin/requests/82',
      '/internal/v1/requests/{seq}',
      'https://white.neopig.top/api/status',
      '/etc/nginx/*.conf',
      'cat /etc/hosts',
      '/path/to/$FILE',
      '--config=/etc/x.conf',
      '/etc/../root/x',
      '//server/share/a.txt',
      '/',
      '/etc',
    ]) {
      expect(inlineCodeFileRef(text), text).toBeNull();
    }
  });

  it('相对路径与 Windows 路径不猜', () => {
    expect(inlineCodeFileRef('extensions/internal/server/reqbody.go')).toBeNull();
    expect(inlineCodeFileRef('./run.sh')).toBeNull();
    expect(inlineCodeFileRef('~/notes/a.md')).toBeNull();
    expect(inlineCodeFileRef('C:/Users/x/out.csv')).toBeNull();
    expect(inlineCodeFileRef('')).toBeNull();
    expect(inlineCodeFileRef(undefined)).toBeNull();
  });
});
