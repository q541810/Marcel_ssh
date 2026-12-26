import type { MarkdownRequest, MarkdownResponse, MarkdownTree } from './markdownProcessor';

interface ParserWorker {
  onmessage: ((event: MessageEvent<MarkdownResponse>) => void) | null;
  onerror: ((event: ErrorEvent) => void) | null;
  onmessageerror: ((event: MessageEvent) => void) | null;
  postMessage: (request: MarkdownRequest) => void;
  terminate: () => void;
}
interface Request extends MarkdownRequest {
  owner: symbol;
  deliver: (tree: MarkdownTree | null, source: string) => void;
}

/** One in-flight parse and one latest pending snapshot per mounted message. */
export class MarkdownRenderManager {
  private cache = new Map<string, MarkdownTree>();
  private cachedCharacters = 0;
  private worker: ParserWorker | null = null;
  private failed = false;
  private sequence = 0;
  private current = new Map<symbol, Request>();
  private pending = new Map<symbol, Request>();
  private running: Request | null = null;
  private previous: { id: number; owner: symbol; text: string; tree: MarkdownTree } | null = null;
  private timeout: ReturnType<typeof setTimeout> | undefined;
  private idle: ReturnType<typeof setTimeout> | undefined;
  private cacheExpiry: ReturnType<typeof setTimeout> | undefined;

  constructor(private readonly createWorker: () => ParserWorker) {}

  request(owner: symbol, text: string, deliver: Request['deliver']): () => void {
    const cached = this.cache.get(text);
    if (cached) {
      this.current.delete(owner);
      this.pending.delete(owner);
      this.cache.delete(text);
      this.cache.set(text, cached);
      deliver(cached, text);
      this.scheduleIdleCleanup();
      return () => {};
    }
    if (this.failed) {
      deliver(null, text);
      return () => {};
    }
    clearTimeout(this.idle);
    this.idle = undefined;
    clearTimeout(this.cacheExpiry);
    const request = { owner, text, deliver, id: ++this.sequence };
    this.current.set(owner, request);
    this.pending.set(owner, request);
    this.pump();
    return () => {
      if (this.current.get(owner) !== request) return;
      this.current.delete(owner);
      this.pending.delete(owner);
      this.scheduleIdleCleanup();
    };
  }

  // 已交付的树由消息组件持有。阅读时不需要解析线程，短时间来回滚动仍可复用缓存。
  private scheduleIdleCleanup() {
    if (this.current.size) return;
    if (this.worker && this.idle === undefined) {
      this.idle = setTimeout(() => this.stopWorker(), 5000);
    }
    clearTimeout(this.cacheExpiry);
    if (this.cache.size) this.cacheExpiry = setTimeout(() => this.clearCache(), 30000);
  }

  dispose() {
    this.stopWorker();
    this.clearCache();
    this.current.clear();
    this.pending.clear();
  }

  private clearCache() {
    clearTimeout(this.cacheExpiry);
    this.cache.clear();
    this.cachedCharacters = 0;
  }

  private stopWorker() {
    clearTimeout(this.idle);
    this.idle = undefined;
    clearTimeout(this.timeout);
    if (this.worker) {
      this.worker.onmessage = this.worker.onerror = this.worker.onmessageerror = null;
      this.worker.terminate();
    }
    this.worker = null;
    this.running = null;
    this.previous = null;
  }

  private fail() {
    const requests = [...this.current.values()];
    this.failed = true;
    this.dispose();
    requests.forEach((request) => request.deliver(null, request.text));
  }

  private pump() {
    if (this.running || this.pending.size === 0 || this.failed) return;
    if (!this.worker) {
      try {
        this.worker = this.createWorker();
        this.worker.onmessage = ({ data }) => this.receive(data);
        this.worker.onerror = (event) => { event.preventDefault(); this.fail(); };
        this.worker.onmessageerror = () => this.fail();
      } catch {
        this.fail();
        return;
      }
    }
    const next = this.pending.values().next().value as Request;
    this.pending.delete(next.owner);
    this.running = next;
    this.timeout = setTimeout(() => this.fail(), 15000);
    try {
      const previousId = this.previous?.owner === next.owner ? this.previous.id : undefined;
      this.worker.postMessage({ id: next.id, text: next.text, previousId });
    } catch {
      this.fail();
    }
  }

  private receive(response: MarkdownResponse) {
    const running = this.running;
    if (!running || response.id !== running.id) return;
    clearTimeout(this.timeout);
    this.running = null;
    const previous = this.previous;
    this.previous = null;
    const latest = this.current.get(running.owner);
    if (latest === running) this.current.delete(running.owner);
    // Append-only streams can display completed prefixes while the next snapshot parses.
    // Replacements/rollback must never resurrect an obsolete response.
    if (latest && (latest.text === running.text || latest.text.startsWith(running.text))) {
      let tree = 'tree' in response ? response.tree : null;
      if ('reuse' in response && response.reuse && tree) {
        const count = response.reuse;
        tree = previous?.owner === running.owner && count <= previous.tree.children.length
          ? { ...tree, children: previous.tree.children.slice(0, count).concat(tree.children) }
          : null;
      }
      if (tree) {
        this.previous = { id: running.id, owner: running.owner, text: running.text, tree };
        // 一条长回答不断追加时，旧快照已由新树取代，不占用其他消息的滚动缓存。
        if (previous?.owner === running.owner && running.text.startsWith(previous.text)
          && this.cache.delete(previous.text)) this.cachedCharacters -= previous.text.length;
      }
      // Keep only settled snapshots; virtual scrolling should not reparse recently read text.
      // Bound both entries and source size rather than retaining an entire conversation's ASTs.
      if (tree && latest.text === running.text && running.text.length <= 150000) {
        if (this.cache.has(running.text)) this.cachedCharacters -= running.text.length;
        this.cache.delete(running.text);
        this.cache.set(running.text, tree);
        this.cachedCharacters += running.text.length;
        while (this.cache.size > 24 || this.cachedCharacters > 150000) {
          const oldest = this.cache.keys().next().value!;
          this.cache.delete(oldest);
          this.cachedCharacters -= oldest.length;
        }
      }
      latest.deliver(tree, running.text);
    }
    this.pump();
    this.scheduleIdleCleanup();
  }
}

export const markdownRenderManager = new MarkdownRenderManager(
  () => new Worker(new URL('./markdown.worker.ts', import.meta.url), { type: 'module' }),
);
