import {
  Component, lazy, Suspense, useContext, useLayoutEffect, useMemo, useState, type ReactNode,
} from 'react';
import { Puzzle } from 'lucide-react';
import { runPluginUi } from '@/lib/localPlugins';
import type { HostOperation, PluginHost } from '@/lib/pluginHost';
import { uiSharesChoices, type UiContext, type UiEntry, type UiNode, type UiRegistration } from '@/lib/pluginUi';
import {
  composeUi, emptyUiContext, hasPage, planUiChildren, uiHasOutput, uiToken, type LayoutSlot,
} from '@/lib/pluginUiRegistry';
import { usePluginRequest } from '@/components/settings/usePluginRequest';
import { MobileSurfaceVisible } from '@/mobile/ui/MobileSurfaceVisible';
import { useMessagePluginRun, useMessagePluginState } from '@/hooks/messagePluginState';
import { hostKey, PluginUiRuntime, usePluginEntries, type PluginPage } from './pluginUiRuntime';
import { usePluginHostAction } from './usePluginHostAction';
import { PluginView } from './PluginView';
import { widgetChannels } from './pluginWidgetChannels';
import { useConversationChoiceTarget, useSharedChoices } from './pluginChoices';
import { PluginEntryIcon } from './PluginEntryIcon';
import { sourceRenderer, type SourceText } from './PluginSource';
import { PluginNativeParts, type NativeParts } from './PluginNativeParts';
import { PluginWorkspacePane } from './PluginWorkspacePane';
import { useLayoutPanes, type PaneLayout } from './pluginWorkspace';
import slots from '@/lib/pluginUiSlots.json';

const WebPage = lazy(() => import('./PluginWebPage').then((m) => ({ default: m.PluginWebPage })));
const noParents: readonly UiRegistration[] = [];
const fill = 'flex min-h-0 min-w-0 flex-1 flex-col';
const compactSlots = new Set([
  'agent.model.label', 'agent.input.left', 'agent.input.right', 'app.status', 'terminal.toolbar',
]);

interface BoundaryProps {
  children: ReactNode;
  fallback?: ReactNode;
}

class ContributionBoundary extends Component<BoundaryProps, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() { return { failed: true }; }

  render() {
    if (!this.state.failed) return this.props.children;
    if (this.props.fallback !== undefined) return this.props.fallback;
    return (
      <span role="alert" className="text-meta text-fg-secondary">
        插件界面未能显示
        <button type="button" className="focus-ring ml-2 underline"
          onClick={() => this.setState({ failed: false })}>重试</button>
      </span>
    );
  }
}

type Plan = ReturnType<typeof planUiChildren>;

interface Presentation extends PluginPage {
  node?: UiNode;
  plan?: Plan;
  page?: boolean;
  active?: boolean;
  clearOnHide?: boolean;
  content?: ReactNode;
  renderNative?: (id: string) => ReactNode;
  panes?: PaneLayout;
  narrowPanes?: boolean;
  fallback?: ReactNode;
  sourceText?: SourceText;
}

interface ViewResult {
  output: string;
  resultVersion: number;
  operation?: HostOperation;
  choicesRevision?: number;
}

