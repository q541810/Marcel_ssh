import Button from '@/components/ui/Button';
import { FILES_READ, FILES_SHARE, FILES_WRITE, pluginAccountIssue, type InstalledPlugin } from '@/lib/localPlugins';
import { hasExchange, needsExchange, type ExchangeBinding } from '@/lib/pluginExchange';
import type { PluginControls } from './PluginDialog';
import { PluginAccessSummary } from './PluginModelDisclosure';
import { exchangeKey, type usePluginExchange } from './usePluginExchange';

interface Props {
  plugin: InstalledPlugin;
  exchange: ReturnType<typeof usePluginExchange>;
  Picker: PluginControls['Picker'];
  disabled: boolean;
  withSummary: (plugin: InstalledPlugin) => InstalledPlugin;
  onRefresh: () => void;
}

function Identity({ plugin }: { plugin: InstalledPlugin }) {
  const { name, id, version } = plugin.manifest;
  return <><bdi>{name}</bdi> · <bdi>{id}</bdi> · {version}</>;
}

/** 订阅事件时接收方是选择来源的插件；调用能力时接收方是选中的提供方。 */
function ExchangeAccess({ binding, provider, consumer }: {
  binding: ExchangeBinding;
  provider: InstalledPlugin;
  consumer: InstalledPlugin;
}) {
  const event = binding.kind === 'event';
  const receiver = event ? consumer : provider;
  const sender = event ? provider : consumer;
  const files = sender.grants.includes(FILES_SHARE) && receiver.grants.includes(FILES_READ);
  const returnsFiles = !event && provider.grants.includes(FILES_WRITE) && consumer.grants.includes(FILES_READ);
  const issue = pluginAccountIssue(receiver);
  return (
    <div className="space-y-1 text-meta text-fg-secondary">
      <p>{event ? '事件来源' : '调用方'} · <Identity plugin={sender} /></p>
      <p className="text-fg">{event ? '订阅方' : '提供方'} · <Identity plugin={receiver} /></p>
      <p>{event ? '发布时，订阅方会自动收到事件内容' : '调用时，提供方会收到输入'}
        {files && '和转交的文件'}。{!event && <>结果{returnsFiles && '和返回的文件'}会交给调用方。</>}
        双方分别按自己的授权处理数据。</p>
      <PluginAccessSummary plugin={receiver} />
      {issue && <p className="text-amber-500">{issue}。</p>}
      {!event && (
        <details>
          <summary className="cursor-pointer py-1 focus-ring">调用方收到结果后可用的权限</summary>
          <PluginAccessSummary plugin={consumer} />
        </details>
      )}
    </div>
  );
}

function ExchangeRow({ binding, plugin, exchange, Picker, disabled, withSummary }: Props & {
  binding: ExchangeBinding;
}) {
  const { id, name, pluginId, revision, candidates, required, problem, granted } = binding;
  const event = binding.kind === 'event';
  const role = event ? '事件来源' : '提供方';
  const current = candidates.find((c) => c.pluginId === pluginId && !c.problem &&
    (c.revision === revision || binding.waitingForDependencies));
  const invalid = !!pluginId && !current;
  const selected = invalid ? 'invalid' : current ? 'plugin:' + pluginId : 'empty';
  const options = [
    ...(invalid ? [{ label: '原选择已失效', value: 'invalid', disabled: true }] : []),
    { value: 'empty', label: pluginId ? '断开连接' : required ? '请选择' + role : '不使用' },
    ...candidates.map((item) => ({
      value: 'plugin:' + item.pluginId,
      label: item.name,
      hint: [item.problem, item.version, item.pluginId].filter(Boolean).join(' · '),
      disabled: !!item.problem,
    })),
  ];
  const draft = exchange.draft?.row === binding ? exchange.draft : null;
  const change = (value: string) => {
    if (disabled || value === 'invalid') return;
    if (value === selected) exchange.edit(binding);
    else if (value === 'empty') exchange.edit(binding, null);
    else exchange.edit(binding, candidates.find((c) => 'plugin:' + c.pluginId === value));
  };
  const target = draft ? draft.target : current;
  const provider = target && exchange.installed.get(target.pluginId);
  const details = provider && (
    <ExchangeAccess binding={binding} provider={withSummary(provider)} consumer={plugin} />
  );
  const last = exchange.last === exchangeKey(binding);
  const feedback = last && exchange.feedback;
  const available = candidates.some((candidate) => !candidate.problem);
  return (
    <div className="min-w-0 space-y-1.5 text-meta text-fg-secondary">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        <div className="min-w-0 flex-1 basis-40">
          <span className="font-medium text-fg">{event ? '订阅' : '调用'} · <bdi>{name}</bdi></span>
          <span className="ml-2 whitespace-nowrap text-fg-secondary">{required ? '必需' : '可选'}</span>
          <p><bdi>{id}</bdi> · <bdi>{binding.version}</bdi></p>
        </div>
        {granted && (!!pluginId || !!candidates.length) && (
          <div className="min-w-0 max-w-full flex-1 basis-48">
            <Picker
              ariaLabel={name + role + ' · ' + binding.consumerName}
              disabled={disabled}
              value={!draft ? selected : draft.target ? 'plugin:' + draft.target.pluginId : 'empty'}
              options={options}
              onChange={change}
            />
          </div>
        )}
      </div>
      {!draft && (!granted ? (
        <p>尚未授权。如需使用，请在此插件的「管理」中开启。</p>
      ) : (
        <>
          {invalid && (
            <p role="alert" className="text-amber-500">
              <bdi>{binding.providerName ?? pluginId}</bdi> · <bdi>{pluginId}</bdi>。{problem || '原选择已失效，请重新选择'}。
            </p>
          )}
          {binding.waitingForDependencies && (
            <p role="status" className="text-amber-500">
              已选择「<bdi>{binding.providerName ?? pluginId}</bdi>」。请先补齐该插件的必需项，无需重新选择。
            </p>
          )}
          {!pluginId && required && (
            <p className="text-amber-500">尚未选择{role}，此插件暂时无法运行。</p>
          )}
          {!available && (
            <div className="space-y-0.5">
              <p>本机没有可用的{role}，请安装或启用支持此接口版本的插件并授权。</p>
              {candidates.map((candidate) => (
                <p key={candidate.pluginId}>
                  <bdi>{candidate.name}</bdi> · <bdi>{candidate.pluginId}</bdi> · {candidate.version} · {candidate.problem}
                </p>
              ))}
            </div>
          )}
        </>
      ))}
      {draft ? (
        <div className="space-y-2 rounded-lg bg-fill-soft p-3">
          {draft.target && (
            <p className="font-medium text-fg">
              {pluginId === draft.target.pluginId ? '重新连接' : '确认连接'} · <bdi>{name}</bdi> · 接口 {draft.target.version}
            </p>
          )}
          {draft.target && exchange.incomplete.has(draft.target.pluginId) && (
            <p className="text-amber-500">可先保存选择。请补齐该插件的必需项后再使用。</p>
          )}
          {details || (
            <p className="text-fg">
              断开与「<bdi>{binding.providerName || pluginId}</bdi>」的连接？
              {required && '此项为必需，重选前插件将无法运行。'}
            </p>
          )}
          {pluginId && <p>将中止使用「<bdi>{binding.providerName || pluginId}</bdi>」原连接的请求，已完成的操作无法撤回。</p>}
          <div className="flex flex-wrap justify-end gap-2 pt-1">
            <Button variant="secondary" size="sm" className="hit-area" disabled={disabled}
              onClick={() => exchange.edit(binding)}>取消</Button>
            <Button size="sm" className="hit-area" disabled={disabled} onClick={exchange.confirm}>
              {draft.target ? '确认选择' : '确认断开'}
            </Button>
          </div>
        </div>
      ) : current && (
        <details>
          <summary className="cursor-pointer py-1 focus-ring">
            查看授权 · <bdi>{current.pluginId}</bdi> · {current.version}
          </summary>
          {details}
        </details>
      )}
      {last && exchange.busy ? <p role="status">正在保存选择…</p> : feedback && (
        <p role={feedback.error ? 'alert' : 'status'} className={feedback.error ? 'text-red-500' : ''}>
          {feedback.message}
        </p>
      )}
    </div>
  );
}

