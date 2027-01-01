import { useEffect, useRef, useState } from 'react';
import Button from '@/components/ui/Button';
import { subscribePluginChanges, type InstalledPlugin } from '@/lib/localPlugins';
import { canQueryPluginQuota, queryPluginQuota, type PluginQuota } from '@/lib/pluginQuota';
import { usePluginRequest } from './usePluginRequest';

const amount = (value: number) => value.toLocaleString(undefined, { maximumSignificantDigits: 17 });

function QuotaValue({ value }: { value: PluginQuota }) {
  return (
    <>
      <p className="text-body text-fg tabular-nums">
        剩余 {amount(value.remaining)}
        {value.limit != null && <> / {amount(value.limit)}</>}
        {value.unit && <> <bdi>{value.unit}</bdi></>}
      </p>
      {value.resetsAt && <p>重置时间 {new Date(value.resetsAt).toLocaleString()}</p>}
    </>
  );
}

/** 随当前账号行挂载。退出设置、切换账号、撤权或换包时丢弃结果，同时取消在途查询。 */
export function PluginAccountQuota({ plugin, accountId }: { plugin: InstalledPlugin; accountId: string }) {
  const [quota, setQuota] = useState<PluginQuota | null>(null);
  const [conflict, setConflict] = useState(false);
  const [cancelled, setCancelled] = useState(false);
  const request = usePluginRequest(() => setConflict(true), !conflict);
  const ignore = useRef(false);
  const { id } = plugin.manifest;
  const { revision } = plugin;

  useEffect(() => subscribePluginChanges((items) => {
    const latest = items?.find((item) => item.manifest.id === id);
    if (latest?.revision === revision && canQueryPluginQuota(latest, accountId)) return;
    ignore.current = true;
    setQuota(null);
    // 没有附带清单的通知也可能来自无关操作。下一次点击时由宿主核对当前修订。
    if (items) setConflict(true);
  }), [id, revision, accountId]);

  const run = () => {
    ignore.current = false;
    setQuota(null);
    setCancelled(false);
    void request.run(
      (requestId) => queryPluginQuota(plugin, accountId, requestId),
      (value) => { if (!ignore.current) setQuota(value); },
    );
  };
  const cancel = () => {
    ignore.current = true;
    setCancelled(true);
    request.cancel();
  };

  return (
    <div className="flex w-full flex-wrap items-center justify-end gap-2">
      <div className="mr-auto min-w-0 flex-1 basis-32 wrap-anywhere text-meta text-fg-secondary" role="status">
        {conflict ? '账号或插件已更改，请返回插件列表刷新。'
          : request.feedback?.error ? <span className="text-red-500">{request.feedback.message}</span>
          : request.busy ? '正在查询额度…'
          : cancelled || request.feedback ? '已取消查询'
          : quota ? <QuotaValue value={quota} />
          : '额度由插件提供'}
      </div>
      {!conflict && (
        <Button
          size="sm" variant="secondary" className="hit-area"
          disabled={request.cancelling} onClick={request.busy ? cancel : run}
        >
          {request.cancelling ? '正在取消…' : request.busy ? '取消查询'
            : quota ? '刷新额度' : request.feedback?.error ? '重新查询' : '查询额度'}
        </Button>
      )}
    </div>
  );
}
