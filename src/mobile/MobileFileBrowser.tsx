import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Virtualizer } from 'virtua';
import {
  ArrowUp,
  Check,
  ChevronRight,
  Eye,
  EyeOff,
  Folder,
  Loader2,
  RefreshCw,
} from 'lucide-react';
import { getErrorMessage } from '@/lib/errors';
import { formatSize } from '@/lib/sftp-helpers';
import { useFileOrder } from '@/hooks/useFileOrder';
import type { FileOrderEntry } from '@/lib/sftpFileOpen';
import { resolveHomeFallback } from '@/lib/sftpHomeFallback';
import { openLinuxFile } from './openLinuxFile';
import { phoneFolders, sftpListDir, type LinuxEnvironment, type PhoneFolder } from '@/lib/tauri';
import type { PeerEndpoint, TransferEndpoint } from '@/lib/transferStatus';
import type { SftpFileEntry } from '@/lib/types';
import { isLinuxMount, joinRemotePath, parentPath } from './filesUi';
import FileEntryIcon from './FileEntryIcon';
import MobilePathBar from './MobilePathBar';
import MobileSheet from './ui/MobileSheet';

export type FileLocation =
  | { kind: 'linux'; env: LinuxEnvironment }
  | { kind: 'peer'; peer: PeerEndpoint }
  | { kind: 'phone'; folder: PhoneFolder };

export type TransferSelection = TransferEndpoint & {
  path: string;
  name: string;
};
type Props = {
  location: FileLocation;
  sessionId: string;
  initialPath?: string;
  onClose: () => void;
} & (
  | { mode: 'directory'; onDirectory: (path: string) => void }
  | { mode: 'open'; onPick: (file: TransferSelection) => void; copyTo?: string }
  | {
      mode: 'save';
      onPick: (file: TransferSelection) => void;
      defaultName: string;
    }
);

type Item = FileOrderEntry & {
  id: string;
  sftp?: SftpFileEntry;
};
type Listing = { entries: Item[]; writable: boolean };
const row =
  'pressable flex min-h-12 w-full items-center gap-3 px-4 py-3 text-left text-body text-fg active:bg-state-soft disabled:opacity-45';

async function list(
  kind: FileLocation['kind'],
  id: string,
  sessionId: string,
  path: string,
  entry?: string,
): Promise<Listing> {
  if (kind === 'phone') {
    const result = await phoneFolders({
      op: 'children',
      id,
      entry,
    });
    return {
      ...result,
      entries: result.entries.map((item) => ({ ...item, is_dir: item.directory })),
    };
  }
  const files =
    kind === 'peer' ? await sftpListDir(id, path) : await sftpListDir(sessionId, path, id);
  return {
    writable: true,
    entries: files
      .filter((e) => e.name !== '.' && e.name !== '..' && (e.is_dir || e.is_file))
      .map((e) => ({ ...e, id: e.name, sftp: e })),
  };
}

