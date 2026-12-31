// @vitest-environment jsdom
import { act } from "react";
import { MAX_ATTACHMENTS } from "@/lib/attachmentAttach";
import { composeUserInput, validateUserInput } from "@/lib/userInput";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const mocks = vi.hoisted(() => ({
  paths: vi.fn(),
  open: vi.fn(),
  keepAlive: vi.fn(),
  name: vi.fn(),
  read: vi.fn(),
  compress: vi.fn(),
  revoke: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: mocks.open }));
vi.mock("@/lib/mobileBridge", () => ({
  withForegroundKeepAlive: mocks.keepAlive,
}));
vi.mock("@/stores/settingsStore", () => ({
  useSettingsStore: (selector: (state: unknown) => unknown) =>
    selector({
      settings: { mobileBackgroundSettings: { keepAliveEnabled: false } },
    }),
}));
vi.mock("@/lib/tauri", () => ({
  agentClipboardPaths: mocks.paths,
  agentGetLocalFileName: mocks.name,
  agentReadLocalFile: mocks.read,
  agentReadMessageImage: vi.fn(),
  agentDeleteMessageImage: vi.fn(async () => {}),
}));
vi.mock("@/lib/imageAttach", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/imageAttach")>()),
  compressImageFile: mocks.compress,
  revokePendingImages: mocks.revoke,
}));

import {
  draftKeyFor,
  resetAgentDrafts,
  useAgentDraftStore,
} from "@/stores/agentDraftStore";
import {
  useAgentAttachments,
  type AgentAttachments,
} from "./useAgentAttachments";

type Args = Parameters<typeof useAgentAttachments>[0];
const args = (overrides: Partial<Args> = {}): Args => ({
  conversationId: "one",
  sessionId: "session-one",
  visionEnabled: true,
  canInteract: true,
  ...overrides,
});
let root: Root;
let container: HTMLDivElement;
let latest: AgentAttachments;
let renders = 0;
let unmounted = false;
function Harness({ options }: { options: Args }) {
  latest = useAgentAttachments(options);
  renders++;
  return null;
}
async function render(options = args()) {
  await act(async () => root.render(<Harness options={options} />));
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}
beforeEach(() => {
  resetAgentDrafts();
  vi.resetAllMocks();
  mocks.keepAlive.mockImplementation(
    async (_enabled: boolean, action: () => Promise<unknown>) => action(),
  );
  mocks.name.mockImplementation(async (path: string) => path.split("/").pop());
  mocks.read.mockImplementation(async (path: string) => ({
    name: path.split("/").pop(),
    base64: btoa("text"),
    size: 4,
  }));
  mocks.compress.mockResolvedValue({
    blob: new Blob(["pic"], { type: "image/png" }),
    previewUrl: "blob:preview",
  });
  mocks.open.mockResolvedValue(null);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  renders = 0;
  unmounted = false;
});
afterEach(() => {
  if (!unmounted) act(() => root.unmount());
  container.remove();
  resetAgentDrafts();
});

