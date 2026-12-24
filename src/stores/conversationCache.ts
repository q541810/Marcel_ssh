import { isHistoryCheckpoint, MESSAGE_PAGE_SIZE } from '@/lib/messagePaging';
import type { AgentMessage } from '@/lib/types';
import { useAgentQueueStore } from './agentQueueStore';
import {
  conversationHistoryInFlight,
  conversationIsBusy,
  useConversationStore,
  type ConversationState,
} from './conversationStore';
import { useJobStore } from './jobStore';

const SWEEP_MS = 60_000;

/**
 * 只释放能从数据库重新读取的连续前缀。整段都来自数据库时，下次走原有的冷加载。
 * 混合历史保留至少一页和实时消息前的一条数据库记录。翻页需要它的游标，发任务时
 * mergeCompleteActiveWithCurrent 也依靠这条锚点拼回前缀，不能重复追加实时尾部。
 */
function reclaimablePrefix(rows: AgentMessage[]): number {
  // 中断的现场输出可能比库里的中断说明更完整，不能因收到了 messageSaved 就丢弃。
  const live = rows.findIndex((row) =>
    !row.dbId || (row.id !== row.dbId && row.toolResult?.wasAborted),
  );
  if (live < 0) return rows.length;
  return Math.max(0, Math.min(live - 1, rows.length - MESSAGE_PAGE_SIZE));
}

/** 两端共用。连续两次扫描都闲置且消息未变才回收，不在逐 token 更新时遍历历史。 */
export function initConversationCache(): () => void {
  // 消息数组在写入时会被替换。弱引用让切换、断线、删除后旧正文能立即释放。
  let idle = new WeakSet<AgentMessage[]>();
  const timer = setInterval(() => {
    const state = useConversationStore.getState();
    const pinned = new Set(Object.values(state.activeConversationBySession));
    if (state.activeConversationId) pinned.add(state.activeConversationId);
    // 作业结束到通知确认之间仍会用到原消息，包含手机回前台时的补扫。
    for (const job of Object.values(useJobStore.getState().jobs)) {
      if (job.ownerConversationId) pinned.add(job.ownerConversationId);
    }
    const queues = useAgentQueueStore.getState().items;
    const nextIdle = new WeakSet<AgentMessage[]>();
    let patch: Pick<ConversationState, 'messages' | 'hasEarlierMessages' | 'historyCoverage'> | undefined;
    for (const [id, rows] of Object.entries(state.messages)) {
      const conversation = state.conversations[id];
      // 子对话的步骤统计、交回与续派都依赖原消息。草稿、计划和绑定始终不动。
      if (
        !rows[0]?.dbId || !conversation || conversation.parentConversationId ||
        pinned.has(id) || queues[id]?.length || conversationHistoryInFlight(id) ||
        conversationIsBusy(id)
      ) continue;
      if (!idle.has(rows)) {
        nextIdle.add(rows);
        continue;
      }
      const count = reclaimablePrefix(rows);
      if (!count) continue;
      patch ??= {
        messages: { ...state.messages },
        hasEarlierMessages: { ...state.hasEarlierMessages },
        historyCoverage: { ...state.historyCoverage },
      };
      if (count === rows.length) {
        delete patch.messages[id];
        delete patch.hasEarlierMessages[id];
        delete patch.historyCoverage[id];
      } else {
        patch.messages[id] = rows.slice(count);
        patch.hasEarlierMessages[id] = true;
        // 只裁掉压缩卡之前的归档时，活跃段仍然完整。实时卡没有 dbId，
        // 此时再补读反而会把数据库里的同一张卡拼进来。
        if (state.historyCoverage[id] !== 'complete' || !patch.messages[id].some(isHistoryCheckpoint)) {
          patch.historyCoverage[id] = 'partial';
        }
      }
    }
    idle = nextIdle;
    if (patch) useConversationStore.setState(patch);
  }, SWEEP_MS);
  return () => clearInterval(timer);
}
