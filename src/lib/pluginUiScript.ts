import type { UiContext, UiValues } from './pluginUi';

/** 只传页面主动展示的字段。不要把宿主状态、动作回调或插件安装记录交给脚本。 */
export interface UiScriptData {
  html: string;
  context: UiContext;
  values: UiValues;
  result: unknown;
  output: string;
  event: string;
}

/** 组件不继承所在页面的上下文、结果或其他表单字段。 */
interface ComponentScriptData {
  html: string;
  props: Record<string, unknown>;
  values: UiValues;
  event: string;
}

export interface UiScriptRequest {
  script?: string;
  data: UiScriptData | ComponentScriptData;
}

const failures = {
  worker: '无法启动插件页面，请重新打开。',
  script: '插件页面脚本运行失败，请重新打开。',
  timeout: '插件页面脚本运行超时，请重新打开。',
  invalid: '插件页面的 render 函数必须同步返回 HTML 文本。',
  length: '插件页面返回的 HTML 超过 256 KiB。',
} as const;

export type UiScriptFailure = keyof typeof failures;
export type UiScriptResponse = { html: string } | { error: UiScriptFailure };

interface Pending {
  resolve: (html: string) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

const closed = '插件页面已关闭。';

/** 每个页面一条独立线程。即使底层解释器卡死，宿主也能按时终止它。 */
export function createUiScript(script: string) {
  let worker: Worker | undefined;
  let pending: Pending | undefined;
  let disposed = false;

  function stop(reason: string) {
    if (disposed) return;
    disposed = true;
    if (worker) {
      worker.onmessage = worker.onerror = worker.onmessageerror = null;
      worker.terminate();
      worker = undefined;
    }
    if (pending) {
      clearTimeout(pending.timer);
      pending.reject(new Error(reason));
      pending = undefined;
    }
  }

  function receive({ data }: MessageEvent<UiScriptResponse>) {
    if (!pending || disposed) return;
    if ('error' in data) {
      stop(failures[data.error]);
      return;
    }
    clearTimeout(pending.timer);
    pending.resolve(data.html);
    pending = undefined;
  }

  function render(input: UiScriptRequest['data']): Promise<string> {
    if (disposed) return Promise.reject(new Error(closed));
    if (pending) return Promise.reject(new Error('插件页面还在更新，请稍后重试。'));
    return new Promise((resolve, reject) => {
      const first = !worker;
      // 首次要加载本地脚本和编译 WASM，单次插件计算另有更短的预算。
      const timer = setTimeout(() => stop(failures.timeout), first ? 10_000 : 2_000);
      pending = { resolve, reject, timer };
      try {
        if (!worker) {
          worker = new Worker(new URL('./pluginUiScript.worker.ts', import.meta.url), { type: 'module' });
          worker.onmessage = receive;
          worker.onerror = (error) => {
            error.preventDefault();
            stop(failures.worker);
          };
          worker.onmessageerror = () => stop(failures.worker);
        }
        const { html, values, event } = input;
        const data = 'props' in input
          ? { html, values, event, props: input.props }
          : { html, values, event, context: input.context, result: input.result, output: input.output };
        worker.postMessage({ script: first ? script : undefined, data } satisfies UiScriptRequest);
      } catch {
        stop(failures.worker);
      }
    });
  }

  return { render, dispose: () => stop(closed) };
}
