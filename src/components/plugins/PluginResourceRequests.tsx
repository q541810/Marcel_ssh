import { useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { ShieldCheck } from 'lucide-react';
import Button from '@/components/ui/Button';
import { watchResourceRequests, type ResourceList, type ResourceRequest } from '@/lib/pluginResources';
import { useInteractionOpen } from '@/hooks/useInteractionMinimized';
import { hostPreview, HostPrompts, HostPromptVisible } from './pluginUiRuntime';
import { PluginResourcePrompt } from './PluginResourcePrompt';

/** 被动入口与服务请求共用一个底部区域。隐藏服务入口不能卸载它，否则会取消待审服务。 */
export function PluginResourceRequests({ mobile, children }: { mobile: boolean; children: ReactNode }) {
  const prompts = useContext(HostPrompts);
  const promptOpen = useContext(HostPromptVisible);
  const interacting = useInteractionOpen();
  const blocked = promptOpen || interacting;
  const observer = useRef<ReturnType<typeof watchResourceRequests> | null>(null);
  const [state, setState] = useState<ResourceList<ResourceRequest>>({ items: [], checking: true, failed: false });
  const [review, setReview] = useState<ResourceRequest>();
  useEffect(() => {
    if (!prompts) return;
    const handle = watchResourceRequests(setState, () => prompts.notify({
      plugin: '联网申请', text: '未能确认处理结果。申请可能已过期，请核对「本机插件」中的联网授权。',
    }));
    observer.current = handle;
    return () => {
      observer.current = null;
      handle.dispose();
    };
  }, [prompts]);
  const item = state.items[0];
  const showing = !blocked && review && item === review;
  useEffect(() => {
    if (blocked || review !== item) setReview(undefined);
  }, [blocked, review, item]);

  return (
    <>
      <div className="pointer-events-none fixed inset-x-3 bottom-[max(4.5rem,calc(var(--ime-bottom,0px)+1rem))] z-[70] mx-auto max-h-[calc(100dvh-var(--safe-top)-max(4.5rem,var(--ime-bottom,0px)+1rem))] max-w-lg space-y-2 overflow-y-auto text-fg [&>[data-plugin-ui-inline]]:static">
        <HostPromptVisible.Provider value={blocked || !!showing}>{children}</HostPromptVisible.Provider>
        {!blocked && (item || state.failed) && (
          <section data-plugin-ui-inline="" hidden={!!showing} aria-label="插件联网申请"
            className="pointer-events-auto rounded-xl surface-glass p-3 text-body">
            <div className="flex flex-wrap items-center gap-3">
              <div className="flex min-w-0 flex-1 basis-36 items-center gap-2" role="status">
                <ShieldCheck size={16} aria-hidden className="shrink-0 text-indigo-400" />
                {item ? (
                  <div className="min-w-0">
                    <p className="text-meta text-fg-secondary">插件申请联网{state.items.length > 1 && ` · 共 ${state.items.length} 项`}</p>
                    <p className="truncate"><bdi>{hostPreview(item.pluginName)}</bdi></p>
                  </div>
                ) : '未能读取插件联网申请'}
              </div>
              <Button type="button" data-plugin-resource-entry="" className="hit-area" variant="secondary" disabled={state.checking}
                onClick={() => item ? setReview(item) : void observer.current?.refresh()}>
                {item ? '查看申请' : '重新读取'}
              </Button>
            </div>
          </section>
        )}
      </div>
      {showing && (
        <PluginResourcePrompt mobile={mobile} item={item} checking={state.checking}
          close={() => setReview(undefined)} reply={(decision) => { void observer.current?.reply(item, decision); }} />
      )}
    </>
  );
}
