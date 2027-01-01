/**
 * fileLink — 「agent 说到的某个文件」的纯逻辑（桌面 / 移动共用，唯一来源）。
 *
 * 管三件事：
 *  1. 解析 markdown 里的 `remote:` / `local:` 链接（`parseFileLink`）；
 *  2. 从工具调用参数里取出它碰过的文件（`toolFileRefs`），工具卡片据此挂路径芯片；
 *  3. 一个文件上能做哪些动作（`fileLinkActionItems`），右键菜单与手机面板共用同一份清单。
 *
 * 还包括「这台机器是哪台」的解析（`resolveFileMachine`）：链接里的 `host` 是连接名，
 * 要落到某个**在线会话**上才能操作。解析不出来就明确说原因，绝不静默落到别的机器。
 *
 * 只放纯函数：不碰 Tauri、不碰 store，方便单测；副作用在 `fileNav.ts`。
 */

import { openFileKind } from './sftpFileOpen';
import { isToolReplacement, toolSpec } from './toolCatalog';
import type { SavedConnection, Session } from './types';

// ──────────── 数据形状 ────────────

export type FileSide = 'remote' | 'local';

/** 指向一个文件 / 目录的引用。`host` 为 null = 「这个对话所在的那台机器」。 */
export interface FileRef {
  /** 本机 Android 产物有明确的环境标识，不能静默改投当前默认环境。 */
  linuxId?: string;
  side: FileSide;
  /** 连接名（可带重名消歧后缀 `:1`）；远端且省略 = 对话绑定的会话；本机恒 null。 */
  host: string | null;
  /** 绝对路径（远端为 POSIX 路径；本机沿用用户系统的写法）。 */
  path: string;
  /** 已知是目录 / 链接写了结尾斜杠（stat 之前的线索，stat 之后以 stat 为准）。 */
  isDir?: boolean;
}

// ──────────── 行内代码里的路径（兜底） ────────────

/** 常见的类 Unix 顶层目录。第一段命中它，`/xxx/yyy` 才可信是文件系统路径而不是接口路由。 */
const UNIX_ROOT_DIRS = new Set([
  'bin', 'boot', 'data', 'dev', 'etc', 'home', 'lib', 'lib64', 'media', 'mnt', 'opt', 'proc',
  'root', 'run', 'sbin', 'snap', 'srv', 'sys', 'tmp', 'usr', 'var', 'www', 'workspace', 'app',
]);

