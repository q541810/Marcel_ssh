import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  checkFileService, runFileService, type FileServiceInput,
  type FileServiceResult, type FileTransferDirection, type FileTransferPlan, type TextServiceKind,
} from '@/lib/pluginFileServices';
import { useSessionStore } from '@/stores/sessionStore';
import { FileServiceDialog, type FileReview } from './FileServiceDialog';

type Request =
  | { kind: 'fileTransfer'; name: string; direction: FileTransferDirection; uploadDir?: string }
  | { kind: TextServiceKind; name: string; text: string; check: () => void; replace: (text: string) => void };

/** 转交前展示准确的分享范围，采纳建议前再次确认。确认层属于发起操作的文件页，
 * 离开目录、切换连接或关闭编辑器即取消。文件路径和会话只在宿主中使用。 */
export function useFileServiceReview(sessionId: string, scope: string, mobile: boolean, visible = true) {
  const connection = useSessionStore((s) => s.sessions[sessionId]);
  const { connectionEpoch, createdAt, status } = connection ?? {};
  const [page, setPage] = useState<FileReview>();
  const pending = useRef<AbortController | undefined>(undefined);
  const live = useMemo(() => ({ active: false, sessionId, scope, visible, status, connectionEpoch, createdAt }),
    [sessionId, scope, visible, status, connectionEpoch, createdAt]);
  useLayoutEffect(() => {
    live.active = live.visible;
    return () => {
      live.active = false;
      pending.current?.abort();
    };
  }, [live]);

  async function request(action: Request): Promise<FileTransferPlan | undefined> {
    const { kind, name } = action;
    if (!live.active) return;
    // 内置的上传和下载可以并行。只有实际打开插件确认层时，才需要独占它。
    const target = await checkFileService(sessionId, kind);
    if (!live.active) return;
    if (target === null) {
      if (kind === 'fileTransfer') return { name };
      throw new Error('已切换文件服务，请重新选择插件');
    }
    if (pending.current) throw new Error('请先完成当前文件插件操作');
    const controller = new AbortController();
    const { signal } = controller;
    pending.current = controller;
    const clear = () => {
      if (pending.current !== controller) return;
      pending.current = undefined;
      setPage(undefined);
    };
    signal.addEventListener('abort', clear, { once: true });
    const check = () => {
      if (signal.aborted || !live.active) throw new Error('文件位置已变化，请重新选择');
      if (kind !== 'fileTransfer') action.check();
    };
    try {
      check();
      const verify = async () => {
        check();
        if (!await checkFileService(sessionId, kind, target)) {
          throw new Error('已切换文件服务，请重新选择文件');
        }
        check();
      };
      const input: FileServiceInput = kind === 'fileTransfer'
        ? { name, direction: action.direction } : { name, text: action.text };
      const base = {
        target, input, close: () => controller.abort(),
        uploadDir: kind === 'fileTransfer' ? action.uploadDir : undefined,
      };
      const ask = (result?: FileServiceResult, readOnly = false) => new Promise<boolean>((resolve) => {
        const cancel = () => resolve(false);
        signal.addEventListener('abort', cancel, { once: true });
        setPage({
          ...base, stage: result ? 'review' : 'share', result,
          accept: readOnly ? undefined : () => {
            signal.removeEventListener('abort', cancel);
            resolve(true);
          },
        });
      });

      if (!await ask()) return;
      check();
      setPage({ ...base, stage: 'pending' });
      const result = await runFileService(target, input, signal);
      check();
      if (kind === 'filePreview' || 'deny' in result) {
        await ask(result, true);
        return;
      }
      if (kind === 'fileTransfer') {
        const chosen = 'name' in result && result.name ? result.name : name;
        if (chosen !== name && !await ask(result)) return;
        if (action.direction === 'upload') {
          setPage({ ...base, stage: 'verify' });
          await verify();
          check();
          return { name: chosen };
        }
        // 下载还要等待系统保存框。入队时再检查，不能把确认传给后来的连接或插件。
        return { name: chosen, verify };
      }
      if (!('text' in result)) throw new Error('文件插件没有返回编辑后的文本');
      if (!await ask(result)) return;
      setPage({ ...base, stage: 'verify' });
      await verify();
      check();
      action.replace(result.text);
    } catch (e) {
      if (!signal.aborted) throw e;
    } finally {
      signal.removeEventListener('abort', clear);
      clear();
    }
  }

  return {
    review: <FileServiceDialog page={page} mobile={mobile} />,
    text: (args: Extract<Request, { kind: TextServiceKind }>) => request(args),
    transfer: (direction: FileTransferDirection, name: string, uploadDir?: string) =>
      request({ kind: 'fileTransfer', name, direction, uploadDir }),
  };
}
