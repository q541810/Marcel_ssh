import { create } from "zustand";
import type {
  AgentConversation,
  UserInputMetadata,
  UserSkillRef,
  UserTextAttachment,
} from "@/lib/types";
import { getErrorMessage } from "@/lib/errors";
import {
  MAX_ATTACHMENTS,
  MAX_ATTACHMENT_READ_BYTES,
  MAX_TEXT_FILE_BYTES,
  attachmentTooLargeMessage,
  blobToText,
  classifyAttachment,
  decodeTextBytes,
  prepareAttachment,
  readLocalAttachment,
  resolveAttachmentName,
} from "@/lib/attachmentAttach";
import {
  MAX_ATTACH_IMAGES,
  compressImageFile,
  deletePersistedImagePaths,
  imagePreviewUrl,
  revokePendingImages,
  type ImagePayload,
} from "@/lib/imageAttach";
import { agentDeleteMessageImage, agentReadMessageImage, type ClipboardPath } from "@/lib/tauri";

export interface AttachmentItem {
  id: string;
  name: string;
  kind: "image" | "text";
  localKind?: UserTextAttachment["localKind"];
  status: "loading" | "ready" | "error";
  size?: number;
  error?: string;
  content?: string;
  previewUrl?: string;
  blob?: Blob;
  dataUrl?: string;
  persistedPath?: string;
}

export interface AgentDraft {
  text: string;
  attachments: AttachmentItem[];
  /** 手动引用的 skill 标签；不占附件名额，数量不设上限。 */
  skills: UserSkillRef[];
  notice: string | null;
}

/** 空桶必须引用稳定，否则 Zustand 的快照会不断变化。 */
export const EMPTY_DRAFT: AgentDraft = Object.freeze({
  text: "",
  attachments: Object.freeze([]) as unknown as AttachmentItem[],
  skills: Object.freeze([]) as unknown as UserSkillRef[],
  notice: null,
});

export function draftKeyFor(
  conversationId: string | null,
  sessionId: string | null,
): string {
  if (conversationId) return `conv:${conversationId}`;
  if (sessionId) return `session:${sessionId}`;
  return "unbound";
}

/** 双端输入区和异步反馈共用归属判断；同步空窗不能写进其他标签的草稿。 */
export function draftConversationIdFor({
  activeConversationId,
  conversations,
  activeConversationBySession,
  activeSessionId,
  activeConfigId,
}: {
  activeConversationId: string | null;
  conversations: Record<string, AgentConversation>;
  activeConversationBySession: Record<string, string>;
  activeSessionId: string | null;
  activeConfigId?: string;
}): string | null {
  if (!activeConversationId || !activeSessionId) return activeConversationId;
  // 同一台机器也可开多个标签；子对话沿用所属主对话的绑定。
  const rootConversationId = (id: string) => conversations[id]?.parentConversationId ?? id;
  const boundId = activeConversationBySession[activeSessionId];
  const activeRootId = rootConversationId(activeConversationId);
  const bindingMatches = boundId
    ? rootConversationId(boundId) === activeRootId
    : !Object.entries(activeConversationBySession).some(
      ([sessionId, id]) => sessionId !== activeSessionId && rootConversationId(id) === activeRootId,
    );
  return conversations[activeConversationId]?.connectionId === activeConfigId && bindingMatches
    ? activeConversationId
    : null;
}

export interface DraftSendSnapshot extends DetachedDraft {
  id: string;
  draftKey: string;
  items: AttachmentItem[];
}

export interface DraftSendOutcome {
  status: "committed" | "rejected";
  /** 首次发送建立会话后，可显式把恢复目标绑定到该会话。 */
  draftKey?: string;
  /** 未提交时随有效快照一起恢复的反馈；已删除的快照不能留下提示。 */
  notice?: string;
}

/**
 * 从草稿里**脱离**出来的纯数据（发送队列条目持有它）。
 *
 * 与 `DraftSendSnapshot` 的区别：快照与一次在途发送同寿命（占 `sending` 计数、资源归快照所有），
 * 而排队可能等好几分钟——不能让输入区一直显示「正在发送」。脱离时回收预览 URL，
 * 保留原图数据和已落盘的图路径。路径在出队发送成功后
 * 才由 `startTask` 的 replaceImagePaths 回收，出队前删条目由队列自己回收。
 */