/** 路径里不该出现的字符：空白、引号、通配符、模板占位、重定向 / 管道等 —— 出现就不是单纯一个路径。 */
const NOT_A_PLAIN_PATH = /[\s"'`*?<>|;&$(){}[\]\\^!=,]/;

/**
 * agent 没按约定写 `remote:` 链接、只把路径放进行内代码时的兜底识别。
 * 宁可漏认也不误认：误认会把接口路由、命令片段渲染成一个点了却「路径不存在」的芯片。
 * 只认类 Unix 绝对路径，且满足其一：第一段是常见系统顶层目录（`/etc/…` `/data/…`），
 * 或最后一段带扩展名（`/srv/app/main.go`）。至少两段、或一段但带扩展名。
 * 相对路径无法单凭文本落到某台机器的某个目录，不在这里认（靠提示词要求补成绝对路径）；
 * Windows 路径可能在本机也可能在远端 Windows 主机，同样不猜。
 * 是否真的存在仍由点击时的 stat 确认。
 */
export function inlineCodeFileRef(text: string | null | undefined): FileRef | null {
  if (!text) return null;
  const value = text.trim();
  if (value.length < 2 || value.length > 512) return null;
  if (!value.startsWith('/') || value.startsWith('//')) return null;
  if (NOT_A_PLAIN_PATH.test(value) || /:\/\//.test(value)) return null;
  const isDir = value.endsWith('/');
  const segments = value.split('/').filter(Boolean);
  if (segments.length === 0 || segments.includes('..')) return null;
  const last = segments[segments.length - 1];
  const hasExt = /^[^.].*\.[A-Za-z0-9_-]{1,12}$/.test(last) || /^\.[^.]+$/.test(last);
  const knownRoot = UNIX_ROOT_DIRS.has(segments[0]);
  if (!(knownRoot && (segments.length >= 2 || isDir)) && !(hasExt && segments.length >= 2)) return null;
  return { side: 'remote', host: null, path: trimTrailingSeparators(value), isDir: isDir || undefined };
}

// ──────────── 链接解析 ────────────

function safeDecode(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

/** 去掉结尾分隔符（根目录 / 盘符根保留）。 */
function trimTrailingSeparators(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, '');
  if (trimmed === '') return path.startsWith('/') || path.startsWith('\\') ? '/' : path;
  if (/^[A-Za-z]:$/.test(trimmed)) return `${trimmed}/`;
  return trimmed;
}

/** 只认本机文件系统绝对路径，不能把相对缓存名或系统文档 URI 当成原件地址。 */
export function isAbsoluteLocalPath(path: unknown): path is string {
  return typeof path === 'string' && /^(?:[A-Za-z]:[\\/]|\/|\\\\)/.test(path);
}

/**
 * 解析 agent 输出里的文件链接。只认两种协议，其余（含 http）一律返回 null，
 * 由调用方走原来的外链逻辑：
 *
 *  - `remote:/abs/path`        对话所在服务器上的文件；
 *  - `remote://<连接名>/abs`   指定机器（多机场景），连接名可 percent 编码；
 *  - `local:C:/x/y` `local:/x` 运行 Marcel SSH 的这台电脑上的文件。
 *
 * href 到这里时已被 markdown 库做过一次 percent 编码（空格、中文都变成 `%XX`），
 * 所以路径、连接名都要解码；解码失败（字面量里就有孤立的 `%`）原样保留。
 */
export function parseFileLink(href: string | null | undefined): FileRef | null {
  if (!href) return null;
  const text = href.trim();
  const scheme = /^(remote|local):/i.exec(text);
  if (!scheme) return null;
  const rest = text.slice(scheme[0].length);

  if (scheme[1].toLowerCase() === 'remote') {
    let host: string | null = null;
    let rawPath: string;
    if (rest.startsWith('//')) {
      const afterSlashes = rest.slice(2);
      const slash = afterSlashes.indexOf('/');
      if (slash < 0) return null;
      const rawHost = safeDecode(afterSlashes.slice(0, slash)).trim();
      host = rawHost === '' ? null : rawHost;
      rawPath = afterSlashes.slice(slash);
    } else if (rest.startsWith('/')) {
      rawPath = rest;
    } else {
      return null;
    }
    const decoded = safeDecode(rawPath);
    if (!decoded.startsWith('/')) return null;
    return {
      side: 'remote',
      host,
      path: trimTrailingSeparators(decoded),
      isDir: decoded.length > 1 && decoded.endsWith('/') ? true : undefined,
    };
  }

  // local: `local:C:/x`、`local:/C:/x`、`local:///C:/x`、`local:/home/u/x`
  let decoded = safeDecode(rest);
  decoded = decoded.replace(/^\/{1,3}(?=[A-Za-z]:[\\/])/, '');
  if (!isAbsoluteLocalPath(decoded)) return null;
  return {
    side: 'local',
    host: null,
    path: trimTrailingSeparators(decoded),
    isDir: decoded.length > 1 && /[\\/]$/.test(decoded) ? true : undefined,
  };
}

// ──────────── 路径小工具 ────────────

/** 路径最后一段（根返回 `/`）。兼容本机的反斜杠。 */
export function fileBaseName(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, '');
  if (!trimmed) return '/';
  const idx = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
  return idx < 0 ? trimmed : trimmed.slice(idx + 1);
}

/** 所在目录。`/a/b` → `/a`，`/a` → `/`；本机盘符路径同理。 */
export function fileParentDir(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, '');
  const idx = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
  if (idx < 0) return path;
  if (idx === 0) return trimmed[0] === '\\' ? '\\' : '/';
  const parent = trimmed.slice(0, idx);
  return /^[A-Za-z]:$/.test(parent) ? `${parent}/` : parent;
}

const isWindowsPath = (p: string) => /^[A-Za-z]:[\\/]/.test(p);

/** 统一成正斜杠、去结尾分隔符（根保持 `/`）。 */
function normalizeForRelative(p: string): string {
  const slashed = p.replace(/\\/g, '/');
  const trimmed = slashed.replace(/\/+$/, '');
  return trimmed === '' && slashed.startsWith('/') ? '/' : trimmed;
}

/**
 * `path` 相对 `base` 的写法；`path` 不在 `base` 之下（或恰好就是 `base`、没有可写的相对部分）
 * 返回 null——绝不产出 `../`。`tilde` = 家目录写法：`/home/u/a/b` → `~/a/b`。
 * 分隔符不分 `/` `\`；Windows 盘符路径比较时不分大小写。
 */
