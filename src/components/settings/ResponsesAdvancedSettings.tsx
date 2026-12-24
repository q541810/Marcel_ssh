import Toggle from '@/components/ui/Toggle';
import { API_PROTOCOL_RESPONSES } from '@/lib/llmRegistry';
import type { ApiProtocol, ResponsesWsOptions } from '@/lib/types';

const options = [
  {
    key: 'liteTools',
    label: 'Lite 工具增量声明',
    hint: '只发送新增工具的定义。请确认渠道支持 Codex Lite，否则模型可能无法调用工具。',
  },
  {
    key: 'prewarm',
    label: '连接预热',
    hint: '长任务更换连接时，提前在后台发送上下文。若渠道忽略不生成回复的要求，可能额外计费。',
  },
] as const;

export default function ResponsesAdvancedSettings({
  protocol,
  value = {},
  onChange,
}: {
  protocol: ApiProtocol;
  value?: ResponsesWsOptions;
  onChange: (value: ResponsesWsOptions) => void;
}) {
  if (protocol !== API_PROTOCOL_RESPONSES) return null;
  const active = options.filter(({ key }) => value[key]).length;
  return (
    <details className="rounded-lg border border-edge-subtle px-3">
      <summary className="cursor-pointer py-3 text-body text-fg">
        高级设置
        <span className="ml-2 text-caption text-fg-tertiary">
          WebSocket{active > 0 && <span> · 已开启 {active} 项</span>}
        </span>
      </summary>
      <p className="pb-2 text-caption text-fg-secondary">
        对话自动尝试 WebSocket 续传，连接失败时使用 HTTP。以下两项需渠道额外支持。
      </p>
      {options.map(({ key, label, hint }) => (
        <div key={key} className="flex items-center gap-4 border-t border-edge-subtle py-3">
          <div className="min-w-0 flex-1">
            <div className="text-body text-fg">{label}</div>
            <p className="mt-1 text-caption text-fg-tertiary">{hint}</p>
          </div>
          <Toggle
            ariaLabel={label}
            checked={value[key] ?? false}
            onChange={(checked) => onChange({ ...value, [key]: checked })}
          />
        </div>
      ))}
    </details>
  );
}