export interface DetachedDraft {
  text: string;
  images: (ImagePayload & { id: string; name: string; size?: number; persistedPath?: string })[];
  textAttachments: UserTextAttachment[];
  skills: UserSkillRef[];
  userInput: UserInputMetadata;
}

/** 直发和出队共用，图片内容与要替换的旧路径分别交给 startTask。 */
export function draftImageArgs(draft: DetachedDraft): [Array<Blob | string>, string[]] {
  return [
    draft.images.map((item) => item.blob ?? item.dataUrl),
    draft.images.flatMap((item) => item.persistedPath ? [item.persistedPath] : []),
  ];
}

export interface RestoreDraftMessage {
  text: string;
  textAttachments?: UserTextAttachment[];
  skills?: UserSkillRef[];
  imagePaths?: string[];
}

type AttachmentSource =
  | { kind: "file"; file: File }
  | { kind: "path"; path: string }
  | { kind: "saved-image"; path: string; name: string };

interface AttachmentResource {
  id: string;
  draftKey: string;
  owner: "draft" | string;
  generation: number;
  source?: AttachmentSource;
  previewUrl?: string;
  persistedPath?: string;
}

interface AgentDraftState {
  drafts: Record<string, AgentDraft>;
  /** 与发送快照同寿命；切 UI 不会结束正在发送的快照。 */
  sending: Record<string, number>;
  getDraft: (key: string) => AgentDraft;
  setText: (key: string, text: string | ((previous: string) => string)) => void;
  setNotice: (key: string, notice: string | null) => void;
  /** 加一个 skill 标签；同一 skill 已在草稿里则忽略。 */
  addSkill: (key: string, skill: Omit<UserSkillRef, "id">) => void;
  removeSkill: (key: string, id: string) => void;
  importFiles: (key: string, files: File[]) => Promise<void>;
  importReferences: (key: string, entries: ClipboardPath[]) => Promise<void>;
  importPaths: (key: string, paths: string[]) => Promise<void>;
  remove: (key: string, id: string) => void;
  retry: (key: string, id: string) => Promise<void>;
  clear: (key: string) => void;
  discard: (key: string) => void;
  migrateDraft: (fromKey: string, toKey: string) => void;
  takeSendSnapshot: (
    key: string,
    visionEnabled?: boolean,
  ) => DraftSendSnapshot | null;
  finishSend: (snapshot: DraftSendSnapshot, outcome: DraftSendOutcome) => void;
  restoreMessage: (key: string, message: RestoreDraftMessage) => Promise<void>;
  /** 把当前草稿整份取走交给发送队列；校验口径与 `takeSendSnapshot` 完全相同。 */
  takeDetachedDraft: (key: string, visionEnabled?: boolean) => DetachedDraft | null;
  /** 把队列条目放回草稿（编辑排队消息）；与撤回恢复同样合并进已有草稿而不覆盖。 */
  restoreDetached: (key: string, detached: DetachedDraft) => void;
}

// File、读取代次和 URL 所有权属于运行时 manager，不落配置或聊天数据库。
const resources = new Map<string, AttachmentResource>();
const snapshots = new Map<string, DraftSendSnapshot>();
/** 选择器或撤回尚未返回时没有附件资源，但仍须随草稿迁移、清空和删除。 */
const pendingImports = new Map<string, string>();

/** 登记等待外部结果的草稿导入；选择文件和撤回共用，须在 finally 中释放。 */
export function beginDraftImport(key: string): string {
  const id = crypto.randomUUID();
  pendingImports.set(id, key);
  return id;
}

/** 返回当前归属；首次建会话会迁移，主动清空/删除后返回 null。 */
export function draftImportTarget(id: string): string | null {
  return pendingImports.get(id) ?? null;
}

export function endDraftImport(id: string): void {
  pendingImports.delete(id);
}

function updateDraft(
  key: string,
  update: (draft: AgentDraft) => AgentDraft,
): void {
  useAgentDraftStore.setState((state) => ({
    drafts: {
      ...state.drafts,
      [key]: update(state.drafts[key] ?? EMPTY_DRAFT),
    },
  }));
}

function releaseResource(resource: AttachmentResource): void {
  resource.generation++;
  resource.source = undefined;
  resources.delete(resource.id);
  if (resource.previewUrl) {
    revokePendingImages([{ previewUrl: resource.previewUrl }]);
    resource.previewUrl = undefined;
  }
  if (resource.persistedPath) {
    void deletePersistedImagePaths(
      [resource.persistedPath],
      agentDeleteMessageImage,
    );
    resource.persistedPath = undefined;
  }
}

