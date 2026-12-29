// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { deviceStorageUsage, revealLocalPath, sftpPreviewCleanup, type StorageUsage } from '@/lib/tauri';
import { StorageSection } from './StorageSection';
import { SearchRegistryProvider, useSearchRegistry } from './helpers';

const { privacy } = vi.hoisted(() => ({ privacy: vi.fn() }));
vi.mock('@/lib/tauri', () => ({
  deviceStorageUsage: vi.fn(),
  sftpPreviewCleanup: vi.fn(),
  revealLocalPath: vi.fn(),
}));
vi.mock('@/hooks/usePrivacyMode', () => ({ usePrivacyMode: privacy }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const sample: StorageUsage = {
  images: 2048,
  pluginArtifacts: 0,
  conversations: 1024,
  previews: 1024,
  memory: 0,
  sync: 0,
  updates: 0,
  temporary: 0,
  settings: 0,
  linux: 0,
  partial: false,
  folders: [{ kind: 'application', path: '/home/user/data', bytes: 4096 }],
};

const host = document.createElement('div');
let root: ReturnType<typeof createRoot>;
const navigate = vi.fn();
function RegisteredLabels() {
  const { items } = useSearchRegistry();
  return <output>{items.map((item) => item.label).join(',')}</output>;
}
async function render(desktop = true, active = true) {
  root = createRoot(host);
  await act(async () => {
    root.render(
      <SearchRegistryProvider>
        <StorageSection
          desktop={desktop}
          active={active}
          History={({ open, onClose }) => (open ? <button onClick={onClose}>关闭历史</button> : null)}
          onNavigate={navigate}
        />
        {!active && <RegisteredLabels />}
      </SearchRegistryProvider>,
    );
  });
}
function button(label: string) {
  return Array.from(host.querySelectorAll('button')).find(
    (b) => (b.getAttribute('aria-label') ?? b.textContent) === label,
  );
}
async function click(label: string) {
  await act(async () => {
    button(label)!.click();
  });
}
afterEach(() => {
  act(() => root.unmount());
  vi.resetAllMocks();
});

describe('设备存储', () => {
  it('总量只统计一次，图例与色条顺序一致，明细按用量排序', async () => {
    vi.mocked(deviceStorageUsage).mockResolvedValue({
      ...sample,
      sync: 512,
      memory: 512,
      updates: 1024,
    });
    await render();
    expect(host.querySelector('[aria-live=polite]')?.textContent).toContain('6.0 KB');
    expect(Array.from(host.querySelectorAll('dd'), (el) => el.textContent)).toEqual([
      '1.0 KB',
      '2.0 KB',
      '512 B',
      '2.5 KB',
    ]);
    expect(host.querySelector('ul')).toBeNull();
    await click('占用明细');
    expect(host.querySelector('li')?.textContent).toContain('图片附件');
    await click('查看更新');
    expect(navigate).toHaveBeenCalledWith('about');
  });

  it.each([true, false])('明细展开和收起都有动画，收起途中能重新打开（桌面 %s）', async (desktop) => {
    vi.mocked(deviceStorageUsage).mockResolvedValue({ ...sample, memory: 1024 });
    await render(desktop);
    const toggle = button('占用明细')!;
    const arrow = toggle.querySelector('svg')!;
    const panel = host.querySelector(`[id="${toggle.getAttribute('aria-controls')}"]`)!;
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    await click('占用明细');
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(arrow.classList.contains('rotate-90')).toBe(true);
    const reveal = panel.querySelector('.transient-reveal-enter')!;
    act(() => Simulate.animationEnd(reveal));
    await click('占用明细');
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(arrow.classList.contains('rotate-90')).toBe(false);
    expect(reveal.classList.contains('transient-reveal-exit')).toBe(true);
    expect(button('管理记忆')?.tabIndex).toBe(-1);
    await click('占用明细');
    expect(arrow.classList.contains('rotate-90')).toBe(true);
    expect(reveal.classList.contains('transient-reveal-enter')).toBe(true);
    act(() => Simulate.animationEnd(reveal));
    expect(button('管理记忆')?.tabIndex).toBe(0);
    await click('占用明细');
    act(() => Simulate.animationEnd(reveal));
    expect(panel.querySelector('ul')).toBeNull();
  });

  it('桌面搜索登记管理项，隐藏时不扫描文件', async () => {
    await render(true, false);
    expect(host.querySelector('output')?.textContent).toBe('聊天记录管理,本机插件附件,SFTP 预览缓存');
    expect(deviceStorageUsage).not.toHaveBeenCalled();
  });

  it.each([true, false])('聊天和归档共用一个管理入口，关闭后重新统计（桌面 %s）', async (desktop) => {
    vi.mocked(deviceStorageUsage)
      .mockResolvedValueOnce(sample)
      .mockResolvedValueOnce({ ...sample, images: 0 });
    await render(desktop);
    expect(host.textContent).toContain('聊天记录管理');
    expect(host.textContent).toContain('归档');
    const historyButtons = Array.from(host.querySelectorAll('button')).filter((b) =>
      /聊天|归档/.test(b.getAttribute('aria-label') ?? b.textContent ?? ''),
    );
    expect(historyButtons).toHaveLength(1);
    await click('查看聊天历史');
    await click('关闭历史');
    await click('占用明细');
    expect(host.querySelector('ul')?.textContent).not.toContain('图片附件');
    expect(deviceStorageUsage).toHaveBeenCalledTimes(2);
  });

  it('清理预览后重新统计', async () => {
    vi.mocked(sftpPreviewCleanup).mockResolvedValueOnce(undefined);
    vi.mocked(deviceStorageUsage)
      .mockResolvedValueOnce(sample)
      .mockResolvedValueOnce({ ...sample, previews: 0 });
    await render();
    expect(host.textContent).toContain('可清理 1.0 KB');
    expect(sftpPreviewCleanup).not.toHaveBeenCalled();
    await click('清理预览缓存');
    expect(sftpPreviewCleanup).toHaveBeenCalledTimes(1);
    expect(button('清理预览缓存')?.disabled).toBe(true);
    expect(host.querySelector('[aria-live=polite]')?.textContent).toContain('3.0 KB');
  });

  it('桌面端定位后端返回的目录，定位失败就地反馈', async () => {
    vi.mocked(deviceStorageUsage).mockResolvedValue(sample);
    vi.mocked(revealLocalPath).mockRejectedValue({ kind: 'Config', message: '找不到目录' });
    await render();
    expect(host.textContent).toContain('/home/user/data');
    await click('浏览应用数据文件夹');
    expect(revealLocalPath).toHaveBeenCalledWith('/home/user/data');
    expect(host.querySelector('[role=alert]')?.textContent).toContain('找不到目录');
  });

  it('手机显示文件夹用量，隐藏系统私有路径和浏览按钮', async () => {
    vi.mocked(deviceStorageUsage).mockResolvedValue(sample);
    await render(false);
    expect(host.textContent).toContain('应用数据文件夹');
    expect(host.textContent).not.toContain('/home/user/data');
    expect(button('浏览应用数据文件夹')).toBeUndefined();
  });

  it('手机总量、图例和明细包含本机 Linux', async () => {
    vi.mocked(deviceStorageUsage).mockResolvedValue({ ...sample, linux: 8192 });
    await render(false);
    expect(host.textContent).toContain('已使用 12.0 KB');
    const linux = Array.from(host.querySelectorAll('dt')).find((dt) => dt.textContent === '本机 Linux');
    expect(linux?.nextElementSibling?.textContent).toBe('8.0 KB');
    await click('占用明细');
    expect(host.querySelector('li')?.textContent).toContain('本机 Linux 环境');
  });

  it.each([true, false])('插件附件与聊天图片各算一次，删除对话不等于清空附件（桌面 %s）', async (desktop) => {
    vi.mocked(deviceStorageUsage).mockResolvedValue({ ...sample, pluginArtifacts: 3072, linux: 8192 });
    await render(desktop);
    expect(host.textContent).toContain('已使用 15.0 KB');
    expect(host.textContent).toContain('占用 3.0 KB。删除对话或卸载插件后，附件仍保留在本机');
    expect(button('管理附件')).toBeDefined();
    const amounts = Object.fromEntries(Array.from(host.querySelectorAll('dt'))
      .map((dt) => [dt.textContent, dt.nextElementSibling?.textContent]));
    expect(amounts['图片附件']).toBe('2.0 KB');
    expect(amounts['插件附件']).toBe('3.0 KB');
    await click('占用明细');
    expect(host.querySelector('ul')?.textContent).toContain('本机插件附件3.0 KB');
  });

  it('旧组件标注上次统计值，连接失败后仍显示本体用量', async () => {
    vi.mocked(deviceStorageUsage)
      .mockResolvedValueOnce({ ...sample, linux: 8192, linuxStatus: 'cached' })
      .mockResolvedValueOnce({ ...sample, linuxStatus: 'unavailable' });
    await render(false);
    expect(host.textContent).toContain('上次统计值');
    await click('刷新');
    expect(host.textContent).toContain('暂时无法读取本机 Linux 占用');
    expect(host.textContent).toContain('已使用 4.0 KB');
  });

  it('隐私模式不显示含本机用户名的目录', async () => {
    privacy.mockReturnValue(true);
    vi.mocked(deviceStorageUsage).mockResolvedValue(sample);
    await render();
    expect(host.textContent).not.toContain('/home/user/data');
  });

  it('统计失败可以重试，部分结果有提示', async () => {
    vi.mocked(deviceStorageUsage)
      .mockRejectedValueOnce({ kind: 'Config', message: '读取失败' })
      .mockResolvedValueOnce({ ...sample, partial: true });
    await render();
    expect(host.textContent).toContain('读取失败');
    await click('刷新');
    expect(host.textContent).toContain('部分文件无法读取');
    expect(host.querySelector('[role=alert]')).toBeNull();
  });
});
