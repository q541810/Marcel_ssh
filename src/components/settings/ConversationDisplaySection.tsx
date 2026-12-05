import Toggle from '@/components/ui/Toggle';
import { Card, SettingItem } from './helpers';
import { useSettingsActions } from '@/hooks/SettingsActionsContext';

export function ConversationDisplaySection() {
  const { settings, update } = useSettingsActions();

  return (
    <Card id="settings-display" title="对话显示" description="控制 Agent 对话内容在界面中的呈现方式">
      <SettingItem
        id="hide-thinking"
        label="隐藏模型思考"
        description="不显示模型的推理/思考内容"
        sectionId="settings-display"
        keywords={['thinking', 'reasoning', 'hide', '思考', '推理', '界面', '对话显示']}
      >
        <Toggle
          checked={settings.hideThinkingDisplay}
          onChange={(checked) => update({ hideThinkingDisplay: checked })}
          label="开启后隐藏思考过程"
        />
      </SettingItem>
      <SettingItem
        id="fold-turns"
        label="折叠已完成回合"
        description="收起已完成长回合的中间消息和工具调用，保留提问与最终答复；工具卡片分组不受此开关影响"
        sectionId="settings-display"
        keywords={['fold', 'turn', 'compact', 'process', '折叠', '回合', '过程', '对话显示']}
      >
        <Toggle
          checked={settings.foldCompletedTurns ?? true}
          onChange={(checked) => update({ foldCompletedTurns: checked })}
          label="开启后长回合默认折叠，短回合与正在进行的回合保持展开"
        />
      </SettingItem>
      <SettingItem
        id="show-mascot"
        label="显示玛瑟尔"
        description="Agent 面板里的像素小人：干活时按遥控器、等你确认时举手、做完了跳起来；关掉后只保留文字状态"
        sectionId="settings-display"
        keywords={['mascot', 'marcel', 'pet', '吉祥物', '玛瑟尔', '小人', '动画', '对话显示']}
      >
        <Toggle
          checked={settings.showMascot ?? true}
          onChange={(checked) => update({ showMascot: checked })}
          label="开启后玛瑟尔会跟着任务状态做动作"
        />
      </SettingItem>
      <SettingItem
        id="privacy-mode"
        label="隐私模式"
        description="开启后所有界面隐藏 IP 地址和端口（连接功能不受影响）"
        sectionId="settings-display"
        keywords={['privacy', 'ip', 'port', 'mask', '隐藏', '脱敏', '界面', '对话显示']}
      >
        <Toggle
          checked={settings.privacyMode ?? false}
          onChange={(checked) => update({ privacyMode: checked })}
          label="连接列表、快速连接、HostKey 提示等地方用 *** / **** 替代真实 IP 和端口"
        />
      </SettingItem>
    </Card>
  );
}
