// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import type { InstalledPlugin, PluginManifest } from '@/lib/localPlugins';
import { modelPlugin, multiModelPlugin } from '@/lib/modelPlugin.test-fixture';
import { PluginDialog } from './PluginDialog';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const ipc = vi.mocked(invoke);
let plugin: InstalledPlugin;
let manifest: PluginManifest;
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  plugin = modelPlugin();
  manifest = plugin.manifest;
  manifest.api = '^2.14';
  manifest.runtime = 'javascript';
  manifest.modelProvider = null;
  manifest.services = { settings: [], routes: [] };
  manifest.permissions = { required: [], optional: [] };
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  ipc.mockResolvedValue(plugin);
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function render(mobile: boolean, installed: InstalledPlugin[] = []) {
  const preview = { current: null, digest: plugin.digest, downgrade: false, manifest };
  await act(async () => root.render(
    <PluginDialog
      open view={{ kind: 'install', path: 'example.zip', preview }} installed={installed}
      Sheet={mobile ? MobileSheet : Modal} Picker={mobile ? MobileSelect : Select} keepAlive={mobile}
      platform={mobile ? 'android' : 'windows'} onClose={vi.fn()} onReplace={vi.fn()}
      onServiceChange={vi.fn()} onChanged={vi.fn()} onConflict={vi.fn()}
    />,
  ));
}

const text = () => document.body.textContent;
const install = () => [...document.querySelectorAll('button')].find((button) => button.textContent === '安装并启用')!;
const grant = (label: string) => document.querySelector<HTMLButtonElement>(`[role=switch][aria-label="${label}"]`);

describe.each([false, true])('2.14 安装前检查（手机 %s）', (mobile) => {
  it('执行外部代码是必需权限，联网要另行勾选，提交时不带任何目标授权', async () => {
    manifest.runtimeFeatures = ['js.external'];
    manifest.permissions = { required: ['code.execute'], optional: ['network.request'] };
    manifest.services!.resources = ['network'];
    await render(mobile);
    expect(text()).toContain('JavaScript 外部代码（js.external）');
    expect(text()).toContain('外部代码不会自动继承权限');
    expect(grant('运行外部 JavaScript 代码')).toBeNull();
    expect(text()).toContain('只允许申请，不代表已获准联网');
    expect(text()).toContain('同一来源和方法下的所有路径');
    expect(text()).toContain('允许到应用进程退出');
    expect(text()).toContain('不会自动携带插件账号或渠道密钥');
    const toggle = grant('申请按需联网')!;
    expect(toggle.getAttribute('aria-checked')).toBe('false');
    await act(async () => toggle.click());
    expect(toggle.getAttribute('aria-checked')).toBe('true');
    expect(ipc).not.toHaveBeenCalled();
    await act(async () => install().click());
    expect(ipc).toHaveBeenCalledOnce();
    expect(ipc).toHaveBeenCalledWith('plugin_install', expect.objectContaining({ grants: ['code.execute', 'network.request'] }));
  });

  it('旧清单的预留权限不会变成可选开关，也不影响安装', async () => {
    manifest.api = '^2.9';
    manifest.runtimeFeatures = ['js.compat'];
    manifest.permissions.optional.push('code.execute', 'network.request');
    await render(mobile);
    expect(document.querySelectorAll('[role=switch]')).toHaveLength(0);
    expect(text()).toContain('当前版本不支持');
    expect(text()).not.toMatch(/外部代码|申请按需联网/);
    expect(install().disabled).toBe(false);
  });

  it('外部代码不能仅预留可选权限，也不能在非 JavaScript 运行时获准', async () => {
    manifest.runtimeFeatures = ['js.external'];
    manifest.permissions.optional.push('code.execute');
    await render(mobile);
    expect(text()).toContain('必需权限 code.execute');
    expect(install().disabled).toBe(true);
    manifest.permissions = { required: ['code.execute'], optional: [] };
    manifest.runtime = 'wasm32-wasip1';
    await render(mobile);
    expect(install().disabled).toBe(true);
    expect(text()).not.toContain('不支持这个版本必需的界面扩展');
    expect(ipc).not.toHaveBeenCalled();
  });

  it('按需模型没有固定地址，不能借用可选联网权限或缺失的资源声明', async () => {
    const provider = multiModelPlugin().manifest.services!.modelProviders![0];
    manifest.services!.modelProviders = [{ ...provider, route: '$network' }];
    manifest.permissions = { required: ['model.provider', 'network.request'], optional: [] };
    await render(mobile);
    expect(install().disabled).toBe(true);
    expect(text()).toContain('按需模型渠道须声明 network 资源');
    manifest.services!.resources = ['network'];
    manifest.permissions = { required: ['model.provider'], optional: ['network.request'] };
    await render(mobile);
    expect(install().disabled).toBe(true);
    manifest.permissions = { required: ['model.provider', 'network.request'], optional: [] };
    await render(mobile);
    expect(install().disabled).toBe(false);
    expect(text()).toContain('以下模型渠道没有固定地址');
    expect(text()).toContain('团队（team）');
    expect(text()).not.toMatch(/请逐项确认下方的模型服务地址|network:\$network|设置密钥/);
    expect(ipc).not.toHaveBeenCalled();
  });

  it('混合模型按各自的传输方式披露，不替换原有账号路由', async () => {
    manifest = multiModelPlugin().manifest;
    manifest.api = '^2.14';
    manifest.services!.resources = ['network'];
    manifest.permissions.required.push('network.request');
    manifest.services!.modelProviders![1].route = '$network';
    await render(mobile);
    expect(text()).toContain('以下模型渠道没有固定地址');
    expect(text()).toContain('公共（public）');
    expect(text()).toContain('可作为模型渠道接收对话和工具信息 · 团队（team）');
    expect(text()).toContain('https://work.example.com/chat');
    expect(text()).toContain('POST · 使用当前账号');
    expect(install().disabled).toBe(false);
  });

  it('安装环绕处理方时要求同名且同模式的发起方，不把普通事件当作匹配', async () => {
    const point = { id: 'text.review', name: '复核', version: '1.0.0' };
    manifest.permissions.required.push('respond:text.review');
    manifest.services!.subscribes = [{ ...point, version: '^1', dispatch: 'around', op: 1 }];
    const sender = modelPlugin('other.sender');
    sender.manifest.services = { routes: [], settings: [], publishes: [point] };
    await render(mobile, [sender]);
    expect(text()).toContain('缺少支持环绕调用的发起方');
    sender.manifest.services.publishes = [{ ...point, dispatch: 'around' }];
    await render(mobile, [sender]);
    expect(text()).toContain('核对双方授权并选择发起方');
    expect(text()).toContain('读取和改写输入与结果');
    expect(text()).not.toContain('缺少支持环绕调用的发起方');
    expect(ipc).not.toHaveBeenCalled();
  });
});
