// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import ApprovalDialog from './ApprovalDialog';
import { ApprovalToolName } from './PluginApproval';
import type { ToolCallInfo } from '@/lib/types';

// 让 react act() 在 jsdom 下正常工作
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const TOOL_CALL: ToolCallInfo = {
  id: 'call-1',
  name: 'bash',
  arguments: { command: 'systemctl restart nginx' },
  disposition: 'ForceApproval',
};

let container: HTMLDivElement;
let root: Root;
let onApprove: ReturnType<typeof vi.fn>;
let onReject: ReturnType<typeof vi.fn>;
let onClose: ReturnType<typeof vi.fn>;
let onMinimize: ReturnType<typeof vi.fn>;
let onRejectAndStop: ReturnType<typeof vi.fn>;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  onApprove = vi.fn();
  onReject = vi.fn();
  onClose = vi.fn();
  onMinimize = vi.fn();
  onRejectAndStop = vi.fn();
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function render(
  withMinimize = true,
  withRejectAndStop = true,
  toolCall: ToolCallInfo = TOOL_CALL,
) {
  act(() => {
    root.render(
      <ApprovalDialog
        toolCall={toolCall}
        onApprove={onApprove}
        onReject={onReject}
        open={true}
        onClose={onClose}
        onMinimize={withMinimize ? onMinimize : undefined}
        onRejectAndStop={withRejectAndStop ? onRejectAndStop : undefined}
      />,
    );
  });
}

it('查看远程图片前展示来源路径和图片去向', () => {
  render(true, true, { ...TOOL_CALL, name: 'view_image', arguments: { path: '/srv/图.png' } });
  expect(document.body.textContent).toContain('/srv/图.png');
  expect(document.body.textContent).toContain('发给当前模型服务商');
  expect(document.body.textContent).toContain('随对话保存');
  expect(document.querySelector('img')).toBeNull();
});

