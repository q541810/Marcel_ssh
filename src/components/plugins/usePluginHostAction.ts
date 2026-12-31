import { useContext, useLayoutEffect, useRef, useState } from 'react';
import { checkPluginUiHost } from '@/lib/localPlugins';
import { parseAppError } from '@/lib/errors';
import { isLocalHostOperation, supportsHostOperationAt, type HostOperation, type PluginHost } from '@/lib/pluginHost';
import type { UiRegistration } from '@/lib/pluginUi';
import { emptyUiContext, ownPluginPage } from '@/lib/pluginUiRegistry';
import { HostPrompts, PluginUiRuntime } from './pluginUiRuntime';

// 只显示会实际提交的参数。读消息、引用、取文件信息等操作不能由插件伪造预览。
const withInput = new Set<HostOperation>([
  'draft.insert', 'draft.replace', 'chat.send', 'model.ask', 'memory.search', 'memory.add',
]);

function menuOptions(input: string) {
  const invalid = new Error('菜单需要非空选项列表，请检查插件返回的内容。');
  let values: unknown;
  try {
    values = JSON.parse(input);
  } catch {
    throw invalid;
  }
  if (!Array.isArray(values) || !values.length) throw invalid;
  return values.map((item: unknown) => {
    if (typeof item === 'string' && item.trim()) return { label: item, value: item };
    if (item && typeof item === 'object' && 'label' in item && typeof item.label === 'string' &&
        item.label.trim() && 'value' in item && typeof item.value === 'string') {
      return { label: item.label, value: item.value };
    }
    throw invalid;
  });
}

export interface HostButtons {
  unavailable: (operation: HostOperation) => string | undefined;
  run: (operation: HostOperation, input: string, complete: (result: string) => void) => void;
}

type Status = 'confirming' | 'running' | 'cancelling';

/** 插件只声明意图。可信按钮点击后由宿主确认，并用点击时的入口、修订和目标执行。 */
export function usePluginHostAction(
  entry: UiRegistration, host: PluginHost | undefined, active: boolean, clear: () => void, conflict: () => void,
) {
  const prompts = useContext(HostPrompts);
  const runtime = useContext(PluginUiRuntime);
  const current = useRef<AbortController | null>(null);
  const [status, setStatus] = useState<Status>();
  const [feedback, setFeedback] = useState('');
  const lifetime = entry.hostOperations?.length ? host?.signal : undefined;

  useLayoutEffect(() => {
    if (!active) return;
    const stop = () => current.current?.abort();
    lifetime?.addEventListener('abort', stop);
    return () => {
      lifetime?.removeEventListener('abort', stop);
      const controller = current.current;
      current.current = null;
      controller?.abort();
    };
  }, [active, lifetime]);

  function unavailable(operation: HostOperation) {
    if (!supportsHostOperationAt(entry.contribution.slot, operation)) return '当前位置不可用';
    if (!entry.hostOperations?.includes(operation)) return '请在本机插件中授权';
    if (lifetime?.aborted) return '请从原位置重新打开';
    if (isLocalHostOperation(operation)) return;
    if (!host?.actions[operation]) return '当前位置不可用';
  }

  async function run(operation: HostOperation, input: string, complete: (result: string) => void) {
    if (!active || !prompts || current.current || unavailable(operation)) return;
    const controller = new AbortController();
    const { signal } = controller;
    current.current = controller;
    setFeedback('');
    clear();
    try {
      const source = isLocalHostOperation(operation) ? undefined : host;
      const guard = source?.guard?.(operation);
      const target = typeof source?.target === 'function' ? source.target(operation) : source?.target;
      const preview = withInput.has(operation) ? input : source?.preview?.(operation) ?? '';
      function checkActive() {
        if (signal.aborted || lifetime?.aborted || current.current !== controller) {
          throw new DOMException('已取消', 'AbortError');
        }
      }
      async function authorize() {
        checkActive();
        await checkPluginUiHost(entry, operation);
      }
      async function verify() {
        await authorize();
        checkActive();
        guard?.();
      }

      // 菜单选项只能返回一个值，不能携带下一步动作。终端两项有专用的编辑、风险和审批流程。
      const menu = operation === 'ui.menu';
      if (source?.prepare) setStatus('running');
      const prepared = source?.prepare ? await source.prepare(operation, signal, entry) : undefined;
      checkActive();
      let answer: string | undefined;
      if (operation !== 'ui.open' && operation !== 'ui.notify' &&
          operation !== 'terminal.insert' && operation !== 'terminal.execute') {
        setStatus('confirming');
        answer = await prompts.ask({
          entry, operation, input: preview,
          target: [target, prepared?.target].filter(Boolean).join(' · '),
          options: menu ? menuOptions(input) : undefined,
        }, signal);
        if (answer === undefined) return;
      }

      setStatus('running');
      await authorize();
      checkActive();
      guard?.();
      if (menu && answer !== undefined) {
        complete(answer);
      } else if (operation === 'ui.notify') {
        if (!input.trim()) throw new Error('请输入要显示的提示。');
        prompts.notify({ plugin: entry.pluginName, text: input });
      } else if (operation === 'ui.open') {
        const target = ownPluginPage(runtime.registry, entry, input);
        if (!target) throw new Error('页面不可用，请检查本机插件授权和平台支持。');
        runtime.show({ entry: target, context: emptyUiContext, parents: [] });
      } else {
        const action = prepared?.perform ?? source?.actions[operation];
        if (!action) throw new Error('当前位置不可用。');
        const result = action({ input, signal, entry, verify });
        if (typeof result === 'string') {
          checkActive();
          complete(result);
        } else {
          const text = await result;
          // 选择文件、调用模型等可能持续较久。交回结果前复核授权，不重跑已经改变状态的 guard。
          await authorize();
          checkActive();
          complete(text);
        }
      }
    } catch (error) {
      if (current.current !== controller) return;
      const { kind, message } = parseAppError(error);
      if (kind === 'PluginConflict') conflict();
      else if (operation === 'terminal.execute' && signal.aborted) {
        setFeedback('已停止等待。如果命令已经执行，远端进程可能继续运行。');
      } else setFeedback(signal.aborted || kind === 'Cancelled' ? '已取消' : message);
    } finally {
      if (current.current === controller) {
        current.current = null;
        setStatus(undefined);
      }
    }
  }

  function cancel() {
    if (current.current && !current.current.signal.aborted) {
      setStatus('cancelling');
      current.current.abort();
    }
  }

  return {
    run, unavailable, cancel, feedback, clear: () => setFeedback(''),
    busy: !!status, confirming: status === 'confirming', cancelling: status === 'cancelling',
  };
}
