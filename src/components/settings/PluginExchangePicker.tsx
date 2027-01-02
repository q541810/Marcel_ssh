import Button from '@/components/ui/Button';
import { FILES_READ, FILES_SHARE, FILES_WRITE, pluginAccountIssue, type InstalledPlugin } from '@/lib/localPlugins';
import type { DependencyStep } from '@/lib/pluginDependencies';
import { grantedServices } from '@/lib/pluginServiceGrants';
import {
  componentExchange, dispatchModes, hasExchange, isNativeConsumer, NATIVE_EXCHANGE_ID, needsExchange,
  publishedPermission, type ExchangeBinding, type ExchangeCandidate,
} from '@/lib/pluginExchange';
import type { PluginControls } from './PluginDialog';
import { PluginAccessSummary } from './PluginModelDisclosure';
import { exchangeKey, type usePluginExchange } from './usePluginExchange';

interface PickerProps {
  exchange: ReturnType<typeof usePluginExchange>;
  Picker: PluginControls['Picker'];
  disabled: boolean;
  withSummary: (plugin: InstalledPlugin) => InstalledPlugin;
  onRefresh: () => void;
}

interface Props extends PickerProps {
  platform: string;
  plugin: InstalledPlugin;
}

function candidateName(target: ExchangeCandidate) {
  return target.pluginId === NATIVE_EXCHANGE_ID ? 'Marcel 内置实现' : target.name;
}

function Identity({ plugin }: { plugin: InstalledPlugin }) {
  const { name, id, version } = plugin.manifest;
  return <><bdi>{name}</bdi> · <bdi>{id}</bdi> · {version}</>;
}

function labels({ kind, dispatch }: Pick<ExchangeBinding, 'kind' | 'dispatch'>) {
  if (kind === 'component') return { action: '使用组件', offer: '提供组件', consumer: '使用方', provider: '组件提供方' };
  if (dispatch) return { action: '响应扩展点', offer: '开放扩展点', consumer: '处理方', provider: '发起方' };
  return kind === 'event'
    ? { action: '订阅', offer: '发布事件', consumer: '订阅方', provider: '事件来源' }
    : { action: '调用', offer: '提供能力', consumer: '调用方', provider: '提供方' };
}

