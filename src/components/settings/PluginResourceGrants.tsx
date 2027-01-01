import { useEffect, useRef, useState } from 'react';
import Button from '@/components/ui/Button';
import { hostPreview } from '@/components/plugins/pluginUiRuntime';
import {
  revokeResourceGrant, watchResourceGrants, type ResourceGrant, type ResourceList,
} from '@/lib/pluginResources';

interface Props {
  id: string;
  revision: string;
  disabled: boolean;
}

/** 每次更换修订或账号都由插件行重挂。旧清单和撤销回执不能流入另一个账号。 */
export function PluginResourceGrants({ id, revision, disabled }: Props) {
  const observer = useRef<ReturnType<typeof watchResourceGrants> | null>(null);
  const sending = useRef(false);
  const [pending, setPending] = useState<string>();
  const [error, setError] = useState('');
  const [state, setState] = useState<ResourceList<ResourceGrant>>({ items: [], checking: true, failed: false });
  useEffect(() => {
    const handle = watchResourceGrants(id, revision, setState);
    observer.current = handle;
    return () => {
      observer.current = null;
      handle.dispose();
    };
  }, [id, revision]);

  async function revoke({ token }: ResourceGrant) {
    const handle = observer.current;
    if (disabled || sending.current || !handle?.current()) return;
    sending.current = true;
    setPending(token);
    setError('');
    try {
      await revokeResourceGrant(id, revision, token);
    } catch {
      if (observer.current === handle) setError('未能确认撤销结果。请核对列表，若仍有授权可再次撤销。');
    } finally {
      if (observer.current === handle) {
        sending.current = false;
        setPending(undefined);
        void handle.refresh();
      }
    }
  }

  return (
    <section aria-label={`联网授权 · ${id}`} aria-busy={state.checking || !!pending}
      className="min-w-0 basis-full space-y-2.5 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary wrap-anywhere">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p><span className="font-medium text-fg">联网授权</span> · <bdi dir="ltr">{hostPreview(id)}</bdi></p>
        {state.failed && (
          <Button type="button" size="sm" className="hit-area" variant="secondary" disabled={disabled || !!pending}
            onClick={() => { setError(''); void observer.current?.refresh(); }}>重新读取</Button>
        )}
      </div>
      {state.failed ? (
        <p role="alert" className="text-red-500">未能读取联网授权，请重试或刷新插件列表。</p>
      ) : state.items.length ? (
        <>
          <p>仅限本机、当前修订和当前账号，应用退出即失效。每项仅允许所列方法，可访问该站点下的任意路径。</p>
          <ul className="space-y-3">
            {state.items.map((grant) => (
              <li key={grant.token} className="flex flex-wrap items-center justify-end gap-3">
                <span dir="ltr" className="min-w-0 flex-1 basis-40 font-mono text-fg">
                  <bdi>{hostPreview(grant.method)}</bdi>{' '}<bdi>{hostPreview(grant.origin)}</bdi>
                </span>
                <Button type="button" variant="secondary" size="sm" className="hit-area"
                  aria-label={`撤销联网授权 · ${hostPreview(grant.method)} ${hostPreview(grant.origin)}`}
                  loading={pending === grant.token} disabled={disabled || state.checking || !!pending}
                  onClick={() => { void revoke(grant); }}>撤销</Button>
              </li>
            ))}
          </ul>
        </>
      ) : (
        <p role="status">{state.checking ? '正在读取联网授权…' : '当前没有临时授权。插件可以申请联网，需经你同意。'}</p>
      )}
      {error && !state.failed && <p role="alert" className="text-red-500">{error}</p>}
    </section>
  );
}
