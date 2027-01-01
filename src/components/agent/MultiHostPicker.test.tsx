// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import type { SavedConnection } from '@/lib/types';
import { MobileSurfaceVisible } from '@/mobile/ui/MobileSurfaceVisible';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const mocks = vi.hoisted(() => ({
  privacy: false,
  connections: [] as SavedConnection[],
}));

vi.mock('@/hooks/usePrivacyMode', () => ({
  usePrivacyMode: () => mocks.privacy,
}));

vi.mock('@/stores/connectionStore', () => ({
  useConnectionStore: (selector: (s: Record<string, unknown>) => unknown) =>
    selector({ connections: mocks.connections, fetchConnections: vi.fn() }),
}));

vi.mock('@/stores/sessionStore', () => ({
  useSessionStore: (selector: (s: Record<string, unknown>) => unknown) =>
    selector({
      sessions: { s1: {
        id: 's1', configId: 'c1', connectionId: 'root@10.0.0.1:22', status: 'connected',
        sshTarget: { name: '生产机', username: 'root', host: '10.0.0.1', port: 22 },
      } },
      activeSessionId: 's1',
    }),
}));

vi.mock('@/stores/settingsStore', () => ({
  DEFAULT_EXPERIMENTAL_SETTINGS: { multiHostConnectionIds: [] },
  useSettingsStore: (selector: (s: Record<string, unknown>) => unknown) =>
    selector({
      settings: { experimentalSettings: { multiHostConnectionIds: [] } },
      update: vi.fn(),
    }),
}));

import MultiHostPicker from './MultiHostPicker';

const CURRENT: SavedConnection = {
  id: 'c1',
  name: '生产机',
  host: '10.0.0.1',
  port: 22,
  username: 'root',
  authMethod: 'Password',
};

/** 当前机之外的另一台：多机清单里就是它漏掉了脱敏。 */
const OTHER: SavedConnection = {
  id: 'c2',
  name: '备份机',
  host: 'db.internal',
  port: 2222,
  username: 'deploy',
  authMethod: 'PrivateKey',
};

let container: HTMLDivElement;
let root: Root;

async function openPicker() {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<MobileSurfaceVisible.Provider value><MultiHostPicker /></MobileSurfaceVisible.Provider>);
  });
  const trigger = Array.from(container.querySelectorAll('button')).find((b) =>
    (b.textContent ?? '').includes('生产机'),
  );
  if (!trigger) throw new Error('找不到目标机器按钮');
  await act(async () => {
    trigger.click();
  });
}

beforeEach(() => {
  mocks.privacy = false;
  mocks.connections = [CURRENT, OTHER];
});

afterEach(() => {
  act(() => root?.unmount());
  container?.remove();
  // 弹层用 createPortal 挂到 body，卸载后清掉残留容器
  document.body.innerHTML = '';
});

/**
 * 隐私模式：目标机器清单里的 `user@host:port` 也要脱敏。
 *
 * 连接列表、快速连接、HostKey 提示都走 lib/privacy 的 formatConnLabel，多机选择器
 * 却是裸插值——开了隐私模式，主机名和端口照样明晃晃地摊在 Agent 面板顶栏的弹层里。
 * 这里把「当前机」和「可跨机目标」两种行都钉住。
 */
describe('多机目标清单的隐私模式', () => {
  it('替换工作区后立即收起目标清单，恢复工作区不重新打开旧弹窗', async () => {
    await openPicker();
    expect(document.body.textContent).toContain('deploy@db.internal:2222');
    for (const visible of [false, true]) {
      await act(async () => root.render(
        <MobileSurfaceVisible.Provider value={visible}><MultiHostPicker /></MobileSurfaceVisible.Provider>,
      ));
      expect(document.body.textContent).not.toContain('deploy@db.internal:2222');
    }
  });

  it('关闭时显示真实地址', async () => {
    await openPicker();

    expect(document.body.textContent).toContain('root@10.0.0.1:22');
    expect(document.body.textContent).toContain('deploy@db.internal:2222');
  });

  it('保存项已换机时，当前机器显示已连接的目标，其他可勾选主机不受影响', async () => {
    mocks.connections = [{ ...CURRENT, name: '新主机', host: 'new.test', port: 9999 }, OTHER];
    await openPicker();
    expect(document.body.textContent).toContain('root@10.0.0.1:22');
    expect(document.body.textContent).not.toContain('new.test');
    expect(document.body.textContent).not.toContain('新主机');
    expect(document.body.textContent).toContain('deploy@db.internal:2222');
  });

  it('在线时删除保存项，隐私模式下当前机器仍脱敏', async () => {
    mocks.connections = [OTHER];
    mocks.privacy = true;
    await openPicker();
    expect(document.body.textContent).toContain('root@***:****');
    expect(document.body.textContent).not.toContain('10.0.0.1');
  });

  it('开启时主机与端口都脱敏，且不泄漏真实值', async () => {
    mocks.privacy = true;
    await openPicker();

    expect(document.body.textContent).toContain('root@***:****');
    expect(document.body.textContent).toContain('deploy@***:****');
    expect(document.body.textContent).not.toContain('10.0.0.1');
    expect(document.body.textContent).not.toContain('db.internal');
    expect(document.body.textContent).not.toContain('2222');
  });
});
