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
import { PluginDialog, type PluginView } from './PluginDialog';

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

async function render(mobile: boolean, installed: InstalledPlugin[] = [], view?: PluginView, open = true) {
  const preview = { current: null, digest: plugin.digest, downgrade: false, manifest };
  await act(async () => root.render(
    <PluginDialog
      open={open} view={view ?? { kind: 'install', path: 'example.zip', preview }} installed={installed}
      Sheet={mobile ? MobileSheet : Modal} Picker={mobile ? MobileSelect : Select} keepAlive={mobile}
      platform={mobile ? 'android' : 'windows'} onClose={vi.fn()} onReplace={vi.fn()}
      onServiceChange={vi.fn()} onChanged={vi.fn()} onConflict={vi.fn()}
    />,
  ));
}

const text = () => document.body.textContent;
const install = () => [...document.querySelectorAll('button')].find((button) => button.textContent === '安装并启用')!;
const grant = (label: string) => document.querySelector<HTMLButtonElement>(`[role=switch][aria-label="${label}"]`);

describe.each([false, true])('换包前复核（手机 %s）', (mobile) => {
  function replacement(): Extract<PluginView, { kind: 'install' }> {
    plugin.grants = ['storage.local'];
    manifest.permissions.required = ['storage.local'];
    manifest.actions = [{ id: 'show', name: '查看', op: 1 }];
    const next = structuredClone(manifest);
    next.api = '^2.15';
    next.version = '2.0.0';
    next.services!.migration = { from: '^1.0', op: 2, keys: ['theme'], settings: ['view'] };
    return {
      kind: 'install', path: 'fixture.zip',
      preview: { current: plugin, digest: 'a'.repeat(64), downgrade: false, manifest: next, migrationCompatible: true },
    };
  }

  it('首次安装、原包、转换包、不同标识、旧版不可用或无授权时不提供迁移', async () => {
    const { preview, ...view } = replacement();
    const imported = {
      adapterId: 'demo.adapter', adapterName: '转换器', adapterVersion: '1.0.0',
      format: 'source', sourceId: 'demo.source', sourceDigest: 'c'.repeat(64),
    };
    for (const variant of [
      { ...preview, current: null },
      { ...preview, digest: plugin.digest },
      { ...preview, manifest: { ...preview.manifest, imported } },
      { ...preview, current: { ...plugin, manifest: { ...manifest, imported } } },
      { ...preview, current: { ...plugin, manifest: { ...manifest, id: 'different.id' } } },
      { ...preview, current: { ...plugin, enabled: false } },
      { ...preview, current: { ...plugin, problem: '无法加载' } },
      { ...preview, current: { ...plugin, needsRegrant: true } },
      { ...preview, current: { ...plugin, grants: [] } },
    ]) {
      await render(mobile, [plugin], { ...view, preview: variant });
      expect(grant('迁移旧版数据')).toBeNull();
    }
    await render(mobile, [plugin], { ...view, preview, importer: { id: imported.adapterId, revision: 'a', format: imported.format } });
    expect(grant('迁移旧版数据')).toBeNull();
    await render(mobile, [plugin], { ...view, preview });
    expect(grant('迁移旧版数据')?.getAttribute('aria-checked')).toBe('false');
    expect(ipc).not.toHaveBeenCalled();
  });

  it.each([false, undefined])('旧版本不兼容或未确认兼容（%s）时只能普通替换', async (migrationCompatible) => {
    const view = replacement();
    if (migrationCompatible === false) manifest.version = '0.9.0';
    await render(mobile, [plugin], { ...view, preview: { ...view.preview, migrationCompatible } });
    expect(grant('迁移旧版数据')).toBeNull();
    const replace = [...document.querySelectorAll('button')].find((item) => item.textContent === '替换并启用')!;
    await act(async () => replace.click());
    expect(ipc).toHaveBeenCalledWith('plugin_install', {
      path: view.path, digest: view.preview.digest, expectedRevision: plugin.revision,
      grants: ['storage.local'], requestId: expect.any(String),
    });
  });

  it('只把预览中匹配的内置能力列为可选提供方，不替用户连接或匹配同名事件', async () => {
    const id = 'marcel.editor.save';
    manifest.api = '^2.15';
    manifest.actions = [{ id: 'show', name: '查看', op: 1 }];
    manifest.permissions.required = ['require:' + id];
    manifest.services!.requires = [{ id, name: '编辑器保存', version: '^1' }];
    const preview = { current: null, digest: plugin.digest, downgrade: false, manifest, nativeProvides: [id] };
    const view = { kind: 'install' as const, path: 'fixture.zip', preview };
    await render(mobile, [], view);
    expect(text()).toContain('在「插件协作」中选择「Marcel 内置实现」并确认');
    expect(text()).not.toContain('缺少提供方');
    manifest.permissions.required.push('subscribe:' + id);
    manifest.services!.subscribes = [{ id, name: '同名事件', version: '^1', op: 2 }];
    await render(mobile, [], view);
    expect(text()).toContain('必需项「同名事件 · ^1」缺少提供方');
    manifest.services!.requires[0].version = '^2';
    await render(mobile, [], { ...view, preview: { ...preview, nativeProvides: [] } });
    expect(text()).toContain('必需项「编辑器保存 · ^2」缺少提供方');
    expect(text()).not.toContain('Marcel 内置实现');
    expect(ipc).not.toHaveBeenCalled();
  });

  it('重开、切换新包和旧包修订均丢弃上次待确认的迁移', async () => {
    const view = replacement();
    const select = async () => {
      const toggle = grant('迁移旧版数据')!;
      expect(toggle.getAttribute('aria-checked')).toBe('false');
      await act(async () => toggle.click());
      const replace = [...document.querySelectorAll('button')].find((item) => item.textContent === '替换并启用')!;
      await act(async () => replace.click());
      expect(text()).toContain('确认迁移并替换');
    };
    await render(mobile, [plugin], view);
    await select();
    await render(mobile, [plugin], view, false);
    await render(mobile, [plugin], view);
    await select();
    const next = { ...view, preview: { ...view.preview, digest: 'd'.repeat(64) } };
    await render(mobile, [plugin], next);
    await select();
    const changed = { ...plugin, revision: 'two' };
    await render(mobile, [changed], { ...next, preview: { ...next.preview, current: changed } });
    expect(grant('迁移旧版数据')?.getAttribute('aria-checked')).toBe('false');
    expect(text()).not.toContain('确认迁移并替换');
    expect(ipc).not.toHaveBeenCalled();
  });

  it('只向主动更新目录的插件披露额外范围，仍需用户审核并另行授权联网', async () => {
    manifest.permissions.required = ['model.provider', 'network.request'];
    manifest.permissions.optional = ['catalog.publish'];
    manifest.services!.resources = ['network'];
    manifest.services!.catalog = { op: 1 };
    await render(mobile);
    expect(text()).toContain('手动刷新');
    expect(text()).not.toMatch(/主动请求更新目录|动态组件|\$network/);
    manifest.services!.catalog = { op: 1, live: true, models: true };
    await render(mobile);
    expect(text()).toContain('主动请求更新目录');
    expect(text()).toContain('动态组件');
    expect(text()).toContain('$network');
    expect(text()).toContain('审核通过后才生效');
    expect(text()).toContain('联网需另行授权');
    expect(text()).not.toContain('请逐项确认下方的模型服务地址');
    expect(ipc).not.toHaveBeenCalled();
  });
});

