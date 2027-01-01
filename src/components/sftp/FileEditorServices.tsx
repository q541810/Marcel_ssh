import { useEffect, useState, type RefObject } from 'react';
import { isolateHistory } from '@codemirror/commands';
import { Text } from '@codemirror/state';
import type { EditorView } from '@codemirror/view';
import { Eye, PencilLine, X } from 'lucide-react';
import { readDocText } from '@/lib/codeEditor';
import { getErrorMessage } from '@/lib/errors';
import { pluginProviders, subscribePluginChanges } from '@/lib/localPlugins';
import type { TextServiceKind } from '@/lib/pluginFileServices';
import { useFileServiceReview } from './useFileServiceReview';

interface Props {
  sessionId: string;
  fileName: string;
  viewRef: RefObject<EditorView | null>;
  mobile: boolean;
  active: boolean;
}

/** 只在编辑器里主动点击时分享当前草稿。打开文件、浏览目录、自动保存均不触发。 */
export function FileEditorServices({ sessionId, fileName, viewRef, mobile, active }: Props) {
  const [enabled, setEnabled] = useState<TextServiceKind[]>([]);
  const [error, setError] = useState('');
  const service = useFileServiceReview(sessionId, fileName, mobile, active);
  useEffect(() => {
    // 一次打开只查一次入口。保存、冲突提示和输入不需要刷新其他插件的服务选择。
    if (!('__TAURI_INTERNALS__' in window)) return;
    let sequence = 0;
    const update = async () => {
      const id = ++sequence;
      try {
        const bindings = await pluginProviders();
        if (id !== sequence) return;
        setEnabled(bindings.flatMap(({ kind, pluginId }) =>
          pluginId && (kind === 'filePreview' || kind === 'fileEdit') ? [kind] : []));
        setError('');
      } catch (e) {
        if (id === sequence) setError(getErrorMessage(e));
      }
    };
    void update();
    const unsubscribe = subscribePluginChanges(update);
    return () => { ++sequence; unsubscribe(); };
  }, []);

  async function run(kind: TextServiceKind) {
    const view = viewRef.current;
    if (!view || !active) return;
    setError('');
    const state = view.state;
    try {
      await service.text({
        kind, name: fileName, text: readDocText(state),
        check() {
          if (viewRef.current !== view || view.state.doc !== state.doc) {
            throw new Error('草稿已变化，已保留新内容。请重新运行插件。');
          }
        },
        replace(text) {
          // 通过文档行替换，沿用原编辑器的换行格式、撤销栈和未保存标志。
          const insert = Text.of(text.split(/\r\n?|\n/));
          if (!insert.eq(state.doc)) {
            view.dispatch({
              changes: { from: 0, to: state.doc.length, insert }, userEvent: 'input.replace',
              annotations: isolateHistory.of('full'),
            });
          }
        },
      });
    } catch (e) {
      setError(getErrorMessage(e));
    }
  }

  if (!enabled.length && !error) return service.review;
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-edge-subtle px-3 py-1.5 text-meta">
      {enabled.map((kind) => (
        <button type="button" key={kind} disabled={!active} onClick={() => void run(kind)}
          className="pressable focus-ring hit-area inline-flex items-center gap-1 rounded-lg bg-fill-soft px-2.5 py-1.5 text-fg hover:bg-fill active:bg-fill-strong disabled:text-fg-disabled">
          {kind === 'filePreview' ? <Eye size={14} aria-hidden /> : <PencilLine size={14} aria-hidden />}
          {kind === 'filePreview' ? '插件预览' : '插件编辑'}
        </button>
      ))}
      {error && (
        <div role="alert" className="flex min-w-0 flex-1 items-center gap-2 text-red-400">
          <span className="min-w-0 flex-1 break-words">{error}</span>
          <button type="button" className="hit-area focus-ring" onClick={() => setError('')} aria-label="关闭插件提示">
            <X size={14} />
          </button>
        </div>
      )}
      {service.review}
    </div>
  );
}
