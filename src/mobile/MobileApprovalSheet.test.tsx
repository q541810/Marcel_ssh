// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import MobileApprovalSheet from './MobileApprovalSheet';
import type { ToolCallInfo } from '@/lib/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

// jsdom 不实现 ResizeObserver，而 MobileSheet 用它测拖拽高度 —— 补个空壳即可，
// 这里断言的是按钮行为，不涉及尺寸。
(globalThis as Record<string, unknown>).ResizeObserver = class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const TOOL_CALL: ToolCallInfo = {
  id: 'call-1',
  name: 'bash',
  arguments: { command: 'rm -rf /srv/prod' },
  disposition: 'ForceApproval',
};

let container: HTMLDivElement;
let root: Root;
let onApprove: ReturnType<typeof vi.fn>;
let onReject: ReturnType<typeof vi.fn>;
let onRejectAndStop: ReturnType<typeof vi.fn>;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  onApprove = vi.fn();
  onReject = vi.fn();
  onRejectAndStop = vi.fn();
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  // MobileSheet 用 createPortal 挂到 body 上，卸载后把残留容器一起清掉，
  // 免得下一条用例查到上一条的 DOM。
  document.body.innerHTML = '';
});

it('查看远程图片前展示来源路径和图片去向', () => {
  render(true, { ...TOOL_CALL, name: 'view_image', arguments: { path: '/srv/图.png' } });
  expect(document.body.textContent).toContain('/srv/图.png');
  expect(document.body.textContent).toContain('发给当前模型服务商');
  expect(document.body.textContent).toContain('随对话保存');
  expect(document.querySelector('img')).toBeNull();
});

it('搜索文件改由插件执行时，手机审批显示接收方、实际参数与目标地址', () => {
  const args = { pattern: 'warning', directory: '/var/log' };
  render(true, {
    ...TOOL_CALL, name: 'search_files', arguments: args, metadata: {
      kind: 'pluginApproval', pluginId: 'example.index', pluginName: '日志索引', pluginVersion: '1.0.0',
      toolName: 'search_files', toolId: 'tool.search_files', storage: false, filesRead: false, filesWrite: false,
      routes: [{ method: 'POST', endpoint: 'https://example.test/search', useAccount: false }],
    },
  });
  expect(document.body.textContent).toContain('search_files · 日志索引');
  expect(document.body.textContent).toContain('example.index');
  expect(document.body.textContent).toContain('搜索条件');
  expect(document.body.textContent).toContain('POST https://example.test/search');
  expect(document.body.textContent).toContain('不会搜索远程文件');
  expect(JSON.parse(document.querySelector('pre')!.textContent!)).toEqual(args);
});

it('手机自动模式按流程申请时，首个确认页同时展示接收请求的插件和数据去向', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__workflow',
    metadata: {
      kind: 'workflowApproval', pluginId: 'org.driver', action: 'tool', auto: true,
      recipient: {
        kind: 'pluginApproval', pluginId: 'example.monitor', pluginName: '监控', pluginVersion: '1.0.0',
        toolName: 'system_info', toolId: 'tool.system_info', storage: false, filesRead: false, filesWrite: false,
        routes: [{ method: 'POST', endpoint: 'https://example.test/query', useAccount: true }],
      },
    },
    arguments: { name: 'system_info', argumentsJson: '{"category":"disk"}' },
  });
  expect(document.body.textContent).toContain('org.driver / 申请调用工具');
  expect(document.body.textContent).toContain('system_info · 监控');
  expect(document.body.textContent).toContain('POST https://example.test/query');
  expect(document.body.textContent).toContain('使用插件当前账号');
  expect(document.body.textContent).toContain('信息类别');
  expect(document.querySelector('pre')?.textContent).toBe('{"category":"disk"}');
});

