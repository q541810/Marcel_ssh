import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import Button from '@/components/ui/Button';
import { getErrorMessage } from '@/lib/errors';
import type { UiContext, UiWebPage } from '@/lib/pluginUi';
import { createUiScript } from '@/lib/pluginUiScript';
import { actionInput, parseResult } from './pluginViewModel';
import { parseWebMarkup } from './pluginWebMarkup';

interface Props {
  web: UiWebPage;
  context: UiContext;
  run: (action: string, input: string) => void;
  output: string;
  resultVersion?: number;
  busy: boolean;
}

export interface WebComponentProps {
  web: UiWebPage;
  params: Record<string, unknown>;
  onEmit: (event: string, value: Record<string, unknown>) => void;
}

type Surface = { page: Props; component?: never } | { component: WebComponentProps; page?: never };

// Android 原生桥也会注入子页面。iframe 永不允许脚本，srcDoc 永不拼入插件内容。
// 同源仅供宿主放入 React 控件。脚本在独立 Worker 的 QuickJS 中运行。
const POLICY = "default-src 'none'; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'";
const FRAME = `<!DOCTYPE html><html lang="zh-CN"><head>
<meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${POLICY}">
<style>
* { box-sizing: border-box }
body { margin: 0; padding: .25rem; font-family: var(--font-sans, system-ui);
  font-size: var(--text-body, 1rem); color: var(--color-fg); line-height: 1.5; overflow-wrap: anywhere }
button, input, textarea, fieldset { font: inherit; color: inherit; accent-color: var(--color-indigo-500);
  border-radius: var(--radius-lg, .5rem); max-width: 100%; border: 1px solid var(--color-field-edge) }
input, textarea { background: var(--color-field); padding: .45em .7em; scroll-margin-block: .5em }
button { background: var(--color-fill); padding: .45em 1em; cursor: pointer; touch-action: manipulation }
button:active { background: var(--color-fill-strong) }
button:disabled, button[aria-disabled=true] { cursor: default; opacity: .65 }
:focus-visible { outline: 2px solid var(--color-indigo-500); outline-offset: 2px }
label:has(input[type=radio]) { display: inline-flex; gap: .25em; padding: .4em }
output { white-space: pre-wrap }
svg { display: block; max-width: 100%; height: auto }
</style></head><body></body></html>`;

function connectFrame(frame: HTMLIFrameElement, doc: Document, embedded: boolean) {
  const root = document.documentElement;
  const theme = () => {
    const css = getComputedStyle(root);
    const target = doc.documentElement;
    const scheme = root.dataset.marcelTheme === 'light' ? 'light' : 'dark';
    if (target.dataset.marcelTheme !== scheme) {
      target.dataset.marcelTheme = scheme;
      target.style.colorScheme = scheme;
    }
    for (const token of [
      '--font-sans', '--text-body', '--text-title', '--text-meta', '--radius-lg',
      '--color-fg', '--color-fg-secondary', '--color-fg-tertiary', '--color-surface',
      '--color-surface-raised', '--color-field', '--color-field-edge', '--color-fill',
      '--color-fill-soft', '--color-fill-strong', '--color-indigo-500',
    ]) {
      const value = css.getPropertyValue(token);
      if (target.style.getPropertyValue(token) !== value) target.style.setProperty(token, value);
    }
  };
  theme();
  const observer = new MutationObserver(theme);
  observer.observe(root, { attributes: true, attributeFilter: ['style', 'data-marcel-theme'] });
  // 键盘顶起页面时，外壳只能看到 iframe 获得了焦点。还需要把框内的输入项移回可视区。
  const resize = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => {
    const field = doc.activeElement;
    if (document.activeElement !== frame || !field?.matches('input,textarea')) return;
    const { top, bottom } = field.getBoundingClientRect();
    if (top < 0 || bottom > frame.clientHeight) field.scrollIntoView({ block: 'nearest' });
  });
  resize?.observe(frame);
  // 组件随内容增减高度，宽度由父容器控制，框内媒体查询自然按组件宽度生效。
  // 分帧写回，避免尺寸观察回调中的同步嵌套布局。外框始终限制最大高度。
  let scheduled: number | undefined;
  const fit = embedded && typeof ResizeObserver !== 'undefined' ? new ResizeObserver(() => {
    if (scheduled !== undefined) return;
    scheduled = requestAnimationFrame(() => {
      scheduled = undefined;
      const height = `${doc.body.offsetHeight}px`;
      if (frame.style.height !== height) frame.style.height = height;
    });
  }) : null;
  fit?.observe(doc.body, { box: 'border-box' });
  // iframe 的按键不会冒泡到宿主 document。交给已有的弹层栈处理，避免越级关闭。
  const escape = (event: KeyboardEvent) => {
    if (event.key !== 'Escape' || event.isComposing || event.defaultPrevented) return;
    event.preventDefault();
    frame.dispatchEvent(new KeyboardEvent('keydown', {
      key: 'Escape', repeat: event.repeat, bubbles: true, cancelable: true,
    }));
  };
  doc.addEventListener('keydown', escape);
  return () => {
    observer.disconnect();
    resize?.disconnect();
    fit?.disconnect();
    if (scheduled !== undefined) cancelAnimationFrame(scheduled);
    doc.removeEventListener('keydown', escape);
  };
}

type Markup = ReturnType<typeof parseWebMarkup>;

type Snapshot = { page: Props } | { params: Record<string, unknown>; signature: string };

function changedEvent(previous: Snapshot, next: Snapshot) {
  if ('params' in next) {
    return 'params' in previous && previous.signature !== next.signature ? 'props' : undefined;
  }
  if (!('page' in previous)) return;
  const { resultVersion, output } = next.page;
  const changed = resultVersion === undefined
    ? output !== previous.page.output : resultVersion !== previous.page.resultVersion;
  if (changed) return 'result';
}

