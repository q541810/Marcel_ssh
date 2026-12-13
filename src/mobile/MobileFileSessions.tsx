import { useSessionStore } from '@/stores/sessionStore';
import { MobileSurfaceVisible } from './ui/MobileSurfaceVisible';
import MobileFilesHost from './MobileFilesHost';

// Parent changes don't remount a visited directory, its scroll position or
// a CodeMirror document. No SFTP request until that tab is actually visited.
export default function MobileFileSessions({ visible }: { visible: boolean }) {
  const sessions = useSessionStore((s) => s.sessions);
  const active = useSessionStore((s) => s.activeSessionId);
  if (!active) return <MobileFilesHost visible={visible} />;
  return (
    <>
      {Object.keys(sessions).map((id) => (
        <MobileSurfaceVisible.Provider key={id} value={visible && id === active}>
          <div className={id === active ? 'h-full min-h-0' : 'hidden'}>
            <MobileFilesHost sessionKey={id} visible={visible && id === active} />
          </div>
        </MobileSurfaceVisible.Provider>
      ))}
    </>
  );
}