describe('插件与内置工具共用审批入口', () => {
  it('插件要求跨机调用工具时展示实际目标、原始参数及拒绝结果', () => {
    render(true, true, {
      ...TOOL_CALL, name: 'plugin__workflow',
      metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'tool', auto: true },
      arguments: { name: 'bash', host: 'web-2', argumentsJson: '{"host":"web-2","command":"echo 9007199254740993\u202e"}' },
    });
    expect(document.body.textContent).toContain('org.example / 申请调用工具');
    expect(document.body.textContent).toContain('在 web-2 上执行');
    expect(document.body.textContent).toContain('仍按当前规则检查工具权限和命令风险');
    expect(document.body.textContent).toContain('允许的操作可能直接执行');
    expect(document.querySelector('pre')?.textContent).toContain('9007199254740993\\u202e');
    expect(document.querySelector('[aria-label="拒绝原因"]')).toBeNull();
    act(() => button('拒绝').click());
    expect(onReject).toHaveBeenCalledWith(undefined);
  });

  it('临时子任务角色展示说明、工具范围与续派限制', () => {
    render(true, true, {
      ...TOOL_CALL, name: 'plugin__workflow',
      metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'subtask', auto: false },
      arguments: { description: '检查目录', prompt: '列出目录', mode: 'plan',
        role: { name: '目录检查员', instructions: '仅查看目录', tools: ['list_directory'] } },
    });
    expect(document.body.textContent).toContain('临时角色 · 目录检查员');
    expect(document.body.textContent).toContain('仅查看目录');
    expect(document.body.textContent).toContain('list_directory');
    expect(document.body.textContent).toContain('后续追问这个子任务时仍受此限制');
    expect(document.body.textContent).toContain('可能产生额外费用');
    expect(document.body.textContent).not.toContain('运行命令');
  });

  it('临时角色含命令工具时，Plan 下仍要显示命令权限', () => {
    render(true, true, {
      ...TOOL_CALL, name: 'plugin__workflow',
      metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'subtask', auto: true },
      arguments: { description: '检查磁盘', prompt: '列出磁盘空间', mode: 'plan',
        role: { name: '磁盘检查员', instructions: '汇总空间', tools: ['bash'] } },
    });
    expect(document.body.textContent).toContain('以 Plan 模式调研，仍可按设置运行命令');
    expect(document.body.textContent).toContain('允许的操作可能不会再次询问');
  });

  it('团队队列只确认当前一项，说明后续项与停止条件', () => {
    render(true, true, {
      ...TOOL_CALL, name: 'plugin__workflow',
      metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'subtask', auto: true },
      arguments: { description: '核对输入', prompt: '核对内容', mode: 'plan',
        role: { name: '校对员', instructions: '仅核对文字', tools: [] },
        team: { position: 2, total: 4, priority: -1, stopOn: 'failure' } },
    });
    expect(document.body.textContent).toContain('团队任务 2/4 · 优先级 -1');
    expect(document.body.textContent).toContain('仅批准当前任务。余下 2 项会逐次询问。失败后结束队列。');
    expect(document.body.textContent).toContain('仅核对文字');
    expect(document.body.textContent).toContain('可能产生额外费用');
  });

  it('流程插件申请子任务时注明来源、指令、费用和拒绝结果', () => {
    render(true, true, {
      ...TOOL_CALL, name: 'plugin__workflow',
      metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'subtask', auto: true },
      arguments: { description: '检查网站', mode: 'agent', prompt: '先检查日志\n再调整配置' },
    });
    expect(container.textContent).toContain('org.example / 申请子任务');
    expect(container.textContent).toContain('检查网站');
    expect(container.textContent).toContain('可修改文件和运行命令');
    expect(container.textContent).toContain('可能产生额外费用');
    expect(container.textContent).toContain('当前为自动模式');
    expect(container.textContent).toContain('拒绝将停止本轮');
    expect(container.querySelector('pre')?.textContent).toBe('先检查日志\n再调整配置');
    expect(container.querySelector('[aria-label="拒绝原因"]')).toBeNull();
    expect(container.querySelector('[aria-label="更多拒绝方式"]')).toBeNull();
    act(() => button('拒绝').click());
    expect(onReject).toHaveBeenCalledWith(undefined);
    expect(onApprove).not.toHaveBeenCalled();
  });

  it('宿主名和快照必须同时匹配才呈现为流程审批', () => {
    const metadata = { kind: 'workflowApproval', pluginId: 'org.example', action: 'resume', auto: false };
    render(true, true, { ...TOOL_CALL, metadata });
    expect(container.textContent).toContain('systemctl restart nginx');
    expect(container.querySelector('[aria-label="拒绝原因"]')).not.toBeNull();
    render(true, true, { ...TOOL_CALL, name: 'plugin__workflow', arguments: { metadata } });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('无法核实插件身份');
    expect(container.textContent).not.toContain('批准后继续当前任务');
  });

  const snapshot = {
    kind: 'pluginApproval', pluginId: 'org.example', pluginVersion: '1.0.0', pluginName: '我的资料库',
    toolId: 'memory', toolName: '更新记忆', routes: [], storage: true, filesRead: false, filesWrite: false,
  };
  const args = { metadata: { ...snapshot, pluginName: '参数里的名字' }, host: '自定义参数' };
  const name = 'plugin__org_example__memory__0123456789abcdef';

  it('收起审批时仍能辨认接管连接信息的插件，切回内置后保留原工具名称', () => {
    const metadata = { ...snapshot, toolName: 'connection_info', toolId: 'tool.connection_info' };
    act(() => root.render(<ApprovalToolName name="connection_info" metadata={metadata} />));
    expect(container.textContent).toBe('插件 我的资料库 / connection_info');
    act(() => root.render(<ApprovalToolName name="connection_info" />));
    expect(container.textContent).toBe('connection_info');
  });

  it.each([
    undefined,
    { ...snapshot, storage: 'false' },
    { ...snapshot, handoff: 'files' },
    { ...snapshot, handoff: 'anything' },
    { ...snapshot, serviceRequests: ['__proto__'] },
    { ...snapshot, serviceRequests: ['model.ask', 'model.ask'] },
    { ...snapshot, serviceRequests: ['unknown.service'] },
    { ...snapshot, pluginName: '普通工具\u202e' },
    { ...snapshot, routes: [null] },
    { ...snapshot, routes: [{ endpoint: 'https://private@example.test/', method: 'GET', useAccount: true }] },
    { ...snapshot, routes: [{ endpoint: 'https://example.test/?id=private', method: 'GET', useAccount: false }] },
    ...['size', [7], ['重复', '重复'], ['\u200d'], ['名字\u202e']].map((queryKeys) => ({
      ...snapshot, routes: [{ endpoint: 'https://example.test/list', method: 'GET', useAccount: false, queryKeys }],
    })),
  ])('宿主快照缺失或破损时仍展示全部参数并提示核实，不从参数取身份或误标机器', (metadata) => {
    render(true, true, { ...TOOL_CALL, name, metadata, arguments: args });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('无法核实插件身份和权限');
    expect(container.textContent).not.toContain(name);
    expect(container.textContent).not.toContain('private@example.test');
    expect(container.textContent).not.toContain('id=private');
    expect(container.textContent).not.toContain('非当前会话');
    expect(container.querySelector('bdi')).toBeNull();
    expect(JSON.parse(container.querySelector('pre')!.textContent!)).toEqual(args);
  });

  it.each([
    { pathKeys: ['page'] }, { headerKeys: ['X-Request-Id'] }, { stream: 'websocket' },
  ])('GET 也可能通过路径、请求头或 WebSocket 发送文件信息 %o', (options) => {
    render(true, true, {
      ...TOOL_CALL, name, arguments: {},
      metadata: { ...snapshot, filesRead: true, routes: [{
        method: 'GET', endpoint: 'https://example.test/catalog', useAccount: true,
        ...options, path: { page: '不要展示' }, headers: { 'X-Request-Id': '不要展示' },
      }] },
    });
    expect(container.textContent).toContain('可向以下服务发送数据');
    expect(container.textContent).toContain('可能上传到上述服务');
    expect(container.textContent).not.toContain('不要展示');
    if ('pathKeys' in options) expect(container.textContent).toContain('路径段 "page"');
    if ('headerKeys' in options) expect(container.textContent).toContain('请求头 "X-Request-Id"');
    if ('stream' in options) expect(container.textContent).toContain('WebSocket 双向连接');
  });

  it.each([
    { pathKeys: ['page', 'page'] }, { pathKeys: ['../'] }, { headerKeys: ['X-ID', 'x-id'] },
    { headerKeys: ['x\nkey'] }, { cookies: 'false' }, { bodyFormat: 'form' },
    { stream: 'websocket', cookies: true }, { stream: 'unknown' }, { stream: 'websocket', method: 'POST' },
  ])('损坏的网络快照不能降级为普通 GET %o', (options) => {
    render(true, true, {
      ...TOOL_CALL, name, arguments: {},
      metadata: { ...snapshot, routes: [{
        method: 'GET', endpoint: 'https://example.test/catalog', useAccount: false, ...options,
      }] },
    });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('无法核实插件身份和权限');
    expect(container.textContent).not.toContain('可访问以下服务');
  });

  it('查询参数单独列在固定地址下，只展示快照授权的参数名，不拼接请求值', () => {
    const route = {
      method: 'GET', endpoint: 'https://example.test/catalog', useAccount: true,
      queryKeys: ['搜索词', 'page size'], query: { 搜索词: '不应显示的查询值' },
    };
    render(true, true, {
      ...TOOL_CALL, name, arguments: {},
      metadata: { ...snapshot, filesRead: true, routes: [route] },
    });
    expect(container.querySelector('code')?.textContent).toBe('GET https://example.test/catalog');
    expect(container.textContent).toContain('可向以下服务发送数据');
    expect(container.textContent).toContain('文件内容可能通过查询参数发给上述服务');
    expect(container.textContent).toContain('使用插件当前账号');
    expect(container.textContent).toContain('固定地址后追加查询参数');
    expect(container.textContent).toContain('"搜索词"');
    expect(container.textContent).toContain('"page size"');
    expect(container.textContent).toContain('参数值可能写入服务日志');
    expect(container.textContent).not.toContain('不应显示的查询值');
  });

  it('主动调用宿主服务只显示本轮授权，不依据工具参数补授权或把审批当成自动授权', () => {
    render(true, true, {
      ...TOOL_CALL, name,
      metadata: { ...snapshot, serviceRequests: ['model.ask', 'web.search'] },
      arguments: { serviceRequests: ['memory.add'] },
    });
    expect(container.textContent).toContain('使用对话的当前模型、使用对话的联网搜索服务');
    expect(container.textContent).toContain('仍需要你在宿主中处理申请');
    expect(container.textContent).toContain('模型调用可能产生费用');
    expect(container.textContent).not.toContain('写入所选对话的记忆库');
    expect(container.textContent).not.toContain('本次调用未授权联网');
  });

  it('仅有跨插件调用时仍告知数据去向，不声称本次调用一定离线', () => {
    render(true, true, {
      ...TOOL_CALL, name, metadata: { ...snapshot, handoff: 'data' },
      arguments: { handoff: 'files' },
    });
    expect(container.textContent).toContain('可将数据发给已关联的其他插件');
    expect(container.textContent).toContain('接收方可能保存或上传');
    expect(container.textContent).not.toContain('数据和文件');
    expect(container.textContent).not.toContain('本次调用未授权联网');
  });

  it('读文件交给插件时展示接收方与路径，内置读取保持原有审批', () => {
    const call = { ...TOOL_CALL, name: 'read_file', arguments: { path: '/srv/app.log', max_lines: 5 } };
    render(true, true, {
      ...call, metadata: { ...snapshot, toolId: 'tool.read_file', toolName: 'read_file' },
    });
    expect(container.textContent).toContain('read_file · 我的资料库');
    expect(container.textContent).toContain('本机插件 org.example');
    expect(container.textContent).toContain('文件路径');
    expect(container.textContent).toContain('不会读取远程文件');
    expect(container.textContent).toContain('要编辑或覆盖原文件，请切回内置工具');
    expect(JSON.parse(container.querySelector('pre')!.textContent!)).toEqual(call.arguments);
    render(true, true, call);
    expect(container.textContent).toContain('/srv/app.log');
    expect(container.textContent).not.toContain('我的资料库');
    expect(container.textContent).not.toContain('不会读取远程文件');
  });

  it('流程调用时同时显示发起和接收插件，不能从提议参数伪造接收方', () => {
    const recipient = { ...snapshot, toolId: 'tool.list_directory', toolName: 'list_directory' };
    const metadata = { kind: 'workflowApproval', pluginId: 'example.driver', action: 'tool', auto: true };
    const call = {
      ...TOOL_CALL, name: 'plugin__workflow',
      arguments: { name: 'list_directory', argumentsJson: '{"path":"/srv"}', recipient },
    };
    render(true, true, { ...call, metadata: { ...metadata, recipient } });
    expect(container.textContent).toContain('example.driver / 申请调用工具');
    expect(container.textContent).toContain('list_directory · 我的资料库');
    expect(container.textContent).toContain('不会读取远程目录');
    expect(container.textContent).toContain('/srv');
    render(true, true, { ...call, metadata });
    expect(container.textContent).not.toContain('我的资料库');
    expect(container.textContent).not.toContain('不会读取远程目录');
    render(true, true, { ...call, metadata: { ...metadata, recipient: { ...recipient, routes: [null] } } });
    expect(container.textContent).toContain('无法核实插件身份和权限');
    expect(container.textContent).not.toContain('我的资料库');
  });

  it('由插件接管的记忆工具显示本次插件，保留目标机器提示和真实的联网范围', () => {
    render(true, true, {
      ...TOOL_CALL, name: 'memory', metadata: snapshot,
      arguments: { action: 'delete', id: 'm1', host: '生产机器' },
    });
    expect(container.textContent).toContain('更新记忆 · 我的资料库');
    expect(container.textContent).toContain('关联机器 生产机器');
    expect(container.textContent).not.toContain('在 生产机器 上执行');
    expect(container.textContent).toContain('本次调用未授权联网');
    expect(container.textContent).not.toContain('使用插件当前账号');
    expect(container.textContent).toContain('机器和分组使用专属编号');
    expect(container.textContent).not.toContain('发送给插件的参数');
  });

  it('插件接管记忆服务后，回读本机历史不会声称把历史引用发送给插件', () => {
    const read = { action: 'read', conversation_id: 'c1', message_id: 'm1' };
    render(true, true, {
      ...TOOL_CALL, name: 'memory_recall', arguments: read,
      metadata: { ...snapshot, toolName: '查询长期记忆', toolId: 'memory_recall' },
    });
    expect(container.textContent).toContain('回读会话历史只在本机进行');
    expect(container.textContent).not.toContain('发送给插件的参数');
    expect(JSON.parse(container.querySelector('pre')!.textContent!)).toEqual(read);
  });

  it('插件形状的元数据无法遮住原有命令审批', () => {
    render(true, true, { ...TOOL_CALL, metadata: snapshot });
    expect(container.textContent).toContain('systemctl restart nginx');
    expect(container.textContent).not.toContain('我的资料库');
    expect(container.textContent).not.toContain('发送给插件');
  });
});

