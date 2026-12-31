// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { subscriberCount } from '@/lib/tauriEvent';
import { SettingsActionsProvider } from '@/hooks/SettingsActionsContext';
import { useSettingsStore } from '@/stores/settingsStore';
import { MobileModelSection } from '@/mobile/settings/MobileModelSection';
import { ModelServiceSection } from './ModelServiceSection';
import { SearchRegistryProvider } from './helpers';
import { ChannelCredentialsNotice } from './ChannelCredentialsNotice';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));

const eventName = 'channel-credentials-pending';
const hint = '本机还有凭据未处理完成';
const ipc = vi.mocked(invoke);
let root: Root;
let host: HTMLDivElement;
let emit: (value: boolean) => void;
const unlisten = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  ipc.mockReset();
  unlisten.mockReset();
  vi.mocked(listen).mockReset().mockImplementation(async (event, handler) => {
    if (event === eventName) emit = (payload) => handler({ event, id: 1, payload });
    return unlisten;
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
  expect(subscriberCount(eventName)).toBe(0);
});

describe('本机渠道凭据清理提示', () => {
  it.each(['桌面', '手机'])('%s即使没有渠道也显示未完成提示，处理完立即消失', async (platform) => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    ipc.mockResolvedValueOnce(true);
    await act(async () => root.render(
      <SearchRegistryProvider>
        <SettingsActionsProvider value={{
          settings: useSettingsStore.getInitialState().settings,
          update: vi.fn(), setPreview: vi.fn(), saving: false, saveError: null, validationErrors: [],
          registerValidator: () => () => {}, clearValidationErrors: vi.fn(),
        }}>
          {platform === '手机' ? <MobileModelSection /> : <ModelServiceSection />}
        </SettingsActionsProvider>
      </SearchRegistryProvider>,
    ));
    expect(ipc).toHaveBeenCalledWith('config_channel_credentials_pending');
    expect(host.textContent).toContain('还没有渠道');
    expect(host.textContent).toContain(hint);
    act(() => emit(false));
    expect(host.textContent).not.toContain(hint);
    act(() => emit(true));
    expect(host.textContent).toContain(hint);
  });

  it.each([true, false])('状态事件 %s 不会被晚到的旧查询覆盖', async (value) => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    let finish!: (pending: boolean) => void;
    ipc.mockReturnValueOnce(new Promise<boolean>((resolve) => { finish = resolve; }));
    await act(async () => root.render(<ChannelCredentialsNotice />));
    act(() => emit(value));
    await act(async () => finish(!value));
    expect(host.textContent?.includes(hint)).toBe(value);
  });

  it('先卸载再完成事件注册，不查询初值，不留订阅', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    let registered!: (cleanup: () => void) => void;
    vi.mocked(listen).mockReturnValueOnce(new Promise((resolve) => { registered = resolve; }));
    await act(async () => root.render(<ChannelCredentialsNotice />));
    expect(ipc).not.toHaveBeenCalled();
    act(() => root.render(null));
    await act(async () => registered(unlisten));
    expect(unlisten).toHaveBeenCalledOnce();
    expect(ipc).not.toHaveBeenCalled();
  });

  it('离开设置再进入后，上一轮迟到的查询不会恢复已消失的提示', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    let finish!: (pending: boolean) => void;
    ipc.mockReturnValueOnce(new Promise<boolean>((resolve) => { finish = resolve; })).mockResolvedValueOnce(false);
    await act(async () => root.render(<ChannelCredentialsNotice />));
    act(() => root.render(null));
    expect(unlisten).toHaveBeenCalledOnce();
    await act(async () => root.render(<ChannelCredentialsNotice />));
    await act(async () => finish(true));
    expect(host.textContent).not.toContain(hint);
    expect(subscriberCount(eventName)).toBe(1);
  });

  it('初次查询失败仍能接收状态事件，浏览器预览不注册也不调用后端', async () => {
    await act(async () => root.render(<ChannelCredentialsNotice />));
    expect(ipc).not.toHaveBeenCalled();
    expect(listen).not.toHaveBeenCalled();
    act(() => root.render(null));
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    ipc.mockRejectedValueOnce({ kind: 'Io', message: '模拟失败' });
    await act(async () => root.render(<ChannelCredentialsNotice />));
    act(() => emit(true));
    expect(host.textContent).toContain(hint);
  });
});