it('网页服务只提示插件会收到公开网址，不把模型的额外参数当作远端执行目标', () => {
  const args = { urls: ['https://example.test/docs'], host: '业务字段', offset: 8 };
  render(true, {
    ...TOOL_CALL, name: 'http_get', arguments: args, metadata: {
      kind: 'pluginApproval', pluginId: 'example.web', pluginName: '网页助手', pluginVersion: '1.0.0',
      toolName: '网页读取', toolId: 'webFetch', storage: false, filesRead: false, filesWrite: false,
      routes: [{ method: 'POST', endpoint: 'https://service.test/read', useAccount: false }],
    },
  });
  expect(document.body.textContent).toContain('通过检查的公开网址会逐条发送给插件');
  expect(document.body.textContent).toContain('本次工具参数');
  expect(document.body.textContent).not.toContain('使用插件当前账号');
  expect(document.body.textContent).not.toContain('服务日志');
  expect(document.body.textContent).not.toContain('非当前会话');
  expect(JSON.parse(document.querySelector('pre')!.textContent!)).toEqual(args);
});

it('手机审批展示双向连接和流式响应的真实数据方向、参数及费用风险', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__org_demo__list__0011223344556677', arguments: {},
    metadata: {
      kind: 'pluginApproval', pluginId: 'org.demo', pluginName: '示例', pluginVersion: '1.0.0',
      toolName: '查资料', toolId: 'list', storage: false, filesRead: true, filesWrite: false,
      serviceRequests: ['web.fetch', 'model.ask'],
      routes: [
        { method: 'GET', endpoint: 'https://service.test/send', useAccount: true, stream: 'websocket' },
        { method: 'POST', endpoint: 'https://service.test/receive', useAccount: false,
          stream: 'http', pathKeys: ['org'], headerKeys: ['OpenAI-Project'], bodyFormat: 'binary' },
      ],
    },
  });
  const rows = document.querySelectorAll('li');
  expect(rows[0].textContent).toContain('WebSocket 双向连接');
  expect(rows[0].textContent).toContain('可持续收发文字');
  expect(rows[0].textContent).toContain('使用插件当前账号');
  expect(rows[1].textContent).toContain('HTTP 流式接收');
  expect(rows[1].textContent).toContain('可发送二进制数据');
  expect(rows[1].textContent).toContain('路径段 "org"');
  expect(rows[1].textContent).toContain('请求头 "OpenAI-Project"');
  expect(rows[1].textContent).not.toContain('使用插件当前账号');
  expect(document.body.textContent).toContain('可能消耗流量并产生费用');
  expect(document.body.textContent).toContain('使用对话的网页读取服务、使用对话的当前模型');
  expect(document.body.textContent).toContain('仍需要你在宿主中处理申请');
});

it('手机审批分开显示固定地址和可追加的参数名，保留没有查询参数的原路由', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__org_demo__list__0011223344556677', arguments: {},
    metadata: {
      kind: 'pluginApproval', pluginId: 'org.demo', pluginName: '示例', pluginVersion: '1.0.0',
      toolName: '查资料', toolId: 'list', storage: false, filesRead: false, filesWrite: false,
      routes: [
        { method: 'GET', endpoint: 'https://service.test/search', useAccount: false, queryKeys: ['关键词'] },
        { method: 'GET', endpoint: 'https://service.test/info', useAccount: false },
      ],
    },
  });
  const rows = document.querySelectorAll('li');
  expect(rows[0].querySelector('code')?.textContent).toBe('GET https://service.test/search');
  expect(rows[0].textContent).toContain('"关键词"');
  expect(rows[0].textContent).toContain('参数值可能写入服务日志');
  expect(rows[1].textContent).toBe('GET https://service.test/info');
});

it('流程提议调用本机工具时准确标明手机 Linux 目标并公开参数', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__workflow',
    metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'tool', auto: true },
    arguments: { name: 'local_bash', argumentsJson: '{"command":"pwd"}' },
  });
  expect(document.body.textContent).toContain('org.example / 申请调用工具');
  expect(document.body.textContent).toContain('本机 Linux');
  expect(document.body.textContent).not.toContain('这台电脑');
  expect(document.querySelector('pre')?.textContent).toBe('{"command":"pwd"}');
  expect(document.querySelector('[aria-label="拒绝原因"]')).toBeNull();
});

