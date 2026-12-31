import Select from '@/components/ui/Select';
import MobileSelect from '@/mobile/ui/MobileSelect';
import type { McpMemoryAccess } from '@/lib/types';

const ACCESS_OPTIONS: { value: McpMemoryAccess; label: string; hint: string }[] = [
  { value: 'off', label: '关闭', hint: '不提供记忆查询和写入工具' },
  { value: 'readOnly', label: '只读', hint: '能查相关经验，不能新增、修改或删除' },
  { value: 'readWrite', label: '可读写', hint: '能共享和更新记忆，内置库的改动可在记忆管理页撤销' },
] as const;
const PLUGIN_OPTIONS = ACCESS_OPTIONS.map((option) => option.value === 'readWrite'
  ? { ...option, hint: '可更新插件记忆，无法通过内置库撤销' } : option);

export function MemoryAccessControl({
  value,
  onChange,
  disabled,
  ariaLabel,
  mobile = false,
  plugin = false,
}: {
  value: McpMemoryAccess;
  onChange: (value: McpMemoryAccess) => void;
  disabled?: boolean;
  ariaLabel: string;
  mobile?: boolean;
  plugin?: boolean;
}) {
  const options = plugin ? PLUGIN_OPTIONS : ACCESS_OPTIONS;
  if (mobile) {
    return (
      <div className="mt-3">
        <MobileSelect
          value={value}
          options={options}
          onChange={onChange}
          disabled={disabled}
          ariaLabel={ariaLabel}
        />
      </div>
    );
  }
  return (
    <Select
      value={value}
      onChange={onChange}
      options={options}
      disabled={disabled}
      ariaLabel={ariaLabel}
      menuClassName="w-64"
      menuAlign="end"
      className="w-40"
    />
  );
}
