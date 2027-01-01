import { PluginWorkspaceTabs } from '@/components/plugins/PluginWorkspaceTabs';
import { usePluginWorkspace } from '@/components/plugins/pluginWorkspace';
import { useAnimatedPresence } from '@/hooks/useAnimatedPresence';
import { handlePluginPageKey, usePluginPageScroll } from './mobilePluginPage';
import MobileFullscreenPage from './ui/MobileFullscreenPage';
import { MobileSurfaceVisible } from './ui/MobileSurfaceVisible';

type Props = { openWorkbench: () => void };

function WorkspaceBody({ openWorkbench }: Props) {
  const workspace = usePluginWorkspace();
  const scroll = usePluginPageScroll();
  return (
    <div ref={scroll} role={workspace.selected ? 'dialog' : undefined}
      aria-modal={!!workspace.selected || undefined} aria-label="插件工作区"
      data-plugin-ui-shell={workspace.selected ? 'true' : undefined}
      className="flex min-h-0 flex-1 flex-col text-fg"
      style={{ paddingTop: 'var(--safe-top)' }}
      onKeyDown={handlePluginPageKey}>
      <PluginWorkspaceTabs workspace={workspace} openWorkbench={openWorkbench} />
    </div>
  );
}

/** 返回只收起工作区。返回键在开始收起时就交还宿主，动效结束后连同内部抽屉一起隐藏。 */
export default function MobilePluginWorkspace(props: Props) {
  const { tabs, selected, hide } = usePluginWorkspace();
  const { mounted, onAnimationEnd } = useAnimatedPresence(!!selected);
  if (!tabs.length) return null;
  return (
    <MobileSurfaceVisible.Provider value={!!selected || mounted}>
      <MobileFullscreenPage region="mobile-plugin-workspace"
        className={selected ? 'bg-surface' : 'pointer-events-none bg-surface'}
        closing={!selected} onExitAnimationEnd={onAnimationEnd} onBack={selected ? hide : undefined}>
        <WorkspaceBody {...props} />
      </MobileFullscreenPage>
    </MobileSurfaceVisible.Provider>
  );
}
