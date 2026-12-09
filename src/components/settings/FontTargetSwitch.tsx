import SegmentedControl from '@/components/ui/SegmentedControl';

/** 字体设置作用在哪一侧：终端（等宽字体候选表）还是界面（全量枚举本机字体）。 */
export type FontTarget = 'terminal' | 'ui';

const OPTIONS = [
  { value: 'terminal' as const, label: '终端', title: '终端里显示的字体，必须等宽' },
  { value: 'ui' as const, label: '界面', title: '界面文字的字体（菜单、设置、对话）' },
];

/**
 * 「终端 / 界面」分段切换：桌面设置页与手机外观页共用这一份，别各写一遍。
 * 两个选择器的差别不只是数据源 —— 终端必须是等宽字体（比例字体会让字符网格错位，
 * 见 `lib/terminalFont.ts` 顶部注释），界面字体没有这个约束，所以能列本机全部字体。
 */
export function FontTargetSwitch({
  value,
  onChange,
}: {
  value: FontTarget;
  onChange: (next: FontTarget) => void;
}) {
  // `self-start` 不能省：SegmentedControl 是内容宽的 inline-flex，放进 flex-col 容器会被
  // `align-items: stretch` 拉成整行宽 —— 底条铺满、两个按钮挤在左边。
  return (
    <div className="self-start">
      <SegmentedControl
        ariaLabel="字体作用范围"
        options={OPTIONS}
        value={value}
        onChange={onChange}
      />
    </div>
  );
}
