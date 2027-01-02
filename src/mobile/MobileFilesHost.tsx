import MobileTransferPicker from './MobileTransferPicker';
import { useMobileFileTransfer } from './useMobileFileTransfer';
import MobileLinuxSharing from './MobileLinuxSharing';
import { TransferCenterButton } from './MobileTransferCenter';
import { useFileRefresh } from './useFileRefresh';
import { useFileOrder } from '@/hooks/useFileOrder';
import { useLinuxStore, availableLinux, linuxReconnectIssue } from '@/stores/linuxStore';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { copyText } from '@/lib/copyText';
import { ArrowLeft, Loader2, MoreVertical, Eye, EyeOff, RefreshCw, Plus as AddFileIcon, Upload as UploadIcon, ListChecks } from 'lucide-react';
import FileEntryIcon from './FileEntryIcon';
import MobileCompressSheet from './MobileCompressSheet';
import MobileFileEditor from './MobileFileEditor';
import MobileImageViewer from './MobileImageViewer';
import MobilePathBar from './MobilePathBar';
import MobileSheet from './ui/MobileSheet';
import { useFileClipboardStore } from '@/stores/fileClipboardStore';
import {
  clipboardLabel,
  pasteBlockedReason,
  pasteClipboard,
  pasteProgressText,
  renamedNotice,
} from '@/lib/filePaste';
import { useTransferStore, selectActiveOf } from '@/stores/transferStore';
import { cancelTransfer } from '@/stores/transferScheduler';
import { archiveStem, isArchiveFile } from '@/lib/constants';
import {
  sftpExtractArchive,
  sftpListDir,
  sftpMkdir,
  sftpRemove,
  sftpRemoveViaShell,
  sftpRename,
  sftpCreateFile,
} from '@/lib/tauri';
import type { SftpFileEntry } from '@/lib/types';
import {
  getErrorMessage,
} from '@/lib/sftp-helpers';
import { decideOpen, type OpenIntent } from '@/lib/sftpFileOpen';
import { openLinuxFile } from './openLinuxFile';
import FileEntryRows, { type FileEntryRowsHandle } from '@/components/sftp/FileEntryRows';
import { SftpPluginMenu } from '@/components/sftp/SftpPluginSlots';
import { useSftpPluginHost } from '@/components/sftp/useSftpPluginHost';
import { cdInTerminal } from '@/stores/fileNav';
import { useFileNavStore } from '@/stores/fileNavStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { isDebugSession } from '@/lib/debugServer';
import { loadRememberedPath, rememberPath } from '@/lib/fileManagerPathMemory';
import { resolveHomeFallback } from '@/lib/sftpHomeFallback';
import { requestMobileTab, type MobileTabId } from '@/lib/mobileTabs';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import {
  batchDeleteProgressText,
  canOpenEntry,
  canQuickDelete,
  entrySubtitle,
  filesEmptyStateReason,
  filesListLoadingMode,
  joinRemotePath,
  latestTransferCompletion,
  isFilePeer,
  isLinuxMount,
  latestTransferFailure,
  parentPath,
  resolveFilesSessionIds,
  shouldPersistFileManagerPath,
  soleSelectedEntry,
  toggleSelectionName,
  transferCompletionNotice,
  transferProgressPercent,
  TRANSFER_COMPLETION_BANNER_MS,
  TRANSFER_COMPLETION_FRESH_MS,
  latestFailureItem,
  latestCompletionItem,
  type FilesEmptyStateReason,
  type TransferCompletionInfo,
} from './filesUi';
import { registerBackHandler } from '@/lib/backHandler';
import { peekBackPreview } from './backPreview';
import { activateMobileSession, requestMobileReconnect, useMobileSessions } from './mobileSessions';
import MobileSessionSwitcher, { SessionCountButton } from './MobileSessionSwitcher';
import { canReconnectSession, sessionTitle, sessionStatusLabel } from './sessionUi';

interface MobileFilesHostProps {
  /** When false, host stays mounted but hidden (tab keep-alive). */
  visible?: boolean;
  sessionKey?: string;
  onFileSession?: (id: string) => void;
  returnToSession?: string;
}

type OpenTarget = { path: string; name: string; size: number };

const EMPTY_STATE_COPY: Record<
  Exclude<FilesEmptyStateReason, 'ready'>,
  { title: string; body: string }
> = {
  'no-session': {
    title: '未选择会话',
    body: '请先在终端页打开会话。',
  },
  connecting: {
    title: '正在连接…',
    body: '连接完成后可浏览文件。',
  },
  disconnected: {
    title: '连接已断开',
    body: '重新连接后可继续浏览文件。',
  },
  error: {
    title: '连接失败',
    body: '请在终端页检查连接后重试。',
  },
};

