import { invoke } from '@tauri-apps/api/core';

/** 网络事件只表示系统连通性变化，不探测外部站点，也不暴露网络标识。 */
export function observePluginEnvironment(allowBackground: () => boolean) {
  function report() {
    const foreground = document.visibilityState === 'visible';
    const keepAlive = !foreground && allowBackground();
    void invoke('plugin_environment', { foreground, keepAlive, online: navigator.onLine }).catch(() => {});
  }
  report();
  document.addEventListener('visibilitychange', report);
  window.addEventListener('online', report);
  window.addEventListener('offline', report);
  window.addEventListener('mobile:foreground', report);
  window.addEventListener('mobile:keep-alive-changed', report);
  return () => {
    document.removeEventListener('visibilitychange', report);
    window.removeEventListener('online', report);
    window.removeEventListener('offline', report);
    window.removeEventListener('mobile:foreground', report);
    window.removeEventListener('mobile:keep-alive-changed', report);
  };
}
