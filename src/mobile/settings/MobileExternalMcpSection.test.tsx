// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useMcpStore } from '@/stores/mcpStore';
import type { McpServer } from '@/lib/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const tauriMock = vi.hoisted(() => ({
  mcpListServers: vi.fn(),
  mcpAddServer: vi.fn(),
  mcpUpdateServer: vi.fn(),
  mcpDeleteServer: vi.fn(),
  mcpToggleServer: vi.fn(),
  mcpRefreshTools: vi.fn(),
}));

vi.mock('@/lib/tauri', () => tauriMock);

import { MobileExternalMcpSection } from './MobileExternalMcpSection';

const SERVER: McpServer = {
  id: 'server-1',
  name: '文件服务',
  url: 'https://example.com/mcp',
  headers: { Authorization: 'Bearer token' },
  enabled: true,
  trusted: false,
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
};

const LONG_DESCRIPTION = '这是一段用于验证工具说明折叠行为的长文本。'.repeat(12);

let container: HTMLDivElement;
let root: Root;

function serverList(servers: McpServer[] = []) {
  return {
    servers,
    statuses: servers.map((server) => ({
      serverId: server.id,
      tools: [{ name: 'read_file', description: '读取文件', inputSchema: { type: 'object' } }],
      error: null,
      discovered: true,
    })),
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  tauriMock.mcpListServers.mockResolvedValue(serverList());
  tauriMock.mcpAddServer.mockImplementation(async (input) => ({
    ...SERVER,
    ...input,
    id: 'new-server',
  }));
  tauriMock.mcpUpdateServer.mockResolvedValue(undefined);
  tauriMock.mcpDeleteServer.mockResolvedValue(undefined);
  tauriMock.mcpToggleServer.mockResolvedValue(undefined);
  tauriMock.mcpRefreshTools.mockResolvedValue([]);
  useMcpStore.setState({
    servers: [],
    statuses: {},
    loading: false,
    refreshingIds: {},
    error: null,
  });
  (globalThis as Record<string, unknown>).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  document.body.querySelectorAll('[role="dialog"]').forEach((el) => el.remove());
  vi.restoreAllMocks();
});

async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

async function renderSection() {
  await act(async () => {
    root.render(<MobileExternalMcpSection />);
  });
  await settle();
}

function button(text: string, exact = true): HTMLButtonElement {
  const found = Array.from(document.querySelectorAll('button')).find((el) => {
    const content = el.textContent?.trim() ?? '';
    return exact ? content === text : content.includes(text);
  });
  if (!found) throw new Error(`找不到按钮：${text}`);
  return found;
}

async function click(el: Element) {
  await act(async () => {
    (el as HTMLElement).click();
  });
  await settle();
}