export default function MobileFilesHost({
  visible = true,
  sessionKey,
  onFileSession,
  returnToSession,
}: MobileFilesHostProps) {
  const activeSession = useSessionStore((s) => {
    const id = sessionKey ?? s.activeSessionId;
    return id && !isDebugSession(id) ? (s.sessions[id] ?? null) : null;
  });
  const connections = useConnectionStore((s) => s.connections);
  const privacyMode = usePrivacyMode();
  const rowsRef = useRef<FileEntryRowsHandle>(null);
  const listScrollTop = useRef(0);
  const tab = useMobileSessions((s) => (activeSession ? s.deck.tabs[activeSession.id] : undefined));
  const ids = resolveFilesSessionIds(activeSession);
  const emptyReason = filesEmptyStateReason(activeSession);
  const settingsLoaded = useSettingsStore((s) => s.loaded);
  const showHidden = useSettingsStore(
    (s) => s.settings.fileManagerShowHidden ?? false,
  );
  const keepAliveEnabled = useSettingsStore(
    (s) => s.settings.mobileBackgroundSettings.keepAliveEnabled,
  );
  const updateSettings = useSettingsStore((s) => s.update);

  const sessionId = ids?.sessionId ?? '';
  const bindingKey = ids ? `${ids.sessionId}:${ids.connectionKey ?? ''}` : null;

  const [currentPath, setCurrentPath] = useState('/');
  const initialPathRef = useRef<string | null>(null);
  const homeTriedRef = useRef(false);
  const [pathReady, setPathReady] = useState(false);
  const [directory, setDirectory] = useState<{ binding: string; path: string; entries: SftpFileEntry[] }>();
  const [revealTarget, setRevealTarget] = useState<{ dir: string; name: string } | null>(null);
  /**
   * 当前焦点条目（agent 链接「在文件管理中显示」定位到的那一行，持久单选高亮）。与选择模式的勾选
   * 是两回事：定位只是把这行标出来，不进入批量选择。点别的行 / 点空白 / 换目录时清掉。
   */
  const [focusedName, setFocusedName] = useState<string | null>(null);
  /**
   * 这次定位是从哪个页签来的（agent 对话等）。有值时列表下方出现「← 返回对话」，返回键也先回去
   * ——「我在哪、怎么回去」要一直答得上。用户自己操作文件页（换目录、点开文件）、离开文件页即清掉。
   */
  const [returnTrip, setReturnTrip] = useState<{ tab: MobileTabId; name: string } | null>(null);
  /** 编辑器 / 预览是从哪个页签点开的：关闭时直接回那里，而不是停在文件页。 */
  const fileReturnRef = useRef<MobileTabId | null>(null);
  const returnSession = useRef<string>();
  const origin = useSessionStore((s) =>
    returnTrip && returnSession.current ? s.sessions[returnSession.current] : undefined,
  );
  const originTab = useMobileSessions((s) => (origin ? s.deck.tabs[origin.id] : undefined));
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showNewMenu, setShowNewMenu] = useState(false);
  const [showNewFolder, setShowNewFolder] = useState(false);
  const [newFolderName, setNewFolderName] = useState('');
  const [showNewFile, setShowNewFile] = useState(false);
  const [newFileName, setNewFileName] = useState('');
  const [newFileError, setNewFileError] = useState<string | null>(null);
  // 单个条目的操作面板（行尾「⋯」打开）。操作入口不再是点一下后插到列表上方的
  // 操作条：那条一出现就把整张列表顶下去，第二下点按落到别的文件上。
  // actionEntry 在面板收起后保留，退出动画期间面板内容不能先一步消失。
  const [actionEntry, setActionEntry] = useState<SftpFileEntry | null>(null);
  const [actionOpen, setActionOpen] = useState(false);
  const actionDecision = actionEntry && canOpenEntry(actionEntry)
    ? decideOpen(actionEntry.name, actionEntry.size, 'auto', '')
    : null;
  const showActions = useCallback((entry: SftpFileEntry) => {
    setActionEntry(entry);
    setActionOpen(true);
  }, []);
  // 选择模式（多选）：进入时收起单项操作面板
  const [selectMode, setSelectMode] = useState(false);
  const [multiSelected, setMultiSelected] = useState<Set<string>>(new Set());
  // 删除确认支持批量（对齐桌面 deleteConfirm: SftpFileEntry[]）
  const [deleteConfirm, setDeleteConfirm] = useState<SftpFileEntry[]>([]);
  // 删除/解压等长操作的进度提示条
  const [opStatus, setOpStatus] = useState<string | null>(null);
  const clipboard = useFileClipboardStore((s) => s.clipboard);
  const [pasteNotice, setPasteNotice] = useState<string | null>(null);
  const pasteBlocked = pasteBlockedReason(clipboard, sessionId);
  const [extractEntry, setExtractEntry] = useState<SftpFileEntry | null>(null);
  // 压缩中必须保留进度和取消入口，固定打开时的完整源路径，不随目录回退改写。
  const [compressDir, setCompressDir] = useState<string | null>(null);
  const [renameEntry, setRenameEntry] = useState<SftpFileEntry | null>(null);
  const [renameValue, setRenameValue] = useState('');
  const [previewFile, setPreviewFile] = useState<OpenTarget | null>(null);
  const [editorFile, setEditorFile] = useState<OpenTarget | null>(null);
  // 传输成功提示（短暂可见 + 可复制路径）；null = 不显示
  const [completion, setCompletion] = useState<TransferCompletionInfo | null>(
    null,
  );
  const loadSeqRef = useRef(0);
  const pathInitKeyRef = useRef<string | null>(null);

  const connectionKey = ids?.connectionKey ?? null;

  // Restore remembered path only after settings loaded (avoid wiping with default "/").
  useEffect(() => {
    if (!bindingKey || !sessionId) {
      if (!activeSession || !sessionKey) pathInitKeyRef.current = null;
      setPathReady(false);
      return;
    }
    if (!visible && !pathInitKeyRef.current) return;
    if (!settingsLoaded) {
      setPathReady(false);
      return;
    }
    if (pathInitKeyRef.current === bindingKey) {
      setPathReady(true);
      return;
    }
    pathInitKeyRef.current = bindingKey;
    const remembered = loadRememberedPath(
      connectionKey,
      useSettingsStore.getState().settings,
    );
    setCurrentPath(remembered);
    // 起始目录读不了就改去家目录，每次（重新）绑定会话只兜一次。
    initialPathRef.current = remembered;
    homeTriedRef.current = false;
    setPathReady(true);
    setError(null);
  }, [bindingKey, sessionId, connectionKey, settingsLoaded, visible, sessionKey, activeSession]);

  // Persist path memory (mirrors FileManagerPanel); only after restore + settings loaded.
  // 走 localStorage 而不是 settings.update：每切一次目录就整份落盘 + 广播设置变更
  // 太重，见 lib/fileManagerPathMemory.ts。
  useEffect(() => {
    if (
      !shouldPersistFileManagerPath({
        settingsLoaded,
        pathReady,
        connectionKey,
      }) ||
      !connectionKey
    ) {
      return;
    }
    rememberPath(connectionKey, currentPath);
  }, [settingsLoaded, pathReady, connectionKey, currentPath]);

  // 最新目录的镜像。上传/下载完成回调捕获的是**发起那一刻**的 currentPath：
  // 用户若在传输期间切走目录，那次刷新会在之后落地、把新目录的列表覆盖掉
  // （路径栏与表格对不上，后续删除/重命名还会按新目录拼路径）。三处校验：
  // 发起前、await 之后、finally —— 目录已经不是它，结果一律作废。
  const currentPathRef = useRef(currentPath);
  currentPathRef.current = currentPath;
  const currentBindingRef = useRef(bindingKey);
  currentBindingRef.current = bindingKey;

  const loadDirectory = useCallback(
    async (path: string) => {
      if (!sessionId || !bindingKey || bindingKey !== currentBindingRef.current || path !== currentPathRef.current) return;
      const seq = ++loadSeqRef.current;
      const current = () => seq === loadSeqRef.current && bindingKey === currentBindingRef.current && path === currentPathRef.current;
      setLoading(true);
      setError(null);
      try {
        const items = await sftpListDir(sessionId, path);
        if (!current()) return;
        setDirectory({ binding: bindingKey, path, entries: items });
      } catch (err) {
        if (!current()) return;
        if (path === initialPathRef.current && !homeTriedRef.current) {
          homeTriedRef.current = true;
          const home = await resolveHomeFallback(sessionId, path);
          if (!current()) return;
          if (home) {
            initialPathRef.current = home;
            setCurrentPath(home);
            return;
          }
        }
        setDirectory(undefined);
        setError(`加载失败：${getErrorMessage(err)}`);
      } finally {
        if (current()) setLoading(false);
      }
    },
    [sessionId, bindingKey],
  );

  useLayoutEffect(() => {
    setCompressDir(null);
  }, [bindingKey]);

  // 包括传输刷新失败后自动回家目录。按当前路径拼接的操作不能带进新位置，
  // 即使新目录里存在同名项，也要等用户重新选择。
  useLayoutEffect(() => {
    listScrollTop.current = 0;
    setActionOpen(false);
    setActionEntry(null);
    setDeleteConfirm([]);
    setRenameEntry(null);
    setExtractEntry(null);
    setSelectMode(false);
    setMultiSelected(new Set());
    setFocusedName(null);
  }, [bindingKey, currentPath]);

  useEffect(() => {
    // 断开时保留失败提示；重新绑定会话时由路径恢复分支清空。
    if (!sessionId) setDirectory(undefined);
    else if (pathReady) void loadDirectory(currentPath);
  }, [sessionId, pathReady, currentPath, loadDirectory]);

  useFileRefresh(pathReady ? sessionId : '', activeSession?.linuxId, currentPath, visible, loadDirectory);

  // 仅同一位置的刷新可保留旧行，切换路径或会话后不能再把旧名称拼到新路径。
  const listing = pathReady && directory?.binding === bindingKey && directory.path === currentPath ? directory : undefined;
  const order = useFileOrder(listing?.entries, showHidden, { active: visible, source: listing });
  const filteredEntries = order.entries;
  // 重排时卸载旧行，加载占位导致的滚动回顶不能覆盖最后一次有效位置。
  const restoreListScroll = useCallback((node: HTMLDivElement | null) => {
    if (!node || !order.ready || node.scrollTop === listScrollTop.current) return;
    node.scrollTop = listScrollTop.current;
    // 子列表在外层 ref 挂载前已按顶部测量了第一屏，绘制前同步它的虚拟窗口。
    node.dispatchEvent(new Event('scroll'));
  }, [order.ready]);
  const loadedPath = order.ready ? currentPath : null;
  useEffect(() => {
    if (actionEntry && !filteredEntries.includes(actionEntry)) {
      setActionOpen(false);
      setActionEntry(null);
    }
  }, [actionEntry, filteredEntries]);

  // 选择模式里恰好选中一个条目时，把它当作单项操作目标（见 soleSelectedEntry 注释）
  const soleSelected = useMemo(
    () => soleSelectedEntry(filteredEntries, multiSelected),
    [filteredEntries, multiSelected],
  );

  const { pick, setPick, choose, uploadFile, startDownload, runTransfer, review } =
    useMobileFileTransfer(sessionId, currentPath, visible && pathReady && emptyReason === 'ready', keepAliveEnabled, setError);

  // 传输中心接管进度管理；移动端保留顶部条显示当前活动传输。
  // 宿主只订阅「有无活动传输」**布尔**（身份稳定，进度 tick 不触发整页重渲染）；
  // 传输条本身抽成了 MobileTransferBars 小组件、自己订阅条目引用。

  // 传输失败时顶部活动条会消失，在文件页就地提示，重试操作保留在传输中心。
  // 这里订阅当前 session 最近一次失败任务，若尚未提示过（去重 ref），就地展示错误条。
  // items/order 引用在 store 变更时才替换，订阅它们不会在进度更新时触发重渲染。
  //
  // 用**当前会话的真实 id**（而非 ready 才有的 sessionId）扫描：断连时
  // sessionId 会变成 ''，而「会话已断开，任务已跳过」这类失败恰恰只在断连后产生，
  // 用 ready id 扫就永远扫不到，提示自然也就没有。
  const activeSessionKey = activeSession?.id ?? '';
  // 探测器挪进选择器：返回的是**终态条目对象**（终态后不再被更新，引用稳定），
  // 进度 tick 重跑选择器但结果引用不变，宿主不再被拖着重渲染；隐藏页直接
  // 返回 null（冻结订阅，回前台后下一次 store 变更即追上）。
  const failureItem = useTransferStore((s) =>
    visible ? latestFailureItem(s.items, s.order, activeSessionKey) : null,
  );
  const transferFailure = useMemo(
    () => failureItem && latestTransferFailure({ [failureItem.id]: failureItem }, [failureItem.id], activeSessionKey),
    [failureItem, activeSessionKey],
  );
  const surfacedFailureRef = useRef<string | null>(null);
  useEffect(() => {
    if (!transferFailure) return;
    if (surfacedFailureRef.current === transferFailure.id) return;
    surfacedFailureRef.current = transferFailure.id;
    // statusText 已含「下载失败：原因」等前缀，直接拼文件名即可，避免重复套前缀
    setError(`${transferFailure.fileName}：${transferFailure.statusText}`);
  }, [transferFailure]);

  // 成功终态同理：条目一到 done 就从顶部活动条消失，界面既不说「已完成」，
  // 也不给文件落点。这里派生最近一次成功任务，短暂展示并给一个复制路径的出口。
  const completionItem = useTransferStore((s) =>
    visible ? latestCompletionItem(s.items, s.order, activeSessionKey) : null,
  );
  const transferCompletion = useMemo(
    () => completionItem && latestTransferCompletion({ [completionItem.id]: completionItem }, [completionItem.id], activeSessionKey),
    [completionItem, activeSessionKey],
  );
  const surfacedCompletionRef = useRef<string | null>(null);

  // 会话/绑定切换后旧 session 的提示不应再出现；重置去重标记。
  // 断连（bindingKey 变成 null）不算切换：同一条失败提示被关掉后不该因为掉线
  // 又冒出来（用户刚关掉就会以为出了新问题）。
  const surfacedBindingRef = useRef<string | null>(null);
  useEffect(() => {
    if (!bindingKey) return;
    if (surfacedBindingRef.current === bindingKey) return;
    surfacedBindingRef.current = bindingKey;
    surfacedFailureRef.current = null;
    surfacedCompletionRef.current = null;
  }, [bindingKey]);

  useEffect(() => {
    if (!transferCompletion) return;
    if (surfacedCompletionRef.current === transferCompletion.id) return;
    // 只提示刚完成的：换会话/切标签回来时不补播历史记录
    if (Date.now() - transferCompletion.finishedAt > TRANSFER_COMPLETION_FRESH_MS)
      return;
    surfacedCompletionRef.current = transferCompletion.id;
    setCompletion(transferCompletion);
  }, [transferCompletion]);

  // 倒计时只在文件页可见时走：切走时先留着，回来再看得到
  useEffect(() => {
    if (!completion || !visible) return;
    const timer = setTimeout(
      () => setCompletion(null),
      TRANSFER_COMPLETION_BANNER_MS,
    );
    return () => clearTimeout(timer);
  }, [completion, visible]);

  // 上传 / 下载是两条独立车道（调度器本身就是 upload / download 两条 lane，
  // 桌面两端也可并行）。用一个总布尔会互相禁用，把另一条道白白堵死。
  const uploadBusy = useTransferStore((s) => selectActiveOf(s, 'upload')?.sessionId === sessionId);
  const downloadBusy = useTransferStore((s) => selectActiveOf(s, 'download')?.sessionId === sessionId);

  /** 用户自己换目录（点文件夹、路径栏、上级）：不再是「从对话来定位的」那次，清掉返回条与焦点。 */
  const navigateTo = useCallback((path: string) => {
    setReturnTrip(null);
    setFocusedName(null);
    setCurrentPath(path || '/');
  }, []);

  /**
   * 按统一决策打开一个文件（点按、面板「打开」、agent 链接共用）。返回是否真的打开了
   * （被拒绝时只给提示，调用方据此决定要不要留返回入口）。
   * `from` = 从哪个页签来的（agent 链接）：编辑器 / 预览关闭时回到那里。
   */
  const openFileByPath = useCallback(
    (
      fullPath: string,
      file: SftpFileEntry | Pick<SftpFileEntry, 'name' | 'size'>,
      intent: OpenIntent = 'auto',
      from: MobileTabId | null = null,
    ): boolean => {
      const { name, size } = file;
      const decision = decideOpen(name, size, intent, '请点文件旁的「⋯」选择「下载」');
      if (decision.kind === 'refuse') {
        // 列表点按直接提供保存、解压等操作。对话跳转只知道路径，保留定位和返回入口。
        if ('is_dir' in file) showActions(file);
        else setError(decision.message);
        return false;
      }
      fileReturnRef.current = from;
      if (decision.kind === 'preview') setPreviewFile({ path: fullPath, name, size });
      else setEditorFile({ path: fullPath, name, size });
      return true;
    },
    [showActions],
  );

  /** 编辑器 / 预览开始关闭：若是从别的页签点开的，当场切回去（不先露出下面的文件页再跳）。 */
  const handleViewerCloseStart = useCallback(() => {
    const back = fileReturnRef.current;
    fileReturnRef.current = null;
    if (back) {
      const id = returnSession.current;
      if (id && useSessionStore.getState().sessions[id]) activateMobileSession(id, back);
      else requestMobileTab(back);
    }
  }, []);

  /** 「← 返回对话」：回到发起定位的页签。 */
  const handleReturnTrip = useCallback(() => {
    const trip = returnTrip;
    setReturnTrip(null);
    if (trip) {
      const id = returnSession.current;
      if (id && useSessionStore.getState().sessions[id]) activateMobileSession(id, trip.tab);
      else requestMobileTab(trip.tab);
    }
  }, [returnTrip]);

  const openFile = useCallback(
    (entry: SftpFileEntry) => {
      if (entry.is_dir) return;
      if (!canOpenEntry(entry)) {
        // 设备/管道等特殊文件：给明确提示，不留一个点了没反应的按钮
        setError(`「${entry.name}」不是普通文件，无法打开`);
        return;
      }
      openFileByPath(joinRemotePath(currentPath, entry.name), entry);
    },
    [currentPath, openFileByPath],
  );

  // 发布正在看的目录（agent 链接「复制相对路径」的基准之一）
  useEffect(() => {
    if (sessionId && pathReady) useFileNavStore.getState().setViewingDir(sessionId, currentPath);
  }, [sessionId, pathReady, currentPath]);

  // agent 链接 / 工具卡 / 交付卡片发来的「带我去那个文件」：路径恢复完成后领走，
  // 导航到所在目录，再打开（编辑器 / 预览）或只是定位并闪一下。
  const pendingNav = useFileNavStore((s) => (sessionId ? s.pending[sessionId] : undefined));
  useEffect(() => {
    if (!visible || !pendingNav || !sessionId || !pathReady || editorFile || previewFile) return;
    const req = useFileNavStore.getState().take(sessionId);
    if (!req) return;
    const name = req.path.slice(req.path.lastIndexOf('/') + 1) || '/';
    const parent = parentPath(req.path);
    // 不是用户自己换目录，直接设路径（navigateTo 会把刚设好的返回条清掉）
    if (req.path !== '/') {
      setFocusedName(null);
      setRevealTarget({ dir: parent, name });
      if (currentPathRef.current !== parent) setCurrentPath(parent || '/');
    }
    returnSession.current = req.returnSessionId;
    const from = req.returnTo && (req.returnTo !== 'files' || req.returnSessionId) ? req.returnTo : null;
    const opened =
      !req.isDir && req.intent !== 'reveal' && openFileByPath(req.path, { name, size: req.size }, req.intent, from);
    // 打开了编辑器 / 预览：返回在它关闭时发生；只是定位（或没能打开）：文件页上给「← 返回对话」
    setReturnTrip(!opened && from ? { tab: from, name } : null);
  }, [visible, pendingNav, sessionId, pathReady, openFileByPath, editorFile, previewFile]);

  useEffect(() => {
    if (!visible || !revealTarget || loading || loadedPath === null) return;
    if (loadedPath !== revealTarget.dir || currentPath !== revealTarget.dir) return;
    const hit = listing?.entries.find((e) => e.name === revealTarget.name);
    setRevealTarget(null);
    if (!hit) return;
    setFocusedName(hit.name);
    if (filteredEntries.includes(hit)) rowsRef.current?.reveal(hit.name);
  }, [visible, revealTarget, loading, loadedPath, listing, filteredEntries, currentPath]);

  const handleEntryTap = useCallback(
    (entry: SftpFileEntry) => {
      // 点了别的行：定位用的焦点高亮到此为止；用户自己点开的文件也不再「返回对话」
      setFocusedName(null);
      setReturnTrip(null);
      // 选择模式下：点按 = 勾选/取消勾选，不导航不打开
      if (selectMode) {
        setMultiSelected((prev) => toggleSelectionName(prev, entry.name));
        return;
      }
      // 点一下就办事：目录进入、文件打开，点按本身不改变任何布局。
      // 其余操作走行尾「⋯」。
      if (entry.is_dir) {
        navigateTo(joinRemotePath(currentPath, entry.name));
        return;
      }
      openFile(entry);
    },
    [currentPath, navigateTo, openFile, selectMode],
  );

  const enterSelectMode = useCallback((initial?: SftpFileEntry) => {
    setActionOpen(false);
    setSelectMode(true);
    setMultiSelected(initial ? new Set([initial.name]) : new Set());
  }, []);

  const exitSelectMode = useCallback(() => {
    setSelectMode(false);
    setMultiSelected(new Set());
  }, []);

  const handleToggleHidden = useCallback(() => {
    void updateSettings({ fileManagerShowHidden: !showHidden });
  }, [showHidden, updateSettings]);

  // 批量复制路径（对齐桌面 handleCopyPath(entries)：多行拼接）
  const handleCopyPaths = useCallback(
    async (targets: SftpFileEntry[]) => {
      if (targets.length === 0) return;
      const paths = targets.map((e) => joinRemotePath(currentPath, e.name));
      try {
        await copyText(paths.join('\n'));
      } catch (err) {
        setError(`复制路径失败：${getErrorMessage(err)}`);
      }
    },
    [currentPath],
  );

  // 在终端中打开：目录 cd 进去，文件 cd 到所在目录（与桌面 terminalDirOf 同口径），然后切到终端页
  const handleOpenInTerminal = useCallback(
    async (entry: SftpFileEntry) => {
      if (!sessionId) return;
      const fullPath = joinRemotePath(currentPath, entry.name);
      const dir = entry.is_dir ? fullPath : currentPath;
      const message = await cdInTerminal(sessionId, dir);
      if (message) setError(message);
      else if (useSessionStore.getState().activeSessionId !== sessionId) activateMobileSession(sessionId, 'terminal');
      else requestMobileTab('terminal');
    },
    [sessionId, currentPath],
  );

  const handleRename = useCallback(async () => {
    if (!renameEntry || !sessionId) return;
    const next = renameValue.trim();
    if (!next || next === renameEntry.name) {
      setRenameEntry(null);
      return;
    }
    const oldPath = joinRemotePath(currentPath, renameEntry.name);
    const newPath = joinRemotePath(currentPath, next);
    try {
      await sftpRename(sessionId, oldPath, newPath);
      setRenameEntry(null);
      setRenameValue('');
      // 从选择模式发起时同样收尾，避免留下指向旧名字的勾选
      exitSelectMode();
      await loadDirectory(currentPath);
    } catch (err) {
      setError(`重命名失败：${getErrorMessage(err)}`);
    }
  }, [
    renameEntry,
    renameValue,
    sessionId,
    currentPath,
    loadDirectory,
    exitSelectMode,
  ]);

  const handleGoUp = useCallback(() => {
    if (currentPath === '/') return;
    navigateTo(parentPath(currentPath));
  }, [currentPath, navigateTo]);

  const navigateBack = useMemo(() => {
    if (returnTrip) return handleReturnTrip;
    if (currentPath !== '/') return handleGoUp;
    if (returnToSession && onFileSession) return () => onFileSession(returnToSession);
    return null;
  }, [returnTrip, handleReturnTrip, currentPath, handleGoUp, returnToSession, onFileSession]);

  const canHandleBack = visible && !editorFile && !previewFile && emptyReason === 'ready';
  useEffect(() => {
    if (canHandleBack && navigateBack) return registerBackHandler(navigateBack, peekBackPreview());
  }, [canHandleBack, navigateBack]);

  // 选择层盖在目录导航上。退出选择并打开面板时，目录层留在原位，面板优先返回。
  // 导航目标变更会重新登记目录层，选择层也要跟着登记，维持这个顺序。
  useEffect(() => {
    if (canHandleBack && selectMode) return registerBackHandler(exitSelectMode);
  }, [canHandleBack, selectMode, exitSelectMode, navigateBack]);

  // 离开文件页：返回条作废（下次来文件页不该还挂着一条陈旧的「返回对话」）。
  // 只在 visible 变化时跑：定位请求在页签切过来之前就可能已落地，不能因为它而误清。
  useEffect(() => {
    if (!visible) setReturnTrip(null);
  }, [visible]);

  const handleRefresh = useCallback(() => {
    void loadDirectory(currentPath);
  }, [currentPath, loadDirectory]);

  const runtime = useLinuxStore((s) => s.runtime);
  const environments = useMemo(
    () => availableLinux(runtime).filter((env) => env.id !== activeSession?.linuxId),
    [runtime, activeSession?.linuxId],
  );
  const [sharePath, setSharePath] = useState<string>();
  const guest = activeSession?.linuxId && runtime?.capabilities?.includes('sharedDocuments')
    ? runtime.environments?.find((env) => env.id === activeSession.linuxId)
    : undefined;
  const shareCandidate = guest && actionEntry?.is_dir && !actionEntry.is_symlink
    ? joinRemotePath(currentPath, actionEntry.name)
    : undefined;
  const hasPeer = useSessionStore((s) => visible && Object.values(s.sessions).some((item) => isFilePeer(item, sessionId)));
  const hasLocations = runtime?.state === 'ready' || hasPeer;
  const chooseTransfer = (download?: SftpFileEntry, target: 'phone' | 'choose' = 'choose') => {
    setActionOpen(false);
    if (selectMode && download) exitSelectMode();
    void choose(hasLocations && target === 'choose', download);
  };
  // 行尾菜单和长按单选共用同一套动作。直接查看不占用下载通道。
  const fileActions = (entry: SftpFileEntry) => {
    // 下载只接受普通文件（软链接由后端检查目标），不要先让用户创建一个空文档。
    if (!canOpenEntry(entry)) return [];
    const actions = [];
    const id = activeSession?.linuxId;
    if (id && !entry.is_symlink) {
      actions.push({
        label: '用其他应用打开',
        disabled: false,
        run: () => {
          setActionOpen(false);
          if (selectMode) exitSelectMode();
          setError(null);
          void openLinuxFile(id, currentPath, entry.name).catch((err) => setError(getErrorMessage(err)));
        },
      });
    }
    actions.push({ label: '下载', disabled: downloadBusy, run: () => chooseTransfer(entry, 'phone') });
    if (hasLocations) actions.push({ label: '复制到…', disabled: downloadBusy, run: () => chooseTransfer(entry) });
    return actions;
  };

  const handleMkdir = useCallback(async () => {
    const name = newFolderName.trim();
    if (!name || !sessionId) return;
    const folderPath = joinRemotePath(currentPath, name);
    try {
      await sftpMkdir(sessionId, folderPath);
      setShowNewFolder(false);
      setNewFolderName('');
      await loadDirectory(currentPath);
    } catch (err) {
      // 措辞对齐桌面 handleCreateFolder（创建文件夹失败），避免双端说法漂移
      setError(`创建文件夹失败：${getErrorMessage(err)}`);
    }
  }, [newFolderName, sessionId, currentPath, loadDirectory]);

  const handleMkfile = useCallback(async () => {
    const name = newFileName.trim();
    if (!name || !sessionId) return;
    const filePath = joinRemotePath(currentPath, name);
    try {
      await sftpCreateFile(sessionId, filePath);
      setShowNewFile(false);
      setNewFileName('');
      await loadDirectory(currentPath);
    } catch (err) {
      setNewFileError(`创建文件失败：${getErrorMessage(err)}`);
    }
  }, [newFileName, sessionId, currentPath, loadDirectory]);

  // 批量删除（对齐桌面 handleDelete/handleQuickDelete：逐个调用，收集错误后统一提示）
  const runDelete = useCallback(
    async (targets: SftpFileEntry[], quick: boolean) => {
      if (targets.length === 0 || !sessionId) return;
      setDeleteConfirm([]);
      exitSelectMode();
      const errors: string[] = [];
      try {
        for (let i = 0; i < targets.length; i++) {
          const entry = targets[i];
          setOpStatus(batchDeleteProgressText(i + 1, targets.length, quick));
          try {
            const entryPath = joinRemotePath(currentPath, entry.name);
            if (quick) {
              await sftpRemoveViaShell(sessionId, entryPath, entry.is_dir);
            } else {
              await sftpRemove(sessionId, entryPath, entry.is_dir);
            }
          } catch (err) {
            errors.push(`${entry.name}: ${getErrorMessage(err)}`);
          }
        }
        if (errors.length > 0) {
          setError(
            `部分${quick ? '快速删除' : '删除'}失败：${errors.join('；')}`,
          );
        }
        await loadDirectory(currentPath);
      } finally {
        setOpStatus(null);
      }
    },
    [sessionId, currentPath, loadDirectory, exitSelectMode],
  );

  // 复制 / 剪切：只记进共享剪贴板（对齐桌面 handleClip），不动远端
  const handleClip = useCallback(
    (targets: SftpFileEntry[], cut: boolean) => {
      if (targets.length === 0 || !sessionId) return;
      setPasteNotice(null);
      useFileClipboardStore.getState().set({
        sessionId,
        dir: currentPath,
        items: targets.map((e) => ({ name: e.name, isDir: e.is_dir })),
        cut,
      });
      exitSelectMode();
    },
    [sessionId, currentPath, exitSelectMode],
  );

  // 粘贴进 destDir（对齐桌面 handlePaste：默认当前目录，也可粘贴进某个文件夹）
  const handlePaste = useCallback(
    async (destDir: string = currentPath) => {
      const clip = useFileClipboardStore.getState().clipboard;
      if (!clip || !sessionId || pasteBlockedReason(clip, sessionId)) return;
      setPasteNotice(null);
      try {
        const result = await pasteClipboard(clip, destDir, (i, n) =>
          setOpStatus(pasteProgressText(i, n, clip.cut)),
        );
        // 剪切成功的项已搬走，剪贴板作废；失败的项留着方便重试
        if (clip.cut) {
          const failed = new Set(result.failed);
          const left = clip.items.filter((it) => failed.has(it.name));
          if (left.length === 0) useFileClipboardStore.getState().clear();
          else useFileClipboardStore.getState().set({ ...clip, items: left });
        }
        if (result.errors.length > 0) {
          setError(
            `部分${clip.cut ? '移动' : '复制'}失败：${result.errors.join('；')}`,
          );
        }
        setPasteNotice(renamedNotice(result));
        await loadDirectory(currentPath);
      } finally {
        setOpStatus(null);
      }
    },
    [sessionId, currentPath, loadDirectory],
  );

  // 解压（对齐桌面 handleExtract：两种目标模式由调用方传入）
  const handleExtract = useCallback(
    async (entry: SftpFileEntry, targetDir: string) => {
      if (!sessionId) return;
      setExtractEntry(null);
      const archivePath = joinRemotePath(currentPath, entry.name);
      setOpStatus(`正在解压「${entry.name}」…`);
      try {
        await sftpExtractArchive(sessionId, archivePath, targetDir);
        await loadDirectory(currentPath);
      } catch (err) {
        setError(`解压失败：${getErrorMessage(err)}`);
      } finally {
        setOpStatus(null);
      }
    },
    [sessionId, currentPath, loadDirectory],
  );

  // 错误横幅在两个分支（正常 / 空状态）里都要渲染。
  // 主要是为了断连态：传输失败、后端拒绝（「会话已断开，任务已跳过」）常常正是
  // 在连接掉线那一刻产生的，早退分支若把它挡在门外，setError 了也永远看不见。
  // 正常分支里它接在列表下方（edge=bottom），理由见列表后的注释。
  const errorBanner = (edge: 'top' | 'bottom') =>
    error ? (
    <div
      className={`flex flex-shrink-0 items-center justify-between border-red-500/20 bg-red-500/10 px-3 py-2 text-meta text-red-300 ${
        edge === 'top' ? 'border-b' : 'border-t'
      }`}
    >
      <span className="min-w-0 flex-1 break-words">{error}</span>
      <button
        type="button"
        onClick={() => setError(null)}
        className="ml-2 flex-shrink-0 text-red-400"
        aria-label="关闭错误"
      >
        ✕
      </button>
    </div>
  ) : null;

  const filePlugins = useSftpPluginHost({
    sessionId, currentPath, visible: visible && pathReady && emptyReason === 'ready',
    serviceSelection: {
      checked: selectMode ? multiSelected : undefined, focused: selectMode ? null : focusedName,
      menu: actionOpen && actionEntry ? [actionEntry] : undefined,
    },
    entries: filteredEntries, loadedPath, previewFile, editorOpen: !!editorFile,
    startDownload, uploadFile, keepAliveEnabled, onUploaded: () => loadDirectory(currentPath), updatePreview: setPreviewFile,
    openFile: (file) => {
      setActionOpen(false);
      openFileByPath(file.path, file);
    },
  });
  const editor = activeSession && editorFile && (
    <MobileFileEditor
      open={!!editorFile}
      visible={visible && emptyReason === 'ready'}
      sessionId={activeSession.id}
      filePath={editorFile.path}
      fileName={editorFile.name}
      fileSize={editorFile.size}
      onClose={() => setEditorFile(null)}
      onCloseStart={handleViewerCloseStart}
      onSaved={() => {
        void loadDirectory(currentPath);
      }}
    />
  );
  if (emptyReason !== 'ready' || !ids) {
    const linuxIssue = linuxReconnectIssue(activeSession, runtime);
    const copy =
      EMPTY_STATE_COPY[emptyReason === 'ready' ? 'no-session' : emptyReason];
    return (<>
      {editor}
      <div
        className="flex h-full min-h-0 flex-col bg-surface-sunken"
        data-region="mobile-files"
      >
        {errorBanner('top')}
        <div
          className="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center"
          style={{ paddingTop: 'max(1rem, var(--safe-top))' }}
        >
          <SessionCountButton />
          <TransferCenterButton hideIfEmpty/>
          <h2 className="text-title font-semibold text-fg">{linuxIssue ?? copy.title}</h2>
          <p className="text-body text-fg-tertiary">{linuxIssue ? '请在本机 Linux 中查看或打开其他环境。' : copy.body}</p>
          {activeSession && (
            <p className="text-meta text-fg-disabled">
              {sessionTitle(activeSession, connections, tab, privacyMode)} · {sessionStatusLabel(activeSession.status)}
            </p>
          )}
          {activeSession && canReconnectSession(activeSession) && (
            <button type="button" className="hit-area pressable rounded-xl bg-indigo-600 px-5 py-2 text-body text-white"
              onClick={() =>
                linuxIssue ? useLinuxStore.getState().show(true) : requestMobileReconnect(activeSession.id)
              }>
              {linuxIssue ? '本机 Linux' : '重连'}
            </button>
          )}
        </div>
      </div>
    </>);
  }

  const hostLabel = activeSession ? sessionTitle(activeSession, connections, tab, privacyMode) : '文件';
  const listLoadingMode = filesListLoadingMode(loading || order.pending, filteredEntries.length);

  return (<>
    {editor}
    {review}
    <div
      className="mono-phone-files relative flex h-full min-h-0 flex-col bg-surface-sunken"
      data-region="mobile-files"
    >
      <header
        className="flex flex-shrink-0 flex-col gap-2 border-b border-edge-subtle bg-surface-sunken px-3 py-2"
        style={{ paddingTop: 'max(0.5rem, var(--safe-top))' }}
      >
        <div className="mono-phone-head flex items-center gap-2">
          <MobileSessionSwitcher title={hostLabel}>
            <span className="block text-caption text-emerald-400">{activeSession?.linuxId ? '本机 Linux · 文件' : '已连接 · 文件'}</span>
          </MobileSessionSwitcher>
          <button
            type="button"
            onClick={handleToggleHidden}
            className={`rounded-lg px-2.5 py-1.5 text-meta active:opacity-80 ${
              showHidden
                ? 'bg-indigo-600/30 text-indigo-200'
                : 'bg-fill text-fg active:bg-state-mid'
            }`}
            aria-label={showHidden ? '隐藏点文件' : '显示点文件'}
            aria-pressed={showHidden}
            title={showHidden ? '隐藏点文件' : '显示点文件'}
          >
            {showHidden ? <EyeOff className="mono-phone-icon" size={18} /> : <Eye className="mono-phone-icon" size={18} />}
            <span className="mono-alt-label">{showHidden ? '隐藏.' : '显示.'}</span>
          </button>
          <button
            type="button"
            onClick={handleRefresh}
            disabled={loading}
            className="rounded-lg bg-state-mid px-2.5 py-1.5 text-caption text-fg active:bg-state-mid disabled:opacity-50 hit-area"
            aria-label="刷新"
          >
            <RefreshCw className="mono-phone-icon" size={17} /><span className="mono-alt-label">刷新</span>
          </button>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => chooseTransfer()}
            disabled={uploadBusy}
            className="rounded-lg bg-indigo-600 px-2.5 py-1.5 text-caption font-medium text-white active:bg-indigo-500 disabled:opacity-50 hit-area"
          >
            <UploadIcon className="mono-phone-icon" size={16} />上传
          </button>
          <button
            type="button"
            onClick={() => setShowNewMenu(true)}
            className="rounded-lg bg-state-mid px-2.5 py-1.5 text-caption text-fg active:bg-state-mid hit-area"
          >
            <AddFileIcon className="mono-phone-icon" size={17} />新建
          </button>
          <button
            type="button"
            onClick={() => {
              if (selectMode) exitSelectMode();
              else enterSelectMode();
            }}
            className={`rounded-lg px-2.5 py-1.5 text-meta active:opacity-80 ${
              selectMode
                ? 'bg-indigo-600/30 text-indigo-200'
                : 'bg-fill text-fg active:bg-state-mid'
            }`}
            aria-pressed={selectMode}
          >
            <ListChecks className="mono-phone-icon" size={17} />{selectMode ? '完成' : '选择'}
          </button>
          <div className="ml-auto"><TransferCenterButton/></div>
        </div>

        <div className="flex min-w-0 items-center gap-1">
          {(hasLocations || runtime?.hasPhoneFolders) && <button
            type="button"
            aria-label="切换文件位置"
            className="pressable hit-area shrink-0 rounded-lg bg-fill px-2.5 py-1.5 text-caption text-fg"
            onClick={() => setPick({ sessionId, dir: currentPath, browse: true })}
          >位置</button>}
          <button
            type="button"
            onClick={handleGoUp}
            disabled={currentPath === '/'}
            className="flex-shrink-0 rounded-md bg-surface-raised/80 px-2 py-1 text-meta text-fg-secondary active:bg-state-mid disabled:opacity-30"
            aria-label="上级目录"
          >
            ↑
          </button>
          <MobilePathBar currentPath={currentPath} onNavigate={navigateTo} />
          {returnToSession && <button type="button" onClick={() => onFileSession?.(returnToSession)}
            className="pressable hit-area shrink-0 rounded-lg bg-fill px-2.5 py-1.5 text-caption text-indigo-400"
          >返回当前会话</button>}
        </div>
      </header>

      <div
        ref={restoreListScroll}
        onScroll={order.ready && visible ? (e) => { listScrollTop.current = e.currentTarget.scrollTop; } : undefined}
        className="relative min-h-0 flex-1 overflow-y-auto overscroll-contain"
        // 点列表里行以外的地方 = 取消定位用的焦点高亮
        onClick={(e) => {
          if (!(e.target as HTMLElement).closest('[data-file-name]')) setFocusedName(null);
        }}
      >
        {listLoadingMode === 'empty' ? (
          <div
            className="flex h-40 flex-col items-center justify-center gap-2 text-body text-fg-tertiary"
            role="status"
            aria-live="polite"
            aria-busy="true"
          >
            <Loader2 className="h-6 w-6 animate-spin text-indigo-400" />
            <span>加载中…</span>
          </div>
        ) : order.error ? (
          <div role="alert" className="flex items-center justify-center gap-3 px-4 py-8 text-meta text-red-300">
            <span className="min-w-0 break-words">{order.error}</span>
            <button type="button" onClick={order.retry} className="hit-area shrink-0 text-indigo-400">重试</button>
          </div>
        ) : !order.ready ? null : filteredEntries.length === 0 ? (
          <div className="flex h-32 items-center justify-center text-body text-fg-tertiary">
            空目录
          </div>
        ) : (
          <FileEntryRows ref={rowsRef} as="ul" entries={filteredEntries} visible={visible}>
            {(entry, index) => {
              const selected = selectMode && multiSelected.has(entry.name);
              const focused = !selectMode && focusedName === entry.name;
              return (
                <li
                  key={`${entry.is_dir ? 'd' : 'f'}:${entry.name}`}
                  data-file-name={entry.name}
                  aria-posinset={index + 1}
                  aria-setsize={filteredEntries.length}
                  aria-current={focused || undefined}
                  className={`flex items-center pr-1 transition-colors ${
                    selected ? 'bg-indigo-500/10' : focused ? 'bg-state-selected' : ''
                  }`}
                >
                  <button
                    type="button"
                    onClick={() => handleEntryTap(entry)}
                    onContextMenu={(e) => {
                      // 长按：进入选择模式并勾选该条目；已在选择模式则切换勾选
                      e.preventDefault();
                      if (selectMode) {
                        setMultiSelected((prev) =>
                          toggleSelectionName(prev, entry.name),
                        );
                      } else {
                        enterSelectMode(entry);
                      }
                    }}
                    className="flex min-w-0 flex-1 select-none items-center gap-3 px-3 py-3 text-left active:bg-surface"
                  >
                    {selectMode && (
                      <span
                        className={`flex h-5 w-5 flex-shrink-0 items-center justify-center rounded-md border ${
                          selected
                            ? 'border-indigo-500 bg-indigo-500 text-white'
                            : 'border-edge-strong bg-surface-raised text-transparent'
                        }`}
                        aria-hidden
                      >
                        <svg
                          className="h-3 w-3"
                          viewBox="0 0 12 12"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="2"
                        >
                          <path d="M2 6l3 3 5-5" />
                        </svg>
                      </span>
                    )}
                    <FileEntryIcon entry={entry} />
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-body text-fg">
                        {entry.name}
                        {entry.is_dir ? '/' : ''}
                      </span>
                      <span className="block text-caption text-fg-tertiary">
                        {entrySubtitle(entry)}
                      </span>
                    </span>
                  </button>
                  {!selectMode && (
                    <button
                      type="button"
                      onClick={() => showActions(entry)}
                      className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-lg text-fg-tertiary active:bg-state-soft"
                      aria-label={`${entry.name} 的更多操作`}
                    >
                      <MoreVertical className="h-4 w-4" />
                    </button>
                  )}
                </li>
              );
            }}
          </FileEntryRows>
        )}
        {listLoadingMode === 'overlay' && (
          <div
            className="pointer-events-none absolute inset-0 flex items-start justify-center bg-surface-sunken/40 pt-10"
            role="status"
            aria-live="polite"
            aria-busy="true"
          >
            <div className="flex items-center gap-2 rounded-full border border-edge/80 bg-surface/90 px-3 py-1.5 text-meta text-fg-secondary shadow-raised">
              <Loader2 className="h-3.5 w-3.5 animate-spin text-indigo-400" />
              刷新中…
            </div>
          </div>
        )}
      </div>

      {/*
        进度、提示、选择操作条一律接在列表**下方**：它们随时会冒出来（传输完成、
        长按进选择模式），放在列表上方就会把列表整体往下顶，手指正要点的那一行
        跑掉。接在下方只是列表底边上移，屏幕上已有的行一动不动。
      */}
      {returnTrip && (
        <div
          className="flex flex-shrink-0 items-center gap-1 border-t border-edge-subtle bg-surface/80 py-1 pl-1.5 pr-1"
          role="status"
        >
          <button
            type="button"
            onClick={handleReturnTrip}
            className="flex max-w-[55%] flex-shrink-0 items-center gap-1 rounded-lg px-2.5 py-1.5 text-caption font-medium text-indigo-300 active:bg-state-soft hit-area"
          >
            <ArrowLeft className="h-3.5 w-3.5" aria-hidden />
            <span className="truncate">返回{origin ? sessionTitle(origin, connections, originTab, privacyMode) : RETURN_TAB_LABEL[returnTrip.tab]}</span>
          </button>
          <span className="min-w-0 flex-1 truncate text-caption text-fg-tertiary">
            已定位到 {returnTrip.name}
          </span>
          <button
            type="button"
            onClick={() => setReturnTrip(null)}
            className="flex-shrink-0 px-2.5 py-2 text-fg-tertiary active:text-fg-secondary"
            aria-label="关闭"
          >
            ✕
          </button>
        </div>
      )}

      {opStatus && (
        <div
          className="flex flex-shrink-0 items-center gap-2 border-t border-edge-subtle bg-surface/80 px-3 py-2 text-meta text-fg-secondary"
          role="status"
          aria-live="polite"
        >
          <Loader2 className="h-3.5 w-3.5 flex-shrink-0 animate-spin text-indigo-400" />
          <span className="min-w-0 flex-1 truncate">{opStatus}</span>
        </div>
      )}

      {clipboard && !opStatus && (
        <div className="flex flex-shrink-0 items-center gap-2 border-t border-edge-subtle bg-surface/80 px-3 py-2 text-meta text-fg-secondary">
          <span className="min-w-0 flex-1 truncate">
            {clipboardLabel(clipboard)}
          </span>
          <button
            type="button"
            onClick={() => void handlePaste()}
            disabled={pasteBlocked != null}
            className="flex-shrink-0 rounded-lg bg-indigo-600 px-2.5 py-1.5 text-caption text-white active:bg-indigo-500 disabled:opacity-40 hit-area"
          >
            粘贴到此处
          </button>
          <button
            type="button"
            onClick={() => useFileClipboardStore.getState().clear()}
            className="flex-shrink-0 px-1 text-fg-tertiary"
            aria-label="清空剪贴板"
          >
            ✕
          </button>
        </div>
      )}

      {pasteBlocked != null && clipboard && (
        <div className="flex-shrink-0 border-t border-edge-subtle bg-surface/80 px-3 py-1.5 text-caption text-amber-300/90">
          {pasteBlocked}
        </div>
      )}

      {pasteNotice && (
        <div className="flex flex-shrink-0 items-center gap-2 border-t border-edge-subtle bg-surface/80 px-3 py-2 text-meta text-amber-300">
          <span className="min-w-0 flex-1 break-all">{pasteNotice}</span>
          <button
            type="button"
            onClick={() => setPasteNotice(null)}
            className="flex-shrink-0 px-1 text-fg-tertiary"
            aria-label="关闭提示"
          >
            ✕
          </button>
        </div>
      )}

      {completion && (
        <div className="flex flex-shrink-0 items-center gap-2 border-t border-edge-subtle bg-surface/80 px-3 py-2 text-meta text-fg-secondary">
          <span className="min-w-0 flex-1 break-all">
            {transferCompletionNotice(completion).text}
          </span>
          <button
            type="button"
            onClick={() => {
              void writeText(transferCompletionNotice(completion).path).catch(
                (err) => setError(`复制路径失败：${getErrorMessage(err)}`),
              );
            }}
            className="flex-shrink-0 rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg active:bg-state-strong hit-area"
          >
            {completion.localPath.startsWith('content://') && completion.kind==='download' ? '复制文件名' : '复制路径'}
          </button>
          <button
            type="button"
            onClick={() => setCompletion(null)}
            className="flex-shrink-0 px-1 text-fg-tertiary"
            aria-label="关闭完成提示"
          >
            ✕
          </button>
        </div>
      )}

      {errorBanner('bottom')}

      <MobileTransferBars sessionId={sessionId}/>
      {pick && pick.sessionId === sessionId && (
        <MobileTransferPicker request={pick} environments={environments} onSession={onFileSession}
          onNavigate={navigateTo} onClose={() => setPick(undefined)} onPick={(value) => void runTransfer(pick, value)} />
      )}
      {sharePath && activeSession?.linuxId && (
        <MobileLinuxSharing id={activeSession.linuxId} initialPath={sharePath} onClose={() => setSharePath(undefined)} />
      )}

      {order.ready && selectMode && (
        <div className="flex flex-shrink-0 flex-wrap items-center gap-2 border-t border-edge-subtle bg-surface/80 px-3 py-2">
          <span className="flex-shrink-0 whitespace-nowrap text-meta text-fg-secondary">
            已选 {multiSelected.size} 个
          </span>
          <button
            type="button"
            onClick={() => {
              if (multiSelected.size === filteredEntries.length) {
                setMultiSelected(new Set());
              } else {
                setMultiSelected(
                  new Set(filteredEntries.map((e) => e.name)),
                );
              }
            }}
            className="rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg active:bg-state-strong hit-area"
          >
            {multiSelected.size === filteredEntries.length &&
            filteredEntries.length > 0
              ? '全不选'
              : '全选'}
          </button>
          {/* 单选一个条目时补上单项操作（对齐桌面右键菜单的压缩为 / 重命名）。 */}
          {soleSelected && (
            <>
              <SftpPluginMenu
                entry={soleSelected}
                variant="selection"
                host={filePlugins.forEntry(soleSelected)}
                onClose={exitSelectMode}
                onMore={() => showActions(soleSelected)}
              />
              {fileActions(soleSelected).map(({ label, run, disabled }) => (
                <button
                  key={label}
                  type="button"
                  onClick={run}
                  disabled={disabled}
                  className="pressable hit-area rounded-lg bg-fill px-2.5 py-1.5 text-caption text-fg disabled:opacity-40"
                >
                  {label}
                </button>
              ))}
              <button
                type="button"
                onClick={() => {
                  setRenameEntry(soleSelected);
                  setRenameValue(soleSelected.name);
                  exitSelectMode();
                }}
                className="rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg active:bg-state-strong hit-area"
              >
                重命名
              </button>
              {soleSelected.is_dir && (
                <button
                  type="button"
                  onClick={() => {
                    setCompressDir(joinRemotePath(currentPath, soleSelected.name));
                    exitSelectMode();
                  }}
                  className="rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg active:bg-state-strong hit-area"
                >
                  压缩
                </button>
              )}
            </>
          )}
          <button
            type="button"
            onClick={() =>
              handleClip(
                filteredEntries.filter((e) => multiSelected.has(e.name)),
                false,
              )
            }
            disabled={multiSelected.size === 0}
            className="rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg active:bg-state-strong disabled:opacity-40 hit-area"
          >
            复制
          </button>
          <button
            type="button"
            onClick={() =>
              handleClip(
                filteredEntries.filter((e) => multiSelected.has(e.name)),
                true,
              )
            }
            disabled={multiSelected.size === 0}
            className="rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg active:bg-state-strong disabled:opacity-40 hit-area"
          >
            剪切
          </button>
          <button
            type="button"
            onClick={() =>
              void handleCopyPaths(
                filteredEntries.filter((e) => multiSelected.has(e.name)),
              )
            }
            disabled={multiSelected.size === 0}
            className="rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg active:bg-state-strong disabled:opacity-40 hit-area"
          >
            复制路径
          </button>
          <button
            type="button"
            onClick={() =>
              setDeleteConfirm(
                filteredEntries.filter((e) => multiSelected.has(e.name)),
              )
            }
            disabled={multiSelected.size === 0 || opStatus != null}
            className="rounded-lg bg-red-900/50 px-2.5 py-1.5 text-caption text-red-300 active:bg-red-900/80 disabled:opacity-40 hit-area"
          >
            删除
          </button>
          <button
            type="button"
            onClick={exitSelectMode}
            className="rounded-lg bg-zinc-700 px-2.5 py-1.5 text-caption text-fg-secondary active:bg-state-strong hit-area"
          >
            取消
          </button>
        </div>
      )}

      <MobileSheet
        open={order.ready && actionOpen}
        onClose={() => setActionOpen(false)}
        title={actionEntry ? actionEntry.name : ''}
      >
        {order.ready && actionEntry && (
          <div className="flex flex-col gap-2 px-4 pb-4">
            <SftpPluginMenu key={actionEntry.name} entry={actionEntry} variant="sheet"
              host={order.ready && actionOpen ? filePlugins.forEntry(actionEntry) : undefined} onClose={() => setActionOpen(false)} />
            {actionDecision?.kind === 'refuse' ? (
              <p className="px-1 text-meta text-fg-secondary">{actionDecision.message}</p>
            ) : (
              actionDecision && (
                <SheetAction
                  onClick={() => {
                    setActionOpen(false);
                    openFile(actionEntry);
                  }}
                >
                  打开
                </SheetAction>
              )
            )}
            {guest && shareCandidate && !isLinuxMount(guest, shareCandidate) && (
              <SheetAction onClick={() => {
                setActionOpen(false);
                setSharePath(shareCandidate);
              }}>
                {guest.sharing?.folders.some((folder) => folder.path === shareCandidate)
                  ? '管理系统文件共享' : '添加到系统文件'}
              </SheetAction>
            )}
            {fileActions(actionEntry).map(({ label, run, disabled }) => (
              <SheetAction key={label} disabled={disabled} onClick={run}>
                {label}
              </SheetAction>
            ))}
            {!actionEntry.is_dir && isArchiveFile(actionEntry.name) && (
              <SheetAction
                onClick={() => {
                  setActionOpen(false);
                  setExtractEntry(actionEntry);
                }}
              >
                解压
              </SheetAction>
            )}
            {actionEntry.is_dir && (
              <SheetAction
                onClick={() => {
                  setActionOpen(false);
                  setCompressDir(joinRemotePath(currentPath, actionEntry.name));
                }}
              >
                压缩
              </SheetAction>
            )}
            <SheetAction
              onClick={() => {
                setActionOpen(false);
                setRenameEntry(actionEntry);
                setRenameValue(actionEntry.name);
              }}
            >
              重命名
            </SheetAction>
            <SheetAction
              onClick={() => {
                setActionOpen(false);
                handleClip([actionEntry], false);
              }}
            >
              复制
            </SheetAction>
            <SheetAction
              onClick={() => {
                setActionOpen(false);
                handleClip([actionEntry], true);
              }}
            >
              剪切
            </SheetAction>
            {actionEntry.is_dir && clipboard && (
              <SheetAction
                disabled={pasteBlocked != null}
                onClick={() => {
                  setActionOpen(false);
                  void handlePaste(joinRemotePath(currentPath, actionEntry.name));
                }}
              >
                粘贴到此文件夹
              </SheetAction>
            )}
            <SheetAction
              onClick={() => {
                setActionOpen(false);
                void handleCopyPaths([actionEntry]);
              }}
            >
              复制路径
            </SheetAction>
            <SheetAction
              onClick={() => {
                setActionOpen(false);
                void handleOpenInTerminal(actionEntry);
              }}
            >
              {actionEntry.is_dir ? '在终端中打开' : '在终端中打开所在目录'}
            </SheetAction>
            <SheetAction
              danger
              onClick={() => {
                setActionOpen(false);
                setDeleteConfirm([actionEntry]);
              }}
            >
              删除
            </SheetAction>
            <button
              type="button"
              onClick={() => setActionOpen(false)}
              className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
            >
              取消
            </button>
          </div>
        )}
      </MobileSheet>

      <MobileSheet
        open={showNewFolder}
        onClose={() => setShowNewFolder(false)}
        title="新建文件夹"
        footer={
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => setShowNewFolder(false)}
              className="flex-1 rounded-xl bg-fill px-4 py-3 text-body text-fg-secondary active:bg-state-mid"
            >
              取消
            </button>
            <button
              type="button"
              onClick={() => void handleMkdir()}
              disabled={!newFolderName.trim()}
              className="flex-1 rounded-xl bg-indigo-600 px-4 py-3 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-40"
            >
              创建
            </button>
          </div>
        }
      >
        <div className="px-4 pb-3">
          <input
            type="text"
            value={newFolderName}
            onChange={(e) => setNewFolderName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void handleMkdir();
            }}
            placeholder="文件夹名称"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            className="w-full rounded-lg field px-3 py-2.5 text-body text-fg"
            autoFocus
          />
        </div>
      </MobileSheet>

      <MobileSheet
        open={deleteConfirm.length > 0}
        onClose={() => setDeleteConfirm([])}
        title={
          deleteConfirm.length > 1
            ? `确认删除 ${deleteConfirm.length} 个条目`
            : '确认删除'
        }
      >
        <div className="flex flex-col gap-2 px-4 pb-4">
          {deleteConfirm.length === 1 ? (
            <p className="break-all pb-1 text-body text-fg-secondary">
              删除 {deleteConfirm[0].is_dir ? '目录' : '文件'}「
              {deleteConfirm[0].name}
              」？此操作不可撤销。
            </p>
          ) : (
            <div className="max-h-40 overflow-y-auto pb-1 text-body text-fg-secondary">
              {deleteConfirm.slice(0, 10).map((e) => (
                <p key={e.name} className="break-all text-fg">
                  {e.name}
                  {e.is_dir ? '/' : ''}
                </p>
              ))}
              {deleteConfirm.length > 10 && (
                <p className="text-fg-tertiary">
                  等 {deleteConfirm.length} 个条目…
                </p>
              )}
              <p className="pt-1">此操作不可撤销。</p>
            </div>
          )}
          <button
            type="button"
            onClick={() => void runDelete(deleteConfirm, false)}
            className="rounded-xl bg-red-600 px-4 py-3 text-body font-medium text-white active:bg-red-500"
          >
            删除
          </button>
          {canQuickDelete(deleteConfirm) && (
            <button
              type="button"
              onClick={() => void runDelete(deleteConfirm, true)}
              className="rounded-xl bg-fill px-4 py-3 text-left active:bg-state-mid"
            >
              <span className="block text-body font-medium text-red-400">
                快速删除
              </span>
              <span className="mt-0.5 block text-meta text-fg-tertiary">
                打包成一条 rm 命令执行，大目录更快
              </span>
            </button>
          )}
          <button
            type="button"
            onClick={() => setDeleteConfirm([])}
            className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
          >
            取消
          </button>
        </div>
      </MobileSheet>

      <MobileSheet
        open={showNewMenu}
        onClose={() => setShowNewMenu(false)}
        title="新建"
      >
        <div className="flex flex-col gap-2 px-4 pb-4">
          <button
            type="button"
            onClick={() => {
              setShowNewMenu(false);
              setNewFolderName('');
              setShowNewFolder(true);
            }}
            className="rounded-xl bg-fill px-4 py-3 text-left text-body text-fg active:bg-state-mid"
          >
            新建文件夹
          </button>
          <button
            type="button"
            onClick={() => {
              setShowNewMenu(false);
              setNewFileName('');
              setNewFileError(null);
              setShowNewFile(true);
            }}
            className="rounded-xl bg-fill px-4 py-3 text-left text-body text-fg active:bg-state-mid"
          >
            新建文件
          </button>
          <button
            type="button"
            onClick={() => setShowNewMenu(false)}
            className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
          >
            取消
          </button>
        </div>
      </MobileSheet>

      <MobileSheet
        open={showNewFile}
        onClose={() => setShowNewFile(false)}
        title="新建文件"
        footer={
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => setShowNewFile(false)}
              className="flex-1 rounded-xl bg-fill px-4 py-3 text-body text-fg-secondary active:bg-state-mid"
            >
              取消
            </button>
            <button
              type="button"
              onClick={() => void handleMkfile()}
              disabled={!newFileName.trim()}
              className="flex-1 rounded-xl bg-indigo-600 px-4 py-3 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-40"
            >
              创建
            </button>
          </div>
        }
      >
        <div className="px-4 pb-3">
          <input
            type="text"
            value={newFileName}
            onChange={(e) => {
              setNewFileName(e.target.value);
              setNewFileError(null);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void handleMkfile();
            }}
            placeholder="文件名称"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            className="w-full rounded-lg field px-3 py-2.5 text-body text-fg"
            autoFocus
          />
          {newFileError && (
            <p role="alert" className="mt-2 break-words text-meta text-red-400">
              {newFileError}
            </p>
          )}
        </div>
      </MobileSheet>

      <MobileSheet
        open={extractEntry != null}
        onClose={() => setExtractEntry(null)}
        title="解压文件"
      >
        <div className="flex flex-col gap-2 px-4 pb-4">
          <p className="break-all pb-1 text-body text-fg-secondary">
            将「{extractEntry?.name}」解压到{' '}
            <span className="text-fg-secondary">{currentPath}</span>
            ，选择解压位置：
          </p>
          <button
            type="button"
            onClick={() => {
              if (!extractEntry) return;
              const stem = archiveStem(extractEntry.name);
              void handleExtract(
                extractEntry,
                joinRemotePath(currentPath, stem),
              );
            }}
            className="rounded-xl bg-fill px-4 py-3 text-left active:bg-state-mid"
          >
            <span className="block text-body font-medium text-fg">
              解压到同名子文件夹
            </span>
            <span className="mt-0.5 block break-all text-meta text-fg-tertiary">
              在当前目录下创建「
              {extractEntry ? archiveStem(extractEntry.name) : ''}
              」文件夹并解压到其中
            </span>
          </button>
          <button
            type="button"
            onClick={() => {
              if (!extractEntry) return;
              void handleExtract(extractEntry, currentPath);
            }}
            className="rounded-xl bg-fill px-4 py-3 text-left active:bg-state-mid"
          >
            <span className="block text-body font-medium text-fg">
              解压到当前目录
            </span>
            <span className="mt-0.5 block text-meta text-fg-tertiary">
              直接解压到当前目录，保留压缩包内部结构
            </span>
          </button>
          <button
            type="button"
            onClick={() => setExtractEntry(null)}
            className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
          >
            取消
          </button>
        </div>
      </MobileSheet>

      {compressDir && (
        <MobileCompressSheet
          open
          sessionId={sessionId}
          remoteDir={compressDir}
          onClose={() => setCompressDir(null)}
          onCompressed={() => {
            if (parentPath(compressDir) === currentPath) void loadDirectory(currentPath);
          }}
        />
      )}

      <MobileSheet
        open={renameEntry != null}
        onClose={() => setRenameEntry(null)}
        title="重命名"
        footer={
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => setRenameEntry(null)}
              className="flex-1 rounded-xl bg-fill px-4 py-3 text-body text-fg-secondary active:bg-state-mid"
            >
              取消
            </button>
            <button
              type="button"
              onClick={() => void handleRename()}
              disabled={!renameValue.trim()}
              className="flex-1 rounded-xl bg-indigo-600 px-4 py-3 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-40"
            >
              确定
            </button>
          </div>
        }
      >
        <div className="px-4 pb-3">
          <input
            type="text"
            value={renameValue}
            onChange={(e) => setRenameValue(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void handleRename();
            }}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            className="w-full rounded-lg field px-3 py-2.5 text-body text-fg"
            autoFocus
          />
        </div>
      </MobileSheet>

      {previewFile && (
        <MobileImageViewer
          key={`${sessionId}:${previewFile.path}`}
          open={!!previewFile}
          fileHost={filePlugins.forPreview}
          source={{ kind: 'sftp', sessionId, filePath: previewFile.path }}
          fileName={previewFile.name}
          fileSize={previewFile.size}
          onClose={() => setPreviewFile(null)}
          onCloseStart={() => {
            filePlugins.closePreview();
            handleViewerCloseStart();
          }}
        />
      )}
    </div>
  </>);
}

