import { useContext, useEffect, useState } from 'react';
import { useAnimatedPresence } from '@/hooks/useAnimatedPresence';
import { MobileSurfaceVisible } from '@/mobile/ui/MobileSurfaceVisible';

/** 弹窗可能在 body 上。插件替换所在区域时立即收起，恢复原生视图也不重开旧菜单。 */
export function useAgentPopover(enabled = true) {
  const visible = useContext(MobileSurfaceVisible);
  const [requested, setOpen] = useState(false);
  const open = requested && visible && enabled;
  const presence = useAnimatedPresence(open);
  const finish = presence.onAnimationEnd;
  useEffect(() => {
    if (!visible || !enabled) setOpen(false);
    if (!visible) finish();
  }, [visible, enabled, finish]);
  return { open, setOpen, presence: { ...presence, mounted: visible && presence.mounted } };
}