export function relativePathUnder(
  path: string,
  base: string | null | undefined,
  options: { tilde?: boolean } = {},
): string | null {
  if (!base) return null;
  const target = normalizeForRelative(path);
  const root = normalizeForRelative(base);
  if (!target || !root) return null;
  const fold = isWindowsPath(target) && isWindowsPath(root);
  const eq = (a: string, b: string) => (fold ? a.toLowerCase() === b.toLowerCase() : a === b);
  if (eq(target, root)) return null;
  const prefix = root === '/' ? '/' : `${root}/`;
  if (!eq(target.slice(0, prefix.length), prefix)) return null;
  const rest = target.slice(prefix.length);
  if (!rest) return null;
  if (options.tilde) return root === '/' ? null : `~/${rest}`;
  return rest;
}

export type RelativeBaseId = 'fileManager' | 'project' | 'home';

export interface RelativeBase {
  id: RelativeBaseId;
  dir: string;
}

export interface RelativeCandidate {
  id: RelativeBaseId;
  label: string;
  /** 复制出来的文本——菜单上直接展示它。 */
  text: string;
}

const BASE_LABEL: Record<RelativeBaseId, string> = {
  fileManager: '相对文件管理当前目录',
  project: '相对项目根目录',
  home: '相对家目录',
};

/**
 * 「候选基准 → 相对路径」：只列路径确实位于该基准之下的项。顺序即菜单顺序（由近到远），
 * 不同基准恰好得到同一段文本时只留靠前的一个，免得菜单里两行一模一样。
 * 终端当前目录不在候选里：前端没有 shell 上报的 cwd（未做 OSC 7 跟踪），确定不了就不列。
 */
export function relativeCandidates(path: string, bases: ReadonlyArray<RelativeBase>): RelativeCandidate[] {
  const order: RelativeBaseId[] = ['fileManager', 'project', 'home'];
  const out: RelativeCandidate[] = [];
  const seen = new Set<string>();
  for (const id of order) {
    const base = bases.find((b) => b.id === id);
    if (!base) continue;
    const text = relativePathUnder(path, base.dir, { tilde: id === 'home' });
    if (text === null || seen.has(text)) continue;
    seen.add(text);
    out.push({ id, label: BASE_LABEL[id], text });
  }
  return out;
}

// ──────────── 动作清单 ────────────

export type FileActionId =
  | 'open'
  | 'editor'
  | 'preview'
  | 'reveal'
  | 'cd'
  | 'copyPath'
  | 'copyRelative';

export interface FileActionItem {
  id: FileActionId | 'divider';
  label: string;
  /** 菜单项下面一行小字：复制类动作在这里写出「到底会复制什么」。 */
  hint?: string;
  /** 二级菜单（复制相对路径：每项就是一个候选基准，hint 直接是复制出来的文本）。 */
  children?: RelativeCandidate[];
}

/** 这个文件的文件类型（决定能不能进编辑器 / 预览）。目录单独一类。 */
export type FileLinkKind = 'dir' | 'image' | 'text' | 'binary';

export function fileLinkKind(ref: Pick<FileRef, 'path' | 'isDir'>): FileLinkKind {
  if (ref.isDir) return 'dir';
  return openFileKind(fileBaseName(ref.path));
}

/** 左键点一下默认做什么：目录与二进制 → 在文件管理中显示，文本 → 编辑器，图片 → 预览。 */
export function defaultFileAction(ref: Pick<FileRef, 'side' | 'path' | 'isDir'>): FileActionId {
  if (ref.side === 'local') return 'reveal';
  const kind = fileLinkKind(ref);
  return kind === 'text' || kind === 'image' ? 'open' : 'reveal';
}

/**
 * 右键菜单 / 手机面板的条目。桌面与手机共用，所以「某类文件有哪些动作」只写这一处。
 *
 * 一级只放最常用的几项，保持短：打开、在编辑器 / 预览中打开（只出现适用的那一个）、
 * 在文件管理中显示、复制路径。分隔线以下是进阶项：在终端中进入所在目录、复制相对路径（二级菜单）。
 *  - 「打开」只给文本 / 图片：目录与二进制文件的「打开」就是在文件管理中显示，不重复列；
 *  - 在预览中打开：只对有预览的类型（目前是图片）；在编辑器中打开：只对能当文本编辑的文件；
 *  - 相对路径：只列路径确实位于其下的基准（见 `relativeCandidates`），一个都没有就不出现。
 *    候选里有要发请求才知道的（项目根目录），调用方可以先传已知的、解析到了再带上，菜单不必等；
 *  - 本机：没有编辑器 / 终端 / 家目录这些，只有「在文件夹中显示」与复制路径。
 *
 * `unresolved`（机器不在线）时只剩复制路径——复制不碰机器。
 * `fileManager: false`（桌面底栏当下无处可开文件管理）时，所有要借文件管理器的项都不列，
 * 免得点了没有任何反应。
 */
