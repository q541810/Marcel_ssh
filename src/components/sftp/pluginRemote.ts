import { invoke } from '@tauri-apps/api/core';
import { isDebugSession } from '@/lib/debugServer';
import { newId } from '@/lib/llmRegistry';
import { cancelPendingPluginRequest } from '@/lib/localPlugins';
import { formatInteractionSessionLabel } from '@/lib/privacy';
import type { HostOperation, PluginHost } from '@/lib/pluginHost';
import type { Session, SshTarget } from '@/lib/types';
import { useSettingsStore } from '@/stores/settingsStore';
import type { FileTarget } from './fileActionModel';

type Review = SshTarget & { stamp: string; protected: boolean };

export function remoteFileOperation(operation: HostOperation) {
  return operation === 'files.list' || operation === 'files.mkdir' || operation === 'files.rename';
}

function needsReview(): never {
  throw new Error('请重新确认文件操作目标');
}

/** 两端都由文件管理器传入手选项，插件只提供新名称。确认票据和连接信息只在宿主内流转。 */
export function remoteFileHost(
  session: Session,
  file: FileTarget,
  check: (checkEntry?: boolean) => void,
  changed: (operation: 'files.mkdir' | 'files.rename', name: string) => void,
): Pick<PluginHost, 'prepare' | 'actions'> {
  const actions: PluginHost['actions'] = {};
  const { path, isDir, size } = file;
  // 第一次申请临时授权时也会显示选中项，先挡住无法可靠显示的路径。
  if (session.linuxId || isDebugSession(session.id) || session.sshTarget?.port === 0 ||
      !path.startsWith('/') || /[\p{Cc}\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/u.test(path)) return { actions };
  if (isDir) {
    actions['files.list'] = needsReview;
    actions['files.mkdir'] = needsReview;
  }
  if (path !== '/') actions['files.rename'] = needsReview;

  return {
    actions,
    prepare: async (operation, signal, entry, permit, input = '') => {
      if (!remoteFileOperation(operation)) return;
      if (!actions[operation]) needsReview();
      function ensureActive(checkEntry = true) {
        if (signal.aborted) throw new Error('操作已取消');
        check(checkEntry);
      }
      ensureActive();
      const request = {
        id: entry.pluginId, revision: entry.revision, entry: entry.contribution.id,
        operation, permit, input, sessionId: session.id, requestId: newId(),
        path, isDirectory: isDir, size: isDir ? undefined : size,
      };
      const review = await invoke<Review>('plugin_files_prepare', { request });
      ensureActive();
      const target = session.sshTarget;
      if (target && (review.host !== target.host || review.username !== target.username ||
          review.port !== target.port)) needsReview();
      const address = formatInteractionSessionLabel(review, useSettingsStore.getState().settings.privacyMode ?? false);
      let submitted = false;
      return {
        target: address + (review.protected ? ' · 此操作会更改受保护路径' : ''),
        perform: async (submission) => {
          ensureActive();
          if (submitted || submission.signal !== signal || submission.permit !== permit ||
              submission.entry !== entry || submission.input !== input) needsReview();
          submitted = true;
          const pending = invoke<string>('plugin_files_operation', { request, stamp: review.stamp });
          const cancel = () => cancelPendingPluginRequest(request.requestId, pending);
          signal.addEventListener('abort', cancel, { once: true });
          try {
            const result = await pending;
            // 改名成功后目录可能已经刷新，不再要求旧条目仍在。
            ensureActive(operation !== 'files.rename');
            // 刷新列表或预览会撤销旧文件目标，先通知可信请求队列本次改名已完成。
            if (operation === 'files.rename') submission.onRenamed?.();
            if (operation !== 'files.list') changed(operation, input);
            return result;
          } finally {
            signal.removeEventListener('abort', cancel);
          }
        },
      };
    },
  };
}
