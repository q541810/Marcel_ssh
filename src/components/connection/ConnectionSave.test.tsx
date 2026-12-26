// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { useConnectionStore } from '@/stores/connectionStore';
import type { SavedConnection } from '@/lib/types';
import ConnectionList from './ConnectionList';
import MobileConnectionList from '@/mobile/MobileConnectionList';

const ipc = vi.hoisted(() => ({
  getConnections: vi.fn<() => Promise<SavedConnection[]>>(),
  saveConnection: vi.fn<(connection: SavedConnection) => Promise<string>>(),
  listKeys: vi.fn(async () => []),
  hasPassword: vi.fn(async () => false),
  hasPassphrase: vi.fn(async () => false),
  hasSudoPassword: vi.fn(async () => false),
  deleteJumpPassword: vi.fn(async () => {}),
  deleteJumpPassphrase: vi.fn(async () => {}),
}));
vi.mock('@/lib/tauri', () => ipc);
vi.mock('@/hooks/useSessionLifecycle', () => ({ useSessionLifecycle: () => ({}) }));
vi.mock('@/hooks/usePrivacyMode', () => ({ usePrivacyMode: () => false }));
vi.mock('@/stores/memoryStore', () => ({
  useMemoryStore: Object.assign(() => new Map(), { getState: () => ({ watchHostCounts: vi.fn() }) }),
}));

let root: Root;
let container: HTMLDivElement;
const existing: SavedConnection = {
  id: 'stored', name: '旧名称', host: 'example.test', username: 'demo', port: 2222, authMethod: 'Password',
};

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  Element.prototype.scrollIntoView = vi.fn();
  useConnectionStore.setState(useConnectionStore.getInitialState());
  ipc.getConnections.mockResolvedValue([]);
  ipc.saveConnection.mockImplementation(async ({ id }) => id);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

function button(text: string) {
  return Array.from(document.querySelectorAll('button')).find((b) => b.textContent === text)!;
}

function input(placeholder: string) {
  return document.querySelector<HTMLInputElement>(`input[placeholder="${placeholder}"]`)!;
}

function connectionFormDialog() {
  return Array.from(document.querySelectorAll('[role="dialog"]')).find((dialog) =>
    dialog.querySelector('input[placeholder="我的服务器"]'),
  )!;
}

async function type(field: HTMLInputElement, value: string) {
  await act(async () => {
    field.focus();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
    field.blur();
  });
}

async function key(target: EventTarget, key: string) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
  });
}

async function create(mobile: boolean) {
  await act(async () => root.render(mobile ? <MobileConnectionList /> : <ConnectionList />));
  await act(async () => {
    const add = mobile ? button('新建') : document.querySelector<HTMLButtonElement>('[aria-label="新建连接"]')!;
    add.click();
  });
  if (mobile) {
    await act(async () => {
      Array.from(document.querySelectorAll('button'))
        .find((candidate) => candidate.textContent?.includes('SSH 连接'))!
        .click();
    });
  }
  await type(input('我的服务器'), '新名称');
  await type(input('192.168.1.100'), 'example.test');
  await type(input('root'), 'demo');
}