/** 一份声明一个请求生命周期。取消、退出、换修订、停用都走原有的宿主票据。 */
function Surface({ entry, context, parents, host, choiceTarget, node, page, active: enabled = true, clearOnHide,
  content, renderNative, panes, narrowPanes, fallback, sourceText, plan }: Presentation) {
  const runtime = useContext(PluginUiRuntime);
  const active = useContext(MobileSurfaceVisible) && enabled;
  const c = entry.contribution;
  const channels = useMemo(() => widgetChannels(runtime.registry, entry), [runtime.registry, entry]);
  // 有宿主操作的表单可能含用户刚授权读取的内容，不能留在虚拟列表缓存里。
  const cacheKey = entry.hostOperations?.length || entry.requestableOperations?.length
    ? undefined : [...parents, entry].map(uiToken).join('/');
  const [{ output, resultVersion, operation, choicesRevision }, setResult] =
    useMessagePluginState<ViewResult>(cacheKey, 'output', { output: '', resultVersion: 0 });
  // 只保留原生组件的 DOM。暂停宿主授权后，含宿主操作的表单和回执不能跟着恢复。
  const resetPrivate = clearOnHide && !active && !cacheKey;
  useLayoutEffect(() => {
    if (resetPrivate) setResult({ output: '', resultVersion: 0 });
  }, [resetPrivate, setResult]);
  const [conflict, setConflict] = useState(false);
  const target = host ?? choiceTarget;
  const choices = useSharedChoices(runtime.registry, entry, parents, conflict ? undefined : node, target);
  const onConflict = () => { setConflict(true); runtime.reload(); };
  const request = usePluginRequest(onConflict, active, cacheKey);
  const controls = usePluginHostAction(entry, host, active && !conflict, request.clear, onConflict, choices?.current);
  useMessagePluginRun(request.busy || controls.busy);
  const renderSource = useMemo(() => node && sourceRenderer(node, sourceText), [node, sourceText]);
  const children = useMemo(() => plan ?? (node && planUiChildren(runtime.registry, entry, node, parents)),
    [plan, runtime.registry, entry, node, parents]);
  const web = page ? c.web : undefined;
  const compact = !page && compactSlots.has(c.slot);
  const busy = request.busy || controls.busy || !active || conflict;
  const open = () => runtime.show({ entry, context, parents, host, choiceTarget });
  const outputResult = (text: string, origin?: HostOperation) =>
    setResult((prev) => ({ output: text, resultVersion: prev.resultVersion + 1, operation: origin,
      choicesRevision: choices?.revision }));
  function run(action: string, input: string, publish?: string) {
    if (busy || (web && !web.actions?.includes(action))) return;
    controls.clear();
    // 只有经清单检查的声明式手动按钮可以发布。host 结果、source 和 HTML 页面均不走此通路。
    const commit = !web && publish ? channels?.begin(publish) : undefined;
    void request.run((id) => runPluginUi(entry, action, input, id), (result) => {
      outputResult(result.output);
      if (!choices || choices.current()) commit?.(result.output);
    });
  }
  function renderSlot(id: string) {
    const contributions = children?.get(entry)?.get(id);
    if (!contributions?.length) return null;
    return contributions.map((child) => (
      <Inline key={uiToken(child)} entry={child} context={emptyUiContext}
        choiceTarget={target && { key: target.key, scopeId: target.scopeId, signal: target.signal, choiceScope: target.choiceScope }}
        parents={[...parents, entry]} plan={children} active={active} />
    ));
  }
  function renderPane(id: string, row: boolean) {
    const panel = panes?.targets.get(id);
    return panel && (
      <PluginWorkspacePane key={uiToken(panel)} owner={entry} panel={panel}
        active={active && !conflict} narrow={!!narrowPanes} row={row}>
        {(page, visible) => <PluginPageContent page={page} active={visible} />}
      </PluginWorkspacePane>
    );
  }
  if (renderSource === null) return fallback;
  return (
    <>
      {web ? (
        <Suspense fallback={<span role="status">正在打开插件页面…</span>}>
          <WebPage web={web} context={context} run={run} output={output} resultVersion={resultVersion} busy={busy} />
        </Suspense>
      ) : node && (
        <PluginView cacheKey={cacheKey} node={node} context={context} run={run} output={output} resultVersion={resultVersion} busy={busy}
          choices={choices} choicesStale={choicesRevision !== choices?.revision}
          storeEntry={active && !conflict ? entry : undefined}
          channels={active && !conflict ? channels : undefined} pluginName={entry.pluginName}
          onReset={() => { controls.clear(); request.clear(); outputResult(''); }}
          resetPrivate={resetPrivate}
          states={active && !conflict ? entry.states : undefined}
          openIcon={c.icon && <PluginEntryIcon entry={entry} size={14} className="shrink-0" />}
          host={controls} outputResult={outputResult} outputOrigin={operation}
          open={open} renderSlot={renderSlot} content={content} compact={compact}
          renderNative={renderNative}
          panes={panes} renderPane={renderPane} narrowPanes={narrowPanes}
          singleLine={!page && c.slot === 'agent.model.label'}
          renderSource={renderSource} Picker={runtime.Picker} />
      )}
      {(request.busy || (controls.busy && !controls.confirming)) && (
        <span role="status" className="inline-flex items-center gap-2 text-meta text-fg-secondary">
          {request.cancelling || controls.cancelling ? '正在取消…' : '运行中…'}
          <button type="button" className="focus-ring underline" disabled={request.cancelling || controls.cancelling}
            onClick={request.busy ? request.cancel : controls.cancel}>取消</button>
        </span>
      )}
      {(conflict || request.feedback || controls.feedback) && (
        <span role="status" className="whitespace-pre-wrap break-words text-meta text-fg-secondary">
          {conflict ? '插件已更改，请重新打开。' : controls.feedback || request.feedback?.message}
        </span>
      )}
      {node && output && !uiHasOutput(node) && (
        <span role="status" className="block max-h-56 overflow-auto whitespace-pre-wrap text-body text-fg [overflow-wrap:anywhere]">{output}</span>
      )}
    </>
  );
}