function isCurrent(resource: AttachmentResource, generation: number): boolean {
  return (
    resources.get(resource.id) === resource &&
    resource.owner === "draft" &&
    resource.generation === generation &&
    useAgentDraftStore
      .getState()
      .getDraft(resource.draftKey)
      .attachments.some(
        (item) => item.id === resource.id && item.status === "loading",
      )
  );
}

function patchCurrent(
  resource: AttachmentResource,
  generation: number,
  patch: Partial<AttachmentItem>,
): boolean {
  if (!isCurrent(resource, generation)) return false;
  updateDraft(resource.draftKey, (draft) => ({
    ...draft,
    attachments: draft.attachments.map((item) =>
      item.id === resource.id ? { ...item, ...patch } : item,
    ),
  }));
  return true;
}

function checkImageCapacity(resource: AttachmentResource): void {
  const count = useAgentDraftStore
    .getState()
    .getDraft(resource.draftKey)
    .attachments.filter(
      (item) =>
        item.id !== resource.id &&
        item.kind === "image" &&
        item.status !== "error",
    ).length;
  if (count >= MAX_ATTACH_IMAGES)
    throw new Error(
      `最多添加 ${MAX_ATTACH_IMAGES} 张图片，请移除多余图片后重试`,
    );
}

/** 每次异步落点检查资源身份和代次；清理/重试不会被迟到结果复活。 */
async function readResource(resource: AttachmentResource): Promise<void> {
  const generation = ++resource.generation;
  const source = resource.source;
  if (!source) return;
  try {
    if (source.kind === "saved-image") {
      checkImageCapacity(resource);
      const dataUrl = await agentReadMessageImage(source.path);
      if (!isCurrent(resource, generation)) return;
      if (
        patchCurrent(resource, generation, {
          status: "ready",
          dataUrl,
          previewUrl: dataUrl,
          error: undefined,
        })
      )
        resource.source = undefined;
      return;
    }

    const name =
      source.kind === "file"
        ? source.file.name
        : await resolveAttachmentName(source.path);
    if (!isCurrent(resource, generation)) return;
    let kind = classifyAttachment(
      name,
      source.kind === "file" ? source.file.type : undefined,
    );
    patchCurrent(resource, generation, {
      name,
      kind: kind === "image" ? "image" : "text",
    });
    if (kind === "unsupported")
      throw new Error("不支持此文件类型，请选择图片或文本文件");
    if (kind === "image") checkImageCapacity(resource);

    let attachment;
    let displayName = name;
    if (source.kind === "file") {
      attachment = prepareAttachment(kind, source.file);
    } else {
      const result = await readLocalAttachment(source.path);
      if (!isCurrent(resource, generation)) return;
      displayName = result.name || name;
      if (result.size > MAX_ATTACHMENT_READ_BYTES) {
        throw new Error(
          attachmentTooLargeMessage(displayName, MAX_ATTACHMENT_READ_BYTES),
        );
      }
      // 名称解析和实际读取可能由不同的 SAF 查询返回；以成功读取的名称为准。
      kind = classifyAttachment(displayName);
      patchCurrent(resource, generation, {
        name: displayName,
        kind: kind === "image" ? "image" : "text",
      });
      if (kind === "unsupported")
        throw new Error("不支持此文件类型，请选择图片或文本文件");
      if (kind === "image") checkImageCapacity(resource);
      if (kind === "text" && result.size > MAX_TEXT_FILE_BYTES) {
        patchCurrent(resource, generation, { size: result.size });
        throw new Error(attachmentTooLargeMessage(displayName, MAX_TEXT_FILE_BYTES));
      }
      attachment = prepareAttachment(kind, result.base64);
    }
    const { size } = attachment;
    if (size > MAX_ATTACHMENT_READ_BYTES)
      throw new Error(attachmentTooLargeMessage(displayName, MAX_ATTACHMENT_READ_BYTES));
    patchCurrent(resource, generation, { size });
    if (attachment.kind === "image") {
      const image = await compressImageFile(attachment.image);
      if (!isCurrent(resource, generation)) {
        revokePendingImages([image]);
        return;
      }
      resource.previewUrl = image.previewUrl;
      if (
        patchCurrent(resource, generation, {
          ...image,
          status: "ready",
          error: undefined,
        })
      )
        resource.source = undefined;
    } else {
      if (size > MAX_TEXT_FILE_BYTES)
        throw new Error(attachmentTooLargeMessage(displayName, MAX_TEXT_FILE_BYTES));
      const { text } = attachment;
      const content = text instanceof Uint8Array ? decodeTextBytes(text) : await blobToText(text);
      if (
        patchCurrent(resource, generation, {
          content,
          status: "ready",
          error: undefined,
        })
      )
        resource.source = undefined;
    }
  } catch (error) {
    patchCurrent(resource, generation, {
      status: "error",
      error: getErrorMessage(error),
    });
  }
}