export function fileLinkActionItems(
  ref: Pick<FileRef, 'side' | 'path' | 'isDir'>,
  options: { relative?: RelativeCandidate[]; unresolved?: boolean; fileManager?: boolean } = {},
): FileActionItem[] {
  const kind = fileLinkKind(ref);
  const head: FileActionItem[] = [];
  const tail: FileActionItem[] = [];
  const canUseFileManager = options.fileManager !== false;

  if (!options.unresolved) {
    if (ref.side === 'local') {
      head.push({ id: 'reveal', label: '在文件夹中显示' });
    } else {
      if (canUseFileManager) {
        // 「打开」对文本就是进编辑器、对图片就是进预览，不再另列同一动作的两种叫法。
        if (kind === 'text' || kind === 'image') head.push({ id: 'open', label: '打开' });
        head.push({ id: 'reveal', label: '在文件管理中显示' });
      }
      tail.push({ id: 'cd', label: kind === 'dir' ? '在终端中进入该目录' : '在终端中进入所在目录' });
    }
  }
  head.push({
    id: 'copyPath',
    label: '复制路径',
    hint: ref.path,
  });
  if (options.relative && options.relative.length > 0) {
    tail.push({ id: 'copyRelative', label: '复制相对路径', children: options.relative });
  }
  return tail.length > 0 ? [...head, { id: 'divider', label: '' }, ...tail] : head;
}

// ──────────── 工具调用里的文件 ────────────

function stringArg(args: Record<string, unknown> | undefined, key: string): string | null {
  const value = args?.[key];
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null;
}

/** 参数里的路径 → 引用（远端必须是绝对路径；本机接受盘符 / `/` / UNC）。 */
function refFrom(side: FileSide, host: string | null, rawPath: string | null): FileRef | null {
  if (!rawPath) return null;
  if (side === 'remote' && !rawPath.startsWith('/')) return null;
  if (side === 'local' && !isAbsoluteLocalPath(rawPath)) return null;
  return {
    side,
    host: side === 'remote' ? host : null,
    path: trimTrailingSeparators(rawPath),
    isDir: rawPath.length > 1 && /[\\/]$/.test(rawPath) ? true : undefined,
  };
}

/**
 * 一次工具调用碰到的文件。路径与机器都由**结构化参数**给出，不依赖 markdown 约定：
 *  - `read/write/edit_file`：远端 `path`（可带 `host`）；`local_*` 同名工具：本机 `path`；
 *  - `upload_file` / `download_file`：服务器侧 `remote_path`（可带 `host`）与本机侧 `local_path`。
 *
 * 判远端 / 本机看**工具名**，不看参数（参数是模型写的）。
 */
export function toolFileRefs(
  toolName: string,
  args: Record<string, unknown> | undefined,
  result?: Record<string, unknown>,
): FileRef[] {
  // 查询插件可能从索引、快照等自有来源返回内容，参数不能当成当前服务器上的文件。
  if (isToolReplacement(toolName, result)) return [];
  const local = (key: string) => {
    if (result?.from_picker === true) return null;
    const ref = refFrom('local', null, stringArg(result, key) || stringArg(args, key));
    const id = stringArg(result, 'linux_id');
    return ref && id ? { ...ref, linuxId: id } : ref;
  };
  const host = stringArg(args, 'host');
  const refs: (FileRef | null)[] = [];
  switch (toolName) {
    case 'view_image':
    case 'read_file':
    case 'write_file':
    case 'edit_file':
      refs.push(refFrom('remote', host, stringArg(args, 'path')));
      break;
    case 'local_read_file':
    case 'local_write_file':
    case 'local_edit_file':
      refs.push(local('path'));
      break;
    default:
      if (toolSpec(toolName)?.transfer) {
        refs.push(
          refFrom('remote', host, stringArg(result, 'remote_path') || stringArg(args, 'remote_path')),
        );
        refs.push(local('local_path'));
      }
      break;
  }
  return refs.filter((r): r is FileRef => r !== null);
}

// ──────────── 机器解析 ────────────

export type MachineResolution =
  | { ok: true; sessionId: string | null; label: string; linuxId?: string }
  | { ok: false; reason: string };

export interface MachineContext {
  /** 当前对话所绑定的会话（没有 = null）。 */
  boundSessionId: string | null;
  sessions: Record<string, Pick<Session, 'id' | 'status' | 'configId' | 'createdAt'>>;
  connections: ReadonlyArray<Pick<SavedConnection, 'id' | 'name'>>;
  /** 手机的本机路径仅能交给本机 Linux 环境。 */
  mobile?: boolean;
  linux?: ReadonlyArray<{ id: string; name: string }>;
}