/** 「返回 X」里的 X：与底部页签的名字一致。 */
const RETURN_TAB_LABEL: Record<MobileTabId, string> = {
  terminal: '终端',
  agent: '对话',
  files: '文件',
  settings: '设置',
};

function TransferBar({
  statusText,
  written,
  total,
  onCancel,
}: {
  statusText: string;
  written: number;
  total: number;
  onCancel?: () => void;
}) {
  const pct = transferProgressPercent(written, total);
  return (
    <div className="flex flex-shrink-0 flex-col gap-1 border-t border-edge-subtle bg-surface/80 px-3 py-2">
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate text-meta text-fg-secondary">
          {statusText}
        </span>
        {onCancel && (
          <button
            type="button"
            onClick={onCancel}
            className="flex-shrink-0 rounded-md bg-zinc-700/60 px-2 py-0.5 text-meta text-fg-secondary"
          >
            取消
          </button>
        )}
      </div>
      {total > 0 && (
        <div className="h-1 w-full overflow-hidden rounded-full bg-zinc-700">
          <div
            className="h-full rounded-full bg-indigo-500 transition-[width] duration-200"
            style={{ width: `${pct}%` }}
          />
        </div>
      )}
    </div>
  );
}

/** 条目操作面板里的一项，与本页其它面板（新建、解压）的选项同一个样子。 */
function SheetAction({
  children,
  danger = false,
  disabled = false,
  onClick,
}: {
  children: string;
  danger?: boolean;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className={`rounded-xl bg-fill px-4 py-3 text-left text-body active:bg-state-mid disabled:opacity-40 ${
        danger ? 'text-red-400' : 'text-fg'
      }`}
    >
      {children}
    </button>
  );
}

