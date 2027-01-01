import { lazy, Suspense, useLayoutEffect, useRef, useState, type KeyboardEvent } from 'react';
import { Loader2, Puzzle } from 'lucide-react';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import { handleEscapeLayer } from '@/hooks/useEscapeLayer';
import { providerLabels } from '@/lib/localPlugins';
import type { FileServiceInput, FileServiceResult, FileServiceTarget } from '@/lib/pluginFileServices';

const MobileSheet = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? null : lazy(() => import('@/mobile/ui/MobileSheet'));
const StaticPreview = lazy(async () => ({ default: (await import('@/components/plugins/PluginWebPage')).PluginWebPage }));

export interface FileReview {
  target: FileServiceTarget;
  input: FileServiceInput;
  uploadDir?: string;
  stage: 'share' | 'pending' | 'review' | 'verify';
  result?: FileServiceResult;
  accept?: () => void;
  close: () => void;
}

// 将方向控制符标出来，避免文件名或提议替换的内容在确认层里倒排。
function visible(text: string) {
  return text.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g,
    (c) => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'));
}

function ReviewBody({ page, mobile }: { page: FileReview; mobile: boolean }) {
  const { input, target, stage, result, accept, close, uploadDir } = page;
  const ref = useRef<HTMLDivElement>(null);
  const [compare, setCompare] = useState(false);
  const transfer = 'direction' in input;
  const preview = target.kind === 'filePreview';
  const suggestion = result && 'name' in result ? result.name : undefined;
  const waiting = stage === 'pending' || stage === 'verify';
  const editing = !transfer && !preview && result && 'text' in result;
  const original = compare && editing;
  const text = (stage === 'share' || original) && !transfer ? input.text
    : result && 'text' in result ? result.text : undefined;
  const clearing = !preview && stage === 'review' && text === '';
  const label = stage === 'share' ? (transfer ? '分享文件名' : '分享全文')
    : transfer ? '使用新名称' : clearing ? '清空草稿' : '替换草稿';

  useLayoutEffect(() => {
    const node = ref.current;
    const before = document.activeElement;
    node?.focus({ preventScroll: true });
    return () => {
      if (before instanceof HTMLElement && before.isConnected && node?.contains(document.activeElement)) {
        before.focus({ preventScroll: true });
      }
    };
  }, []);

  function handleKey(e: KeyboardEvent) {
    e.stopPropagation();
    if (e.key === 'Escape') {
      if (!mobile) handleEscapeLayer(e.nativeEvent);
      else if (!e.repeat && !e.nativeEvent.isComposing) close();
    }
    if (e.key === 'Tab') {
      const controls = e.currentTarget.querySelectorAll<HTMLElement>('button:enabled, pre[tabindex], iframe');
      const end = controls.length - 1;
      if (e.target === e.currentTarget || e.target === controls[e.shiftKey ? 0 : end]) {
        e.preventDefault();
        controls[e.shiftKey ? end : 0]?.focus();
      }
    }
  }

  return (
    <div ref={ref} tabIndex={-1} onKeyDown={handleKey}
      className="space-y-3 px-4 pb-4 text-body text-fg outline-none [overflow-wrap:anywhere]">
      <div className="flex items-start gap-2">
        <Puzzle size={15} className="mt-0.5 shrink-0 text-indigo-400" aria-hidden />
        <div>
          <div className="font-medium"><bdi>{target.name}</bdi></div>
          <div className="text-meta text-fg-tertiary">{target.pluginId}</div>
        </div>
      </div>
      <p className="font-medium">
        {transfer ? (input.direction === 'upload' ? '上传' : '下载') : '当前文件'} · <bdi>{visible(input.name)}</bdi>
      </p>
      {stage === 'share' && (
        <>
          <p>{transfer
            ? '仅分享此文件名和传输方向。插件可以阻止传输或建议新名称，不能读取内容或更换目录。'
            : '把文件名和下方全文交给插件，包括尚未保存的改动。请先检查是否有密码、密钥等私密内容。'}</p>
          <p className="text-meta text-fg-secondary">插件可通过已授权的服务保存或转发这些信息。</p>
        </>
      )}
      {waiting && (
        <p role="status" className="flex items-center gap-2 text-fg-secondary">
          <Loader2 size={15} className="motion-safe:animate-spin" aria-hidden />
          {stage === 'verify' ? '正在核对文件服务…' : '插件正在处理…'}
        </p>
      )}
      {suggestion && (
        <>
          <p>建议改用 <bdi className="font-medium">{visible(suggestion)}</bdi></p>
          {uploadDir !== undefined
            ? <p>将上传到 <bdi>{visible(uploadDir)}</bdi>，同名文件可能被覆盖。</p>
            : <p>在下一步选择保存位置，仍可修改文件名。</p>}
        </>
      )}
      {result && 'deny' in result && <p role="alert">插件已阻止传输 · <bdi>{result.deny}</bdi></p>}
      {editing && (
        <>
          <p>替换草稿后可撤销，点击保存才会写入文件。</p>
          <div className="flex items-center justify-between gap-2">
            <span className="font-medium">{original ? '原草稿' : '插件建议'}</span>
            <Button type="button" variant="ghost" size="sm" className="hit-area"
              onClick={() => setCompare(!compare)}>{original ? '查看插件建议' : '查看原草稿'}</Button>
          </div>
        </>
      )}
      {text !== undefined && (
        <pre key={stage} tabIndex={0}
          className="max-h-[44dvh] select-text overflow-auto whitespace-pre-wrap rounded-lg bg-fill-soft p-3 text-body [overflow-wrap:anywhere]">
          {text ? visible(text) : '（空白内容）'}
        </pre>
      )}
      {result && 'html' in result && (
        <div className="overflow-hidden rounded-lg bg-fill-soft p-2 [--plugin-viewport:44dvh]">
          <Suspense fallback={<p role="status">正在显示预览…</p>}>
            <StaticPreview web={{ html: result.html }} context={{}} output="" busy={false} run={() => {}} />
          </Suspense>
        </div>
      )}
      <div className="flex flex-wrap justify-end gap-3">
        <Button type="button" className="hit-area" variant="secondary" onClick={close}>
          {waiting || accept ? '取消' : '关闭'}
        </Button>
        {accept && !original && (
          <Button className="hit-area" type="button" variant={clearing ? 'danger' : 'primary'}
            onClick={accept}>{label}</Button>
        )}
      </div>
    </div>
  );
}

export function FileServiceDialog({ page, mobile }: { page?: FileReview; mobile: boolean }) {
  const Shell = mobile && MobileSheet ? MobileSheet : Modal;
  if (!page) return null;
  return (
    <Suspense fallback={null}>
      <Shell open title={providerLabels[page.target.kind]} onClose={page.close}>
        <ReviewBody page={page} mobile={mobile} />
      </Shell>
    </Suspense>
  );
}