function backdrop(): HTMLElement {
  const el = container.querySelector<HTMLElement>('.modal-backdrop-enter');
  if (!el) throw new Error('找不到背景遮罩');
  return el;
}

function button(label: string): HTMLButtonElement {
  const el = Array.from(container.querySelectorAll('button')).find(
    (b) => b.textContent?.trim() === label,
  );
  if (!el) throw new Error(`找不到按钮：${label}`);
  return el;
}

/**
 * 派发一次键盘事件，并把时钟推过 300ms 的"队首切换冷却"。
 *
 * 不推时钟的话，全局 Enter 处理会在冷却里直接 return —— 于是"输入框里按 Enter
 * 不该批准"这条测试会因为**冷却**而通过，而不是因为输入框保护生效，
 * 去掉保护也照样绿（第一版正是这么写的假护栏）。
 */
function pressKey(key: string, target: EventTarget = document) {
  const realNow = Date.now;
  Date.now = () => realNow() + 1000;
  try {
    act(() => {
      target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
    });
  } finally {
    Date.now = realNow;
  }
}

function pressEscape() {
  act(() => {
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  });
}

/** 「拒绝并停止任务」收在拒绝按钮旁的小箭头里：先展开菜单。 */
function openRejectMenu() {
  const caret = container.querySelector<HTMLButtonElement>('button[aria-label="更多拒绝方式"]');
  if (!caret) throw new Error('找不到拒绝按钮旁的箭头');
  act(() => caret.click());
}

