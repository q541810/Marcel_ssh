import { blobToDataUrl, MAX_ATTACH_IMAGES, type ImagePayload } from "@/lib/imageAttach";
import { composeUserInput, validateUserInput } from "@/lib/userInput";
import type { UserInputMetadata, UserSkillRef, UserTextAttachment } from "@/lib/types";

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
  /** 用户选取的原文件；仅 persistedPath 归缓存回收逻辑管理。 */
  originalPath?: string;
  persistedPath?: string;
}

/** 直发、出队和运行中插话必须使用相同的正文、附件与校验口径。 */
export function prepareAgentInput(text: string, metadata: UserInputMetadata | undefined, imageCount: number) {
  const prompt = metadata ? composeUserInput(metadata) : text;
  const userInput = validateUserInput(prompt, metadata, imageCount);
  if (metadata && !userInput) throw new Error("附件内容无效，请检查后重新发送");
  if (imageCount > MAX_ATTACH_IMAGES) {
    throw new Error(`最多可发送 ${MAX_ATTACH_IMAGES} 张图片，请移除多余图片`);
  }
  return { prompt, userInput };
}

export async function encodeAgentImages(images: Array<Blob | string>): Promise<string[]> {
  const dataUrls: string[] = [];
  for (const image of images) {
    dataUrls.push(typeof image === "string" ? image : await blobToDataUrl(image));
  }
  return dataUrls;
}

/**
 * 直发和排队共用的纯数据，不持有预览 URL 或在途发送锁。
 * 队列持有旧缓存直到出队成功交给 startTask 替换，或删除条目时自行回收。
 */
export interface DetachedDraft {
  text: string;
  images: (ImagePayload & { id: string; name: string; size?: number; persistedPath?: string })[];
  textAttachments: UserTextAttachment[];
  skills: UserSkillRef[];
  userInput: UserInputMetadata;
}

/** 仅在草稿通过发送检查后调用。图片字节与原件位置按同一顺序取出，截图用 null 占位。 */
export function buildDraftPayload(
  text: string,
  items: readonly AttachmentItem[],
  skills: readonly UserSkillRef[],
  visionEnabled: boolean,
): DetachedDraft {
  const textAttachments = items
    .filter((item) => item.kind === "text")
    .map((item) => ({
      id: item.id,
      name: item.name,
      content: item.content!,
      ...(item.localKind ? { localKind: item.localKind } : {}),
      size: item.size,
    }));
  const images = items.filter((item) => item.kind === "image");
  const imageOriginalPaths = images.map((item) => item.originalPath ?? null);
  const skillRefs = skills.map((skill) => ({ ...skill }));
  return {
    text,
    images: images.map((item) => ({
      id: item.id,
      name: item.name,
      size: item.size,
      ...(item.blob ? { blob: item.blob } : { dataUrl: item.dataUrl! }),
      persistedPath: item.persistedPath,
    })),
    textAttachments,
    skills: skillRefs,
    userInput: {
      version: 1,
      text,
      textAttachments,
      ...(imageOriginalPaths.some(Boolean) ? { imageOriginalPaths } : {}),
      // 接手插话的任务或出队时的模型可能支持视觉，但不能扩大输入区已承诺的发送范围。
      ...(!visionEnabled && images.length ? { imagePathsOnlyThisTurn: true } : {}),
      ...(skillRefs.length ? { skills: skillRefs } : {}),
    },
  };
}

/** 仅替换旧缓存，原件路径不能进入回收列表。 */
export function draftImageArgs(draft: DetachedDraft): [Array<Blob | string>, string[]] {
  return [
    draft.images.map((item) => item.blob ?? item.dataUrl),
    draft.images.flatMap((item) => item.persistedPath ? [item.persistedPath] : []),
  ];
}

/** 纯文本和纯截图沿用旧格式。 */
export function draftUserInput({ userInput }: DetachedDraft): UserInputMetadata | undefined {
  return userInput.textAttachments.length || userInput.skills?.length || userInput.imageOriginalPaths?.length
    ? userInput : undefined;
}
