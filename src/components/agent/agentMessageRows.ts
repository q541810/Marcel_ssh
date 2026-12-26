import type { AgentMessage } from '@/lib/types';
import { segmentTurns, type TurnSegment } from '@/lib/agentTurnFold';
import { isDeliveredToolResult } from '@/lib/toolCallSummary';

export type ToolGroupKind = 'tools';
export type MessageRow =
  | { key: string; kind: 'message'; message: AgentMessage; grouped?: boolean }
  | { key: string; kind: 'turn'; segment: TurnSegment; open: boolean }
  | { key: string; kind: 'group'; group: ToolGroupKind; messages: AgentMessage[]; open: boolean };

/** 这条消息界面上要显示的推理正文（live 侧协议字段被清空后只剩展示副本）。 */
export function reasoningText(message: AgentMessage): string | undefined {
  return message.reasoningDisplay ?? message.reasoningContent;
}

/**
 * 这条消息在界面上**只剩一张推理卡**（没有正文、没有工具卡、没有子 agent 时间线）。
 *
 * 它是「过程」而不是内容：必须能并进工具组 —— 否则模型在两次工具调用之间想了一段，
 * 就会把连续的工具卡从中间劈成两组，折叠控制条也跟着一分为二。
 */
export function isReasoningOnlyRow(message: AgentMessage, hideThinkingDisplay?: boolean): boolean {
  return message.role === 'assistant'
    && !message.isLoading
    // 正在流的思考不能被收进组里：它是「此刻在发生什么」，收起来等于把当前活动藏掉。
    // （等它结束、下一张工具卡登场时再并进组，那时它已经是过程的一部分。）
    && !message.isThinking
    && !message.content
    && !message.toolCall
    && !message.subagentThread
    && !message.subagentContinuation
    && !!reasoningText(message)
    && !hideThinkingDisplay;
}

export function messageGroup(
  message: AgentMessage,
  options?: { hideThinkingDisplay?: boolean },
): ToolGroupKind | null {
  if (isReasoningOnlyRow(message, options?.hideThinkingDisplay)) return 'tools';
  // 续派完成后仍能在原位点开，不能一停转就被相邻工具的摘要收走。
  if (message.subagentContinuation) return null;
  if (message.role !== 'tool' || !message.toolResult) return null;
  const result = message.toolResult;
  if (typeof result.toolName !== 'string' || !result.toolName.trim()) return null;
  if (!message.isExecuting && isDeliveredToolResult(message)) return null;
  return 'tools';
}

interface Options {
  foldTurns: boolean;
  tailActive: boolean;
  expandedTurns: Record<string, boolean>;
  expandedGroups: ReadonlySet<string>;
  matchedIds: ReadonlySet<string>;
  hideThinkingDisplay?: boolean;
}

/** Keep logical rows flat; the renderer places disclosure members in shared flow slots. */
export function buildMessageRows(messages: AgentMessage[], options: Options) {
  const rows: MessageRow[] = [];
  const forcedTurns: string[] = [];
  const forcedGroups: string[] = [];
  const add = (message: AgentMessage, grouped = false) =>
    rows.push({ key: `message:${message.id}`, kind: 'message', message, grouped });
  const group = (source: readonly AgentMessage[]) => {
    // toolCalls only preserves the LLM transcript; it does not render a card.
    // Neither may split tools that are adjacent on screen.
    const visible = source.filter((m) => m.role !== 'assistant'
      || m.isLoading || m.content || m.toolCall
      || (!!reasoningText(m) && !options.hideThinkingDisplay));
    for (let i = 0; i < visible.length;) {
      const kind = messageGroup(visible[i], options);
      let end = i + 1;
      if (kind) while (end < visible.length && messageGroup(visible[end], options) === kind) end++;
      const run = visible.slice(i, end);
      const members = run.filter((m) => !m.isExecuting);
      // 成组门槛**只看真工具卡**（与历史规则一致：连续工具卡 ≥ 2 才收成一行）。
      // 推理行不能帮忙凑数 —— 「一次思考 + 一次工具调用」折成一行只会得到一句
      // 「执行 bash」，既没省地方又把唯一那张工具卡和推理卡一起藏掉。
      const toolRows = run.filter((m) => m.role === 'tool').length;
      if (kind && members.length > 0 && toolRows >= 2) {
        // Anchor to dispatch order, not completion order: parallel results may arrive out of order.
        // 锚点必须是工具消息 —— 虚拟槽位只按工具消息预留 `group:tools:` 这一格。
        const anchor = run.find((m) => m.role === 'tool') ?? run[0];
        const key = `group:${kind}:${anchor.id}`;
        const forced = members.some((m) => options.matchedIds.has(m.id));
        if (forced) forcedGroups.push(key);
        const open = options.expandedGroups.has(key) || forced;
        rows.push({ key, kind: 'group', group: kind, messages: members, open });
        for (const member of run) {
          if (member.isExecuting) add(member);
          else if (open) add(member, true);
        }
        i = end;
      } else {
        run.forEach((m) => add(m));
        i = end;
      }
    }
  };

  const unfolded: AgentMessage[] = [];
  const flushUnfolded = () => {
    group(unfolded);
    unfolded.length = 0;
  };
  if (!options.foldTurns) group(messages);
  else for (const segment of segmentTurns(messages, { tailActive: options.tailActive })) {
    if (!segment.foldable || segment.messages.some((m) => m.isExecuting)) {
      unfolded.push(...segment.messages);
      continue;
    }
    flushUnfolded();
    const forced = segment.foldMembers.some((m) => options.matchedIds.has(m.id));
    if (forced) forcedTurns.push(segment.key);
    const open = !!options.expandedTurns[segment.key] || forced;
    add(segment.messages[0]);
    rows.push({ key: `turn:${segment.key}`, kind: 'turn', segment, open });
    group(open ? segment.foldMembers : segment.deliverableMembers);
    if (segment.answerIndex !== null) {
      // Preserve trailing notices/tools too; folding must never remove actual messages.
      group(segment.messages.slice(segment.answerIndex));
    }
  }
  flushUnfolded();
  return { rows, forcedTurns, forcedGroups };
}

/** Only a pure prepend may use the virtualizer's reverse-loading size cache. */
export function isRowPrepend(previous: readonly { key: string }[], next: readonly { key: string }[]) {
  const added = next.length - previous.length;
  return previous.length > 0 && added > 0
    && previous.every((row, index) => row.key === next[index + added].key);
}
