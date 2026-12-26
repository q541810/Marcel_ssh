// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import HtmlVisualization from "@/components/agent/HtmlVisualization";
import MobileHtmlVisualization from "@/components/agent/MobileHtmlVisualization";
import * as viz from "@/lib/htmlVisualization";
import type { AgentMessage } from "@/lib/types";

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("matchMedia", () => ({
    addEventListener() {},
    removeEventListener() {},
  }));
  vi.useFakeTimers();
  vi.setSystemTime(1_000_000);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  document.documentElement.style.removeProperty("--marcel-viz-background");
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function mount(View = HtmlVisualization) {
  const render = async (fragment: string, isExecuting = true, token = "a") => {
    const message: AgentMessage = {
      id: "m",
      role: "tool",
      content: "",
      timestamp: "",
      isExecuting,
      toolResult: {
        toolName: "render_html",
        toolCallId: token,
        arguments: { title: "图表", fragment },
        success: true,
        blocked: false,
        result: "",
        summary: "",
      },
    };
    await act(async () => root.render(<View message={message} />));
  };
  await render("");
  const frame = host.querySelector("iframe")!;
  const post = vi.spyOn(frame.contentWindow!, "postMessage");
  await load(frame);
  return { render, frame, post };
}

async function load(frame: HTMLIFrameElement) {
  await act(async () => {
    frame.dispatchEvent(new Event("load"));
  });
}

describe("useHtmlVisualization", () => {
  it.each([HtmlVisualization, MobileHtmlVisualization])(
    "only posts changed markup while a long script is streaming (case %#)",
    async (View) => {
      const settled = vi.spyOn(viz, "buildSettledVisualizationDoc");
      const { render, frame, post } = await mount(View);
      const prefix = "<section>" + "<p>123</p>".repeat(502) + "图表</section>";
      await render(prefix);
      let fragment = prefix + "<script>";
      for (let i = 0; i < 50; i++) {
        vi.advanceTimersByTime(150);
        fragment += i === 49 ? "</script>" : "draw();".repeat(100);
        await render(fragment);
      }
      expect(post).toHaveBeenCalledTimes(2);
      expect(post.mock.calls.map(([data]) => data.fragment)).toEqual([
        prefix,
        fragment,
      ]);
      expect(settled).not.toHaveBeenCalled();
      await render(fragment, false);
      expect(settled).toHaveBeenCalledTimes(1);
      expect(frame.srcdoc).toContain(fragment);
    },
  );

  it("distinguishes an empty preview from no post, and allows revisiting earlier markup", async () => {
    const { render, post } = await mount();
    await render("<script>");
    await render("<script>foo");
    await render("<p>a</p>");
    await render("<p>b</p><script>");
    await render("<p>a</p><script>");
    await render("<script>foo");
    expect(post.mock.calls.map(([data]) => data.fragment)).toEqual([
      "",
      "<p>a</p>",
      "<p>b</p>",
      "<p>a</p>",
      "",
    ]);
  });

  it("waits for a new fragment on extra loads, but replays after a theme, token or stage change", async () => {
    const { render, frame, post } = await mount();
    const prefix = "<p>a</p>";
    await render(prefix);
    await load(frame);
    expect(post).toHaveBeenCalledTimes(1);
    await render(prefix + "<script>");
    expect(post).toHaveBeenCalledTimes(2);
    await act(async () => {
      document.documentElement.style.setProperty(
        "--marcel-viz-background",
        "#234567",
      );
    });
    expect(frame.srcdoc).toContain("#234567");
    await render(prefix + "<script>changed");
    expect(post).toHaveBeenCalledTimes(2);
    await load(frame);
    expect(post).toHaveBeenCalledTimes(3);
    await render(prefix, true, "b");
    expect(post).toHaveBeenCalledTimes(3);
    await load(frame);
    expect(post).toHaveBeenLastCalledWith(
      { type: viz.HTML_VIZ_STREAM_MESSAGE, token: "b", fragment: prefix },
      "*",
    );
    await render(prefix, false, "b");
    await load(frame);
    await render(prefix, true, "b");
    expect(post).toHaveBeenCalledTimes(4);
    await load(frame);
    expect(post).toHaveBeenCalledTimes(5);
  });

  it("does not replay a pending phone update into an unexpected navigation", async () => {
    const { render, frame, post } = await mount(MobileHtmlVisualization);
    await render("<p>x</p>");
    await render("<p>new</p>");
    await load(frame);
    vi.advanceTimersByTime(viz.MOBILE_VIZ_STREAM_THROTTLE_MS);
    expect(post).toHaveBeenCalledTimes(1);
  });

  it("keeps the latest phone update across a reload, still respecting the throttle", async () => {
    const { render, frame, post } = await mount(MobileHtmlVisualization);
    await render("<p>x</p>");
    await render("<p>new</p><script>");
    await load(frame);
    await render("<p>latest</p><script>foo");
    vi.advanceTimersByTime(viz.MOBILE_VIZ_STREAM_THROTTLE_MS - 1);
    expect(post).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(1);
    expect(post.mock.calls.map(([data]) => data.fragment)).toEqual([
      "<p>x</p>",
      "<p>latest</p>",
    ]);
  });

  it("cancels pending phone updates on settlement without losing the final script", async () => {
    const { render, frame, post } = await mount(MobileHtmlVisualization);
    await render("<p>x</p>");
    await render("<p>latest</p><script>");
    const final = "<p>latest</p><script>draw()</script>";
    await render(final, false);
    vi.advanceTimersByTime(viz.MOBILE_VIZ_STREAM_THROTTLE_MS);
    expect(post).toHaveBeenCalledTimes(1);
    expect(frame.srcdoc).toContain(final);
  });
});