describe.each([false, true])('2.16 授权与兼容（手机 %s）', (mobile) => {
  const network = 'network.request';
  const credentials = 'credentials.local';
  const headers = 'network.responseHeaders';
  const engine = 'hook:agentEngine';
  const results = 'engine.toolResults';
  const parent = '对话组合 · 接管任务流程';
  const receive = '任务引擎 · 接收指定工具的公开结果';
  const reserved = [credentials, headers, results, 'invoke:objects.current', 'invoke:objects.list',
    'invoke:objects.open', 'invoke:objects.create', 'invoke:task.context'];

  beforeEach(() => {
    manifest.api = '^2.16';
    manifest.actions = [{ id: 'echo', name: '测试', op: 1 }];
    plugin.grants = [];
    plugin.services = { settings: {}, accounts: [], activeAccount: null, hasData: false };
  });

  it('响应头、凭据和联网逐项获准，不把访问目标或账号授权合并进去', async () => {
    manifest.services!.resources = ['responseHeaders', 'credentials', 'network'];
    manifest.permissions.optional = [headers, credentials, network];
    await render(mobile);
    const allow = grant('申请按需联网')!;
    const read = grant('读取指定的网络响应头')!;
    const store = grant('管理插件的本机凭据')!;
    for (const toggle of [read, store, allow]) expect(toggle.getAttribute('aria-checked')).toBe('false');
    for (const hint of ['按名称读取', 'Set-Cookie', '另行授权并选用账号', '明文', '不能读取应用的模型密钥']) {
      expect(text()).toContain(hint);
    }
    await act(async () => allow.click());
    expect(read.getAttribute('aria-checked')).toBe('false');
    await act(async () => read.click());
    expect(store.getAttribute('aria-checked')).toBe('false');
    await act(async () => store.click());
    expect(ipc).not.toHaveBeenCalled();
    await act(async () => install().click());
    expect(ipc).toHaveBeenCalledWith('plugin_install', expect.objectContaining({ grants: [network, headers, credentials] }));
  });

  it('可单独授予凭据，不触发联网申请', async () => {
    manifest.services!.resources = ['credentials'];
    manifest.permissions = { required: [credentials], optional: [headers, network] };
    await render(mobile);
    expect(text()).toContain('管理插件的本机凭据');
    expect(text()).not.toContain('申请按需联网');
    expect(text()).not.toContain('读取指定的网络响应头');
    expect(install().disabled).toBe(false);
    await act(async () => install().click());
    expect(ipc).toHaveBeenCalledWith('plugin_install', expect.objectContaining({ grants: [credentials] }));
  });

  it('独立引擎任务无需模型，接收指定公开结果需提供方同意，关闭引擎时同步撤销结果授权', async () => {
    manifest.services!.hooks = [{ event: 'agentEngine', op: 2 }];
    manifest.services!.independentEngine = true;
    manifest.services!.engineTools = ['plugin:demo.reader:read', 'job_list'];
    manifest.permissions.optional = [results, engine];
    await render(mobile);
    for (const hint of ['无需配置应用模型', '不会自动回退到模型', '提供方也须允许分享', 'plugin:demo.reader:read、job_list']) {
      expect(text()).toContain(hint);
    }
    const takeOver = grant(parent)!;
    const receiveResult = grant(receive)!;
    expect(receiveResult.disabled).toBe(true);
    expect(takeOver.getAttribute('aria-checked')).toBe('false');
    await act(async () => takeOver.click());
    expect(receiveResult.getAttribute('aria-checked')).toBe('false');
    await act(async () => receiveResult.click());
    expect(receiveResult.getAttribute('aria-checked')).toBe('true');
    await act(async () => takeOver.click());
    expect(receiveResult.disabled).toBe(true);
    expect(receiveResult.getAttribute('aria-checked')).toBe('false');
    await act(async () => takeOver.click());
    await act(async () => receiveResult.click());
    await act(async () => install().click());
    expect(ipc).toHaveBeenCalledWith('plugin_install', expect.objectContaining({ grants: [engine, results] }));
  });

  it('必需工具结果不能依赖可选引擎，手动选择也不能绕过', async () => {
    manifest.services!.hooks = [{ event: 'agentEngine', op: 2 }];
    manifest.services!.engineTools = ['job_list'];
    manifest.permissions = { required: [results], optional: [engine] };
    await render(mobile);
    expect(text()).toContain('未将「接管任务流程」列为必需权限');
    await act(async () => grant(parent)!.click());
    expect(install().disabled).toBe(true);
    expect(ipc).not.toHaveBeenCalled();
  });

  it('旧包已授权引擎和联网，管理时仍会移除没有声明的保留项', async () => {
    manifest.api = '^2.14';
    manifest.services!.resources = ['network'];
    manifest.services!.hooks = [{ event: 'agentEngine', op: 2 }];
    manifest.permissions = { required: [engine, network], optional: reserved };
    plugin.grants = [engine, network, ...reserved];
    await render(mobile, [plugin], { kind: 'manage', plugin });
    expect(text()).not.toMatch(/独立任务引擎|接收指定工具的公开结果|管理插件的本机凭据|读取指定的网络响应头/);
    expect(document.querySelectorAll('[role=dialog] [role=switch]')).toHaveLength(0);
    const save = [...document.querySelectorAll('button')].find((node) => node.textContent === '保存权限')!;
    await act(async () => save.click());
    expect(ipc).toHaveBeenCalledWith('plugin_change', expect.objectContaining({ change: 'permissions', grants: [engine, network] }));
  });

  it('回退旧包时不沿用新版授予的资源、工具结果或对话操作', async () => {
    const hooks = [{ event: 'agentEngine' as const, op: 2 }];
    plugin.previous = {
      ...manifest, version: '0.9.0', api: '^2.14',
      services: { routes: [], settings: [], hooks, resources: ['network'] },
      permissions: { required: [engine, network], optional: reserved },
    };
    manifest.services = {
      routes: [], settings: [], hooks, independentEngine: true, engineTools: ['job_list'],
      resources: ['network', 'credentials', 'responseHeaders'], hostOperations: ['objects.open'],
    };
    manifest.permissions = { required: [engine, network], optional: [credentials, headers, results, 'invoke:objects.open'] };
    plugin.grants = [...manifest.permissions.required, ...manifest.permissions.optional];
    const button = (label: string) => [...document.querySelectorAll('button')].find((node) => node.textContent === label)!;
    await render(mobile, [plugin], { kind: 'manage', plugin });
    expect(grant(receive)?.getAttribute('aria-checked')).toBe('true');
    await act(async () => button('回退版本').click());
    expect(grant(receive)).toBeNull();
    expect(grant('管理插件的本机凭据')).toBeNull();
    await act(async () => button('回退并启用').click());
    expect(ipc).toHaveBeenCalledWith('plugin_change', expect.objectContaining({ change: 'rollback', grants: [engine, network] }));
  });
});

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