function sourceName(source: AttachmentSource): string {
  if (source.kind === "saved-image") return source.name;
  return source.kind === "file"
    ? source.file.name
    : source.path.split(/[/\\]/).pop() || "所选文件";
}

function readyText(key: string, file: Omit<UserTextAttachment, "id">): AttachmentItem {
  const id = crypto.randomUUID();
  resources.set(id, { id, draftKey: key, owner: "draft", generation: 0 });
  return { ...file, id, kind: "text", status: "ready" };
}

/** 同步创建占位再开始任何读取。后续批次能立即看到本批次占用的容量。 */
async function importSources(
  key: string,
  sources: (AttachmentSource | ({ kind: "reference" } & ClipboardPath))[],
  restoring = false,
): Promise<void> {
  if (sources.length === 0) return;
  const draft = useAgentDraftStore.getState().getDraft(key);
  // 恢复已存在的消息不能因为新草稿占了容量就丢掉原附件；超限由发送门控说明。
  const room = restoring
    ? sources.length
    : Math.max(0, MAX_ATTACHMENTS - draft.attachments.length);
  const accepted = sources.slice(0, room);
  let imageCount = draft.attachments.filter(
    (item) => item.kind === "image" && item.status !== "error",
  ).length;
  const items: AttachmentItem[] = [];
  const pending: AttachmentResource[] = [];
  for (const source of accepted) {
    // 与撤回的文本快照一样，引用已就绪，不根据扩展名读取或压缩原文件。
    if (source.kind === "reference") {
      items.push(readyText(key, {
        name: source.name,
        localKind: source.isDirectory ? "directory" : "file",
        content: source.path,
      }));
      continue;
    }
    const id = crypto.randomUUID();
    const name = sourceName(source);
    const kind =
      source.kind === "saved-image"
        ? "image"
        : classifyAttachment(
            name,
            source.kind === "file" ? source.file.type : undefined,
          );
    const full = kind === "image" && imageCount >= MAX_ATTACH_IMAGES;
    const error = full
      ? `最多添加 ${MAX_ATTACH_IMAGES} 张图片，请移除多余图片后重试`
      : undefined;
    const resource: AttachmentResource = {
      id,
      draftKey: key,
      owner: "draft",
      generation: 0,
      source,
      persistedPath: source.kind === "saved-image" ? source.path : undefined,
    };
    resources.set(id, resource);
    items.push({
      id,
      name,
      kind: kind === "image" ? "image" : "text",
      status: error ? "error" : "loading",
      error,
      size: source.kind === "file" ? source.file.size : undefined,
      persistedPath: resource.persistedPath,
    });
    if (!error) {
      pending.push(resource);
      if (kind === "image") imageCount++;
    }
  }
  updateDraft(key, (current) => ({
    ...current,
    attachments: [...current.attachments, ...items],
    notice:
      sources.length > room
        ? `最多添加 ${MAX_ATTACHMENTS} 个附件，已忽略 ${sources.length - room} 个`
        : null,
  }));
  // 等待读取时只保留资源表，避免整个批次的原始 File 跟着最后一项等。
  return readPending(pending);
}

async function readPending(pending: AttachmentResource[]): Promise<void> {
  // 顺序读取限制解码的瞬时内存；占位顺序不受其它批次完成先后影响。
  for (const resource of pending) {
    if (resources.get(resource.id) === resource && resource.owner === "draft")
      await readResource(resource);
  }
}

