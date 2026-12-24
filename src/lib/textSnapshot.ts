/** 缺少压缩能力或压缩失败时用原文的 UTF-8 字节兜底。 */
export type PackedSnapshot =
  | { kind: 'gzip'; bytes: Uint8Array }
  | { kind: 'raw'; bytes: Uint8Array };

function hasCompressionStreams(): boolean {
  return (
    typeof CompressionStream !== 'undefined' &&
    typeof DecompressionStream !== 'undefined'
  );
}

async function pipeThrough(
  bytes: Uint8Array,
  transform: CompressionStream | DecompressionStream,
): Promise<Uint8Array> {
  const stream = new Blob([bytes as BlobPart]).stream().pipeThrough(transform);
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

/** 把序列化文本压成字节。失败时退回未压缩的 UTF-8，不丢快照。 */
export async function packSnapshot(text: string): Promise<PackedSnapshot> {
  const raw = new TextEncoder().encode(text);
  if (!hasCompressionStreams()) return { kind: 'raw', bytes: raw };
  try {
    return { kind: 'gzip', bytes: await pipeThrough(raw, new CompressionStream('gzip')) };
  } catch {
    return { kind: 'raw', bytes: raw };
  }
}

export async function unpackSnapshot(packed: PackedSnapshot): Promise<string> {
  const bytes =
    packed.kind === 'gzip'
      ? await pipeThrough(packed.bytes, new DecompressionStream('gzip'))
      : packed.bytes;
  return new TextDecoder().decode(bytes);
}
