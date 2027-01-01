import { useContext, useLayoutEffect, useRef, useState } from 'react';
import { checkPluginUiHost, grantPluginUiOnce, releasePluginUi } from '@/lib/localPlugins';
import { parseAppError } from '@/lib/errors';
import { isLocalHostOperation, supportsHostOperationAt, type HostOperation, type PluginHost } from '@/lib/pluginHost';
import type { UiRegistration } from '@/lib/pluginUi';
import { emptyUiContext, ownPluginPage } from '@/lib/pluginUiRegistry';
import { HostPrompts, PluginUiRuntime, type HostQuestion, type PromptApi } from './pluginUiRuntime';
import { useHostConsent } from './hostConsent';

// 只显示会实际提交的参数。读消息、引用、取文件信息等操作不能由插件伪造预览。
const withInput = new Set<HostOperation>([
  'draft.insert', 'draft.replace', 'chat.send', 'model.ask', 'memory.search', 'memory.add',
  'files.mkdir', 'files.rename',
]);

const terminalReview = new Set<HostQuestion['operation']>(['terminal.insert', 'terminal.execute', 'terminal.inspect']);
const preflight = new Set<HostOperation>([
  'model.ask', 'memory.search', 'memory.add', 'files.list', 'files.mkdir', 'files.rename',
]);

/** 按钮与主动申请都要在等待异步预检前锁定宿主的真实目标和参数。 */
export function captureHostTarget(host: PluginHost | undefined, operation: HostOperation, input: string) {
  return {
    guard: host?.guard?.(operation),
    target: typeof host?.target === 'function' ? host.target(operation) : host?.target,
    preview: withInput.has(operation) ? input : host?.preview?.(operation) ?? '',
    prepare: (signal: AbortSignal, entry: UiRegistration, permit?: string) =>
      host?.prepare?.(operation, signal, entry, permit, input),
    perform: host?.actions[operation],
  };
}

/** 终端操作由命令风险检查后的原生确认层接管，不能在检查前用普通确认替代。 */
export function confirmHostTarget(
  prompts: PromptApi, question: HostQuestion, signal: AbortSignal,
  prepared?: { target: string }, onConfirm?: () => void,
) {
  if (terminalReview.has(question.operation)) return '';
  onConfirm?.();
  return prompts.ask({
    ...question, target: [question.target, prepared?.target].filter(Boolean).join(' · '),
  }, signal);
}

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
  revoke?: (operation: HostOperation) => (() => void) | undefined;
  run: (operation: HostOperation, input: string, complete: (result: string) => void) => void;
}

type Status = 'confirming' | 'running' | 'cancelling';

/** 插件只声明意图。可信按钮点击后由宿主确认，并用点击时的入口、修订和目标执行。 */
export function usePluginHostAction(
  entry: UiRegistration, host: PluginHost | undefined, active: boolean, clear: () => void, conflict: () => void,
  choicesCurrent?: () => boolean,
) {
  const prompts = useContext(HostPrompts);
  const runtime = useContext(PluginUiRuntime);
  const current = useRef<AbortController | null>(null);
  const [status, setStatus] = useState<Status>();
  const [feedback, setFeedback] = useState('');
  const lifetime = entry.hostOperations?.length || entry.requestableOperations?.length ? host?.signal : undefined;
  const consent = useHostConsent(entry, lifetime);

  useLayoutEffect(() => {
    // 工作区标签隐藏时仍保留组件。旧调用的 finally 不再拥有状态，新目标主动复位。
    setStatus(undefined);
    setFeedback('');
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
    if (!entry.hostOperations?.includes(operation) &&
        !entry.requestableOperations?.includes(operation)) return '请在本机插件中授权';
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
    let grant: { permit: string; scope: string } | undefined;
    let session: AbortSignal | undefined;
    let submitted = false;
    const stop = () => controller.abort();
    try {
      const source = isLocalHostOperation(operation) ? undefined : host;
      const selection = captureHostTarget(source, operation, input);
      const { guard, target, preview } = selection;
      function checkActive() {
        if (signal.aborted || lifetime?.aborted || current.current !== controller) {
          throw new DOMException('已取消', 'AbortError');
        }
        if (!submitted) checkChoices();
      }
      function checkChoices() {
        if (choicesCurrent && !choicesCurrent()) throw new Error('联动选项已更改，请核对后重新操作。');
      }
      async function authorize() {
        checkActive();
        await checkPluginUiHost(entry, operation, grant);
      }
      async function verify() {
        await authorize();
        checkActive();
        checkChoices();
        guard?.();
      }

      // 菜单选项只能返回一个值，不能携带下一步动作。终端有专用的编辑、风险和审批流程。
      const menu = operation === 'ui.menu';
      // 查看模型目录和任务数字可以按会话确认。涉及内容、写入或费用的操作仍须逐次核对。
      const simple = operation === 'task.status' || operation === 'model.list';
      const separate = !source || terminalReview.has(operation) || preflight.has(operation);
      let approved = false;
      if (!entry.hostOperations?.includes(operation)) {
        session = consent.get(operation);
        if (!session) {
          setStatus('confirming');
          const answer = await prompts.ask({
            entry, operation, target, input: !source && !menu ? input : separate ? '' : preview,
            grant: { remember: !!lifetime, permissionOnly: separate && (menu || !!source) },
          }, signal);
          checkActive();
          if (answer !== 'once' && answer !== 'session') return;
          guard?.();
          if (answer === 'session') session = consent.change(operation, true);
          approved = !separate;
        } else approved = simple;
        session?.addEventListener('abort', stop, { once: true });
        const scope = host?.scopeId || host?.key || 'local';
        setStatus('running');
        const permit = await grantPluginUiOnce(entry, operation, scope);
        if (!permit) throw new Error('未能确认本次授权，请重试。');
        grant = { permit, scope };
        checkActive();
        guard?.();
      }
      if (source?.prepare) setStatus('running');
      const prepared = await selection.prepare(signal, entry, grant?.permit);
      checkActive();
      let answer: string | undefined;
      if (!approved && operation !== 'ui.open' && operation !== 'ui.notify') {
        answer = await confirmHostTarget(prompts, {
          entry, operation, input: preview, target,
          options: menu ? menuOptions(input) : undefined,
        }, signal, prepared, () => setStatus('confirming'));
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
        const action = prepared?.perform ?? selection.perform;
        if (!action) throw new Error('当前位置不可用。');
        submitted = true;
        const result = action({ input, signal, entry, verify, ...(grant && { permit: grant.permit }) });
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
      else if ((operation === 'terminal.execute' || operation === 'terminal.inspect') && signal.aborted) {
        setFeedback('已停止等待。如果命令已经执行，远端进程可能继续运行。');
      } else if (submitted && (operation === 'files.mkdir' || operation === 'files.rename') && signal.aborted) {
        setFeedback('已停止等待，已发送的操作可能已生效，请刷新目录核对。');
      } else setFeedback(signal.aborted || kind === 'Cancelled' ? '已取消' : message);
    } finally {
      session?.removeEventListener('abort', stop);
      if (grant) void releasePluginUi(grant.permit).catch(() => { /* 已消费或超时的授权不能重用 */ });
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
    revoke: (op: HostOperation) => consent.get(op) ? () => { consent.change(op, false); } : undefined,
    run, unavailable, cancel, feedback, clear: () => setFeedback(''),
    busy: !!status, confirming: status === 'confirming', cancelling: status === 'cancelling',
  };
}
