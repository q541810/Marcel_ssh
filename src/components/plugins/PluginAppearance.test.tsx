// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { publishPluginList, type PluginManifest } from '@/lib/localPlugins';
import type { UiIcon, UiRegistration, UiState } from '@/lib/pluginUi';
import { uiToken } from '@/lib/pluginUiRegistry';
import { applyUiTheme, normalizeUiTheme } from '@/lib/uiTheme';
import { resolveTerminalColors } from '@/lib/terminalTheme';
import { resolveTerminalAppearance } from '@/mobile/mobileSettingsModel';
import type { AgentTask, Session } from '@/lib/types';
import { useSettingsStore } from '@/stores/settingsStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useTaskStore } from '@/stores/taskStore';
import { choosePluginTheme, currentPluginTheme, pluginThemeColors } from '@/stores/pluginTheme';
import { useUiTheme } from '@/hooks/useUiTheme';
import { UiThemeEditor } from '@/components/settings/UiThemeEditor';
import { useLiveSettingsPatch } from '@/components/settings/useLiveSettingsPatch';
import { pluginHostPermissions, pluginUiPermissions } from '@/components/settings/pluginUiPermissions';
import { PluginPermissions } from '@/components/settings/PluginPermissions';
import { PluginUiProvider } from './PluginUiProvider';
import { PluginSlot } from './PluginSlot';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));

const theme: UiRegistration = {
  pluginId: 'sample', pluginName: '界面包', revision: 'revision-a',
  contribution: {
    id: 'day', slot: 'app.theme', label: '米白', icon: 'palette',
    theme: { bg: '#fcf6ec', card: '#eff2f8', textHeading: '#141c28', accent: '#005579' },
  },
};
const signals: UiState[] = ['platform', 'theme', 'connections', 'tasks', 'currentTask'];
const state: UiRegistration = {
  pluginId: 'status', pluginName: '面板', revision: 'one', states: signals,
  contribution: {
    id: 'home', slot: 'app.status', label: '状态', inline: {
      kind: 'stack', children: [
        ...signals.map((signal) => ({ kind: 'state' as const, signal })),
        { kind: 'slot', id: 'other' },
        { kind: 'button', label: '提交', action: 'run' },
      ],
    },
  },
};
const child: UiRegistration = {
  pluginId: 'child', pluginName: '子插件', revision: 'one',
  contribution: {
    id: 'stat', slot: 'plugin:status:other', label: '内嵌状态',
    inline: { kind: 'state', signal: 'connections' },
  },
};
const session: Session = {
  id: 'private-session', connectionId: 'private-connection', status: 'connected', createdAt: '',
};
const task: AgentTask = {
  id: 'private-id', sessionId: session.id, conversationId: 'private-chat', prompt: 'private-prompt',
  mode: 'agent', status: 'waiting_approval', createdAt: '',
};
let data: UiRegistration[];
let root: Root;
let host: HTMLDivElement;
const onChange = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  localStorage.clear();
  applyUiTheme(normalizeUiTheme({ presetId: 'obsidian' }), false);
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  data = [];
  onChange.mockReset();
  useSettingsStore.setState({ loaded: true, settings: useSettingsStore.getInitialState().settings, preview: null });
  useSessionStore.setState({ sessions: { [session.id]: session, pending: { ...session, status: 'connecting' } } });
  useTaskStore.setState({ tasks: { [task.id]: task, placeholder: { ...task, sessionId: '' } }, activeTaskId: task.id });
  invoke.mockReset().mockImplementation(async (command) => {
    if (command === 'plugin_ui_list') return data;
    if (command === 'plugin_ui_run') return { output: '已提交' };
    throw new Error('不应调用 ' + command);
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  useTaskStore.setState({ tasks: {}, activeTaskId: null });
  useSessionStore.setState({ sessions: {} });
  useSettingsStore.setState({ loaded: false, preview: null });
  localStorage.clear();
  vi.unstubAllGlobals();
});

async function render(mobile: boolean, children: ReactNode) {
  await act(async () => root.render(<PluginUiProvider mobile={mobile}>{children}</PluginUiProvider>));
}

async function refresh(next: UiRegistration[]) {
  data = next;
  await act(async () => publishPluginList([]));
}

async function click(text: string) {
  const button = [...host.querySelectorAll('button')].find((item) => item.textContent?.includes(text));
  expect(button).toBeDefined();
  await act(async () => button!.click());
}

