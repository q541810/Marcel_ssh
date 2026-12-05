// @vitest-environment jsdom
import { act, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const celebrateTyping = vi.fn();
vi.mock("@/stores/typingConfetti", () => ({
  celebrateTyping: (...args: unknown[]) => celebrateTyping(...args),
}));

import { AgentTextarea } from "./AgentDraft";
import { getAgentInputMaxHeight, useAgentInputMaxHeight } from "@/hooks/useViewportSize";
import { useAgentDraftStore } from "@/stores/agentDraftStore";

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  act(() => root.render(<AgentTextarea draftKey="supreme-test" maxHeight={96} />));
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

/** React 受控 textarea 要走原生 setter 才会触发 onChange。 */
function typeInto(el: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set;
  act(() => {
    setter?.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

describe("AgentTextarea x supreme effects", () => {
  it("hands the previous and the new text to the effect on every change", () => {
    const el = host.querySelector("textarea") as HTMLTextAreaElement;
    typeInto(el, "h");
    typeInto(el, "hi");
    expect(celebrateTyping).toHaveBeenCalledTimes(2);
    expect(celebrateTyping).toHaveBeenNthCalledWith(1, el, "", "h");
    expect(celebrateTyping).toHaveBeenNthCalledWith(2, el, "h", "hi");
  });

  it("does not let the effect get in the way of the draft itself", () => {
    const el = host.querySelector("textarea") as HTMLTextAreaElement;
    typeInto(el, "hello");
    expect(useAgentDraftStore.getState().drafts["supreme-test"]?.text).toBe("hello");
  });

  it("is not triggered by programmatic draft changes such as clearing after send", () => {
    const el = host.querySelector("textarea") as HTMLTextAreaElement;
    typeInto(el, "hello");
    celebrateTyping.mockClear();
    act(() => useAgentDraftStore.getState().setText("supreme-test", ""));
    expect(celebrateTyping).not.toHaveBeenCalled();
  });
});

describe("Agent input max height", () => {
  it("scales with the panel instead of using a fixed pixel ceiling", () => {
    expect(getAgentInputMaxHeight(768)).toBe(384);
    expect(getAgentInputMaxHeight(400)).toBe(200);
    expect(getAgentInputMaxHeight(2160)).toBe(1080);
  });

  it("keeps a usable minimum in very short panels", () => {
    expect(getAgentInputMaxHeight(80)).toBe(120);
  });

  it("recalculates when the panel resizes and ignores hidden zero-height panels", () => {
    let panelHeight = 768;
    let resize: ResizeObserverCallback = () => {};
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.dataset.region === "agent-panel" ? panelHeight : 0;
    });
    vi.stubGlobal("ResizeObserver", class {
      constructor(callback: ResizeObserverCallback) {
        resize = callback;
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    });

    function Probe() {
      const ref = useRef<HTMLDivElement>(null);
      const maxHeight = useAgentInputMaxHeight(ref);
      return <div ref={ref} data-testid="probe" data-max-height={maxHeight} />;
    }

    act(() => root.render(
      <div data-region="agent-panel">
        <Probe />
      </div>,
    ));
    const probe = host.querySelector('[data-testid="probe"]') as HTMLElement;
    expect(probe.dataset.maxHeight).toBe("384");

    panelHeight = 400;
    act(() => resize([], {} as ResizeObserver));
    expect(probe.dataset.maxHeight).toBe("200");

    panelHeight = 0;
    act(() => resize([], {} as ResizeObserver));
    expect(probe.dataset.maxHeight).toBe("200");
  });

  it("starts measuring when a conditionally mounted composer appears", () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.dataset.region === "agent-panel" ? 600 : 0;
    });

    function ConditionalProbe({ enabled }: { enabled: boolean }) {
      const ref = useRef<HTMLDivElement>(null);
      const maxHeight = useAgentInputMaxHeight(ref, enabled);
      return (
        <div data-region="agent-panel">
          {enabled && <div ref={ref} data-testid="conditional-probe" data-max-height={maxHeight} />}
        </div>
      );
    }

    act(() => root.render(<ConditionalProbe enabled={false} />));
    expect(host.querySelector('[data-testid="conditional-probe"]')).toBeNull();

    act(() => root.render(<ConditionalProbe enabled />));
    const probe = host.querySelector('[data-testid="conditional-probe"]') as HTMLElement;
    expect(probe.dataset.maxHeight).toBe("300");
  });
});
