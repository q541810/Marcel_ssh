// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import type { UiRegistration } from '@/lib/pluginUi';
import { publishPluginList } from '@/lib/localPlugins';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import { resetBackHandlers } from '@/lib/backHandler';
import { requestOpenAgentPanel } from '@/lib/agentPanelNav';
import { requestBottomTab } from '@/lib/bottomPanelNav';
import NavRail from '@/components/nav/NavRail';
import AppHeader from '@/components/layout/AppHeader';
import MobilePluginBar from '@/mobile/MobilePluginBar';
import MobilePluginFloat from '@/mobile/MobilePluginFloat';
import DesktopPluginFloat from './DesktopPluginFloat';
import { DesktopPluginSidebar, DesktopPluginWorkspace } from './DesktopPluginLayout';
import { PluginSettingsCategories } from '@/components/settings/PluginSettingsCategories';
import { PluginLayoutPreference } from '@/components/settings/PluginLayoutPreference';
import { SearchRegistryProvider } from '@/components/settings/helpers';
import { PluginLayoutSlot, PluginSlot } from './PluginSlot';
import { PluginUiProvider } from './PluginUiProvider';
import { mockPluginFrameDocument } from './pluginFrame.test-fixture';
import { PluginUiRuntime, type PluginPage } from './pluginUiRuntime';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const snapshot: UiRegistration[] = [];
const show = vi.fn<(page: PluginPage) => void>();
const windowDrag = vi.hoisted(() => vi.fn(() => ({ isMaximized: async () => false })));
const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));
vi.mock('@/components/HelpModal', () => ({ default: () => null }));
vi.mock('@/components/sftp/TransferQueue', () => ({ default: () => null }));
vi.mock('@/components/layout/MonoWorkspace', () => ({ MonoSwitch: () => null }));
vi.mock('@/components/layout/WindowControls', () => ({ default: () => null }));
vi.mock('@/components/layout/UpdatePill', () => ({ default: () => null }));
vi.mock('@/components/layout/SyncStatusButton', () => ({ default: () => null }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: windowDrag }));
vi.mock('@/stores/updateStore', () => ({
  useUpdateStore: { getState: () => ({ init: async () => undefined }) },
}));

function entry(slot: string, label: string, pluginId = 'example.note') {
  const item: UiRegistration = {
    pluginId,
    pluginName: '便签',
    revision: '1',
    contribution: {
      id: slot, slot, label,
      [slot === 'app.status' ? 'inline' : 'view']: { kind: 'text', text: label },
      shortcut: slot === 'app.command' && pluginId === 'example.note' ? 'Mod+Shift+Y' : undefined,
    },
  };
  snapshot.push(item);
  return item;
}

function runtime(mobile: boolean) {
  return { registry: buildUiRegistry(snapshot, mobile ? 'android' : 'windows'), mobile, show, reload: vi.fn() };
}

function tab(label: string) {
  const item = entry('app.workspace.tab', label);
  Object.assign(item.contribution, {
    id: 'tab-' + snapshot.length,
    view: { kind: 'stack', children: [
      { kind: 'input', id: 'note', label: label + '草稿' },
      { kind: 'button', action: 'submit', label: '提交' },
    ] },
  });
  return item;
}

function button(selector: string) {
  const result = document.querySelector<HTMLButtonElement>(selector);
  if (!result) throw new Error('缺少按钮 ' + selector);
  return result;
}

