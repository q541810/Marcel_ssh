import { SessionCountButton } from './MobileSessionSwitcher';
import { useMobileSessions } from './mobileSessions';
import { useCallback, useEffect, useState } from 'react';
import { ChevronLeft, Loader2, Redo2, Undo2 } from 'lucide-react';
import { redo, redoDepth, undo, undoDepth } from '@codemirror/commands';
import type { EditorState } from '@codemirror/state';
import { formatSize } from '@/lib/sftp-helpers';
import { useSftpFileEditor, type SftpFileEditorProps } from '@/hooks/useSftpFileEditor';
import { FileEditorServices } from '@/components/sftp/FileEditorServices';
import MobileSheet from './ui/MobileSheet';
import MobileFullscreenPage from './ui/MobileFullscreenPage';

export default function MobileFileEditor(props: SftpFileEditorProps) {
  if (!props.open) return null;
  return <MobileEditor key={JSON.stringify([props.sessionId, props.filePath])} {...props} />;
}

function MobileEditor(props: SftpFileEditorProps) {
  const { sessionId, fileName, fileSize } = props;
  const [canUndoNow, setCanUndoNow] = useState(false);
  const [canRedoNow, setCanRedoNow] = useState(false);
  const updateHistory = useCallback((state: EditorState) => {
    setCanUndoNow(undoDepth(state) > 0);
    setCanRedoNow(redoDepth(state) > 0);
  }, []);
  const {
    containerRef: editorContainerRef, viewRef, loading, saving, dirty, error, setError, savedIndicator,
    closing, onAnimationEnd: onExitAnimationEnd, handleClose, closeConfirmOpen, setCloseConfirmOpen,
    handleSave, saveAndClose, discardAndClose, overwriteConfirmOpen, overwritePrompt, cancelOverwrite, confirmOverwrite,
  } = useSftpFileEditor(props, 'mobile', updateHistory);

  useEffect(() => {
    if (!dirty) return;
    const { update } = useMobileSessions.getState();
    update(sessionId, { dirtyFile: fileName });
    return () => update(sessionId, { dirtyFile: undefined });
  }, [dirty, sessionId, fileName]);

  // 撤销/重做就是 CodeMirror 的命令（与桌面快捷键同一份历史），它自己会把光标滚进视野
  const handleUndo = () => {
    if (viewRef.current) undo(viewRef.current);
  };
  const handleRedo = () => {
    if (viewRef.current) redo(viewRef.current);
  };

  return (
    <MobileFullscreenPage
      region="mobile-file-editor"
      closing={closing}
      onExitAnimationEnd={onExitAnimationEnd}
      // Android back gesture = header back button (dirty check included).
      onBack={handleClose}
    >
      {/* Header */}
      <header
        className="flex flex-shrink-0 items-center gap-1 border-b border-edge-subtle px-1 py-2"
        style={{ paddingTop: 'max(0.5rem, var(--safe-top))' }}
      >
        <button
          type="button"
          onClick={handleClose}
          className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft"
          aria-label="返回"
        >
          <ChevronLeft className="h-5 w-5" />
        </button>
        <div className="min-w-0 flex-1">
          <div className="truncate text-body font-medium text-fg">
            {fileName}
            {dirty && <span className="ml-1 text-amber-400">●</span>}
          </div>
          <div className="text-caption text-fg-tertiary">
            {formatSize(fileSize)}
            {savedIndicator && (
              <span className="ml-2 text-emerald-400">已保存</span>
            )}
          </div>
        </div>
        <SessionCountButton />
        {/* 按下时不抢焦点：编辑器正在输入时点按钮不能把软键盘收起来 */}
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={handleUndo}
          disabled={loading || !canUndoNow}
          className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft disabled:opacity-30"
          aria-label="撤销"
        >
          <Undo2 className="h-5 w-5" />
        </button>
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={handleRedo}
          disabled={loading || !canRedoNow}
          className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft disabled:opacity-30"
          aria-label="重做"
        >
          <Redo2 className="h-5 w-5" />
        </button>
        <button
          type="button"
          onClick={handleSave}
          disabled={saving || loading || !dirty}
          className="mr-2 flex-shrink-0 rounded-lg bg-indigo-600 px-4 py-2 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-40"
        >
          {saving ? '保存中…' : '保存'}
        </button>
      </header>

      <FileEditorServices sessionId={sessionId} fileName={fileName} viewRef={viewRef} mobile
        active={props.visible !== false && !loading && !saving && !closing && !closeConfirmOpen && !overwriteConfirmOpen} />
      {error && (
        <div className="flex flex-shrink-0 items-center justify-between border-b border-red-500/20 bg-red-500/10 px-3 py-2 text-meta text-red-300">
          <span className="min-w-0 flex-1 break-words">{error}</span>
          <button
            type="button"
            onClick={() => setError(null)}
            className="ml-2 flex-shrink-0 p-1 text-red-400"
            aria-label="关闭错误"
          >
            ✕
          </button>
        </div>
      )}

      {/* Body：容器始终在，加载态盖在上面（view 要挂在已存在的容器里） */}
      <div className="relative min-h-0 flex-1">
        {loading && (
          <div className="absolute inset-0 z-10 flex items-center justify-center gap-2 bg-surface-sunken text-body text-fg-secondary">
            <Loader2 className="h-4 w-4 animate-spin" />
            正在加载文件…
          </div>
        )}
        <div ref={editorContainerRef} className="h-full" />
      </div>

      {/* Unsaved changes sheet */}
      <MobileSheet
        open={closeConfirmOpen}
        onClose={() => setCloseConfirmOpen(false)}
        title="未保存的修改"
      >
        <div className="flex flex-col gap-2 px-4 pb-4">
          <p className="pb-1 text-body text-fg-secondary">
            文件有未保存的修改，是否在关闭前保存？
          </p>
          <button
            type="button"
            onClick={saveAndClose}
            className="rounded-xl bg-indigo-600 px-4 py-3 text-body font-medium text-white active:bg-indigo-500"
          >
            保存并关闭
          </button>
          <button
            type="button"
            onClick={discardAndClose}
            className="rounded-xl bg-fill px-4 py-3 text-body text-red-300 active:bg-state-mid"
          >
            放弃修改
          </button>
          <button
            type="button"
            onClick={() => setCloseConfirmOpen(false)}
            className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
          >
            继续编辑
          </button>
        </div>
      </MobileSheet>

      {/* Overwrite confirmation sheet */}
      <MobileSheet
        open={overwriteConfirmOpen}
        onClose={cancelOverwrite}
        title={overwritePrompt.title}
      >
        <div className="flex flex-col gap-2 px-4 pb-4">
          <p className="pb-1 text-body text-fg-secondary">{overwritePrompt.message}</p>
          <button
            type="button"
            onClick={confirmOverwrite}
            className="rounded-xl bg-amber-600 px-4 py-3 text-body font-medium text-white active:bg-amber-500"
          >
            覆盖保存
          </button>
          <button
            type="button"
            onClick={cancelOverwrite}
            className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
          >
            取消
          </button>
        </div>
      </MobileSheet>
    </MobileFullscreenPage>
  );
}
