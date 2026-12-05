export type MessageJumpKind = 'tool' | 'thread';

export interface MessageJumpRequest {
  readonly seq: number;
  readonly conversationId: string;
  readonly kind: MessageJumpKind;
  /** tool：要对准的那次调用 id；thread：子对话 id。 */
  readonly toolCallId: string;
  readonly requestedAt: number;
}

