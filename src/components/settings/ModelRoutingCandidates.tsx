import { useId, useState } from 'react';
import { ChevronRight } from 'lucide-react';
import { useSettingsActions } from '@/hooks/SettingsActionsContext';
import { getErrorMessage } from '@/lib/errors';
import { isPluginChannel, modelLabel, MODEL_ROUTING_SETTING } from '@/lib/llmRegistry';
import type { LlmRegistry } from '@/lib/types';
import { pluginChannelStatus, type useModelPlugins } from '@/lib/useModelPlugins';
import { useSettingsStore } from '@/stores/settingsStore';

/** 两端各自选择。本机暂不可用的已选项仍占原编号，可取消，不能新选。 */
export function ModelRoutingCandidates({ registry, catalog }: {
  registry: LlmRegistry;
  catalog: ReturnType<typeof useModelPlugins>;
}) {
  const { update, saving } = useSettingsActions();
  const recovery = useSettingsStore((s) => s.channelRecovery);
  const statusId = useId();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const ids = registry.routingModelIds ?? [];
  const positions = new Map(ids.map((id, index) => [id, index + 1]));
  const channels = new Map(registry.channels.map((channel) => {
    const issue = !channel.enabled ? '渠道已禁用'
      : isPluginChannel(channel) ? pluginChannelStatus(channel, catalog).issue
        : recovery[channel.id] ? '请先在渠道中确认凭据' : null;
    return [channel.id, { name: channel.name, issue }];
  }));
  const rows = registry.models.filter((model) => open || positions.has(model.id)).map((model) => {
    const channel = channels.get(model.channelId);
    const override = model.extraBody?.model;
    const issue = !channel ? '找不到所属渠道'
      : override !== undefined && override !== model.modelName ? '自定义请求参数覆盖了模型名称'
        : channel.issue;
    return { model, channel, issue, position: positions.get(model.id) };
  });
  const unavailable = rows.filter(({ position, issue }) => position && issue).length;
  const search = query.trim().toLowerCase();
  const matches = !search ? rows : rows.filter(({ model, channel }) =>
    [modelLabel(model), model.modelName, channel?.name]
      .some((text) => text?.toLowerCase().includes(search)));

  async function change(id: string, checked: boolean) {
    const routingModelIds = checked ? [...ids, id] : ids.filter((item) => item !== id);
    setError('');
    try {
      // 与编辑渠道共用保存路径。无凭据改动，桌面留在草稿，手机等待落盘，失败时保留原勾选。
      const result = update({ llmRegistry: { ...registry, routingModelIds } }, []);
      if (result) {
        setPending(true);
        await result;
      }
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setPending(false);
    }
  }

  if (!registry.models.length) {
    return <p className="mt-2 text-meta text-fg-tertiary">先在下方添加渠道和模型。</p>;
  }
  return (
    <div className="mt-2 min-w-0 rounded-lg border border-edge-subtle">
      <button
        type="button"
        aria-expanded={open}
        aria-label="选择插件路由候选"
        aria-describedby={statusId}
        onClick={() => { setQuery(''); setOpen(!open); }}
        className="flex min-h-11 w-full items-center gap-2 rounded-lg px-3 py-2 text-left text-body text-fg transition-colors hover:bg-state-soft active:bg-state-mid focus-ring"
      >
        <ChevronRight aria-hidden className={`h-4 w-4 shrink-0 transition-transform duration-200 ease-standard motion-reduce:transition-none ${open ? 'rotate-90' : ''}`} />
        <span className="shrink-0">选择模型</span>
        <span id={statusId} className="ml-auto text-right text-meta text-fg-secondary" role="status">
          {pending ? '正在保存…' : ids.length ? `已选 ${ids.length} 个` : '仅当前模型'}
          {unavailable > 0 && <span className="text-amber-500"> · 本机有 {unavailable} 个需处理</span>}
        </span>
      </button>
      {error && <p role="alert" className="px-3 pb-2 text-meta text-red-500 wrap-anywhere">{error}</p>}
      {open && (
        <div className="space-y-2 px-3 pb-2">
          <p className="text-meta leading-relaxed text-fg-secondary">
            原模型编号为 0，无需勾选。候选按勾选顺序编号，上下文窗口不能比原模型小。原模型支持图片时，候选也要支持。
            更换渠道地址、接口协议或实际模型后需重新勾选。
          </p>
          <p className="text-meta leading-relaxed text-fg-secondary">
            路由服务只收到编号、图片能力、上下文窗口、请求阶段和重试状态码，不含正文和密钥。确认切换后，新模型会收到对话内容，可能产生费用。
          </p>
          <input
            type="search"
            aria-label="搜索路由候选"
            placeholder="搜索模型或渠道"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            className="field h-9 w-full rounded-lg px-3 text-body"
          />
          <div role="group" aria-label={MODEL_ROUTING_SETTING.label} className="divide-y divide-edge-subtle">
            {!matches.length && <p className="py-2 text-meta text-fg-tertiary">没有匹配的模型。</p>}
            {matches.map(({ model, channel, issue, position }) => {
              const disabled = saving || pending || (!!issue && !position);
              const label = modelLabel(model);
              return (
                <label
                  key={model.id}
                  className={`flex min-h-11 items-center gap-3 py-2 ${disabled ? 'cursor-not-allowed' : 'cursor-pointer hover:bg-state-soft active:bg-state-mid'}`}
                >
                  <input
                    type="checkbox"
                    className="h-4 w-4 shrink-0 accent-indigo-500 focus-ring"
                    checked={!!position}
                    disabled={disabled}
                    onChange={(event) => void change(model.id, event.target.checked)}
                  />
                  <span className="min-w-0 flex-1 wrap-anywhere">
                    <span className="block text-body text-fg">
                      <bdi>{label}</bdi>{channel && <> · <bdi>{channel.name}</bdi></>}
                    </span>
                    <span className="block text-meta text-fg-tertiary">
                      {model.modelName !== label && <><bdi>{model.modelName}</bdi> · </>}
                      {model.vision ? '支持图片' : '仅文本'} · {model.contextWindow ? `${model.contextWindow.toLocaleString()} tokens` : '跟随全局窗口'}
                    </span>
                    {issue && <span className="block text-meta text-amber-500">{issue}</span>}
                  </span>
                  {position && <span className="shrink-0 text-meta font-medium text-indigo-400">候选 {position}</span>}
                </label>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
