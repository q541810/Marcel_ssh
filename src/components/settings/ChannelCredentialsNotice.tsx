import { useEffect, useState } from 'react';
import { channelCredentialsPending } from '@/lib/tauri';
import { subscribeTauriEvent, waitForTauriSubscription } from '@/lib/tauriEvent';

const eventName = 'channel-credentials-pending';

/** 未完成的清理可能属于已删除的最后一个渠道，因此提示独立于渠道列表。 */
export function ChannelCredentialsNotice() {
  const [pending, setPending] = useState(false);
  useEffect(() => {
    if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
    let active = true;
    let received = false;
    const unsubscribe = subscribeTauriEvent<boolean>(eventName, (value) => {
      if (!active || typeof value !== 'boolean') return;
      received = true;
      setPending(value);
    });
    // 先确保监听注册完成再读初值。期间的任何状态事件都比旧快照优先。
    void waitForTauriSubscription(eventName).then(async () => {
      if (!active || received) return;
      const value = await channelCredentialsPending();
      if (active && !received && typeof value === 'boolean') setPending(value);
    }).catch(() => {
      // 初值不可用时继续接收事件，不能推断为清理完成。
    });
    return () => {
      active = false;
      unsubscribe();
    };
  }, []);

  if (!pending) return null;
  return (
    <p role="status" className="mb-3 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-meta text-amber-500">
      本机还有凭据未处理完成，应用会自动重试。若提示一直存在，请检查设备的密钥存储。
    </p>
  );
}