describe("useAgentAttachments 双端交互适配", () => {
  it("插件选择文件后撤销授权，不能再导入，原生附件按钮仍可用", async () => {
    await render();
    const verify = vi.fn(async () => { throw new Error("授权已撤销"); });
    mocks.open.mockResolvedValueOnce(["/private.txt"]);
    await act(async () => {
      await expect(latest.pickAttachments(verify)).rejects.toThrow("授权已撤销");
    });
    expect(verify).toHaveBeenCalledWith();
    expect(mocks.read).not.toHaveBeenCalled();
    expect(latest.items).toHaveLength(0);
    mocks.open.mockResolvedValueOnce(["/notes.txt"]);
    await act(async () => latest.handleAttach());
    expect(latest.items[0]?.name).toBe("notes.txt");
  });

  it("插件选择器取消或回程校验时草稿已清空，不导入文件", async () => {
    await render();
    const verify = vi.fn(async () => latest.clear());
    await act(async () => {
      expect(await latest.pickAttachments(verify)).toBe(false);
      expect(verify).not.toHaveBeenCalled();
      mocks.open.mockResolvedValueOnce(["/notes.txt"]);
      expect(await latest.pickAttachments(verify)).toBe(false);
    });
    expect(verify).toHaveBeenCalledOnce();
    expect(mocks.read).not.toHaveBeenCalled();
    expect(latest.items).toHaveLength(0);
  });

  it("会话同步期间可以编辑和导入，但门控解除前不消费发送快照", async () => {
    const reason = "正在同步会话，请稍候";
    await render(args({ sendUnavailableReason: reason }));
    expect(latest.sendUnavailableReason).toBe(reason);
    expect(latest.sendBlockedReason).toBe(reason);
    await act(async () => {
      latest.setText("待发送正文");
      await latest.handleFileObjects([new File(["notes"], "notes.txt")]);
    });
    let snapshot: ReturnType<AgentAttachments["takeSendSnapshot"]> = null;
    await act(async () => {
      snapshot = latest.takeSendSnapshot();
    });
    expect(snapshot).toBeNull();
    expect(latest.sendBlockedReason).toBe(reason);
    expect(latest.notice).toBeNull();
    expect(latest.text).toBe("待发送正文");
    expect(latest.items).toHaveLength(1);
    expect(latest.sending).toBe(false);

    await render(args({ sendUnavailableReason: null }));
    expect(latest.sendBlockedReason).toBeNull();
    expect(latest.notice).toBeNull();
    await act(async () => {
      snapshot = latest.takeSendSnapshot();
    });
    expect(snapshot).toMatchObject({
      text: "待发送正文",
      textAttachments: [{ name: "notes.txt", content: "notes" }],
    });
    await act(async () =>
      latest.finishSend(snapshot!, { status: "committed" }),
    );
  });

  it("关闭文本订阅时输入不会重渲染宿主，发送快照仍读取真实正文", async () => {
    await render(args({ subscribeText: false }));
    const before = renders;
    await act(async () => latest.setText("正在输入的正文"));
    expect(renders).toBe(before);
    expect(latest.text).toBe("");
    expect(latest.hasContent).toBe(false);
    let snapshot: ReturnType<AgentAttachments["takeSendSnapshot"]> = null;
    await act(async () => {
      snapshot = latest.takeSendSnapshot();
    });
    expect(snapshot).toMatchObject({ text: "正在输入的正文" });
    expect(latest.sending).toBe(true);
    await act(async () =>
      latest.finishSend(snapshot!, { status: "committed" }),
    );
    expect(latest.sending).toBe(false);
  });

  it("默认订阅文本，其他会话的编辑不影响当前 hook", async () => {
    await render();
    await act(async () => latest.setText("本会话"));
    expect(latest.text).toBe("本会话");
    const before = renders;
    await act(async () =>
      useAgentDraftStore
        .getState()
        .setText(draftKeyFor("two", "session-two"), "别的会话"),
    );
    expect(renders).toBe(before);
    expect(latest.text).toBe("本会话");
  });

  it("同 session 建立 conversation 时迁移 fallback 草稿", async () => {
    await render(args({ conversationId: null }));
    const fallback = latest.draftKey;
    await act(async () => latest.setText("还没建会话的输入"));
    await render(args({ conversationId: "created" }));
    expect(latest.text).toBe("还没建会话的输入");
    expect(useAgentDraftStore.getState().getDraft(fallback).text).toBe("");
  });

  it("切到别的 session 不会收走上一台主机的 fallback 草稿", async () => {
    const first = draftKeyFor(null, "session-one");
    useAgentDraftStore.getState().setText(first, "第一台主机");
    await render(args({ conversationId: "two", sessionId: "session-two" }));
    expect(latest.text).toBe("");
    expect(useAgentDraftStore.getState().getDraft(first).text).toBe(
      "第一台主机",
    );
  });

  it.each(["", "已输入正文"])(
    "选择器未返回时首次绑定会话，附件跟随原草稿而不丢失：%s",
    async (text) => {
      await render(args({ conversationId: null }));
      const fallback = latest.draftKey;
      await act(async () => latest.setText(text));
      const pending = deferred<string[]>();
      mocks.open.mockReturnValueOnce(pending.promise);
      let operation!: Promise<void>;
      await act(async () => {
        operation = latest.handleAttach();
      });

      await render(args({ conversationId: "created" }));
      await act(async () => {
        pending.resolve(["/notes.txt"]);
        await operation;
      });

      expect(latest.items).toHaveLength(1);
      expect(latest.items[0]).toMatchObject({
        name: "notes.txt",
        status: "ready",
      });
      expect(latest.text).toBe(text);
      expect(
        useAgentDraftStore.getState().getDraft(fallback).attachments,
      ).toEqual([]);
    },
  );

  it("选择器跟随首次绑定后再次切会话，结果仍属于首次绑定的会话", async () => {
    await render(args({ conversationId: null }));
    const pending = deferred<string[]>();
    mocks.open.mockReturnValueOnce(pending.promise);
    let operation!: Promise<void>;
    await act(async () => {
      operation = latest.handleAttach();
    });
    await render(args({ conversationId: "created" }));
    const createdKey = latest.draftKey;
    await render(args({ conversationId: "other" }));

    await act(async () => {
      pending.resolve(["/notes.txt"]);
      await operation;
    });

    expect(latest.items).toEqual([]);
    expect(
      useAgentDraftStore.getState().getDraft(createdKey).attachments[0],
    ).toMatchObject({
      name: "notes.txt",
      status: "ready",
    });
  });

  it.each(["clear", "discard"] as const)(
    "首次绑定后 %s 目标草稿，迟到选择器不能复活原桶或目标桶",
    async (action) => {
      await render(args({ conversationId: null }));
      const fallback = latest.draftKey;
      const pending = deferred<string[]>();
      mocks.open.mockReturnValueOnce(pending.promise);
      let operation!: Promise<void>;
      await act(async () => {
        operation = latest.handleAttach();
      });
      await render(args({ conversationId: "created" }));
      await act(async () =>
        useAgentDraftStore.getState()[action](latest.draftKey),
      );
      await act(async () => {
        pending.resolve(["/notes.txt"]);
        await operation;
      });

      expect(latest.items).toEqual([]);
      expect(
        useAgentDraftStore.getState().getDraft(fallback).attachments,
      ).toEqual([]);
      expect(mocks.read).not.toHaveBeenCalled();
    },
  );

  it("首次绑定期间选择器报错，错误显示在绑定后的草稿", async () => {
    await render(args({ conversationId: null }));
    const fallback = latest.draftKey;
    const pending = deferred<string[]>();
    mocks.open.mockReturnValueOnce(pending.promise);
    let operation!: Promise<void>;
    await act(async () => {
      operation = latest.handleAttach();
    });
    await render(args({ conversationId: "created" }));
    await act(async () => {
      pending.reject({ kind: "Io", message: "文件提供方不可用" });
      await operation;
    });

    expect(latest.notice).toBe("打开文件选择器失败：文件提供方不可用");
    expect(useAgentDraftStore.getState().getDraft(fallback).notice).toBeNull();
  });

  it.each([null, [], "cancel-string", "cancel-error", "cancel-object"])(
    "取消选择器 %s 保持草稿且不报错",
    async (caseName) => {
      await render();
      await act(async () => latest.setText("未发送草稿"));
      if (caseName === "cancel-string")
        mocks.open.mockRejectedValueOnce("File picker cancelled");
      else if (caseName === "cancel-error")
        mocks.open.mockRejectedValueOnce(new Error("dialog dismissed"));
      else if (caseName === "cancel-object")
        mocks.open.mockRejectedValueOnce({
          kind: "Cancelled",
          message: "File picker cancelled",
        });
      else mocks.open.mockResolvedValueOnce(caseName);
      await act(async () => latest.handleAttach());
      expect(latest.text).toBe("未发送草稿");
      expect(latest.notice).toBeNull();
      expect(latest.items).toEqual([]);
      expect(mocks.keepAlive).toHaveBeenCalledWith(false, expect.any(Function));
    },
  );

  it("真实选择器错误展示结构化 message，随后仍可以再次打开", async () => {
    await render();
    mocks.open.mockRejectedValueOnce({ kind: "Io", message: "权限不足" });
    await act(async () => latest.handleAttach());
    expect(latest.notice).toBe("打开文件选择器失败：权限不足");
    mocks.open.mockResolvedValueOnce(["/notes.txt"]);
    await act(async () => latest.handleAttach());
    expect(latest.items[0]).toMatchObject({
      name: "notes.txt",
      status: "ready",
    });
  });

  it("选择器返回时换了会话，文件仍导入打开选择器时的草稿", async () => {
    await render();
    const firstKey = latest.draftKey;
    const pending = deferred<string[]>();
    mocks.open.mockReturnValueOnce(pending.promise);
    let operation!: Promise<void>;
    await act(async () => {
      operation = latest.handleAttach();
    });
    await render(args({ conversationId: "two", sessionId: "session-two" }));
    await act(async () => {
      pending.resolve(["/notes.txt"]);
      await operation;
    });
    expect(latest.items).toEqual([]);
    expect(
      useAgentDraftStore.getState().getDraft(firstKey).attachments[0],
    ).toMatchObject({ name: "notes.txt", status: "ready" });
  });

  it("选择器未返回时主动清理草稿，迟到选择不能复活该草稿", async () => {
    await render();
    const pending = deferred<string[]>();
    mocks.open.mockReturnValueOnce(pending.promise);
    let operation!: Promise<void>;
    await act(async () => {
      operation = latest.handleAttach();
    });
    await act(async () => latest.clear());
    await act(async () => {
      pending.resolve(["/notes.txt"]);
      await operation;
    });
    expect(latest.items).toEqual([]);
    expect(mocks.read).not.toHaveBeenCalled();
  });

  it("旧导入结束不会解除仍然打开的后一次文件选择器的互斥", async () => {
    await render();
    const reading = deferred<{ name: string; base64: string; size: number }>();
    mocks.open.mockResolvedValueOnce(["/first.txt"]);
    mocks.read.mockReturnValueOnce(reading.promise);
    let first!: Promise<void>;
    await act(async () => {
      first = latest.handleAttach();
    });
    expect(mocks.read).toHaveBeenCalledTimes(1);
    const picking = deferred<string[] | null>();
    mocks.open.mockReturnValueOnce(picking.promise);
    let second!: Promise<void>;
    await act(async () => {
      second = latest.handleAttach();
    });
    expect(mocks.open).toHaveBeenCalledTimes(2);
    await act(async () => {
      reading.resolve({ name: "first.txt", base64: btoa("first"), size: 5 });
      await first;
    });
    await act(async () => latest.handleAttach());
    expect(mocks.open).toHaveBeenCalledTimes(2);
    await act(async () => {
      picking.resolve(null);
      await second;
    });
  });

  function desktopPaste(file?: File) {
    const currentTarget = document.createElement("textarea");
    currentTarget.value = latest.text;
    return {
      currentTarget,
      clipboardData: { items: [{ kind: "file", getAsFile: () => file ?? null }] },
      preventDefault: vi.fn(),
    } as unknown as React.ClipboardEvent<HTMLTextAreaElement>;
  }

  const folder = { path: "D:\\工作 目录", name: "工作 目录", isDirectory: true };
  it("桌面粘贴文件夹和任意文件显示独立附件，不改正文或读取内容", async () => {
    await render(args({ pasteLocalPaths: true }));
    act(() => latest.setText("检查这里谢谢"));
    const event = desktopPaste(new File(["secret"], "a.bin"));
    event.currentTarget.setSelectionRange(2, 4);
    mocks.paths.mockResolvedValue([folder, { path: "D:\\a.bin", name: "a.bin", isDirectory: false }]);
    await act(async () => latest.handlePaste(event));
    expect(latest.text).toBe("检查这里谢谢");
    expect(latest.items).toMatchObject([
      { name: folder.name, localKind: "directory", content: folder.path },
      { name: "a.bin", localKind: "file", content: "D:\\a.bin" },
    ]);
    act(() => latest.remove(latest.items[0].id));
    expect(latest.items.map((item) => item.name)).toEqual(["a.bin"]);
    expect(mocks.read).not.toHaveBeenCalled();
    expect(mocks.compress).not.toHaveBeenCalled();
  });

  it("仅路径附件可单独排队、发送、从历史撤回并再次移除", async () => {
    await render(args({ pasteLocalPaths: true, visionEnabled: false }));
    mocks.paths.mockResolvedValue([folder]);
    await act(async () => latest.handlePaste(desktopPaste()));
    expect(latest.hasContent).toBe(true);
    act(() => {
      const queued = latest.takeDetachedDraft()!;
      expect(queued.text).toBe("");
      useAgentDraftStore.getState().restoreDetached(latest.draftKey, queued);
    });
    expect(latest.items[0].localKind).toBe("directory");
    await act(async () => {
      const snapshot = latest.takeSendSnapshot()!;
      const prompt = composeUserInput(snapshot.userInput);
      expect(prompt).toContain("本机文件夹");
      expect(prompt).toContain(folder.path);
      const saved = validateUserInput(prompt, snapshot.userInput)!;
      latest.finishSend(snapshot, { status: "committed" });
      await latest.restoreMessage(saved);
    });
    expect(latest.text).toBe("");
    expect(latest.items[0]).toMatchObject({ localKind: "directory", content: folder.path });
    act(() => latest.remove(latest.items[0].id));
    expect(latest.hasContent).toBe(false);
  });

  it("文件夹没有 File 时仍能粘贴，切换会话不会串入新草稿", async () => {
    await render(args({ pasteLocalPaths: true }));
    const key = latest.draftKey;
    const pending = deferred<(typeof folder)[]>();
    mocks.paths.mockReturnValue(pending.promise);
    let paste!: Promise<void>;
    act(() => { paste = latest.handlePaste(desktopPaste()); });
    expect(latest.importing).toBe(true);
    await render(args({ conversationId: "two", pasteLocalPaths: true }));
    expect(latest.importing).toBe(false);
    expect(latest.sendBlockedReason).toBeNull();
    pending.resolve([folder]);
    await act(async () => paste);
    expect(latest.text).toBe("");
    expect(latest.items).toHaveLength(0);
    expect(useAgentDraftStore.getState().getDraft(key).attachments[0].content).toBe(folder.path);
  });

  it("两次粘贴随首次建会话迁移，后一次先返回时仍保序并拦住直发和排队", async () => {
    await render(args({ conversationId: null, pasteLocalPaths: true }));
    const pending = deferred<(typeof folder)[]>();
    const second = { ...folder, name: "second", path: "D:/second" };
    mocks.paths.mockReturnValueOnce(pending.promise).mockResolvedValueOnce([second]);
    let first!: Promise<void>;
    await act(async () => {
      latest.setText("看这两个目录");
      first = latest.handlePaste(desktopPaste());
      await latest.handlePaste(desktopPaste());
    });
    await render(args({ pasteLocalPaths: true }));
    expect(latest.importing).toBe(true);
    expect(latest.takeSendSnapshot()).toBeNull();
    expect(latest.takeDetachedDraft()).toBeNull();
    await act(async () => {
      pending.resolve([folder]);
      await first;
    });
    expect(latest.items.map((item) => item.content)).toEqual([folder.path, second.path]);
    expect(latest.text).toBe("看这两个目录");
    expect(latest.sendBlockedReason).toBeNull();
  });

  it.each(["移除", "清空", "删除会话"])("%s后迟到的粘贴不能写进新草稿", async (action) => {
    await render(args({ pasteLocalPaths: true }));
    const pending = deferred<(typeof folder)[]>();
    mocks.paths.mockReturnValueOnce(pending.promise);
    let paste!: Promise<void>;
    act(() => { paste = latest.handlePaste(desktopPaste()); });
    act(() => {
      if (action === "移除") latest.remove(latest.items[0].id);
      else if (action === "清空") latest.clear();
      else useAgentDraftStore.getState().discard(latest.draftKey);
      latest.setText("新输入");
    });
    expect(latest.sendBlockedReason).toBeNull();
    await act(async () => {
      if (action === "清空") pending.reject({ kind: "Agent", message: "剪贴板已关闭" });
      else pending.resolve([folder]);
      await paste;
    });
    expect(latest.draft).toMatchObject({ text: "新输入", attachments: [], notice: null });
  });

  it("查路径失败保留文字并提示，重试粘贴能正常发送", async () => {
    await render(args({ pasteLocalPaths: true }));
    mocks.paths.mockRejectedValueOnce({ kind: "Agent", message: "剪贴板忙" }).mockResolvedValueOnce([folder]);
    await act(async () => {
      latest.setText("看这里");
      await latest.handlePaste(desktopPaste());
    });
    expect(latest.draft).toMatchObject({ text: "看这里", attachments: [], notice: "剪贴板忙" });
    expect(latest.sendBlockedReason).toBeNull();
    await act(async () => latest.handlePaste(desktopPaste()));
    act(() => {
      const snapshot = latest.takeSendSnapshot()!;
      expect(snapshot).toMatchObject({ text: "看这里", textAttachments: [{ content: folder.path }] });
      latest.finishSend(snapshot, { status: "committed" });
    });
  });

  it.each(["失败先返回", "成功先返回", "两批都成功", "超限后失败"])("并发粘贴不挤占真实附件名额，%s时有明确提示", async (order) => {
    await render(args({ pasteLocalPaths: true }));
    const entries = Array.from({ length: MAX_ATTACHMENTS }, (_, i) => ({
      ...folder, name: String(i), path: `D:/${i}`,
    }));
    const batch = deferred<(typeof folder)[]>();
    const extra = deferred<(typeof folder)[]>();
    mocks.paths.mockReturnValueOnce(batch.promise).mockReturnValueOnce(extra.promise);
    let first!: Promise<void>;
    let second!: Promise<void>;
    await act(async () => {
      first = latest.handlePaste(desktopPaste());
      second = latest.handlePaste(desktopPaste());
      if (order === "失败先返回") {
        extra.resolve([]);
        await second;
      }
      batch.resolve(order === "超限后失败" ? [...entries, folder] : entries);
      await first;
    });
    if (order !== "失败先返回") {
      expect(latest.importing).toBe(true);
      if (order !== "超限后失败") expect(latest.notice).toBeNull();
      await act(async () => {
        extra.resolve(order === "两批都成功" ? [folder] : []);
        await second;
      });
    }
    expect(latest.items.map((item) => item.content)).toEqual(entries.map((entry) => entry.path));
    expect(latest.notice).toContain(order === "两批都成功" ? "已忽略 1 个" : "无法获取本机路径");
    if (order === "超限后失败") expect(latest.notice).toContain("已忽略 1 个");
    expect(latest.sendBlockedReason).toBeNull();
  });

  it("取消仍在查询的第二批粘贴，保留第一批的超限提示", async () => {
    await render(args({ pasteLocalPaths: true }));
    const extra = deferred<(typeof folder)[]>();
    mocks.paths.mockResolvedValueOnce(Array(MAX_ATTACHMENTS + 1).fill(folder)).mockReturnValueOnce(extra.promise);
    let second!: Promise<void>;
    await act(async () => {
      const first = latest.handlePaste(desktopPaste());
      second = latest.handlePaste(desktopPaste());
      await first;
    });
    const notice = latest.notice;
    expect(notice).toContain("已忽略 1 个");
    act(() => latest.remove(latest.items.find((item) => item.status === "loading")!.id));
    expect(latest.notice).toBe(notice);
    await act(async () => {
      extra.resolve([]);
      await second;
    });
    expect(latest.items).toHaveLength(MAX_ATTACHMENTS);
    expect(latest.notice).toBe(notice);
    act(() => latest.remove(latest.items[0].id));
    expect(latest.notice).toBeNull();
  });

  it("桌面截图查不到路径后，压缩结束前继续阻止直发和排队", async () => {
    await render(args({ pasteLocalPaths: true }));
    const pending = deferred<{ blob: Blob; previewUrl: string }>();
    const image = new File(["png"], "image.png", { type: "image/png" });
    mocks.paths.mockResolvedValueOnce([]);
    mocks.compress.mockReturnValueOnce(pending.promise);
    let paste!: Promise<void>;
    await act(async () => {
      latest.setText("看这张截图");
      paste = latest.handlePaste(desktopPaste(image));
    });
    expect(latest.items).toMatchObject([{ kind: "image", status: "loading" }]);
    expect(latest.takeSendSnapshot()).toBeNull();
    expect(latest.takeDetachedDraft()).toBeNull();
    await act(async () => {
      pending.resolve({ blob: image, previewUrl: "blob:screen" });
      await paste;
    });
    expect(latest.sendBlockedReason).toBeNull();
    expect(latest.items[0]).toMatchObject({ status: "ready", blob: image });
  });

  it("桌面复制的图片保留原件和快照；截图没有路径，混发时不能只发部分图片", async () => {
    await render(args({ pasteLocalPaths: true }));
    const image = new File(["png"], "image.png", { type: "image/png" });
    mocks.paths.mockResolvedValueOnce([{ name: "image.png", path: "/image.png", isDirectory: false }]).mockResolvedValueOnce([]);
    await act(async () => latest.handlePaste(desktopPaste(image)));
    expect(latest.text).toBe("");
    expect(latest.items[0]).toMatchObject({ kind: "image", originalPath: "/image.png", status: "ready" });
    expect(mocks.read).toHaveBeenCalledWith("/image.png");
    await act(async () => latest.handlePaste(desktopPaste(image)));
    expect(latest.items[1].kind).toBe("image");
    expect(latest.items[1].originalPath).toBeUndefined();
    await render(args({ pasteLocalPaths: true, visionEnabled: false }));
    expect(latest.takeSendSnapshot()).toBeNull();
    expect(latest.takeDetachedDraft()).toBeNull();
    await render(args({ pasteLocalPaths: true }));
    act(() => {
      const queued = latest.takeDetachedDraft()!;
      expect(queued.userInput.imageOriginalPaths).toEqual(["/image.png", null]);
      expect(queued.textAttachments).toEqual([]);
      useAgentDraftStore.getState().restoreDetached(latest.draftKey, queued);
    });
    expect(latest.items.map((item) => item.originalPath)).toEqual(["/image.png", undefined]);
    act(() => latest.remove(latest.items[1].id));
    await render(args({ pasteLocalPaths: true, visionEnabled: false }));
    expect(latest.sendBlockedReason).toBeNull();
  });

  it("目录即使以图片扩展名结尾也只引用路径", async () => {
    await render(args({ pasteLocalPaths: true }));
    mocks.paths.mockResolvedValue([{ name: "photos.png", path: "/photos.png", isDirectory: true }]);
    await act(async () => latest.handlePaste(desktopPaste()));
    expect(latest.items[0]).toMatchObject({ localKind: "directory", content: "/photos.png" });
    expect(mocks.read).not.toHaveBeenCalled();
  });

  it("普通文本粘贴不接管，移动端文件粘贴进入附件而不修改文本", async () => {
    await render(args({ pasteLocalPaths: true }));
    const preventDefault = vi.fn();
    const ordinary = {
      clipboardData: { items: [{ kind: "string", type: "text/plain" }] },
      preventDefault,
    } as unknown as React.ClipboardEvent<HTMLTextAreaElement>;
    await act(async () => latest.handlePaste(ordinary));
    expect(preventDefault).not.toHaveBeenCalled();
    await render();
    const file = new File(["notes"], "notes.txt", { type: "text/plain" });
    const filePaste = {
      clipboardData: { items: [{ kind: "file", getAsFile: () => file }] },
      preventDefault,
    } as unknown as React.ClipboardEvent<HTMLTextAreaElement>;
    await act(async () => latest.handlePaste(filePaste));
    expect(mocks.paths).not.toHaveBeenCalled();
    expect(preventDefault).toHaveBeenCalledOnce();
    expect(latest.items[0]).toMatchObject({
      name: "notes.txt",
      content: "notes",
      status: "ready",
    });
    expect(latest.text).toBe("");
    expect(latest.hasContent).toBe(true);
  });

  it("压缩期间切无视觉模型，图片保留并给出发送阻止原因", async () => {
    await render();
    const pending = deferred<{ blob: Blob; previewUrl: string }>();
    mocks.compress.mockReturnValueOnce(pending.promise);
    let operation!: Promise<void>;
    await act(async () => {
      operation = latest.handleFileObjects([new File(["pic"], "photo.png")]);
    });
    expect(latest.importing).toBe(true);
    await render(args({ visionEnabled: false }));
    await act(async () => {
      pending.resolve({
        blob: new Blob(["pic"], { type: "image/png" }),
        previewUrl: "blob:late",
      });
      await operation;
    });
    expect(latest.items).toHaveLength(1);
    expect(latest.sendBlockedReason).toContain("当前模型不支持图片");
    expect(mocks.revoke).not.toHaveBeenCalled();
  });

  it("页面卸载保留草稿及预览，重新挂载仍能看到附件", async () => {
    await render();
    await act(async () =>
      latest.handleFileObjects([new File(["pic"], "photo.png")]),
    );
    const owner = latest.draftKey;
    await act(async () => root.unmount());
    unmounted = true;
    expect(
      useAgentDraftStore.getState().getDraft(owner).attachments,
    ).toHaveLength(1);
    expect(mocks.revoke).not.toHaveBeenCalled();
    root = createRoot(container);
    unmounted = false;
    await render();
    expect(latest.items[0].previewUrl).toBe("blob:preview");
  });
});
