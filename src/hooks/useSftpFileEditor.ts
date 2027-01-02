import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import type { EditorState, Text } from '@codemirror/state';
import { readDocText, type EditorVariant } from '@/lib/codeEditor';
import { decideSaveAction, isFileMissingMessage } from '@/lib/editorModel';
import { hasModuleHost, requestSaveAction } from '@/lib/pluginModules';
import { getErrorMessage } from '@/lib/sftp-helpers';
import { sftpGetMtime, sftpReadFile, sftpWriteFile } from '@/lib/tauri';
import { useAnimatedClose } from './useAnimatedPresence';
import { useCodeEditorView } from './useCodeEditorView';

export interface SftpFileEditorProps {
  open: boolean;
  /** 隐藏的手机会话保留草稿，但不能继续向插件交付内容。 */
  visible?: boolean;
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

const overwritePrompts = {
  external: {
    title: '文件已被外部修改',
    message: '此文件在编辑期间被其他程序修改过。覆盖将丢失外部修改。',
  },
  plugin: {
    title: '插件要求确认保存',
    message: '要用当前草稿覆盖远程文件吗？取消后可继续编辑。',
  },
};
type OverwriteReason = keyof typeof overwritePrompts;

/**
 * 每次打开文件独有的读写状态。组件按会话和文件重新挂载，回执还要认准具体的
 * EditorView：即使关掉又重开同一路径，旧写入也不能更新新基线或关掉新编辑器。
 */
export function useSftpFileEditor(
  { sessionId, filePath, fileName, visible = true, onClose, onCloseStart, onSaved }: SftpFileEditorProps,
  variant: EditorVariant,
  onState: (state: EditorState) => void,
) {
  const baseline = useRef<Baseline | null>(null);
  const busy = useRef(false);
  const pendingDecision = useRef<AbortController | null>(null);
  const discard = useRef(false);
  const savedTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedIndicator, setSavedIndicator] = useState(false);
  const [closeConfirmOpen, setCloseConfirmOpen] = useState(false);
  const [overwriteIntent, setOverwriteIntent] = useState<SaveIntent | null>(null);
  // 手机抽屉收起时仍会显示内容，保留最后一次确认的文案。
  const [overwriteReason, setOverwriteReason] = useState<OverwriteReason>('external');
  const defaultIntent: SaveIntent = 'stay';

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
      pendingDecision.current?.abort();
      destroy();
      if (savedTimer.current !== null) clearTimeout(savedTimer.current);
    };
  }, [sessionId, filePath, create, destroy, onState]);

  // 隐藏时保留草稿。只撤销尚未提交的保存，已发出的写入仍需更新本文件的基线。
  useLayoutEffect(() => {
    if (visible || !pendingDecision.current) return;
    pendingDecision.current.abort();
    pendingDecision.current = null;
    busy.current = false;
    setSaving(false);
  }, [visible]);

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

  async function probeMtime() {
    try {
      return await sftpGetMtime(sessionId, filePath);
    } catch (err) {
      if (isFileMissingMessage(getErrorMessage(err))) throw new Error('文件已不存在，无法保存');
      // 其他探测错误仍尝试保存，沿用原策略。
      return null;
    }
  }

  async function save(intent: SaveIntent, confirmed?: OverwriteReason) {
    const view = viewRef.current;
    const base = baseline.current;
    if (!visible || !view || !base || busy.current || closing || (!confirmed && overwriteIntent)) return;

    // 快捷键不受按钮 disabled 约束，从首次 mtime 探测起就只允许一次保存。
    // EditorState 不可变；探测期间的输入也不能混进用户点击时提交的快照。
    busy.current = true;
    const snapshot = view.state;
    const decision = new AbortController();
    pendingDecision.current = decision;
    const current = () => viewRef.current === view && !decision.signal.aborted;
    setCloseConfirmOpen(false);
    setOverwriteIntent(null);
    setSaving(true);
    setSavedIndicator(false);
    setError(null);
    try {
      // 确认覆盖只跳过模块，不允许重建等待期间已被删除的文件。
      let mtime = await probeMtime();
      if (!current()) return;
      let reason: OverwriteReason | undefined;
      if (!confirmed) {
        const action = await requestSaveAction(mtime, base.mtime, decision.signal);
        if (!current()) return;
        if (action === 'cancel') {
          setError('保存模块已取消保存，修改仍保留在编辑器中');
          return;
        }
        if (action === 'conflict') {
          reason = 'plugin';
        } else if (hasModuleHost()) {
          // 模块可以等待用户交互；直接保存前也要复核远端。
          mtime = await probeMtime();
          if (!current()) return;
        }
      }
      // 已确认插件请求不等于知情同意丢弃外部修改。
      if (confirmed !== 'external' && decideSaveAction(mtime, base.mtime) === 'conflict') {
        reason = 'external';
      }
      if (reason) {
        setOverwriteReason(reason);
        setOverwriteIntent(intent);
        return;
      }

      pendingDecision.current = null;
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
        requestClose();
      } else {
        setSavedIndicator(true);
        if (savedTimer.current !== null) clearTimeout(savedTimer.current);
        savedTimer.current = setTimeout(() => setSavedIndicator(false), 2000);
      }
    } catch (err) {
      if (current()) setError(`保存失败：${getErrorMessage(err)}`);
    } finally {
      if (current()) {
        pendingDecision.current = null;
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
    overwritePrompt: overwritePrompts[overwriteReason],
    cancelOverwrite: () => setOverwriteIntent(null),
    confirmOverwrite: () => {
      if (overwriteIntent) void save(overwriteIntent, overwriteReason);
    },
  };
}
