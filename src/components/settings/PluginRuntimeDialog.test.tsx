// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import type { InstalledPlugin, PluginPreview } from '@/lib/localPlugins';
import * as localPlugins from '@/lib/localPlugins';
import { accountPlugin } from '@/lib/modelPlugin.test-fixture';
import type { PluginDiagnostics, PluginJob } from '@/lib/pluginRuntime';
import { SearchRegistryProvider } from './helpers';
import { PluginSection } from './PluginSection';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const ipc = vi.mocked(invoke);
const pick = vi.mocked(open);
const target = { id: 'local.jobs', revision: 'one' };
const timestamp = 1798776256000;
const job = (status: PluginJob['status'], progress = 0, attempt = 'a1'): PluginJob => ({
  jobId: 'index', attempt, status, progress, updatedAt: timestamp,
});
const diagnostics: PluginDiagnostics = {
  compatible: true,
  issue: null,
  catalog: {
    appVersion: '1.19.1', apiVersion: '2.7.0', platform: 'windows',
    runtimes: ['wasm32-wasip1', 'ui', 'javascript'], permissions: ['job:*', 'storage.local'],
    hooks: ['userMessage'], profileOnlyHooks: ['agentMode'], providers: ['memory'],
    automationEvents: ['timer'], jobs: { permission: 'job:<id>', requires: ['storage.local'] },
    modelAuth: ['account'], modelStreamFormats: ['sse'],
    uiSlots: { 'agent.message.body': { label: '消息正文' } },
    uiAssets: { states: { connections: '已连接会话数' }, icons: { terminal: '终端' } },
    hostOperations: { 'draft.insert': { label: '插入草稿' } },
    limits: {
      executionSlots: 4, maxBufferBytes: 1024, maxPackageBytes: 2048, maxFileBytes: 4096,
      maxManifestBytes: 65536, wasmLinearMemoryBytes: 33554432, jsHeapBytes: 8388608, jsStackBytes: 262144, jsImportDepth: 64,
    },
  },
  records: [
    { at: timestamp, kind: '手动操作', outcome: '超出运行限制', elapsedMs: 124, peakBytes: 1048576 },
    { at: timestamp, kind: '长任务步骤', outcome: '已返回', elapsedMs: 2, peakBytes: 1024 },
    { at: timestamp, kind: '插件间调用', outcome: '成功', elapsedMs: 0, peakBytes: null },
  ],
};

let plugin: InstalledPlugin;
let preview: PluginPreview;
let report: PluginDiagnostics;
let host: HTMLDivElement;
let root: Root;
const read = vi.fn<() => Promise<PluginJob[]>>();
const change = vi.fn<() => Promise<PluginJob[]>>();
const calls = (name: string) => ipc.mock.calls.filter(([cmd]) => cmd === name).map(([, args]) => args);

