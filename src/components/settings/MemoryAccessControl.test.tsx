// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
(globalThis as Record<string, unknown>).ResizeObserver = class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

import { MemoryAccessControl } from './MemoryAccessControl';
import { DEFAULT_MEMORY_SETTINGS } from '@/stores/settingsStore';

let host: HTMLDivElement | null = null;
let root: Root | null = null;

async function render(mobile: boolean, value: 'off' | 'readOnly' | 'readWrite', disabled = false) {
  const onChange = vi.fn();
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(
      <MemoryAccessControl
        mobile={mobile}
        value={value}
        disabled={disabled}
        onChange={onChange}
        ariaLabel="共享记忆权限"
      />,
    );
  });
  return onChange;
}

afterEach(async () => {
  await act(async () => root?.unmount());
  host?.remove();
  document.querySelectorAll('body > div').forEach((node) => node.remove());
  root = null;
  host = null;
});

describe('MCP memory access control', () => {
  it('keeps external clients read-only and the internal subagent writable by default', () => {
    expect(DEFAULT_MEMORY_SETTINGS.mcpAccess).toBe('readOnly');
    expect(DEFAULT_MEMORY_SETTINGS.mcpSubagentAccess).toBe('readWrite');
  });

  it('lets mobile users choose read/write with its consequences visible', async () => {
    const onChange = await render(true, 'readOnly');
    const trigger = document.querySelector<HTMLButtonElement>('button[aria-haspopup="dialog"]')!;
    expect(trigger.textContent).toBe('只读');
    await act(async () => {
      trigger.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    const options = document.querySelectorAll<HTMLButtonElement>('[role="radio"]');
    expect(options).toHaveLength(3);
    expect(options[2].textContent).toContain('可在记忆管理页撤销');
    await act(async () => {
      options[2].dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(onChange).toHaveBeenCalledWith('readWrite');
  });

  it('disables the selector when the memory master switch is off', async () => {
    await render(false, 'readOnly', true);
    expect(document.querySelector('button')?.disabled).toBe(true);
  });
});