function Inline(props: Presentation) {
  const { show, mobile } = useContext(PluginUiRuntime);
  const { entry, context, parents, fallback, active = true } = props;
  const c = entry.contribution;
  const name = c.label + ' · ' + entry.pluginName;
  if (!c.inline) {
    if (!hasPage(entry)) return null;
    return (
      <button type="button" data-plugin-ui-inline title={name} aria-label={name} disabled={!active}
        className={`pressable focus-ring inline-flex max-w-full shrink-0 items-center gap-1.5 rounded-lg bg-fill px-2.5 text-meta font-medium text-fg hover:bg-fill-strong ${mobile ? 'min-h-9' : 'min-h-7'}`}
        onClick={(event) => { event.stopPropagation(); show({ entry, context, parents, host: props.host, choiceTarget: props.choiceTarget }); }}
        onKeyDown={(event) => { if (event.key !== 'Escape') event.stopPropagation(); }}>
        <PluginEntryIcon entry={entry} size={14} className="shrink-0 text-fg-secondary" />
        <span className="truncate">{c.label}</span>
      </button>
    );
  }
  const modelLabel = c.slot === 'agent.model.label';
  const Group = modelLabel || compactSlots.has(c.slot) ? 'span' : 'div';
  return (
    <ContributionBoundary fallback={fallback}>
      <Group data-plugin-ui-inline title={name}
        className={c.slot === 'files.preview' ? fill : 'min-w-0 max-w-full'}
        onKeyDown={modelLabel ? undefined : (event) => {
          if (event.key !== 'Escape') event.stopPropagation();
        }}>
        <Suspense fallback={fallback ?? null}>
          <Surface {...props} node={c.inline} />
        </Suspense>
      </Group>
    </ContributionBoundary>
  );
}

export function PluginPageContent({ page, active }: { page: PluginPage; active: boolean }) {
  const surface = <Surface {...page} page active={active} node={page.entry.contribution.view} />;
  return (
    <ContributionBoundary>
      {page.entry.contribution.web ? (
        <div className="flex min-h-0 flex-col" style={{ height: 'var(--plugin-viewport, auto)' }}>
          {surface}
        </div>
      ) : surface}
    </ContributionBoundary>
  );
}

interface SlotProps {
  name: string;
  slotKey?: string;
  context?: UiContext;
  host?: PluginHost;
  sourceText?: SourceText;
  /** 仅宿主按清单指定的位置绘制，不放进 context、source、表单或页面。 */
  renderNative?: (id: string) => ReactNode;
  children?: ReactNode;
  className?: string;
  as?: 'span' | 'div';
}