/** 手机目录仅按授权返回的 ID 逐级进入。显示名和面包屑都不能拼成一个访问路径。 */
export default function MobileFileBrowser(props: Props) {
  const { location, sessionId, onClose, mode } = props;
  const phone = location.kind === 'phone';
  const title = phone
    ? location.folder.name
    : location.kind === 'peer'
      ? location.peer.peerName
      : location.env.name;
  const [path, setPath] = useState(
    props.initialPath ?? (location.kind === 'linux' ? '/root' : '/'),
  );
  const [stack, setStack] = useState<Item[]>([]);
  const [loaded, setListing] = useState<Listing & { key: string }>();
  const [error, setError] = useState('');
  const [hidden, setHidden] = useState(false);
  const [name, setName] = useState(props.mode === 'save' ? props.defaultName : '');
  const [reload, setReload] = useState(0);
  const [busy, setBusy] = useState(false);
  const submitted = useRef(false);
  const first = useRef(true);
  const entry = stack[stack.length - 1]?.id;
  const id = phone
    ? location.folder.id
    : location.kind === 'peer'
      ? location.peer.peerId
      : location.env.id;
  const guest = mode === 'directory' && location.kind === 'linux' ? location.env : undefined;
  const outsideGuest = !!guest && isLinuxMount(guest, path);
  const key = JSON.stringify([location.kind, id, sessionId, path, entry, reload]);
  const listing = !outsideGuest && loaded?.key === key ? loaded : undefined;

  useEffect(() => {
    let stale = false;
    setError('');
    setListing(undefined);
    if (outsideGuest) {
      setError('这是挂载目录，请选择保存在 Debian 里的文件夹');
      return;
    }
    void list(location.kind, id, sessionId, path, entry)
      .then((items) => {
        if (stale) return;
        first.current = false;
        setListing({ ...items, key });
      })
      .catch(async (err) => {
        if (stale) return;
        if (location.kind === 'peer' && first.current) {
          const home = await resolveHomeFallback(id, path);
          if (stale) return;
          first.current = false;
          if (home) {
            setPath(home);
            return;
          }
        }
        setError(getErrorMessage(err));
      });
    return () => {
      stale = true;
    };
  }, [location.kind, id, path, entry, sessionId, key, outsideGuest]);

  const navigate = (next: string) => {
    if (next !== path) {
      setListing(undefined);
      setPath(next);
    }
  };
  const phoneNavigate = (next: Item[]) => {
    setListing(undefined);
    setStack(next);
  };
  async function choose(item?: Item, view = false) {
    if (submitted.current || props.mode === 'directory' || !listing || !order.ready) return;
    const fileName = item?.name ?? name;
    if (location.kind !== 'phone' && !view) {
      const endpoint =
        location.kind === 'peer' ? location.peer : { linuxId: location.env.id, linuxName: title };
      props.onPick({
        ...endpoint,
        path: joinRemotePath(path, fileName),
        name: fileName,
      });
      return;
    }
    submitted.current = true;
    setBusy(true);
    setError('');
    try {
      if (view && item) {
        if (location.kind === 'linux') await openLinuxFile(id, path, item.name);
        else if (phone) await phoneFolders({ op: 'view', id, entry: item.id });
        return;
      }
      if (!phone) return;
      const file = item
        ? await phoneFolders({ op: 'select', id, entry: item.id })
        : await phoneFolders({ op: 'create', id, entry, name });
      props.onPick({ phoneFolder: title, path: file.uri, name: file.name });
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      submitted.current = false;
      setBusy(false);
    }
  }
  const candidates = useMemo(() => {
    if (!listing || mode !== 'directory') return listing?.entries;
    return listing.entries.filter((e) => e.is_dir && !e.sftp?.is_symlink &&
      (!guest || !isLinuxMount(guest, joinRemotePath(path, e.name))));
  }, [guest, listing, mode, path]);
  const order = useFileOrder(candidates, hidden, { source: listing });
  const visible = order.ready ? order.entries : undefined;

  // 文件名可以换行。让 virtua 逐行测量，直接使用 MobileSheet 的滚动区，
  // 路径栏、提示和重试按钮随内容滚动，字号或提示高度改变也计入起点。
  const virtual = !!visible && visible.length > 120 && typeof ResizeObserver !== 'undefined';
  const header = useRef<HTMLDivElement>(null);
  const [margin, setMargin] = useState(0);
  useLayoutEffect(() => {
    const node = header.current;
    if (!virtual || !node) return;
    const measure = () => setMargin(node.getBoundingClientRect().height);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [virtual]);

  // 滚走的焦点不能丢，Tab 和反向 Tab 仍从真实首尾进入，并能走到相邻文件。
  // 保存时只有目录能获焦，插件排序后目录可能并不相邻。同名检查仍查包含隐藏项的原始列表。
  // blur 在相邻按钮 focus 之前触发，不能在这两者之间把下一行卸载。
  const [focused, setFocused] = useState<number | null>(null);
  const enabled = useMemo(() => {
    if (!virtual || mode !== 'save') return;
    return visible.flatMap((item, index) => item.is_dir ? [index] : []);
  }, [mode, virtual, visible]);
  const last = (enabled?.length ?? visible?.length ?? 0) - 1;
  const keepMounted = [0, last];
  if (focused !== null) {
    const index = enabled ? enabled.indexOf(focused) : focused;
    keepMounted.push(index - 1, index, index + 1);
  }

  const renderItem = (e: Item, index: number) => (
    <div
      key={e.id}
      // virtua 滚动时在容器上禁用了点击，文件选择器刚划停也要能马上点。
      className="pointer-events-auto flex items-center"
      onFocus={virtual ? () => setFocused(index) : undefined}
    >
      <button
        type="button"
        className={`${row} min-w-0 flex-1`}
        disabled={busy || (mode === 'save' && !e.is_dir)}
        onClick={() =>
          e.is_dir
            ? phone
              ? phoneNavigate([...stack, e])
              : navigate(joinRemotePath(path, e.name))
            : void choose(e)
        }
      >
        {e.is_dir ? (
          <Folder size={18} className="shrink-0 text-indigo-400" />
        ) : (
          <FileEntryIcon
            entry={
              e.sftp ?? {
                name: e.name,
                is_dir: false,
                is_file: true,
                is_symlink: false,
                size: e.size ?? 0,
                mode: 0,
              }
            }
          />
        )}
        <span className="min-w-0 flex-1 break-all">{e.name}</span>
        {e.is_dir ? (
          <ChevronRight size={15} className="shrink-0 text-fg-tertiary" />
        ) : (
          e.size != null && (
            <span className="text-caption text-fg-tertiary">{formatSize(e.size)}</span>
          )
        )}
      </button>
      {(phone || (location.kind === 'linux' && !e.sftp?.is_symlink)) && mode === 'open' && !e.is_dir && (
        <button
          type="button"
          disabled={busy}
          className="pressable hit-area mr-3 rounded-lg bg-fill px-2.5 py-1.5 text-caption text-fg"
          aria-label={`${phone ? '打开' : '用其他应用打开'} ${e.name}`}
          onClick={() => void choose(e, true)}
        >
          {phone ? '打开' : '用其他应用打开'}
        </button>
      )}
    </div>
  );
  const conflict = mode === 'save' && listing?.entries.some((e) => e.name === name);
  const invalid =
    !name.trim() || /[/\\]/.test(name) || name.includes('\0') || name === '.' || name === '..';
  const readOnly = mode === 'save' && listing && !listing.writable;
  return (
    <MobileSheet
      open
      title={title}
      onClose={onClose}
      dismissible={!busy}
      footer={
        props.mode !== 'open' && (
          <div className="space-y-2">
            {mode === 'save' && (
              <>
                <input
                  className="field w-full"
                  value={name}
                  aria-label="保存为"
                  onChange={(e) => setName(e.target.value)}
                  disabled={busy}
                  spellCheck={false}
                />
                {readOnly ? (
                  <p className="text-caption text-amber-400">当前文件夹只读，请选择其他位置</p>
                ) : conflict ? (
                  <p className="text-caption text-amber-400">已有同名文件，请改个名字</p>
                ) : (
                  invalid && <p className="text-caption text-amber-400">请输入有效的文件名</p>
                )}
              </>
            )}
            <button
              type="button"
              disabled={
                busy ||
                outsideGuest ||
                !order.ready ||
                (mode === 'save' && (invalid || conflict || readOnly))
              }
              onClick={() => (props.mode === 'directory' ? props.onDirectory(path) : void choose())}
              className="pressable flex w-full items-center justify-center gap-1 rounded-xl bg-indigo-600 py-3 text-body font-medium text-white disabled:opacity-40"
            >
              <Check size={17} />
              {mode === 'directory' ? '选择这个文件夹' : '保存到这里'}
            </button>
          </div>
        )
      }
    >
      <div ref={header} className={virtual ? undefined : 'min-h-52 pb-3'}>
        <div className="flex items-center gap-1 px-3 pb-2">
          <button
            type="button"
            className="hit-area p-2 disabled:opacity-35"
            aria-label="上级目录"
            disabled={busy || (phone ? stack.length === 0 : path === '/')}
            onClick={() => (phone ? phoneNavigate(stack.slice(0, -1)) : navigate(parentPath(path)))}
          >
            <ArrowUp size={17} />
          </button>
          {phone ? (
            <span className="min-w-0 flex-1 truncate text-meta text-fg-secondary" dir="auto">
              {[title, ...stack.map((e) => e.name)].join(' › ')}
            </span>
          ) : (
            <MobilePathBar currentPath={path} onNavigate={navigate} />
          )}
          <button
            type="button"
            className="hit-area p-2 text-fg-secondary"
            disabled={busy}
            aria-label="刷新目录"
            onClick={() => setReload((v) => v + 1)}
          >
            <RefreshCw size={16} />
          </button>
          <button
            type="button"
            className="hit-area p-2 text-fg-secondary"
            aria-label={hidden ? '隐藏点文件' : '显示点文件'}
            onClick={() => setHidden(!hidden)}
          >
            {hidden ? <EyeOff size={17} /> : <Eye size={17} />}
          </button>
        </div>
        {props.mode === 'open' && props.copyTo && (
          <p className="break-all px-4 pb-2 text-meta text-fg-secondary">
            点文件复制到 {props.copyTo}
          </p>
        )}
        {(order.error || error) && (
          <div role="alert" className="p-4 text-meta text-red-400">
            {order.error || error}
            <button
              type="button"
              className="ml-2 text-indigo-400"
              onClick={order.error ? order.retry : () => setReload((v) => v + 1)}
            >
              重试
            </button>
          </div>
        )}
        {(!listing || order.pending) && !error && (
          <Loader2 className="mx-auto my-8 animate-spin text-indigo-400" aria-label="读取中" />
        )}
        {visible?.length === 0 && (
          <div className="p-4 text-center text-meta text-fg-tertiary">
            {mode === 'directory' ? '没有可见的子文件夹' : '没有可见文件'}
          </div>
        )}
        {!virtual && visible?.map(renderItem)}
      </div>
      {virtual && (
        <>
          <Virtualizer
            data={visible}
            startMargin={margin}
            bufferSize={600}
            keepMounted={keepMounted.filter((index) => index >= 0 && index <= last).map((index) => enabled?.[index] ?? index)}
          >
            {renderItem}
          </Virtualizer>
          <div className="h-3" />
        </>
      )}
    </MobileSheet>
  );
}
