import { MobileAgentToolsSection } from './MobileAgentToolsSection';
import { MobileExternalMcpSection } from './MobileExternalMcpSection';
import { MobileMcpServerSection } from './MobileMcpServerSection';
import { MobileSkillSection } from './MobileSkillSection';
import { PluginSection } from '@/components/settings/PluginSection';
import { useSettingsActions } from '@/hooks/SettingsActionsContext';
import MobileSheet from '../ui/MobileSheet';
import MobileSelect from '../ui/MobileSelect';

/**
 * 「工具与扩展」页（手机）：给 Agent 加能力的东西——内置工具（联网搜索 / 网页获取等）、
 * 本机插件、技能、MCP 服务。
 * 各段内部逻辑保持独立，用分段标题区分。
 */
export function MobileToolsPage({ active }: { active: boolean }) {
  const { settings } = useSettingsActions();
  return (
    <div className="flex flex-col gap-4">
      <section>
        <h2 className="mb-2 px-1 text-meta font-medium text-fg-tertiary">内置工具</h2>
        <MobileAgentToolsSection />
      </section>
      <PluginSection
        active={active}
        Sheet={MobileSheet}
        Picker={MobileSelect}
        keepAlive={settings.mobileBackgroundSettings.keepAliveEnabled}
      />
      <section>
        <h2 className="mb-2 px-1 text-meta font-medium text-fg-tertiary">技能（Skills）</h2>
        <MobileSkillSection />
      </section>
      <section>
        <h2 className="mb-2 px-1 text-meta font-medium text-fg-tertiary">外部 MCP</h2>
        <MobileExternalMcpSection />
      </section>
      <section>
        <h2 className="mb-2 px-1 text-meta font-medium text-fg-tertiary">MCP 服务（对外）</h2>
        <MobileMcpServerSection />
      </section>
    </div>
  );
}
