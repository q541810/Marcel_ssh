import type { UiScriptRequest, UiScriptResponse } from './pluginUiScript';
import { createUiScriptRuntime, UiScriptError } from './pluginUiScriptRuntime';

const scope = self as unknown as {
  onmessage: (event: MessageEvent<UiScriptRequest>) => void;
  postMessage: (message: UiScriptResponse) => void;
};

let runtime: Awaited<ReturnType<typeof createUiScriptRuntime>> | undefined;
scope.onmessage = async ({ data: { script, data } }) => {
  try {
    if (!runtime) {
      if (script === undefined) throw new UiScriptError('worker');
      runtime = await createUiScriptRuntime(script);
    }
    scope.postMessage({ html: runtime.render(data) });
  } catch (error) {
    // 错误只带宿主定义的类别。不要把脚本、表单或异常内容发回页面或日志。
    scope.postMessage({ error: error instanceof UiScriptError ? error.code : 'script' });
    runtime?.dispose();
    runtime = undefined;
  }
};