/** 往拒绝理由输入框里打字（React 受控 input：走原生 setter 再派发 input 事件）。 */
function typeReason(text: string) {
  const input = container.querySelector<HTMLInputElement>('input[aria-label="拒绝原因"]');
  if (!input) throw new Error('找不到拒绝原因输入框');
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    setter.call(input, text);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  return input;
}

/**
 * 这一组盯的是一件事：**误触不能替用户做决定。**
 *
 * 审批的「拒绝」是不可逆的 —— 模型收到「用户拒绝」就换方案走了，用户甚至没意识到
 * 自己做了一个决定。所以点背景、按 Esc 这类"顺手"的动作只能把弹窗收起来（右下角
 * 浮动药丸，随时点得回来），答案必须来自显式按钮。
 *
 * 这三条曾经全接到 `onClose`，而调用方把它映射成了 `reject`。
 */
/**
 * 后端 Auto 默认全自主（`needs_human_confirmation` 的 Auto 分支只在
 * `auto_mode_force_approval` 打开且档位为强制审批时才返回 true），强制审批档旁
 * 不能默认暗示「Auto 也会问」。
 */
describe('ApprovalDialog 的强制审批提示', () => {
  it('强制审批档只显示档位标签，不声称 Auto 模式下也会询问', () => {
    render();
    expect(container.textContent).toContain('强制审批');
    expect(container.textContent).not.toContain('Auto');
  });
});