/**
 * 顶部传输条（上传/下载各一条）：自己订阅活动条目。
 *
 * 进度每个 tick 都会替换条目对象引用——订阅放在这里，进度更新只重渲染
 * 这一小块；宿主（MobileFilesHost）只订阅「有无活动传输」的布尔，整页
 * 文件列表不再随传输进度调和。抽离本身不改渲染内容与交互。
 */
function MobileTransferBars({ sessionId }: { sessionId: string }) {
  const uploadItem = useTransferStore((s) => selectActiveOf(s, 'upload'));
  const downloadItem = useTransferStore((s) => selectActiveOf(s, 'download'));
  return (
    <>
      {uploadItem?.sessionId === sessionId && (
        <TransferBar
          statusText={uploadItem.statusText}
          written={uploadItem.written}
          total={uploadItem.total}
          onCancel={
            uploadItem.status === 'active' && uploadItem.phase !== 'extracting'
              ? () => cancelTransfer(uploadItem.id)
              : undefined
          }
        />
      )}
      {downloadItem?.sessionId === sessionId && (
        <TransferBar
          statusText={downloadItem.statusText}
          written={downloadItem.written}
          total={downloadItem.total}
          onCancel={
            downloadItem.status === 'active'
              ? () => cancelTransfer(downloadItem.id)
              : undefined
          }
        />
      )}
    </>
  );
}
