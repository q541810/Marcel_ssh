import { useContext, useLayoutEffect, useState } from 'react';
import { Channel, invoke } from '@tauri-apps/api/core';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { HostPrompts, PluginUiRuntime, type PromptApi } from '@/components/plugins/pluginUiRuntime';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { isDebugSession } from '@/lib/debugServer';
import { newId } from '@/lib/llmRegistry';
import { cancelPendingPluginRequest } from '@/lib/localPlugins';
import type { HostRequest, PluginHost } from '@/lib/pluginHost';
import { uiSharesChoices } from '@/lib/pluginUi';
import { formatInteractionSessionLabel, formatSessionAddress } from '@/lib/privacy';
import { getTerminalSessionView } from '@/lib/terminalSessionView';
import { useSessionStore } from '@/stores/sessionStore';
import { systemPanelKey } from './useSystemPanelSnapshot';

interface TerminalReview {
  approvalId: string;
  host: string;
  port: number;
  username: string;
  reason: string;
  disposition: 'Allow' | 'Approval' | 'ForceApproval';
  fields?: string[];
}

const cancelled = () => ({ kind: 'Cancelled', message: '已取消' });

// 只接受编辑器和审批面板能原样展示的字符。不能剔除或转义后继续发送另一份文本。
function checkVisibleCommand(text: string) {
  if (/[\p{Cc}\p{Cs}\p{Bidi_Control}]/u.test(text.replace(/[\t\n]/g, ''))) {
    throw new Error('命令包含无法可靠展示的控制字符，请检查内容。');
  }
}

function metricRequest(input: string): { command: string; fields: string[] } {
  const invalid = new Error('请指定要执行的命令和需要核对的指标名称。');
  let args;
  try { args = JSON.parse(input); } catch { throw invalid; }
  if (!args || typeof args.command !== 'string' || !Array.isArray(args.fields) ||
      Object.keys(args).some((key) => !['command', 'fields'].includes(key)) ||
      !args.fields.length || args.fields.some((name: unknown) => typeof name !== 'string' ||
        !/^[\w.-]+$/.test(name)) || new Set(args.fields).size !== args.fields.length) throw invalid;
  return args;
}

/** 初始命令只有一份。确认时仅交回这一次的随机标识，不能另传命令、会话或目标。 */
async function execute(
  prompts: PromptApi, request: HostRequest, sessionId: string, privacy: boolean, inspect = false,
) {
  const { entry, input, signal, verify } = request;
  const { command, fields } = inspect ? metricRequest(input) : { command: input, fields: [] };
  const operation = inspect ? 'terminal.inspect' : 'terminal.execute';
  checkVisibleCommand(command);
  const requestId = newId();
  const review = new Channel<TerminalReview>();
  const promptLifetime = new AbortController();
  let reviewError: unknown;
  let received = false;
  let approvedTarget: string | undefined;
  function stop() {
    if (promptLifetime.signal.aborted) return;
    promptLifetime.abort();
    cancelPendingPluginRequest(requestId, pending);
  }
  async function confirm(target: TerminalReview) {
    if (received || promptLifetime.signal.aborted) return;
    received = true;
    try {
      await verify();
      if (JSON.stringify(target.fields ?? []) !== JSON.stringify(fields)) throw new Error('请重新确认指标名称。');
      const address = formatInteractionSessionLabel(target, privacy);
      const answer = await prompts.ask({
        entry, operation, input: command,
        target: inspect ? address + ' · 指标 ' + fields.join('、') : address,
        reason: target.disposition === 'Allow' ? undefined : target.reason,
      }, promptLifetime.signal);
      if (answer === undefined) return stop();
      await verify();
      if (promptLifetime.signal.aborted || signal.aborted) return;
      approvedTarget = address;
      await invoke<void>('plugin_terminal_execute', { approvalId: target.approvalId });
    } catch (error) {
      reviewError = error;
      stop();
    }
  }
  review.onmessage = (target) => { void confirm(target); };
  const pending = invoke<string>('plugin_terminal_prepare', {
    request: {
      requestId, sessionId, command, ...(inspect && { fields }),
      ...(request.permit && { permit: request.permit }),
      id: entry.pluginId, revision: entry.revision, entry: entry.contribution.id,
    },
    review,
  });
  signal.addEventListener('abort', stop, { once: true });
  try {
    const result = await pending;
    if (!inspect) return result;
    if (!approvedTarget) throw cancelled();
    await verify();
    const shared = await prompts.ask({ entry, operation, target: approvedTarget, shareMetrics: true, input: result },
      promptLifetime.signal);
    if (shared === undefined) throw new Error('命令已结束，未分享指标。');
    await verify();
    return result;
  } catch (error) {
    throw reviewError ?? error;
  } finally {
    signal.removeEventListener('abort', stop);
    promptLifetime.abort();
  }
}

