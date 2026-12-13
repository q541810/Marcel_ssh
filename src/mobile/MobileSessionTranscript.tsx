import { useRef, type ComponentProps } from 'react';
import AgentTranscript from '@/components/agent/AgentTranscript';
import { useSessionStore } from '@/stores/sessionStore';

type Props = ComponentProps<typeof AgentTranscript>;

// Each visited session keeps its own virtual list and scroll intent. A hidden
// transcript already suspends its message subscription and rendering work.
function Page({ current }: { current?: Props }) {
  const last = useRef<Props>();
  if (current?.visible || !last.current) last.current = current;
  const props = last.current;
  if (!props) return null;
  return (
    <div className={current ? 'relative flex min-h-0 flex-1 flex-col' : 'hidden'}>
      <AgentTranscript {...props} visible={!!current?.visible} />
    </div>
  );
}

export default function MobileSessionTranscript({
  sessionId,
  ...props
}: Props & { sessionId?: string }) {
  const sessions = useSessionStore((s) => s.sessions);
  if (!sessionId) return <AgentTranscript {...props} />;
  return (
    <>
      {Object.keys(sessions).map((id) => (
        <Page key={id} current={id === sessionId ? props : undefined} />
      ))}
    </>
  );
}