function MountedSlot({ name, entries, sourceText, renderNative, host, children, className, as: Group = 'div' }:
  SlotProps & { entries: UiEntry[] }) {
  const [original, setOriginal] = useState(false);
  const { replacement, wraps, additions } = composeUi(entries);
  const scope = useConversationChoiceTarget(name);
  const target = (entry: UiEntry) => !host && scope && uiSharesChoices(entry.contribution) ? scope : undefined;
  let tree = children;
  if (!original) {
    if (replacement) {
      tree = <Inline key={uiToken(replacement)} entry={replacement} context={replacement.context} choiceTarget={target(replacement)}
        parents={noParents} host={host} sourceText={sourceText} renderNative={renderNative} fallback={children} />;
    }
    for (let i = wraps.length - 1; i >= 0; --i) {
      const wrap = wraps[i];
      tree = <Inline key={uiToken(wrap)} entry={wrap} context={wrap.context} choiceTarget={target(wrap)}
        parents={noParents} host={host} content={tree} fallback={tree} sourceText={sourceText} />;
    }
  }
  const modelLabel = name === 'agent.model.label';
  const file = name === 'files.preview';
  const embedded = name === 'app.sidebar.inline' || name === 'settings.inline';
  return (
    <Group className={file ? fill + ' ' + (className ?? '') : className}>
      {replacement && !modelLabel && (
        <button type="button" className="focus-ring mb-1 inline-flex w-fit shrink-0 items-center gap-1 rounded text-meta text-fg-secondary hover:text-fg"
          aria-pressed={original}
          onClick={(event) => { event.stopPropagation(); setOriginal((v) => !v); }}>
          <Puzzle aria-hidden size={12} />
          {replacement.pluginName} · {original ? '查看插件视图' : '查看原内容'}
        </button>
      )}
      {tree}
      {additions.map((item) => {
        const view = <Inline key={uiToken(item)} entry={item} context={item.context}
          choiceTarget={target(item)} parents={noParents} host={host} />;
        if (!embedded) return view;
        // 设置项和侧栏都是宿主常用操作所在的位置。来源由宿主固定绘制，不取插件表单的文案。
        return (
          <section key={uiToken(item)} aria-label={`${item.label} · ${item.pluginName}`}
            className="min-w-0 overflow-hidden py-3 text-body text-fg wrap-anywhere">
            <h3 className="mb-2 flex items-start gap-1.5 text-meta font-medium text-fg-secondary">
              <PluginEntryIcon entry={item} size={14} className="mt-0.5 shrink-0" />
              <span className="min-w-0">
                <bdi>{item.label}</bdi> · <bdi>{item.pluginName}</bdi>
                <bdi className="block text-caption font-normal text-fg-tertiary">{item.pluginId}</bdi>
              </span>
            </h3>
            {view}
          </section>
        );
      })}
    </Group>
  );
}

/** 没装插件时不多加 DOM。替换只作用于这一段，用户仍能查看宿主的原始内容。 */
export function PluginSlot(props: SlotProps) {
  const entries = usePluginEntries(props.name, props.slotKey, props.context, props.host);
  if (!entries.length) return props.children ?? null;
  return <MountedSlot key={JSON.stringify([props.name, props.slotKey, hostKey(props.host)])} entries={entries} {...props} />;
}

interface LayoutProps extends Omit<SlotProps, 'as' | 'sourceText' | 'renderNative' | 'name'> {
  name: LayoutSlot;
  parts?: NativeParts;
  defaultLayout?: (parts: NativeParts, wrapped: boolean) => ReactNode;
  /** 自定义区域外的可信控件，wrap 和 replace 都不能把它们挤到滚动区中。 */
  afterCustom?: (visibleParts: ReadonlySet<string>, markers: NativeParts) => ReactNode;
  bodyClassName?: string;
  disabled?: boolean;
  hidden?: boolean;
  /** 保留页面使用稳定身份避免移动 iframe。重新连接或切到不同对话必须换身份。 */
  retainedKey?: string;
  /** 新的信号恢复内置布局。指定部件时，保留了该部件的布局可继续使用。 */
  revealOriginal?: boolean | number | string;
  revealPart?: string;
}

function nativeIds(root?: UiNode, ids = new Set<string>()) {
  if (root?.kind === 'native') ids.add(root.id);
  if (root?.kind === 'row' || root?.kind === 'stack') {
    for (const child of root.children) nativeIds(child, ids);
  }
  return ids;
}

/** 可替换的业务区域共用一套恢复入口。原生组件在插件树外始终只挂一份，
 * 宿主可以在审批、设置、消息跳转等场景强制展示原界面。 */
export function PluginLayoutSlot({ parts, children, ...props }: LayoutProps) {
  const body = props.name === 'app.workspace.body' ? { main: children } : { content: children };
  return (
    <PluginNativeParts parts={parts ?? body} hidden={!!props.hidden}>
      {(markers) => <LayoutBody {...props} markers={markers} />}
    </PluginNativeParts>
  );
}

