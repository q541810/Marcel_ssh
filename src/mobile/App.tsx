import MobileTransferCenter from './MobileTransferCenter';
import { useCallback, useContext, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { PluginLayoutSlot } from '@/components/plugins/PluginSlot';
import { useHostWorkspace } from '@/components/plugins/pluginWorkspace';
import { MobileSurfaceVisible } from './ui/MobileSurfaceVisible';
import { useSettingsStore } from '@/stores/settingsStore';
import { useUiTheme } from '@/hooks/useUiTheme';
import { useUiFont } from '@/hooks/useUiFont';
import MobileTabBar from './MobileTabBar';
import MobilePluginBar from './MobilePluginBar';
import MobilePluginFloat from './MobilePluginFloat';
import MobileTerminalHost from './MobileTerminalHost';
import { watchLinux } from '@/stores/linuxStore';
import { MobileLinuxSheet } from './MobileLinuxManager';
import MobileAgentHost from './MobileAgentHost';
import MobileFileSessions from './MobileFileSessions';
import MobileOnboarding from './MobileOnboarding';
import MobileSettings from './MobileSettings';
import MobileUpdateToast from './MobileUpdateToast';
import FileNavToast from '@/components/common/FileNavToast';
import MobileStarPromptSheet from './MobileStarPromptSheet';
import MobileGlobalInteractionOverlay from './MobileGlobalInteractionOverlay';
import { initInteractionListener } from '@/stores/interactionStore';
import { initJobWake } from '@/stores/jobWake';
import { initAgentQueue } from '@/stores/agentQueueStore';
import { initConversationCache } from '@/stores/conversationCache';
import { initSync } from '@/stores/syncStore';
import {
  attachTransferListeners,
  detachTransferListeners,
} from '@/stores/sftpTransferManager';
import { useJobStore } from '@/stores/jobStore';
import { useUpdateStore } from '@/stores/updateStore';
import { agentPurgeExpiredArchived, mobileSetAppForeground } from '@/lib/tauri';
import { bootstrapMobileApp } from './bootstrap';
import { observePluginEnvironment } from '@/lib/pluginEnvironment';
import { canKeepPluginsAlive } from '@/lib/mobileBridge';
import { registerBackHandler } from '@/lib/backHandler';
import { peekBackPreview } from './backPreview';
import { rememberMobilePage, watchMobileSessions } from './mobileSessions';
import { useSessionStore } from '@/stores/sessionStore';
import { panelVisibilityClass } from './sessionUi';
import {
  DEFAULT_MOBILE_TAB,
  MOBILE_SWITCH_TAB_EVENT,
  isMobileTab,
  reportMobileTab,
  type MobileTabId,
} from '@/lib/mobileTabs';
import type { MobileSettingsCategoryId } from './mobileSettingsModel';
import { isMobileSettingsCategoryId } from './mobileSettingsModel';

export default function MobileApp() {
  const keepAlive = useSettingsStore((s) => s.settings.mobileBackgroundSettings.keepAliveEnabled);
  useEffect(() => observePluginEnvironment(() => canKeepPluginsAlive(keepAlive)), [keepAlive]);

  // 应用主题：与桌面共用同一套分区颜色 → CSS 变量（见 lib/uiTheme.ts）。
  useUiTheme();
  // 界面字体：与桌面共用同一套字体栈 → --font-sans（见 lib/uiFont.ts）。
  useUiFont();
  const selectedSession = useSessionStore((s) => s.activeSessionId);
  useLayoutEffect(watchMobileSessions, []);
  useEffect(watchLinux, []);
  const [activeTab, setActiveTab] = useState<MobileTabId>(DEFAULT_MOBILE_TAB);
  const { reveal, showHost } = useHostWorkspace();
  // 主区和导航可以被不同插件独立替换。同页再次跳转也要能找回被省略的页签。
  const [navigationJump, setNavigationJump] = useState(0);
  const openHostTab = useCallback((tab: MobileTabId) => {
    showHost(tab !== 'settings');
    setActiveTab(tab);
    if (tab !== 'settings') setNavigationJump((sequence) => sequence + 1);
  }, [showHost]);
  // Dismissed-this-session guard so finishing onboarding hides it immediately
  // even before the settings write lands.
  const [onboardingDone, setOnboardingDone] = useState(false);
  const [pendingSettingsCategory, setPendingSettingsCategory] =
    useState<MobileSettingsCategoryId | null>(null);
  const settingsLoaded = useSettingsStore((s) => s.loaded);
  const hasCompletedOnboarding = useSettingsStore(
    (s) => s.settings.hasCompletedOnboarding,
  );
  const showOnboarding =
    settingsLoaded && !hasCompletedOnboarding && !onboardingDone;

  // 低栏真实高度。内容区必须正好让到它上沿，否则最底下一截会被低栏盖住：
  // 以前这里写死 `3rem`（照 min-h-12 推的），但按钮只是 min-height —— 内边距
  // py-2 + 图标 h-5 + 文字行（手机端 text-caption 16px）+ 1px 上边框实测 55px，
  // 差出的 7px 正好吃掉辅助键栏的底部留白，键就贴在低栏上了。这里直接量盒子，
  // 字号 / 内边距 / 安全区怎么变都跟得上。
  const tabBarRef = useRef<HTMLDivElement | null>(null);
  const [tabBarHeight, setTabBarHeight] = useState<string | null>(null);
  useEffect(() => {
    const el = tabBarRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      // 取 rect 的亚像素高度：安全区带小数（如 21.3px）时，offsetHeight 的
      // 取整会让内容区与低栏上沿差零点几像素。
      const h = Math.round(el.getBoundingClientRect().height * 100) / 100;
      if (h > 0) setTabBarHeight((prev) => (prev === `${h}px` ? prev : `${h}px`));
      // 导航表单聚焦后会收窄到键盘上方，不能把正在输入的那一行裁掉。
      const field = document.activeElement;
      if (field instanceof HTMLElement && el.contains(field) && field.closest('.mobile-navigation-body')) {
        field.scrollIntoView({ block: 'nearest', inline: 'nearest' });
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // 归档清理：与桌面 App 同一约定——等设置加载完成后只跑一次（天数来自设置，0 = 永不清理）。
  // 归档会话和「已删除的服务器」的对话都靠它到期清理，手机上不跑就永远不会清。
  const archivePurgedRef = useRef(false);
  useEffect(() => {
    if (!settingsLoaded || archivePurgedRef.current) return;
    archivePurgedRef.current = true;
    const retentionDays =
      useSettingsStore.getState().settings.archiveRetentionDays ?? 30;
    if (retentionDays <= 0) return;
    void agentPurgeExpiredArchived(retentionDays)
      .then((count) => {
        if (count > 0) console.info(`已清理 ${count} 条过期归档会话`);
      })
      .catch((err) => {
        console.warn('清理过期归档会话失败:', err);
      });
  }, [settingsLoaded]);

  useEffect(() => {
    void bootstrapMobileApp().catch(() => {});
    // 更新状态：订阅后端 update://state + 拉取本机能力（与桌面 AppHeader 同一入口，
    // 幂等）。移动端的更新浮层/进度条都由这份状态驱动，不再各自做一次性检查。
    void useUpdateStore.getState().init().catch(() => {});
    const detachInteractions = initInteractionListener();
    const detachJobs = useJobStore.getState().initEventListener();
    // 作业跑完自动继续：作业结算 → 给那条会话开一轮把结局交给模型。
    // 移动端切后台时 WebView 的 JS 会被冻结，恢复前台后由 jobWake 内部的
    // `mobile:foreground` 监听补一次检查（事件在恢复后才送达）。
    const detachJobWake = initJobWake();
    // 发送队列：任务自然结束后自动发出排好的消息，停止/出错/断连则暂停
    const detachAgentQueue = initAgentQueue();
    const detachConversationCache = initConversationCache();
    // 跨设备同步：订阅后端状态推送，别的设备的改动落地后刷新各 store，回到前台时触发一次同步
    const detachSync = initSync();
    // 传输监听器：**在这里 attach 而不是只依赖 bootstrap**。
    // bootstrap 里仍会调一次（幂等，保留启动序列的完整性），但它是
    // `bootstrapStarted` 一次性守卫的，一旦本组件真的卸载再挂载就没法再 attach。
    // attach/detach 写在同一个 effect 里，两者才对称。
    attachTransferListeners();
    // 启动恢复：拉取全部会话的后台作业（事件不会重放，重启前已存在的
    // 作业靠这次全量拉取回到 UI；只 upsert 合并，不覆盖事件实时状态）
    void useJobStore.getState().fetchJobs();
    return () => {
      detachInteractions();
      detachJobs();
      detachJobWake();
      detachAgentQueue();
      detachConversationCache();
      detachSync();
      detachTransferListeners();
    };
  }, []);

  // Android WebView may still pan the document when an input focuses (despite
  // overflow:hidden). Snap scroll back so users cannot drag into the blank
  // strip under the IME and reveal the pinned tab bar.
  useEffect(() => {
    const snap = () => {
      if (window.scrollX !== 0 || window.scrollY !== 0) {
        window.scrollTo(0, 0);
      }
      if (document.documentElement.scrollTop !== 0) {
        document.documentElement.scrollTop = 0;
      }
      if (document.body.scrollTop !== 0) {
        document.body.scrollTop = 0;
      }
    };
    let frame: number | undefined;
    let early: number | undefined;
    let settled: number | undefined;
    const cancelSnap = () => {
      if (frame !== undefined) cancelAnimationFrame(frame);
      window.clearTimeout(early);
      window.clearTimeout(settled);
    };
    const onFocusIn = () => {
      cancelSnap();
      frame = requestAnimationFrame(snap);
      early = window.setTimeout(snap, 50);
      settled = window.setTimeout(snap, 300);
    };
    window.addEventListener('scroll', snap, { passive: true });
    document.addEventListener('focusin', onFocusIn);
    const vv = window.visualViewport;
    vv?.addEventListener('scroll', snap);
    vv?.addEventListener('resize', snap);
    return () => {
      window.removeEventListener('scroll', snap);
      document.removeEventListener('focusin', onFocusIn);
      cancelSnap();
      vv?.removeEventListener('scroll', snap);
      vv?.removeEventListener('resize', snap);
    };
  }, []);

  // Android back gesture returns to the home tab before the system gets a
  // chance to finish the activity (sheets/overlays register on top of this).
  //
  // 必须用 useLayoutEffect：backHandler 是 LIFO 栈，而同一个 commit 里
  // **子组件的 useEffect 先于父组件的 useEffect** 执行。若这里也用 useEffect，
  // 切回文件页的那一次提交会把本层的「切回终端页」压在该页的「回上一级」之上，
  // 于是第一次返回跳去终端页（要再切一次才恢复正常）；文件页的 handler 反而
  // 在文件页内导航一次后才排到上面。layout 阶段先于整棵树的 passive 阶段提交，
  // 这样本层（兜底）永远在新出现的页面级 handler 之下。
  useLayoutEffect(() => {
    // 登记当前页签：跨页跳转（agent 里点路径 → 文件页）靠它记下「从哪来」
    reportMobileTab(activeTab);
    rememberMobilePage(activeTab);
  }, [activeTab, selectedSession]);
  useLayoutEffect(() => {
    if (activeTab === DEFAULT_MOBILE_TAB) return;
    return registerBackHandler(
      () => setActiveTab(DEFAULT_MOBILE_TAB),
      peekBackPreview(),
    );
  }, [activeTab]);

  // 文件页等处请求切到终端 / Agent
  useEffect(() => {
    const handler = (e: Event) => {
      const tab = (e as CustomEvent<{ tab?: string }>).detail?.tab;
      if (tab && isMobileTab(tab)) openHostTab(tab);
    };
    window.addEventListener(MOBILE_SWITCH_TAB_EVENT, handler as EventListener);
    return () => window.removeEventListener(MOBILE_SWITCH_TAB_EVENT, handler as EventListener);
  }, [openHostTab]);

  // 连接列表的后台保活卡片 → 跳转到设置/通知与后台
  useEffect(() => {
    const handler = (e: Event) => {
      const detail = (e as CustomEvent<{ category?: string }>).detail;
      const cat = detail?.category;
      if (cat && isMobileSettingsCategoryId(cat)) {
        setPendingSettingsCategory(cat);
        openHostTab('settings');
      }
    };
    window.addEventListener('mobile:open-settings', handler as EventListener);
    return () =>
      window.removeEventListener('mobile:open-settings', handler as EventListener);
  }, [openHostTab]);

  // 切前台时触发刷新信号。Rust 侧 RunEvent::Resumed 也会 emit mobile://lifecycle，
  // 但 visibilitychange 更贴近 WebView 实际恢复时机（JS 引擎解冻）。
  // 切后台时 SSH/Agent 在 Rust 内存里持续运行（前台服务保活），事件可能积压，
  // 切前台后批量触发；本信号让需要刷新的组件（如 xterm）有机会主动重绘。
  // 同时把前后台同步给 Rust：前台不发 Agent 系统通知，后台才发。
  useEffect(() => {
    const reportForeground = (inForeground: boolean) => {
      mobileSetAppForeground(inForeground).catch(() => {});
    };
    reportForeground(document.visibilityState === 'visible');

    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') {
        reportForeground(true);
        window.dispatchEvent(new CustomEvent('mobile:foreground'));
      } else {
        reportForeground(false);
        window.dispatchEvent(new CustomEvent('mobile:background'));
      }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    return () => {
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, []);

  const handleOnboardingComplete = useCallback(() => {
    setOnboardingDone(true);
  }, []);

  // Fill the window. Layout is absolute so the bottom tab bar can stay pinned
  // under the soft keyboard while only the content area is lifted by
  // --ime-bottom (injected from MainActivity when the IME opens).
  return (
    <div
      className="relative h-full min-h-0 w-full overflow-hidden overscroll-none bg-surface-sunken text-fg"
      data-mobile-shell="1"
      style={{
        paddingLeft: 'env(safe-area-inset-left, 0px)',
        paddingRight: 'env(safe-area-inset-right, 0px)',
        // 内容区底边由 mono-glass.css 汇总实测低栏、键盘及正在输入的插件栏。
        // 低栏高度优先用实测值；首帧（还没量到）用同构算式兜底：3.4375rem
        // = 1px 上边框 + 54px 按钮实测高度，比 min-h-12 的 3rem 多出 7px。
        ['--tab-bar-height' as string]:
          tabBarHeight ??
          'calc(3.4375rem + max(env(safe-area-inset-bottom, 0px), var(--nav-bar-bottom, 0px)))',
      }}
    >
      <main
        data-back-peek
        className="absolute inset-x-0 top-0 overflow-hidden"
        style={{ bottom: 'var(--mobile-content-bottom)' }}
      >
        <PluginLayoutSlot name="app.workspace.body" hidden={activeTab === 'settings'} revealOriginal={reveal} revealPart="main"
          className="absolute inset-0 [&>[data-plugin-layout-toggle]]:mt-[var(--safe-top)]"
          bodyClassName="overflow-auto overscroll-contain [--safe-top:0px]">
          <MobileWorkspace activeTab={activeTab} />
        </PluginLayoutSlot>
        <div
          data-scroll-edge="settings"
          className={`absolute inset-0 ${panelVisibilityClass(activeTab === 'settings')}`}
        >
          <MobileSettings
            visible={activeTab === 'settings'}
            initialCategory={pendingSettingsCategory}
            onCategoryConsumed={() => setPendingSettingsCategory(null)}
            onShowServers={() => {
              openHostTab('terminal');
              window.dispatchEvent(new Event('mobile:show-connections'));
            }}
          />
        </div>

      </main>
      <div ref={tabBarRef} className="mono-nav-base absolute inset-x-0 bottom-0">
        <MobilePluginBar />
        <MobileTabBar activeTab={activeTab} onTabChange={setActiveTab} navigationJump={navigationJump} />
      </div>
      {!showOnboarding && <MobilePluginFloat />}

      {!showOnboarding && <MobileUpdateToast />}
      <FileNavToast mobile />

      {showOnboarding && (
        <MobileOnboarding onComplete={handleOnboardingComplete} />
      )}

      <MobileStarPromptSheet />
      <MobileTransferCenter />
      <MobileLinuxSheet />
      <MobileGlobalInteractionOverlay />
    </div>
  );
}

/** 原生页签始终保留。被替换时同时交还返回手势和独立弹层，设置和全局审批留在外面。 */
function MobileWorkspace({ activeTab }: { activeTab: MobileTabId }) {
  const visible = useContext(MobileSurfaceVisible);
  return (
    <div className="relative min-h-0 min-w-0 flex-1">
      <div className={`absolute inset-0 ${panelVisibilityClass(activeTab === 'terminal')}`}>
        <MobileTerminalHost visible={visible && activeTab === 'terminal'} />
      </div>
      <div className={`absolute inset-0 ${panelVisibilityClass(activeTab === 'agent')}`}>
        <MobileAgentHost visible={visible && activeTab === 'agent'} />
      </div>
      <div data-scroll-edge="files" className={`absolute inset-0 ${panelVisibilityClass(activeTab === 'files')}`}>
        <MobileFileSessions visible={visible && activeTab === 'files'} />
      </div>
    </div>
  );
}
