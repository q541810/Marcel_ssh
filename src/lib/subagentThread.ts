/**
 * subagentThread.ts —— 子 agent 的完整时间线和每次续派的原位记录（纯函数，无副作用）。
 *
 * 背景：子 agent 做不下去时用 `hand_back` 把情况交回主 agent，主 agent 决定下一步，并用
 * `continue_id` 续派它接着干。交回在后端走的就是「执行完成」那条链路——主 agent 那次
 * `subagent` / `local_subagent` 调用照常返回，只是结果 metadata 带
 * `{ kind: 'subagentHandBack', subConversationId }`，正文给主模型标明未完成与续派编号。
 *
 * 分组口径只看结构：子对话 id（结果 metadata → 参数 `continue_id`），live 与重载后一致。
 * 首次派发处汇总「派活 → 交回 → 续派 → 完成」，子对话的「回到主对话」仍指向这里。
 * 续派可能隔着好几屏甚至跨回合。各次调用都保留在原位，只展示本次指令和结果。
 */
import type { AgentMessage } from './types';
import { isSubagentTool } from './toolCatalog';
import { isTurnStart } from './agentTurnFold';

/** 交回时结果 metadata 的 kind（后端 `tools/subagent.rs` 的 `SUBAGENT_HAND_BACK_KIND`）。 */
export const SUBAGENT_HAND_BACK_KIND = 'subagentHandBack';

/** 交回之后的状态：主 agent 这一轮还在跑是「等续派」，这一轮结束了还没续派是「未续派」。 */
export type HandBackState = 'waiting' | 'unanswered' | 'continued';
export type OutcomeState = 'running' | 'completed' | 'failed' | 'cancelled';

export type ThreadItem =
  | { kind: 'dispatch'; text: string }
  | { kind: 'handBack'; report: string; state: HandBackState }
  | { kind: 'followUp'; text: string }
  | { kind: 'outcome'; state: OutcomeState; result: string };

export interface SubagentCard {
  subConversationId: string;
  /** 卡片标题：首次派发的 description（缺省取 prompt 首行）。 */
  title: string;
  items: ThreadItem[];
  state: HandBackState | OutcomeState;
}

export interface SubagentThread extends SubagentCard {
  handBackCount: number;
  /** 并入这张卡的全部消息 id（含锚点自己），按时间序。 */
  memberIds: string[];
  /** 全部调用 id（跳转按调用 id 找行时用）。 */
  toolCallIds: string[];
}

export interface DerivedMessages {
  /** 只为渲染补充信息，消息 id、位置和条数保持不变。 */
  messages: AgentMessage[];
  threads: Map<string, SubagentThread>;
}

export interface DeriveOptions {
  /** 主对话的尾回合是否还在跑：决定「交回之后」是在等续派还是已经错过。 */
  tailActive: boolean;
}

function str(v: unknown): string {
  return typeof v === 'string' ? v : '';
}

function firstLine(text: string): string {
  const line = text.split('\n').find((l) => l.trim() !== '') ?? '';
  return line.trim();
}

/** 这条消息属于哪个子对话（结果 metadata 优先，其次续派参数 `continue_id`）。 */
export function subConversationIdOf(message: AgentMessage): string {
  if (message.role !== 'tool' || !message.toolResult) return '';
  if (!isSubagentTool(message.toolResult.toolName)) return '';
  const meta = message.toolResult.metadata;
  const fromMeta = str(meta?.subConversationId).trim();
  if (fromMeta) return fromMeta;
  return str(message.toolResult.arguments?.continue_id).trim();
}

/** 交回正文首行的状态与续派编号仅供主模型使用。旧会话的续派提示在末尾。 */
const HAND_BACK_HEADER = /^已交回（未完成），续派用 continue_id="[^"\n]+"\n\n/;
const LEGACY_CONTINUE_HINT = /\n\n如需追问，或让它接着做[^\n]*$/;

/**
 * 这次结果是子 agent 的交回（任务没做完）；不是则 null。
 * 只认出了结果的调用：`kind` 随结果一起到，还在执行中的调用不算。
 */
export function handBackOf(message: AgentMessage): { report: string } | null {
  if (message.isExecuting) return null;
  const tr = message.toolResult;
  const meta = tr?.metadata;
  if (!tr || !meta || meta.kind !== SUBAGENT_HAND_BACK_KIND) return null;
  const result = str(tr.result);
  const hint = HAND_BACK_HEADER.test(result) ? HAND_BACK_HEADER : LEGACY_CONTINUE_HINT;
  return { report: result.replace(hint, '').trim() };
}

function outcomeOf(message: AgentMessage): OutcomeState {
  if (message.isExecuting) return 'running';
  const status = str(message.toolResult?.metadata?.status);
  if (status === 'failed' || status === 'cancelled' || status === 'completed') return status;
  const tr = message.toolResult;
  if (!tr) return 'completed';
  if (tr.wasAborted) return 'cancelled';
  return tr.success && !tr.blocked ? 'completed' : 'failed';
}

function lastTurnStartIndex(messages: readonly AgentMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (isTurnStart(messages[i])) return i;
  }
  return -1;
}

/**
 * 子对话的最后一轮是不是以交回收尾、还在等主 agent 续派。
 *
 * 看最后一轮的锚点（回合首条 user 消息）上记的收尾状态：交回那一轮收尾时后端写的是
 * `awaiting_parent`；主 agent 续派会开一个新回合，锚点换成新的，这里自然就不再成立。
 */
export function isAwaitingParent(messages: readonly AgentMessage[]): boolean {
  const anchor = lastTurnStartIndex(messages);
  return anchor >= 0 && messages[anchor].turnState === 'awaiting_parent';
}