export function draftSendBlockedReason(
  draft: AgentDraft,
  visionEnabled: boolean,
): string | null {
  if (draft.attachments.some((item) => item.status === "loading"))
    return "附件正在读取，请稍候或移除读取中的附件";
  if (draft.attachments.some((item) => item.status === "error"))
    return "有附件读取失败，请重试或移除后发送";
  if (draft.attachments.length > MAX_ATTACHMENTS)
    return `最多发送 ${MAX_ATTACHMENTS} 个附件，请移除多余附件`;
  const images = draft.attachments.filter((item) => item.kind === "image");
  if (images.length > MAX_ATTACH_IMAGES)
    return `最多发送 ${MAX_ATTACH_IMAGES} 张图片，请移除多余图片`;
  if (images.length > 0 && !visionEnabled)
    return "当前模型不支持图片，请切换支持图片的模型或移除图片";
  if (
    draft.attachments.some((item) =>
      item.kind === "image" ? !item.blob && !item.dataUrl : item.content === undefined,
    )
  ) {
    return "附件内容尚未就绪，请重新添加";
  }
  return null;
}

/** 合并两份 skill 标签，按来源 skill 去重（前者优先）。 */
function mergeSkills(previous: UserSkillRef[], later: UserSkillRef[]): UserSkillRef[] {
  const seen = new Set(previous.map((skill) => skill.skillId));
  return [...previous, ...later.filter((skill) => !seen.has(skill.skillId))];
}

function mergeText(previous: string, later: string): string {
  if (!previous || previous === later) return later;
  if (!later) return previous;
  return `${previous}\n\n${later}`;
}

/** 撤回和编辑排队消息都只恢复显式快照，保留当前草稿。 */
function restoreContent(key: string, message: RestoreDraftMessage, images: AttachmentItem[] = []) {
  const texts = (message.textAttachments ?? []).map((file) => readyText(key, file));
  const skills = (message.skills ?? []).map((skill) => ({ ...skill, id: crypto.randomUUID() }));
  updateDraft(key, (draft) => ({
    text: mergeText(message.text, draft.text),
    attachments: [...images, ...texts, ...draft.attachments],
    skills: mergeSkills(skills, draft.skills),
    notice: null,
  }));
}

