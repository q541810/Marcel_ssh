import { lazy, Suspense, useLayoutEffect, useRef, type KeyboardEvent } from 'react';
import { ShieldCheck } from 'lucide-react';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import { useAnimatedClose } from '@/hooks/useAnimatedPresence';
import { handleEscapeLayer } from '@/hooks/useEscapeLayer';
import type { ResourceDecision, ResourceRequest } from '@/lib/pluginResources';
import { hostPreview } from './pluginUiRuntime';

const MobileSheet = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? null : lazy(() => import('@/mobile/ui/MobileSheet'));
const title = '允许插件联网？';

interface Props {
  mobile: boolean;
  item: ResourceRequest;
  checking: boolean;
  reply: (decision: ResourceDecision) => void;
  close: () => void;
}

/** 与其他宿主确认层一样隔离键盘和焦点；审批按钮不接受插件自定文案。 */
function RequestBody({ item, mobile, checking, reply, close, closing, onAnimationEnd }: Props & {
  closing: boolean;
  onAnimationEnd: () => void;
}) {
  const body = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const container = body.current;
    const dialog = container?.closest<HTMLElement>('[role="dialog"]');
    const layer = dialog?.parentElement;
    if (!container || !dialog || !layer) return;
    layer.dataset.pluginHostPrompt = 'true';
    layer.dataset.pluginUiShell = 'true';
    dialog.setAttribute('aria-label', title);
    dialog.addEventListener('animationend', onAnimationEnd);
    const trigger = document.activeElement;
    container.focus({ preventScroll: true });
    return () => {
      dialog.removeEventListener('animationend', onAnimationEnd);
      if (trigger instanceof HTMLElement && trigger.isConnected && dialog.contains(document.activeElement)) {
        trigger.focus({ preventScroll: true });
      }
    };
  }, [onAnimationEnd]);

  function handleKey(event: KeyboardEvent<HTMLDivElement>) {
    event.stopPropagation();
    if (closing) return;
    if (event.key === 'Escape') {
      if (!mobile) handleEscapeLayer(event.nativeEvent);
      else if (!event.repeat && !event.nativeEvent.isComposing) close();
    }
    if (event.key !== 'Tab') return;
    const buttons = event.currentTarget.querySelectorAll('button:enabled');
    const first = buttons[0] as HTMLButtonElement | undefined;
    const last = buttons[buttons.length - 1] as HTMLButtonElement | undefined;
    if (event.target === event.currentTarget || event.target === (event.shiftKey ? first : last)) {
      event.preventDefault();
      (event.shiftKey ? last : first)?.focus();
    }
  }

  const disabled = checking || closing;
  return (
    <div ref={body} tabIndex={-1} onKeyDown={handleKey}
      className="space-y-3 px-4 pb-4 text-body text-fg outline-none wrap-anywhere">
      <div className="flex items-start gap-2 text-meta text-fg-secondary">
        <ShieldCheck size={16} aria-hidden className="shrink-0 text-indigo-400" />
        <div className="min-w-0">
          <p>本机插件 · <bdi>{hostPreview(item.pluginName)}</bdi></p>
          <p>插件 ID：<bdi dir="ltr" className="font-mono">{hostPreview(item.pluginId)}</bdi></p>
          <p>修订：<bdi dir="ltr" className="font-mono">{hostPreview(item.revision)}</bdi></p>
        </div>
      </div>
      <div className="space-y-1 rounded-lg bg-fill p-3">
        <p className="text-meta text-fg-secondary">请求方法与目标站点</p>
        <p dir="ltr" className="font-mono font-medium">
          <bdi>{hostPreview(item.method)}</bdi>{' '}<bdi>{hostPreview(item.origin)}</bdi>
        </p>
      </div>
      <p>仅限本机上此插件的当前修订和当前账号。允许使用上述方法访问该站点下的任意路径。</p>
      <p>请求可携带插件提供的数据，不会自动附带已有凭据。</p>
      <p className="text-meta text-fg-secondary">选择「本次应用运行期间」后，插件可重复访问，直到应用退出。可随时在「本机插件」中撤销联网授权。</p>
      <div className="flex flex-wrap justify-end gap-3 pt-1">
        <Button type="button" variant="secondary" className="hit-area" disabled={disabled} onClick={() => reply('deny')}>拒绝</Button>
        <Button type="button" variant="secondary" className="hit-area" disabled={disabled} onClick={() => reply('once')}>仅本次</Button>
        <Button type="button" variant="secondary" className="hit-area" disabled={disabled} onClick={() => reply('session')}>本次应用运行期间</Button>
      </div>
    </div>
  );
}

export function PluginResourcePrompt(props: Props) {
  const { closing, requestClose, onAnimationEnd } = useAnimatedClose(props.close);
  const Shell = props.mobile && MobileSheet ? MobileSheet : Modal;
  return (
    <Suspense fallback={null}>
      <Shell open={!closing} title={title} onClose={requestClose}>
        <RequestBody {...props} close={requestClose} closing={closing} onAnimationEnd={onAnimationEnd} />
      </Shell>
    </Suspense>
  );
}
