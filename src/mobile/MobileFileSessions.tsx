import { memo, useCallback, useEffect } from 'react';
import { useSessionStore } from '@/stores/sessionStore';
import { useFileNavStore } from '@/stores/fileNavStore';
import { MobileSurfaceVisible } from './ui/MobileSurfaceVisible';
import MobileFilesHost from './MobileFilesHost';
import { useMobileSessions } from './mobileSessions';

// 只把随当前会话变化的「位置」回调交给可见页。其余页保留编辑器和各自的订阅，
// 切换终端会话时无需逐个重绘已浏览的目录。
const FileSession = memo(MobileFilesHost);

// Parent changes don't remount a visited directory, its scroll position or
// a CodeMirror document. No SFTP request until that tab is actually visited.
export default function MobileFileSessions({ visible }: { visible: boolean }) {
  const sessions = useSessionStore((s) => s.sessions);
  const active = useSessionStore((s) => s.activeSessionId);
  // 查看另一处的文件不改变终端/Agent。明确换会话、从对话定位时仍服从原来的导航。
  const view = useMobileSessions((s) => s.fileView);
  const pending = useFileNavStore((s) => !!active && !!s.pending[active]);
  const overridden =
    !!view && view.owner === active && !pending && sessions[view.target]?.status === 'connected';
  const shown = overridden ? view.target : active;
  useEffect(() => {
    if (view && !overridden) useMobileSessions.setState({ fileView: undefined });
  }, [view, overridden]);
  const browse = useCallback(
    (target: string) => {
      useMobileSessions.setState({
        fileView: active && target !== active ? { owner: active, target } : undefined,
      });
    },
    [active],
  );
  if (!active) return <MobileFilesHost visible={visible} />;
  return (
    <>
      {Object.keys(sessions).map((id) => (
        <MobileSurfaceVisible.Provider key={id} value={visible && id === shown}>
          <div className={id === shown ? 'h-full min-h-0' : 'hidden'}>
            <FileSession
              sessionKey={id}
              visible={visible && id === shown}
              onFileSession={visible && id === shown ? browse : undefined}
              returnToSession={id === shown && overridden ? active : undefined}
            />
          </div>
        </MobileSurfaceVisible.Provider>
      ))}
    </>
  );
}
