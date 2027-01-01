import {
  Component, lazy, Suspense, useContext, useMemo, useState, type ReactNode,
} from 'react';
import { Puzzle } from 'lucide-react';
import { runPluginUi } from '@/lib/localPlugins';
import type { HostOperation, PluginHost } from '@/lib/pluginHost';
import type { UiContext, UiEntry, UiNode, UiRegistration } from '@/lib/pluginUi';
import {
  composeUi, emptyUiContext, hasPage, planUiChildren, uiHasOutput, uiToken,
} from '@/lib/pluginUiRegistry';
import { usePluginRequest } from '@/components/settings/usePluginRequest';
import { useMessagePluginRun, useMessagePluginState } from '@/hooks/messagePluginState';
import { hostKey, PluginUiRuntime, usePluginEntries, type PluginPage } from './pluginUiRuntime';
import { usePluginHostAction } from './usePluginHostAction';
import { PluginView } from './PluginView';
import { sourceRenderer, type SourceText } from './PluginSource';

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
  content?: ReactNode;
  fallback?: ReactNode;
  sourceText?: SourceText;
}

interface ViewResult {
  output: string;
  resultVersion: number;
  operation?: HostOperation;
}

/** 一份声明一个请求生命周期。取消、退出、换修订、停用都走原有的宿主票据。 */
function Surface({ entry, context, parents, host, node, page, active = true, content, fallback, sourceText, plan }: Presentation) {
  const runtime = useContext(PluginUiRuntime);
  const c = entry.contribution;
  // 有宿主操作的表单可能含用户刚授权读取的内容，不能留在虚拟列表缓存里。
  const cacheKey = entry.hostOperations?.length || entry.requestableOperations?.length
    ? undefined : [...parents, entry].map(uiToken).join('/');
  const [{ output, resultVersion, operation }, setResult] =
    useMessagePluginState<ViewResult>(cacheKey, 'output', { output: '', resultVersion: 0 });
  const [conflict, setConflict] = useState(false);
  const onConflict = () => { setConflict(true); runtime.reload(); };
  const request = usePluginRequest(onConflict, active, cacheKey);
  const controls = usePluginHostAction(entry, host, active && !conflict, request.clear, onConflict);
  useMessagePluginRun(request.busy || controls.busy);
  const renderSource = useMemo(() => node && sourceRenderer(node, sourceText), [node, sourceText]);
  const children = useMemo(() => plan ?? (node && planUiChildren(runtime.registry, entry, node, parents)),
    [plan, runtime.registry, entry, node, parents]);
  const web = page ? c.web : undefined;
  const compact = !page && compactSlots.has(c.slot);
  const busy = request.busy || controls.busy || !active || conflict;
  const open = () => runtime.show({ entry, context, parents, host });
  const outputResult = (text: string, origin?: HostOperation) =>
    setResult((prev) => ({ output: text, resultVersion: prev.resultVersion + 1, operation: origin }));
  function run(action: string, input: string) {
    if (busy || (web && !web.actions?.includes(action))) return;
    controls.clear();
    void request.run((id) => runPluginUi(entry, action, input, id), (result) => outputResult(result.output));
  }
  function renderSlot(id: string) {
    const contributions = children?.get(entry)?.get(id);
    if (!contributions?.length) return null;
    return contributions.map((child) => (
      <Inline key={uiToken(child)} entry={child} context={emptyUiContext}
        parents={[...parents, entry]} plan={children} active={active} />
    ));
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
          host={controls} outputResult={outputResult} outputOrigin={operation}
          open={open} renderSlot={renderSlot} content={content} compact={compact}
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
        onClick={(event) => { event.stopPropagation(); show({ entry, context, parents, host: props.host }); }}
        onKeyDown={(event) => { if (event.key !== 'Escape') event.stopPropagation(); }}>
        <Puzzle size={14} aria-hidden className="shrink-0 text-fg-secondary" />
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
  children?: ReactNode;
  className?: string;
  as?: 'span' | 'div';
}

function MountedSlot({ name, entries, sourceText, host, children, className, as: Group = 'div' }:
  SlotProps & { entries: UiEntry[] }) {
  const [original, setOriginal] = useState(false);
  const { replacement, wraps, additions } = composeUi(entries);
  let tree = children;
  if (!original) {
    if (replacement) {
      tree = <Inline key={uiToken(replacement)} entry={replacement} context={replacement.context}
        parents={noParents} host={host} sourceText={sourceText} fallback={children} />;
    }
    for (let i = wraps.length - 1; i >= 0; --i) {
      const wrap = wraps[i];
      tree = <Inline key={uiToken(wrap)} entry={wrap} context={wrap.context}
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
        const view = <Inline key={uiToken(item)} entry={item} context={item.context} parents={noParents} host={host} />;
        if (!embedded) return view;
        // 设置项和侧栏都是宿主常用操作所在的位置。来源由宿主固定绘制，不取插件表单的文案。
        return (
          <section key={uiToken(item)} aria-label={`${item.label} · ${item.pluginName}`}
            className="min-w-0 overflow-hidden py-3 text-body text-fg wrap-anywhere">
            <h3 className="mb-2 flex items-start gap-1.5 text-meta font-medium text-fg-secondary">
              <Puzzle size={14} aria-hidden className="mt-0.5 shrink-0" />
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