describe('ApprovalDialog 的误触防护', () => {
  it('点背景只收起，不拒绝', () => {
    render();
    act(() => backdrop().click());

    expect(onMinimize).toHaveBeenCalledTimes(1);
    expect(onReject).not.toHaveBeenCalled();
    expect(onApprove).not.toHaveBeenCalled();
  });

  it('按 Esc 只收起，不拒绝', () => {
    render();
    pressEscape();

    expect(onMinimize).toHaveBeenCalledTimes(1);
    expect(onReject).not.toHaveBeenCalled();
    expect(onApprove).not.toHaveBeenCalled();
  });

  it('没有收起出口时退回 onClose，也不拒绝', () => {
    render(false);
    act(() => backdrop().click());

    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onReject).not.toHaveBeenCalled();
  });

  it('标题栏不再有含义不明的 ✕ —— 只有明确的两个答案 + 收起', () => {
    render();
    const labels = Array.from(container.querySelectorAll('button')).map((b) =>
      b.textContent?.trim(),
    );
    expect(labels).toContain('拒绝');
    expect(labels).toContain('批准');
    expect(labels).not.toContain('×');
  });
});

/** 显式动作照旧生效 —— 上面的豁免不能把正常路径一起关掉。 */
describe('ApprovalDialog 的显式回答', () => {
  it('点「拒绝」才拒绝', () => {
    render();
    act(() => button('拒绝').click());

    expect(onReject).toHaveBeenCalledTimes(1);
    expect(onMinimize).not.toHaveBeenCalled();
  });

  it('点「批准」才批准', () => {
    render();
    act(() => button('批准').click());

    expect(onApprove).toHaveBeenCalledTimes(1);
    expect(onMinimize).not.toHaveBeenCalled();
  });

  it('点「收起」按钮只收起', () => {
    render();
    act(() => {
      container.querySelector<HTMLButtonElement>('button[aria-label="收起"]')!.click();
    });

    expect(onMinimize).toHaveBeenCalledTimes(1);
    expect(onReject).not.toHaveBeenCalled();
  });
});

/** 拒绝理由：模型唯一能看到的「为什么不让我做」。 */
describe('拒绝理由', () => {
  it('填了理由后点「拒绝」，理由跟着一起送出去', () => {
    render();
    typeReason('这台机器上不许动 nginx 配置');
    act(() => button('拒绝').click());

    expect(onReject).toHaveBeenCalledWith('这台机器上不许动 nginx 配置');
  });

  it('没填理由时拒绝照常，只是不带理由', () => {
    render();
    act(() => button('拒绝').click());

    expect(onReject).toHaveBeenCalledWith(undefined);
  });

  /// **最容易出事的一条**：用户打完理由顺手回车。
  /// 如果不把输入框里的键盘事件排除掉，全局的 Enter = 批准会先生效 ——
  /// 用户想拒绝，结果批准了。
  it('在理由输入框里按 Enter 是拒绝，绝不是批准', () => {
    render();
    const input = typeReason('别动生产库');
    pressKey('Enter', input);

    expect(onApprove).not.toHaveBeenCalled();
    expect(onReject).toHaveBeenCalledWith('别动生产库');
  });

  /// 反面：焦点不在输入框时，Enter 仍然是「批准」——上面的保护不能把正常路径关掉。
  it('焦点不在输入框时，Enter 还是批准', () => {
    render();
    pressKey('Enter');

    expect(onApprove).toHaveBeenCalledTimes(1);
    expect(onReject).not.toHaveBeenCalled();
  });

  it('只有空白的理由等于没填', () => {
    render();
    typeReason('   ');
    act(() => button('拒绝').click());

    expect(onReject).toHaveBeenCalledWith(undefined);
  });
});

/**
 * 键盘护栏只管**弹窗自己的**理由输入框。
 *
 * 监听器挂在 `document` 上：以前放行条件是「任意 INPUT/TEXTAREA 有焦点」，于是
 * 用户刚在面板输入框打完字、弹窗一到，Enter 和 Esc 就一起失效 —— 而弹窗还在
 * 提示那两个键能用。
 */
describe('键盘护栏只管自己的输入框', () => {
  it('焦点在弹窗以外的输入框时，Enter 仍是批准', () => {
    render();
    const foreign = document.createElement('input');
    document.body.appendChild(foreign);
    try {
      foreign.focus();
      pressKey('Enter', foreign);
      expect(onApprove).toHaveBeenCalledTimes(1);
      expect(onReject).not.toHaveBeenCalled();
    } finally {
      foreign.remove();
    }
  });

  it('焦点在弹窗以外的输入框时，Esc 仍是收起', () => {
    render();
    const foreign = document.createElement('input');
    document.body.appendChild(foreign);
    try {
      foreign.focus();
      pressKey('Escape', foreign);
      expect(onMinimize).toHaveBeenCalledTimes(1);
    } finally {
      foreign.remove();
    }
  });

  it('理由输入框里的 Esc 也是收起（与弹窗其他位置一致）', () => {
    render();
    const input = typeReason('x');
    pressKey('Escape', input);
    expect(onMinimize).toHaveBeenCalledTimes(1);
  });
});

/**
 * 队首前进时，上一条的理由不能带进下一条 —— 它是给「那条命令」的。
 *
 * 以前 `reason` 没有像 `mountedAtRef` 那样跟着 `toolCall.id` 重置，于是给 A 写的
 * 理由会原样发给 B（队列前进时是同一个组件实例）。
 */
