import { QuickJSFFI } from '@jitl/quickjs-singlefile-browser-release-sync/ffi';
import loadModule from '@jitl/quickjs-singlefile-browser-release-sync/emscripten-module';
import { newQuickJSWASMModuleFromVariant, Scope } from 'quickjs-emscripten-core';
import type { UiScriptFailure, UiScriptRequest } from './pluginUiScript';

const CPU_MS = 500;
const MAX_HTML_BYTES = 256 * 1024;

export class UiScriptError extends Error {
  constructor(readonly code: UiScriptFailure) {
    super(code);
  }
}

/** 仅由 Worker 引用。每次打开页面都独立实例化，WASM 内嵌，不依赖外部资源。 */
export async function createUiScriptRuntime(script: string) {
  // 默认入口动态导入多个文件，和移动端的单文件 Worker 不兼容。
  const engine = await newQuickJSWASMModuleFromVariant({
    type: 'sync',
    importFFI: async () => QuickJSFFI,
    importModuleLoader: async () => loadModule,
  });
  const lifetime = new Scope();
  try {
    let deadline = performance.now() + CPU_MS;
    const expired = () => performance.now() >= deadline;
    const failure = () => new UiScriptError(expired() ? 'timeout' : 'script');
    const runtime = lifetime.manage(engine.newRuntime({
      memoryLimitBytes: 16 * 1024 * 1024,
      maxStackSizeBytes: 512 * 1024,
      interruptHandler: expired,
    }));
    const vm = lifetime.manage(runtime.newContext());
    // 不暴露任何宿主函数或模块加载器。输入经纯数据参数传递，绝不拼进源码。
    // 先捕获 JSON 方法，避免插件重写它们后影响序列化。只允许原始字符串跨出 VM。
    const bridge = lifetime.manage(vm.evalCode(`
      ((parse, stringify) => (render, json, limit) => {
        const html = render(parse(json))
        if (typeof html !== 'string') return false
        if (html.length > limit) return null
        return stringify(html)
      })(JSON.parse, JSON.stringify)
    `, 'bridge.js', { type: 'global' }));
    if (bridge.error) throw failure();
    const invoke = bridge.value;
    const limit = lifetime.manage(vm.newNumber(MAX_HTML_BYTES));
    const startup = vm.evalCode(script, 'page.js', { type: 'global' });
    // 不 unwrap / dump 客体抛出的异常对象，它可能带有 getter、私密值或大段输入。
    startup.dispose();
    if (startup.error || expired()) throw failure();
    const entry = lifetime.manage(vm.evalCode('render', 'entry.js', { type: 'global' }));
    if (entry.error || vm.typeof(entry.value) !== 'function') throw failure();
    const renderFunction = entry.value;

    function render(data: UiScriptRequest['data']) {
      if (!lifetime.alive) throw new UiScriptError('worker');
      return Scope.withScope((call) => {
        deadline = performance.now() + CPU_MS;
        const json = call.manage(vm.newString(JSON.stringify(data)));
        const result = call.manage(vm.callFunction(invoke, vm.undefined, renderFunction, json, limit));
        if (result.error || expired()) throw failure();
        if (vm.typeof(result.value) !== 'string') {
          throw new UiScriptError(vm.typeof(result.value) === 'boolean' ? 'invalid' : 'length');
        }
        const html: string = JSON.parse(vm.getString(result.value));
        if (new TextEncoder().encode(html).byteLength > MAX_HTML_BYTES) throw new UiScriptError('length');
        return html;
      });
    }
    return { render, dispose: () => lifetime.dispose() };
  } catch (error) {
    lifetime.dispose();
    throw error;
  }
}