function LayoutBody({
  name, slotKey, context, host, markers, defaultLayout, afterCustom, retainedKey,
  className, bodyClassName, disabled = false, hidden = false, revealOriginal = false, revealPart,
}: LayoutProps & { markers: NativeParts }) {
  const entries = usePluginEntries(name, slotKey, context, host);
  const { replacement, wraps, panes, container, narrow } = useLayoutPanes(name, entries);
  const replacedParts = useMemo(() => replacement && nativeIds(replacement.contribution.inline), [replacement]);
  const reveal = revealPart && (!replacedParts || replacedParts.has(revealPart)) ? false : revealOriginal;
  const [original, setOriginal] = useState(!!reveal);
  useLayoutEffect(() => {
    if (reveal) setOriginal(true);
  }, [reveal]);
  const contributions = replacement ? [...wraps, replacement] : wraps;
  const available = !disabled && contributions.length > 0;
  const standard = defaultLayout ? defaultLayout(markers, false) : Object.values(markers);
  const header = name === 'app.header';
  const { mobile } = useContext(PluginUiRuntime);
  const label = slots[name].label;
  const sources = contributions.map((entry) => entry.pluginName + ' · ' + entry.pluginId).join('、');
  const action = original ? '使用插件布局' : '恢复内置布局';
  let tree: ReactNode = standard;
  if (available && !original) {
    // 整个组合使用同一个异常边界，防止回退时重复绘制发送、停止等宿主控件。
    if (!replacement && defaultLayout) tree = defaultLayout(markers, true);
    // 主区域原本可能有标签栏和终端两个相邻节点。横排时仍要把它们视作一列。
    const main = name === 'app.workspace.body'
      ? <div className={fill + ' relative overflow-hidden'}>{markers.main}</div> : undefined;
    if (main && !replacement) tree = main;
    for (let i = contributions.length - 1; i >= 0; --i) {
      const entry = contributions[i];
      tree = (
        <div key={uiToken(entry)} data-plugin-ui-inline className={fill}
          onKeyDown={(event) => { if (event.key !== 'Escape') event.stopPropagation(); }}>
          <Surface entry={entry} context={entry.context} host={host} parents={noParents}
            node={entry.contribution.inline} active={!hidden && (!retainedKey || !!host)} clearOnHide={!!retainedKey}
            panes={panes.get(entry)} narrowPanes={narrow}
            content={entry === replacement ? undefined : tree}
            renderNative={entry === replacement ? (id) => id === 'main' ? main : markers[id] : undefined} />
        </div>
      );
    }
    tree = (
      <ContributionBoundary key={JSON.stringify([retainedKey ?? hostKey(host), slotKey, ...contributions.map(uiToken)])}
        fallback={standard}>
        <Suspense fallback={standard}>
          <div className={fill + ' max-w-full ' + (bodyClassName ?? '')}>{tree}</div>
          {afterCustom?.(replacedParts ?? new Set(Object.keys(markers)), markers)}
        </Suspense>
      </ContributionBoundary>
    );
  }
  return (
    <div ref={container} hidden={hidden} data-plugin-layout={available ? name : undefined} className={hidden ? undefined :
      `flex min-h-0 min-w-0 ${header ? 'items-center gap-2' : 'flex-col'} ${className ?? ''}`}>
      {available && (
        <button type="button" data-plugin-layout-toggle data-plugin-ui-inline
          className="hit-area pressable focus-ring inline-flex w-fit max-w-full shrink-0 items-center gap-1 self-start rounded-md bg-surface px-2 py-1 text-meta text-fg-secondary hover:bg-fill"
          title={action + ' · ' + label + ' · ' + sources} aria-label={action + ' · ' + label}
          onKeyDown={(event) => { if (event.key !== 'Escape') event.stopPropagation(); }}
          onClick={(event) => { event.stopPropagation(); setOriginal((current) => !current); }}>
          <Puzzle aria-hidden size={14} className="shrink-0" />
          {!header && <bdi className="truncate">{(replacement ?? wraps[0]).pluginName}</bdi>}
          <span className="shrink-0">{header && mobile ? (original ? '插件' : '内置') : action}</span>
        </button>
      )}
      {tree}
    </div>
  );
}
