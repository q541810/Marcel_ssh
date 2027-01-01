import { useMemo, type ReactNode } from 'react';
import { Puzzle } from 'lucide-react';
import { PluginSlot } from '@/components/plugins/PluginSlot';
import { PluginEntryIcon } from '@/components/plugins/PluginEntryIcon';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { formatSize } from '@/lib/sftp-helpers';
import { decideOpen } from '@/lib/sftpFileOpen';
import type { PluginHost } from '@/lib/pluginHost';
import type { SftpFileEntry } from '@/lib/types';
import { filePluginInfo } from './fileActionModel';

type MenuProps = {
  entry: SftpFileEntry;
  host?: PluginHost;
  onClose: () => void;
} & (
  | { variant: 'desktop' | 'sheet' }
  | { variant: 'selection'; onMore: () => void }
);

/** 只在单项操作处挂载，列表滚动时每一行无需订阅插件变化。 */
export function SftpPluginMenu(props: MenuProps) {
  const { entry, onClose, variant, host } = props;
  const info = filePluginInfo(entry.name, entry.is_dir, entry.size);
  const { slotKey, context } = info;
  const actions = usePluginEntries('files.menu', slotKey, context, host);
  const previews = usePluginEntries('files.preview', slotKey, context, host);
  // 图片使用实际的预览画布。其他文件只展示信息，不接管编辑器，也不在打开菜单时读文件。
  const showInfo = previews.length > 0 && (entry.is_dir || decideOpen(entry.name, entry.size).kind !== 'preview');
  if (!actions.length && !showInfo) return null;

  if (variant === 'selection') {
    // 长按单选时给操作条留空间。多个插件或需要显示信息卡时走行尾同一个抽屉。
    const single = actions.length === 1 && !showInfo ? actions[0] : null;
    return (
      <button
        type="button"
        onClick={() => {
          onClose();
          if (single) single.open();
          else props.onMore();
        }}
        aria-label={single ? `${single.label}，插件 · ${single.pluginName}` : '插件操作'}
        className="pressable hit-area inline-flex min-w-0 max-w-full items-center gap-1 rounded-lg bg-fill px-2.5 py-1.5 text-caption text-fg active:bg-state-mid"
      >
        <PluginEntryIcon entry={single} size={14} className="shrink-0 text-fg-secondary" />
        <span className="truncate">{single?.label ?? '插件操作'}</span>
      </button>
    );
  }

  // 替换者由宿主的「查看原内容」按钮标出，避免把同一位置未胜出的插件也列出来。
  const wrappers = previews.filter((item) => item.contribution.mode === 'wrap');
  const wrapperNames = [...new Set(wrappers.map((item) => item.pluginName))].join('、');
  return (
    <>
      {showInfo && (
        <section
          data-sftp-plugin-preview=""
          aria-label="文件信息预览"
          className="min-w-0 rounded-lg border border-edge-subtle p-2 text-body text-fg [overflow-wrap:anywhere]"
        >
          <div className="mb-1 flex items-center gap-1 text-meta text-fg-secondary">
            <Puzzle aria-hidden size={13} className="shrink-0" />
            <span className="shrink-0">文件信息预览</span>
            {wrapperNames && <span className="truncate">· {wrapperNames}</span>}
          </div>
          <PluginSlot name="files.preview" {...info} host={host}>
            <span>
              {entry.is_dir ? '文件夹' : slotKey ? `.${slotKey}` : '无扩展名'}
              {typeof context.size === 'number' && ` · ${formatSize(context.size)}`}
            </span>
          </PluginSlot>
        </section>
      )}
      {actions.map((action) => (
        <button
          key={action.id}
          type="button"
          onClick={() => {
            onClose();
            action.open();
          }}
          className={variant === 'desktop'
            ? 'focus-ring block w-full rounded-md px-2 py-1.5 text-left text-body text-fg hover:bg-state-soft'
            : 'pressable rounded-xl bg-fill px-4 py-3 text-left text-body text-fg active:bg-state-mid'}
          title={`${action.label} · ${action.pluginName}`}
        >
          <span className="block truncate">
            {action.contribution.icon && <PluginEntryIcon entry={action} size={14} className="mr-1.5 inline-block align-text-bottom" />}
            {action.label}
          </span>
          <span className="block truncate text-meta text-fg-tertiary">插件 · {action.pluginName}</span>
        </button>
      ))}
      {variant === 'desktop' && <hr className="my-1 border-edge-subtle" />}
    </>
  );
}

/** Agent 本地附件也复用图片查看器，但不属于文件管理器，不能挂载 SFTP 插件。 */
export function SftpImagePreviewSlot({
  sftp,
  host,
  fileName,
  fileSize,
  mobileControls = false,
  children,
}: {
  sftp: boolean;
  host?: PluginHost;
  fileName: string;
  fileSize?: number;
  mobileControls?: boolean;
  children: ReactNode;
}) {
  // 缩放和拖动图片会逐帧重绘，文件信息没有变化时沿用同一份上下文。
  const info = useMemo(
    () => sftp ? filePluginInfo(fileName, false, fileSize) : null,
    [sftp, fileName, fileSize],
  );
  if (!info) return children;
  return (
    <PluginSlot
      name="files.preview"
      host={host}
      {...info}
      className={`overflow-auto bg-surface text-fg [&_[data-image-canvas]]:min-h-[min(36vh,12rem)] [&_[data-image-canvas]]:min-w-[min(36vw,12rem)] ${
        mobileControls ? 'mobile-image-plugin-frame' : ''
      }`}
    >
      {children}
    </PluginSlot>
  );
}
