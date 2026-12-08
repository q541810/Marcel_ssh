/**
 * subagentNav.ts —— 主对话 ⇄ 子对话之间的跳转入口（桌面手机共用）。
 *
 * 全部走统一的 `openConversation` + `messageJumpStore` 单一跳转通路：先把对话切过来，
 * 再提交一条跳转请求，由持有那条对话消息流的 `AgentTranscript` 在它显示出来后执行
 * （请求带过期时间，对话还没载入完也不会丢）。
 *
 * 绑定管理器连着终端 / 会话一大串依赖，消息卡片的渲染路径不该静态背上它，所以动态 import。
 */
import { requestSubagentThreadJump } from '@/stores/messageJumpStore';

async function openConversation(conversationId: string): Promise<void> {
  const m = await import('@/stores/sessionConversationBindingManager');
  await m.sessionConversationBindingManager.openConversation(conversationId);
}

/** 打开子对话（不跳转具体位置）。 */
export async function openSubConversation(subConversationId: string): Promise<void> {
  if (!subConversationId) return;
  await openConversation(subConversationId);
}

/** 「回到主对话」：打开父对话，并落到这个子 agent 的时间线卡上。 */
export async function backToParentThread(parentConversationId: string, subConversationId: string): Promise<void> {
  await openConversation(parentConversationId);
  requestSubagentThreadJump(parentConversationId, subConversationId);
}

/** 子对话标题去掉登记时加的「（子agent）」后缀，用在「子 Agent「…」」这类句子里。 */
export function subagentDisplayTitle(title: string): string {
  const t = title.replace(/（子agent）$/i, '').trim();
  return t || '子 Agent';
}
