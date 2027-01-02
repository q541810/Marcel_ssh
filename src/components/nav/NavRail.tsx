import { useState, useMemo, useRef, useEffect, type ReactNode } from 'react';
import { HelpCircle, ArrowUpDown, Blocks } from 'lucide-react';
import { PluginEntryIcon } from '@/components/plugins/PluginEntryIcon';
import { PluginLayoutSlot } from '@/components/plugins/PluginSlot';
import { PluginWorkbench } from '@/components/plugins/PluginWorkbench';
import { usePluginWorkspace } from '@/components/plugins/pluginWorkspace';
import { stopPluginNavigationKey, usePluginWorkbench } from '@/components/plugins/usePluginWorkbench';
import Modal from '@/components/ui/Modal';
import HelpModal from '../HelpModal';
import TransferQueue from '../sftp/TransferQueue';
import { useViewStore, byNavGroup } from '@/stores/viewStore';
import {
  useTransferStore,
  selectBadgeCount,
  selectUnreadErrorCount,
} from '@/stores/transferStore';
import { registerTransferTarget } from '@/stores/transferFlyAnimation';
import { WORKSPACE_LAYOUT_LIMITS } from '@/lib/workspaceLayout';
import './DesktopNavigation.css';

interface Props {
  activeId: string;
  onChange: (id: string) => void;
}

function NavButton({
  title,
  pluginLabel,
  icon,
  active,
  onClick,
  badge,
  badgeTone = 'indigo',
  buttonRef,
}: {
  title: string;
  pluginLabel?: string;
  icon: ReactNode;
  active: boolean;
  onClick: () => void;
  badge?: number;
  badgeTone?: 'indigo' | 'red';
  buttonRef?: React.Ref<HTMLButtonElement>;
}) {
  return (
    <button
      ref={buttonRef}
      onClick={onClick}
      data-plugin-ui-inline={pluginLabel ? true : undefined}
      onKeyDown={pluginLabel ? stopPluginNavigationKey : undefined}
      title={title}
      aria-label={title}
      aria-pressed={active}
      className="relative focus-ring"
    >
      {icon}
      <span className="mono-nav-name">
        {pluginLabel ?? (title === '自定义 MCP' ? 'MCP' : title.split('（')[0])}
      </span>
      {badge !== undefined && badge > 0 && (
        <span
          key={badge}
          className={`badge-pop-in absolute bottom-1 right-1 min-w-4 h-4 px-1 rounded-full text-caption leading-4 text-white text-center ${
            badgeTone === 'red' ? 'bg-red-500' : 'bg-indigo-500'
          }`}
        >
          {badge > 99 ? '99+' : badge}
        </span>
      )}
    </button>
  );
}

export default function NavRail({ activeId, onChange }: Props) {
  const [helpOpen, setHelpOpen] = useState(false);
  const workbench = usePluginWorkbench();
  const workspace = usePluginWorkspace();
  const navigate = (id: string) => {
    workspace.hide();
    onChange(id);
  };
  const workbenchBtnRef = useRef<HTMLButtonElement>(null);
  const closeWorkbench = () => {
    workbench.close();
    workbenchBtnRef.current?.focus({ preventScroll: true });
  };
  const providers = useViewStore((s) => s.providers);
  const topItems = useMemo(() => byNavGroup(providers, 'top'), [providers]);
  const bottomItems = useMemo(() => byNavGroup(providers, 'bottom'), [providers]);
  const transferBadge = useTransferStore(selectBadgeCount);
  const unreadErrorCount = useTransferStore(selectUnreadErrorCount);
  const transferOpen = useTransferStore((s) => s.open);
  const setTransferOpen = useTransferStore((s) => s.setOpen);
  const transferBtnRef = useRef<HTMLButtonElement>(null);
  // 单角标位优先级：未读失败（红）> 进行中（靛蓝），对齐 MobileTabBar agent tab 的范式
  const hasUnreadErrors = unreadErrorCount > 0;
  const transferTitle = hasUnreadErrors
    ? `传输中心（${unreadErrorCount} 个传输失败）`
    : '传输中心';

  useEffect(() => {
    registerTransferTarget(transferBtnRef.current);
    return () => registerTransferTarget(null);
  }, []);

  return (
    <nav aria-label="主导航" style={{ minWidth: WORKSPACE_LAYOUT_LIMITS.navWidth }}>
      {/* 设置等独占页必须能直接返回会话；下方的设置和工具入口始终归宿主。 */}
      <PluginLayoutSlot name="app.navigation" disabled={providers.find((p) => p.id === activeId)?.exclusive}
        bodyClassName="overflow-auto overscroll-contain [contain:layout_paint]">
        <div className="desktop-navigation-items contents">
          {topItems.map((p) => (
            <NavButton
              key={p.id}
              title={p.title}
              icon={p.icon}
              active={activeId === p.id}
              onClick={() => navigate(p.id)}
            />
          ))}
        </div>
      </PluginLayoutSlot>
      <div>
        {workbench.available && (
          <NavButton
            title="插件工作台"
            pluginLabel="插件"
            icon={<Blocks className="h-5 w-5" />}
            active={workbench.open}
            buttonRef={workbenchBtnRef}
            onClick={workbench.show}
          />
        )}
        <NavButton
          title="帮助"
          icon={<HelpCircle className="w-5 h-5" />}
          active={false}
          onClick={() => setHelpOpen(true)}
        />
        <NavButton
          title={transferTitle}
          icon={<ArrowUpDown className="w-5 h-5" />}
          active={transferOpen}
          onClick={() => setTransferOpen(!transferOpen)}
          badge={hasUnreadErrors ? unreadErrorCount : transferBadge}
          badgeTone={hasUnreadErrors ? 'red' : 'indigo'}
          buttonRef={transferBtnRef}
        />
        {bottomItems.map((p) => (
          <NavButton
            key={p.id}
            title={p.title}
            icon={p.icon}
            active={activeId === p.id}
            onClick={() => navigate(p.id)}
          />
        ))}
        {workbench.sidebar.map((entry) => (
          <NavButton
            key={entry.id}
            title={`${entry.label}（${entry.pluginName} · ${entry.pluginId}）`}
            pluginLabel={entry.label}
            icon={<PluginEntryIcon entry={entry} size={20} />}
            active={false}
            onClick={entry.open}
          />
        ))}
      </div>
      {workbench.available && (
        <Modal title="插件工作台" open={workbench.open} onClose={closeWorkbench}>
          <PluginWorkbench groups={workbench.groups} onClose={closeWorkbench} />
        </Modal>
      )}
      <HelpModal open={helpOpen} onClose={() => setHelpOpen(false)} />
      <TransferQueue open={transferOpen} onClose={() => setTransferOpen(false)} />
    </nav>
  );
}
