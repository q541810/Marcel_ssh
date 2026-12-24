import { useState } from 'react';
import { formatSize } from '@/lib/sftp-helpers';
import { collectPlatformHints, isMobilePlatform } from '@/platform';
import type { AttachmentItem } from '@/stores/agentDraftStore';
import AttachmentPreview from './AttachmentPreview';
import MessageImageThumb from './MessageImageThumb';

interface Props {
  paths: readonly string[];
  metadata?: Record<string, unknown>;
}

/** 打开的是模型所见快照。即使原文件已变更或连接已断开也不重新读取远端。 */
export default function ToolImageSnapshots({ paths, metadata }: Props) {
  const [preview, setPreview] = useState<AttachmentItem | null>(null);
  const { path, width, height, bytes, format, snapshotWidth, snapshotHeight } = metadata ?? {};
  const resized = typeof snapshotWidth === 'number' && typeof snapshotHeight === 'number'
    && (width !== snapshotWidth || height !== snapshotHeight);
  const fileName = typeof path === 'string' ? path.split('/').pop() : undefined;
  const details = [
    typeof width === 'number' && typeof height === 'number' && `${width} × ${height}`,
    typeof bytes === 'number' && formatSize(bytes),
    format === 'Gif' && '首帧',
  ].filter(Boolean).join(' · ');

  return (
    <div className="ml-3 min-w-0 border-l border-edge/50 py-1 pl-3">
      <div className="flex flex-wrap items-center gap-2">
        {paths.map((relativePath, index) => {
          const label = paths.length === 1 && fileName ? fileName : `图片 ${index + 1}`;
          return (
            <MessageImageThumb
              key={relativePath}
              relativePath={relativePath}
              label={label}
              fit="contain"
              className="h-20 w-28 max-w-full rounded-md bg-fill-soft"
              onPreview={(src) => setPreview({
                id: relativePath, name: label, kind: 'image', status: 'ready', previewUrl: src,
              })}
            />
          );
        })}
        <div className="min-w-0 text-meta leading-relaxed text-fg-tertiary">
          {fileName && <div className="truncate text-fg-secondary">{fileName}</div>}
          {details && <div>{details}</div>}
          <div>{resized ? `快照 ${snapshotWidth} × ${snapshotHeight}` : '查看时的快照'}</div>
        </div>
      </div>
      {preview && (
        <AttachmentPreview
          item={preview}
          mobile={isMobilePlatform(collectPlatformHints())}
          onClose={() => setPreview(null)}
        />
      )}
    </div>
  );
}