/** 订阅者接收事件，扩展点处理方还会把结果交还给发起方。 */
function ExchangeAccess({ binding, provider, consumer }: {
  binding: ExchangeBinding;
  provider: InstalledPlugin;
  consumer: InstalledPlugin;
}) {
  if (binding.kind === 'component') return (
    <div className="space-y-1 text-meta text-fg-secondary">
      <p>使用方 · <Identity plugin={consumer} /></p>
      <p className="text-fg">组件提供方 · <Identity plugin={provider} /></p>
      <p>组件可接收使用方传入的参数和你在组件内填写的内容。声明的事件结果可交回使用方，使用方可按自己的权限保存或转发。组件不会获得页面其余内容或应用操作权限。</p>
      <PluginAccessSummary plugin={consumer} />
    </div>
  );
  const event = binding.kind === 'event';
  const roles = labels(binding);
  const receiver = event ? consumer : provider;
  const sender = event ? provider : consumer;
  const files = sender.grants.includes(FILES_SHARE) && receiver.grants.includes(FILES_READ);
  const returnsFiles = !event && provider.grants.includes(FILES_WRITE) && consumer.grants.includes(FILES_READ);
  const readsState = !event && grantedServices(consumer).has('store.read:' + binding.id);
  const sharedState = readsState && grantedServices(provider).has('store.share:' + binding.id);
  const issue = pluginAccountIssue(receiver);
  const senderIssue = binding.dispatch && pluginAccountIssue(sender);
  return (
    <div className="space-y-1 text-meta text-fg-secondary">
      <p>{event ? roles.provider : roles.consumer} · <Identity plugin={sender} /></p>
      {binding.dispatch && <PluginAccessSummary plugin={sender} />}
      {senderIssue && <p className="text-amber-500">{senderIssue}。</p>}
      <p className="text-fg">{event ? roles.consumer : roles.provider} · <Identity plugin={receiver} /></p>
      <p>
        {binding.dispatch === 'around' ? (
          <>仅在发起方对已绑定的原服务使用环绕调用时生效，普通调用不受影响。{dispatchModes.around.detail}</>
        ) : (
          <>
            {binding.dispatch ? '处理方会自动收到发起方的输入' : event ? '发布时，订阅方会自动收到事件内容' : '调用时，提供方会收到输入'}
            {files && '和转交的文件'}。{!event && <>结果{returnsFiles && '和返回的文件'}会交给调用方。</>}
            {binding.dispatch && <>处理结果会交回发起方，不附带文件。{dispatchModes[binding.dispatch].detail}</>}
          </>
        )}
        双方分别按自己的授权处理数据。
      </p>
      {readsState && (sharedState
        ? <p className="text-fg">连接后，调用方还可读取提供方共享的状态「<bdi>{binding.id}</bdi>」，不能修改。调用方可按授权保存或转发数据。</p>
        : <p className="text-amber-500">提供方未共享状态「<bdi>{binding.id}</bdi>」。可连接并调用服务，但无法读取这项状态。</p>)}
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

/** 手选和依赖预览共用同一份披露。宿主没有可安装的清单或插件授权。 */
function ConnectionAccess({ binding, target, exchange, withSummary }: Pick<PickerProps, 'exchange' | 'withSummary'> & {
  binding: ExchangeBinding;
  target: ExchangeCandidate;
}) {
  const source = exchange.installed.get(binding.consumerId);
  const destination = exchange.installed.get(target.pluginId);
  const consumer = source && withSummary(source);
  const provider = destination && withSummary(destination);
  if (isNativeConsumer(binding) && provider) {
    const issue = pluginAccountIssue(provider);
    return (
      <div className="space-y-1">
        <p>调用方 · Marcel · {NATIVE_EXCHANGE_ID}</p>
        <p className="text-fg">提供方 · <Identity plugin={provider} /></p>
        <p>授权后，Marcel 会自动调用此插件。{binding.description}</p>
        <p>此调用不传文件。插件可以按以下已有授权处理收到的数据。</p>
        <PluginAccessSummary plugin={provider} />
        {issue && <p className="text-amber-500">{issue}。</p>}
      </div>
    );
  }
  if (target.pluginId === NATIVE_EXCHANGE_ID && consumer) {
    return (
      <div className="space-y-1">
        <p>调用方 · <Identity plugin={consumer} /></p>
        <p className="text-fg">提供方 · {candidateName(target)} · {NATIVE_EXCHANGE_ID}</p>
        <p>只在本机调用 Marcel 的原始实现，不经过为 Marcel 选定的插件，不传文件或共享状态。结果交给调用方，调用方可按自己的权限保存或转发。</p>
        <PluginAccessSummary plugin={consumer} />
      </div>
    );
  }
  return consumer && provider && <ExchangeAccess binding={binding} consumer={consumer} provider={provider} />;
}

const dependencyStatus: Record<DependencyStep['status'], string> = {
  ready: '已选择', connect: '待连接', optional: '按需选择', unauthorized: '未授权',
  ambiguous: '需手动选择', missing: '缺少插件', incompatible: '版本不匹配',
  stale: '原选择已失效', cycle: '循环依赖', blocked: '下游未就绪',
};

function DependencyRow({ step, exchange, withSummary, disabled }: {
  step: DependencyStep;
} & Pick<Props, 'exchange' | 'withSummary' | 'disabled'>) {
  const { binding, status, target, detail } = step;
  const { consumerName, consumerId, name, version, id, kind, required, candidates } = binding;
  const proposed = status === 'connect';
  const linked = status === 'ready';
  const access = target && (linked || proposed) && (
    <ConnectionAccess binding={binding} target={target} exchange={exchange} withSummary={withSummary} />
  );
  const statusText = status === 'stale' && !binding.pluginId ? '已断开'
    : status === 'incompatible' && kind === 'event' ? '版本或处理方式不匹配' : dependencyStatus[status];
  return (
    <li className="space-y-1.5 py-2">
      <div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1">
        <p className="min-w-0 font-medium text-fg">
          <bdi>{consumerName}</bdi> · {labels(binding).action} · <bdi>{name}</bdi>
        </p>
        <span className={proposed ? 'text-indigo-500' : required && !linked ? 'text-amber-500' : ''}>
          {required ? '必需' : '可选'} · {statusText}
        </span>
      </div>
      <p><bdi>{id}</bdi> · 要求 <bdi>{version}</bdi>
        {binding.dispatch && <> · {dispatchModes[binding.dispatch].label}</>}
        {target && <> · <bdi>{candidateName(target)}</bdi> · 接口 <bdi>{target.version}</bdi></>}
      </p>
      {detail && <p>{detail}</p>}
      {proposed ? access : linked ? (
        <details>
          <summary className="cursor-pointer py-1 focus-ring">查看已选插件的授权</summary>
          {access}
        </details>
      ) : (
        <>
          {candidates.length > 0 && status !== 'optional' && (
            <ul>
              {candidates.map((item) => (
                <li key={item.pluginId}>
                  <bdi>{candidateName(item)}</bdi> · <bdi>{item.pluginId}</bdi> · {item.version}
                  {item.problem && <> · {item.problem}</>}
                </li>
              ))}
            </ul>
          )}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <bdi>{consumerId}</bdi>
            <Button variant="secondary" size="sm" className="hit-area" disabled={disabled}
              aria-label={`前往${consumerName}的${name}设置`} onClick={() => exchange.focusChoice(binding)}>
              前往该项
            </Button>
          </div>
        </>
      )}
    </li>
  );
}

function DependencyReview(props: Props) {
  const { plugin, exchange, disabled } = props;
  const { plan, additions, feedback, busy } = exchange;
  const actionable = plan?.ready && additions > 0;
  return (
    <>
      {plan && (
        <div className="rounded-lg bg-surface-raised p-3">
          <p role="status" className="font-medium text-fg">
            {!plan.ready ? '还有必需项未解决，暂时不能一起连接。'
              : !additions ? '必需项已就绪。'
                : `可按下列顺序补齐 ${additions} 项必需连接。`}
          </p>
          <p className="mt-1">只补齐唯一匹配的必需项，保留已有选择。可选项由你手动连接。</p>
          <ol className="mt-1 divide-y divide-edge-subtle">
            {plan.steps.map((step) => <DependencyRow key={exchangeKey(step.binding)} {...props} step={step} />)}
          </ol>
          {actionable && (
            <p>请核对收发双方、账号和联网地址。连接也会影响本机使用这些插件的其他组合。</p>
          )}
          <div className="flex flex-wrap justify-end gap-2 pt-2">
            <Button variant="secondary" size="sm" className="hit-area" disabled={disabled}
              onClick={exchange.dismiss}>{actionable ? '取消' : '收起检查结果'}</Button>
            {actionable && (
              <Button size="sm" className="hit-area" disabled={disabled} loading={busy}
                onClick={() => exchange.apply(plugin)}>确认连接 {additions} 项</Button>
            )}
          </div>
        </div>
      )}
      {busy ? <p role="status">{plan ? '正在保存选择…' : '正在检查本机依赖…'}</p> : feedback && (
        <p role={feedback.error ? 'alert' : 'status'} className={feedback.error ? 'text-red-500' : ''}>
          {feedback.message}
        </p>
      )}
    </>
  );
}

function ExchangeRow({ binding, exchange, Picker, disabled, withSummary, onRefresh }: PickerProps & {
  binding: ExchangeBinding;
}) {
  const { id, name, pluginId, revision, candidates, required, problem, granted } = binding;
  const native = isNativeConsumer(binding);
  const missingDisclosure = native && !binding.description?.trim();
  const distinguishPlugins = native || candidates.some((item) => item.pluginId === NATIVE_EXCHANGE_ID);
  const plugin = exchange.installed.get(binding.consumerId);
  const readsState = granted && binding.kind === 'capability' && plugin && grantedServices(plugin).has('store.read:' + id);
  const { action, provider: role } = labels(binding);
  const current = candidates.find((c) => c.pluginId === pluginId && !c.problem &&
    (c.revision === revision || binding.waitingForDependencies));
  const invalid = !!pluginId && !current;
  const selected = invalid ? 'invalid' : current ? 'plugin:' + pluginId : 'empty';
  const options = [
    ...(invalid ? [{ label: '原选择已失效', value: 'invalid', disabled: true }] : []),
    { value: 'empty', label: native ? (pluginId ? '恢复内置服务' : 'Marcel 内置服务')
      : pluginId ? '断开连接' : required ? '请选择' + role : '不使用' },
    ...candidates.map((item) => ({
      value: 'plugin:' + item.pluginId,
      label: distinguishPlugins && item.pluginId !== NATIVE_EXCHANGE_ID ? '插件 · ' + item.name : candidateName(item),
      hint: [item.problem, item.version, item.pluginId].filter(Boolean).join(' · '),
      disabled: !!item.problem || missingDisclosure,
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
  const details = target && (
    <ConnectionAccess binding={binding} target={target} exchange={exchange} withSummary={withSummary} />
  );
  const last = exchange.last === exchangeKey(binding);
  const feedback = last && exchange.feedback;
  const available = candidates.some((candidate) => !candidate.problem);
  return (
    <div className="min-w-0 space-y-1.5 rounded-lg text-meta text-fg-secondary focus-ring"
      tabIndex={-1} role="group" aria-label={binding.consumerName + ' · ' + name}
      ref={(node) => exchange.registerChoice(binding, node)}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        <div className="min-w-0 flex-1 basis-40">
          <span className="font-medium text-fg">{action} · <bdi>{name}</bdi></span>
          <span className="ml-2 whitespace-nowrap text-fg-secondary">{required ? '必需' : '可选'}</span>
          <p><bdi>{id}</bdi> · <bdi>{binding.version}</bdi>
            {binding.dispatch && <> · {dispatchModes[binding.dispatch].label}</>}
          </p>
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
      {missingDisclosure ? (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p role="alert" className="text-amber-500">缺少 Marcel 的调用说明，暂时不能授权插件。</p>
          <Button size="sm" variant="secondary" className="hit-area" disabled={disabled}
            onClick={onRefresh}>刷新列表</Button>
        </div>
      ) : native && !draft && <p>{binding.description}</p>}
      {binding.dispatch === 'around' && !draft && !current && (
        <p>双方都需授权。先在发起方选择原服务的提供方，再在这里选择发起方。</p>
      )}
      {!draft && (!granted ? (
        <p>尚未授权。如需使用，请在此插件的「管理」中开启。</p>
      ) : (
        <>
          {invalid && (
            <p role="alert" className="text-amber-500">
              <bdi>{binding.providerName ?? pluginId}</bdi> · <bdi>{pluginId}</bdi>。{problem || '原选择已失效，请重新选择'}。
              {native && '不会自动切换。请重新选择插件或恢复内置服务。'}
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
          {!pluginId && readsState && (
            <p>已允许读取共享状态。选择允许共享这项状态的提供方后才可读取。</p>
          )}
          {!available && (!native || !!candidates.length) && (
            <div className="space-y-0.5">
              <p>本机没有可用的{role}，请安装或启用支持此接口版本{binding.kind === 'event' && '和处理方式'}的插件并授权。</p>
              {candidates.map((candidate) => (
                <p key={candidate.pluginId}>
                  <bdi>{candidateName(candidate)}</bdi> · <bdi>{candidate.pluginId}</bdi> · {candidate.version} · {candidate.problem}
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
              {native ? (
                <>清除对「<bdi>{binding.providerName || pluginId}</bdi>」的选择，恢复 Marcel 内置服务？此后这项服务不再向该插件发送数据。</>
              ) : <>断开与「<bdi>{binding.providerName || pluginId}</bdi>」的连接？</>}
              {required && '此项为必需，重选前插件将无法运行。'}
              {readsState && '断开后无法继续读取该插件的共享状态，已分享的数据无法收回。'}
            </p>
          )}
          {pluginId && <p>将中止使用「<bdi>{binding.providerName || pluginId}</bdi>」原连接的请求，已完成的操作无法撤回。</p>}
          <div className="flex flex-wrap justify-end gap-2 pt-1">
            <Button variant="secondary" size="sm" className="hit-area" disabled={disabled}
              onClick={() => exchange.edit(binding)}>取消</Button>
            <Button size="sm" className="hit-area" disabled={disabled} onClick={exchange.confirm}>
              {draft.target ? '确认选择' : native ? '确认恢复内置' : '确认断开'}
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

/** 宿主不在安装列表中。即使最后一个插件被卸载，也要能清除它留下的失效选择。 */
export function NativeExchangePicker(props: PickerProps) {
  const { exchange, disabled, onRefresh } = props;
  const rows = exchange.rows?.filter((row) => isNativeConsumer(row) && (row.pluginId || row.candidates.length));
  const removed = exchange.last.startsWith(NATIVE_EXCHANGE_ID + ':') &&
    !rows?.some((row) => exchangeKey(row) === exchange.last) && exchange.feedback;
  if (exchange.error) {
    return (
      <div className="flex flex-wrap items-center justify-between gap-2 py-3 text-meta wrap-anywhere">
        <p role="alert" className="text-red-500">无法核对 Marcel 的插件协作设置。{exchange.error}</p>
        <Button size="sm" variant="secondary" className="hit-area" disabled={disabled}
          onClick={onRefresh}>刷新列表</Button>
      </div>
    );
  }
  if (!rows?.length && !removed) return null;
  return (
    <section aria-label="Marcel · 插件协作" className="min-w-0 space-y-3 py-3 text-meta text-fg-secondary wrap-anywhere">
      {!!rows?.length && (
        <div className="space-y-0.5">
          <h3 className="text-body font-medium text-fg">Marcel · 插件协作</h3>
          <p>默认使用内置服务。只有你确认后，Marcel 才会在本机改用所选插件。</p>
        </div>
      )}
      {rows?.map((binding) => (
        <ExchangeRow key={exchangeKey(binding) + ':' + binding.selection} {...props} binding={binding} />
      ))}
      {removed && <p role="status">{removed.message}</p>}
    </section>
  );
}

/** 直接放在需要选择的插件下方。桌面下拉和手机抽屉只负责提出选择，确认后才提交。 */
export function PluginExchangePicker(props: Props) {
  const { plugin, exchange, disabled, onRefresh } = props;
  const { manifest, grants } = plugin;
  const { services } = manifest;
  const components = componentExchange(manifest.ui, props.platform, manifest.permissions);
  const shared = components.offers;
  if (!hasExchange(services) && !shared.length && !components.imports.size) return null;
  const active = plugin.enabled && !plugin.problem && !plugin.needsRegrant && (!services || !!plugin.services);
  const showInputs = active && (needsExchange(services) || components.imports.size > 0);
  const rows = exchange.rows?.filter((row) => row.consumerId === manifest.id);
  const canCheck = showInputs && !exchange.error && !!rows?.length;
  const reviewing = exchange.last === manifest.id;
  const draft = exchange.draft;
  const offers = [
    ...shared.map((item) => ({ ...item, kind: 'component' as const, dispatch: undefined })),
    ...services?.provides?.map((item) => ({ ...item, kind: 'capability' as const, dispatch: undefined })) ?? [],
    ...services?.publishes?.map((item) => ({ ...item, kind: 'event' as const })) ?? [],
  ];
  return (
    <section aria-label={manifest.name + ' · 插件协作'}
      className="min-w-0 basis-full space-y-2.5 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary wrap-anywhere">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p><span className="font-medium text-fg">插件协作</span> · {active ? '仅在本机生效' : '启用并授权后可用'}</p>
        {canCheck && (draft ? (
          <Button size="sm" variant="ghost" className="hit-area" disabled={disabled}
            onClick={() => exchange.focusChoice(draft.row)}>查看待确认项</Button>
        ) : (
          <Button size="sm" variant="secondary" className="hit-area" disabled={disabled}
            aria-label={(reviewing && exchange.plan ? '重新检查' : '检查依赖') + ' · ' + manifest.name}
            loading={reviewing && exchange.busy && !exchange.plan}
            onClick={() => exchange.check(plugin)}>
            {reviewing && exchange.plan ? '重新检查' : '检查依赖'}
          </Button>
        ))}
      </div>
      {canCheck && reviewing && <DependencyReview {...props} />}
      {offers.map((item) => {
        const key = item.kind === 'component' ? 'component.share:' + item.id
          : item.kind === 'event' ? publishedPermission(item) : 'provide:' + item.id;
        const roles = labels(item);
        const authorized = active && grants.includes(key) && (item.kind !== 'component' || grants.includes('ui:' + item.id));
        const connected = exchange.rows?.filter((row) => row.pluginId === manifest.id &&
          row.revision === plugin.revision && row.id === item.id && row.kind === item.kind && row.dispatch === item.dispatch);
        const native = item.kind === 'capability' && !exchange.error && exchange.rows?.find((row) =>
          isNativeConsumer(row) && row.id === item.id && row.candidates.some((c) => c.pluginId === manifest.id));
        return (
          <div key={key}>
            <p>{roles.offer} · <bdi className="text-fg">{item.name}</bdi> · {item.version}</p>
            <p><bdi>{item.id}</bdi>{item.dispatch && <> · {dispatchModes[item.dispatch].label}</>}{!authorized && ' · 未授权'}</p>
            {item.dispatch === 'around' && (
              <p>先在本插件选择原服务的提供方，再由各处理方授权并选择本插件作为发起方。{dispatchModes.around.detail}</p>
            )}
            {authorized && (connected?.length
              ? connected.map((row) => (
                <p key={row.consumerId}>
                  {roles.consumer} · <bdi>{row.consumerName}</bdi> · <bdi>{row.consumerId}</bdi>
                  {exchange.incomplete.has(row.consumerId) && ' · 待配置'}
                </p>
              ))
              : !native && item.dispatch !== 'around' && <p>可在{roles.consumer}的「插件协作」中选择此{roles.provider}。</p>)}
            {authorized && native && (
              <Button size="sm" variant="ghost" className="hit-area mt-1" disabled={disabled}
                onClick={() => exchange.focusChoice(native)}>前往 Marcel 的「<bdi>{native.name}</bdi>」设置</Button>
            )}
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