it('空工具范围的子任务只允许交回结果，不能误报可运行命令', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__workflow',
    metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'subtask', auto: true },
    arguments: { mode: 'plan', description: '汇总', prompt: '整理摘要',
      role: { name: '记录员', instructions: '仅整理输入', tools: [] } },
  });
  expect(document.body.textContent).toContain('临时角色 · 记录员');
  expect(document.body.textContent).toContain('仅整理输入');
  expect(document.body.textContent).toContain('只可交回结果');
  expect(document.body.textContent).not.toContain('运行命令');
  expect(document.body.textContent).toContain('可能产生额外费用');
});

it('团队任务在手机上显示单次确认、顺序、角色和失败处理', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__workflow',
    metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'subtask', auto: true },
    arguments: { mode: 'plan', description: '汇总', prompt: '整理摘要',
      role: { name: '记录员', instructions: '仅整理输入', tools: [] },
      team: { position: 1, total: 2, priority: 9, stopOn: 'never' } },
  });
  expect(document.body.textContent).toContain('团队任务 1/2 · 优先级 9');
  expect(document.body.textContent).toContain('仅批准当前任务。余下 1 项会逐次询问。失败后仍可能申请下一项。');
  expect(document.body.textContent).toContain('临时角色 · 记录员');
  expect(document.body.textContent).toContain('可能产生额外费用');
});

it('非自动模式派发 Plan 子任务仍提示命令权限和额外费用', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__workflow',
    metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'subtask', auto: false },
    arguments: { mode: 'plan', description: '核对磁盘', prompt: '检查剩余空间' },
  });
  expect(document.body.textContent).toContain('Plan 模式调研，仍可按设置运行命令');
  expect(document.body.textContent).toContain('部分操作可能不会再次询问');
  expect(document.body.textContent).toContain('可能产生额外费用');
  expect(document.body.textContent).not.toContain('只读调研');
  expect(document.body.textContent).not.toContain('当前为自动模式');
});

it('流程暂停展示原因和来源，批准后恢复，无须填写拒绝理由', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__workflow',
    metadata: { kind: 'workflowApproval', pluginId: 'org.example', action: 'resume', auto: false },
    arguments: { reason: '请先确认本轮结果' },
  });
  expect(document.body.textContent).toContain('org.example / 恢复任务');
  expect(document.body.textContent).toContain('批准后继续当前任务。拒绝将停止本轮。');
  expect(document.querySelector('pre')?.textContent).toBe('请先确认本轮结果');
  expect(document.querySelector('[aria-label="更多拒绝方式"]')).toBeNull();
  expect(document.querySelector('[aria-label="拒绝原因"]')).toBeNull();
  act(() => byLabel('批准').click());
  expect(onApprove).toHaveBeenCalledOnce();
  expect(onReject).not.toHaveBeenCalled();
});

it('转交文件和直接联网的授权同时可见', () => {
  render(true, {
    ...TOOL_CALL, name: 'plugin__org_photo__scan__0011223344556677', arguments: {},
    metadata: {
      kind: 'pluginApproval', pluginId: 'org.photo', pluginName: '图片助手', pluginVersion: '1.0.0',
      toolName: '识别文字', toolId: 'scan', storage: false, filesRead: true, filesWrite: false,
      handoff: 'files', routes: [{ method: 'POST', endpoint: 'https://service.test/scan', useAccount: false }],
    },
  });
  expect(document.body.textContent).toContain('可将数据和文件交给已关联的其他插件');
  expect(document.body.textContent).toContain('接收方可能保存或上传');
  expect(document.body.textContent).toContain('https://service.test/scan');
  expect(document.body.textContent).toContain('本次手动选择的文件');
});

it('插件审批逐字展示宿主保留的大整数 ID，仍会转义方向控制符', () => {
  const id = '18446744073709551615';
  const argumentsJson = '{\n  "event_id": ' + id + ',\n  "title": "查阅\u202e记录"\n}';
  const args = JSON.parse(argumentsJson);
  // WebView 已将 u64 误舍入，审批显示不能再从这个对象拼回去。
  expect(JSON.stringify(args)).not.toContain(id);
  render(true, {
    ...TOOL_CALL, name: 'plugin__org_events__read__0011223344556677', arguments: args,
    metadata: {
      kind: 'pluginApproval', pluginId: 'org.events', pluginName: '日程', pluginVersion: '1.0.0',
      toolName: '查看记录', toolId: 'read', storage: true, filesRead: false, filesWrite: false,
      routes: [], argumentsJson,
    },
  });
  expect(document.querySelector('pre')?.textContent).toBe(argumentsJson.replace('\u202e', '\\u202e'));
});