describe.each([false, true])('从连接列表提交（移动端：%s）', (mobile) => {
  it('新建失败能在原表单改好再试，重试使用同一标识', async () => {
    await create(mobile);
    ipc.saveConnection.mockRejectedValueOnce(new Error('写入中断'));
    await act(async () => button('保存').click());
    expect(input('我的服务器').value).toBe('新名称');
    expect(document.querySelector('[role="dialog"] [role="alert"]')?.textContent).toContain('写入中断');
    const first = ipc.saveConnection.mock.calls[0][0];
    await type(input('我的服务器'), '重试名称');
    ipc.getConnections.mockResolvedValueOnce([{ ...first, name: '重试名称' }]);
    await act(async () => button('保存').click());
    expect(ipc.saveConnection).toHaveBeenLastCalledWith({ ...first, name: '重试名称' });
    expect(container.textContent).toContain('重试名称');
  });

  it('编辑失败时保留草稿、不清旧凭据；重试成功才关表单', async () => {
    ipc.getConnections.mockResolvedValue([existing]);
    await act(async () => root.render(mobile ? <MobileConnectionList /> : <ConnectionList />));
    if (mobile) {
      await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="编辑 旧名称"]')!.click());
    } else {
      await act(async () => {
        document.querySelector('[data-conn-id]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true }));
      });
      await act(async () => button('编辑').click());
    }

    await type(input('我的服务器'), '改好名称');
    ipc.saveConnection.mockRejectedValueOnce({ message: '存储不可用' });
    await act(async () => button('保存').click());
    expect(input('我的服务器').value).toBe('改好名称');
    expect(document.querySelector('[role="dialog"] [role="alert"]')?.textContent).toContain('存储不可用');
    expect(useConnectionStore.getState().connections[0].name).toBe('旧名称');
    expect(ipc.deleteJumpPassword).not.toHaveBeenCalled();

    ipc.getConnections.mockResolvedValue([{ ...existing, name: '改好名称' }]);
    await act(async () => button('保存').click());
    expect(ipc.saveConnection).toHaveBeenLastCalledWith(expect.objectContaining({ id: 'stored', name: '改好名称' }));
    expect(ipc.deleteJumpPassword).toHaveBeenCalledWith('stored');
    expect(container.textContent).toContain('改好名称');
    expect(connectionFormDialog().className).toContain('-exit');
  });

  it('新建期间只写一次；落盘成功但回读失败仍显示已保存的行，退场时不可再提交', async () => {
    await create(mobile);
    let finish!: (id: string) => void;
    ipc.saveConnection.mockImplementationOnce(() => new Promise((done) => { finish = done; }));
    ipc.getConnections.mockRejectedValueOnce(new Error('回读不可用'));
    const save = button('保存');
    await act(async () => {
      save.click();
      save.click();
    });
    expect(save.disabled).toBe(true);
    expect(ipc.saveConnection).toHaveBeenCalledTimes(1);
    await key(document, 'Escape');
    expect(connectionFormDialog().className).not.toContain('-exit');
    const saved = ipc.saveConnection.mock.calls[0][0];
    await act(async () => finish(saved.id));
    await act(async () => save.click());
    expect(ipc.saveConnection).toHaveBeenCalledTimes(1);
    expect(useConnectionStore.getState().connections).toEqual([saved]);
    expect(container.textContent).toContain('连接已保存');
    expect(container.textContent).toContain('回读不可用');
    expect(container.textContent).toContain('新名称');
    expect(connectionFormDialog().className).toContain('-exit');
  });

  it('主机和跳板端口只接受输入原文对应的完整整数，失焦后仍可纠正', async () => {
    await create(mobile);
    await act(async () => button('跳板机（可选）').click());
    await type(input('bastion.example.com'), 'bastion.test');
    await type(input('jumpuser'), 'relay');
    const [main, jump] = document.querySelectorAll<HTMLInputElement>('input[inputmode="numeric"]');
    await type(main, '2222');
    await type(jump, '8022');
    for (const raw of ['0', '-5', '999.9', '2e2', '65536', '']) {
      await type(main, raw);
      await type(jump, raw);
      await act(async () => button('保存').click());
      expect([main.value, jump.value]).toEqual([raw, raw]);
      expect(document.body.textContent?.match(/1-65535/g)).toHaveLength(2);
      expect(ipc.saveConnection).not.toHaveBeenCalled();
    }
    await type(main, '1');
    await type(jump, '65535');
    await act(async () => button('保存').click());
    expect(ipc.saveConnection).toHaveBeenCalledWith(expect.objectContaining({ port: 1, jumpPort: 65535 }));
  });
});

it('认证下拉与私钥库各自只消费一次 Escape，表单草稿不丢', async () => {
  await create(false);
  const trigger = document.querySelector<HTMLButtonElement>('[aria-label="认证方式"]')!;
  await act(async () => trigger.click());
  await key(trigger, 'Escape');
  expect(trigger.getAttribute('aria-expanded')).toBe('false');
  expect(document.querySelector('[role="dialog"]')?.className).not.toContain('-exit');
  await act(async () => trigger.click());
  await key(trigger, 'ArrowDown');
  await key(trigger, 'Enter');
  await act(async () => button('选择 / 导入…').click());
  const [form, child] = document.querySelectorAll('[role="dialog"]');
  await key(document, 'Escape');
  expect(child.className).toContain('-exit');
  expect(form.className).not.toContain('-exit');
  expect(input('我的服务器').value).toBe('新名称');
  await key(document, 'Escape');
  expect(form.className).toContain('-exit');
});