/** 复用同一隔离外壳，组件与普通页面的输入和按钮能力互斥。 */
export function PluginWebSession({ page, component, retry }: Surface & { retry: () => void }) {
  const { web } = page ?? component;
  const { html, script } = web;
  const output = page?.output ?? '';
  const embedded = !!component;
  const params = component?.params;
  const input = useMemo<Snapshot>(() => page ? { page } : {
    params: params!, signature: script ? JSON.stringify(params) : '',
  }, [page, params, script]);
  const frame = useRef<HTMLIFrameElement>(null);
  const [doc, setDoc] = useState<Document | null>(null);
  const [markup, setMarkup] = useState<Markup | null>(null);
  const [error, setError] = useState('');
  const [inputError, setInputError] = useState(false);
  const [rendering, setRendering] = useState(false);
  const notify = useRef<((event: string) => void) | null>(null);
  const latest = useRef(input);
  const failure = error || (markup && !markup.accepts(output) ? '插件页面展开的结果过长。' : '');

  useLayoutEffect(() => {
    if (!failure && doc && frame.current) return connectFrame(frame.current, doc, embedded);
  }, [doc, failure, embedded]);

  useLayoutEffect(() => {
    const event = changedEvent(latest.current, input);
    latest.current = input;
    if (event) notify.current?.(event);
  }, [input]);

  useEffect(() => {
    if (failure) return;
    let active = true;
    let updating = false;
    let current: Markup;
    const guest = script ? createUiScript(script) : null;
    const dispose = () => {
      if (!active) return;
      active = false;
      notify.current = null;
      guest?.dispose();
    };
    const fail = (err: unknown) => {
      if (!active) return;
      dispose();
      setError(getErrorMessage(err));
    };
    const update = async (event: string) => {
      if (!active || !guest || updating) return;
      updating = true;
      setRendering(true);
      try {
        const snapshot = latest.current;
        const base = { html, values: current.values, event };
        const next = await guest.render('params' in snapshot ? { ...base, props: snapshot.params } : {
          ...base, context: snapshot.page.context, output: snapshot.page.output,
          result: parseResult(snapshot.page.output),
        });
        if (!active) return;
        const changed = changedEvent(snapshot, latest.current);
        // 参数快速变化时只展示最新一帧，避免用户点到已失效的选项。
        if (changed !== 'props') {
          current = parseWebMarkup(next, current.values);
          setMarkup(current);
        }
        updating = false;
        if (changed) void update(changed);
        else setRendering(false);
      } catch (err) {
        fail(err);
      }
    };

    try {
      current = parseWebMarkup(html);
      if (guest) {
        notify.current = update;
        void update('mount');
      } else {
        setMarkup(current);
      }
    } catch (err) {
      fail(err);
    }
    return dispose;
  }, [html, script, failure]);

  if (failure) {
    return (
      <div className="flex flex-wrap items-center gap-3 text-body">
        <span className="text-fg-secondary" role="alert">{failure}</span>
        <Button variant="secondary" onClick={retry}>重新打开</Button>
      </div>
    );
  }

  const pending = !!page?.busy || rendering;
  const execute = (action: string, template?: string) => {
    if (!page || !markup || pending || !web.actions?.includes(action)) return;
    const input = actionInput(template, {
      context: page.context, values: markup.values, output, result: parseResult(output),
    });
    setInputError(input === null);
    if (input !== null) page.run(action, input);
  };
  const notifyScript = script ? (event: string) => notify.current?.(event) : undefined;
  const ready = !!doc && !!markup;
  const maxHeight = 'min(62vh, calc(100vh - var(--ime-bottom, 0px) - 8rem))';
  return (
    <div className="relative flex min-h-0 min-w-0 flex-col" style={embedded ? undefined : { height: 'var(--plugin-viewport, auto)' }} aria-busy={!ready || pending}>
      {inputError && <p role="alert" className="mb-2 text-meta text-red-400">输入过长，请缩短后重试。</p>}
      {!ready && (
        <div role="status" className="absolute inset-0 grid place-items-center text-body text-fg-secondary">
          {embedded ? '正在加载组件…' : '正在加载插件页面…'}
        </div>
      )}
      <iframe
        ref={frame}
        title={embedded ? '插件自定义组件' : '插件自定义页面'}
        referrerPolicy="no-referrer"
        sandbox="allow-same-origin"
        srcDoc={FRAME}
        className={embedded ? 'block min-h-9 w-full min-w-0 border-0' : 'block min-h-36 w-full border-0'}
        style={{
          ...(embedded ? { maxHeight } : { height: `var(--plugin-viewport, ${maxHeight})` }),
          visibility: ready ? 'visible' : 'hidden',
        }}
        onLoad={e => {
          const child = e.currentTarget.contentDocument;
          if (child?.head.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute('content') === POLICY) {
            setDoc(child);
          } else {
            setError('无法打开隔离的插件页面。');
          }
        }}
      />
      {doc && web.css && createPortal(<style>{web.css}</style>, doc.head)}
      {doc && markup && createPortal(markup.render(component
        ? { pending, emit: component.onEmit, notify: notifyScript }
        : { pending, output, actions: web.actions ?? [], run: execute, notify: notifyScript },
      ), doc.body)}
      {ready && !script && !markup.hasOutput && output && (
        <div role="status" className="max-h-56 overflow-auto whitespace-pre-wrap text-body text-fg [overflow-wrap:anywhere]">
          {output}
        </div>
      )}
    </div>
  );
}

export function PluginWebPage(props: Props) {
  const [attempt, setAttempt] = useState(0);
  return <PluginWebSession page={props} key={attempt} retry={() => setAttempt(n => n + 1)} />;
}
