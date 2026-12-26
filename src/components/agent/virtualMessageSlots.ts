import type { AgentMessage } from '@/lib/types';
import { isTurnStart } from '@/lib/agentTurnFold';
import { messageGroup, type MessageRow } from './agentMessageRows';

export interface MessageSlot { key: string; row?: MessageRow; rows?: MessageRow[] }

/** Virtua caches sizes by index. Folding must change a slot's height, never its index. */
export function virtualMessageSlots(
  messages: readonly AgentMessage[],
  rows: readonly MessageRow[],
  options?: { hideThinkingDisplay?: boolean },
): MessageSlot[] {
  const visible = new Map(rows.map((row) => [row.key, row]));
  // A disclosure's children must share normal flow. Independent absolute virtual
  // items use delayed ResizeObserver offsets and overlap during height animation.
  const owners = new Map<string, string>();
  const turnByMember = new Map<string, number>();
  for (let index = 0; index < rows.length; index++) {
    const row = rows[index];
    if (row.kind === 'turn') {
      for (const message of row.segment.foldMembers) turnByMember.set(message.id, index);
    }
    if (row.kind !== 'group') continue;
    for (let next = index + 1; next < rows.length; next++) {
      const child = rows[next];
      if (child.kind !== 'message' || !messageGroup(child.message, options)) break;
      owners.set(child.key, row.key);
    }
  }
  // 回合优先于工具组。按成员查归属，避免流式更新时每个回合都重扫所有行。
  // 补载或退出动画中若 id 重复，沿用按行顺序最后一个匹配回合覆盖的规则。
  if (turnByMember.size) {
    const turnByGroup = new Map<string, number>();
    for (const row of rows) {
      if (row.kind === 'message') {
        const index = turnByMember.get(row.message.id);
        if (index !== undefined) owners.set(row.key, rows[index].key);
      } else if (row.kind === 'group') {
        let latest = turnByGroup.get(row.key) ?? -1;
        for (const message of row.messages) latest = Math.max(latest, turnByMember.get(message.id) ?? -1);
        if (latest >= 0) {
          turnByGroup.set(row.key, latest);
          owners.set(row.key, rows[latest].key);
        }
      }
    }
  }
  const collections = new Map<string, MessageRow[]>();
  for (const row of rows) {
    let owner = owners.get(row.key) ?? row.key;
    while (owners.has(owner)) owner = owners.get(owner)!;
    const collection = collections.get(owner) ?? [];
    collection.push(row);
    collections.set(owner, collection);
  }
  const slots: MessageSlot[] = [];
  const add = (key: string) => slots.push({ key, row: owners.has(key) ? undefined : visible.get(key), rows: collections.get(key) });
  for (const message of messages) {
    // Reserve before the very first completion: a later tool/result cannot insert a slot.
    if (message.role === 'tool') add(`group:tools:${message.id}`);
    add(`message:${message.id}`);
    if (isTurnStart(message)) add(`turn:u:${message.id}`);
  }
  return slots;
}
