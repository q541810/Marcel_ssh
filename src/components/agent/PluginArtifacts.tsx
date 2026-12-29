import { useEffect, useState } from 'react';
import { Download, File, FolderOpen, Maximize2, Share2, Trash2 } from 'lucide-react';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import MobileSheet from '@/mobile/ui/MobileSheet';
import { collectPlatformHints, isMobilePlatform } from '@/platform';
import { useSettingsStore } from '@/stores/settingsStore';
import { getErrorMessage, parseAppError } from '@/lib/errors';
import { formatSize } from '@/lib/sftp-helpers';
import {
  onPluginArtifactRemoved,
  pluginArtifactInfo,
  removePluginArtifact,
  savePluginArtifact,
  sharePluginArtifact,
} from '@/lib/pluginArtifacts';
import AttachmentPreview from './AttachmentPreview';

type Info = Awaited<ReturnType<typeof pluginArtifactInfo>>;
type Operation = 'save' | 'share' | 'remove';
type State =
  | { status: 'loading' }
  | { status: 'ready'; info: Info }
  | { status: 'unavailable'; message: string }
  | { status: 'removed' };

function MediaPreview({ file, previewSrc, mobile }: Info & { mobile: boolean }) {
  const [open, setOpen] = useState(false);
  const [failed, setFailed] = useState(false);
  if (!previewSrc) return null;
  if (failed) {
    return (
      <div className="flex flex-wrap items-center gap-2 text-meta text-fg-secondary">
        暂时无法预览，可另存后打开
        <Button type="button" variant="secondary" size="sm" className="hit-area" onClick={() => setFailed(false)}>
          重新加载
        </Button>
      </div>
    );
  }

  const media = {
    src: previewSrc,
    controls: true,
    controlsList: 'nodownload',
    preload: 'none',
    onError: () => setFailed(true),
    'aria-label': file.name,
  };
  switch (file.kind) {
    case 'image':
      return (
        <>
          <button
            type="button"
            className="pressable focus-ring relative block w-full overflow-hidden rounded-lg bg-fill-soft"
            aria-label={`预览 ${file.name}`}
            aria-haspopup="dialog"
            onClick={() => setOpen(true)}
          >
            <img
              src={previewSrc}
              alt={file.name}
              loading="lazy"
              decoding="async"
              className="mx-auto min-h-24 max-h-64 max-w-full object-contain"
              onError={media.onError}
            />
            <Maximize2
              aria-hidden
              className="absolute bottom-2 right-2 size-7 rounded-lg bg-black/50 p-1.5 text-white"
            />
          </button>
          {open && (
            <AttachmentPreview
              mobile={mobile}
              item={{
                id: file.id, name: file.name, size: file.size,
                kind: 'image', status: 'ready', previewUrl: previewSrc,
              }}
              onClose={() => setOpen(false)}
            />
          )}
        </>
      );
    case 'audio':
      return <audio {...media} className="block w-full min-w-0" />;
    case 'video':
      return <video {...media} playsInline className="block max-h-64 w-full rounded-lg bg-fill-soft" />;
    default:
      return null;
  }
}

function ConfirmRemoval({ name, mobile, open, close, remove, unavailable }: {
  name: string;
  mobile: boolean;
  open: boolean;
  close: () => void;
  remove: () => void;
  unavailable: boolean;
}) {
  const title = '删除本机附件？';
  const detail = (
    <p className="px-4 pb-4 text-body leading-relaxed text-fg-secondary [overflow-wrap:anywhere]">
      「<bdi>{name}</bdi>」删除后无法恢复。对话记录和已另存的文件会保留。
      {unavailable && '若文件已不存在，只移除本机记录。'}
    </p>
  );
  const actions = (
    <div className="flex flex-wrap justify-end gap-2 px-4 pb-4">
      <Button type="button" variant="secondary" autoFocus onClick={close} className="hit-area">取消</Button>
      <Button type="button" variant="danger" disabled={!open} onClick={remove} className="hit-area">
        确认删除
      </Button>
    </div>
  );
  return mobile ? (
    <MobileSheet open={open} title={title} onClose={close} footer={actions}>{detail}</MobileSheet>
  ) : (
    <Modal open={open} size="sm" title={title} onClose={close}>{detail}{actions}</Modal>
  );
}

