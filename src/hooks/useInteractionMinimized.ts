import { useCallback, useLayoutEffect } from 'react';
import { create } from 'zustand';
import { useInteractionStore } from '@/stores/interactionStore';

// 每个窗口只有一个全局交互浮层。收起只改变呈现，不清除等待答复的交互。
const useMinimizedId = create<string | null>(() => null);

export function useInteractionMinimized(interactionId: string | undefined) {
  const minimized = useMinimizedId((id) => id === interactionId);
  const setMinimized = useCallback((value: boolean) => {
    useMinimizedId.setState(value && interactionId !== undefined ? interactionId : null);
  }, [interactionId]);

  // 相同交互更新排队数时保留胶囊；切换、清空或卸载后再打开则默认展开。
  useLayoutEffect(() => () => { useMinimizedId.setState(null); }, [interactionId]);
  return [minimized, setMinimized] as const;
}

export function useInteractionOpen() {
  const currentId = useInteractionStore((state) => state.currentInteraction?.interactionId);
  return useMinimizedId((id) => currentId !== undefined && currentId !== id);
}