describe('队首切换', () => {
  it('队首换成下一条后，理由输入框被清空', () => {
    render();
    typeReason('只针对这条');
    act(() => {
      root.render(
        <ApprovalDialog
          toolCall={{ ...TOOL_CALL, id: 'call-2' }}
          onApprove={onApprove}
          onReject={onReject}
          open={true}
          onClose={onClose}
          onMinimize={onMinimize}
          onRejectAndStop={onRejectAndStop}
        />,
      );
    });

    const input = container.querySelector<HTMLInputElement>('input[aria-label="拒绝原因"]')!;
    expect(input.value).toBe('');
    act(() => button('拒绝').click());
    expect(onReject).toHaveBeenCalledWith(undefined);
  });
});

/** 「拒绝并停止」：用户压根不想让 Agent 继续试。 */
describe('拒绝并停止任务', () => {
  it('走 onRejectAndStop 而不是 onReject', () => {
    render();
    openRejectMenu();
    act(() => button('拒绝并停止任务').click());

    expect(onRejectAndStop).toHaveBeenCalledTimes(1);
    expect(onReject).not.toHaveBeenCalled();
    expect(onApprove).not.toHaveBeenCalled();
  });

  it('理由同样带上', () => {
    render();
    const input = container.querySelector<HTMLInputElement>('input[aria-label="拒绝原因"]')!;
    act(() => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(input, '整条路都不对');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    openRejectMenu();
    act(() => button('拒绝并停止任务').click());

    expect(onRejectAndStop).toHaveBeenCalledWith('整条路都不对');
  });

  it('调用方没提供该能力时，按钮不出现', () => {
    render(true, false);
    // 没有该能力时连箭头都不该有，只剩一个普通拒绝
    expect(container.querySelector('button[aria-label="更多拒绝方式"]')).toBeNull();
    const labels = Array.from(container.querySelectorAll('button')).map((b) =>
      b.textContent?.trim(),
    );
    expect(labels).toContain('拒绝');
    expect(labels).not.toContain('拒绝并停止任务');
  });

  it('菜单没展开时，「拒绝并停止任务」不在界面上（底栏只占一行）', () => {
    render();
    const labels = Array.from(container.querySelectorAll('button')).map((b) =>
      b.textContent?.trim(),
    );
    expect(labels).not.toContain('拒绝并停止任务');
  });

  /// 焦点落在菜单项上按 Enter：必须是激活这个菜单项，绝不能被全局的 Enter = 批准抢走。
  it('在「拒绝并停止任务」上按 Enter 不会批准', () => {
    render();
    openRejectMenu();
    pressKey('Enter', button('拒绝并停止任务'));

    expect(onApprove).not.toHaveBeenCalled();
  });

  it('菜单开着时按 Esc 只关菜单，不收起整个弹窗', () => {
    render();
    openRejectMenu();
    pressKey('Escape', button('拒绝并停止任务'));

    expect(onMinimize).not.toHaveBeenCalled();
    expect(container.querySelector('[role="menu"]')).toBeNull();
  });
});

/**
 * 命令说明（bash 的必填 description）。
 *
 * 这一行是用户判断"要不要批准"的主要依据之一，所以两件事都要钉住：
 * 有说明时必须显示、且标注它是 agent 自述（不是系统判定）；没说明时不留空行
 * （旧会话、其他命令类工具都没有这个字段）。
 */
describe('Agent 说明', () => {
  const withDescription = (description: unknown): ToolCallInfo => ({
    ...TOOL_CALL,
    arguments: { command: 'systemctl restart nginx', description },
  });

  it('有说明时显示在命令下面，并标注是 agent 自述', () => {
    render(true, true, withDescription('重启 nginx 以加载新配置'));

    const text = container.textContent ?? '';
    expect(text).toContain('Agent 自述');
    expect(text).toContain('重启 nginx 以加载新配置');

    // 位置：先读命令本身，再看 agent 怎么说它
    const cmdAt = text.indexOf('systemctl restart nginx');
    const labelAt = text.indexOf('Agent 自述');
    expect(cmdAt).toBeGreaterThan(-1);
    expect(labelAt).toBeGreaterThan(cmdAt);
  });

  it('说明不再重复出现在参数 JSON 里', () => {
    render(true, true, withDescription('重启 nginx 以加载新配置'));

    const text = container.textContent ?? '';
    const occurrences = text.split('重启 nginx 以加载新配置').length - 1;
    expect(occurrences).toBe(1);
  });

  it('没有说明时不显示这一行，也不留空白', () => {
    render();
    expect(container.textContent ?? '').not.toContain('Agent 自述');
  });

  it('空白说明等同于没有', () => {
    render(true, true, withDescription('   '));
    expect(container.textContent ?? '').not.toContain('Agent 自述');
  });
});

/**
 * 精简后的信息块：命令是主角，其余是不重复的短提示。
 * 这些断言钉的是「没丢信息」与「不再说两遍」两头。
 */
describe('审批弹窗的信息块', () => {
  it('普通「请求审批」不再标一遍档位（标题已经是这个意思）', () => {
    render(true, true, { ...TOOL_CALL, disposition: 'Approval' });
    const text = container.textContent ?? '';
    expect(text).not.toContain('请求审批');
    expect(text).not.toContain('处置');
  });

  it('命令类工具不再单独列「工具：」一行，非命令工具要显示工具名', () => {
    render();
    expect(container.textContent ?? '').not.toContain('工具：');

    render(true, true, {
      id: 'call-other',
      name: 'write_file',
      arguments: { path: '/srv/app/.env', content: 'A=1' },
      disposition: 'Approval',
    });
    expect(container.textContent ?? '').toContain('write_file');
  });

  it('原因合并成一块，不再有「命中的风险规则」小标题', () => {
    render(true, true, { ...TOOL_CALL, reasons: ['命令会递归删除目录'] });
    const text = container.textContent ?? '';
    expect(text).toContain('命令会递归删除目录');
    expect(text).not.toContain('命中的风险规则');
  });

  it('跨机执行：目标机器一行说清，且排在命令前面', () => {
    render(true, true, {
      ...TOOL_CALL,
      arguments: { command: 'systemctl restart nginx', host: 'db-02' },
    });
    const text = container.textContent ?? '';
    expect(text).toContain('在 db-02 上执行');
    // 目标机器已由这一行点明，不再在参数 JSON 里重复
    expect(text).not.toContain('"host"');
    expect(text.indexOf('在 db-02 上执行')).toBeLessThan(text.indexOf('systemctl restart nginx'));
  });

  it('本机工具：声明在这台电脑上执行', () => {
    render(true, true, {
      id: 'call-local',
      name: 'local_bash',
      arguments: { command: 'Get-ChildItem' },
      disposition: 'Approval',
    });
    expect(container.textContent ?? '').toContain('本机');
    expect(container.textContent ?? '').toContain('这台电脑');
  });

  it('跳转查看始终可用：当前会话也给（收起露出对话），来自其他会话另加「来自其他会话」', () => {
    const navigate = vi.fn();
    const renderWith = (isCurrentContext: boolean) =>
      act(() => {
        root.render(
          <ApprovalDialog
            toolCall={TOOL_CALL}
            onApprove={onApprove}
            onReject={onReject}
            open={true}
            onClose={onClose}
            sessionName="prod-web-01"
            conversationTitle="清理旧日志"
            isCurrentContext={isCurrentContext}
            onNavigateToContext={navigate}
          />,
        );
      });

    renderWith(true);
    expect(container.textContent ?? '').toContain('prod-web-01');
    expect(container.textContent ?? '').not.toContain('来自其他会话');
    act(() => button('跳转查看').click());
    expect(navigate).toHaveBeenCalledTimes(1);

    renderWith(false);
    expect(container.textContent ?? '').toContain('来自其他会话');
    act(() => button('跳转查看').click());
    expect(navigate).toHaveBeenCalledTimes(2);
  });
});

/**
 * 文件改动的审批必须看到 diff，而不是一坨参数 JSON。
 *
 * `local_edit_file`（本机编辑）在后端与远端 `edit_file` 共用同一份展示 metadata
 * （`build_edit_display_metadata`），所以输入照远端那一行的形状造。曾经有两处会
 * 让它掉回 JSON：catalog 把它标成普通呈现、弹窗把交给 `FileChangeView` 的
 * toolName 写死成 `"edit_file"`。这里同时钉住「本机编辑走 diff」与「远端编辑没
 * 被这次取名字的改动带坏」。
 */
describe('审批面板的 diff 视图', () => {
  /** `edit_file` / `local_edit_file` 同形的参数与 metadata（后端同形，见上）。 */
  const EDIT_ARGS = {
    path: 'D:\\work\\app\\.env',
    old_content: 'PORT=80\nDEBUG=false',
    new_content: 'PORT=8080\nDEBUG=false',
    replace_all: false,
  };
  const EDIT_META = {
    path: 'D:\\work\\app\\.env',
    occurrences: 1,
    old_bytes: 20,
    new_bytes: 22,
    line_position: 1,
    line_count: 2,
    match_line_positions: [1],
    before: 'PORT=80\nDEBUG=false\n',
    after: 'PORT=8080\nDEBUG=false\n',
    file_content: 'PORT=8080\nDEBUG=false\n',
  };

  const localEditCall: ToolCallInfo = {
    id: 'call-local-edit',
    name: 'local_edit_file',
    arguments: { ...EDIT_ARGS },
    disposition: 'Approval',
    metadata: EDIT_META,
  };

  it('本机编辑（local_edit_file）渲染改动行，而不是参数 JSON', () => {
    render(true, true, localEditCall);

    const text = container.textContent ?? '';
    // 改动两侧都在：旧行（红）与新行（绿）
    expect(text).toContain('DEBUG=false');
    expect(text).toContain('PORT=8080');
    // 参数 JSON 分支才会出现参数字段名 —— 出现它说明又退回 JSON 了
    expect(text).not.toContain('old_content');
    expect(text).not.toContain('new_content');
    // 确认走的是 FileChangeView 的全文件对照 diff（data-match 是它的改动锚点）
    expect(container.querySelector('[data-match]')).not.toBeNull();
  });

  it('远端 edit_file 照旧走 diff（取名字改成从调用解析没有回退它）', () => {
    render(true, true, { ...localEditCall, id: 'call-remote-edit', name: 'edit_file' });

    const text = container.textContent ?? '';
    expect(text).toContain('PORT=8080');
    expect(text).not.toContain('old_content');
  });

  it('write_file 审批也走 diff（与编辑统一，不再显示参数 JSON）', () => {
    const writeCall: ToolCallInfo = {
      id: 'call-write',
      name: 'write_file',
      arguments: { path: '/srv/app/.env', content: 'PORT=8080\nDEBUG=false\n' },
      disposition: 'Approval',
      metadata: {
        path: '/srv/app/.env',
        occurrences: 1,
        old_bytes: 20,
        new_bytes: 22,
        line_position: 1,
        line_count: 2,
        match_line_positions: [1],
        before: 'PORT=80\nDEBUG=false\n',
        after: 'PORT=8080\nDEBUG=false\n',
        file_content: 'PORT=8080\nDEBUG=false\n',
      },
    };

    render(true, true, writeCall);

    const text = container.textContent ?? '';
    expect(text).toContain('PORT=8080');
    // 参数 JSON 分支才会出现键名 —— 出现它说明又退回 JSON 了
    expect(text).not.toContain('"content"');
    expect(container.querySelector('[data-match]')).not.toBeNull();
  });

  it('write_file 没有预演 metadata 时退回内容视图（工具卡执行后）', () => {
    render(true, true, {
      id: 'call-write-done',
      name: 'write_file',
      arguments: { path: '/srv/app/.env', content: 'PORT=8080\n' },
      disposition: 'Allow',
      metadata: { path: '/srv/app/.env', bytes_sent: 10 },
    });

    const text = container.textContent ?? '';
    expect(text).toContain('PORT=8080');
    expect(container.querySelector('[data-match]')).toBeNull();
  });
});

/**
 * 超长正文不许把「批准 / 拒绝」挤出视口。
 *
 * 背景：外层是 `fixed inset-0 flex items-center justify-center`（不可滚），面板
 * 一旦高于视口，多出来的部分没有任何滚动条能到达 —— 按钮被顶到屏幕外，而
 * **Enter 恰好 = 批准**（Esc 只是收起）：按钮点不到的时候，键盘上那个「批准」
 * 还活着，用户可能在没看清内容的情况下批下去。
 *
 * 断开的是模型给的长文本（`description` / `reasons` / 参数 JSON 都无上限）。
 * jsdom 不做排版，所以这里钉的是「结构护栏」：面板限高 + 自己滚，且承载两个
 * 答案的底栏是 sticky —— 结构在，任何长度的正文都推不走它。
 */
describe('ApprovalDialog 的超长正文', () => {
  const LONG_TEXT = '这是一段很长的说明。'.repeat(400);

  /** 命令类工具（local_bash）：`description` 是模型自述，走「Agent 说明」那一支。 */
  const longCommandCall: ToolCallInfo = {
    id: 'call-long-cmd',
    name: 'local_bash',
    arguments: { command: 'Get-ChildItem -Recurse C:\\', description: LONG_TEXT },
    disposition: 'ForceApproval',
  };

  /** 派发本机子 agent：`description` + `prompt` 都是长正文。 */
  const longSubagentCall: ToolCallInfo = {
    id: 'call-long-subagent',
    name: 'local_subagent',
    arguments: { description: LONG_TEXT, prompt: LONG_TEXT, mode: 'plan' },
    disposition: 'ForceApproval',
  };

  function panel(): HTMLElement {
    const el = container.querySelector<HTMLElement>('.modal-panel-enter');
    if (!el) throw new Error('找不到审批面板');
    return el;
  }

  /** 往上找到承载答案的 sticky 底栏。 */
  function stickyFooterOf(el: Element): HTMLElement | null {
    let cur: Element | null = el;
    while (cur && cur !== document.body) {
      if (
        cur instanceof HTMLElement &&
        cur.className.includes('sticky') &&
        cur.className.includes('bottom-0')
      ) {
        return cur;
      }
      cur = cur.parentElement;
    }
    return null;
  }

  it.each([
    ['命令说明', longCommandCall],
    ['本机子 agent 的指令正文', longSubagentCall],
  ])('%s 再长也整段可见（检查点不许截断）', (_label, toolCall) => {
    render(true, true, toolCall);
    // 正文完整渲染：审批面板是用户唯一的检查点，不能为了好看截断
    expect(container.textContent ?? '').toContain(LONG_TEXT);
  });

  it.each([
    ['命令说明', longCommandCall],
    ['本机子 agent 的指令正文', longSubagentCall],
  ])('%s 超长时：面板限高自己滚，批准 / 拒绝钉在底栏', (_label, toolCall) => {
    render(true, true, toolCall);

    const p = panel();
    // 限高 + 滚动都必须在面板这一层：外层容器不可滚
    expect(p.className).toContain('max-h-[85vh]');
    expect(p.className).toContain('overflow-y-auto');

    const approveBtn = button('批准');
    const footer = stickyFooterOf(approveBtn);
    expect(footer, '批准按钮必须在一个 sticky 底栏里').not.toBeNull();
    expect(p.contains(footer as HTMLElement)).toBe(true);
    // 拒绝也在同一条底栏里 —— 两个答案要在一起，不能只钉住一个
    expect((footer as HTMLElement).contains(button('拒绝'))).toBe(true);
  });
});
