import { lazy, Suspense, useContext, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { ShieldCheck } from 'lucide-react';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import { parseAppError } from '@/lib/errors';
import { checkPluginUiHost } from '@/lib/localPlugins';
import type { PluginArtifact } from '@/lib/pluginArtifacts';
import type { PluginHost } from '@/lib/pluginHost';
import operations from '@/lib/pluginServiceOperations.json';
import {
  isConversationService, isWebService, needsBoundConversation, prepareWebService, requestServicePermit,
  serviceEntryPrefix, serviceLabels, serviceModelBudget, watchServiceRequests,
  type ServiceRequest,
} from '@/lib/pluginServices';
import type { UiRegistration } from '@/lib/pluginUi';
import { usePluginServiceTargets, type PluginServiceTarget } from './pluginServiceTargets';
import { prepareConversationService } from './pluginConversationService';
import { hostPreview, HostPrompts, HostPromptVisible, PluginUiRuntime, type PromptApi } from './pluginUiRuntime';
import { captureHostTarget, confirmHostTarget } from './usePluginHostAction';

const MobileSheet = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? null : lazy(() => import('@/mobile/ui/MobileSheet'));
const ArtifactCard = lazy(() => import('@/components/agent/PluginArtifacts').then((m) => ({ default: m.PluginArtifactCard })));

function unavailable(item: ServiceRequest) {
  if (item.operation === 'task.context') return '请先在已连接的远程终端中打开主对话。';
  switch (operations[item.operation].target) {
    case 'terminal': return '请先打开已连接的终端。';
    case 'file':
      if (item.operation === 'files.download') return '请在文件管理器勾选要下载的文件。';
      if (item.operation === 'files.rename') return '请在文件管理器勾选要改名的一项。';
      return '请在文件管理器打开已连接的远程目录。';
    default: return needsBoundConversation(item.operation, item.conversationId) ? '请先打开可用的主对话。' : '请先选择主机。';
  }
}

function registration(item: ServiceRequest): UiRegistration {
  const target = operations[item.operation].target;
  return {
    pluginId: item.pluginId, pluginName: item.pluginName, revision: item.revision,
    contribution: {
      id: serviceEntryPrefix + item.ticket, label: item.pluginName,
      slot: target === 'terminal' ? 'terminal.toolbar' : target === 'file' ? 'files.menu' : 'agent.input.left',
    },
  };
}

interface Attempt {
  controller: AbortController;
  target?: PluginServiceTarget;
  choices?: readonly PluginServiceTarget[];
  submitted?: boolean;
}

function matches(targets: readonly PluginServiceTarget[], selected: PluginServiceTarget) {
  return !selected.host.signal?.aborted && targets.some((item) => item.id === selected.id &&
    item.host.signal === selected.host.signal && item.host.key === selected.host.key &&
    item.host.scopeId === selected.host.scopeId && item.conversationId === selected.conversationId &&
    item.connectionId === selected.connectionId && item.sessionId === selected.sessionId);
}

/** 同一份原生确认与命令审批，主动请求另用一次性票据。插件不能指定宿主、地址或会话。 */
async function review(
  item: ServiceRequest, prompts: PromptApi, attempt: Attempt, available: () => readonly PluginServiceTarget[],
  deliver: (files: PluginArtifact[]) => void, cancel: () => void, mobile: boolean,
) {
  const { operation, input } = item;
  const { signal } = attempt.controller;
  const entry = registration(item);
  const choices = available();
  let selected = choices[0];
  if (choices.length > 1) {
    attempt.choices = choices;
    const picked = await prompts.ask({
      entry, operation, input: operation === 'model.ask' ? input : '', pickTarget: true,
      options: choices.map((target) => ({ label: target.label, value: target.id })),
    }, signal);
    attempt.choices = undefined;
    if (picked === undefined) return null;
    const choice = choices.find((target) => target.id === picked);
    if (!choice) return null;
    selected = choice;
  }
  if (!selected || signal.aborted || !matches(available(), selected)) return null;
  attempt.target = selected;
  const { host, conversationId, connectionId } = selected;
  let afterChange: (() => void) | undefined;
  function checkActive() {
    if (signal.aborted || (attempt.target && !matches(available(), selected))) {
      throw new DOMException('操作目标已失效，请重新发起请求。', 'AbortError');
    }
    afterChange?.();
  }
  // 仅在已改名或即将同步提交绑定时放开旧目标。停止等待、撤权及新绑定仍须复核。
  function replaceTarget(check?: () => void) {
    checkActive();
    host.signal?.removeEventListener('abort', cancel);
    attempt.target = undefined;
    afterChange = check;
  }
  host.signal?.addEventListener('abort', cancel, { once: true });
  try {
    const normal = operation === 'chat.create' || isWebService(operation) || isConversationService(operation)
      ? undefined : captureHostTarget(host, operation, input);
    const scope = host.scopeId || host.key;
    const permit = await requestServicePermit(item.ticket, scope);
    checkActive();
    if (!permit) throw new Error('授权已失效，请重新发起请求。');
    async function authorize() {
      checkActive();
      await checkPluginUiHost(entry, operation, { permit, scope });
      checkActive();
    }
    async function verify() {
      await authorize();
      normal?.guard?.();
    }
    normal?.guard?.();
    let prepared: Awaited<ReturnType<NonNullable<PluginHost['prepare']>>>;
    let preview = normal?.preview ?? input;
    if (isConversationService(operation)) {
      const service = await prepareConversationService(operation, input, selected, { permit, mobile, checkActive, replaceTarget });
      prepared = service;
      preview = service.preview;
    } else if (isWebService(operation)) {
      if (!conversationId || !connectionId) throw new Error('请先选择可用的主对话。');
      prepared = await prepareWebService({
        id: item.pluginId, revision: item.revision, entry: entry.contribution.id, operation,
        input, conversationId, connectionId, permit,
      }, signal, deliver);
    } else {
      prepared = await normal?.prepare(signal, entry, permit);
    }
    checkActive();
    const perform = prepared?.perform ?? (operation === 'chat.create' ? host.actions[operation] : normal?.perform);
    if (!perform) throw new Error(unavailable(item));
    // 只按预检的实际模型查询。更换对话、模型或任务段后不能复用次数。
    const selection = operation === 'model.ask' ? prepared?.modelSelection : undefined;
    if (operation === 'model.ask' && !selection) throw new Error('无法核对模型，请重新申请。');
    const authorized = selection && await serviceModelBudget(item.ticket, selection, null);
    checkActive();
    if (authorized !== true) {
      const answer = await confirmHostTarget(prompts, {
        entry, operation, input: preview, target: normal?.target || selected.label,
        modelBudget: !!selection,
      }, signal, prepared);
      if (answer === undefined) return null;
      if (selection) {
        await verify();
        if (await serviceModelBudget(item.ticket, selection, Number(answer)) !== true) {
          throw new Error('本次模型调用授权已失效，请重新申请。');
        }
      }
    }
    await verify();
    const onRenamed = operation === 'files.rename' ? () => replaceTarget() : undefined;
    attempt.submitted = true;
    const result = await perform({ input, signal, entry, verify, permit, onRenamed });
    await authorize();
    return result;
  } finally {
    host.signal?.removeEventListener('abort', cancel);
  }
}

function ServiceReview({ item, count, reply, deliver }: {
  item: ServiceRequest;
  count: number;
  reply: (result: string | null) => void;
  deliver: (files: PluginArtifact[]) => void;
}) {
  const prompts = useContext(HostPrompts);
  const { mobile } = useContext(PluginUiRuntime);
  const targets = usePluginServiceTargets(item.operation, item.conversationId);
  const live = useRef(targets);
  const active = useRef<Attempt | null>(null);
  const [working, setWorking] = useState(false);

  function cancel() {
    const attempt = active.current;
    active.current = null;
    attempt?.controller.abort();
    reply(null);
  }

  function stop() {
    if (active.current?.submitted) {
      const text = item.operation.startsWith('terminal.') ? '已停止等待。如果命令已经执行，远端进程可能继续运行。'
        : item.operation === 'files.mkdir' || item.operation === 'files.rename' ?
          '已发送的操作可能已生效，请刷新目录核对。' : '已停止等待。已提交的操作可能继续执行。';
      prompts?.notify({ plugin: item.pluginName, text });
    }
    cancel();
  }

  useLayoutEffect(() => {
    live.current = targets;
    const progress = active.current;
    if ((progress?.target && !matches(targets, progress.target)) ||
        progress?.choices?.some((choice) => !matches(targets, choice))) cancel();
  });

  useLayoutEffect(() => () => {
    const attempt = active.current;
    active.current = null;
    attempt?.controller.abort();
  }, []);

  async function begin() {
    if (active.current || !prompts || !targets.length) return;
    const attempt: Attempt = { controller: new AbortController() };
    active.current = attempt;
    setWorking(true);
    try {
      const result = await review(item, prompts, attempt, () => live.current, deliver, cancel, mobile);
      if (active.current === attempt) reply(result);
    } catch (error) {
      if (active.current !== attempt) return;
      const { kind, message } = parseAppError(error);
      if (kind !== 'Cancelled') prompts.notify({ plugin: item.pluginName, text: message });
      reply(null);
    }
  }

  return (
    <section aria-label="插件服务请求" className="pointer-events-auto flex max-h-[55dvh] flex-wrap items-center gap-2 overflow-y-auto rounded-xl surface-glass p-3 text-body">
      <div className="min-w-0 flex-1 basis-40">
        <div className="flex items-center gap-1.5 text-meta text-fg-secondary" role="status">
          <ShieldCheck size={15} className="shrink-0 text-indigo-400" aria-hidden />
          <bdi className="truncate">{item.pluginName}</bdi>
          <span className="shrink-0">{item.source}{count > 1 && ' · 共 ' + count + ' 项'}</span>
        </div>
        <p className="mt-1 font-medium">{serviceLabels[item.operation]}</p>
        <p className={`text-meta text-fg-secondary ${targets.length ? 'truncate' : ''}`}>
          {working ? '正在等待处理…' : targets.length > 1 ? '请先选择操作目标' :
            targets.length ? <bdi>{targets[0].label}</bdi> : unavailable(item)}
        </p>
        {item.operation === 'model.ask' && !working && targets.length === 1 && (
          <details className="mt-1 text-meta">
            <summary className="cursor-pointer text-fg-secondary">已授权时会直接调用，可能计费。查看详情</summary>
            <bdi className="block text-fg-secondary [overflow-wrap:anywhere]">{item.pluginId}</bdi>
            <bdi className="block [overflow-wrap:anywhere]">{hostPreview(targets[0].label)}</bdi>
            <pre className="mt-1 max-h-[25dvh] select-text overflow-y-auto whitespace-pre-wrap [overflow-wrap:anywhere]">
              {hostPreview(item.input)}
            </pre>
          </details>
        )}
      </div>
      <div className="ml-auto flex gap-1">
        <Button type="button" variant="ghost" className="hit-area" onClick={stop}>{working ? '停止等待' : '拒绝'}</Button>
        {!working && targets.length > 0 && (
          <Button type="button" variant="secondary" className="hit-area" onClick={() => void begin()}>
            {targets.length > 1 ? '选择目标' : item.operation === 'model.ask' ? '处理申请' : '核对操作'}
          </Button>
        )}
      </div>
    </section>
  );
}

function Receipts({ files, clear }: { files: PluginArtifact[]; clear: () => void }) {
  const { mobile } = useContext(PluginUiRuntime);
  const [open, setOpen] = useState(false);
  const Shell = mobile && MobileSheet ? MobileSheet : Modal;
  return (
    <div className="pointer-events-auto ml-auto flex items-center gap-1 rounded-xl surface-glass p-1">
      <Button type="button" variant="secondary" className="hit-area" onClick={() => setOpen(true)}>查看插件附件（{files.length}）</Button>
      <Button type="button" variant="ghost" className="hit-area" onClick={clear}>关闭提示</Button>
      {open && (
        <Suspense fallback={null}>
          <Shell open title="本机插件附件" onClose={() => setOpen(false)}>
            <div className="space-y-3 px-4 pb-4">
              {files.map((file) => <ArtifactCard key={file.id} id={file.id} label={file.name} mobile={mobile} />)}
            </div>
          </Shell>
        </Suspense>
      )}
    </div>
  );
}

/** 双端共用一个被动待处理入口，不在输入时自动弹窗。只挂载队首所需的目标。 */
export function PluginServiceRequests() {
  const [queue, setQueue] = useState<ServiceRequest[]>([]);
  const [files, setFiles] = useState<PluginArtifact[]>([]);
  const prompts = useContext(HostPrompts);
  const promptOpen = useContext(HostPromptVisible);
  const observer = useRef<ReturnType<typeof watchServiceRequests> | null>(null);
  useEffect(() => {
    if (!prompts) return;
    const handle = watchServiceRequests(setQueue, (text) => prompts.notify({ plugin: '服务请求', text }));
    observer.current = handle;
    return () => {
      observer.current = null;
      handle.dispose();
    };
  }, [prompts]);
  const item = queue[0];
  if (!item && !files.length) return null;
  return (
    <div data-plugin-ui-inline="" hidden={promptOpen}
      className="pointer-events-none fixed inset-x-3 bottom-[max(4.5rem,calc(var(--ime-bottom,0px)+1rem))] z-[70] mx-auto max-w-lg space-y-2 text-fg">
      {item && (
        <ServiceReview key={item.ticket} item={item} count={queue.length}
          reply={(result) => observer.current?.reply(item.ticket, result)}
          deliver={(next) => setFiles((existing) => [...next, ...existing])} />
      )}
      {files.length > 0 && <Receipts files={files} clear={() => setFiles([])} />}
    </div>
  );
}