function Appearance() {
  useUiTheme();
  const { settings, preview } = useLiveSettingsPatch();
  const colors = preview?.terminalColors ?? settings.terminalColors;
  return (
    <>
      <output>{colors.background}</output>
      <UiThemeEditor value={preview?.uiTheme ?? settings.uiTheme} terminalColors={colors} onChange={onChange} />
      <PluginSlot name="app.status" />
    </>
  );
}

describe.each([false, true])('插件样式与状态，移动端 %s', (mobile) => {
  it('状态只给授权入口显示，子位置不继承，变动和撤销不向插件传值', async () => {
    data = [state, child];
    await render(mobile, <PluginSlot name="app.status" />);
    expect(host.textContent).toContain(mobile ? '设备系统Android' : '设备系统Windows');
    expect(host.textContent).toContain('已连接会话数1');
    expect(host.textContent).toContain('已连接会话数未授权');
    expect(host.textContent).toContain('运行中任务数1');
    expect(host.textContent).toContain('当前任务状态等待审批');
    expect(host.innerHTML).not.toContain('private-');
    act(() => {
      useSessionStore.setState({ sessions: {} });
      useTaskStore.setState({ tasks: { [task.id]: { ...task, status: 'completed' } } });
      applyUiTheme(normalizeUiTheme({ presetId: 'daylight' }), false);
    });
    expect(host.textContent).toContain('已连接会话数0');
    expect(host.textContent).toContain('运行中任务数0');
    expect(host.textContent).toContain('当前任务状态已完成');
    expect(host.textContent).toContain('界面明暗浅色');
    expect(invoke.mock.calls).toEqual([['plugin_ui_list']]);
    await click('提交');
    expect(invoke).toHaveBeenCalledWith('plugin_ui_run', expect.objectContaining({ input: '{"context":{},"values":{}}' }));
    await refresh([{ ...state, revision: 'two', states: [] }, child]);
    expect(host.textContent).not.toContain('已完成');
    expect(host.textContent).not.toContain('浅色');
    expect(host.textContent).toContain('当前任务状态未授权');
  });

  it('选择后界面和终端同步换色，基础设置和启动缓存保持原样，恢复与换包立即生效', async () => {
    data = [theme, state];
    const base = useSettingsStore.getState().settings;
    await render(mobile, <Appearance />);
    const rootStyle = document.documentElement.style;
    const background = () => rootStyle.getPropertyValue('--color-zinc-950');
    expect(background()).toBe(base.uiTheme.zones.bg);
    await click('米白');
    expect(background()).toBe('#fcf6ec');
    expect(host.textContent).toContain('界面明暗浅色');
    expect(host.querySelector('output')!.textContent).toBe(pluginThemeColors(theme)!.surface);
    expect(host.querySelector('[aria-label="插件配色"] [aria-pressed="true"] svg')).toBeTruthy();
    expect(useSettingsStore.getState().settings).toBe(base);
    expect(useSettingsStore.getState().preview).toBeNull();
    expect(localStorage.getItem('marcel.uiTheme.cache')).not.toContain('#fcf6ec');
    expect(localStorage.getItem('marcel.plugin.theme')).toBe(uiToken(theme));
    await click('恢复原配色');
    expect(background()).toBe(base.uiTheme.zones.bg);
    expect(host.querySelector('output')!.textContent).toBe(base.terminalColors.background);
    await click('米白');
    await refresh([{ ...theme, revision: 'replacement' }]);
    expect(background()).toBe(base.uiTheme.zones.bg);
    expect(localStorage.getItem('marcel.plugin.theme')).toBeNull();
    act(() => choosePluginTheme(uiToken(theme)));
    expect(currentPluginTheme()).toBeUndefined();
    await click('米白');
    await refresh([]);
    expect(background()).toBe(base.uiTheme.zones.bg);
    expect(host.textContent).not.toContain('插件配色');
    expect(onChange).not.toHaveBeenCalled();
    expect(invoke.mock.calls.every(([command]) => command === 'plugin_ui_list')).toBe(true);
  });

  it('重启仅从授权快照恢复，选择内置主题后取消本机插件配色', async () => {
    localStorage.setItem('marcel.plugin.theme', uiToken(theme));
    data = [theme];
    expect(currentPluginTheme()).toBeUndefined();
    await render(mobile, <Appearance />);
    expect(currentPluginTheme()?.token).toBe(uiToken(theme));
    await click('墨黑');
    expect(currentPluginTheme()).toBeUndefined();
    expect(localStorage.getItem('marcel.plugin.theme')).toBeNull();
    expect(onChange).toHaveBeenCalledWith(expect.objectContaining({ presetId: 'mono-dark' }), expect.anything());
  });

  it('深色主题允许白色主色，选中终端文字时前景和背景仍可区分', async () => {
    data = [{ ...theme, contribution: {
      ...theme.contribution, label: '暗夜',
      theme: { bg: '#000000', card: '#101010', textHeading: '#ffffff', accent: '#ffffff' },
    } }];
    await render(mobile, <Appearance />);
    await click('暗夜');
    const plugin = currentPluginTheme()!;
    const colors = mobile
      ? resolveTerminalAppearance(useSettingsStore.getState().settings, plugin).terminalColors
      : resolveTerminalColors(plugin.terminalColors);
    expect(colors.selectionBackground).toBe(mobile ? '#6366f1' : '#ffffff');
    expect(colors.selectionForeground).toBe(mobile ? '#ffffff' : '#000000');
  });

  it('重新读取失败立即恢复原配色，成功后只接受原授权修订', async () => {
    data = [theme];
    await render(mobile, <Appearance />);
    await click('米白');
    invoke.mockRejectedValueOnce(new Error('暂时无法读取'));
    await refresh([theme]);
    expect(currentPluginTheme()).toBeUndefined();
    expect(host.textContent).not.toContain('米白');
    expect(localStorage.getItem('marcel.plugin.theme')).toBe(uiToken(theme));
    await refresh([theme]);
    expect(currentPluginTheme()?.token).toBe(uiToken(theme));
    await refresh([{ ...theme, contribution: { ...theme.contribution, platforms: [mobile ? 'windows' : 'android'] } }]);
    expect(currentPluginTheme()).toBeUndefined();
    expect(host.textContent).not.toContain('米白');
  });
});

