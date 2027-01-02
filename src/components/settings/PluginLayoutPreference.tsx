import { useContext } from 'react';
import { PluginUiRuntime } from '@/components/plugins/pluginUiRuntime';
import Toggle from '@/components/ui/Toggle';
import { isLayoutSlot } from '@/lib/pluginUiRegistry';
import { MobileSettingRow } from '@/mobile/settings/MobileSettingRow';
import { SettingItem } from './helpers';

/** 不受布局插件控制，也不改动安装、授权或其它设备。 */
export function PluginLayoutPreference({ desktop }: { desktop: boolean }) {
  const { registry, builtinLayout, setBuiltinLayout } = useContext(PluginUiRuntime);
  if (!setBuiltinLayout || (!builtinLayout && !registry.all.some((entry) => isLayoutSlot(entry.contribution.slot)))) {
    return null;
  }
  const label = '本次使用内置布局';
  const description = '暂时恢复标题栏、主导航、侧边栏、主工作区和对话布局。关闭此开关或重启应用后恢复插件布局。';
  const toggle = <Toggle checked={!!builtinLayout} onChange={setBuiltinLayout} ariaLabel={label} />;
  return desktop ? (
    <SettingItem id="plugin-builtin-layout" sectionId="settings-plugins" density="compact"
      label={label} description={description} keywords={['恢复内置布局', '插件布局']}>
      {toggle}
    </SettingItem>
  ) : (
    <MobileSettingRow label={label} description={description} trailing={toggle} />
  );
}