/** 直接放在需要选择的插件下方。桌面下拉和手机抽屉只负责提出选择，确认后才提交。 */
export function PluginExchangePicker(props: Props) {
  const { plugin, exchange, disabled, onRefresh } = props;
  const { manifest, grants } = plugin;
  const { services } = manifest;
  if (!services || !hasExchange(services)) return null;
  const active = plugin.enabled && !plugin.problem && !plugin.needsRegrant && !!plugin.services;
  const showInputs = active && needsExchange(services);
  const rows = exchange.rows?.filter((row) => row.consumerId === manifest.id);
  const offers = [
    ...services.provides?.map((item) => ({ ...item, event: false })) ?? [],
    ...services.publishes?.map((item) => ({ ...item, event: true })) ?? [],
  ];
  return (
    <section aria-label={manifest.name + ' · 插件协作'}
      className="min-w-0 basis-full space-y-2.5 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary wrap-anywhere">
      <p><span className="font-medium text-fg">插件协作</span> · {active ? '仅在本机生效' : '启用并授权后可用'}</p>
      {offers.map((item) => {
        const key = (item.event ? 'publish:' : 'provide:') + item.id;
        const authorized = active && grants.includes(key);
        const connected = exchange.rows?.filter((row) => row.pluginId === manifest.id &&
          row.revision === plugin.revision && row.id === item.id && row.kind === (item.event ? 'event' : 'capability'));
        return (
          <div key={key}>
            <p>{item.event ? '发布事件' : '提供能力'} · <bdi className="text-fg">{item.name}</bdi> · {item.version}</p>
            <p><bdi>{item.id}</bdi>{!authorized && ' · 未授权'}</p>
            {authorized && (connected?.length
              ? connected.map((row) => (
                <p key={row.consumerId}>
                  {item.event ? '订阅方' : '调用方'} · <bdi>{row.consumerName}</bdi> · <bdi>{row.consumerId}</bdi>
                  {exchange.incomplete.has(row.consumerId) && ' · 待配置'}
                </p>
              ))
              : <p>可在{item.event ? '订阅方' : '调用方'}的「插件协作」中选择此{item.event ? '来源' : '提供方'}。</p>)}
          </div>
        );
      })}
      {showInputs && (exchange.error || (rows && !rows.length) ? (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p role="alert" className="text-red-500">{exchange.error || '插件已更改，请刷新列表后重新选择。'}</p>
          <Button size="sm" variant="secondary" className="hit-area" disabled={disabled}
            onClick={onRefresh}>刷新列表</Button>
        </div>
      ) : !rows ? (
        <p role="status">正在查找本机可用的插件…</p>
      ) : rows.map((binding) => (
        <ExchangeRow key={exchangeKey(binding) + ':' + binding.selection} {...props} binding={binding} />
      )))}
    </section>
  );
}