it('按本机入口展示状态权限，脚本或另一平台的节点不提供额外授权', async () => {
  const manifest: PluginManifest = {
    formatVersion: 1, id: 'app', name: '仪表盘', version: '1.0.0', api: '^2.7', runtime: 'ui',
    platforms: ['android', 'windows'], bufferBytes: 0, moduleSha256: '', actions: [], description: '',
    permissions: { required: ['ui:day'], optional: ['ui:stat', 'state:connections'] },
    ui: [theme.contribution, { ...child.contribution, platforms: ['windows'] }, {
      id: 'web', slot: 'app.workspace', label: '脚本',
      web: { html: '<state signal="connections"></state>', script: 'function render(){return "state:connections"}' },
    }],
  };
  const ui = pluginUiPermissions(manifest, 'windows');
  const permissions = pluginHostPermissions(ui);
  expect(permissions.get('state:connections')?.supported).toBe(true);
  expect(pluginHostPermissions(pluginUiPermissions(manifest, 'android')).get('state:connections')?.supported).toBe(false);
  await act(async () => root.render(<PluginPermissions manifest={manifest} platform="windows" ui={ui}
    host={permissions} grants={['ui:day', 'ui:stat']} onChange={onChange} />));
  expect(host.textContent).toContain('显示状态 · 已连接会话数');
  expect(host.textContent).toContain('不交给插件脚本');
  expect(host.textContent).not.toContain('点击按钮时仍可临时允许');
  const toggle = host.querySelector<HTMLButtonElement>('[aria-label="显示状态 · 已连接会话数"]');
  act(() => toggle!.click());
  expect(onChange).toHaveBeenCalledWith(['ui:day', 'ui:stat', 'state:connections']);
});

it('图标只取内置组件，异常配色不写入宿主样式', async () => {
  const button = (icon: UiIcon): UiRegistration => ({
    ...state, revision: icon, contribution: {
      id: 'tools', slot: 'app.status', label: '工具', icon, view: { kind: 'text', text: '查看' },
    },
  });
  data = [button('terminal')];
  await render(false, <PluginSlot name="app.status" />);
  const svg = () => host.querySelector('svg')!.outerHTML;
  const original = svg();
  await refresh([button('constructor' as UiIcon)]);
  expect(svg()).not.toBe(original);
  expect(svg()).not.toContain('constructor');
  const invalid = {
    ...theme, contribution: { ...theme.contribution, theme: { ...theme.contribution.theme!, accent: 'url(example)' } },
  };
  expect(pluginThemeColors(invalid)).toBeUndefined();
});
