import {
  Component, lazy, Suspense, useCallback, useContext, useLayoutEffect, useMemo, useRef, useState, type ReactNode,
} from 'react';
import type { UiComponentNode, UiField, UiNode, UiRegistration, UiWebPage } from '@/lib/pluginUi';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import { uiToken } from '@/lib/pluginUiRegistry';
import { PluginUiRuntime } from './pluginUiRuntime';
import { acceptsComponentValue } from './pluginComponentSchema';
import { componentPayload, receiveComponentEvent, type ComponentInputs } from './pluginComponentValues';
import type { ComponentPlan } from './pluginComponentPlan';
import { readField } from './pluginViewModel';

const WebComponent = lazy(() => import('./PluginWebComponent').then((m) => ({ default: m.PluginWebComponent })));
const MobileSheet = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? null : lazy(() => import('@/mobile/ui/MobileSheet'));

interface BoundaryProps {
  children: ReactNode;
  fallback?: ReactNode;
}

export class ContributionBoundary extends Component<BoundaryProps, { failed: boolean }> {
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

export interface ComponentFrame {
  plan: ComponentPlan;
  props: Record<string, unknown>;
  active: boolean;
  emit: (event: string, payload: unknown) => void;
  outlet: (id: string) => ReactNode;
  store?: { entry: UiRegistration; name: string; path?: string };
}

interface Props {
  node: UiComponentNode;
  plan?: ComponentPlan;
  inputs: ComponentInputs;
  fields: ReadonlyMap<string, UiField>;
  update: (field: string, value: string | boolean) => void;
  display: (node: UiNode) => ReactNode;
  children: (node: UiNode, frame: ComponentFrame) => ReactNode;
  storeEntry?: UiRegistration;
  active: boolean;
  parked: boolean;
  busy: boolean;
  compact?: boolean;
  inRow?: boolean;
}

// 以实际可用宽度为准：桌面侧栏可比手机更窄，横屏手机则可采用宽布局。
function useComponentWidth(enabled: boolean, mobile: boolean) {
  const container = useRef<HTMLDivElement>(null);
  const [narrow, setNarrow] = useState(mobile);
  useLayoutEffect(() => {
    const el = container.current;
    if (!el || !enabled) return;
    const measure = (width: number) => {
      if (width > 0) setNarrow(width < 480);
    };
    measure(el.clientWidth);
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(([entry]) => { if (entry) measure(entry.contentRect.width); });
    observer.observe(el);
    return () => observer.disconnect();
  }, [enabled]);
  return { container, narrow };
}

/** 自定义页面高度不可预测。单行工具栏只放入口，不让 iframe 挤掉宿主按钮。 */
function WebView({ web, params, emit, title, compact, active, busy, label }: {
  web: UiWebPage; params: Record<string, unknown>; emit: ComponentFrame['emit']; title: string;
  compact?: boolean; active: boolean; busy: boolean; label: string;
}) {
  const [opened, setOpened] = useState(false);
  const [mounted, setMounted] = useState(active && !compact);
  // 保留打开过的内嵌会话，但后台新连接的组件要等页面再次可见才创建脚本。
  useLayoutEffect(() => {
    if (active && !compact) setMounted(true);
  }, [active, compact]);
  const { mobile } = useContext(PluginUiRuntime);
  const Shell = mobile && MobileSheet ? MobileSheet : Modal;
  const body = <WebComponent web={web} params={params} onEmit={emit} />;
  if (!compact) return mounted ? body : null;
  return (
    <>
      <Button type="button" size="sm" className="hit-area min-w-0 max-w-full" variant="secondary"
        aria-expanded={opened} aria-haspopup="dialog" aria-label={title} disabled={busy}
        onClick={(event) => { event.stopPropagation(); setMounted(true); setOpened(true); }}>
        <span className="truncate">{label}</span>
      </Button>
      {mounted && (
        <Shell open={opened} onClose={() => setOpened(false)} title={title}>
          <div className={mobile ? 'px-4 pb-4' : ''}>{body}</div>
        </Shell>
      )}
    </>
  );
}

function Instance({ node, plan, inputs, fields, update, display, children, storeEntry, active, parked, busy, compact, inRow }:
  Props & { plan: ComponentPlan }) {
  const { registry, mobile, componentLive } = useContext(PluginUiRuntime);
  const { contribution, pluginName } = plan.definition;
  const [invalidEvent, setInvalidEvent] = useState(false);
  const params = useMemo(() => componentPayload(node.props, inputs), [node.props, inputs]);
  const valid = acceptsComponentValue(contribution.parameters, params);
  const { container, narrow } = useComponentWidth(valid && !!contribution.narrow, mobile);

  // 绑定变化时整棵实例按 key 卸载。迟到的脚本结果即使与新选择同名也不能回填。
  const current = useRef<((event: string, payload: unknown) => void) | undefined>();
  useLayoutEffect(() => {
    if (!active || busy || !valid) return;
    current.current = (event, payload) => {
      if (componentLive && !componentLive(registry)) return;
      setInvalidEvent(!receiveComponentEvent(contribution, node, event, payload, fields, update));
    };
    return () => { current.current = undefined; };
  });
  const emit = useCallback((event: string, payload: unknown) => current.current?.(event, payload), []);

  if (!valid) return node.fallback ? display(node.fallback) : (
    <span role="status" className="text-meta text-fg-secondary"><bdi>{contribution.label}</bdi> · 组件参数不符合声明</span>
  );
  const view = narrow && contribution.narrow ? contribution.narrow : contribution.view;
  const title = contribution.label + ' · ' + pluginName;
  const Group = compact ? 'span' : 'div';
  return (
    <Group ref={container} data-plugin-component={contribution.id} title={title} role="group" aria-label={title}
      className={compact ? 'inline-flex min-w-0 max-w-full items-center gap-1' :
        `flex min-w-0 max-w-full flex-col gap-2 [overflow-wrap:anywhere] ${inRow ? 'flex-auto basis-56' : 'w-full'}`}>
      {plan.selection && !compact && (
        <span className="truncate text-caption text-fg-tertiary"><bdi>{title}</bdi></span>
      )}
      {view ? children(view, {
        plan, props: params, active, emit,
        outlet: (id) => node.slots && readField(node.slots, id) ? display(node.slots[id]) : undefined,
        store: storeEntry && node.store ? { entry: storeEntry, name: node.store, path: node.path } : undefined,
      }) : (active || parked) && contribution.web && (
        <WebView web={contribution.web} params={params} emit={emit} title={title} label={contribution.label}
          compact={compact} active={active} busy={busy} />
      )}
      {invalidEvent && <span role="alert" className="text-meta text-red-500">组件返回值与声明或目标字段不符。</span>}
    </Group>
  );
}

function Replacement({ node, display }: Pick<Props, 'node' | 'display'>) {
  return node.fallback ? display(node.fallback) : (
    <span role="status" className="text-meta text-fg-secondary">
      <bdi>{node.id}</bdi> · 组件不可用，请检查授权和连接
    </span>
  );
}

/** 在组件自身接住脚本加载和渲染错误，不能触发外层工作区的整页恢复。 */
export function PluginComponent(props: Props) {
  const { plan, node, display } = props;
  const fallback = <Replacement node={node} display={display} />;
  const identity = plan && JSON.stringify([uiToken(plan.definition), plan.selection]);
  return (
    <ContributionBoundary key={identity}>
      {plan ? (
        <ContributionBoundary fallback={node.fallback ? fallback : undefined}>
          <Suspense fallback={<span role="status" className="text-meta text-fg-secondary">正在加载组件…</span>}>
            <Instance {...props} plan={plan} />
          </Suspense>
        </ContributionBoundary>
      ) : fallback}
    </ContributionBoundary>
  );
}