/**
 * 生成同一个子对话的时间线和各次续派的独立记录。
 *
 * 只有「值得画时间线」的组才改写：这个子对话交回过，或被续派过。单次派发（绝大多数）
 * 原样返回同一个对象，既有的工具卡和它的 memo 完全不受影响。
 */
export function deriveSubagentMessages(
  source: readonly AgentMessage[],
  { tailActive }: DeriveOptions,
): DerivedMessages {
  const messages = source as AgentMessage[];
  const threads = new Map<string, SubagentThread>();

  const bySub = new Map<string, number[]>();
  messages.forEach((m, i) => {
    const sub = subConversationIdOf(m);
    if (!sub) return;
    const list = bySub.get(sub);
    if (list) list.push(i);
    else bySub.set(sub, [i]);
  });

  const tailFloor = lastTurnStartIndex(messages);
  let out: AgentMessage[] | undefined;

  for (const [subConversationId, indices] of bySub) {
    const members = indices.map((i) => messages[i]);
    const first = members[0];
    const firstArgs = first.toolResult?.arguments;
    // 分页加载时，首次派发可能还在更早的历史页里。
    const startsWithContinuation = !!str(firstArgs?.continue_id).trim();
    if (members.length === 1 && !startsWithContinuation && !handBackOf(first)) continue;
    // 只有参数、没有任何一次派发确认过目标时（例如 continue_id 填错），沿用普通工具卡。
    if (startsWithContinuation && !members.some((m) => str(m.toolResult?.metadata?.subConversationId).trim())) continue;

    out ??= messages.slice();
    const title = str(firstArgs?.description).trim() || firstLine(str(firstArgs?.prompt)) || '子 Agent';
    const items: ThreadItem[] = [];
    let handBackCount = 0;
    let state: SubagentCard['state'] = 'running';

    for (const [k, m] of members.entries()) {
      const args = m.toolResult?.arguments;
      const prompt = str(args?.prompt).trim();
      const request: ThreadItem = k === 0 && !startsWithContinuation
        ? { kind: 'dispatch', text: str(args?.description).trim() || firstLine(prompt) || prompt }
        : { kind: 'followUp', text: prompt };
      const handBack = handBackOf(m);
      let response: ThreadItem;
      if (handBack) {
        handBackCount += 1;
        const hasNext = k < members.length - 1;
        // 最后一次交回之后还没有续派：主 agent 这一轮还在跑就是「等续派」，否则是错过了
        const inTail = indices[k] > tailFloor;
        const status = hasNext ? 'continued' : tailActive && inTail ? 'waiting' : 'unanswered';
        response = { kind: 'handBack', ...handBack, state: status };
      } else {
        response = { kind: 'outcome', state: outcomeOf(m), result: m.isExecuting ? '' : str(m.toolResult?.result) };
      }
      items.push(request, response);
      state = response.state;
      if (request.kind === 'followUp') {
        // 复用时间线里的这两项。后续调用开始时，旧行不能跟着重新转圈或换成新结果。
        out[indices[k]] = {
          ...m,
          subagentContinuation: { subConversationId, title, items: [request, response], state },
        };
      }
    }

    if (startsWithContinuation) continue;
    const thread: SubagentThread = {
      subConversationId,
      title,
      items,
      handBackCount,
      state,
      memberIds: members.map((m) => m.id),
      toolCallIds: members.flatMap((m) => (m.toolResult?.toolCallId ? [m.toolResult.toolCallId] : [])),
    };
    // 锚点只在「执行中的成员与锚点属于同一回合」时才算执行中。新回合里的续派
    // 有自己的「续派agent」行，不需要把上一回合的锚点顶成执行中——回合折叠看到
    // 任何 `isExecuting` 就不收，那会把已折叠的旧回合整段展开。
    const anchorInTail = indices[0] > tailFloor;
    const executingInAnchorTurn = members.some(
      (m, k) => m.isExecuting && (indices[k] > tailFloor) === anchorInTail,
    );
    threads.set(first.id, thread);
    out[indices[0]] = {
      ...first,
      isExecuting: executingInAnchorTurn || undefined,
      subagentThread: thread,
    };
  }

  return { messages: out ?? messages, threads };
}

/** 回合折叠 / 工具分组里这张卡的名字：「子 Agent · 标题（交回过 N 次）」；没有交回过时返回 null。 */
export function threadSummaryLabel(thread: SubagentThread | undefined): string | null {
  if (!thread || thread.handBackCount === 0) return null;
  return `子 Agent · ${thread.title}（交回过 ${thread.handBackCount} 次）`;
}

/** 状态徽标文案。 */
export function threadStateLabel(state: SubagentThread['state']): string {
  switch (state) {
    case 'running': return '继续中';
    case 'waiting': return '等待主 Agent 续派';
    case 'unanswered': return '交回后未续派';
    case 'continued': return '已交回';
    case 'completed': return '已完成';
    case 'failed': return '失败';
    case 'cancelled': return '已取消';
  }
}

// ── 跳转解析：请求里只有调用 id / 子对话 id，消息在执行时才解析 ──

/** 找到某次工具调用对应的行（tool 消息）；没有这样一行时返回 null。 */
export function resolveToolCallMessageId(
  messages: readonly AgentMessage[],
  toolCallId: string,
): string | null {
  if (!toolCallId) return null;
  return messages.find((m) => m.role === 'tool' && m.toolResult?.toolCallId === toolCallId)?.id ?? null;
}

/** 找到某个子对话的时间线卡 / 首张工具卡（原始消息里最早的那条）。 */
export function resolveSubagentThreadMessageId(
  messages: readonly AgentMessage[],
  subConversationId: string,
): string | null {
  if (!subConversationId) return null;
  const hit = messages.find((m) => subConversationIdOf(m) === subConversationId);
  return hit?.id ?? null;
}
