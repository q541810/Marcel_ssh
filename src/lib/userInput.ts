import type { AgentMode, UserInputMetadata, UserReplyRef, UserSkillRef, UserTextAttachment } from './types';
import { isAbsoluteLocalPath } from './fileLink';

const sectionPrefixes = {
  attachment: '===== 文件名: ',
  file: '===== 本机文件（仅路径）: ',
  directory: '===== 本机文件夹（仅路径）: ',
  skill: '===== 用户指定使用的 Skill: ',
  image: '[image] 图片 ',
  reply: '（这是对你刚才放的建议卡片「',
};
const markers = Object.values(sectionPrefixes);

/** 仅检查无元数据的历史消息能否当作纯正文分享。绝不按标记拆分正文或恢复附件。 */
export function hasUserInputSection(content: string): boolean {
  return markers.some((prefix) => content.startsWith(prefix) || content.includes('\n' + prefix));
}

/** 旧版会把这一段直接拼到输入框里，没有独立的附件元数据。 */
export function wrapTextAttachment(name: string, content: string): string {
  return `\n\n${sectionPrefixes.attachment}${name} =====\n${content}`;
}

/** 手动引用的 skill 在模型输入里的包裹形式（与文本附件同为「正文之后的段落」）。 */
export function wrapSkillRef(name: string, content: string): string {
  return `\n\n${sectionPrefixes.skill}${name} =====\n${content}`;
}

/** 回信给模型看的开头：交代这是对哪张建议卡片的回复（模型不一定还记得自己问了什么）。 */
export function wrapReplyNote(question: string, switchedTo?: AgentMode): string {
  const switched = switchedTo ? `；用户点选时已把运行模式切换为 ${MODE_NAMES[switchedTo]} 模式` : '';
  return `${sectionPrefixes.reply}${question}」的回复${switched}）
`;
}

const MODE_NAMES: Record<AgentMode, string> = { plan: 'Plan', agent: 'Agent', auto: 'Auto' };

/** 完整模型输入的唯一拼装入口；不 trim 文件内容，不从普通文本猜附件。 */
export function composeUserInput(input: UserInputMetadata): string {
  return (input.replyTo ? wrapReplyNote(input.replyTo.question, input.replyTo.switchedTo) : '')
    + input.text
    + input.textAttachments
      .map((file) => file.localKind
        ? `\n\n${sectionPrefixes[file.localKind]}${file.name} =====\n${file.content}`
        : wrapTextAttachment(file.name, file.content))
      .join('')
    // [image] 与请求层的占位符一致。每张图占一个编号，截图也不挤占下一张图的路径。
    + (input.imageOriginalPaths ?? [])
      .map((path, index) => `\n\n${sectionPrefixes.image}${index + 1}：${path ? `本机原始路径：${path}` : '无本机路径'}`)
      .join('')
    + (input.skills ?? [])
      .map((skill) => wrapSkillRef(skill.name, skill.content))
      .join('');
}

/** 改写只触及正文。附件、引用与「仅路径」约定始终沿用发送时的快照。 */
export function rewrittenUserInput(text: string, previous?: UserInputMetadata) {
  const userInput: UserInputMetadata = {
    ...previous,
    version: 1,
    text,
    textAttachments: previous?.textAttachments ?? [],
    pluginRewritten: true,
  };
  return { content: composeUserInput(userInput), userInput };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * 元数据只用于改变展示，不能隐藏或丢失 content 中任何一个字。
 * 缺失、未来版本、坏数据或重组不一致时不采用元数据，由调用方保留原文。
 */
export function validateUserInput(
  content: string,
  value: unknown,
  imageCount?: number,
): UserInputMetadata | undefined {
  if (!isRecord(value) || value.version !== 1 || typeof value.text !== 'string'
    || !Array.isArray(value.textAttachments)) return undefined;

  const ids = new Set<string>();
  const textAttachments: UserTextAttachment[] = [];
  for (const file of value.textAttachments) {
    if (!isRecord(file) || typeof file.id !== 'string' || file.id.length === 0
      || ids.has(file.id) || typeof file.name !== 'string' || file.name.length === 0
      || typeof file.content !== 'string'
      || (file.localKind !== undefined && file.localKind !== 'file' && file.localKind !== 'directory')
      || (file.size !== undefined && (typeof file.size !== 'number'
        || !Number.isSafeInteger(file.size) || file.size < 0))) return undefined;
    ids.add(file.id);
    textAttachments.push({
      id: file.id,
      name: file.name,
      content: file.content,
      ...(file.localKind ? { localKind: file.localKind } : {}),
      ...(file.size !== undefined ? { size: file.size } : {}),
    });
  }
  let imageOriginalPaths: (string | null)[] | undefined;
  if (value.imageOriginalPaths !== undefined) {
    if (!Array.isArray(value.imageOriginalPaths)
      || (imageCount !== undefined && value.imageOriginalPaths.length !== imageCount)) return undefined;
    imageOriginalPaths = [];
    for (const path of value.imageOriginalPaths) {
      if (path !== null && !isAbsoluteLocalPath(path)) return undefined;
      imageOriginalPaths.push(path);
    }
  }
  if (value.imagePathsOnlyThisTurn !== undefined &&
      (value.imagePathsOnlyThisTurn !== true || !imageOriginalPaths?.length || !imageOriginalPaths.every(Boolean))) {
    return undefined;
  }
  const skills: UserSkillRef[] = [];
  if (value.skills !== undefined) {
    if (!Array.isArray(value.skills)) return undefined;
    for (const skill of value.skills) {
      if (!isRecord(skill) || typeof skill.id !== 'string' || skill.id.length === 0
        || ids.has(skill.id) || typeof skill.skillId !== 'string'
        || typeof skill.name !== 'string' || skill.name.length === 0
        || typeof skill.content !== 'string') return undefined;
      ids.add(skill.id);
      skills.push({ id: skill.id, skillId: skill.skillId, name: skill.name, content: skill.content });
    }
  }
  let replyTo: UserReplyRef | undefined;
  if (value.replyTo !== undefined) {
    const r = value.replyTo;
    if (!isRecord(r) || typeof r.toolCallId !== 'string' || r.toolCallId.length === 0
      || typeof r.question !== 'string') return undefined;
    if (r.switchedTo !== undefined && !(r.switchedTo === 'plan' || r.switchedTo === 'agent'
      || r.switchedTo === 'auto')) return undefined;
    replyTo = {
      toolCallId: r.toolCallId,
      question: r.question,
      ...(r.switchedTo ? { switchedTo: r.switchedTo as AgentMode } : {}),
    };
  }
  const input: UserInputMetadata = {
    version: 1,
    text: value.text,
    textAttachments,
    ...(value.pluginRewritten === true ? { pluginRewritten: true } : {}),
    ...(imageOriginalPaths ? { imageOriginalPaths } : {}),
    ...(value.imagePathsOnlyThisTurn ? { imagePathsOnlyThisTurn: true } : {}),
    ...(skills.length > 0 ? { skills } : {}),
    ...(replyTo ? { replyTo } : {}),
  };
  return composeUserInput(input) === content ? input : undefined;
}
