// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import Select from '@/components/ui/Select';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import {
  publishPluginList, subscribePluginUiActions, type InstalledPlugin, type ServiceChange, type ServiceState,
} from '@/lib/localPlugins';
import { PluginServices } from './PluginServices';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
const ipc = vi.mocked(invoke);

const state: ServiceState = {
  settings: { nickname: 'Marcel', details: true, region: 'east' },
  accounts: [],
  activeAccount: null,
  hasData: false,
};
const accounts = [
  { id: 'a', label: '个人', needsLogin: false },
  { id: 'b', label: '工作', needsLogin: false },
  { id: 'c', label: '临时', needsLogin: true },
];
const plugin: InstalledPlugin = {
  manifest: {
    formatVersion: 1,
    id: 'demo.services',
    name: '账号示例',
    version: '1.0.0',
    description: '',
    api: '^2.2',
    runtime: 'wasm32-wasip1',
    platforms: ['windows', 'android'],
    permissions: {
      required: ['account.use', 'network:models'],
      optional: ['network:quota', 'storage.local'],
    },
    actions: [{ id: 'quota', name: '查询额度', op: 4 }],
    bufferBytes: 65536,
    moduleSha256: 'a'.repeat(64),
    services: {
      accounts: {
        header: 'X-Api-Key',
        prefix: '',
        oauth: {
          clientId: 'marcel-public',
          scopes: ['models'],
          authorizationEndpoint: 'https://login.example.com/authorize',
          tokenEndpoint: 'https://login.example.com/token',
        },
      },
      routes: [
        { id: 'models', name: '目录', endpoint: 'https://demo.example.com/models', method: 'GET', useAccount: true },
        { id: 'quota', name: '余额', endpoint: 'https://demo.example.com/quota', method: 'POST', useAccount: true },
      ],
      settings: [
        { id: 'nickname', label: '昵称', kind: 'text', options: [], default: '' },
        { id: 'details', label: '详细信息', kind: 'toggle', options: [], default: true },
        { id: 'region', label: '区域', kind: 'select', options: ['east', 'west'], default: 'east' },
      ],
    },
  },
  enabled: true,
  revision: 'r1',
  digest: 'b'.repeat(64),
  services: state,
  grants: ['account.use', 'network:models'],
  previous: null,
  problem: null,
  needsRegrant: false,
};
const keyed: InstalledPlugin = {
  ...plugin,
  manifest: {
    ...plugin.manifest,
    services: { ...plugin.manifest.services!, accounts: { header: 'X-Api-Key', prefix: '' } },
  },
};
const configure = vi.fn<(change: ServiceChange) => Promise<boolean>>();
const login = vi.fn<(label: string) => Promise<boolean>>();
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  configure.mockResolvedValue(false);
  login.mockResolvedValue(false);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.resetAllMocks();
});

function render(item: InstalledPlugin, { mobile = false, busy = false, open = true } = {}) {
  act(() => root.render(
    <PluginServices
      plugin={item}
      open={open}
      busy={busy}
      Picker={mobile ? MobileSelect : Select}
      onConfigure={configure}
      onLogin={login}
    />,
  ));
}

function button(name: string) {
  const found = Array.from(host.querySelectorAll('button')).find(
    (node) => node.textContent === name || node.getAttribute('aria-label') === name,
  );
  expect(found, name).toBeDefined();
  return found!;
}

function click(name: string) {
  act(() => button(name).click());
}

