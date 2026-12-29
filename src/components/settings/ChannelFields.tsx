import { useState, type ComponentType } from 'react';
import SegmentedControl from '@/components/ui/SegmentedControl';
import Toggle from '@/components/ui/Toggle';
import { API_PROTOCOL_OPTIONS, apiProtocolEndpoint, pluginChannelId } from '@/lib/llmRegistry';
import { isModelPluginEnabled } from '@/lib/localPlugins';
import type { pluginChannelStatus } from '@/lib/useModelPlugins';
import HeaderPairEditor from './HeaderPairEditor';
import { PluginModelDisclosure } from './PluginModelDisclosure';
import ResponsesAdvancedSettings from './ResponsesAdvancedSettings';
import type { useChannelEditor } from './useChannelEditor';

type Editor = ReturnType<typeof useChannelEditor>;

interface Props {
  editor: Editor;
  Picker: ComponentType<{
    value: string;
    options: { value: string; label: string; hint?: string }[];
    onChange: (value: string) => void;
    ariaLabel: string;
    placeholder?: string;
  }>;
  mobile?: boolean;
}

const sources = [
  { value: 'direct', label: '直接连接' },
  { value: 'plugin', label: '本机插件' },
] as const;

const labelClass = 'mb-1 block text-meta text-fg-secondary';
const inputClass = 'w-full min-w-0 rounded-lg field px-3 py-2 text-body font-mono text-fg';

/** 两端渠道列表共用。保留地址不应在人能看到或复制的位置冒充模型服务地址。 */
export function PluginChannelSummary({
  status,
  count,
}: {
  status: ReturnType<typeof pluginChannelStatus>;
  count: number;
}) {
  return (
    <>
      <div className="mt-0.5 truncate text-meta text-fg-tertiary">本机插件 · {status.label}</div>
      <div className="mt-0.5 text-caption text-fg-tertiary wrap-anywhere">
        {count} 个模型 · {status.issue ? <span className="text-amber-500">{status.issue}</span> : '插件已就绪'}
      </div>
    </>
  );
}

function PluginBinding({ editor, Picker }: Props) {
  const { isNew, catalog, draft, status, switchSource } = editor;
  const options = catalog.plugins?.filter(isModelPluginEnabled).map(({ manifest }) => ({
    value: manifest.id,
    label: manifest.name,
    hint: manifest.id,
  })) ?? [];
  const plugin = status?.plugin;
  const target = plugin?.manifest.modelProvider;
  const id = pluginChannelId(draft.baseUrl);
  return (
    <div className="space-y-2 text-meta text-fg-secondary wrap-anywhere">
      {isNew && options.length > 0 && (
        <div>
          <label className={labelClass}>模型插件</label>
          <Picker
            ariaLabel="模型插件"
            value={id ?? ''}
            placeholder="选择已授权的插件"
            onChange={(next) => switchSource(true, next)}
            options={options}
          />
        </div>
      )}
      {!isNew && <div>本机插件 · {status?.label}</div>}
      {catalog.error ? (
        <div role="alert" className="flex items-center gap-2">
          <span className="min-w-0 text-red-400">{catalog.error}</span>
          <button type="button" className="hit-area shrink-0 text-indigo-400" onClick={catalog.reload}>重试</button>
        </div>
      ) : !catalog.plugins ? (
        <p role="status">正在检查本机插件…</p>
      ) : status?.issue ? (
        <p role="status" className="text-amber-500">
          {status.issue}。请到「工具与扩展 → 本机插件」管理。
        </p>
      ) : isNew && options.length === 0 ? (
        <p>还没有可用的模型插件。请先到「工具与扩展 → 本机插件」导入并启用。</p>
      ) : null}
      {id && <p className="font-mono text-caption text-fg-tertiary">{id}</p>}
      {target && (
        <PluginModelDisclosure
          provider={target}
          plugin={plugin}
          hasModelKey={status?.canList && !plugin?.modelKeyUnavailable ? plugin?.hasModelKey : undefined}
        />
      )}
    </div>
  );
}

