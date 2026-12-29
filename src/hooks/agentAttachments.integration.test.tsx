// @vitest-environment jsdom
import { act } from "react";
import { Simulate } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import AgentPanel from "@/components/agent/AgentPanel";
import MobileAgentHost from "@/mobile/MobileAgentHost";
import { useTaskStore } from "@/stores/taskStore";
import {
  draftKeyFor,
  resetAgentDrafts,
  useAgentDraftStore,
} from "@/stores/agentDraftStore";
import { conversationIsBusy, useConversationStore } from "@/stores/conversationStore";
import { MAX_QUEUED_MESSAGES, drainQueue, useAgentQueueStore } from "@/stores/agentQueueStore";
import { useSessionStore } from "@/stores/sessionStore";
import { useConnectionStore } from "@/stores/connectionStore";
import { useSettingsStore } from "@/stores/settingsStore";
import { useJobStore } from "@/stores/jobStore";
import { useDebugStore } from "@/stores/debugStore";
import { cleanupTaskListeners } from "@/stores/agentStreamManager";
import { storedMessageToAgentMessage } from "@/stores/messageConversion";
import * as memoryNav from "@/stores/memoryNav";
import { resetBackHandlers } from "@/lib/backHandler";
import { createModel } from "@/lib/llmRegistry";
import type {
  AgentMessage,
  SavedConnection,
  UserInputMetadata,
} from "@/lib/types";

const native = vi.hoisted(() => ({
  open: vi.fn(),
  clipboardPaths: vi.fn(),
  fileName: vi.fn(),
  readFile: vi.fn(),
  readImage: vi.fn(),
  resolveImage: vi.fn(),
  deleteImage: vi.fn(),
  saveImages: vi.fn(),
  startTask: vi.fn(),
  requestInterjection: vi.fn(),
  loadFullActiveMessages: vi.fn(),
  loadEarlierMessages: vi.fn(),
  truncate: vi.fn(),
  getConnections: vi.fn(),
  listen: vi.fn(),
}));

// Keep the real hosts, transcript, hooks, stores and attachment codecs. Only
// native I/O, browser graphics and unrelated panels are substituted below.
vi.mock("@/lib/tauri", () => ({
  agentClipboardPaths: native.clipboardPaths,
  agentGetLocalFileName: native.fileName,
  agentReadLocalFile: native.readFile,
  agentReadMessageImage: native.readImage,
  agentResolveImagePath: native.resolveImage,
  agentDeleteMessageImage: native.deleteImage,
  agentSaveMessageImages: native.saveImages,
  agentStartTask: native.startTask,
  agentRequestInterjection: native.requestInterjection,
  jobPendingNotice: vi.fn().mockResolvedValue(null),
  // 发任务前补齐完整活跃段；这些用例的会话没有落库历史。
  agentLoadFullActiveMessages: native.loadFullActiveMessages,
  agentLoadEarlierMessages: native.loadEarlierMessages,
  agentTruncateConversation: native.truncate,
  getConnections: native.getConnections,
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: native.open }));
vi.mock("@tauri-apps/api/event", () => ({ listen: native.listen }));
vi.mock("@tauri-apps/api/core", () => ({
  convertFileSrc: (path: string) => `asset://${path}`,
}));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({
  writeText: vi.fn().mockResolvedValue(undefined),
}));
vi.mock("@/components/terminal/TerminalInstanceManager", () => ({
  terminalInstanceManager: {
    prepareReconnect: vi.fn(),
    onReconnected: vi.fn(),
    showDisconnectBanner: vi.fn(),
    setStdinEnabled: vi.fn(),
  },
}));
vi.mock("@/components/settings/ChatHistoryModal", () => ({
  default: () => null,
}));
vi.mock("@/components/agent/AgentTasksDrawer", () => ({
  AgentTasksDrawer: () => null,
}));
vi.mock("@/components/agent/MultiHostPicker", () => ({ default: () => null }));
vi.mock("@/components/agent/AgentCommandMenu", async () => {
  const { forwardRef } = await import("react");
  return { default: forwardRef(() => null) };
});
vi.mock("@/components/agent/ReasoningEffortPicker", () => ({
  ReasoningEffortPicker: () => null,
}));
vi.mock("@/mobile/MobileActiveAgentsSheet", () => ({ default: () => null }));
vi.mock("@/mobile/MobileApprovalSheet", () => ({ default: () => null }));
vi.mock("@/mobile/MobileChatHistorySheet", () => ({ default: () => null }));
vi.mock("@/mobile/MobileMultiHostPicker", () => ({ default: () => null }));

const CONVERSATION = "attachment-conversation";
const SESSION = "attachment-session";
const CONNECTION = "attachment-connection";
const DRAFT = draftKeyFor(CONVERSATION, SESSION);
const TIME = "2026-10-09T00:00:00.000Z";
const QUESTION = "帮我检查这份配置";
const FILE_BODY = "port=22\nworker.limit=8\n" + "trace-line\n".repeat(300);
const SAVED_IMAGE = `${CONVERSATION}/previous/screen.webp`;
const IMAGE_DATA = "data:image/webp;base64,c2NyZWVu";
const connection: SavedConnection = {
  id: CONNECTION,
  name: "测试服务器",
  host: "example.test",
  port: 22,
  username: "test",
  authMethod: "Password",
};

type FileReply = { name: string; base64: string; size: number };
type HostComponent = typeof AgentPanel | typeof MobileAgentHost;
let host: HTMLDivElement;
let root: Root;
let frames: Map<number, FrameRequestCallback>;
let nextFrame: number;
let fileReplies: Map<string, FileReply>;
let createUrlDescriptor: PropertyDescriptor | undefined;
let revokeUrlDescriptor: PropertyDescriptor | undefined;