function type(selector: string, value: string) {
  const field = host.querySelector<HTMLInputElement | HTMLTextAreaElement>(selector)!;
  const prototype = field instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
  const set = Object.getOwnPropertyDescriptor(prototype, 'value')!.set!;
  act(() => {
    set.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
  return field;
}

const alias = 'input:not([type=password])';
const password = 'input[type=password]';

describe('插件设置表单', () => {
  it('尚未授权可选服务时只提示授权地址，不要求重新添加账号', () => {
    render({
      ...plugin,
      grants: ['account.use'],
      manifest: {
        ...plugin.manifest,
        permissions: { required: ['account.use'], optional: ['network:models', 'network:quota', 'storage.local'] },
      },
    });
    expect(host.textContent).toContain('可在「管理」中授权需要使用账号的服务');
    expect(host.textContent).not.toContain('重新添加账号');
    expect(host.textContent).not.toContain('https://demo.example.com/models');
    expect(host.textContent).not.toContain('https://demo.example.com/quota');
  });

  it.each([false, true])('只提示已授权的接收方，浏览器登录仅传本机别名，失败保留别名（手机 %s）', (mobile) => {
    render(plugin, { mobile });
    expect(host.textContent).not.toContain('附加参数');
    expect(host.textContent).toContain('https://login.example.com/authorize');
    expect(host.textContent).toContain('https://login.example.com/token');
    expect(host.textContent).toContain('https://demo.example.com/models');
    expect(host.textContent).not.toContain('https://demo.example.com/quota');
    expect(host.querySelector(password)).toBeNull();
    expect(button('在浏览器登录').disabled).toBe(true);
    type(alias, '   ');
    expect(button('在浏览器登录').disabled).toBe(true);
    type(alias, '小\u202e号');
    expect(host.querySelector('[role=alert]')?.textContent).toContain('控制字符');
    const field = type(alias, ' 工作 ');
    click('在浏览器登录');
    expect(login.mock.calls).toEqual([['工作']]);
    expect(configure).not.toHaveBeenCalled();
    render(plugin, { mobile, busy: true });
    expect([...host.querySelectorAll('button, input, textarea')].every((el) => el.matches(':disabled'))).toBe(true);
    render(plugin, { mobile });
    expect(field.value).toBe(' 工作 ');
  });

  it.each([false, true])('登录前按接收方展示公开参数，提交时只传别名（手机 %s）', (mobile) => {
    const configured = structuredClone(plugin);
    const oauth = configured.manifest.services!.accounts!.oauth!;
    oauth.authorizationParams = { audience: 'api://public-client', prompt: 'consent select_account' };
    oauth.tokenParams = { resource: 'https://demo.example.com/v1', tenant: 'team-1' };
    render(configured, { mobile });
    const paragraphs = [...host.querySelectorAll('p')].map((p) => p.textContent ?? '');
    const loginDetails = paragraphs.find((text) => text.includes('登录页附加参数'));
    expect(loginDetails).toContain('audience = api://public-client');
    expect(loginDetails).toContain('prompt = consent select_account');
    expect(loginDetails).not.toContain('tenant');
    const tokenDetails = paragraphs.find((text) => text.includes('刷新令牌时的附加参数'));
    expect(tokenDetails).toContain('resource = https://demo.example.com/v1');
    expect(tokenDetails).toContain('tenant = team-1');
    expect(tokenDetails).not.toContain('prompt');
    type(alias, '工作');
    click('在浏览器登录');
    expect(login.mock.calls).toEqual([['工作']]);
  });

  it('手动密钥在提交、取消和关闭动画前即清空，不进入设置草稿', () => {
    render(keyed);
    type(alias, ' 工作 ');
    expect(button('保存密钥').disabled).toBe(true);
    type(password, 'Bearer invalid');
    expect(host.querySelector('[role=alert]')?.textContent).toContain('鉴权前缀');
    expect(button('保存密钥').disabled).toBe(true);
    const field = type(password, ' demo-key ');
    expect(field.autocomplete).toBe('off');
    type(alias, '\u200d');
    expect(button('保存密钥').disabled).toBe(true);
    expect(host.textContent).toContain('可见的账号别名');
    expect(field.value).toBe(' demo-key ');
    type(alias, ' 工作 ');
    click('保存密钥');
    expect(field.value).toBe('');
    expect(host.innerHTML).not.toContain('demo-key');
    expect(configure.mock.calls).toEqual([[{ type: 'addKey', label: '工作', key: 'demo-key' }]]);
    expect(button('保存密钥').disabled).toBe(true);
    expect(login).not.toHaveBeenCalled();
    type(password, 'unsubmitted');
    type('textarea', '草稿');
    click('保存设置');
    expect(configure.mock.lastCall).toEqual([{ type: 'settings', values: { ...state.settings, nickname: '草稿' } }]);
    click('取消添加');
    expect(field.value).toBe('');
    click('添加账号');
    const closing = type(password, 'temporary');
    render(keyed, { open: false });
    expect(closing.value).toBe('');
  });

  it('按账号标识选择和删除，失效账号只能重登，不能用同名登录覆盖有效账号', () => {
    const selected = { ...plugin, services: { ...state, activeAccount: 'a', accounts } };
    render(selected);
    expect(host.textContent).toContain('个人当前账号');
    expect(host.textContent).toContain('登录已失效');
    expect(host.querySelector('[aria-label=切换到临时]')).toBeNull();
    click('重新登录');
    expect(host.querySelector<HTMLInputElement>(alias)!.value).toBe('临时');
    expect(host.textContent).toContain('替换同名失效账号');
    type(alias, ' 工作 ');
    expect(button('在浏览器登录').disabled).toBe(true);
    expect(host.querySelector('[role=alert]')?.textContent).toContain('别名已在使用');
    type(alias, '临时');
    click('在浏览器登录');
    expect(login.mock.calls).toEqual([['临时']]);
    click('取消');
    click('移除个人');
    expect(host.textContent).toContain('移除后请手动选择');
    click('取消');
    expect(configure).not.toHaveBeenCalled();
    click('移除个人');
    click('确认移除');
    expect(configure.mock.calls).toEqual([[{ type: 'removeAccount', accountId: 'a' }]]);
    render({ ...selected, revision: 'r2', services: { ...state, accounts: accounts.slice(1) } });
    expect(host.textContent).toContain('尚未选择账号');
    click('切换到工作');
    expect(configure.mock.lastCall).toEqual([{ type: 'selectAccount', accountId: 'b' }]);
  });

  it.each([false, true])('切换账号保留设置草稿，按原类型提交多行、开关和下拉项（手机 %s）', (mobile) => {
    render({ ...plugin, services: { ...state, accounts, activeAccount: 'a' } }, { mobile });
    expect(button('保存设置').disabled).toBe(true);
    click('恢复默认');
    expect(host.querySelector('textarea')!.value).toBe('');
    click('撤销修改');
    expect(host.querySelector('textarea')!.value).toBe('Marcel');
    const nickname = '<img src=x>\n\t第二行';
    type('textarea', nickname);
    click('详细信息');
    const scroll = Element.prototype.scrollIntoView;
    try {
      Element.prototype.scrollIntoView = vi.fn();
      click(mobile ? '区域（当前east）' : '区域');
      if (mobile) {
        act(() => document.querySelectorAll<HTMLButtonElement>('[role=radio]')[1].click());
      } else {
        act(() => {
          document.querySelectorAll('[role=option]')[1].dispatchEvent(new Event('pointerdown', { bubbles: true }));
        });
      }
    } finally {
      Element.prototype.scrollIntoView = scroll;
    }
    click('切换到工作');
    const next = { ...plugin, revision: 'r2', services: { ...state, accounts, activeAccount: 'b' } };
    render(next, { mobile });
    expect(host.textContent).toContain('工作当前账号');
    expect(host.querySelector('textarea')!.value).toBe(nickname);
    expect(host.querySelector('img')).toBeNull();
    const settings = { nickname, details: false, region: 'west' };
    click('保存设置');
    expect(configure.mock.lastCall).toEqual([{ type: 'settings', values: settings }]);
    expect(button('保存设置').disabled).toBe(false);
    render({ ...next, revision: 'r3', services: { ...next.services, settings } }, { mobile });
    expect(button('保存设置').disabled).toBe(true);
    expect(host.querySelector('[role=switch]')?.getAttribute('aria-checked')).toBe('false');
    click('恢复默认');
    click('保存设置');
    const defaults = { nickname: '', details: true, region: 'east' };
    expect(configure.mock.lastCall).toEqual([{ type: 'settings', values: defaults }]);
    render({ ...next, revision: 'r4', services: { ...next.services, settings: defaults } }, { mobile });
    expect(button('保存设置').disabled).toBe(true);
    expect(host.textContent).not.toContain('有未保存的修改');
    expect(host.querySelector('textarea')!.value).toBe('');
  });

  it('撤回存储授权后仍能确认清除已有数据，明确范围与保留项', () => {
    const withData = { ...plugin, previous: plugin.manifest, services: { ...state, hasData: true } };
    render(withData);
    click('清除数据');
    expect(host.textContent).toContain('当前版本和回退版本');
    expect(host.textContent).toContain('账号和自定义设置会保留');
    click('取消');
    expect(configure).not.toHaveBeenCalled();
    click('清除数据');
    click('确认清除');
    expect(configure.mock.calls).toEqual([[{ type: 'clearData' }]]);
    render({ ...plugin, revision: 'r2' });
    expect(host.textContent).not.toContain('清除数据');
    render({ ...plugin, revision: 'r3', grants: [...plugin.grants, 'storage.local'] });
    expect(host.textContent).toContain('暂无数据');
  });

  it.each([false, true])('离线插件的设置和清除确认不提账号或不存在的回退版本（手机 %s）', (mobile) => {
    const notebook = {
      ...plugin,
      manifest: {
        ...plugin.manifest,
        permissions: { required: ['storage.local'], optional: [] },
        services: { routes: [], settings: plugin.manifest.services!.settings },
      },
      grants: ['storage.local'],
      services: { ...state, hasData: true },
    };
    render(notebook, { mobile });
    click('清除数据');
    expect(host.textContent).toContain('在本机保存的全部数据');
    expect(host.textContent).toContain('自定义设置会保留');
    expect(host.textContent).not.toMatch(/账号|回退版本/);
    expect(host.textContent).toContain('请勿填写密码或密钥');
  });

  it('未启用、未授权或缺少本机状态时不展示表单', () => {
    for (const patch of [{ enabled: false }, { needsRegrant: true }, { grants: [] }, { services: null }]) {
      render({ ...plugin, ...patch });
      expect(host.childElementCount).toBe(0);
    }
  });
});

const quotaPlugin: InstalledPlugin = {
  ...plugin,
  manifest: {
    ...plugin.manifest,
    api: '^2.6',
    actions: [],
    permissions: { required: plugin.manifest.permissions.required, optional: ['account.quota', 'network:quota'] },
    services: { ...plugin.manifest.services!, quotaOp: 5 },
  },
  grants: [...plugin.grants, 'network:quota', 'account.quota'],
  services: { ...state, accounts, activeAccount: 'a' },
};

function holdQuery() {
  let resolve!: (value: { remaining: number }) => void;
  ipc.mockReturnValueOnce(new Promise((done) => { resolve = done; })).mockResolvedValueOnce(true);
  click('查询额度');
  const { requestId } = ipc.mock.calls[0][1] as { requestId: string };
  return { resolve, requestId };
}

describe('查询插件账号额度', () => {
  it.each([false, true])('只查当前账号，零额度仍可显示，手动刷新时清除旧值。手机端 %s', async (mobile) => {
    render(quotaPlugin, { mobile });
    expect(ipc).not.toHaveBeenCalled();
    expect(host.textContent?.match(/查询额度/g)).toHaveLength(1);
    expect(button('查询额度').closest('li')?.textContent).toContain('个人');
    const notify = vi.fn();
    const unsubscribe = subscribePluginUiActions(notify);
    try {
      ipc.mockResolvedValueOnce({ remaining: 0, limit: 15, unit: '积分', resetsAt: '2030-01-01T00:00:00.000Z' });
      await act(async () => button('查询额度').click());
      expect(ipc.mock.calls).toEqual([['plugin_query_quota', {
        id: plugin.manifest.id, revision: 'r1', accountId: 'a', requestId: expect.any(String),
      }]]);
      expect(host.textContent).toContain('剩余 0 / 15 积分');
      expect(host.textContent).toContain('重置时间');
      expect(notify).toHaveBeenCalledWith({ id: plugin.manifest.id, revision: 'r1' });
      ipc.mockRejectedValueOnce({ kind: 'Other', message: '暂时无法查询额度' });
      await act(async () => button('刷新额度').click());
      expect(host.textContent).not.toContain('剩余 0');
      expect(host.textContent).toContain('暂时无法查询额度');
      ipc.mockResolvedValueOnce({ remaining: 0.00006 });
      await act(async () => button('重新查询').click());
      expect(host.textContent).toContain('剩余 ' + (0.00006).toLocaleString(undefined, { maximumSignificantDigits: 17 }));
      expect(host.textContent).not.toContain('暂时无法查询额度');
      expect(host.textContent).not.toContain('重置时间');
    } finally {
      unsubscribe();
    }
  });

  it('无授权、缺声明、未选账号或登录过期时不提供查询', () => {
    for (const item of [
      { ...quotaPlugin, grants: ['account.use'] },
      { ...quotaPlugin, grants: ['account.quota'] },
      { ...quotaPlugin, manifest: plugin.manifest },
      { ...quotaPlugin, services: { ...state, accounts, activeAccount: null } },
      { ...quotaPlugin, services: { ...state, accounts, activeAccount: 'c' } },
    ]) {
      render(item);
      expect(host.textContent).not.toContain('查询额度');
    }
    expect(ipc).not.toHaveBeenCalled();
  });

  it('取消后不展示已经返回的旧结果，允许重新查询', async () => {
    render(quotaPlugin);
    const { requestId, resolve } = holdQuery();
    click('取消查询');
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId });
    await act(async () => resolve({ remaining: 7289 }));
    expect(host.textContent).not.toContain('剩余');
    expect(host.textContent).toContain('已取消查询');
    expect(button('查询额度').disabled).toBe(false);
  });

  it.each(['关闭', '换账号', '换包', '撤权', '凭据失效'])('%s 后取消请求，迟到的旧结果不会再出现', async (action) => {
    render(quotaPlugin);
    const { requestId, resolve } = holdQuery();
    switch (action) {
      case '关闭': render(quotaPlugin, { open: false }); break;
      case '换账号': render({ ...quotaPlugin, services: { ...state, accounts, activeAccount: 'b' } }); break;
      case '换包': render({ ...quotaPlugin, revision: 'r2' }); break;
      case '撤权': render({ ...quotaPlugin, grants: plugin.grants }); break;
      case '凭据失效': {
        const expired = accounts.map((a) => ({ ...a, needsLogin: true }));
        act(() => publishPluginList([{ ...quotaPlugin, services: { ...state, accounts: expired, activeAccount: 'a' } }]));
      }
    }
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId });
    await act(async () => resolve({ remaining: 1 }));
    expect(host.textContent).not.toContain('剩余 1');
  });
});