export const useAgentDraftStore = create<AgentDraftState>((set, get) => ({
  drafts: {},
  sending: {},
  getDraft: (key) => get().drafts[key] ?? EMPTY_DRAFT,
  setText: (key, text) => {
    const draft = get().getDraft(key);
    const next = typeof text === "function" ? text(draft.text) : text;
    if (next === draft.text) return;
    updateDraft(key, (current) => ({ ...current, text: next }));
  },
  setNotice: (key, notice) =>
    updateDraft(key, (draft) => ({ ...draft, notice })),
  addSkill: (key, skill) => {
    if (get().getDraft(key).skills.some((entry) => entry.skillId === skill.skillId))
      return;
    updateDraft(key, (draft) => ({
      ...draft,
      skills: [...draft.skills, { ...skill, id: crypto.randomUUID() }],
    }));
  },
  removeSkill: (key, id) =>
    updateDraft(key, (draft) => ({
      ...draft,
      skills: draft.skills.filter((skill) => skill.id !== id),
    })),
  importFiles: (key, files) =>
    importSources(
      key,
      files.map((file) => ({ kind: "file", file })),
    ),
  importReferences: (key, entries) =>
    importSources(key, entries.map((entry) => ({ ...entry, kind: "reference" }))),
  importPaths: (key, paths) =>
    importSources(
      key,
      paths.map((path) => ({ kind: "path", path })),
    ),
  remove: (key, id) => {
    const resource = resources.get(id);
    if (!resource || resource.draftKey !== key || resource.owner !== "draft")
      return;
    releaseResource(resource);
    updateDraft(key, (draft) => ({
      ...draft,
      notice: null,
      attachments: draft.attachments.filter((item) => item.id !== id),
    }));
  },
  retry: async (key, id) => {
    const resource = resources.get(id);
    const item = get()
      .getDraft(key)
      .attachments.find((entry) => entry.id === id);
    if (
      !resource ||
      resource.draftKey !== key ||
      resource.owner !== "draft" ||
      item?.status !== "error"
    )
      return;
    if (!resource.source) {
      get().setNotice(key, "此附件无法重新读取，请移除后重新添加");
      return;
    }
    updateDraft(key, (draft) => ({
      ...draft,
      notice: null,
      attachments: draft.attachments.map((entry) =>
        entry.id === id
          ? { ...entry, status: "loading", error: undefined }
          : entry,
      ),
    }));
    await readResource(resource);
  },
  clear: (key) => {
    for (const [id, targetKey] of pendingImports) {
      if (targetKey === key) pendingImports.delete(id);
    }
    for (const item of get().getDraft(key).attachments) {
      const resource = resources.get(item.id);
      if (resource?.owner === "draft" && resource.draftKey === key)
        releaseResource(resource);
    }
    updateDraft(key, () => EMPTY_DRAFT);
  },
  discard: (key) => {
    get().clear(key);
    for (const [id, snapshot] of snapshots) {
      if (snapshot.draftKey !== key) continue;
      for (const item of snapshot.items) {
        const resource = resources.get(item.id);
        if (resource?.owner === id) releaseResource(resource);
      }
      snapshots.delete(id);
    }
    set((state) => {
      const drafts = { ...state.drafts };
      const sending = { ...state.sending };
      delete drafts[key];
      delete sending[key];
      return { drafts, sending };
    });
  },
  migrateDraft: (fromKey, toKey) => {
    const hasPendingImport = [...pendingImports.values()].some(
      (key) => key === fromKey,
    );
    if (
      fromKey === toKey ||
      (!get().drafts[fromKey] && !get().sending[fromKey] && !hasPendingImport)
    )
      return;
    for (const [id, targetKey] of pendingImports) {
      if (targetKey === fromKey) pendingImports.set(id, toKey);
    }
    for (const resource of resources.values()) {
      if (resource.draftKey === fromKey) resource.draftKey = toKey;
    }
    for (const snapshot of snapshots.values()) {
      if (snapshot.draftKey === fromKey) snapshot.draftKey = toKey;
    }
    set((state) => {
      const previous = state.drafts[fromKey] ?? EMPTY_DRAFT;
      const target = state.drafts[toKey] ?? EMPTY_DRAFT;
      const drafts = {
        ...state.drafts,
        [toKey]: {
          text: mergeText(previous.text, target.text),
          attachments: [...previous.attachments, ...target.attachments],
          skills: mergeSkills(previous.skills, target.skills),
          notice: target.notice ?? previous.notice,
        },
      };
      const sending = { ...state.sending };
      if (sending[fromKey])
        sending[toKey] = (sending[toKey] ?? 0) + sending[fromKey];
      delete drafts[fromKey];
      delete sending[fromKey];
      return { drafts, sending };
    });
  },
  takeSendSnapshot: (key, visionEnabled = true) => {
    const draft = get().getDraft(key);
    const reason = get().sending[key]
      ? "正在发送，请稍候"
      : draftSendBlockedReason(draft, visionEnabled);
    // 阻止发送的原因由 UI 随状态派生，不能存成过期后仍留在草稿的提示。
    if (reason) return null;
    if (
      !draft.text.trim() &&
      draft.attachments.length === 0 &&
      draft.skills.length === 0
    )
      return null;
    const items = draft.attachments.map((item) => ({ ...item }));
    const textAttachments: UserTextAttachment[] = items
      .filter((item) => item.kind === "text")
      .map((item) => ({
        id: item.id,
        name: item.name,
        content: item.content!,
        ...(item.localKind ? { localKind: item.localKind } : {}),
        size: item.size,
      }));
    const snapshot: DraftSendSnapshot = {
      id: crypto.randomUUID(),
      draftKey: key,
      text: draft.text,
      items,
      images: items
        .filter((item) => item.kind === "image")
        .map((item) => ({
          id: item.id,
          name: item.name,
          size: item.size,
          ...(item.blob ? { blob: item.blob } : { dataUrl: item.dataUrl! }),
          persistedPath: item.persistedPath,
        })),
      textAttachments,
      skills: draft.skills.map((skill) => ({ ...skill })),
      userInput: {
        version: 1,
        text: draft.text,
        textAttachments,
        ...(draft.skills.length > 0
          ? { skills: draft.skills.map((skill) => ({ ...skill })) }
          : {}),
      },
    };
    snapshots.set(snapshot.id, snapshot);
    for (const item of items) {
      const resource = resources.get(item.id);
      if (resource) {
        resource.owner = snapshot.id;
        resource.generation++;
      }
    }
    set((state) => ({
      drafts: { ...state.drafts, [key]: EMPTY_DRAFT },
      sending: { ...state.sending, [key]: (state.sending[key] ?? 0) + 1 },
    }));
    return snapshot;
  },
  finishSend: (given, outcome) => {
    const snapshot = snapshots.get(given.id);
    if (!snapshot) return; // 重复回调或会话已删除，不得恢复已回收的内容。
    if (outcome.draftKey && outcome.draftKey !== snapshot.draftKey) {
      if (snapshot.draftKey.startsWith("session:")) {
        get().migrateDraft(snapshot.draftKey, outcome.draftKey);
      } else {
        // 有明确会话归属的其它草稿不能随发送结果一起搬走，只重绑该快照。
        const previousKey = snapshot.draftKey;
        snapshot.draftKey = outcome.draftKey;
        for (const item of snapshot.items) {
          const resource = resources.get(item.id);
          if (resource?.owner === snapshot.id)
            resource.draftKey = snapshot.draftKey;
        }
        set((state) => {
          const sending = { ...state.sending };
          if ((sending[previousKey] ?? 0) <= 1) delete sending[previousKey];
          else sending[previousKey]--;
          sending[snapshot.draftKey] = (sending[snapshot.draftKey] ?? 0) + 1;
          return { sending };
        });
      }
    }
    const key = snapshot.draftKey;
    snapshots.delete(snapshot.id);
    const restored: AttachmentItem[] = [];
    for (const item of snapshot.items) {
      const resource = resources.get(item.id);
      if (!resource || resource.owner !== snapshot.id) continue;
      if (outcome.status === "committed") {
        releaseResource(resource);
      } else {
        resource.owner = "draft";
        resource.draftKey = key;
        resource.generation++;
        restored.push(item);
      }
    }
    set((state) => {
      const sending = { ...state.sending };
      if ((sending[key] ?? 0) <= 1) delete sending[key];
      else sending[key]--;
      if (outcome.status === "committed") return { sending };
      const current = state.drafts[key] ?? EMPTY_DRAFT;
      return {
        sending,
        drafts: {
          ...state.drafts,
          [key]: {
            text: mergeText(snapshot.text, current.text),
            attachments: [...restored, ...current.attachments],
            skills: mergeSkills(snapshot.skills, current.skills),
            notice:
              outcome.notice ??
              "发送未成功，原输入和附件已恢复，后来输入的内容已保留",
          },
        },
      };
    });
  },
  restoreMessage: async (key, message) => {
    restoreContent(key, message);
    if (message.imagePaths?.length) {
      await importSources(
        key,
        message.imagePaths.map((path, index) => ({
          kind: "saved-image", path, name: `图片 ${index + 1}`,
        })),
        true,
      );
    }
  },
  takeDetachedDraft: (key, visionEnabled = true) => {
    const snapshot = get().takeSendSnapshot(key, visionEnabled);
    if (!snapshot) return null;
    // 先摘掉资源上的落盘路径再「提交」：提交会回收资源，而这些文件还要等出队发送。
    for (const item of snapshot.items) {
      const resource = resources.get(item.id);
      if (resource?.owner === snapshot.id) resource.persistedPath = undefined;
    }
    get().finishSend(snapshot, { status: "committed" });
    return {
      text: snapshot.text,
      images: snapshot.images,
      textAttachments: snapshot.textAttachments,
      skills: snapshot.skills,
      userInput: snapshot.userInput,
    };
  },
  restoreDetached: (key, detached) => {
    const images: AttachmentItem[] = detached.images.map((image) => {
      const id = crypto.randomUUID();
      const previewUrl = image.blob ? imagePreviewUrl(image.blob) : image.dataUrl;
      resources.set(id, {
        id,
        draftKey: key,
        owner: "draft",
        generation: 0,
        previewUrl: image.blob ? previewUrl : undefined,
        persistedPath: image.persistedPath,
      });
      return {
        ...image,
        id,
        kind: "image",
        status: "ready",
        previewUrl,
      };
    });
    restoreContent(key, detached, images);
  },
}));

/** 测试或应用退出时使用；页面卸载不能清理仍属于其它草稿的资源。 */
export function resetAgentDrafts(): void {
  for (const resource of [...resources.values()]) releaseResource(resource);
  snapshots.clear();
  pendingImports.clear();
  useAgentDraftStore.setState({ drafts: {}, sending: {} });
}
