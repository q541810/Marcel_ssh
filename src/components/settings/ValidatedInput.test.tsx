// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ValidatedInput } from './ValidatedInput';
import { SettingsActionsProvider } from '@/hooks/SettingsActionsContext';
import type { AppSettings } from '@/lib/types';

let root: Root;
let host: HTMLDivElement;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});
const native = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
function input(element: HTMLInputElement, value: string) {
  act(() => {
    native.call(element, value);
    element.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

const ctxValue = {
  settings: {} as AppSettings,
  update: () => {},
  setPreview: () => {},
  saving: false,
  saveError: null,
  validationErrors: [],
  registerValidator: () => () => {},
  clearValidationErrors: () => {},
};

describe('ValidatedInput 数字转换', () => {
  it('超长数字钳到 JS 安全整数，正常值原样传出', async () => {
    let last = -1;
    await act(async () =>
      root.render(
        <SettingsActionsProvider value={ctxValue}>
          <ValidatedInput
            type="number"
            value={last}
            onChange={(v) => {
              last = v;
            }}
            validate={() => null}
          />
        </SettingsActionsProvider>,
      ),
    );
    const el = document.body.querySelector<HTMLInputElement>('input')!;
    input(el, '5000');
    expect(last).toBe(5000);
    input(el, '999999999999999999999999');
    expect(last).toBe(Number.MAX_SAFE_INTEGER);
    // 浮点计数串（number 输入允许科学计数法）同样被钳住。
    input(el, '1e25');
    expect(last).toBe(Number.MAX_SAFE_INTEGER);
  });
});
