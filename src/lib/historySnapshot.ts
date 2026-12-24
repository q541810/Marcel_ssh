import type { AgentMessage, ToolCallInfo } from './types';
import { fullOutput } from './liveOutputSegments';

/** 会话原始事实的 IPC 形状；请求角色、压缩边界和工具协议由 Rust 投影。 */
export interface HistoryMessage {
  role: AgentMessage['role'];
  content: string;
  reasoningContent?: string;
  imagePaths?: string[];
  toolCalls?: HistoryToolCall[];
  toolCall?: HistoryToolCall;
  toolResult?: {
    toolName: string;
    result?: string;
    arguments?: Record<string, unknown>;
    toolCallId?: string;
  };
  compaction?: {
    status: 'running' | 'done';
    summary?: string;
  };
  isLoading?: boolean;
  dbId?: string;
}

interface HistoryToolCall {
  id: string;
  name: string;
  arguments?: Record<string, unknown>;
}

export type HistorySnapshotEntry =
  | {
      kind: 'stored';
      id: string;
      /** null 是显式清除：live 可能已经隐藏了落库时仍保留的中间思考。 */
      reasoningContent: string | null;
      /** 行已不存在时保留本次看见的事实，不把缺行误解成清空历史。 */
      fallback: HistoryMessage;
    }
  | { kind: 'transient'; message: HistoryMessage };

export interface HistorySnapshot {
  entries: HistorySnapshotEntry[];
}

/** 写文件、执行命令等常见参数只有标量。复制参数容器即可，长文本沿用原字符串。
 * 嵌套对象、非标准数值和旧记录的异常形状仍按原来的 IPC JSON 规则深拷贝。
 */
function snapshotArguments(args: Record<string, unknown> | undefined): Pick<HistoryToolCall, 'arguments'> {
  if (args === undefined) return {};
  if (args !== null && Object.getPrototypeOf(args) === Object.prototype &&
    Object.values(args).every((value) =>
      value === null || typeof value === 'string' || typeof value === 'boolean' ||
      (typeof value === 'number' && Number.isFinite(value) && !Object.is(value, -0)),
    )) {
    return { arguments: { ...args } };
  }
  return JSON.parse(JSON.stringify({ arguments: args }));
}

function snapshotToolCall(call: ToolCallInfo): HistoryToolCall {
  return {
    id: call.id,
    name: call.name,
    ...snapshotArguments(call.arguments),
  };
}

function snapshotMessage(message: AgentMessage): HistoryMessage {
  const result = message.toolResult && fullOutput(message.toolResult);
  return {
    role: message.role,
    content: message.content,
    // stored 在读库或取 fallback 后统一应用外层思考覆盖值，只有 transient 需要在消息内携带。
    ...(!message.dbId && message.reasoningContent !== undefined ? { reasoningContent: message.reasoningContent } : {}),
    ...(message.imagePaths !== undefined ? { imagePaths: message.imagePaths && [...message.imagePaths] } : {}),
    ...(message.toolCalls !== undefined ? { toolCalls: message.toolCalls.map(snapshotToolCall) } : {}),
    ...(message.toolCall !== undefined ? { toolCall: snapshotToolCall(message.toolCall) } : {}),
    ...(message.toolResult !== undefined ? {
      toolResult: {
        toolName: message.toolResult.toolName,
        // Rust 在 result 缺省时使用 content，重载的工具输出无需重复序列化。
        ...(result !== message.content ? { result } : {}),
        ...snapshotArguments(message.toolResult.arguments),
        ...(message.toolResult.toolCallId !== undefined ? { toolCallId: message.toolResult.toolCallId } : {}),
      },
    } : {}),
    ...(message.compaction !== undefined ? {
      compaction: {
        status: message.compaction.status,
        ...(message.compaction.summary !== undefined ? { summary: message.compaction.summary } : {}),
      },
    } : {}),
    ...(message.isLoading !== undefined ? { isLoading: message.isLoading } : {}),
    ...(message.dbId !== undefined ? { dbId: message.dbId } : {}),
  };
}

/**
 * 按当前顺序冻结消息事实，不过滤通知/骨架、不合成 tool_calls、不生成 checkpoint。
 *
 * 已加载行通过 dbId 引用，缺少 DB 身份的 live 消息保留原始必要字段。
 * 两种来源都保留必要原始字段，避免缺行时丢掉此前可见内容；这一步迁移的是
 * 上下文构建语义，不借迁移改变 live 与重载原本不同的历史形状。
 */
export function createHistorySnapshot(messages: readonly AgentMessage[]): HistorySnapshot {
  return {
    entries: messages.map((message) => {
      // 所有可变字段在取样时已复制，不为每条正文和工具输出再生成两份临时文本。
      const raw = snapshotMessage(message);
      return message.dbId
        ? { kind: 'stored', id: message.dbId, reasoningContent: message.reasoningContent ?? null, fallback: raw }
        : { kind: 'transient', message: raw };
    }),
  };
}
