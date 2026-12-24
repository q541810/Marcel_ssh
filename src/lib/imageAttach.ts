/** 新图只保留编码器返回的 Blob；撤回旧图沿用后端返回的 Data URL。 */
export type ImagePayload =
  | { blob: Blob; dataUrl?: never }
  | { dataUrl: string; blob?: never };

export type PendingImage = ImagePayload & {
  id: string;
  previewUrl: string;
  /** 撤回恢复的落盘相对路径；新粘贴图无此字段 */
  persistedPath?: string;
};

export const MAX_ATTACH_IMAGES = 5;
export const MAX_IMAGE_EDGE = 2048;
export const TARGET_IMAGE_BYTES = 5 * 1024 * 1024;

function loadImageFromBlob(blob: Blob): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(blob);
    const img = new Image();
    img.onload = () => {
      URL.revokeObjectURL(url);
      resolve(img);
    };
    img.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error('无法读取图片'));
    };
    img.src = url;
  });
}

function canvasToBlob(canvas: HTMLCanvasElement, type: string, quality: number): Promise<Blob> {
  return new Promise((resolve, reject) => {
    canvas.toBlob(
      (blob) => {
        if (blob) resolve(blob);
        else reject(new Error('图片编码失败'));
      },
      type,
      quality,
    );
  });
}

/** 只在保存图片或本地预览失败时临时转换，不能把结果写回草稿。 */
export function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    const fail = () => reject(new Error('读取图片失败'));
    reader.onload = () => {
      const result = reader.result;
      if (typeof result === 'string' && result) resolve(result);
      else fail();
    };
    reader.onerror = reader.onabort = fail;
    reader.readAsDataURL(blob);
  });
}

/** 队列退回编辑也走这里。预览地址不可用时保留图片，打开大图可按需读取。 */
export function imagePreviewUrl(blob: Blob): string {
  try {
    return URL.createObjectURL(blob);
  } catch {
    return '';
  }
}

function drawScaledImage(canvas: HTMLCanvasElement, img: HTMLImageElement) {
  let { width, height } = img;
  if (width <= 0 || height <= 0) throw new Error('图片尺寸无效');
  const maxEdge = Math.max(width, height);
  if (maxEdge > MAX_IMAGE_EDGE) {
    const scale = MAX_IMAGE_EDGE / maxEdge;
    width = Math.max(1, Math.round(width * scale));
    height = Math.max(1, Math.round(height * scale));
  }

  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('Canvas 不可用');
  ctx.drawImage(img, 0, 0, width, height);
}

async function encodeCanvas(canvas: HTMLCanvasElement): Promise<Blob> {
  let quality = 0.8;
  for (let i = 0; i < 6; i++) {
    let blob: Blob;
    try {
      blob = await canvasToBlob(canvas, 'image/webp', quality);
    } catch {
      blob = await canvasToBlob(canvas, 'image/jpeg', quality);
    }
    if (blob.size <= TARGET_IMAGE_BYTES) return blob;
    quality = Math.max(0.4, quality - 0.1);
  }
  throw new Error('图片压缩后仍超过 5 MB，请缩小图片后重试');
}

/** Compress image: max edge 2048, prefer WebP ~0.8, shrink quality if >5MB. */
export async function compressImageFile(file: Blob): Promise<{ blob: Blob; previewUrl: string }> {
  const img = await loadImageFromBlob(file);
  const canvas = document.createElement('canvas');
  let blob: Blob;
  try {
    try {
      drawScaledImage(canvas, img);
    } finally {
      // 绘制完成后不再需要原图，避免在反复试编码时继续占用解码像素。
      img.onload = img.onerror = null;
      img.src = '';
    }
    blob = await encodeCanvas(canvas);
  } finally {
    // 到此编码器才读完像素，立即释放最大 2048 × 2048 的画布。
    canvas.width = 0;
    canvas.height = 0;
  }
  return { blob, previewUrl: imagePreviewUrl(blob) };
}

export function isImageFile(file: File | Blob): boolean {
  if ('type' in file && file.type) {
    return file.type.startsWith('image/');
  }
  return false;
}

export async function filesToPendingImages(
  files: FileList | File[],
  existingCount: number,
): Promise<{ images: PendingImage[]; rejected: string | null }> {
  const list = Array.from(files).filter(isImageFile);
  if (list.length === 0) {
    return { images: [], rejected: '仅支持图片文件' };
  }
  const room = MAX_ATTACH_IMAGES - existingCount;
  if (room <= 0) {
    return { images: [], rejected: `最多 ${MAX_ATTACH_IMAGES} 张图片` };
  }
  const take = list.slice(0, room);
  const images: PendingImage[] = [];
  for (const file of take) {
    try {
      const image = await compressImageFile(file);
      images.push({
        id: crypto.randomUUID(),
        ...image,
      });
    } catch {
      // skip broken files
    }
  }
  if (images.length === 0) {
    return { images: [], rejected: '图片处理失败' };
  }
  const overflow = list.length > room;
  return {
    images,
    rejected: overflow ? `最多 ${MAX_ATTACH_IMAGES} 张，已忽略多余文件` : null,
  };
}

export function revokePendingImages(images: Pick<PendingImage, 'previewUrl'>[]) {
  for (const img of images) {
    if (img.previewUrl.startsWith('blob:')) {
      URL.revokeObjectURL(img.previewUrl);
    }
  }
}

/** Restore a pending attachment from a persisted data URL (e.g. after rollback). */
export function pendingImageFromDataUrl(dataUrl: string, persistedPath?: string): PendingImage {
  return {
    id: crypto.randomUUID(),
    previewUrl: dataUrl,
    dataUrl,
    persistedPath,
  };
}

/** Best-effort delete of persisted paths on disk. */
export async function deletePersistedImagePaths(
  paths: Array<string | undefined | null>,
  deleteFn: (relativePath: string) => Promise<void>,
): Promise<void> {
  const unique = [...new Set(paths.filter((p): p is string => !!p))];
  await Promise.all(
    unique.map(async (path) => {
      try {
        await deleteFn(path);
      } catch {
        // best-effort
      }
    }),
  );
}
