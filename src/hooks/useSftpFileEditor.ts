import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import type { EditorState, Text } from '@codemirror/state';
import { readDocText, type EditorVariant } from '@/lib/codeEditor';
import { decideSaveAction, isFileMissingMessage } from '@/lib/editorModel';
import { getErrorMessage } from '@/lib/sftp-helpers';
import { sftpGetMtime, sftpReadFile, sftpWriteFile } from '@/lib/tauri';
import { useAnimatedClose } from './useAnimatedPresence';
import { useCodeEditorView } from './useCodeEditorView';

export interface SftpFileEditorProps {
  open: boolean;
  sessionId: string;
  filePath: string;
  fileName: string;
  fileSize: number;
  onClose: () => void;
  /** 退出动画开始时调用。 */
  onCloseStart?: () => void;
  /** 只刷新目录；是否能关闭由编辑器在回调后判断。 */
  onSaved: () => void | Promise<void>;
}

interface Baseline {
  doc: Text;
  mtime: number;
  hasBom: boolean;
}
type SaveIntent = 'stay' | 'close';

/**
 * 每次打开文件独有的读写状态。组件按会话和文件重新挂载，回执还要认准具体的
 * EditorView：即使关掉又重开同一路径，旧写入也不能更新新基线或关掉新编辑器。
 */
export function useSftpFileEditor(
  { sessionId, filePath, fileName, onClose, onCloseStart, onSaved }: SftpFileEditorProps,
  variant: EditorVariant,
  onState: (state: EditorState) => void,
) {
  const baseline = useRef<Baseline | null>(null);
  const busy = useRef(false);
  const discard = useRef(false);
  const savedTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedIndicator, setSavedIndicator] = useState(false);
  const [closeConfirmOpen, setCloseConfirmOpen] = useState(false);
  const [overwriteIntent, setOverwriteIntent] = useState<SaveIntent | null>(null);
  const defaultIntent = variant === 'desktop' ? 'close' : 'stay';

  const { containerRef, viewRef, create, destroy } = useCodeEditorView({
    fileName,
    variant,
    onSave: () => void save(defaultIntent),
    onUpdate: ({ state, docChanged }) => {
      if (docChanged && baseline.current) {
        setDirty(!state.doc.eq(baseline.current.doc));
        setSavedIndicator(false);
      }
      onState(state);
    },
  });

  // 切换文件 / 卸载时同步失效，不能让旧 Promise 在下一轮被动 effect 前关掉新文件。
  useLayoutEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const { content, mtime, hasBom } = await sftpReadFile(sessionId, filePath);
        if (cancelled) return;
        const view = await create(content, () => cancelled);
        if (!view || cancelled) return;
        baseline.current = { doc: view.state.doc, mtime, hasBom };
        onState(view.state);
      } catch (err) {
        if (!cancelled) setError(getErrorMessage(err));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();

    return () => {
      cancelled = true;
      destroy();
      if (savedTimer.current !== null) clearTimeout(savedTimer.current);
    };
  }, [sessionId, filePath, create, destroy, onState]);

  const isDirty = useCallback(() => {
    const view = viewRef.current;
    return !!view && !!baseline.current && !view.state.doc.eq(baseline.current.doc);
  }, [viewRef]);

  const { closing, requestClose, onAnimationEnd } = useAnimatedClose(() => {
    // 退出动画期间仍可能收到输入法提交的最后一笔。
    if (discard.current || !isDirty()) onClose();
  }, onCloseStart);

  const handleClose = useCallback(() => {
    if (busy.current || closing) return;
    if (isDirty()) setCloseConfirmOpen(true);
    else requestClose();
  }, [closing, isDirty, requestClose]);

  async function save(intent: SaveIntent, overwrite = false) {
    const view = viewRef.current;
    const base = baseline.current;
    if (!view || !base || busy.current || closing) return;

    // 快捷键不受按钮 disabled 约束，从首次 mtime 探测起就只允许一次保存。
    // EditorState 不可变；探测期间的输入也不能混进用户点击时提交的快照。
    busy.current = true;
    const snapshot = view.state;
    const current = () => viewRef.current === view;
    setCloseConfirmOpen(false);
    setOverwriteIntent(null);
    setSaving(true);
    setSavedIndicator(false);
    setError(null);
    try {
      if (!overwrite) {
        let mtime: number | null = null;
        try {
          mtime = await sftpGetMtime(sessionId, filePath);
        } catch (err) {
          if (!current()) return;
          if (isFileMissingMessage(getErrorMessage(err))) {
            setError('文件已不存在，无法保存');
            return;
          }
          // 其他探测错误仍尝试保存，沿用原策略。
        }
        if (!current()) return;
        if (decideSaveAction(mtime, base.mtime) === 'conflict') {
          setOverwriteIntent(intent);
          return;
        }
      }

      await sftpWriteFile(sessionId, filePath, readDocText(snapshot), base.hasBom);
      if (!current()) return;
      base.doc = snapshot.doc;
      setDirty(isDirty());
      try {
        const mtime = await sftpGetMtime(sessionId, filePath);
        if (!current()) return;
        base.mtime = mtime;
      } catch {
        // 已成功写入；取不到新时间戳时保留原值，下次探测仍会检查冲突。
      }
      if (!current()) return;
      try {
        await onSaved();
      } catch (err) {
        if (current()) setError(`文件已写入，但刷新目录失败：${getErrorMessage(err)}`);
        return;
      }

      // 写入、更新时间戳和刷新通知都可能让出控制权。只在最后一步判断是否能关闭；
      // 不能用点击时闭包里的 dirty，也不能用写入刚成功时的判断。
      if (!current() || isDirty()) return;
      if (intent === 'close') {
        if (variant === 'desktop') onClose();
        else requestClose();
      } else {
        setSavedIndicator(true);
        if (savedTimer.current !== null) clearTimeout(savedTimer.current);
        savedTimer.current = setTimeout(() => setSavedIndicator(false), 2000);
      }
    } catch (err) {
      if (current()) setError(`保存失败：${getErrorMessage(err)}`);
    } finally {
      if (current()) {
        busy.current = false;
        setSaving(false);
      }
    }
  }

  return {
    containerRef, viewRef, loading, saving, dirty, error, setError, savedIndicator,
    closing, onAnimationEnd, handleClose, closeConfirmOpen, setCloseConfirmOpen,
    handleSave: () => void save(defaultIntent),
    saveAndClose: () => {
      if (closeConfirmOpen) void save('close');
    },
    discardAndClose: () => {
      if (!closeConfirmOpen || busy.current) return;
      discard.current = true;
      setCloseConfirmOpen(false);
      requestClose();
    },
    overwriteConfirmOpen: overwriteIntent !== null,
    cancelOverwrite: () => setOverwriteIntent(null),
    confirmOverwrite: () => {
      if (overwriteIntent) void save(overwriteIntent, true);
    },
  };
}