function enterText(input: HTMLInputElement, value: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('应用栏与插件工作台', () => {
  let root: Root;
  let container: HTMLDivElement;
  beforeEach(() => {
    invoke.mockReset().mockImplementation(async (command) => {
      if (command === 'plugin_ui_list') return [...snapshot];
      if (command === 'plugin_cancel') return true;
      throw new Error('意外 IPC ' + command);
    });
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      disconnect() {}
    });
    show.mockClear();
    windowDrag.mockClear();
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    snapshot.length = 0;
    resetBackHandlers();
    vi.unstubAllGlobals();
    vi.unstubAllEnvs();
  });

  function desktop() {
    act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(false)}>
        <AppHeader onToggleSidebar={vi.fn()} onToggleDock={vi.fn()} dockPanel="agent" />
        <NavRail activeId="builtin.sessions" onChange={vi.fn()} />
        <DesktopPluginFloat />
      </PluginUiRuntime.Provider>,
    ));
  }

  function mobile() {
    act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(true)}>
        <MobilePluginBar />
        <MobilePluginFloat />
      </PluginUiRuntime.Provider>,
    ));
  }

  async function renderWorkspace(phone: boolean, sidebarOpen = true, agentPrimary = false) {
    vi.stubEnv('TAURI_ENV_PLATFORM', phone ? 'android' : 'windows');
    await act(async () => root.render(
      <PluginUiProvider mobile={phone}>
        {phone ? <MobilePluginBar /> : (
          <>
            <NavRail activeId="builtin.sessions" onChange={vi.fn()} />
            <DesktopPluginSidebar open={sidebarOpen}><div>连接列表</div></DesktopPluginSidebar>
            <DesktopPluginWorkspace agentPrimary={agentPrimary}><input aria-label="宿主编辑器" defaultValue="未提交" /></DesktopPluginWorkspace>
          </>
        )}
      </PluginUiProvider>,
    ));
  }

  function openTab(phone: boolean, label: string) {
    const trigger = phone ? document.querySelector<HTMLButtonElement>('[role=dialog][aria-label="插件工作区"] [aria-label="打开其他插件"]')
      ?? button('[data-plugin-bar] button') : button('[title="插件工作台"]');
    act(() => trigger.click());
    const entries = document.querySelectorAll<HTMLButtonElement>('section[aria-label="工作区标签页"] button');
    const match = [...entries].find((item) => item.textContent?.startsWith(label));
    expect(match).toBeTruthy();
    act(() => match!.click());
  }

  function choosePanel(phone: boolean, group: string, index = 0) {
    act(() => button(phone ? '[data-plugin-bar] button' : '[title="插件工作台"]').click());
    const entries = document.querySelectorAll<HTMLButtonElement>(`section[aria-label="${group}"] button`);
    expect(entries[index]).toBeTruthy();
    act(() => entries[index].click());
  }

  function arrangePanel(mode: 'wrap' | 'replace', position: 'right' | 'bottom' = 'right') {
    const panel = entry('app.panel.' + position, '本机笔记');
    panel.contribution.view = { kind: 'input', id: 'memo', label: '嵌入草稿' };
    const layout = entry('app.workspace.body', '笔记工作区');
    delete layout.contribution.view;
    layout.contribution.mode = mode;
    layout.contribution.inline = {
      kind: position === 'right' ? 'row' : 'stack',
      children: [
        { kind: 'pane', id: panel.contribution.id },
        mode === 'wrap' ? { kind: 'content' } : { kind: 'native', id: 'main' },
      ],
    };
    return { layout, panel };
  }

  it.each(['wrap', 'replace'] as const)('桌面嵌入面板可放在主区前面，明确跳转和恢复都保留宿主实例（%s）', async (mode) => {
    const { panel } = arrangePanel(mode);
    await renderWorkspace(false);
    const editor = container.querySelector<HTMLInputElement>('[aria-label=宿主编辑器]')!;
    const memo = container.querySelector<HTMLInputElement>('[data-plugin-pane] [aria-label=嵌入草稿]')!;
    expect(memo.compareDocumentPosition(editor) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    enterText(memo, '单独表单');
    enterText(editor, '原生状态');
    act(() => requestBottomTab('file-manager'));
    expect(memo.isConnected).toBe(true);
    expect(memo.value).toBe('单独表单');
    act(() => button('[aria-label="恢复内置布局 · 主工作区"]').click());
    expect(memo.isConnected).toBe(false);
    expect(container.querySelector('[aria-label=宿主编辑器]')).toBe(editor);
    expect(editor.value).toBe('原生状态');
    act(() => button('[aria-label="使用插件布局 · 主工作区"]').click());
    expect(container.querySelector('[data-plugin-pane]')).not.toBeNull();
    snapshot[0] = { ...panel, revision: 'changed' };
    entry('app.panel.right', '另一插件同名入口', 'other');
    await act(async () => publishPluginList([]));
    expect(container.querySelector('[data-plugin-pane]')).toBeNull();
    expect(container.querySelector('[aria-label=宿主编辑器]')).toBe(editor);
    expect(editor.value).toBe('原生状态');
  });

  it('工作区收窄时只留面板入口，重新展开保留表单并撤销隐藏时的请求', async () => {
    const { panel } = arrangePanel('replace');
    let resize!: (width: number) => void;
    vi.stubGlobal('ResizeObserver', class {
      constructor(private notify: (entries: unknown[]) => void) {}
      observe(node: HTMLElement) {
        if (node.dataset.pluginLayout === 'app.workspace.body') {
          resize = (width) => this.notify([{ contentRect: { width } }]);
        }
      }
      disconnect() {}
    });
    panel.contribution.view = { kind: 'stack', children: [
      panel.contribution.view!, { kind: 'button', label: '立即整理', action: 'tidy' },
    ] };
    await renderWorkspace(false);
    const memo = container.querySelector<HTMLInputElement>('[data-plugin-pane] [aria-label=嵌入草稿]')!;
    enterText(memo, '只属于面板');
    let finish!: (value: { output: string }) => void;
    invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    act(() => button('[data-plugin-pane] button').click());
    const request = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_ui_run')![1];
    expect(request.contributionId).toBe(panel.contribution.id);
    expect(JSON.parse(request.input)).toEqual({ context: {}, values: { memo: '只属于面板' } });
    act(() => resize(420));
    expect(memo.disabled).toBe(true);
    expect(memo.closest('[hidden]')).not.toBeNull();
    expect(button('[aria-label^="打开面板"]')).toBeTruthy();
    expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: request.requestId });
    await act(async () => finish({ output: '迟到的回包' }));
    act(() => button('[aria-label^="打开面板"]').click());
    expect(container.querySelectorAll('[aria-label=嵌入草稿]')).toHaveLength(1);
    expect(memo.closest('[hidden]')).toBeNull();
    expect(memo.value).toBe('只属于面板');
    enterText(memo, '窄屏继续编辑');
    act(() => button('[aria-label^="收起面板"]').click());
    expect(memo.disabled).toBe(true);
    act(() => resize(960));
    expect(memo.disabled).toBe(false);
    expect(memo.closest('[hidden]')).toBeNull();
    expect(memo.value).toBe('窄屏继续编辑');
    expect(container.textContent).not.toContain('迟到的回包');
  });

  it.each(['right', 'bottom'] as const)('手机只显示面板入口，返回键只关一层，布局撤权同时关闭派生页（%s）', async (position) => {
    const { layout } = arrangePanel('replace', position);
    vi.stubEnv('TAURI_ENV_PLATFORM', 'android');
    await act(async () => root.render(
      <PluginUiProvider mobile>
        <PluginLayoutSlot name="app.workspace.body" revealPart="main">
          <input aria-label="手机主区" defaultValue="草稿" />
        </PluginLayoutSlot>
      </PluginUiProvider>,
    ));
    const editor = container.querySelector('[aria-label=手机主区]');
    expect(editor).toBeTruthy();
    expect(container.querySelector('[data-plugin-pane]')).toBeNull();
    expect(container.querySelector('[aria-label=嵌入草稿]')).toBeNull();
    const open = async () => {
      act(() => button('[aria-label^="打开面板"]').click());
      await act(async () => { await vi.dynamicImportSettled(); });
      expect(document.querySelector('[data-plugin-ui-shell] [aria-label=嵌入草稿]')).toBeTruthy();
      expect(!!document.querySelector('[data-region=mobile-plugin-shell]')).toBe(position === 'right');
    };
    await open();
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(window.__marcelHandleBack?.()).toBe(false);
    const closed = document.querySelector(position === 'right' ? '[data-region=mobile-plugin-shell]' : '[data-plugin-ui-shell]');
    act(() => {
      if (position === 'right') Simulate.animationEnd(closed!);
      else closed!.dispatchEvent(new Event('animationend', { bubbles: true }));
    });
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
    await open();
    snapshot.splice(snapshot.indexOf(layout), 1);
    await act(async () => publishPluginList([]));
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
    expect(window.__marcelHandleBack?.() ?? false).toBe(false);
    expect(container.querySelector('[aria-label=手机主区]')).toBe(editor);
  });

  it('平台不支持时移除只含面板的嵌套分组，不占用主区宽度', () => {
    const { layout, panel } = arrangePanel('replace');
    panel.contribution.platforms = ['android'];
    layout.contribution.inline = { kind: 'row', children: [
      { kind: 'native', id: 'main' },
      { kind: 'stack', children: [{ kind: 'row', children: [{ kind: 'pane', id: panel.contribution.id }] }] },
    ] };
    act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(false)}>
        <DesktopPluginWorkspace><span>主区内容</span></DesktopPluginWorkspace>
      </PluginUiRuntime.Provider>,
    ));
    const row = container.querySelector('[data-plugin-layout] [data-plugin-ui-inline] > div')!;
    expect(row.textContent).toBe('主区内容');
    expect(row.children).toHaveLength(1);
    expect(container.querySelector('[data-plugin-pane]')).toBeNull();
  });

  it('桌面窄屏给主区留出宽度，脚本页入口也与主区分行显示', () => {
    vi.stubGlobal('innerWidth', 420);
    const { panel } = arrangePanel('replace');
    delete panel.contribution.view;
    panel.contribution.web = { html: '<p>手动打开</p>' };
    act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(false)}>
        <DesktopPluginWorkspace><span>主区内容</span></DesktopPluginWorkspace>
      </PluginUiRuntime.Provider>,
    ));
    const group = button('[aria-label^="打开面板"]').parentElement!;
    expect(group.textContent).toContain('主区内容');
    expect(group.classList.contains('flex-col')).toBe(true);
    expect(show).not.toHaveBeenCalled();
  });

  it('只含面板的布局在本机没有已授权入口时恢复主区，保留脚本页手动打开', () => {
    const { layout, panel } = arrangePanel('replace');
    layout.contribution.inline = { kind: 'pane', id: panel.contribution.id };
    panel.contribution.platforms = ['android'];
    const render = () => act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(false)}>
        <DesktopPluginWorkspace><span>原有主区</span></DesktopPluginWorkspace>
      </PluginUiRuntime.Provider>,
    ));
    render();
    expect(container.textContent).toBe('原有主区');
    delete panel.contribution.platforms;
    delete panel.contribution.view;
    panel.contribution.web = { html: '<p>手动打开</p>', script: 'throw new Error()' };
    render();
    expect(container.querySelector('iframe')).toBeNull();
    expect(show).not.toHaveBeenCalled();
    act(() => button('[aria-label^="打开面板"]').click());
    expect(show).toHaveBeenCalledWith(expect.objectContaining({ entry: panel, context: {} }));
    expect(show.mock.calls[0][0].parents[0].contribution.id).toBe(layout.contribution.id);
  });

  it('桌面右侧、底部和主标签各自保留表单，撤权只释放对应面板', async () => {
    const first = entry('app.panel.right', '笔记', 'a');
    first.contribution.view = { kind: 'input', id: 'note', label: '面板草稿' };
    entry('app.panel.right', '计时', 'b');
    entry('app.panel.bottom', '统计');
    tab('任务');
    await renderWorkspace(false);
    const editor = container.querySelector('[aria-label=宿主编辑器]');
    expect(document.querySelector('[data-plugin-panel]')).toBeNull();
    choosePanel(false, '右侧面板');
    const input = document.querySelector<HTMLInputElement>('[aria-label=面板草稿]')!;
    enterText(input, '半成品');
    choosePanel(false, '底部面板');
    choosePanel(false, '右侧面板', 1);
    expect(input.disabled).toBe(true);
    expect(document.querySelectorAll('[data-plugin-panel]')).toHaveLength(2);
    expect(document.querySelector('[data-plugin-panel=bottom]')!.textContent).toContain('统计');
    openTab(false, '任务');
    act(() => button('[data-plugin-panel=right] [role=tab]').click());
    expect(input.value).toBe('半成品');
    expect(input.disabled).toBe(false);
    snapshot.splice(0, 1);
    await act(async () => publishPluginList([]));
    expect(input.isConnected).toBe(false);
    expect(document.querySelector('[data-plugin-panel=right] [aria-selected=true]')).toBeNull();
    expect(document.querySelector('[data-plugin-panel=bottom] [aria-selected=true]')).not.toBeNull();
    act(() => button('[aria-label="关闭标签页 · 统计"]').click());
    expect(document.querySelector('[data-plugin-panel=bottom]')).toBeNull();
    act(() => button('[aria-label="返回主界面"]').click());
    expect(container.querySelector('[aria-label=宿主编辑器]')).toBe(editor);
    expect(invoke.mock.calls.every(([command]) => command === 'plugin_ui_list')).toBe(true);
  });

  it('桌面快捷键打开相应的停靠面板，不打断主工作区，换包后旧键失效', async () => {
    const panel = entry('app.panel.bottom', '记录');
    panel.contribution.shortcut = 'Mod+Shift+Y';
    await renderWorkspace(false);
    const open = () => act(() => {
      document.body.dispatchEvent(new KeyboardEvent('keydown', {
        key: 'Y', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true,
      }));
    });
    open();
    expect(container.querySelector('[data-plugin-panel=bottom]')).not.toBeNull();
    expect(container.querySelector('[aria-label=宿主编辑器]')!.closest('[hidden]')).toBeNull();
    snapshot[0] = { ...panel, revision: '2', contribution: { ...panel.contribution, shortcut: undefined } };
    await act(async () => publishPluginList([]));
    open();
    expect(container.querySelector('[data-plugin-panel=bottom]')).toBeNull();
  });

  it.each([false, true])('桌面明确跳转到主区域时收起插件标签并恢复被替换的目标，保留标签草稿（主区助手 %s）', async (agentPrimary) => {
    const body = entry('app.workspace.body', '替换视图');
    delete body.contribution.view;
    body.contribution.mode = 'replace';
    body.contribution.inline = { kind: 'text', text: '替换视图' };
    tab('便签');
    await renderWorkspace(false, true, agentPrimary);
    openTab(false, '便签');
    const draft = document.querySelector<HTMLInputElement>('[aria-label=便签草稿]')!;
    enterText(draft, '待续');
    const jump = () => act(() => {
      if (agentPrimary) requestOpenAgentPanel(true);
      else requestBottomTab('file-manager');
    });
    jump();
    expect(container.querySelector('[aria-label=宿主编辑器]')!.closest('[hidden]')).toBeNull();
    expect(draft.disabled).toBe(true);
    expect(draft.value).toBe('待续');
    act(() => button('[aria-label="使用插件布局 · 主工作区"]').click());
    expect(container.querySelector('[aria-label=宿主编辑器]')).toBeNull();
    jump();
    expect(container.querySelector('[aria-label=宿主编辑器]')).not.toBeNull();
  });

  it('外层布局隐藏时撤销嵌套插件的在途请求和独立下拉菜单，恢复后不弹出旧层', async () => {
    const options = entry('app.sidebar.inline', '选择');
    delete options.contribution.view;
    options.contribution.inline = { kind: 'select', id: 'size', label: '大小', options: ['大', '小'] };
    const action = entry('app.sidebar.inline', '执行', 'example.run');
    delete action.contribution.view;
    action.contribution.inline = { kind: 'button', action: 'run', label: '执行' };
    const render = () => act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(false)}>
        <PluginLayoutSlot name="app.workspace.body"><PluginSlot name="app.sidebar.inline" /></PluginLayoutSlot>
      </PluginUiRuntime.Provider>,
    ));
    const scroll = Element.prototype.scrollIntoView;
    Element.prototype.scrollIntoView = vi.fn();
    onTestFinished(() => { Element.prototype.scrollIntoView = scroll; });
    render();
    let finish!: (output: { output: string }) => void;
    invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    act(() => button('[aria-label^="执行 ·"] button').click());
    const request = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_ui_run')![1];
    act(() => button('[aria-label=大小]').click());
    expect(document.querySelector('[role=listbox]')).not.toBeNull();
    const layout = entry('app.workspace.body', '工作台');
    delete layout.contribution.view;
    layout.contribution.mode = 'replace';
    layout.contribution.inline = { kind: 'text', text: '替代区域' };
    render();
    expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: request.requestId });
    expect(document.querySelector('[role=listbox]')).toBeNull();
    await act(async () => finish({ output: '已过期' }));
    act(() => button('[data-plugin-layout-toggle]').click());
    expect(button('[aria-label=大小]').getAttribute('aria-expanded')).toBe('false');
    expect(container.textContent).not.toContain('已过期');
  });

  it.each([false, true])('本机插件管理可一次恢复所有布局，不动插件权限和其它入口（手机 %s）', async (phone) => {
    const layout = entry('app.workspace.body', '替换');
    delete layout.contribution.view;
    layout.contribution.mode = 'replace';
    layout.contribution.inline = { kind: 'text', text: '自定义工作区' };
    entry('settings.category', '配色');
    vi.stubEnv('TAURI_ENV_PLATFORM', phone ? 'android' : 'windows');
    const render = (key: string) => act(async () => root.render(
      <PluginUiProvider key={key} mobile={phone}>
        <PluginLayoutSlot name="app.workspace.body"><span>原生工作区</span></PluginLayoutSlot>
        <SearchRegistryProvider><PluginLayoutPreference desktop={!phone} /></SearchRegistryProvider>
        <PluginSettingsCategories mobile={phone} />
      </PluginUiProvider>,
    ));
    await render('session1');
    expect(container.textContent).toContain('自定义工作区');
    act(() => button('[aria-label=本次使用内置布局]').click());
    expect(container.textContent).toContain('原生工作区');
    expect(container.querySelector('[data-plugin-layout-toggle]')).toBeNull();
    expect(container.querySelector('[aria-label=插件设置]')).not.toBeNull();
    snapshot[0] = { ...layout, revision: '2' };
    await act(async () => publishPluginList([]));
    expect(container.textContent).toContain('原生工作区');
    await render('session2');
    expect(container.textContent).toContain('自定义工作区');
    expect(invoke.mock.calls.every(([command]) => command === 'plugin_ui_list')).toBe(true);
  });

  it.each([
    ['app.panel.right', '全屏面板', true],
    ['app.panel.bottom', '底部面板', false],
  ] as const)('手机 %s 由宿主接管返回手势，撤权不会残留遮罩', async (slot, title, full) => {
    entry(slot, '统计');
    await renderWorkspace(true);
    choosePanel(true, title);
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(document.querySelector('[aria-label="统计 · 本机插件 便签"]')).not.toBeNull();
    expect(!!document.querySelector('[data-region=mobile-plugin-shell]')).toBe(full);
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(window.__marcelHandleBack?.()).toBe(false);
    snapshot.length = 0;
    await act(async () => publishPluginList([]));
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
    expect(document.querySelector('[data-plugin-bar]')).toBeNull();
  });

  it.each([false, true])('设置分类保留宿主草稿，标明插件来源，撤权立即退回（手机 %s）', async (phone) => {
    const page = entry('settings.category', '同步', 'prefs.one');
    page.contribution.view = { kind: 'text', text: '独立设置页' };
    entry('settings.category', '不支持的平台', 'prefs.two').contribution.platforms = [phone ? 'windows' : 'android'];
    vi.stubEnv('TAURI_ENV_PLATFORM', phone ? 'android' : 'windows');
    await act(async () => root.render(
      <PluginUiProvider mobile={phone}>
        <input aria-label="内置设置" defaultValue="未保存" />
        <PluginSettingsCategories mobile={phone} />
      </PluginUiProvider>,
    ));
    const input = container.querySelector('input')!;
    expect(container.querySelectorAll('button')).toHaveLength(1);
    expect(container.textContent).toContain('prefs.one');
    expect(container.textContent).not.toContain('独立设置页');
    act(() => button('[aria-label=插件设置] button').click());
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(document.querySelector('[data-plugin-ui-shell]')!.textContent).toContain('独立设置页');
    snapshot.length = 0;
    await act(async () => publishPluginList([]));
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
    expect(window.__marcelHandleBack?.() ?? false).toBe(false);
    expect(container.querySelector('input')).toBe(input);
    expect(input.value).toBe('未保存');
    expect(container.querySelector('[aria-label=插件设置]')).toBeNull();
  });

  it.each([false, true])('标题和侧栏均可恢复，独立入口仍可进入（手机 %s）', (phone) => {
    for (const slot of ['app.header', 'app.sidebar.body']) {
      const item = entry(slot, slot);
      delete item.contribution.view;
      item.contribution.inline = { kind: 'text', text: '替换内容 ' + slot };
      item.contribution.mode = 'replace';
    }
    entry('app.command', '查找');
    if (phone) {
      mobile();
      act(() => button('[data-plugin-bar] [aria-haspopup=dialog]').click());
    } else {
      act(() => root.render(
        <PluginUiRuntime.Provider value={runtime(false)}>
          <AppHeader onToggleSidebar={vi.fn()} onToggleDock={vi.fn()} dockPanel="agent" />
          <NavRail activeId="builtin.sessions" onChange={vi.fn()} />
          <DesktopPluginSidebar open><div>连接列表</div></DesktopPluginSidebar>
        </PluginUiRuntime.Provider>,
      ));
      expect(container.querySelector('[title=切换侧边栏]')).not.toBeNull();
      expect(container.querySelector('[title=插件工作台]')).not.toBeNull();
    }
    expect(document.body.textContent).toContain('替换内容 app.header');
    expect(document.body.textContent).toContain('替换内容 app.sidebar.body');
    act(() => button('[aria-label="恢复内置布局 · 侧边栏内容"]').click());
    expect(document.body.textContent).toContain(phone ? '查找' : '连接列表');
    act(() => button('[aria-label="恢复内置布局 · 应用标题栏"]').click());
    expect(document.body.textContent).not.toContain('替换内容');
  });

  it('包裹、替换和撤权均保留原生编辑器，专用设置页不允许替换', async () => {
    const render = (exclusive = false) => act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(false)}>
        <DesktopPluginWorkspace exclusive={exclusive}><input aria-label="原生编辑器" /></DesktopPluginWorkspace>
      </PluginUiRuntime.Provider>,
    ));
    render();
    const input = container.querySelector('input')!;
    enterText(input, '尚未提交');
    input.focus();
    input.setSelectionRange(1, 3);
    const item = entry('app.workspace.body', '面板');
    delete item.contribution.view;
    item.contribution.mode = 'wrap';
    item.contribution.inline = { kind: 'stack', children: [{ kind: 'text', text: '上方' }, { kind: 'content' }] };
    render();
    expect(document.activeElement).toBe(input);
    expect([input.selectionStart, input.selectionEnd]).toEqual([1, 3]);
    expect(container.textContent).toContain('上方');
    item.contribution.mode = 'replace';
    item.contribution.inline = { kind: 'text', text: '接管' };
    item.revision = '2';
    render();
    expect(input.isConnected).toBe(false);
    expect(container.textContent).toContain('接管');
    render(true);
    expect(container.querySelector('input')).toBe(input);
    expect(container.textContent).not.toContain('接管');
    render(false);
    act(() => button('[data-plugin-layout-toggle]').click());
    expect(container.querySelector('input')).toBe(input);
    expect(input.value).toBe('尚未提交');
    act(() => button('[data-plugin-layout-toggle]').click());
    snapshot.length = 0;
    render();
    expect(container.querySelector('input')).toBe(input);
    expect(input.value).toBe('尚未提交');
    expect(container.querySelector('[data-plugin-layout-toggle]')).toBeNull();
  });

  it('替换时仅放回声明的原生部件，插件请求没有原文，恢复时中止迟到回包', async () => {
    const item = entry('agent.composer', '简洁编辑');
    delete item.contribution.view;
    item.contribution.mode = 'replace';
    item.contribution.inline = { kind: 'row', children: [
      { kind: 'native', id: 'editor' }, { kind: 'button', label: '运行', action: 'run' },
    ] };
    const render = (revealOriginal: boolean) => act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(true)}>
        <PluginLayoutSlot name="agent.composer" revealOriginal={revealOriginal}
          context={{ raw: '原文' }} parts={{ editor: <textarea defaultValue="正文" />, tools: <span>工具栏</span> }}
          afterCustom={(visible) => <span>{Array.from(visible).join('/')}</span>} />
      </PluginUiRuntime.Provider>,
    ));
    render(false);
    const editor = document.querySelector('textarea');
    expect(editor?.value).toBe('正文');
    expect(container.textContent).toContain('editor');
    expect(container.textContent).not.toContain('工具栏');
    let finish!: (output: { output: string }) => void;
    invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    act(() => button('[data-plugin-ui-inline] button').click());
    const args = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_ui_run')![1];
    expect(JSON.parse(args.input)).toEqual({ context: {}, values: {} });
    render(true);
    expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: args.requestId });
    render(false);
    expect(container.textContent).toContain('工具栏');
    expect(document.querySelector('textarea')).toBe(editor);
    await act(async () => finish({ output: '旧操作' }));
    expect(container.textContent).not.toContain('旧操作');
  });

  it.each([false, true])('工作区切换、收起保留表单，关闭不复用草稿，撤权不自动打开另一个插件（手机 %s）', async (phone) => {
    const first = tab('甲');
    tab('乙');
    tab('单端').contribution.platforms = [phone ? 'windows' : 'android'];
    await renderWorkspace(phone);
    const host = container.querySelector<HTMLInputElement>('[aria-label=宿主编辑器]');
    const draft = () => document.querySelector<HTMLInputElement>('[aria-label=甲草稿]')!;
    openTab(phone, '甲');
    expect(document.body.textContent).not.toContain('单端');
    expect(host?.parentElement?.hidden ?? true).toBe(true);
    enterText(draft(), '私有草稿');
    openTab(phone, '乙');
    expect(draft().disabled).toBe(true);
    expect(draft().closest('[role=tabpanel]')?.hasAttribute('hidden')).toBe(true);
    expect(document.querySelectorAll('[role=tab]')).toHaveLength(2);
    act(() => {
      button('[role=tab][aria-selected=true]').dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
    });
    expect(draft().disabled).toBe(false);
    expect(draft().value).toBe('私有草稿');
    if (phone) {
      act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
      expect(window.__marcelHandleBack?.()).toBe(false);
      const shell = document.querySelector<HTMLElement>('[data-region=mobile-plugin-workspace]')!;
      act(() => Simulate.animationEnd(shell));
      expect(shell.style.display).toBe('none');
    } else {
      act(() => button('[aria-label="返回主界面"]').click());
      expect(host?.parentElement?.hidden).toBe(false);
      expect(container.querySelector('[aria-label=宿主编辑器]')).toBe(host);
      expect(host?.value).toBe('未提交');
    }
    openTab(phone, '甲');
    expect(document.querySelectorAll('[role=tab]')).toHaveLength(2);
    expect(draft().value).toBe('私有草稿');
    act(() => button('[aria-label="关闭标签页 · 甲"]').click());
    expect(draft()).toBeNull();
    expect(button('[role=tab][aria-selected=true]').textContent).toContain('乙');
    openTab(phone, '甲');
    expect(draft().value).toBe('');
    snapshot[0] = { ...first, revision: '2' };
    await act(async () => publishPluginList([]));
    expect(draft()).toBeNull();
    expect(document.querySelector('[role=tab][aria-selected=true]')).toBeNull();
    expect(window.__marcelHandleBack?.()).toBe(false);
    snapshot.length = 0;
    await act(async () => publishPluginList([]));
    expect(document.querySelector('[role=tablist]')).toBeNull();
    expect(document.querySelector('[data-region=mobile-plugin-workspace]')).toBeNull();
    expect(invoke.mock.calls.every(([cmd]) => cmd === 'plugin_ui_list')).toBe(true);
  });

  it.each([false, true])('隐藏标签终止在途操作，晚到的结果不污染再次打开的表单（手机 %s）', async (phone) => {
    tab('备注');
    await renderWorkspace(phone);
    openTab(phone, '备注');
    const input = document.querySelector<HTMLInputElement>('[aria-label=备注草稿]')!;
    enterText(input, '用户填写');
    let resolve!: (response: { output: string }) => void;
    const pending = new Promise<{ output: string }>((done) => { resolve = done; });
    invoke.mockReturnValueOnce(pending);
    act(() => button('[role=tabpanel] button').click());
    const args = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_ui_run')![1];
    expect(JSON.parse(args.input)).toEqual({ context: {}, values: { note: '用户填写' } });
    act(() => button('[aria-label="返回主界面"]').click());
    expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: args.requestId });
    await act(async () => resolve({ output: '过期结果' }));
    openTab(phone, '备注');
    expect(input.value).toBe('用户填写');
    expect(document.body.textContent).not.toContain('过期结果');
  });

  it.each([false, true])('宿主操作等待授权核对时收起，不接受迟到跳转，回到同一标签仍能使用（手机 %s）', async (phone) => {
    const first = tab('甲');
    const next = tab('乙');
    first.hostOperations = ['ui.open'];
    first.contribution.view = { kind: 'host', operation: 'ui.open', label: '切到乙', input: next.contribution.id };
    await renderWorkspace(phone);
    openTab(phone, '甲');
    const navigate = button('[role=tabpanel] button');
    let finish!: () => void;
    invoke.mockReturnValueOnce(new Promise<void>((done) => { finish = done; }));
    await act(async () => { navigate.click(); });
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_check_host', expect.objectContaining({ operation: 'ui.open' }));
    expect(navigate.disabled).toBe(true);
    act(() => button('[aria-label="返回主界面"]').click());
    await act(async () => finish());
    expect(document.querySelector('[role=tab][aria-selected=true]')).toBeNull();
    openTab(phone, '甲');
    expect(navigate.disabled).toBe(false);
    invoke.mockResolvedValueOnce(undefined);
    await act(async () => { navigate.click(); });
    expect(button('[role=tab][aria-selected=true]').textContent).toContain('乙');
  });

  it('手机首次打开带选项的标签页，返回依次关闭选择器、收起工作区，再交还底层', async () => {
    const item = tab('外观');
    item.contribution.view = { kind: 'select', id: 'size', label: '尺寸', options: ['大', '小'] };
    await renderWorkspace(true);
    openTab(true, '外观');
    await act(async () => { await vi.dynamicImportSettled(); });
    act(() => button('[role=tabpanel] [aria-haspopup=dialog]').click());
    expect(document.querySelector('[role=radiogroup]')).not.toBeNull();
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(document.querySelector('[role=dialog][aria-label="插件工作区"]')).not.toBeNull();
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(document.querySelector('[role=dialog][aria-label="插件工作区"]')).toBeNull();
    expect(window.__marcelHandleBack?.()).toBe(false);
  });

  it.each([false, true])('内嵌 Web 组件切换、收起工作区保留输入与线程，关闭或在后台断连则释放（手机 %s）', async (phone) => {
    const stub = mockPluginFrameDocument();
    onTestFinished(() => stub.mockRestore());
    const post = vi.fn();
    const terminate = vi.fn();
    vi.stubGlobal('Worker', class {
      onmessage?: (event: { data: { html: string } }) => void;
      postMessage({ data }: { data: { html: string } }) {
        post(data);
        this.onmessage?.({ data: { html: data.html } });
      }
      terminate = terminate;
    });
    const home = tab('图表');
    home.contribution.view = { kind: 'component', id: 'graph', version: '^1' };
    home.components = [{ id: 'graph', pluginId: 'example.charts', revision: '1', selection: 's1', required: false }];
    tab('备注');
    const chart = entry('ui.component', '折线图', 'example.charts');
    chart.contribution = { id: 'graph', slot: 'ui.component', label: '折线图', version: '1.0.0',
      web: { html: '<input name="title">', script: 'function render({html}) { return html }' } };
    await renderWorkspace(phone);
    openTab(phone, '图表');
    await act(async () => { await vi.dynamicImportSettled(); });
    const frame = () => document.querySelector<HTMLIFrameElement>('[role=tabpanel] iframe')!;
    const first = frame();
    await act(async () => { first.dispatchEvent(new Event('load')); });
    enterText(first.contentDocument!.querySelector('input')!, '未保存');
    openTab(phone, '备注');
    expect(terminate).not.toHaveBeenCalled();
    openTab(phone, '图表');
    act(() => button('[aria-label="返回主界面"]').click());
    openTab(phone, '图表');
    expect(frame()).toBe(first);
    expect(frame().contentDocument!.querySelector('input')?.value).toBe('未保存');
    expect(post).toHaveBeenCalledTimes(1);
    act(() => button('[aria-label="关闭标签页 · 图表"]').click());
    expect(terminate).toHaveBeenCalledTimes(1);
    openTab(phone, '图表');
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(post).toHaveBeenCalledTimes(2);
    openTab(phone, '备注');
    snapshot[0] = { ...home, components: [] };
    await act(async () => publishPluginList([]));
    expect(terminate).toHaveBeenCalledTimes(2);
    expect(frame()).toBeNull();
    snapshot[0] = home;
    await act(async () => publishPluginList([]));
    expect(post).toHaveBeenCalledTimes(2);
    expect(frame()).toBeNull();
    await act(async () => { button('[role=tab][aria-label^="图表"]').click(); });
    expect(post).toHaveBeenCalledTimes(3);
  });

  it.each([false, true])('自定义网页只在打开后创建隔离线程，切换不重建、关闭或撤权则释放（手机 %s）', async (phone) => {
    const stub = mockPluginFrameDocument();
    onTestFinished(() => stub.mockRestore());
    const post = vi.fn();
    const terminate = vi.fn();
    vi.stubGlobal('Worker', class {
      postMessage = post;
      terminate = terminate;
    });
    const web = tab('图表');
    delete web.contribution.view;
    web.contribution.web = { html: '<p>趋势</p>', script: 'render' };
    tab('备注');
    await renderWorkspace(phone);
    expect(post).not.toHaveBeenCalled();
    openTab(phone, '图表');
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(post).toHaveBeenCalledTimes(1);
    expect(post.mock.calls[0][0].data).toMatchObject({ context: {}, values: {}, event: 'mount' });
    const frame = document.querySelector('[role=tabpanel] iframe');
    expect(frame?.getAttribute('sandbox')).toBe('allow-same-origin');
    openTab(phone, '备注');
    expect(terminate).not.toHaveBeenCalled();
    openTab(phone, '图表');
    expect(document.querySelector('[role=tabpanel] iframe')).toBe(frame);
    expect(post).toHaveBeenCalledTimes(1);
    await act(async () => { button('[aria-label="关闭标签页 · 图表"]').click(); });
    expect(terminate).toHaveBeenCalledTimes(1);
    openTab(phone, '图表');
    expect(post).toHaveBeenCalledTimes(2);
    snapshot.splice(0, 1);
    await act(async () => publishPluginList([]));
    expect(terminate).toHaveBeenCalledTimes(2);
    expect(document.querySelector('[role=tabpanel] iframe')).toBeNull();
  });

  it.each([false, true])('仅有侧栏内嵌区也可直接使用，隐藏、撤权都收起控件（手机 %s）', async (phone) => {
    const item = entry('app.sidebar.inline', '进度');
    delete item.contribution.view;
    item.contribution.inline = { kind: 'badge', text: '处理中' };
    await renderWorkspace(phone);
    if (phone) act(() => button('[data-plugin-bar] button').click());
    expect(document.body.textContent).toContain('处理中');
    expect(document.body.textContent).toContain(item.pluginId);
    expect(document.body.textContent).not.toContain('没有匹配');
    if (phone) {
      act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    } else {
      await renderWorkspace(false, false);
      expect(container.textContent).toContain('连接列表');
    }
    expect(document.body.textContent).not.toContain('处理中');
    if (phone) act(() => button('[data-plugin-bar] button').click());
    else await renderWorkspace(false);
    expect(document.body.textContent).toContain('处理中');
    snapshot.length = 0;
    await act(async () => publishPluginList([]));
    expect(document.body.textContent).not.toContain('处理中');
    expect(window.__marcelHandleBack?.()).toBe(false);
  });

  it('无应用级插件时两端不占位，选中文件才有的命令不混入工作台', () => {
    entry('files.menu', '文件预览');
    desktop();
    expect(container.querySelector('[title="插件工作台"]')).toBeNull();
    expect(container.querySelector('.plugin-top-status')).toBeNull();
    mobile();
    expect(container.childElementCount).toBe(0);
  });

  it('同一个包可只为桌面提供命令、只为手机提供悬浮入口', () => {
    entry('app.command', '翻译').contribution.platforms = ['windows'];
    entry('app.floating', '速记').contribution.platforms = ['android'];
    desktop();
    expect(container.querySelector('[title="插件工作台"]')).not.toBeNull();
    expect(container.textContent).not.toContain('速记');
    mobile();
    expect(container.querySelector('[aria-label="插件栏"]')).toBeNull();
    expect(container.textContent).toContain('速记');
  });

  it('桌面侧栏可直接打开插件，状态栏内点按不会拖动窗口', () => {
    const item = entry('app.sidebar', '便签（工作）');
    entry('app.status', '已保存');
    desktop();
    const status = container.querySelector('.plugin-top-status')!;
    expect(status.textContent).toBe('已保存');
    act(() => {
      status.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
      container.querySelector<HTMLButtonElement>('[title^="便签（工作）"]')!.click();
    });
    expect(windowDrag).not.toHaveBeenCalled();
    expect(show).toHaveBeenCalledWith({ entry: item, context: {}, parents: [] });
  });

  it('桌面滚轮可翻到其余状态，不接管长表单的纵向滚动', () => {
    entry('app.status', '用量');
    desktop();
    const status = container.querySelector('.plugin-top-status')!;
    Object.defineProperties(status, {
      scrollWidth: { value: 640 }, clientWidth: { value: 210 },
      scrollHeight: { value: 28, configurable: true }, clientHeight: { value: 28 },
    });
    status.dispatchEvent(new WheelEvent('wheel', { deltaY: 80, bubbles: true }));
    expect(status.scrollLeft).toBe(80);
    Object.defineProperty(status, 'scrollHeight', { value: 80 });
    status.dispatchEvent(new WheelEvent('wheel', { deltaY: 50, bubbles: true }));
    expect(status.scrollLeft).toBe(80);
  });

  it('桌面多个悬浮入口可用键盘选择，选择后焦点回到统一按钮', () => {
    const first = entry('app.floating', '计算');
    entry('app.floating', '图例', 'example.plot');
    desktop();
    const launcher = container.querySelector<HTMLButtonElement>('[aria-label="悬浮插件"]')!;
    act(() => launcher.click());
    expect(launcher.getAttribute('aria-expanded')).toBe('true');
    const search = document.querySelector('input[type=search]')!;
    expect(document.activeElement).toBe(search);
    act(() => {
      search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(show).toHaveBeenCalledWith({ entry: first, context: {}, parents: [] });
    expect(document.activeElement).toBe(launcher);
  });

  it('桌面能按插件标识检索同名命令，输入法选词不会启动插件', () => {
    entry('app.command', '查找');
    const second = entry('app.command', '查找', 'example.more');
    entry('app.workspace', '工作笔记');
    desktop();
    const launcher = container.querySelector<HTMLButtonElement>('[title="插件工作台"]')!;
    act(() => launcher.click());
    const search = document.querySelector<HTMLInputElement>('input[type=search]')!;
    expect(document.activeElement).toBe(search);
    expect(document.querySelector('kbd')?.textContent).toBe('Ctrl+Shift+Y');
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, 'MORE');
      search.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(document.querySelectorAll('[role=dialog] section button')).toHaveLength(1);
    const enter = (isComposing: boolean) => act(() => {
      search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, isComposing }));
    });
    enter(true);
    expect(show).not.toHaveBeenCalled();
    enter(false);
    expect(show).toHaveBeenCalledOnce();
    expect(show).toHaveBeenCalledWith({ entry: second, context: {}, parents: [] });
    expect(document.activeElement).toBe(launcher);
  });

  it('工作台的输入和按钮激活不会把回车传到底层，Escape 可正常退出', () => {
    entry('app.workspace', '笔记');
    desktop();
    const launcher = container.querySelector<HTMLButtonElement>('[title="插件工作台"]')!;
    const received = vi.fn();
    document.addEventListener('keydown', received);
    const press = (target: Element, key: string) => act(() => {
      target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
    });
    try {
      press(launcher, 'Enter');
      act(() => launcher.click());
      const panel = document.querySelector('[data-plugin-ui-workbench]')!;
      const search = panel.querySelector('input')!;
      const item = panel.querySelector('button')!;
      press(search, 'ArrowDown');
      expect(document.activeElement).toBe(item);
      press(item, 'Enter');
      expect(received).not.toHaveBeenCalled();
      press(item, 'Escape');
      expect(launcher.getAttribute('aria-pressed')).toBe('false');
    } finally {
      document.removeEventListener('keydown', received);
    }
  });

  it('手机通过抽屉访问命令，不抢软键盘，返回只关闭一层', () => {
    const item = entry('app.command', '查找');
    entry('app.status', '已保存');
    entry('app.sidebar', '统计');
    mobile();
    expect(container.textContent).toContain('已保存');
    const launcher = container.querySelector('button')!;
    act(() => launcher.click());
    const sheet = document.querySelector('[role=dialog]')!;
    expect(sheet.textContent).toContain('统计');
    expect(sheet.querySelector('kbd')).toBeNull();
    expect(document.activeElement).not.toBe(sheet.querySelector('input'));
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(launcher.getAttribute('aria-expanded')).toBe('false');
    expect(window.__marcelHandleBack?.()).toBe(false);
    act(() => launcher.click());
    act(() => {
      sheet.querySelector('input')!.dispatchEvent(new KeyboardEvent('keydown', {
        key: 'Escape', bubbles: true, cancelable: true,
      }));
    });
    expect(launcher.getAttribute('aria-expanded')).toBe('false');
    act(() => launcher.click());
    act(() => {
      document.querySelector<HTMLButtonElement>('section[aria-label="命令"] button')!.click();
    });
    expect(show).toHaveBeenCalledWith({ entry: item, context: {}, parents: [] });
    expect(launcher.getAttribute('aria-expanded')).toBe('false');
  });

  it('手机撤掉最后一个入口时收起工作台，重新授权不会自动弹出', () => {
    entry('app.workspace', '画板');
    mobile();
    act(() => container.querySelector('button')!.click());
    snapshot.length = 0;
    mobile();
    expect(document.querySelector('[role=dialog]')).toBeNull();
    expect(window.__marcelHandleBack?.()).toBe(false);
    entry('app.workspace', '画板');
    mobile();
    expect(document.querySelector('[role=dialog]')).toBeNull();
  });

  it('手机把多个悬浮入口收成一个按钮，选择工具打开对应页面', () => {
    const item = entry('app.floating', '换算');
    mobile();
    act(() => container.querySelector('button')!.click());
    expect(show).toHaveBeenCalledWith({ entry: item, context: {}, parents: [] });
    show.mockClear();
    const other = entry('app.floating', '词典', 'example.other');
    mobile();
    expect(container.querySelectorAll('button')).toHaveLength(1);
    act(() => container.querySelector('button')!.click());
    expect(show).not.toHaveBeenCalled();
    const buttons = document.querySelectorAll<HTMLButtonElement>('section[aria-label="悬浮入口"] button');
    expect(buttons).toHaveLength(2);
    act(() => buttons[1].click());
    expect(show).toHaveBeenCalledWith({ entry: other, context: {}, parents: [] });
  });

  it('手机拖动悬浮入口受可用区域约束，不会误触打开', () => {
    entry('app.floating', '换算');
    mobile();
    const button = container.querySelector('button')!;
    const thumb = button.parentElement!;
    const track = thumb.parentElement!;
    Object.defineProperty(track, 'clientHeight', { value: 120 });
    button.setPointerCapture = vi.fn();
    function pointer(type: string, clientY: number) {
      const event = new MouseEvent(type, { bubbles: true, clientY });
      Object.assign(event, { isPrimary: true, pointerId: 7 });
      button.dispatchEvent(event);
    }
    act(() => {
      pointer('pointerdown', 400);
      pointer('pointermove', 500);
      pointer('pointerup', 500);
      button.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(thumb.style.top).toBe('100%');
    expect(show).not.toHaveBeenCalled();
    act(() => {
      pointer('pointerdown', 460);
      pointer('pointerup', 460);
      button.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(show).toHaveBeenCalledOnce();
  });
});