export function PluginArtifactCard({ id, label, mobile, listedName }: {
  id: string;
  label: string;
  mobile: boolean;
  /** 仅来自本机管理列表。聊天历史不凭缓存名称获得清理缺失记录的入口。 */
  listedName?: string;
}) {
  const [state, setState] = useState<State>({ status: 'loading' });
  const [attempt, setAttempt] = useState(0);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState<Operation | null>(null);
  const [notice, setNotice] = useState<{ text: string; error?: boolean } | null>(null);

  useEffect(() => {
    let active = true;
    const unsubscribe = onPluginArtifactRemoved((removedId) => {
      if (removedId !== id) return;
      active = false;
      setState({ status: 'removed' });
    });
    void pluginArtifactInfo(id).then(
      (info) => { if (active) setState({ status: 'ready', info }); },
      (error) => {
        if (active) setState({ status: 'unavailable', message: getErrorMessage(error) });
      },
    );
    return () => {
      active = false;
      unsubscribe();
    };
  }, [id, attempt]);

  async function run(operation: Operation) {
    if (busy) return;
    setBusy(operation);
    setNotice(null);
    setConfirm(false);
    try {
      if (operation === 'remove') {
        await removePluginArtifact(id);
      } else if (operation === 'save') {
        const { keepAliveEnabled } = useSettingsStore.getState().settings.mobileBackgroundSettings;
        await savePluginArtifact(id, keepAliveEnabled);
        setNotice({ text: '已另存文件' });
      } else {
        await sharePluginArtifact(id);
        if (!mobile) setNotice({ text: '已定位临时副本，长期保留请另存' });
      }
    } catch (error) {
      const { kind, message } = parseAppError(error);
      if (kind !== 'Cancelled') setNotice({ text: message, error: true });
    } finally {
      setBusy(null);
    }
  }

  if (state.status === 'loading') return <div role="status">正在读取{label}…</div>;
  if (state.status === 'removed') return <div role="status">{label}已从本机删除</div>;
  const name = state.status === 'ready' ? state.info.file.name : listedName;
  const confirmation = name && (
    <ConfirmRemoval
      name={name} mobile={mobile} open={confirm} unavailable={state.status === 'unavailable'}
      close={() => setConfirm(false)} remove={() => void run('remove')}
    />
  );
  const feedback = notice && (
    <p
      role={notice.error ? 'alert' : 'status'}
      className={`[overflow-wrap:anywhere] ${notice.error ? 'text-red-400' : 'text-fg-secondary'}`}
    >
      {notice.text}
    </p>
  );
  if (state.status === 'unavailable') {
    return (
      <div className="flex flex-wrap items-center gap-2 [overflow-wrap:anywhere]">
        <span role="status">{label} · {state.message}</span>
        <Button
          type="button"
          variant="secondary"
          size="sm"
          className="hit-area"
          disabled={!!busy}
          onClick={() => {
            setNotice(null);
            setState({ status: 'loading' });
            setAttempt((n) => n + 1);
          }}
        >
          重试
        </Button>
        {listedName && (
          <Button
            type="button" variant="ghost" size="sm" className="hit-area"
            aria-label={`删除本机附件 ${listedName}`} aria-haspopup="dialog"
            loading={busy === 'remove'} onClick={() => setConfirm(true)}
          >
            移除本机附件
          </Button>
        )}
        {feedback}
        {confirmation}
      </div>
    );
  }

  const { file } = state.info;
  const ShareIcon = mobile ? Share2 : FolderOpen;
  return (
    <div
      role="group"
      aria-label={file.name}
      className="min-w-0 space-y-2 rounded-xl border border-edge-subtle bg-surface-raised p-2.5"
    >
      <MediaPreview {...state.info} mobile={mobile} />
      <div className="flex min-w-0 items-center gap-2">
        <File size={16} aria-hidden className="shrink-0 text-fg-tertiary" />
        <div className="min-w-0 flex-1">
          <div className="text-body font-medium text-fg [overflow-wrap:anywhere]"><bdi>{file.name}</bdi></div>
          <div className="text-meta text-fg-tertiary [overflow-wrap:anywhere]">
            {formatSize(file.size)} · {file.mime}
          </div>
        </div>
        <Button
          type="button" variant="ghost" size="sm" className="hit-area hover:text-red-400"
          disabled={!!busy} loading={busy === 'remove'} onClick={() => setConfirm(true)}
          aria-label={`删除本机附件 ${file.name}`} title="删除本机附件" aria-haspopup="dialog"
        >
          {busy !== 'remove' && <Trash2 size={15} aria-hidden />}
        </Button>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          type="button" variant="secondary" size="sm" className="hit-area"
          disabled={!!busy} loading={busy === 'save'} onClick={() => void run('save')}
        >
          {busy !== 'save' && <Download size={14} aria-hidden />}
          另存为
        </Button>
        <Button
          type="button" variant="ghost" size="sm" className="hit-area"
          disabled={!!busy} loading={busy === 'share'} onClick={() => void run('share')}
          title={mobile ? '分享' : '在文件夹中显示临时副本，长期保留请另存'}
        >
          {busy !== 'share' && <ShareIcon size={14} aria-hidden />}
          {mobile ? '分享' : '在文件夹中显示'}
        </Button>
      </div>
      {feedback}
      {confirmation}
    </div>
  );
}

/** 附件与工具详情独立，过程折叠时仍可预览、导出和删除。长对话由消息列表回收离屏卡片。 */
export default function PluginArtifacts({ ids }: { ids: readonly string[] }) {
  const mobile = isMobilePlatform(collectPlatformHints());
  return (
    <div className="w-96 max-w-full space-y-2 py-1 text-meta text-fg-secondary">
      {ids.map((id, index) => (
        <PluginArtifactCard key={id} id={id} mobile={mobile} label={ids.length > 1 ? `附件 ${index + 1}` : '附件'} />
      ))}
    </div>
  );
}
