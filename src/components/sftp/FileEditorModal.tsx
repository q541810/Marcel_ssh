import { useState, useCallback } from 'react';
import { createPortal } from 'react-dom';
import type { EditorState } from '@codemirror/state';
import { formatSize } from '@/lib/sftp-helpers';
import { useSftpFileEditor, type SftpFileEditorProps } from '@/hooks/useSftpFileEditor';
import { useEscapeLayer } from '@/hooks/useEscapeLayer';
import { FileEditorServices } from './FileEditorServices';

export default function FileEditorModal(props: SftpFileEditorProps) {
  if (!props.open) return null;
  return <DesktopEditor key={JSON.stringify([props.sessionId, props.filePath])} {...props} />;
}

function DesktopEditor(props: SftpFileEditorProps) {
  const { filePath, fileSize } = props;
  const [lineCount, setLineCount] = useState(0);
  const updateLineCount = useCallback((state: EditorState) => setLineCount(state.doc.lines), []);
  const {
    containerRef: editorContainerRef, viewRef, loading, saving, dirty, error, setError,
    closing, onAnimationEnd: onExitAnimationEnd, handleClose, closeConfirmOpen, setCloseConfirmOpen,
    handleSave, saveAndClose, discardAndClose, overwriteConfirmOpen, overwritePrompt, cancelOverwrite, confirmOverwrite,
  } = useSftpFileEditor(props, 'desktop', updateLineCount);

  useEscapeLayer(!closing, overwriteConfirmOpen ? cancelOverwrite : handleClose);

  return createPortal(
    <div className="fixed inset-0 z-50 flex items-center justify-center">
      <div
        className={`absolute inset-0 bg-black/60 backdrop-blur-sm ${
          closing ? 'modal-backdrop-exit' : 'modal-backdrop-enter'
        }`}
        onClick={handleClose}
      />

      <div
        onAnimationEnd={onExitAnimationEnd}
        className={`relative w-full max-w-5xl mx-4 h-[85vh] rounded-2xl bg-surface-raised border border-edge shadow-2xl flex flex-col overflow-hidden ${
          closing ? 'modal-panel-exit' : 'modal-panel-enter'
        }`}
      >
        {/* Header */}
        <div className="flex items-center justify-between px-4 py-3 border-b border-edge flex-shrink-0">
          <div className="flex items-center gap-2 min-w-0">
            <svg className="w-4 h-4 text-fg-secondary flex-shrink-0" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z" />
            </svg>
            <h2 className="text-read font-medium text-fg truncate">{filePath}</h2>
          </div>
          <button
            onClick={handleClose}
            className="text-fg-secondary hover:text-fg text-xl leading-none p-1"
            aria-label="关闭"
          >
            &times;
          </button>
        </div>

        {/* Info bar */}
        <div className="flex items-center gap-4 px-4 py-1.5 border-b border-edge/50 bg-surface-raised/50 flex-shrink-0">
          <span className="text-meta text-fg-tertiary">
            大小: <span className="text-fg-secondary">{formatSize(fileSize)}</span>
          </span>
          <span className="text-meta text-fg-tertiary">
            行数: <span className="text-fg-secondary">{loading ? '-' : lineCount}</span>
          </span>
          <span className="text-meta text-fg-tertiary">
            编码: <span className="text-fg-secondary">UTF-8</span>
          </span>
          {dirty && <span className="text-meta text-amber-400 ml-auto">未保存</span>}
        </div>

        <FileEditorServices sessionId={props.sessionId} fileName={props.fileName}
          viewRef={viewRef} mobile={false}
          active={props.visible !== false && !loading && !saving && !closing && !closeConfirmOpen && !overwriteConfirmOpen} />
        {error && (
          <div className="flex items-center justify-between px-3 py-2 bg-red-500/10 border-b border-red-500/20 text-meta text-red-300 flex-shrink-0">
            <span>{error}</span>
            <div className="flex gap-2">
              <button onClick={handleSave} disabled={saving} className="text-red-400 hover:text-red-200">重试</button>
              <button onClick={() => setError(null)} className="text-red-400 hover:text-red-200">✕</button>
            </div>
          </div>
        )}

        {/* Body */}
        <div className="flex-1 min-h-0 flex flex-col relative">
          {loading && (
            <div className="absolute inset-0 flex items-center justify-center bg-surface z-10">
              <div className="flex items-center gap-2 text-read text-fg-secondary">
                <svg className="w-4 h-4 animate-spin" fill="none" viewBox="0 0 24 24">
                  <circle className="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="4" />
                  <path className="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z" />
                </svg>
                正在加载文件...
              </div>
            </div>
          )}

          <div ref={editorContainerRef} className="flex-1 min-h-0" />
        </div>

        {/* Footer */}
        <div className="flex items-center justify-end gap-2 px-4 py-2.5 border-t border-edge flex-shrink-0">
          <button
            type="button"
            onClick={handleClose}
            className="px-3 py-1.5 rounded-lg text-meta text-fg-secondary bg-zinc-700 hover:bg-state-strong"
          >
            取消
          </button>
          <button
            type="button"
            onClick={handleSave}
            disabled={saving}
            className="flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-meta text-white bg-indigo-600 hover:bg-indigo-500 disabled:opacity-50"
          >
            {saving ? (
              <>
                <svg className="w-3 h-3 animate-spin" fill="none" viewBox="0 0 24 24">
                  <circle className="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="4" />
                  <path className="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4zm2 5.291A7.962 7.962 0 014 12H0c0 3.042 1.135 5.824 3 7.938l3-2.647z" />
                </svg>
                保存中...
              </>
            ) : (
              <>
                <svg className="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M8 7H5a2 2 0 00-2 2v9a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-3m-1 4l-3 3m0 0l-3-3m3 3V4" />
                </svg>
                保存 (Ctrl+S)
              </>
            )}
          </button>
        </div>

        {/* Close confirmation dialog */}
        {closeConfirmOpen && (
          <div className="modal-backdrop-enter absolute inset-0 z-20 flex items-center justify-center bg-black/60 backdrop-blur-sm">
            <div className="modal-panel-enter w-80 rounded-xl bg-surface-raised border border-edge shadow-2xl p-4">
              <h3 className="text-read font-semibold text-fg mb-2">未保存的修改</h3>
              <p className="text-meta text-fg-secondary mb-4">
                文件有未保存的修改，是否在关闭前保存？
              </p>
              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  onClick={discardAndClose}
                  className="px-3 py-1.5 rounded-lg text-meta text-fg-secondary bg-zinc-700 hover:bg-state-strong"
                >
                  放弃
                </button>
                <button
                  type="button"
                  onClick={saveAndClose}
                  className="px-3 py-1.5 rounded-lg text-meta text-white bg-indigo-600 hover:bg-indigo-500"
                >
                  保存
                </button>
                <button
                  type="button"
                  onClick={() => setCloseConfirmOpen(false)}
                  className="px-3 py-1.5 rounded-lg text-meta text-fg-secondary bg-zinc-700 hover:bg-state-strong"
                >
                  取消
                </button>
              </div>
            </div>
          </div>
        )}

        {/* Overwrite confirmation dialog */}
        {overwriteConfirmOpen && (
          <div className="modal-backdrop-enter absolute inset-0 z-20 flex items-center justify-center bg-black/60 backdrop-blur-sm">
            <div className="modal-panel-enter w-80 rounded-xl bg-surface-raised border border-edge shadow-2xl p-4">
              <h3 className="text-read font-semibold text-amber-300 mb-2">{overwritePrompt.title}</h3>
              <p className="text-meta text-fg-secondary mb-4">{overwritePrompt.message}</p>
              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  onClick={cancelOverwrite}
                  className="px-3 py-1.5 rounded-lg text-meta text-fg-secondary bg-zinc-700 hover:bg-state-strong"
                >
                  取消
                </button>
                <button
                  type="button"
                  onClick={confirmOverwrite}
                  className="px-3 py-1.5 rounded-lg text-meta text-white bg-amber-600 hover:bg-amber-500"
                >
                  覆盖保存
                </button>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>,
    document.body,
  );
}
