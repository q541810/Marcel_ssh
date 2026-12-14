// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { requestNotificationPermission } from '@/lib/mobileBridge';
import { MobileBackgroundSection } from './MobileBackgroundSection';

const update = vi.hoisted(() => vi.fn());
vi.mock('@/hooks/SettingsActionsContext', () => ({
  useSettingsActions: () => ({
    settings: { mobileBackgroundSettings: { keepAliveEnabled: false } },
    update,
  }),
}));

const request = vi.fn();
const start = vi.fn();
const granted = vi.fn();
let root: Root;
let container: HTMLDivElement;
let toggle: HTMLButtonElement;

beforeEach(async () => {
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.resetAllMocks();
  granted.mockReturnValue(false);
  window.AndroidBridge = {
    requestNotificationPermission: request,
    startForegroundService: start,
    isNotificationPermissionGranted: granted,
  } as unknown as typeof window.AndroidBridge;
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root.render(<MobileBackgroundSection />));
  toggle = container.querySelector<HTMLButtonElement>('[role="switch"]')!;
});

afterEach(async () => {
  act(() => root.unmount());
  await vi.runOnlyPendingTimersAsync();
  delete window.AndroidBridge;
  container.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

async function result(value: boolean) {
  granted.mockReturnValue(value);
  await act(async () => window.__marcelNotificationPermissionResult!(value));
}

it('拒绝后重试跨过旧超时仍可批准，旧回调不能截走结果', async () => {
  await act(async () => toggle.click());
  const oldCallback = window.__marcelNotificationPermissionResult!;
  vi.advanceTimersByTime(1000);
  await result(false);
  expect(toggle.disabled).toBe(false);
  expect(vi.getTimerCount()).toBe(0);
  expect(container.textContent).toContain('未获得通知权限');

  vi.advanceTimersByTime(7000);
  await act(async () => toggle.click());
  vi.advanceTimersByTime(3000);
  await act(async () => oldCallback(false));
  expect(toggle.disabled).toBe(true);
  expect(request).toHaveBeenCalledTimes(2);
  await result(true);
  expect(start).toHaveBeenCalledTimes(1);
  expect(update).toHaveBeenCalledWith({ mobileBackgroundSettings: { keepAliveEnabled: true } });
  expect(toggle.disabled).toBe(false);
  expect(container.textContent).not.toContain('正在请求权限');
  expect(window.__marcelNotificationPermissionResult).toBeUndefined();
  expect(vi.getTimerCount()).toBe(0);
});

it('并发申请共用一次原生请求，两个调用方都得到结果', async () => {
  const other = requestNotificationPermission();
  await act(async () => { toggle.click(); toggle.click(); });
  expect(request).toHaveBeenCalledTimes(1);
  await result(true);
  await expect(other).resolves.toBe(true);
  expect(start).toHaveBeenCalledTimes(1);
  expect(update).toHaveBeenCalledTimes(1);
});

it('真实超时恢复按钮，迟到的无编号回调不能误批新请求', async () => {
  await act(async () => toggle.click());
  await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
  expect(toggle.disabled).toBe(false);
  expect(start).not.toHaveBeenCalled();
  await act(async () => toggle.click());
  await act(async () => window.__marcelNotificationPermissionResult!(true));
  expect(toggle.disabled).toBe(true);
  expect(start).not.toHaveBeenCalled();
  await result(true);
  expect(toggle.disabled).toBe(false);
  expect(start).toHaveBeenCalledTimes(1);
});

it('没有回调时按已授予的系统状态结束；旧页面不再启动服务', async () => {
  await act(async () => toggle.click());
  granted.mockReturnValue(true);
  await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
  expect(toggle.disabled).toBe(false);
  expect(start).toHaveBeenCalledTimes(1);

  granted.mockReturnValue(false);
  await act(async () => toggle.click());
  await act(async () => root.render(null));
  await result(true);
  expect(start).toHaveBeenCalledTimes(1);
});

it('桥接同步异常后没有残留超时，并可同步回调重试', async () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  try {
    request.mockImplementationOnce(() => { throw new Error('bridge unavailable'); });
    await act(async () => toggle.click());
    expect(toggle.disabled).toBe(false);
    expect(start).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
    request.mockImplementationOnce(() => window.__marcelNotificationPermissionResult!(true));
    await act(async () => toggle.click());
    expect(start).toHaveBeenCalledTimes(1);
    expect(toggle.disabled).toBe(false);
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    warn.mockRestore();
  }
});
