// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { canKeepPluginsAlive } from './mobileBridge';
import { observePluginEnvironment } from './pluginEnvironment';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => {}) }));
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

it('同一份环境信号区分普通后台和明确开启的持续运行，不传递插件参数', () => {
  const visible = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const online = vi.spyOn(navigator, 'onLine', 'get').mockReturnValue(true);
  const background = vi.fn(() => false);
  const stop = observePluginEnvironment(background);
  expect(background).not.toHaveBeenCalled();
  visible.mockReturnValue('hidden');
  document.dispatchEvent(new Event('visibilitychange'));
  expect(invoke).toHaveBeenLastCalledWith('plugin_environment', { foreground: false, keepAlive: false, online: true });
  background.mockReturnValue(true);
  online.mockReturnValue(false);
  window.dispatchEvent(new Event('offline'));
  expect(invoke).toHaveBeenLastCalledWith('plugin_environment', { foreground: false, keepAlive: true, online: false });
  stop();
  window.dispatchEvent(new Event('online'));
  document.dispatchEvent(new Event('visibilitychange'));
  expect(invoke).toHaveBeenCalledTimes(3);
});

it('后台收到原生状态变化即重查保活，不信任事件携带的值、不轮询，卸载后停止重报', () => {
  vi.useFakeTimers();
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
  vi.spyOn(navigator, 'onLine', 'get').mockReturnValue(true);
  const allowed = vi.fn(() => false);
  vi.stubGlobal('AndroidBridge', { hasNotifiableForegroundService: allowed });
  const notify = () => window.dispatchEvent(new CustomEvent('mobile:keep-alive-changed', {
    detail: { keepAlive: true },
  }));
  const stop = observePluginEnvironment(() => canKeepPluginsAlive(true));
  try {
    allowed.mockReturnValue(true);
    notify();
    expect(invoke).toHaveBeenLastCalledWith('plugin_environment', { foreground: false, keepAlive: true, online: true });
    allowed.mockReturnValue(false);
    notify();
    expect(invoke).toHaveBeenLastCalledWith('plugin_environment', { foreground: false, keepAlive: false, online: true });
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    stop();
  }
  notify();
  expect(allowed).toHaveBeenCalledTimes(3);
  expect(invoke).toHaveBeenCalledTimes(3);
});

it('临时服务、只能判断运行状态的旧桥接、查询失败都不能授权插件保活', () => {
  const check = vi.fn(() => true);
  vi.stubGlobal('AndroidBridge', { hasNotifiableForegroundService: check });
  expect(canKeepPluginsAlive(false)).toBe(false);
  expect(check).not.toHaveBeenCalled();
  expect(canKeepPluginsAlive(true)).toBe(true);
  check.mockImplementation(() => { throw new Error('bridge unavailable'); });
  expect(canKeepPluginsAlive(true)).toBe(false);
  vi.stubGlobal('AndroidBridge', { isForegroundServiceRunning: () => true });
  expect(canKeepPluginsAlive(true)).toBe(false);
  vi.stubGlobal('AndroidBridge', undefined);
  expect(canKeepPluginsAlive(true)).toBe(false);
});