function DirectFields({ editor, Picker, mobile }: Props) {
  const { draft, setDraft, hasKey, apiKeyInput, setApiKeyInput, clearKey, setClearKey, reserved } = editor;
  const [showKey, setShowKey] = useState(false);
  return (
    <>
      <div>
        <label className={labelClass}>Base URL</label>
        <input
          type="text"
          value={draft.baseUrl}
          onChange={(e) => setDraft({ ...draft, baseUrl: e.target.value })}
          placeholder="https://api.deepseek.com/v1（必填）"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          aria-invalid={reserved}
          className={inputClass}
        />
        {reserved && <p className="mt-1 text-meta text-red-400">这是本机插件的保留地址，请新建插件渠道。</p>}
      </div>
      <div>
        <label className={labelClass}>接口协议</label>
        <Picker
          ariaLabel="接口协议"
          value={draft.apiProtocol}
          options={API_PROTOCOL_OPTIONS}
          onChange={(value) => {
            const selected = API_PROTOCOL_OPTIONS.find((option) => option.value === value);
            if (selected) setDraft({ ...draft, apiProtocol: selected.value });
          }}
        />
        {!reserved && (
          <p className="mt-1 text-caption text-fg-tertiary wrap-anywhere">
            请求发到 <span className="font-mono">{apiProtocolEndpoint(draft.baseUrl, draft.apiProtocol)}</span>
          </p>
        )}
      </div>
      <div>
        <label className={labelClass}>API Key</label>
        <div className="flex gap-2">
          <input
            type={showKey ? 'text' : 'password'}
            value={apiKeyInput}
            onChange={(e) => {
              setApiKeyInput(e.target.value);
              setClearKey(false);
            }}
            placeholder={hasKey ? '已保存密钥，输入新 Key 可覆盖' : '输入 API Key（加密保存在本设备）'}
            autoComplete="off"
            className={`${inputClass} flex-1`}
          />
          {!mobile && (
            <button
              type="button"
              onClick={() => setShowKey((v) => !v)}
              className="shrink-0 rounded-lg bg-fill px-3 py-2 text-meta text-fg-secondary transition-colors hover:bg-fill-strong"
            >
              {showKey ? '隐藏' : '显示'}
            </button>
          )}
        </div>
        {hasKey && !apiKeyInput && (
          <p className={`mt-1 flex items-center gap-2 text-caption ${clearKey ? 'text-amber-400' : 'text-fg-tertiary'}`}>
            {clearKey ? '保存后将删除已保存的密钥。' : '已保存密钥（加密保存在本设备），留空不改动。'}
            <button
              type="button"
              onClick={() => setClearKey(!clearKey)}
              className={`hit-area shrink-0 rounded px-1.5 py-0.5 transition-colors hover:bg-state-soft ${clearKey ? 'text-fg-secondary' : 'text-red-400'}`}
            >
              {clearKey ? '撤销' : '清除'}
            </button>
          </p>
        )}
      </div>
    </>
  );
}

export default function ChannelFields(props: Props) {
  const { editor, mobile } = props;
  const { draft, setDraft, setError, isNew, pluginMode, switchSource } = editor;
  return (
    <div className="space-y-3">
      {isNew && (
        <div className={mobile ? '[&_button]:hit-area [&_button]:py-1 [&_button]:h-auto' : ''}>
          <SegmentedControl
            ariaLabel="渠道来源"
            options={sources}
            value={pluginMode ? 'plugin' : 'direct'}
            onChange={(value) => {
              if ((value === 'plugin') !== pluginMode) switchSource(value === 'plugin');
            }}
          />
        </div>
      )}
      {pluginMode && <PluginBinding {...props} />}
      <div>
        <label className={labelClass}>渠道名称 *</label>
        <input
          type="text"
          value={draft.name}
          onChange={(e) => {
            setDraft({ ...draft, name: e.target.value });
            setError(null);
          }}
          placeholder={pluginMode ? '选择插件后自动填写，可修改' : 'DeepSeek 官方 / 硅基流动 / Ollama 本地'}
          className={inputClass}
        />
      </div>
      {!pluginMode && <DirectFields {...props} />}
      <div className="flex items-center justify-between">
        <div>
          <div className="text-body text-fg">启用渠道</div>
          <div className="text-caption text-fg-tertiary">禁用后该渠道所有模型不可用</div>
        </div>
        <Toggle
          ariaLabel="启用渠道"
          checked={draft.enabled}
          onChange={(enabled) => setDraft({ ...draft, enabled })}
        />
      </div>
      {!pluginMode && (
        <>
          <ResponsesAdvancedSettings
            protocol={draft.apiProtocol}
            value={draft.responsesWs}
            onChange={(responsesWs) => setDraft({ ...draft, responsesWs })}
          />
          <HeaderPairEditor pairs={editor.headerPairs} onChange={editor.setHeaderPairs} />
        </>
      )}
    </div>
  );
}