/** 与后端 `multi_host::resolve_connection` 同口径：裸名 = 同名第 0 个，`名:i` = 第 i 个。 */
export function findConnectionByHost(
  connections: ReadonlyArray<Pick<SavedConnection, 'id' | 'name'>>,
  host: string,
): Pick<SavedConnection, 'id' | 'name'> | null {
  const byId = connections.find((c) => c.id === host);
  if (byId) return byId;
  const sameName = (name: string) => connections.filter((c) => c.name === name);
  const exact = sameName(host);
  if (exact.length > 0) return exact[0];
  const m = /^(.*):(\d+)$/.exec(host);
  if (m) return sameName(m[1])[Number(m[2])] ?? null;
  return null;
}

/**
 * 把引用落到一个**在线会话**上。解析不出来给出人话原因（做成禁用链接的 tooltip）：
 * 机器不对就是不对，绝不退而求其次去别的机器上打开同一个路径。
 */
export function resolveFileMachine(ref: FileRef, ctx: MachineContext): MachineResolution {
  if (ref.side === 'local') {
    // 工具结果明确标出 Linux 环境时，//root 和 /C:/cache 都可以是合法的 Linux 目录。
    // 裸盘符和反斜杠 UNC 不以 / 开头，即使带环境标识也不能交给 Debian。
    const knownLinuxPath = ref.linuxId && ref.path.startsWith('/');
    if (ctx.mobile && !knownLinuxPath && /^(?:\/*[A-Za-z]:[\\/]|\\\\|\/\/[^/])/.test(ref.path))
      return { ok: false, reason: '这是 Windows 本机路径，请在原设备上打开' };
    if (ref.linuxId && !ctx.mobile)
      return { ok: false, reason: '这是手机上本机 Linux 的文件，请在原设备上打开' };
    if (ctx.mobile && (ref.linuxId || ctx.linux?.length)) {
      const bound = ctx.boundSessionId ? ctx.sessions[ctx.boundSessionId] : undefined;
      const id =
        ref.linuxId || (bound?.configId?.startsWith('linux:') ? bound.configId.slice(6) : undefined);
      const env = id
        ? ctx.linux?.find((e) => e.id === id)
        : ctx.linux?.length === 1
          ? ctx.linux[0]
          : undefined;
      if (!env)
        return id
          ? { ok: false, reason: '原来的本机 Linux 环境已移除或暂不可用' }
          : { ok: true, sessionId: null, label: '选择本机 Linux' };
      const same = (s: typeof bound) =>
        !!s && s.configId === 'linux:' + env.id && s.status === 'connected';
      const live = same(bound) ? bound : Object.values(ctx.sessions).find(same);
      return { ok: true, sessionId: live?.id ?? null, label: env.name, linuxId: env.id };
    }
    return ctx.mobile
      ? { ok: false, reason: '这是运行 Marcel SSH 那台电脑上的路径，手机上无法打开' }
      : { ok: true, sessionId: null, label: '本机' };
  }

  const bound = ctx.boundSessionId ? ctx.sessions[ctx.boundSessionId] : undefined;
  const connectionName = (configId: string | undefined) =>
    ctx.linux?.find((e) => 'linux:' + e.id === configId)?.name ??
    ctx.connections.find((c) => c.id === configId)?.name ??
    '当前服务器';

  if (!ref.host) {
    if (!bound) return { ok: false, reason: '这个对话没有关联的服务器会话，无法打开服务器上的文件' };
    if (bound.status !== 'connected') return { ok: false, reason: '服务器连接已断开，重新连接后才能打开' };
    return { ok: true, sessionId: bound.id, label: connectionName(bound.configId) };
  }

  const conn = findConnectionByHost(ctx.connections, ref.host);
  if (!conn) return { ok: false, reason: `找不到名为「${ref.host}」的服务器连接` };
  if (bound && bound.configId === conn.id && bound.status === 'connected') {
    return { ok: true, sessionId: bound.id, label: conn.name };
  }
  const live = Object.values(ctx.sessions)
    .filter((s) => s.configId === conn.id && s.status === 'connected')
    .sort((a, b) => b.createdAt.localeCompare(a.createdAt))[0];
  if (!live) return { ok: false, reason: `「${conn.name}」当前没有在线的会话，先连接它再打开` };
  return { ok: true, sessionId: live.id, label: conn.name };
}
