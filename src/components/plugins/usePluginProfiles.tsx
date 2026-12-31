import { useEffect, useState } from 'react';
import { useAnimatedPresence } from '@/hooks/useAnimatedPresence';
import type { PluginControls } from '@/components/settings/PluginDialog';
import { PluginProfiles, PluginProfilesOption, type ProfileSession } from './PluginProfiles';

/** 菜单退场后，抽屉仍属于发起操作的原对话，换对话直接卸载。 */
export function usePluginProfiles(
  session: ProfileSession | undefined,
  controls: PluginControls,
  closeMenu: () => void,
) {
  const [target, setTarget] = useState<{ id: string; open: boolean }>();
  const id = session?.conversationId;
  // 退场后释放本机清单和草稿，避免每个打开过组合的常驻对话都留一份。
  const presence = useAnimatedPresence(!!target?.open);
  useEffect(() => { setTarget((last) => last?.id === id ? last : undefined); }, [id]);
  if (!session) return {};
  return {
    option: (
      <PluginProfilesOption key={id} conversationId={id ?? null} onClick={() => {
        if (!id) return;
        closeMenu();
        setTarget({ id, open: true });
      }} />
    ),
    panel: target && target.id === id && (target.open || presence.mounted) && (
      <PluginProfiles key={id} {...controls} {...session} conversationId={id} open={target.open}
        onClose={() => setTarget({ id, open: false })} />
    ),
  };
}
