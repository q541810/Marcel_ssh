import { useEffect } from 'react';
import { useSettingsStore } from '@/stores/settingsStore';
import { applyUiFontFamily } from '@/lib/uiFont';

/**
 * 界面字体的运行时挂载点：订阅设置里的 uiFontFamily，变化时把字体栈写到 <html> 的
 * `--font-sans` 上（桌面与移动端 App 根各挂一次）。
 *
 * 认 store.preview 里的 uiFontFamily（设置页「免保存」通道的实时预览），预览优先。
 * 启动第一帧的兜底在 main.tsx 的 initUiFontEarly（读 localStorage 缓存，避免用户选的
 * 字体被默认栈闪一帧）。设置加载完成前不应用——store 里此时是默认值，应用它会把缓存的
 * 字体盖成默认、加载完再切回来。
 */
export function useUiFont(): void {
  const uiFontFamily = useSettingsStore((s) => s.settings.uiFontFamily);
  const previewFont = useSettingsStore((s) => s.preview?.uiFontFamily);
  const loaded = useSettingsStore((s) => s.loaded);
  const current = previewFont ?? uiFontFamily;

  useEffect(() => {
    if (!loaded) return;
    applyUiFontFamily(current);
  }, [current, loaded]);
}