async function setField(id: string, value: string) {
  const el = document.getElementById(id);
  if (!(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement)) {
    throw new Error(`找不到字段：${id}`);
  }
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function dialog(): HTMLElement {
  const el = document.body.querySelector<HTMLElement>('[role="dialog"]');
  if (!el) throw new Error('没有打开的弹层');
  return el;
}

function dialogContaining(text: string): HTMLElement {
  const el = Array.from(document.body.querySelectorAll<HTMLElement>('[role="dialog"]')).find(
    (candidate) => candidate.textContent?.includes(text),
  );
  if (!el) throw new Error(`没有包含「${text}」的弹层`);
  return el;
}

describe('手机外部 MCP 管理', () => {
  it('显示已发现工具，支持刷新、启停和编辑', async () => {
    tauriMock.mcpListServers.mockResolvedValue(serverList([SERVER]));
    await renderSection();

    expect(container.textContent).toContain('已发现 1 个工具');
    expect(container.textContent).not.toContain('read_file');
    await click(button('文件服务', false));
    const toolsDialog = dialog();
    expect(toolsDialog.textContent).toContain('read_file');
    expect(toolsDialog.textContent).toContain('读取文件');
    expect(toolsDialog.textContent).not.toContain('展开全文');

    await click(button('编辑', true));
    expect(document.getElementById('mobile-mcp-name')).toHaveProperty('value', '文件服务');
    await setField('mobile-mcp-url', 'https://new.example.com/mcp');
    await click(button('保存'));
    expect(tauriMock.mcpUpdateServer).toHaveBeenCalledWith('server-1', expect.objectContaining({
      url: 'https://new.example.com/mcp',
      headers: { Authorization: 'Bearer token' },
    }));

    await click(document.querySelector('[aria-label="刷新 文件服务 的工具"]')!);
    expect(tauriMock.mcpRefreshTools).toHaveBeenCalledWith('server-1');
    await click(document.querySelector('[aria-label="停用 文件服务"]')!);
    expect(tauriMock.mcpToggleServer).toHaveBeenCalledWith('server-1');
  });

  it('长工具说明默认三行，展开进入限高滚动区并可收起', async () => {
    vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
      return this.tagName === 'P' && this.textContent === LONG_DESCRIPTION ? 180 : 0;
    });
    vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (this: Element) {
      return this.tagName === 'P' && this.textContent === LONG_DESCRIPTION ? 60 : 0;
    });
    const list = serverList([SERVER]);
    list.statuses[0].tools = [{
      name: 'long_tool',
      description: LONG_DESCRIPTION,
      inputSchema: { type: 'object' },
    }];
    tauriMock.mcpListServers.mockResolvedValue(list);
    await renderSection();
    await click(button('文件服务', false));

    const description = Array.from(dialog().querySelectorAll('p')).find(
      (el) => el.textContent === LONG_DESCRIPTION,
    );
    if (!description) throw new Error('没有渲染长工具说明');
    expect(description.classList.contains('line-clamp-3')).toBe(true);
    expect(button('展开全文').getAttribute('aria-expanded')).toBe('false');

    await click(button('展开全文'));
    expect(description.classList.contains('line-clamp-3')).toBe(false);
    expect(description.classList.contains('max-h-40')).toBe(true);
    expect(description.classList.contains('overflow-y-auto')).toBe(true);
    expect(description.classList.contains('overscroll-contain')).toBe(true);
    expect(button('收起').getAttribute('aria-expanded')).toBe('true');

    await click(button('收起'));
    expect(description.classList.contains('line-clamp-3')).toBe(true);
    expect(button('展开全文').getAttribute('aria-expanded')).toBe('false');
  });

  it('36 个工具收进独立面板，并支持按名称或说明搜索', async () => {
    const list = serverList([SERVER]);
    list.statuses[0].tools = Array.from({ length: 36 }, (_, index) => ({
      name: `tool-${index}`,
      description: index === 35 ? '唯一的目标工具说明' : `第 ${index} 个工具说明`,
      inputSchema: { type: 'object' },
    }));
    tauriMock.mcpListServers.mockResolvedValue(list);
    await renderSection();

    expect(container.textContent).toContain('已发现 36 个工具');
    expect(container.textContent).not.toContain('tool-0');
    await click(button('文件服务', false));
    const toolsDialog = dialog();
    expect(toolsDialog.textContent).toContain('tool-0');
    expect(toolsDialog.textContent).toContain('tool-35');

    await setField('mobile-mcp-tool-search', 'tool-35');
    expect(toolsDialog.textContent).toContain('tool-35');
    expect(toolsDialog.textContent).not.toContain('tool-0');

    await setField('mobile-mcp-tool-search', '目标工具说明');
    expect(toolsDialog.textContent).toContain('tool-35');
    expect(toolsDialog.textContent).not.toContain('tool-34');
  });

  it('从 JSON 导入地址和鉴权头，再通过现有 store 添加', async () => {
    await renderSection();
    await click(button('添加 MCP'));
    await click(button('粘贴 JSON', false));
    await click(button('返回'));
    expect(dialog().textContent).toContain('手动填写');
    await click(button('粘贴 JSON', false));
    await setField('mobile-mcp-json', JSON.stringify({
      mcpServers: {
        docs: {
          url: 'https://docs.example.com/mcp',
          headers: { Authorization: 'Bearer docs-token' },
        },
      },
    }));
    await click(button('继续'));

    expect(document.getElementById('mobile-mcp-name')).toHaveProperty('value', 'docs');
    await click(button('保存'));
    expect(tauriMock.mcpAddServer).toHaveBeenCalledWith({
      name: 'docs',
      url: 'https://docs.example.com/mcp',
      headers: { Authorization: 'Bearer docs-token' },
      enabled: true,
      trusted: false,
    });
  });

  it('保存失败保留弹层，并显示结构化错误而不是对象字符串', async () => {
    tauriMock.mcpAddServer.mockRejectedValue({ kind: 'Config', message: '无法写入密钥存储' });
    await renderSection();
    await click(button('添加 MCP'));
    await click(button('手动填写', false));
    await click(button('保存'));
    expect(dialog().textContent).toContain('名称不能为空');
    expect(container.textContent).not.toContain('名称不能为空');

    await setField('mobile-mcp-name', '测试');
    await setField('mobile-mcp-url', 'https://example.com/mcp');
    await click(button('保存'));
    expect(dialog().textContent).toContain('无法写入密钥存储');
    expect(dialog().textContent).not.toContain('[object Object]');
  });

  it('删除先确认，成功后从列表移除', async () => {
    tauriMock.mcpListServers.mockResolvedValue(serverList([SERVER]));
    await renderSection();
    await click(button('文件服务', false));
    await click(button('删除', true));
    const confirmDialog = dialogContaining('Agent 将不再获得');
    expect(tauriMock.mcpDeleteServer).not.toHaveBeenCalled();

    tauriMock.mcpListServers.mockResolvedValue(serverList());
    const confirmButton = Array.from(confirmDialog.querySelectorAll('button')).find(
      (el) => el.textContent?.trim() === '删除',
    );
    if (!confirmButton) throw new Error('找不到删除确认按钮');
    await click(confirmButton);
    expect(tauriMock.mcpDeleteServer).toHaveBeenCalledWith('server-1');
    expect(container.textContent).toContain('还没有外部 MCP');
  });

  it('Android 返回先关闭当前弹层，不会误触下面的列表', async () => {
    await renderSection();
    await click(button('添加 MCP'));
    expect(document.querySelectorAll('[role="dialog"]')).toHaveLength(1);
    await settle();

    let consumed = false;
    await act(async () => {
      consumed = window.__marcelHandleBack?.() ?? false;
    });
    await settle();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 450));
    });
    expect(consumed).toBe(true);
    expect(document.querySelectorAll('[role="dialog"]')).toHaveLength(0);
  });
});