function encodedFile(name: string, text: string): FileReply {
  const bytes = new TextEncoder().encode(text);
  return {
    name,
    base64: btoa(
      Array.from(bytes, (byte) => String.fromCharCode(byte)).join(""),
    ),
    size: bytes.length,
  };
}

function filePath(platform: string, name: string): string {
  // The mobile URI deliberately has no extension: the native display name,
  // not a content:// document identifier, must drive attachment classification.
  return platform === "mobile"
    ? `content://test.documents/document/${name === "config.log" ? "101" : "102"}`
    : `D:/fixtures/${name}`;
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

function draft() {
  return useAgentDraftStore.getState().getDraft(DRAFT);
}

function button(label: string, scope: ParentNode = host): HTMLButtonElement {
  const result = scope.querySelector<HTMLButtonElement>(
    `button[aria-label="${label}"]`,
  );
  if (!result) throw new Error(`Missing action: ${label}`);
  return result;
}

function textarea(): HTMLTextAreaElement {
  const result = host.querySelector("textarea");
  if (!result) throw new Error("Composer not mounted");
  return result;
}

async function click(label: string, scope?: ParentNode) {
  await act(async () => button(label, scope).click());
}

async function typeQuestion(value: string) {
  await act(async () => {
    const input = textarea();
    input.value = value;
    Simulate.change(input);
  });
}

async function chooseFiles(paths: string[]) {
  native.open.mockResolvedValueOnce(paths);
  await click("添加图片或文本文件");
}

async function waitForReady(count: number) {
  await act(async () => {
    await vi.waitFor(
      () => {
        expect(draft().attachments).toHaveLength(count);
        expect(draft().attachments.map((item) => item.status)).toEqual(
          Array(count).fill("ready"),
        );
      },
      { interval: 5, timeout: 2000 },
    );
  });
}

async function closePreview(platform: string) {
  const dialog = document.querySelector('[role="dialog"]')!;
  await click("关闭附件预览", document);
  await act(async () => {
    const animated =
      platform === "mobile"
        ? document.querySelector('[data-region="agent-attachment-preview"]')!
        : dialog;
    if (platform === "mobile") {
      // jsdom has no AnimationEvent feature detection; dispatch React's
      // animation event directly for the full-screen shell's onAnimationEnd.
      Simulate.animationEnd(animated);
    } else {
      animated.dispatchEvent(new Event("animationend", { bubbles: true }));
    }
  });
  expect(document.querySelector('[role="dialog"]')).toBeNull();
}

function setVision(enabled: boolean) {
  const settings = useSettingsStore.getState().settings;
  useSettingsStore.setState({
    settings: {
      ...settings,
      showMascot: false, // 这里的画布只模拟附件编码。
      llmRegistry: {
        ...settings.llmRegistry,
        models: [
          {
            ...createModel("test-channel", "test-model"),
            id: "test-model",
            vision: enabled,
          },
        ],
      },
    },
  });
}

async function mount(Host: HostComponent) {
  await act(async () => root.render(<Host />));
  expect(textarea().disabled).toBe(false);
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  frames = new Map();
  nextFrame = 0;
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
    frames.set(++nextFrame, callback);
    return nextFrame;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => frames.delete(id));
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  Object.defineProperty(HTMLElement.prototype, "scrollTo", {
    configurable: true,
    value: vi.fn(),
  });
  Object.defineProperty(HTMLElement.prototype, "scrollBy", {
    configurable: true,
    value: vi.fn(),
  });
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", {
    configurable: true,
    value: vi.fn(),
  });

  // jsdom does not decode images or provide a canvas. Keep compressImageFile
  // real and substitute only those browser facilities.
  vi.stubGlobal(
    "Image",
    class {
      width = 64;
      height = 48;
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      set src(_value: string) {
        queueMicrotask(() => this.onload?.());
      }
    },
  );
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
    drawImage: vi.fn(),
  } as unknown as CanvasRenderingContext2D);
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation(
    (callback) => callback(new Blob(["encoded-image"], { type: "image/webp" })),
  );
  createUrlDescriptor = Object.getOwnPropertyDescriptor(URL, "createObjectURL");
  revokeUrlDescriptor = Object.getOwnPropertyDescriptor(URL, "revokeObjectURL");
  let nextUrl = 0;
  Object.defineProperty(URL, "createObjectURL", {
    configurable: true,
    value: vi.fn(() => `blob:attachment-${++nextUrl}`),
  });
  Object.defineProperty(URL, "revokeObjectURL", {
    configurable: true,
    value: vi.fn(),
  });

  resetAgentDrafts();
  resetBackHandlers();
  useAgentQueueStore.setState({ items: {}, paused: {} });
  useTaskStore.setState(useTaskStore.getInitialState(), true);
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  useSessionStore.setState(useSessionStore.getInitialState(), true);
  useConnectionStore.setState(useConnectionStore.getInitialState(), true);
  useSettingsStore.setState(useSettingsStore.getInitialState(), true);
  useJobStore.setState(useJobStore.getInitialState(), true);
  useDebugStore.setState({ debug67Mode: false });
  useSessionStore.setState({
    activeSessionId: SESSION,
    sessions: {
      [SESSION]: {
        id: SESSION,
        configId: CONNECTION,
        connectionId: "test@example.test:22",
        status: "connected",
        createdAt: TIME,
      },
    },
  });
  useConnectionStore.setState({
    connections: [connection],
    activeConnectionId: CONNECTION,
  });
  useConversationStore.setState({
    activeConversationId: CONVERSATION,
    activeConversationBySession: { [SESSION]: CONVERSATION },
    activeConversationByConnection: { [CONNECTION]: CONVERSATION },
    conversations: {
      [CONVERSATION]: {
        id: CONVERSATION,
        title: "附件测试",
        connectionId: CONNECTION,
        createdAt: TIME,
        updatedAt: TIME,
      },
    },
    messages: {
      [CONVERSATION]: [
        {
          id: "history",
          role: "assistant",
          content: "可以开始提问。",
          timestamp: TIME,
        },
      ],
    },
  });
  setVision(true);

  fileReplies = new Map();
  for (const platform of ["desktop", "mobile"]) {
    fileReplies.set(
      filePath(platform, "config.log"),
      encodedFile("config.log", FILE_BODY),
    );
    fileReplies.set(
      filePath(platform, "screen.png"),
      encodedFile("screen.png", "image-source"),
    );
  }
  native.fileName.mockImplementation(
    async (path: string) =>
      fileReplies.get(path)?.name ?? path.split("/").pop(),
  );
  native.readFile.mockImplementation(async (path: string) => {
    const reply = fileReplies.get(path);
    if (!reply) throw new Error(`Missing native file fixture: ${path}`);
    return reply;
  });
  native.readImage.mockResolvedValue(IMAGE_DATA);
  native.resolveImage.mockImplementation(
    async (path: string) => `D:/app/images/${path}`,
  );
  native.deleteImage.mockResolvedValue(undefined);
  native.saveImages.mockResolvedValue([`${CONVERSATION}/sent/image.webp`]);
  native.startTask.mockResolvedValue("started");
  native.loadFullActiveMessages.mockResolvedValue({
    messages: [],
    hasEarlier: false,
    activeTruncated: false,
  });
  native.truncate.mockResolvedValue({
    deletedMessages: 2,
    planAdjusted: false,
    plan: null,
    planTaskId: null,
  });
  native.getConnections.mockResolvedValue([connection]);
  native.listen.mockImplementation(async () => vi.fn());
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  for (const taskId of Object.keys(useTaskStore.getState().tasks))
    cleanupTaskListeners(taskId);
  resetAgentDrafts();
  resetBackHandlers();
  host.remove();
  delete (HTMLElement.prototype as Partial<HTMLElement>).scrollTo;
  delete (HTMLElement.prototype as Partial<HTMLElement>).scrollBy;
  delete (HTMLElement.prototype as Partial<HTMLElement>).scrollIntoView;
  if (createUrlDescriptor)
    Object.defineProperty(URL, "createObjectURL", createUrlDescriptor);
  else delete (URL as unknown as Record<string, unknown>).createObjectURL;
  if (revokeUrlDescriptor)
    Object.defineProperty(URL, "revokeObjectURL", revokeUrlDescriptor);
  else delete (URL as unknown as Record<string, unknown>).revokeObjectURL;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe.each([
  ["desktop", AgentPanel],
  ["mobile", MobileAgentHost],
] as const)("%s 附件完整用户流程", (platform, Host) => {
  function sentInput() {
    const taskId = native.startTask.mock.calls[0][5] as string;
    const listener = native.listen.mock.calls.find(([channel]) => channel === `agent://stream/${taskId}`)![1];
    return { taskId, emit: (payload: object) => listener({ payload }) };
  }

  function startRunning() {
    useTaskStore.setState({
      activeTaskId: "running",
      tasks: {
        running: {
          id: "running", sessionId: SESSION, conversationId: CONVERSATION,
          prompt: "前一轮", mode: "agent", status: "executing", createdAt: TIME,
        },
      },
    });
  }

  if (platform === "desktop") {
    it.each(["发送", "加入队列", "插入"])("粘贴文件后立即%s，查到路径前不会单独发出文字", async (action) => {
      if (action !== "发送") startRunning();
      await mount(Host);
      await typeQuestion(QUESTION);
      const folder = { path: "D:/fixtures", name: "fixtures", isDirectory: true };
      const lookup = deferred<(typeof folder)[]>();
      native.clipboardPaths.mockReturnValueOnce(lookup.promise);
      if (action === "插入") native.requestInterjection.mockResolvedValueOnce(true);
      const input = textarea();
      await act(async () => {
        Simulate.paste(input, {
          clipboardData: { items: [{ kind: "file", getAsFile: () => null }] } as unknown as DataTransfer,
        });
        // 回车不经按钮，旧按钮也可能还没来得及重绘。
        if (action === "插入") button(action).click();
        else Simulate.keyDown(input, { key: "Enter" });
      });
      expect(native.clipboardPaths).toHaveBeenCalledOnce();
      expect(native.startTask).not.toHaveBeenCalled();
      expect(native.requestInterjection).not.toHaveBeenCalled();
      expect(useAgentQueueStore.getState().items[CONVERSATION]).toBeUndefined();
      expect(input.value).toBe(QUESTION);
      expect(host.textContent).toContain("附件正在读取");
      if (action === "发送") expect(button(action).disabled).toBe(true);
      else expect(host.querySelector("[data-queue-actions]")).toBeNull();

      await act(async () => lookup.resolve([folder]));
      await waitForReady(1);
      await click(action);
      const expected = {
        text: QUESTION,
        textAttachments: [{ name: folder.name, content: folder.path, localKind: "directory" }],
      };
      if (action === "发送") {
        expect(native.startTask).toHaveBeenCalledOnce();
        expect(native.startTask.mock.calls[0][8]).toMatchObject(expected);
      } else {
        const queue = useAgentQueueStore.getState().items[CONVERSATION];
        expect(queue).toHaveLength(1);
        expect(queue[0].draft.userInput).toMatchObject(expected);
        if (action === "插入") {
          expect(native.requestInterjection).toHaveBeenCalledOnce();
          expect(native.requestInterjection.mock.calls[0][0].userInput).toMatchObject(expected);
        }
      }
      expect(draft()).toMatchObject({ text: "", attachments: [] });
    });
  }

  it("改写在消息气泡和重开历史中可见，图片和附件保留，后续快照不带原文", async () => {
    await mount(Host);
    await typeQuestion(QUESTION);
    await chooseFiles([filePath(platform, "config.log"), filePath(platform, "screen.png")]);
    await waitForReady(2);
    await click("发送");
    await act(async () => vi.waitFor(() => expect(native.startTask).toHaveBeenCalledOnce()));
    const { taskId, emit } = sentInput();
    const text = "用插件处理后的提问";
    const change = { type: "pluginUserMessage", conversationId: CONVERSATION, requestId: null, text };
    await act(async () => emit({ ...change, conversationId: "其他对话" }));
    expect(host.textContent).toContain(QUESTION);
    await act(async () => {
      emit(change);
      emit({ type: "messageSaved", role: "user", dbId: "saved", conversationId: CONVERSATION });
      emit({ ...change, text: null }); // 迟到或重复的事件不能改动已确认的消息
    });
    expect(host.textContent).toContain(text);
    expect(host.textContent).toContain("插件已改写");
    expect(host.textContent).not.toContain(QUESTION);
    const conversation = useConversationStore.getState();
    const message = conversation.messages[CONVERSATION].find((m) => m.dbId === "saved")!;
    expect(message).toMatchObject({
      userInput: { text, pluginRewritten: true, textAttachments: [{ content: FILE_BODY }] },
      imagePaths: [`${CONVERSATION}/sent/image.webp`],
    });
    expect(message.content).toContain(FILE_BODY);
    expect(useTaskStore.getState().tasks[taskId].prompt).toBe(message.content);
    expect(JSON.stringify(conversation.snapshotHistory(CONVERSATION))).not.toContain(QUESTION);
    expect(conversation.conversations[CONVERSATION].title).toBe("附件测试");
    const reloaded = storedMessageToAgentMessage({
      id: "saved", role: "user", conversationId: CONVERSATION, content: message.content,
      createdAt: TIME, timestamp: TIME, userInputJson: JSON.stringify(message.userInput),
      imagePathsJson: JSON.stringify(message.imagePaths),
    });
    await act(async () => {
      emit({ type: "done" });
      conversation.updateConversationMessages(CONVERSATION, () => [reloaded]);
    });
    expect(host.textContent).toContain("插件已改写");
    expect(host.textContent).toContain(text);
    expect(host.textContent).not.toContain(QUESTION);
    expect(native.deleteImage).not.toHaveBeenCalled();
  });

  it("发送前被插件拦下，退还草稿、保留后写的字，不污染上一轮或下一次请求", async () => {
    const previous: AgentMessage = {
      id: "old", dbId: "old", role: "user", content: "已完成", turnState: "completed", timestamp: TIME,
    };
    useConversationStore.setState({
      messages: { [CONVERSATION]: [previous] }, historyCoverage: { [CONVERSATION]: "complete" },
    });
    await mount(Host);
    await typeQuestion(QUESTION);
    await chooseFiles([filePath(platform, "config.log"), filePath(platform, "screen.png")]);
    await waitForReady(2);
    const blob = draft().attachments.find((a) => a.kind === "image")!.blob;
    await click("发送");
    await act(async () => vi.waitFor(() => expect(native.startTask).toHaveBeenCalledOnce()));
    await typeQuestion("补充");
    const { taskId, emit } = sentInput();
    const rejected = { type: "pluginUserMessage", conversationId: CONVERSATION, requestId: null, text: null };
    await act(async () => {
      emit(rejected);
      emit(rejected);
      emit({ type: "error", message: "插件已拦截本次操作" });
    });
    const conversation = useConversationStore.getState();
    expect(conversation.messages[CONVERSATION]).toEqual([previous]);
    expect(JSON.stringify(conversation.snapshotHistory(CONVERSATION))).not.toContain(QUESTION);
    expect(useTaskStore.getState().tasks[taskId]).toMatchObject({ status: "failed", prompt: "" });
    expect(host.textContent).toContain("插件已拦截本次操作");
    expect(textarea().value).toBe(`${QUESTION}\n\n补充`);
    expect(draft().attachments).toHaveLength(2);
    expect(draft().attachments.find((a) => a.kind === "image")!.blob).toBe(blob);
    expect(draft().attachments.find((a) => a.kind === "text")!.content).toBe(FILE_BODY);
    expect(native.deleteImage.mock.calls).toEqual([[`${CONVERSATION}/sent/image.webp`]]);
    expect(native.readImage).not.toHaveBeenCalled();
  });

  it.each(["拦截", "手动切换后拦截", "放行", "改写"])("建议卡回信只在放行后记住目标模式，保留手写草稿（%s）", async (outcome) => {
    useTaskStore.setState({ mode: "plan" });
    const update = vi.fn(async () => {});
    useSettingsStore.setState(({ settings }) => ({
      settings: { ...settings, defaultAgentMode: "plan" }, loaded: true, update,
    }));
    useConversationStore.setState({
      historyCoverage: { [CONVERSATION]: "complete" },
      messages: { [CONVERSATION]: [{
        id: "suggestion", role: "tool", content: "", timestamp: TIME,
        toolResult: {
          toolName: "suggest_next", toolCallId: "suggest-1", summary: "", result: "", success: true, blocked: false,
          arguments: { question: "接着执行吗？", options: [{ text: "按计划执行", mode: "auto" }, "暂时不做"] },
        },
      }] },
    });
    await mount(Host);
    await typeQuestion("自己另写的话");
    const pick = () => host.querySelector<HTMLButtonElement>('[data-testid="suggestion-card"] button')!;
    expect(pick().disabled).toBe(false);
    await act(async () => pick().click());
    const { emit } = sentInput();
    expect(useTaskStore.getState().mode).toBe("auto");
    expect(update).not.toHaveBeenCalledWith({ defaultAgentMode: "auto" });
    if (outcome === "放行" || outcome === "改写") {
      await act(async () => {
        if (outcome === "改写") {
          emit({ type: "pluginUserMessage", conversationId: CONVERSATION, requestId: null, text: "改写后执行" });
        }
        emit({ type: "messageSaved", role: "user", dbId: "saved", conversationId: CONVERSATION });
      });
      expect(update).toHaveBeenCalledWith({ defaultAgentMode: "auto" });
      expect(update).toHaveBeenCalledOnce();
      expect(textarea().value).toBe("自己另写的话");
      return;
    }
    const switchAgain = outcome === "手动切换后拦截";
    await act(async () => {
      if (switchAgain) useTaskStore.getState().setMode("agent");
      emit({ type: "pluginUserMessage", conversationId: CONVERSATION, requestId: null, text: null });
      emit({ type: "error", message: "插件未放行" });
    });
    expect(useTaskStore.getState().mode).toBe(switchAgain ? "agent" : "plan");
    expect(update).not.toHaveBeenCalledWith({ defaultAgentMode: "auto" });
    expect(textarea().value).toBe("自己另写的话");
    expect(pick().disabled).toBe(false);
    expect(host.textContent).toContain("插件未放行");
  });

  it("未加载插件记忆只提示一次，可从该轮检查设置，消息仍继续发送", async () => {
    const open = vi.spyOn(memoryNav, "openMemorySettings").mockImplementation(() => {});
    await mount(Host);
    await typeQuestion(QUESTION);
    await click("发送");
    const { emit } = sentInput();
    const warning = { type: "pluginMemoryUnavailable", conversationId: CONVERSATION };
    await act(async () => {
      emit({ type: "messageSaved", role: "user", dbId: "saved", conversationId: CONVERSATION });
      emit({ ...warning, conversationId: "其他会话" });
    });
    expect(host.textContent).not.toContain("本轮未加载插件记忆");
    await act(async () => {
      emit(warning);
      emit(warning);
      emit({ type: "textDelta", text: "继续回答" });
      emit({ type: "done" });
    });
    expect(host.textContent?.match(/本轮未加载插件记忆/g)).toHaveLength(1);
    expect(host.textContent).toContain("继续回答");
    const button = Array.from(host.querySelectorAll("button")).find((b) => b.textContent === "检查记忆设置");
    await act(async () => button!.click());
    expect(open).toHaveBeenCalledOnce();
    const snapshot = useConversationStore.getState().snapshotHistory(CONVERSATION);
    expect(JSON.stringify(snapshot)).not.toMatch(/未加载插件记忆|pluginMemoryUnavailable/);
  });

  it("大图预览失败才读取原 Blob，临时结果不写回草稿", async () => {
    const loaded = deferred<void>();
    const original = FileReader.prototype.readAsDataURL;
    const read = vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementation(function (
      this: FileReader, blob: Blob,
    ) {
      this.addEventListener("loadend", () => loaded.resolve());
      original.call(this, blob);
    });
    await mount(Host);
    await chooseFiles([filePath(platform, "screen.png")]);
    await waitForReady(1);
    const item = draft().attachments[0];
    await click("预览 screen.png");
    const image = document.querySelector<HTMLImageElement>('img[alt="screen.png"]')!;
    expect(image.src).toBe(item.previewUrl);
    expect(read).not.toHaveBeenCalled();
    await act(async () => image.dispatchEvent(new Event("error")));
    expect(read.mock.calls[0][0]).toBe(item.blob);
    await act(async () => loaded.promise);
    expect(read).toHaveBeenCalledOnce();
    expect(document.querySelector<HTMLImageElement>('img[alt="screen.png"]')?.src)
      .toBe(`data:image/webp;base64,${btoa("encoded-image")}`);
    expect(draft().attachments[0]).not.toHaveProperty("dataUrl");
  });

  it("新图发送时才读 Blob，读取中独占会话，失败恢复原图，重试发送同一份字节", async () => {
    const read = vi.spyOn(FileReader.prototype, "readAsDataURL");
    await mount(Host);
    await typeQuestion(QUESTION);
    await chooseFiles([filePath(platform, "screen.png")]);
    await waitForReady(1);
    const item = draft().attachments[0];
    expect(item.blob).toBeInstanceOf(Blob);
    expect(item).not.toHaveProperty("dataUrl");
    expect(read).not.toHaveBeenCalled();
    let fail!: () => void;
    read.mockImplementationOnce(function (this: FileReader) {
      fail = () => this.dispatchEvent(new Event("error"));
    });
    await click("发送");
    expect(read.mock.calls[0][0]).toBe(item.blob);
    expect(conversationIsBusy(CONVERSATION)).toBe(true);
    await expect(useTaskStore.getState().startTask(
      SESSION, "插队", CONNECTION, [], [], { conversationId: CONVERSATION },
    )).rejects.toMatchObject({ kind: "ConversationBusy" });
    await typeQuestion("补充");
    await act(async () => fail());
    expect(conversationIsBusy(CONVERSATION)).toBe(false);
    expect(native.saveImages).not.toHaveBeenCalled();
    expect(native.startTask).not.toHaveBeenCalled();
    expect(draft().text).toBe(`${QUESTION}\n\n补充`);
    expect(draft().attachments[0].blob).toBe(item.blob);
    expect(draft().notice).toContain("读取图片失败");
    expect(URL.revokeObjectURL).not.toHaveBeenCalledWith(item.previewUrl);
    await click("发送");
    await act(async () => vi.waitFor(() => expect(native.startTask).toHaveBeenCalledOnce()));
    expect(native.saveImages.mock.calls[0][2]).toEqual([
      `data:image/webp;base64,${btoa("encoded-image")}`,
    ]);
    expect(URL.revokeObjectURL).toHaveBeenCalledWith(item.previewUrl);
    expect(HTMLCanvasElement.prototype.toBlob).toHaveBeenCalledOnce();
  });

  it("排队只保留 Blob，取回编辑与队列满退回分别重建预览，移除再次回收", async () => {
    startRunning();
    const read = vi.spyOn(FileReader.prototype, "readAsDataURL");
    await mount(Host);
    await chooseFiles([filePath(platform, "screen.png")]);
    await waitForReady(1);
    const original = draft().attachments[0];
    await click("加入队列");
    const queued = useAgentQueueStore.getState().items[CONVERSATION][0].draft.images[0];
    expect(queued.blob).toBe(original.blob);
    expect(queued).not.toHaveProperty("previewUrl");
    expect(queued).not.toHaveProperty("dataUrl");
    expect(URL.revokeObjectURL).toHaveBeenCalledWith(original.previewUrl);
    await click("取回第 1 条到输入框编辑");
    const restored = draft().attachments[0];
    expect(restored.blob).toBe(original.blob);
    expect(restored.previewUrl).toBe("blob:attachment-3");
    await act(async () => {
      for (let i = 0; i < MAX_QUEUED_MESSAGES; i++) {
        useAgentQueueStore.getState().enqueue({
          conversationId: CONVERSATION, sessionId: SESSION,
          draft: {
            text: String(i), textAttachments: [], skills: [], images: [],
            userInput: { version: 1, text: String(i), textAttachments: [] },
          },
        });
      }
    });
    await click("加入队列");
    expect(draft().notice).toContain("上限");
    expect(URL.revokeObjectURL).toHaveBeenCalledWith(restored.previewUrl);
    expect(draft().attachments[0].blob).toBe(original.blob);
    expect(button("预览 screen.png").querySelector("img")?.src).toBe("blob:attachment-4");
    await click("移除 screen.png");
    expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:attachment-4");
    expect(read).not.toHaveBeenCalled();
    expect(HTMLCanvasElement.prototype.toBlob).toHaveBeenCalledOnce();
  });

  it("出队时新旧图按原顺序保存，读取取消则原样留队，重试成功才清理旧图", async () => {
    startRunning();
    const read = vi.spyOn(FileReader.prototype, "readAsDataURL");
    await mount(Host);
    await act(async () => useAgentDraftStore.getState().restoreMessage(DRAFT, {
      text: QUESTION, imagePaths: [SAVED_IMAGE],
    }));
    await chooseFiles([filePath(platform, "screen.png")]);
    await waitForReady(2);
    await click("加入队列");
    const head = useAgentQueueStore.getState().items[CONVERSATION][0];
    expect(read).not.toHaveBeenCalled();
    read.mockImplementationOnce(function (this: FileReader) {
      this.dispatchEvent(new Event("abort"));
    });
    await act(async () => {
      useTaskStore.setState({ tasks: {}, activeTaskId: null });
      await drainQueue(CONVERSATION);
    });
    expect(useAgentQueueStore.getState().items[CONVERSATION][0]).toBe(head);
    expect(useAgentQueueStore.getState().paused[CONVERSATION]?.kind).toBe("startFailed");
    expect(native.saveImages).not.toHaveBeenCalled();
    expect(native.deleteImage).not.toHaveBeenCalled();
    await act(async () => {
      useAgentQueueStore.getState().resume(CONVERSATION);
      await vi.waitFor(() => expect(native.startTask).toHaveBeenCalledOnce());
    });
    expect(native.saveImages.mock.calls[0][2]).toEqual([
      IMAGE_DATA, `data:image/webp;base64,${btoa("encoded-image")}`,
    ]);
    expect(read).toHaveBeenCalledTimes(2);
    expect(native.deleteImage).toHaveBeenCalledWith(SAVED_IMAGE);
  });

  it("导入文本不盖住原提问，可从紧凑卡片预览和移除", async () => {
    await mount(Host);
    await typeQuestion(QUESTION);
    await chooseFiles([filePath(platform, "config.log")]);
    await waitForReady(1);
    expect(textarea().value).toBe(QUESTION);
    expect(host.textContent).not.toContain("worker.limit=8");
    expect(button("发送").disabled).toBe(false);
    await click("预览 config.log");
    expect(document.querySelector("pre")?.textContent).toBe(FILE_BODY);
    expect(textarea().value).toBe(QUESTION);
    await closePreview(platform);
    await click("移除 config.log");
    expect(draft().attachments).toHaveLength(0);
    expect(textarea().value).toBe(QUESTION);
    expect(host.querySelector('[aria-label="预览 config.log"]')).toBeNull();
    expect(document.querySelector('[role="dialog"]')).toBeNull();
  });

  it("只有文本附件也能发送，读取未完成时禁发；完整正文交给后端，消息仍显示附件卡", async () => {
    const reading = deferred<FileReply>();
    native.readFile.mockImplementationOnce(() => reading.promise);
    await mount(Host);
    expect(button("发送").disabled).toBe(true);
    await chooseFiles([filePath(platform, "config.log")]);
    expect(draft().attachments[0]?.status).toBe("loading");
    expect(button("发送").disabled).toBe(true);
    await click("发送");
    expect(native.startTask).not.toHaveBeenCalled();
    await act(async () =>
      reading.resolve(encodedFile("config.log", FILE_BODY)),
    );
    await waitForReady(1);
    expect(textarea().value).toBe("");
    expect(button("发送").disabled).toBe(false);
    await click("发送");
    expect(native.startTask).toHaveBeenCalledOnce();
    const request = native.startTask.mock.calls[0];
    expect(request[1]).toContain("===== 文件名: config.log =====");
    expect(request[1]).toContain(FILE_BODY);
    expect(request[8]).toMatchObject({
      version: 1,
      text: "",
      textAttachments: [{ name: "config.log", content: FILE_BODY }],
    });
    expect(draft().attachments).toHaveLength(0);
    const sent = useConversationStore
      .getState()
      .messages[CONVERSATION].find((message) => message.role === "user")!;
    const bubble = host.querySelector(`[data-message-id="${sent.id}"]`)!;
    expect(bubble.textContent).toContain("config.log");
    expect(bubble.textContent).not.toContain("worker.limit=8");
    expect(bubble.querySelector('[aria-label="移除 config.log"]')).toBeNull();
    await click("预览 config.log", bubble);
    expect(document.querySelector("pre")?.textContent).toBe(FILE_BODY);
    await closePreview(platform);
  });

  it("没有可用路径的图片在无视觉时保留草稿并阻止发送，换模型后同一附件可用", async () => {
    setVision(false);
    await mount(Host);
    await typeQuestion("看看这张截图");
    if (platform === "mobile") {
      await chooseFiles([filePath(platform, "screen.png")]);
    } else {
      await act(async () => useAgentDraftStore.getState().importFiles(DRAFT, [
        new File(["screenshot"], "screen.png", { type: "image/png" }),
      ]));
    }
    await waitForReady(1);
    const imageId = draft().attachments[0].id;
    expect(draft().attachments[0].kind).toBe("image");
    expect(button("预览 screen.png").disabled).toBe(false);
    expect(host.textContent).toContain("不支持图片");
    expect(button("发送").disabled).toBe(true);
    await click("发送");
    expect(native.startTask).not.toHaveBeenCalled();
    expect(native.deleteImage).not.toHaveBeenCalled();
    await act(async () => setVision(true));
    expect(button("发送").disabled).toBe(false);
    expect(draft().attachments[0].id).toBe(imageId);
    expect(textarea().value).toBe("看看这张截图");
  });

  it("有原件的图片可单独发送：随模型切换提示，历史中保留快照，撤回不重读原件", async () => {
    const path = filePath("desktop", "screen.png");
    await mount(Host);
    await chooseFiles([path]);
    await waitForReady(1);
    expect(button("预览 screen.png").title).toBe(path);
    expect(host.textContent).toContain("含本机路径");
    await act(async () => setVision(false));
    expect(host.textContent).toContain("仅发送本机路径");
    expect(button("发送").disabled).toBe(false);
    await click("发送");
    await act(async () => vi.waitFor(() => expect(native.startTask).toHaveBeenCalledOnce()));
    const [, prompt, , , history, , , , metadata] = native.startTask.mock.calls[0];
    expect(prompt.split(path)).toHaveLength(2);
    expect(prompt).not.toContain("sent/image.webp");
    expect(metadata).toEqual({
      version: 1, text: "", textAttachments: [], imageOriginalPaths: [path], imagePathsOnlyThisTurn: true,
    });
    expect(history.entries.at(-2).message).toMatchObject({
      content: prompt, imagePaths: [`${CONVERSATION}/sent/image.webp`],
    });
    expect(native.saveImages).toHaveBeenCalledOnce();
    const sent = useConversationStore.getState().messages[CONVERSATION].find((m) => m.role === "user")!;
    const bubble = host.querySelector(`[data-message-id="${sent.id}"]`)!;
    expect(bubble.textContent).not.toContain(path);
    expect(button("预览 screen.png", bubble).title).toBe(path);
    await act(async () => {
      for (const taskId of Object.keys(useTaskStore.getState().tasks)) cleanupTaskListeners(taskId);
      useTaskStore.setState({ tasks: {}, activeTaskId: null });
    });
    await act(async () => bubble.querySelector<HTMLButtonElement>('button[title="撤回到这条消息"]')!.click());
    await waitForReady(1);
    expect(draft().attachments[0]).toMatchObject({
      name: "screen.png", originalPath: path, persistedPath: `${CONVERSATION}/sent/image.webp`,
    });
    expect(native.readFile).toHaveBeenCalledOnce();
    expect(button("发送").disabled).toBe(false);
    await act(async () => setVision(true));
    expect(host.textContent).not.toContain("仅发送本机路径");
    await click("发送");
    await act(async () => vi.waitFor(() => expect(native.startTask).toHaveBeenCalledTimes(2)));
    expect(native.startTask.mock.calls[1][1]).toBe(prompt);
    expect(native.startTask.mock.calls[1][8]).not.toHaveProperty("imagePathsOnlyThisTurn");
    expect(native.saveImages.mock.calls[1][2]).toEqual([IMAGE_DATA]);
    expect(native.deleteImage).not.toHaveBeenCalledWith(path);
  });

  it.each(["插入", "加入队列"])("改选无视觉模型后点%s，插话仍遵守输入区的仅路径提示", async (action) => {
    const path = filePath("desktop", "screen.png");
    native.requestInterjection.mockResolvedValueOnce(true);
    startRunning();
    await mount(Host);
    await chooseFiles([path]);
    await waitForReady(1);
    await act(async () => setVision(false));
    expect(host.textContent).toContain("仅发送本机路径");
    await click(action);
    if (action === "加入队列") {
      await act(async () => setVision(true));
      expect(host.textContent).toContain("图片仅发路径");
      await click("插入第 1 条");
    }
    await act(async () => vi.waitFor(() => expect(native.requestInterjection).toHaveBeenCalledOnce()));
    const [request] = native.requestInterjection.mock.calls[0];
    expect(request).toMatchObject({
      taskId: "running",
      userInput: { imageOriginalPaths: [path], imagePathsOnlyThisTurn: true },
    });
    expect(request.prompt).toContain(path);
    expect(request.imagesBase64).toHaveLength(1); // 本机保存历史快照
    expect(host.textContent).toContain("图片仅发路径");
    expect(native.startTask).not.toHaveBeenCalled();
  });

  it("排队后切到无视觉模型，路径随快照出队，不暂停也不重读原件", async () => {
    const path = filePath("desktop", "screen.png");
    startRunning();
    await mount(Host);
    await chooseFiles([path]);
    await waitForReady(1);
    await click("加入队列");
    await act(async () => {
      setVision(false);
      useTaskStore.setState({ tasks: {}, activeTaskId: null });
      await drainQueue(CONVERSATION);
    });
    expect(useAgentQueueStore.getState().paused[CONVERSATION]).toBeUndefined();
    expect(native.startTask).toHaveBeenCalledOnce();
    expect(native.startTask.mock.calls[0][1]).toContain(path);
    expect(native.startTask.mock.calls[0][8].imageOriginalPaths).toEqual([path]);
    expect(native.readFile).toHaveBeenCalledOnce();
    expect(native.saveImages).toHaveBeenCalledOnce();
  });

  it("撤回页首消息期间点击发送，保留新的文字和附件，翻页后恢复原问题", async () => {
    const page = deferred<unknown>();
    native.loadEarlierMessages.mockReturnValueOnce(page.promise);
    useConversationStore.setState({
      messages: {
        [CONVERSATION]: [
          { id: "anchor", dbId: "anchor", role: "user", content: "原问题", timestamp: TIME },
        ],
      },
      hasEarlierMessages: { [CONVERSATION]: true },
      historyCoverage: { [CONVERSATION]: "complete" },
    });
    await mount(Host);
    await act(async () => host.querySelector<HTMLButtonElement>('button[title="撤回到这条消息"]')!.click());
    expect(native.loadEarlierMessages).toHaveBeenCalledOnce();
    await typeQuestion(QUESTION);
    await chooseFiles([filePath(platform, "screen.png")]);
    await waitForReady(1);
    const image = draft().attachments[0];
    await click("发送");
    const notice = draft().notice;
    await act(async () => page.resolve({
      messages: [{ id: "previous", role: "user", content: "前文", createdAt: TIME }],
      hasMore: false,
    }));
    expect(native.startTask).not.toHaveBeenCalled();
    expect(native.saveImages).not.toHaveBeenCalled();
    expect(notice).toContain("正在撤回");
    expect(native.truncate).toHaveBeenCalledOnce();
    expect(conversationIsBusy(CONVERSATION)).toBe(false);
    expect(draft().text).toBe(`原问题\n\n${QUESTION}`);
    expect(draft().attachments[0].blob).toBe(image.blob);
    expect(useConversationStore.getState().messages[CONVERSATION].map((m) => m.id)).toEqual(["previous"]);
    await click("发送");
    await act(async () => vi.waitFor(() => expect(native.startTask).toHaveBeenCalledOnce()));
    expect(native.startTask.mock.calls[0][1]).toContain(QUESTION);
    expect(native.saveImages).toHaveBeenCalledOnce();
  });

  it("撤回含文件与图片的历史消息，恢复原提问与两个可操作附件", async () => {
    const input: UserInputMetadata = {
      version: 1,
      text: QUESTION,
      textAttachments: [
        {
          id: "stored-file",
          name: "config.log",
          content: FILE_BODY,
          size: new TextEncoder().encode(FILE_BODY).length,
        },
      ],
    };
    const message: AgentMessage = {
      id: "rollback-user",
      role: "user",
      timestamp: TIME,
      content: `${QUESTION}\n\n===== 文件名: config.log =====\n${FILE_BODY}`,
      userInput: input,
      imagePaths: [SAVED_IMAGE],
    };
    useConversationStore.setState({
      messages: {
        [CONVERSATION]: [
          message,
          {
            id: "answer",
            role: "assistant",
            content: "检查结果",
            timestamp: TIME,
          },
        ],
      },
    });
    await mount(Host);
    const bubble = host.querySelector('[data-message-id="rollback-user"]')!;
    expect(bubble.textContent).toContain(QUESTION);
    expect(bubble.textContent).not.toContain("worker.limit=8");
    const rollback = bubble.querySelector<HTMLButtonElement>(
      'button[title="撤回到这条消息"]',
    )!;
    expect(rollback.disabled).toBe(false);
    await act(async () => rollback.click());
    await waitForReady(2);
    expect(native.truncate).toHaveBeenCalledWith(CONVERSATION, TIME);
    expect(native.readImage).toHaveBeenCalledWith(SAVED_IMAGE);
    expect(textarea().value).toBe(QUESTION);
    const restoredText = draft().attachments.find(
      (item) => item.kind === "text",
    )!;
    const restoredImage = draft().attachments.find(
      (item) => item.kind === "image",
    )!;
    expect(restoredText).toMatchObject({
      name: "config.log",
      content: FILE_BODY,
      status: "ready",
    });
    expect(restoredImage).toMatchObject({
      persistedPath: SAVED_IMAGE,
      dataUrl: IMAGE_DATA,
      status: "ready",
    });
    expect(button("移除 config.log").disabled).toBe(false);
    expect(button(`预览 ${restoredImage.name}`).disabled).toBe(false);
    expect(button("发送").disabled).toBe(false);
    expect(host.querySelector('[data-message-id="rollback-user"]')).toBeNull();
    await click("预览 config.log");
    expect(document.querySelector("pre")?.textContent).toBe(FILE_BODY);
    await closePreview(platform);
  });

  it("无法识别的附件元数据保持历史原文，撤回也不会猜结构而删正文", async () => {
    const original =
      "旧记录正文\n\n===== 文件名: original.txt =====\n保留全部历史文件内容";
    useConversationStore.setState({
      messages: {
        [CONVERSATION]: [
          {
            id: "legacy-user",
            role: "user",
            content: original,
            timestamp: TIME,
            userInput: {
              version: 99,
              text: "不能据此隐藏原文",
              textAttachments: [],
            } as unknown as UserInputMetadata,
          },
        ],
      },
    });
    await mount(Host);
    const bubble = host.querySelector('[data-message-id="legacy-user"]')!;
    expect(bubble.textContent).toContain(original);
    expect(bubble.querySelector('[aria-label="附件"]')).toBeNull();
    const rollback = bubble.querySelector<HTMLButtonElement>(
      'button[title="撤回到这条消息"]',
    )!;
    await act(async () => rollback.click());
    expect(textarea().value).toBe(original);
    expect(draft().attachments).toHaveLength(0);
  });
});
