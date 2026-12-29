// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest';
import { syncSystemInsets } from '@/lib/mobileBridge';

afterEach(() => {
  delete window.AndroidBridge;
  document.documentElement.removeAttribute('style');
});

const root = () => document.documentElement.style;

describe('syncSystemInsets', () => {
  it('同步顶部安全区，旋转或收起状态栏后能清除旧高度，键盘与导航栏不叠加', () => {
    let insets = '0px,24px,23.97px';
    window.AndroidBridge = { getInsetBottoms: () => insets } as unknown as typeof window.AndroidBridge;
    syncSystemInsets();
    expect(root().getPropertyValue('--status-bar-top')).toBe('23.97px');
    expect(root().getPropertyValue('--nav-bar-bottom')).toBe('24px');

    insets = '280px,0px,0px';
    syncSystemInsets();
    expect(root().getPropertyValue('--status-bar-top')).toBe('0px');
    expect(root().getPropertyValue('--ime-bottom')).toBe('280px');
    expect(root().getPropertyValue('--nav-bar-bottom')).toBe('0px');
  });

  it('旧桥只返回两个高度时保持底部逻辑，顶部仍由系统安全区决定', () => {
    window.AndroidBridge = { getInsetBottoms: () => '0px,48px' } as unknown as typeof window.AndroidBridge;
    syncSystemInsets();
    expect(root().getPropertyValue('--ime-bottom')).toBe('0px');
    expect(root().getPropertyValue('--nav-bar-bottom')).toBe('48px');
    expect(root().getPropertyValue('--status-bar-top')).toBe('');
  });

  it('旧版 APK 没有这个方法 / 非 Android 环境：什么都不写，也不抛', () => {
    expect(() => syncSystemInsets()).not.toThrow();
    window.AndroidBridge = {} as unknown as typeof window.AndroidBridge;
    expect(() => syncSystemInsets()).not.toThrow();
    expect(root().getPropertyValue('--nav-bar-bottom')).toBe('');
  });

  it('原生抛异常：吞掉，不阻塞启动', () => {
    window.AndroidBridge = {
      getInsetBottoms: () => {
        throw new Error('boom');
      },
    } as unknown as typeof window.AndroidBridge;
    expect(() => syncSystemInsets()).not.toThrow();
  });
});
