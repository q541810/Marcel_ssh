import { useCallback, useRef } from 'react';
import { EditorView, type ViewUpdate } from '@codemirror/view';
import { EditorState } from '@codemirror/state';
import {
  buildExtensions,
  loadLanguageExtension,
  type EditorVariant,
} from '@/lib/codeEditor';

interface Options {
  fileName: string;
  variant: EditorVariant;
  onSave: () => void;
  onUpdate?: (update: ViewUpdate) => void;
}

/**
 * 文件编辑器 EditorView 的生命周期（建 / 销毁 / 防泄漏），桌面与手机共用。
 * 纯功能：只管「把文本放进一个 view」，不懂保存、冲突、脏判断——那些是调用方的事。
 *
 * `onSave` / `onUpdate` 经 ref 读取，调用方每次渲染传新函数也不会让 `create` 变身份，
 * 否则依赖它的「读文件」effect 会重跑、把编辑中的内容冲掉。
 */
export function useCodeEditorView({ fileName, variant, onSave, onUpdate }: Options) {
  // 手机全屏页先挂外壳，下一帧才挂正文。读文件、加载语言包可以并行于动画，
  // 但建 view 必须等到 ref 真正收到节点，不能把「还没挂载」当作「已经关闭」。
  const container = useRef<HTMLDivElement | null>(null);
  const waitingForMount = useRef<((ready: boolean) => void) | null>(null);
  const containerRef = useCallback((node: HTMLDivElement | null) => {
    container.current = node;
    if (node) {
      waitingForMount.current?.(true);
      waitingForMount.current = null;
    }
  }, []);
  const viewRef = useRef<EditorView | null>(null);
  const onSaveRef = useRef(onSave);
  const onUpdateRef = useRef(onUpdate);
  onSaveRef.current = onSave;
  onUpdateRef.current = onUpdate;

  const destroy = useCallback(() => {
    waitingForMount.current?.(false);
    waitingForMount.current = null;
    if (viewRef.current) {
      viewRef.current.destroy();
      viewRef.current = null;
    }
  }, []);

  /** 返回新 view；调用方可用其不可变文档作为脏判断基线。取消时返回 null。 */
  const create = useCallback(
    async (content: string, isCancelled: () => boolean): Promise<EditorView | null> => {
      destroy();

      const language = await loadLanguageExtension(fileName);
      if (isCancelled()) return null;
      if (!container.current) {
        const mounted = await new Promise<boolean>((resolve) => {
          waitingForMount.current = resolve;
        });
        if (!mounted) return null;
      }

      // 等动态语言包期间组件可能已被卸载/关闭：cleanup 早就跑过 destroy()，
      // 此时若继续往下建 view，它会挂在已脱离文档的容器上且再没人销毁（泄漏）。
      // 判定必须在最后一处 await 之后、`new EditorView` 之前。
      if (isCancelled() || !container.current) return null;

      const view = new EditorView({
        state: EditorState.create({
          doc: content,
          extensions: buildExtensions({
            variant,
            language,
            content,
            onSave: () => onSaveRef.current(),
            onUpdate: (u) => onUpdateRef.current?.(u),
          }),
        }),
        parent: container.current,
      });

      viewRef.current = view;
      return view;
    },
    [fileName, variant, destroy],
  );

  return { containerRef, viewRef, create, destroy };
}