beforeEach(() => {
  plugin = accountPlugin(target.id, '本机索引');
  plugin.manifest.api = '^2.7';
  plugin.manifest.services!.jobs = [{ id: 'index', name: '生成索引', op: 5 }];
  plugin.manifest.permissions.optional.push('job:index');
  plugin.grants = [...plugin.grants, 'storage.local', 'job:index'];
  preview = { current: plugin, digest: plugin.digest, manifest: plugin.manifest, downgrade: false };
  report = structuredClone(diagnostics);
  read.mockResolvedValue([]);
  ipc.mockImplementation(async (name, args) => {
    if (name === 'plugin_list') return [plugin];
    if (name === 'plugin_providers' || name === 'plugin_exchange_list') return [];
    if (name === 'plugin_jobs') return read();
    if (name === 'plugin_job_change') return change();
    if (name === 'plugin_ui_service_state') return plugin.services;
    if (name === 'plugin_diagnostics') return (args as { clear: boolean }).clear ? { ...report, records: [] } : report;
    if (name === 'plugin_inspect') return preview;
    if (name === 'plugin_install' || name === 'plugin_reload') return {
      ...plugin, revision: 'two', digest: preview.digest, manifest: preview.manifest,
    };
    throw new Error('未预期的命令 ' + name);
  });
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function render(mobile = false, active = true) {
  await act(async () => root.render(
    <SearchRegistryProvider>
      <PluginSection
        desktop={!mobile} active={active} Sheet={mobile ? MobileSheet : Modal} Picker={mobile ? MobileSelect : Select}
      />
    </SearchRegistryProvider>,
  ));
}

const button = (text: string) => [...document.querySelectorAll('button')].find((node) => node.textContent === text);
const body = () => document.body.textContent;
async function click(text: string) {
  const item = button(text);
  expect(item, text).toBeDefined();
  expect(item!.matches(':disabled'), text).toBe(false);
  await act(async () => item!.click());
}

describe.each([false, true])('本机插件任务与诊断（手机 %s）', (mobile) => {
  it('2.14 按宿主报告展示协作查询、外部代码和按需联网，旧目录不补造能力', async () => {
    const older = report.catalog;
    report.catalog = {
      ...older, platform: mobile ? 'android' : 'windows', apiVersion: '2.14.0', runtimeFeatures: ['js.compat', 'js.external'],
      externalCode: { entry: 'host.module', engine: 'QuickJS', feature: 'js.external', requiredPermission: 'code.execute', inheritsGrants: false },
      modules: { step: 'modules', scope: 'granted', services: 'version', events: 'listeners' },
      eventDispatch: ['collect', 'first', 'around'],
      around: {
        step: 'wrap', servicePermission: 'require:<id>', publisherPermission: 'point:<id>', responderPermission: 'respond:<id>',
        before: 'ascendingPluginId', after: 'reverse', shortCircuit: true,
      },
      resources: { network: {
        step: 'network', permission: 'network.request', approvalBy: ['origin', 'method'], duration: ['once', 'session'],
        useAccount: false, modelRoute: '$network', modelRequires: ['model.provider', 'network.request'],
      } },
    };
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('JavaScript 外部代码（js.external）');
    expect(body()).toContain('host.module · QuickJS · 必需权限 code.execute');
    expect(body()).toContain('仅返回本次获准且可用的服务版本和事件监听数');
    expect(body()).toContain('collect、first、around');
    expect(body()).toContain('wrap · 原服务 require:<id> · 发起方 point:<id> · 处理方 respond:<id>');
    expect(body()).toContain('network.request 只允许申请');
    expect(body()).toContain('$network · 必需权限 model.provider、network.request');
    report.catalog = older;
    await click('刷新诊断');
    expect(body()).not.toMatch(/js\.external|host\.module|协作查询|环绕调用|按需联网|\$network/);
    expect(calls('plugin_run')).toEqual([]);
  });

  it('2.16 只按宿主资源目录展示自管凭据和响应头的条件，刷新旧目录后保留按需联网', async () => {
    const network = {
      step: 'network', permission: 'network.request', approvalBy: ['origin', 'method'], duration: ['once', 'session'],
      useAccount: false, modelRoute: '$network', modelRequires: ['model.provider', 'network.request'],
    };
    report.catalog = {
      ...report.catalog, platform: mobile ? 'android' : 'windows', apiVersion: '2.16.0',
      permissions: ['credentials.local', 'network.request', 'network.responseHeaders'],
      resources: {
        network,
        credentials: {
          step: 'credential', permission: 'credentials.local', defaultScope: 'plugin', accountScope: 'account',
          accountRequires: ['account.use'],
        },
        responseHeaders: {
          step: 'network', field: 'responseHeaders', permission: 'network.responseHeaders',
          requiresResource: 'network', requires: ['network.request'], explicitNames: true, modelRequest: false,
        },
      },
    };
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('自管凭据 credentials · credential 步骤需授权 credentials.local');
    expect(body()).toContain('默认范围 plugin；使用 account 范围还须选中账号并授权 account.use');
    expect(body()).toContain('读取响应头 network.responseHeaders · 须同时声明 network 资源并授权 network.request');
    expect(body()).toContain('在 network 步骤的 responseHeaders 中逐项指定头名');
    expect(body()).toContain('模型最终请求不支持');

    report.catalog = { ...report.catalog, resources: { network } };
    await click('刷新诊断');
    expect(body()).not.toMatch(/自管凭据|读取响应头|逐项指定头名/);
    expect(body()).toContain('network.request 只允许申请');
    expect(body()).toContain('$network · 必需权限 model.provider、network.request');
    expect(calls('plugin_run')).toEqual([]);
  });

  it('区分托管路由标识与网络权限，旧目录不展示托管能力', async () => {
    report.catalog.jobs.service = {
      start: ['auto', 'onDemand', 'manual'], restore: true, background: true,
      route: '<id>', routePermission: 'network:<id>',
    };
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('托管连接使用路由 <id>，需授权 network:<id>');
    delete report.catalog.jobs.service;
    await click('刷新诊断');
    expect(body()).not.toContain('托管连接使用路由');
  });

  it('按设备实际报告展示 JavaScript 兼容接口，旧目录没有此项时不误报', async () => {
    report.catalog.platform = mobile ? 'android' : 'windows';
    report.catalog.apiVersion = '2.9.0';
    report.catalog.runtimeFeatures = ['js.compat'];
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('可用功能 JavaScript 兼容接口（js.compat）');
    expect(body()).not.toContain('所需功能');

    delete report.catalog.runtimeFeatures;
    await click('刷新诊断');
    expect(body()).toContain('插件接口 2.9.0');
    expect(body()).not.toContain('js.compat');
    expect(calls('plugin_run')).toEqual([]);
  });

  it('打开时只读本机记录，区分未采集和零值，按当前修订清空，额外内容不展示', async () => {
    if (mobile) {
      report.catalog.platform = 'android';
      report.catalog.limits.executionSlots = 2;
    }
    Object.assign(report.records[0], { detail: '不可展示的运行详情' });
    Object.assign(report.catalog, { private: '不可展示的设备字段' });
    await render(mobile);
    expect(calls('plugin_diagnostics')).toEqual([]);
    expect(read).not.toHaveBeenCalled();
    await click('任务与诊断');
    expect(calls('plugin_diagnostics')).toEqual([{ ...target, clear: false }]);
    expect(calls('plugin_jobs')).toEqual([target]);
    expect(body()).toContain('与本机兼容');
    expect(body()).toContain(mobile ? 'Android' : 'Windows');
    expect(body()).toContain(mobile ? '同时运行 2 个实例' : '同时运行 4 个实例');
    expect(body()).toContain('插件接口 2.7.0');
    expect(body()).toContain('32.0 MB');
    expect(body()).toContain('JavaScript 堆内存 8.0 MB');
    expect(body()).toContain('导入链最多 64 层');
    expect(body()).toContain('已连接会话数');
    expect(body()).toContain('draft.insert');
    expect(body()).toContain('手动操作 · 超出运行限制');
    expect(body()).toContain('长任务步骤 · 已返回');
    expect(body()).toContain('后续校验或任务仍可能失败');
    expect(body()).toContain('插件间调用 · 成功');
    expect(body()).toContain('耗时 124 ms · 峰值内存 1.0 MB');
    expect(body()).toContain('耗时 0 ms · 峰值内存 未采集');
    expect(body()).not.toContain('不可展示');
    await click('清空记录');
    await click('取消');
    expect(calls('plugin_diagnostics')).toHaveLength(1);
    await click('清空记录');
    await click('确认清空');
    expect(calls('plugin_diagnostics')).toEqual([{ ...target, clear: false }, { ...target, clear: true }]);
    expect(body()).toContain('暂无运行记录');
    expect(body()).not.toContain('后续校验或任务仍可能失败');
    expect(body()).not.toContain('超出运行限制');
    expect(change).not.toHaveBeenCalled();
    expect(pick).not.toHaveBeenCalled();
    expect(calls('plugin_run')).toEqual([]);
  });

  it('区分后台服务挂起、监听和主动停止，不自动重放连接操作', async () => {
    plugin.manifest.api = '^2.13';
    plugin.manifest.services!.jobs![0].service = { start: 'auto', route: 'models', restore: true };
    const waiting: PluginJob = { ...job('paused'), waitFor: 'message' };
    read.mockResolvedValueOnce([{ ...waiting, suspended: true }]);
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('服务已挂起');
    expect(body()).toContain('重启后可自动恢复安全的等待');
    change.mockResolvedValueOnce([waiting]);
    await click('保持暂停');
    expect(body()).toContain('等待已暂停');
    change.mockResolvedValueOnce([{ ...waiting, attempt: 'a2', listening: true }]);
    await click('恢复等待');
    expect(body()).toContain('等待连接消息');
    expect(body()).not.toContain('应用重启后需手动恢复');
    await click('停止服务');
    expect(change).toHaveBeenCalledTimes(2);
    change.mockResolvedValueOnce([job('cancelled', 0, 'a2')]);
    await click('确认停止服务');
    expect(body()).toContain('已停止');
    expect(calls('plugin_job_change')[2]).toEqual({ ...target, action: 'cancel', jobId: 'index', attempt: 'a2' });
  });

  it('账号失效时仅阻止依赖它的后台服务启动', async () => {
    plugin.manifest.services!.jobs![0].service = { start: 'manual', route: 'models' };
    plugin.services!.accounts[0].needsLogin = true;
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('需重新登录');
    expect(button('启动')!.matches(':disabled')).toBe(true);
    expect(change).not.toHaveBeenCalled();
  });

  it('跟随后台进度，暂停完成后再恢复，取消和清除分别确认，终态停止轮询', async () => {
    vi.useFakeTimers();
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('尚未启动');
    change.mockResolvedValueOnce([job('running')]).mockResolvedValueOnce([job('pausing', 12)])
      .mockResolvedValueOnce([job('running', 20, 'a2')]).mockResolvedValueOnce([job('cancelled', 20, 'a2')])
      .mockResolvedValueOnce([]);
    await click('启动');
    expect(body()).toContain('运行中 · 0%');
    await click('暂停');
    expect(body()).toContain('当前步骤结束后暂停');
    expect(button('恢复')).toBeUndefined();
    read.mockResolvedValueOnce([job('paused', 20)]);
    await act(async () => vi.advanceTimersByTimeAsync(1000));
    expect(body()).toContain('已暂停 · 20%');
    await click('恢复');
    await click('取消任务');
    expect(change).toHaveBeenCalledTimes(3);
    await click('确认取消任务');
    expect(body()).toContain('已取消');
    expect(button('恢复')).toBeUndefined();
    await click('清除记录');
    await click('确认清除记录');
    expect(body()).toContain('尚未启动');
    await act(async () => vi.advanceTimersByTimeAsync(4000));
    expect(read).toHaveBeenCalledTimes(2);
    expect(calls('plugin_job_change')).toEqual(['start', 'pause', 'resume', 'cancel', 'clear'].map((action, i) => ({
      ...target, jobId: 'index', attempt: i === 0 ? null : i < 3 ? 'a1' : 'a2', action,
    })));
    expect(calls('plugin_list')).toHaveLength(1);
    expect(calls('plugin_cancel')).toHaveLength(0);
  });

  it('中断重启后不自动恢复，刷新切换任务后丢弃旧确认，失败重试提示重复扣费', async () => {
    read.mockResolvedValueOnce([job('interrupted', 37)]).mockResolvedValueOnce([job('failed', 23, 'a2')]);
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('已中断 · 37%');
    await click('恢复');
    expect(body()).toContain('重复执行或扣费');
    expect(change).not.toHaveBeenCalled();
    await click('刷新任务');
    expect(button('确认恢复')).toBeUndefined();
    expect(body()).toContain('运行失败 · 23%');
    await click('恢复');
    await click('返回');
    expect(change).not.toHaveBeenCalled();
    await click('恢复');
    change.mockResolvedValueOnce([job('completed', 100, 'a2')]);
    await click('确认恢复');
    expect(calls('plugin_job_change')).toEqual([{ ...target, jobId: 'index', attempt: 'a2', action: 'resume' }]);
    expect(body()).toContain('已完成 · 100%');
    expect(button('启动')).toBeDefined();
  });

  it('未授权不能启动，开启本机存储才可授权长任务，撤销时联动', async () => {
    plugin.grants = plugin.manifest.permissions.required;
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('请在「管理」中允许本机存储');
    expect(button('启动')).toBeUndefined();
    expect(read).not.toHaveBeenCalled();
    await render(mobile, false);
    await render(mobile);
    await click('管理');
    const toggle = (name: string) => document.querySelector<HTMLButtonElement>(`[role="switch"][aria-label="${name}"]`)!;
    const jobSwitch = toggle('长任务 · 生成索引 · index');
    const storage = toggle('在本机保存和读取数据');
    expect(jobSwitch.disabled).toBe(true);
    await act(async () => storage.click());
    expect(jobSwitch.disabled).toBe(false);
    await act(async () => jobSwitch.click());
    expect(jobSwitch.getAttribute('aria-checked')).toBe('true');
    await act(async () => storage.click());
    expect(jobSwitch.getAttribute('aria-checked')).toBe('false');
    expect(jobSwitch.disabled).toBe(true);
  });

  it('在授权前明确提示长任务可以等待的事件和手动输入', async () => {
    plugin.manifest.services!.jobs![0].waitFor = ['connected', 'filesChanged', 'input'];
    await render(mobile);
    await click('管理');
    expect(body()).toContain('任务可等待你提交文字');
    expect(body()).toContain('SSH 会话连接、文件管理器改动远程文件');
    expect(body()).toContain('应用重启后需要手动恢复等待');
    expect(change).not.toHaveBeenCalled();
  });

  it('手动启动之前也能看到可自动继续的条件', async () => {
    plugin.manifest.services!.jobs![0].waitFor = ['disconnected'];
    read.mockResolvedValueOnce([]);
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('等待期间，SSH 会话断开可让任务自动继续');
    expect(button('启动')?.disabled).toBe(false);
    expect(change).not.toHaveBeenCalled();
  });

  it('等待输入时逐项提交，拒绝空白、保留换行，并在新的运行中清空输入和旧确认', async () => {
    plugin.manifest.services!.jobs![0].waitFor = ['input'];
    const waiting: PluginJob = { ...job('paused', 16), waitFor: 'input' };
    read.mockResolvedValueOnce([waiting]);
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('等待输入文字 · 16%');
    expect(body()).toContain('请勿输入密钥');
    const field = () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="继续生成索引的输入"]')!;
    const type = async (text: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(field(), text);
      field().dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(button('提交并继续')!.matches(':disabled')).toBe(true);
    await type('  \n');
    expect(button('提交并继续')!.matches(':disabled')).toBe(true);
    await type('第一份旧输入');
    await click('取消任务');
    read.mockResolvedValueOnce([{ ...waiting, attempt: 'a2' }]);
    await click('刷新任务');
    expect(field().value).toBe('');
    expect(button('确认取消任务')).toBeUndefined();
    expect(change).not.toHaveBeenCalled();
    const input = '中文\n保留结尾  ';
    await type(input);
    change.mockRejectedValueOnce({ kind: 'Other', message: '请缩短文字' });
    await click('提交并继续');
    expect(body()).toContain('请缩短文字');
    read.mockResolvedValueOnce([{ ...waiting, attempt: 'a2' }]);
    await click('刷新任务');
    expect(field().value).toBe(input);
    change.mockResolvedValueOnce([job('completed', 100, 'a3')]);
    await click('提交并继续');
    const expected = { ...target, jobId: 'index', attempt: 'a2', action: 'resume', input };
    expect(calls('plugin_job_change')).toEqual([expected, expected]);
    expect(field()).toBeNull();
    expect(body()).toContain('已完成 · 100%');
  });

  it('其他窗口仍可能监听时不误报暂停，确认接管后才在本窗口等新事件', async () => {
    const waiting: PluginJob = { ...job('paused', 30), waitFor: 'connected' };
    plugin.manifest.services!.jobs![0].waitFor = ['connected'];
    read.mockResolvedValueOnce([{ ...waiting, otherListener: true }]);
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('本窗口未监听');
    expect(body()).not.toContain('等待已暂停');
    await click('暂停等待');
    expect(body()).toContain('其他窗口也不会自动继续');
    await click('返回');
    await click('接管等待');
    expect(body()).toContain('原窗口不再继续');
    expect(change).not.toHaveBeenCalled();
    change.mockResolvedValueOnce([{ ...waiting, attempt: 'a2', listening: true }]);
    await click('确认接管等待');
    expect(calls('plugin_job_change')).toEqual([{ ...target, action: 'resume', jobId: 'index', attempt: waiting.attempt }]);
    expect(button('接管等待')).toBeUndefined();
    expect(button('暂停等待')).toBeDefined();
  });

  it('主动暂停后手动恢复，自动跟进下一次事件的进度', async () => {
    vi.useFakeTimers();
    const waiting: PluginJob = { ...job('paused', 30), waitFor: 'filesChanged' };
    plugin.manifest.services!.jobs![0].waitFor = ['filesChanged'];
    read.mockResolvedValueOnce([waiting]);
    await render(mobile);
    await click('任务与诊断');
    expect(body()).toContain('等待已暂停');
    expect(body()).toContain('不会补跑错过的事件');
    await act(async () => vi.advanceTimersByTimeAsync(3000));
    expect(read).toHaveBeenCalledTimes(1);
    expect(change).not.toHaveBeenCalled();
    change.mockResolvedValueOnce([{ ...waiting, attempt: 'a2', listening: true }])
      .mockResolvedValueOnce([{ ...waiting, attempt: 'a3' }])
      .mockResolvedValueOnce([{ ...waiting, attempt: 'a4', listening: true }]);
    await click('恢复等待');
    expect(body()).toContain('等待文件管理器改动远程文件');
    expect(button('恢复等待')).toBeUndefined();
    await click('暂停等待');
    await click('恢复等待');
    read.mockResolvedValueOnce([job('completed', 100, 'ev1')]);
    await act(async () => vi.advanceTimersByTimeAsync(1000));
    expect(body()).toContain('已完成 · 100%');
    expect(calls('plugin_job_change')).toEqual(['resume', 'pause', 'resume'].map((action, i) => ({
      ...target, action, jobId: 'index', attempt: 'a' + (i + 1),
    })));
  });

  it('转换得到的插件仍能独立诊断，但不能用原始文件直接热重载', async () => {
    plugin.manifest.imported = {
      adapterId: 'demo.adapter', adapterName: '离线转换器', adapterVersion: '1.0.0',
      format: 'source', sourceId: 'source.example', sourceDigest: 'c'.repeat(64),
    };
    await render(mobile);
    await click('任务与诊断');
    expect(calls('plugin_diagnostics')).toEqual([{ ...target, clear: false }]);
    expect(button('从文件热重载')).toBeUndefined();
    expect(body()).toContain('在「离线转换器」点「兼容导入」');
    expect(pick).not.toHaveBeenCalled();
  });

  it('手选同一包并确认才重载，完整保留动态授权，不展示文件路径', async () => {
    const path = mobile ? 'content://test/fixture.zip' : 'fixture.marcel-plugin';
    plugin.grants.push('catalog.publish', 'tool:extra');
    plugin.dynamicPermissions = ['tool:extra'];
    pick.mockResolvedValue(path);
    await render(mobile);
    await click('任务与诊断');
    await click('从文件热重载');
    expect(calls('plugin_inspect')).toEqual([{ path, requestId: expect.any(String) }]);
    expect(calls('plugin_reload')).toHaveLength(0);
    expect(body()).toContain('保留账号、数据、动态能力和授权');
    expect(body()).toContain('长任务和已保存的进度也会被清除');
    expect(body()).not.toContain(path);
    await click('取消');
    expect(calls('plugin_reload')).toHaveLength(0);
    await click('从文件热重载');
    await click('确认重载');
    expect(pick).toHaveBeenCalledTimes(2);
    expect(calls('plugin_reload')).toEqual([{
      ...target, digest: plugin.digest, grants: plugin.grants, path, requestId: expect.any(String),
    }]);
    expect(calls('plugin_install')).toHaveLength(0);
    expect(body()).toContain('已热重载');
  });

  it.each(['导入插件', '从文件热重载'])('%s：换包后单独确认才传递数据，可撤销、失败后可不迁移', async (entry) => {
    const path = mobile ? 'content://test/migrate.zip' : 'migrate.zip';
    pick.mockResolvedValue(path);
    plugin.services!.settings.nickname = '不应展示的原始设置值';
    const next = structuredClone(plugin.manifest);
    next.api = '^2.15';
    next.version = '1.1.0';
    next.permissions.required.push('storage.local');
    next.permissions.optional = next.permissions.optional.filter((id) => id !== 'storage.local');
    next.services!.migration = { from: '^1.0', op: 6, keys: ['last.index', 'cache'], settings: ['nickname'] };
    preview = { ...preview, digest: 'd'.repeat(64), manifest: next, migrationCompatible: true };
    const install = vi.spyOn(localPlugins, 'installPlugin')
      .mockRejectedValueOnce({ kind: 'Other', message: '插件离线迁移失败，原有数据未更改' })
      .mockResolvedValue({ ...plugin, manifest: next, revision: 'two', digest: preview.digest });
    await render(mobile);
    if (entry === '从文件热重载') await click('任务与诊断');
    await click(entry);
    const toggle = (name: string) => document.querySelector<HTMLButtonElement>(`[role=switch][aria-label="${name}"]`);
    const migrate = () => toggle('迁移旧版数据');
    const job = () => toggle('长任务 · 生成索引 · index')!;
    expect(toggle('在本机保存和读取数据')).toBeNull();
    expect(migrate()?.getAttribute('aria-checked')).toBe('false');
    for (const label of ['^1.0', '新代码', '敏感信息', '全局键名', 'last.index', 'cache', '设置名', 'nickname', '不迁移账号、凭据和授权', '失败会保留旧版本']) {
      expect(body()).toContain(label);
    }
    expect(body()).not.toContain('不应展示的原始设置值');
    await act(async () => migrate()!.click());
    await click('替换并启用');
    expect(install).not.toHaveBeenCalled();
    expect(body()).toContain('允许新代码读取这些旧版数据吗');
    expect(document.activeElement).toBe(button('返回'));
    await click('返回');
    expect(migrate()?.getAttribute('aria-checked')).toBe('false');
    await act(async () => migrate()!.click());
    await click('替换并启用');
    await act(async () => job().click());
    expect(button('确认迁移并替换')).toBeUndefined();
    expect(migrate()?.getAttribute('aria-checked')).toBe('false');
    await act(async () => job().click());
    expect(migrate()?.getAttribute('aria-checked')).toBe('false');
    await act(async () => migrate()!.click());
    await click('替换并启用');
    expect(install).not.toHaveBeenCalled();
    await click('确认迁移并替换');
    const grants = next.permissions.required;
    expect(install).toHaveBeenCalledTimes(1);
    expect(install).toHaveBeenCalledWith(path, preview, grants, expect.any(String), undefined, true);
    expect(body()).toContain('插件离线迁移失败，原有数据未更改');
    expect(migrate()?.getAttribute('aria-checked')).toBe('false');
    await click('替换并启用');
    expect(install).toHaveBeenCalledTimes(2);
    expect(install).toHaveBeenLastCalledWith(path, preview, grants, expect.any(String), undefined);
    expect(calls('plugin_reload')).toEqual([]);
  });

  it('插件包变更后进入替换预览，只提交重新核准的权限', async () => {
    pick.mockResolvedValue('fixture.zip');
    preview = { ...preview, digest: 'a'.repeat(64), manifest: { ...plugin.manifest, version: '1.1.0' } };
    await render(mobile);
    await click('任务与诊断');
    await click('从文件热重载');
    expect(body()).toContain('确认替换插件');
    expect(body()).toContain('1.0.0 → 1.1.0');
    expect(body()).toContain('移除此插件的全部账号、凭据和账号数据');
    expect(calls('plugin_install')).toHaveLength(0);
    expect(button('确认重载')).toBeUndefined();
    await click('替换并启用');
    expect(calls('plugin_install')).toEqual([{
      path: 'fixture.zip', digest: preview.digest, expectedRevision: target.revision,
      grants: plugin.manifest.permissions.required, requestId: expect.any(String),
    }]);
    expect(calls('plugin_reload')).toHaveLength(0);
  });
});

it('停用插件仍可看到兼容性和原因，不能启动任务或重载', async () => {
  plugin.enabled = false;
  report.issue = '插件已停用，需要运行时请先启用';
  await render();
  await click('运行诊断');
  expect(body()).toContain('与本机兼容');
  expect(body()).toContain(report.issue);
  expect(read).not.toHaveBeenCalled();
  expect(button('从文件热重载')).toBeUndefined();
  expect(button('启动')).toBeUndefined();
});

it('列表打开期间若本机包发生变化，显示诊断原因，不再提供执行入口', async () => {
  report.compatible = false;
  report.issue = '插件包与安装记录不符，请重新导入';
  await render();
  await click('任务与诊断');
  expect(body()).toContain('与本机不兼容');
  expect(body()).toContain(report.issue);
  expect(button('从文件热重载')).toBeUndefined();
  expect(button('启动')).toBeUndefined();
});

it('长任务查询出错不会当成首次启动，刷新后可取消原任务，旧窗口冲突会重读列表', async () => {
  read.mockRejectedValueOnce({ kind: 'Other', message: '读取失败', data: { input: '私密字段' } })
    .mockResolvedValueOnce([job('paused', 42)]);
  await render();
  await click('任务与诊断');
  expect(body()).toContain('读取失败');
  expect(body()).not.toContain('私密字段');
  expect(button('启动')).toBeUndefined();
  await click('刷新任务');
  expect(body()).not.toContain('读取失败');
  expect(body()).toContain('已暂停 · 42%');
  change.mockRejectedValueOnce({ kind: 'PluginConflict', message: '运行记录已变化' });
  await click('取消任务');
  await click('确认取消任务');
  expect(body()).toContain('运行记录已变化');
  expect(calls('plugin_list')).toHaveLength(2);
  expect(calls('plugin_job_change')).toEqual([{ ...target, jobId: 'index', attempt: 'a1', action: 'cancel' }]);
});

it('JavaScript 试运行展示堆估值，管理页按实际运行环境显示名称', async () => {
  plugin.manifest.runtime = 'javascript';
  await render();
  await click('管理');
  expect(body()).toContain('插件接口 ^2.7 · JavaScript');
  await render(false, false);
  await render();
  await click('试运行');
  ipc.mockResolvedValueOnce({ output: '已就绪', memoryBytes: 1024, elapsedMs: 2.3 });
  await click('运行');
  expect(body()).toContain('JavaScript 堆内存估值 1.0 KB');
  expect(body()).not.toContain('线性内存');
});

it('进度没有变化也继续轮询，完成后停止', async () => {
  vi.useFakeTimers();
  const running = [job('running', 10)];
  read.mockResolvedValueOnce(running).mockResolvedValueOnce(running).mockResolvedValueOnce([job('completed', 100)]);
  await render();
  await click('任务与诊断');
  await act(async () => vi.advanceTimersByTimeAsync(1000));
  await act(async () => vi.advanceTimersByTimeAsync(1000));
  expect(body()).toContain('已完成 · 100%');
  await act(async () => vi.advanceTimersByTimeAsync(4000));
  expect(read).toHaveBeenCalledTimes(3);
});

it('热重载拒绝不同标识和已更改的修订', async () => {
  pick.mockResolvedValue('fixture.zip');
  preview = { ...preview, manifest: { ...plugin.manifest, id: 'other.id' } };
  await render();
  await click('任务与诊断');
  await click('从文件热重载');
  expect(body()).toContain('插件标识不匹配');
  preview = { ...preview, manifest: plugin.manifest, current: { ...plugin, revision: 'two' } };
  await click('从文件热重载');
  expect(body()).toContain('插件已更改');
  expect(calls('plugin_reload')).toEqual([]);
  expect(calls('plugin_install')).toEqual([]);
});

it('Android 选择器取消不报错，退出后选择器返回也不再读文件', async () => {
  let finish!: (value: string) => void;
  pick.mockRejectedValueOnce('File picker cancelled').mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  await render(true);
  await click('任务与诊断');
  await click('从文件热重载');
  expect(body()).not.toContain('File picker cancelled');
  await click('从文件热重载');
  await render(true, false);
  await act(async () => finish('content://test/fixture.zip'));
  expect(calls('plugin_inspect')).toEqual([]);
  expect(calls('plugin_reload')).toEqual([]);
});

it('退后台不再轮询，回到前台重新读取，慢查询不能覆盖取消结果，关闭不取消任务', async () => {
  vi.useFakeTimers();
  const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
  const visibility = async (value: boolean) => {
    hidden.mockReturnValue(value);
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
  };
  let finish!: (jobs: PluginJob[]) => void;
  read.mockResolvedValueOnce([job('running', 20)]).mockResolvedValueOnce([job('running', 45)])
    .mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  await render(true);
  await click('任务与诊断');
  await visibility(true);
  await act(async () => vi.advanceTimersByTimeAsync(3000));
  expect(read).toHaveBeenCalledTimes(1);
  await visibility(false);
  expect(body()).toContain('运行中 · 45%');
  await act(async () => vi.advanceTimersByTimeAsync(1000));
  expect(read).toHaveBeenCalledTimes(3);
  change.mockResolvedValueOnce([job('cancelled', 45)]);
  await click('取消任务');
  await click('确认取消任务');
  await act(async () => finish([job('running', 50)]));
  expect(body()).toContain('已取消 · 45%');
  expect(body()).not.toContain('运行中 · 50%');
  change.mockResolvedValueOnce([job('running', 0, 'a2')]);
  await click('启动');
  await act(async () => { expect(window.__marcelHandleBack?.()).toBe(true); });
  await act(async () => vi.advanceTimersByTimeAsync(3000));
  expect(read).toHaveBeenCalledTimes(3);
  expect(calls('plugin_cancel')).toHaveLength(0);
  expect(change).toHaveBeenCalledTimes(2);
});