/** 主动请求与按钮均走后端预检、逐次确认和指标分享，不传入终端实例或选区。 */
export function terminalServiceActions(prompts: PromptApi, id: string, privacy: boolean): PluginHost['actions'] {
  return {
    'terminal.execute': (request) => execute(prompts, request, id, privacy),
    'terminal.inspect': (request) => execute(prompts, request, id, privacy, true),
  };
}

/** 工具栏、标签、菜单用同一份会话归属。在菜单消失后仍随终端与连接代次失效。 */
export function useTerminalPluginHost(...slots: string[]) {
  const { registry } = useContext(PluginUiRuntime);
  const prompts = useContext(HostPrompts);
  const privacy = usePrivacyMode();
  const session = useSessionStore((s) => s.activeSessionId ? s.sessions[s.activeSessionId] : undefined);
  const enabled = slots.some((slot) => registry.find(slot).some((entry) =>
    uiSharesChoices(entry.contribution) ||
    entry.hostOperations?.some((op) => op.startsWith('terminal.')) ||
    entry.requestableOperations?.some((op) => op.startsWith('terminal.'))));
  const key = enabled && session?.status === 'connected' && !isDebugSession(session.id)
    ? systemPanelKey(session) : undefined;
  const id = session?.id;
  const target = key && session ? formatSessionAddress(session, privacy) : undefined;
  const [host, setHost] = useState<PluginHost>();

  useLayoutEffect(() => {
    if (!key || !id || !prompts) {
      setHost(undefined);
      return;
    }
    const lifetime = new AbortController();
    function current() {
      const active = useSessionStore.getState().getActiveSession();
      if (lifetime.signal.aborted || active?.status !== 'connected' || systemPanelKey(active) !== key) {
        throw new Error('终端连接已改变，请重新打开插件。');
      }
    }
    const selection = () => {
      current();
      const value = getTerminalSessionView()?.selection?.(id);
      if (!value) throw new Error('请先在当前终端中选中文字。');
      return value;
    };
    setHost({
      key, target, signal: lifetime.signal, scopeId: id,
      preview: (operation) => operation === 'terminal.selection' ? selection() : undefined,
      guard(operation) {
        if (operation !== 'terminal.selection') return current;
        // 用户核对期间，终端可能继续滚动、清空选区，甚至选中另一段文字。
        const text = selection();
        return () => {
          if (selection() !== text) throw new Error('终端选区已改变，请重新确认。');
        };
      },
      actions: {
        'terminal.selection': selection,
        async 'terminal.insert'(request) {
          checkVisibleCommand(request.input);
          const text = await prompts.ask({
            entry: request.entry, operation: 'terminal.insert', input: request.input, target,
          }, request.signal);
          if (text === undefined) throw cancelled();
          checkVisibleCommand(text);
          await request.verify();
          // 即使没有换行，向 vim、密码提示或已有半行输入的 PTY 发送按键也可能立即生效。
          // 留在可编辑区，由用户点复制，不经 sshSendInput，也不把编辑内容交回插件。
          await writeText(text);
          return '已复制命令';
        },
        ...terminalServiceActions(prompts, id, privacy),
      },
    });
    return () => lifetime.abort();
  }, [key, id, prompts, privacy, target]);

  return host && host.key === key && !host.signal?.aborted ? host : undefined;
}
