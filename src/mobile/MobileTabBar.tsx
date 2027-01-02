import { useContext, useLayoutEffect, useState, type ReactNode } from 'react';
import { PluginLayoutSlot } from '@/components/plugins/PluginSlot';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { stopPluginNavigationKey } from '@/components/plugins/usePluginWorkbench';
import { MobileSurfaceVisible } from './ui/MobileSurfaceVisible';
import { useGlassTabs } from './useGlassTabs';
import './MobileNavigation.css';
import { GlassLens } from './GlassLens';
import { registerTransferTarget } from '@/stores/transferFlyAnimation';
import { useTransferStore, selectBadgeCount, selectUnreadErrorCount } from '@/stores/transferStore';
import { Bot, Folder, Settings, Terminal } from 'lucide-react';
import { MOBILE_TABS, requestMobileTab, type MobileTabId } from '@/lib/mobileTabs';
import { useTaskStore } from '@/stores/taskStore';
import { useSyncStore } from '@/stores/syncStore';
import { needsAttention } from '@/lib/syncModel';
import { StatusDot } from '@/components/settings/sync/syncUi';
import { getActiveRunningTasks } from '@/stores/agentStatusSelectors';
import { AgentStatusIndicator } from '@/components/agent/AgentStatusIndicator';

const ICONS: Record<MobileTabId, typeof Terminal> = {
  terminal: Terminal,
  agent: Bot,
  files: Folder,
  settings: Settings,
};

interface MobileTabBarProps {
  activeTab: MobileTabId;
  onTabChange: (tab: MobileTabId) => void;
}

export default function MobileTabBar({ navigationJump, ...props }: MobileTabBarProps & { navigationJump: number }) {
  const entries = usePluginEntries('app.navigation');
  const tabs = <NativeTabs {...props} />;
  if (!entries.length) return tabs;
  return (
    <NavigationLayout jump={navigationJump} settings={props.activeTab === 'settings'}>
      {tabs}
    </NavigationLayout>
  );
}

function NavigationLayout({ jump, settings, children }: { jump: number; settings: boolean; children: ReactNode }) {
  // 跳转只发给当时的布局；保留了原生页签的插件不应把这次恢复请求留给下个修订。
  const [consumedJump, setConsumedJump] = useState(jump);
  useLayoutEffect(() => setConsumedJump(jump), [jump]);
  return (
    <PluginLayoutSlot name="app.navigation" disabled={settings} revealOriginal={jump !== consumedJump} revealPart="content"
      className="mobile-navigation-layout" bodyClassName="mobile-navigation-body overflow-auto overscroll-contain"
      afterCustom={() => (
        <button type="button" aria-label="打开设置" title="设置" data-plugin-ui-inline
          onKeyDown={stopPluginNavigationKey} onClick={() => requestMobileTab('settings')}
          className="hit-area pressable focus-ring col-start-2 row-start-1 flex h-8 w-8 items-center justify-center rounded-lg bg-surface text-fg-secondary active:bg-fill">
          <Settings aria-hidden size={18} />
        </button>
      )}>
      {children}
    </PluginLayoutSlot>
  );
}

function NativeTabs({ activeTab, onTabChange }: MobileTabBarProps) {
  const visible = useContext(MobileSurfaceVisible);
  const nav = useGlassTabs(activeTab, onTabChange, visible);
  const pending = useTransferStore(selectBadgeCount);
  const errors = useTransferStore(selectUnreadErrorCount);
  const tasks = useTaskStore((s) => s.tasks);
  const unreadCompletedConversations = useTaskStore(
    (s) => s.unreadCompletedConversations,
  );
  // 同步需要处理时，「设置」图标上亮一个点——手机没有顶栏，这是它唯一不打扰又够显眼的位置。
  const syncState = useSyncStore((s) => s.status?.state);
  const runningTasks = getActiveRunningTasks(tasks);
  const hasRunningAgent = runningTasks.length > 0;
  const hasWaitingApproval = runningTasks.some(
    (t) => t.status === 'waiting_approval',
  );
  const hasUnreadCompleted = unreadCompletedConversations.length > 0;

  const agentTabVisualStatus = hasWaitingApproval
    ? 'waiting_approval'
    : hasRunningAgent
      ? 'running'
      : hasUnreadCompleted
        ? 'unread_completed'
        : 'idle';
  return (
    <nav
      ref={nav}
      className="mono-mobile-tabs flex flex-shrink-0 border-t border-edge-subtle bg-surface-sunken"
      style={{
        paddingBottom:
          'max(env(safe-area-inset-bottom, 0px), var(--nav-bar-bottom, 0px))',
      }}
      aria-label="主导航"
    >
      <GlassLens />
      {MOBILE_TABS.map((tab) => {
        const Icon = ICONS[tab.id];
        const active = activeTab === tab.id;
        return (
          <button
            key={tab.id}
            type="button"
            onClick={() => onTabChange(tab.id)}
            className={`relative flex min-h-12 flex-1 flex-col items-center justify-center gap-0.5 px-1 py-2 text-caption transition-colors focus-ring ${
              active ? 'text-indigo-400' : 'text-fg-tertiary active:text-fg-secondary'
            }`}
            aria-current={active ? 'page' : undefined}
          >
            <div className="relative" ref={tab.id === 'files' && visible ? registerTransferTarget : undefined}>
              {tab.id === 'files' && (pending > 0 || errors > 0) && (
                <span
                  className={`absolute -right-3 -top-1.5 min-w-3.5 rounded-full px-1 text-center text-caption font-semibold tabular-nums text-white ${errors ? 'bg-red-500' : 'bg-indigo-500'}`}
                  aria-label={errors ? `${errors} 项传输失败` : `${pending} 项正在传输`}
                >
                  {errors || pending}
                </span>
              )}
              <Icon className="h-5 w-5" strokeWidth={active ? 2.25 : 1.75} />
              {tab.id === 'settings' && needsAttention(syncState) && (
                <span className="absolute -top-0.5 -right-1.5">
                  <StatusDot tone={syncState === 'error' ? 'error' : 'warn'} />
                  <span className="sr-only">同步需要处理</span>
                </span>
              )}
              {tab.id === 'agent' && (
                <span className="absolute -top-1 -right-2">
                  <AgentStatusIndicator status={agentTabVisualStatus} size="xs" />
                </span>
              )}
            </div>
            <span>{tab.label}</span>
          </button>
        );
      })}
    </nav>
  );
}