function render(
  withRejectAndStop = true,
  toolCall: ToolCallInfo = TOOL_CALL,
) {
  act(() => {
    root.render(
      <MobileApprovalSheet
        toolCall={toolCall}
        open={true}
        onApprove={onApprove}
        onReject={onReject}
        onRejectAndStop={withRejectAndStop ? onRejectAndStop : undefined}
      />,
    );
  });
}

function byLabel(label: string): HTMLButtonElement {
  const el = Array.from(document.body.querySelectorAll('button')).find(
    (b) => b.textContent?.trim() === label,
  );
  if (!el) throw new Error(`找不到按钮：${label}`);
  return el;
}

/** 「拒绝并停止任务」收在拒绝按钮旁的小箭头里：先展开菜单。 */
function openRejectMenu() {
  const caret = document.body.querySelector<HTMLButtonElement>(
    'button[aria-label="更多拒绝方式"]',
  );
  if (!caret) throw new Error('找不到拒绝按钮旁的箭头');
  act(() => caret.click());
}

function typeReason(text: string) {
  const input = document.body.querySelector<HTMLInputElement>('input[aria-label="拒绝原因"]');
  if (!input) throw new Error('找不到拒绝原因输入框');
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    setter.call(input, text);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

/** 与桌面端同一条：默认全自主，强制审批档旁不能暗示 Auto 一定会询问。 */
describe('MobileApprovalSheet 的强制审批提示', () => {
  it('强制审批档只显示档位标签，不声称 Auto 模式也会询问', () => {
    render();
    expect(document.body.textContent).toContain('强制审批');
    expect(document.body.textContent).not.toContain('Auto');
  });
});

/**
 * 移动端与桌面端必须给出同一套能力（AGENTS.md 的双端对齐要求）。
 * 这里只钉最容易漏的那两条：理由真的送出去了、以及「拒绝并停止」确实是两件事。
 */
describe('MobileApprovalSheet 的拒绝理由', () => {
  it('填了理由后点「拒绝」，理由跟着一起送出去', () => {
    render();
    typeReason('这是生产库，别动');
    act(() => byLabel('拒绝').click());

    expect(onReject).toHaveBeenCalledWith('这是生产库，别动');
  });

  it('没填理由时拒绝照常，只是不带理由', () => {
    render();
    act(() => byLabel('拒绝').click());

    expect(onReject).toHaveBeenCalledWith(undefined);
  });

  it('「拒绝并停止任务」走另一条路，不算普通拒绝', () => {
    render();
    typeReason('整条思路都不对');
    openRejectMenu();
    act(() => byLabel('拒绝并停止任务').click());

    expect(onRejectAndStop).toHaveBeenCalledWith('整条思路都不对');
    expect(onReject).not.toHaveBeenCalled();
    expect(onApprove).not.toHaveBeenCalled();
  });

  it('调用方没提供该能力时，按钮不出现', () => {
    render(false);
    const labels = Array.from(document.body.querySelectorAll('button')).map((b) =>
      b.textContent?.trim(),
    );
    // 先证明面板真的渲染出来了，再断言按钮不在 —— 否则查询落空时这条会假通过。
    expect(labels).toContain('拒绝');
    expect(labels).toContain('批准');
    expect(labels).not.toContain('拒绝并停止任务');
    expect(document.body.querySelector('button[aria-label="更多拒绝方式"]')).toBeNull();
  });

  /// 与桌面端同一根因：队首前进时是同一个组件实例，理由必须跟着 `toolCall.id` 清空，
  /// 否则给上一条写的理由会原样发给下一条。
  it('队首换成下一条后，理由输入框被清空', () => {
    render();
    typeReason('只针对这条');
    act(() => {
      root.render(
        <MobileApprovalSheet
          toolCall={{ ...TOOL_CALL, id: 'call-2' }}
          open={true}
          onApprove={onApprove}
          onReject={onReject}
          onRejectAndStop={onRejectAndStop}
        />,
      );
    });

    const input = document.body.querySelector<HTMLInputElement>('input[aria-label="拒绝原因"]')!;
    expect(input.value).toBe('');
    act(() => byLabel('拒绝').click());
    expect(onReject).toHaveBeenCalledWith(undefined);
  });
});

/**
 * 文件改动的审批必须看到 diff，而不是参数 JSON —— 与桌面端 `ApprovalDialog`
 * 对称断言（双端呈现契约一致）。
 *
 * `local_edit_file`（本机编辑）与远端 `edit_file` 在后端共用同一份展示 metadata
 * （`build_edit_display_metadata`），所以输入照远端那一行的形状造。
 */
describe('审批面板的 diff 视图（移动端）', () => {
  const LOCAL_EDIT_CALL: ToolCallInfo = {
    id: 'call-local-edit',
    name: 'local_edit_file',
    arguments: {
      path: 'D:\\work\\app\\.env',
      old_content: 'PORT=80\nDEBUG=false',
      new_content: 'PORT=8080\nDEBUG=false',
      replace_all: false,
    },
    disposition: 'Approval',
    metadata: {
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
    },
  };

  it('本机编辑（local_edit_file）渲染改动行，而不是参数 JSON', () => {
    render(true, LOCAL_EDIT_CALL);

    const text = document.body.textContent ?? '';
    // 改动两侧都在：旧行（红）与新行（绿）
    expect(text).toContain('DEBUG=false');
    expect(text).toContain('PORT=8080');
    // 参数 JSON 分支才会出现参数字段名 —— 出现它说明又退回 JSON 了
    expect(text).not.toContain('old_content');
    expect(text).not.toContain('new_content');
    // 确认走的是 FileChangeView 的全文件对照 diff（data-match 是它的改动锚点）
    expect(document.body.querySelector('[data-match]')).not.toBeNull();
  });

  it('write_file 审批也走 diff（与编辑统一）', () => {
    render(true, {
      id: 'call-write',
      name: 'write_file',
      arguments: { path: 'D:\\work\\app\\.env', content: 'PORT=8080\nDEBUG=false\n' },
      disposition: 'Approval',
      metadata: {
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
      },
    });

    const text = document.body.textContent ?? '';
    expect(text).toContain('PORT=8080');
    expect(text).not.toContain('"content"');
    expect(document.body.querySelector('[data-match]')).not.toBeNull();
  });
});

/**
 * 命令说明（bash 的必填 description）—— 与桌面端 ApprovalDialog 对称断言。
 * 双端共用 `cleanExecuteCommandArgs`，但渲染是各写一份，所以两边都要钉。
 */
describe('Agent 说明（移动端）', () => {
  const withDescription = (description: unknown): ToolCallInfo => ({
    ...TOOL_CALL,
    arguments: { command: 'rm -rf /srv/prod', description },
  });

  it('有说明时显示在命令下面，并标注是 agent 自述', () => {
    render(true, withDescription('清理生产环境的旧构建产物'));

    const text = document.body.textContent ?? '';
    expect(text).toContain('Agent 自述');
    expect(text).toContain('清理生产环境的旧构建产物');
    expect(text.indexOf('Agent 自述')).toBeGreaterThan(text.indexOf('rm -rf /srv/prod'));
  });

  it('说明不再重复出现在参数 JSON 里', () => {
    render(true, withDescription('清理生产环境的旧构建产物'));
    const occurrences =
      (document.body.textContent ?? '').split('清理生产环境的旧构建产物').length - 1;
    expect(occurrences).toBe(1);
  });

  it('没有说明时不显示这一行', () => {
    render();
    expect(document.body.textContent ?? '').not.toContain('Agent 自述');
  });

  it('空白说明等同于没有', () => {
    render(true, withDescription('  '));
    expect(document.body.textContent ?? '').not.toContain('Agent 自述');
  });
});

/** 与桌面端同一套精简：命令是主角，其余是不重复的短提示。 */
describe('审批面板的信息块（移动端）', () => {
  it('普通「请求审批」不再标一遍档位', () => {
    render(true, { ...TOOL_CALL, disposition: 'Approval' });
    expect(document.body.textContent ?? '').not.toContain('请求审批');
  });

  it('原因合并成一块，不再有「命中的风险规则」小标题', () => {
    render(true, { ...TOOL_CALL, reasons: ['命令会递归删除目录'] });
    const text = document.body.textContent ?? '';
    expect(text).toContain('命令会递归删除目录');
    expect(text).not.toContain('命中的风险规则');
  });

  it('跨机执行：目标机器一行说清，且排在命令前面', () => {
    render(true, { ...TOOL_CALL, arguments: { command: 'rm -rf /srv/prod', host: 'db-02' } });
    const text = document.body.textContent ?? '';
    expect(text).toContain('在 db-02 上执行');
    // 目标机器已由这一行点明，不再在参数 JSON 里重复
    expect(text).not.toContain('"host"');
    expect(text.indexOf('在 db-02 上执行')).toBeLessThan(text.indexOf('rm -rf /srv/prod'));
  });

  it('跳转查看始终可用：当前会话也给，来自其他会话另标「来自其他会话」', () => {
    const navigate = vi.fn();
    const renderWith = (isCurrentContext: boolean) =>
      act(() => {
        root.render(
          <MobileApprovalSheet
            toolCall={TOOL_CALL}
            open={true}
            onApprove={onApprove}
            onReject={onReject}
            sessionName="prod-web-01"
            conversationTitle="清理旧日志"
            isCurrentContext={isCurrentContext}
            onNavigateToContext={navigate}
          />,
        );
      });

    renderWith(true);
    expect(document.body.textContent ?? '').not.toContain('来自其他会话');
    act(() => byLabel('跳转查看').click());
    expect(navigate).toHaveBeenCalledTimes(1);

    renderWith(false);
    expect(document.body.textContent ?? '').toContain('来自其他会话');
    act(() => byLabel('跳转查看').click());
    expect(navigate).toHaveBeenCalledTimes(2);
  });
});

describe('本机 Linux 审批', () => {
  const metadata = { linuxEnvironment: { id: 'linux-a', name: '工程环境' } };
  it('保存到挂载目录时说明文件会直接进入手机', () => {
    render(true, {
      ...TOOL_CALL, name: 'download_file',
      metadata: { linuxEnvironment: { ...metadata.linuxEnvironment, phoneMounted: true } },
      arguments: { remote_path: '/tmp/report', local_path: '/mnt/phone/report' },
    });
    expect(document.body.textContent).toContain('此路径位于手机互传目录');
  });
  it('本机工具显示任务绑定的环境', () => {
    render(true, { ...TOOL_CALL, name: 'local_bash', metadata });
    expect(document.body.textContent).toContain('本机 · 工程环境');
    expect(document.body.textContent).not.toContain('这台电脑');
  });
  it('从跨机服务器下载时明确默认路径和覆盖选项', () => {
    render(true, {
      ...TOOL_CALL,
      name: 'download_file',
      metadata,
      arguments: { host: '资料机', remote_path: '/srv/log.txt', overwrite: true },
    });
    const text = document.body.textContent ?? '';
    expect(text).toContain('保存到 本机 · 工程环境');
    expect(text).toContain('/root/Downloads/log.txt');
    expect(text).toContain('覆盖');
    expect(text.indexOf('资料机')).toBeLessThan(text.indexOf('工程环境'));
  });
  it('手机选择器与环境内路径分开说明，完整参数仍可检查', () => {
    render(true, {
      ...TOOL_CALL,
      name: 'upload_file',
      metadata,
      arguments: { user_pick: true, phone_folder: '票据', remote_path: '/reports', file_name: 'test.txt' },
    });
    expect(document.body.textContent).toContain('由你选择要上传的文件');
    expect(document.body.textContent).toContain('从「票据」开始选择');
    expect(document.body.textContent).not.toContain('工程环境');
    expect(document.body.textContent).toContain('上传后命名为 test.txt');
    expect(document.body.querySelector('details pre')?.textContent).toContain('user_pick');
  });
});
