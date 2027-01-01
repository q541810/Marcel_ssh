// 仅在 runtimeFeatures 包含 js.compat 时安装。网络始终以路由编号交给 Workflow，
// 此处不持有网络句柄、账号信息或原生回调，也不读取服务端的响应头。
((routesJson) => {
  "use strict";
  const routes = JSON.parse(routesJson) ?? [];
  const { Buffer, URLSearchParams, TextDecoder, TextEncoder } = globalThis;
  const { parse, stringify } = JSON;
  const encoder = new TextEncoder();
  let dispatch = null;
  let activeStream = null;

  function check(value) {
    if (!value) throw new TypeError("Unsupported request, body or stream state");
  }

  function headerName(raw) {
    const name = String(raw);
    check(/^[a-zA-Z0-9!#$%&'*+.^_\x60|~-]+$/.test(name));
    return name.toLowerCase();
  }

  function headerValue(raw) {
    const value = String(raw);
    check(!/[\0\r\n]/.test(value));
    return value.trim();
  }

  class Headers {
    #fields = new Map();
    constructor(init = {}) {
      for (const pair of init[Symbol.iterator] ? init : Object.entries(init)) {
        check(Array.isArray(pair) && pair.length === 2);
        this.append(pair[0], pair[1]);
      }
    }
    append(name, value) {
      const key = headerName(name);
      const prefix = this.#fields.has(key) ? this.#fields.get(key) + ", " : "";
      this.#fields.set(key, prefix + headerValue(value));
    }
    set(name, value) { this.#fields.set(headerName(name), headerValue(value)); }
    get(name) { return this.#fields.get(headerName(name)) ?? null; }
    has(name) { return this.#fields.has(headerName(name)); }
    delete(name) { this.#fields.delete(headerName(name)); }
    keys() { return this.#fields.keys(); }
    values() { return this.#fields.values(); }
    entries() { return this.#fields.entries(); }
    [Symbol.iterator]() { return this.entries(); }
    forEach(fn, self) {
      for (const [key, value] of this) fn.call(self, value, key, this);
    }
  }

  class AbortSignal {
    #aborted = false;
    #reason;
    #listeners = new Set();
    get aborted() { return this.#aborted; }
    get reason() { return this.#reason; }
    throwIfAborted() { if (this.#aborted) throw this.#reason; }
    addEventListener(type, fn) { if (type === "abort") this.#listeners.add(fn); }
    removeEventListener(type, fn) { if (type === "abort") this.#listeners.delete(fn); }
    static abort(reason) {
      const signal = new AbortSignal();
      signal.abort(reason);
      return signal;
    }
    abort(reason) {
      if (this.#aborted) return;
      this.#aborted = true;
      this.#reason = reason === undefined ? Object.assign(new Error("Aborted"), { name: "AbortError" }) : reason;
      const event = { type: "abort", target: this };
      this.onabort?.(event);
      for (const fn of this.#listeners) fn.call(this, event);
      this.#listeners.clear();
    }
  }

  class AbortController {
    #signal = new AbortSignal();
    get signal() { return this.#signal; }
    abort(reason) { this.#signal.abort(reason); }
  }

  // 单读者、按需拉取。多次 read 依次交给宿主，不预读、不缓存整个网络流。
  const disturbed = new WeakSet();
  const consumeBuffer = Symbol();
  class ReadableStream {
    #reader = null;
    #queue = [];
    #closed = false;
    #failure;
    #source;
    #controller;
    #tail;
    #wake;
    constructor(source = {}) {
      this.#source = source;
      this.#controller = {
        enqueue: (chunk) => {
          check(!this.#closed);
          this.#queue.push(chunk);
          this.#wake?.();
        },
        close: () => {
          check(!this.#closed);
          this.#closed = true;
          this.#wake?.();
        },
        error: (error) => {
          // 读取已经送出时也可以取消。丢弃后来到达的分块，不让此前结果
          // 覆盖取消状态，或再向宿主发一次 close。
          if (this.#closed) return;
          this.#closed = true;
          this.#queue.length = 0;
          this.#failure = { error };
          this.#wake?.();
        },
      };
      this.#tail = Promise.resolve(source.start?.(this.#controller)).catch(this.#controller.error);
    }
    get locked() { return this.#reader !== null; }
    // 已在内存里的正文可同步转交，和读取一次完整流一样会锁定原件。
    [consumeBuffer]() {
      check(this.#closed && !this.#failure && !this.locked && !disturbed.has(this));
      disturbed.add(this);
      this.#reader = true;
      this.#queue.length = 0;
    }
    async #read() {
      if (!this.#closed && !this.#queue.length) {
        try {
          await this.#source.pull?.(this.#controller);
          if (!this.#closed && !this.#queue.length) {
            await new Promise((resolve) => { this.#wake = resolve; });
            this.#wake = null;
          }
        } catch (error) {
          this.#controller.error(error);
        }
      }
      if (this.#failure) throw this.#failure.error;
      return this.#queue.length ? {done:false, value:this.#queue.shift()} : {done:true, value:undefined};
    }
    async #cancel(reason) {
      disturbed.add(this);
      this.#queue.length = 0;
      if (this.#failure) throw this.#failure.error;
      if (this.#closed) return;
      this.#controller.close();
      await this.#tail;
      await this.#source.cancel?.(reason);
    }
    async cancel(reason) {
      check(!this.locked);
      await this.#cancel(reason);
    }
    getReader(options = {}) {
      check(!this.locked && options.mode === undefined);
      let pending = 0;
      const reader = {
        read: async () => {
          check(this.#reader === reader);
          disturbed.add(this);
          pending++;
          const next = this.#tail.then(() => this.#read());
          this.#tail = next.catch(() => {});
          try { return await next; } finally { pending--; }
        },
        cancel: async (reason) => {
          check(this.#reader === reader);
          await this.#cancel(reason);
        },
        releaseLock: () => {
          check(!pending);
          if (this.#reader === reader) this.#reader = null;
        },
      };
      return this.#reader = reader;
    }
    async *[Symbol.asyncIterator]() {
      const reader = this.getReader();
      let done = false;
      try {
        for (;;) {
          const next = await reader.read();
          if (next.done) { done = true; return; }
          yield next.value;
        }
      } finally {
        try { if (!done) await reader.cancel(); } finally { reader.releaseLock(); }
      }
    }
  }

  function bytes(value) {
    if (value instanceof ArrayBuffer) return new Uint8Array(value.slice(0));
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength).slice();
    }
    return encoder.encode(String(value));
  }

  const copyBody = Symbol();
  class Body {
    #data;
    #body = null;
    constructor(value, transfer = false) {
      if (value instanceof ReadableStream) {
        check(!value.locked && !disturbed.has(value));
        this.#body = value;
      } else if (value != null) {
        const data = this.#data = transfer ? value : bytes(value);
        this.#body = new ReadableStream({start(controller) {
          controller.enqueue(data);
          controller.close();
        }});
      }
    }
    get body() { return this.#body; }
    get bodyUsed() { return disturbed.has(this.#body); }
    // 网络流不能复制或隐式全量缓存。
    [copyBody]() {
      check(!this.bodyUsed && !this.body?.locked && (!this.body || this.#data));
      return this.#data;
    }
    async bytes() {
      if (!this.body) return new Uint8Array();
      check(!this.bodyUsed && !this.body.locked);
      if (this.#data) {
        this.body[consumeBuffer]();
        return this.#data;
      }
      const chunks = [];
      let size = 0;
      for await (const chunk of this.body) {
        check(chunk instanceof Uint8Array);
        chunks.push(chunk);
        size += chunk.byteLength;
      }
      const output = new Uint8Array(size);
      let offset = 0;
      for (const chunk of chunks) { output.set(chunk, offset); offset += chunk.byteLength; }
      return output;
    }
    async arrayBuffer() { return (await this.bytes()).buffer; }
    async text() {
      const decoder = new TextDecoder();
      if (!this.body || this.#data) return decoder.decode(await this.bytes());
      check(!this.bodyUsed && !this.body.locked);
      // 不在手机上同时保留所有网络字节、拼接副本和最终文本。
      const chunks = [];
      for await (const chunk of this.body) {
        check(chunk instanceof Uint8Array);
        chunks.push(decoder.decode(chunk, {stream:true}));
      }
      chunks.push(decoder.decode());
      return chunks.join("");
    }
    async json() { return parse(await this.text()); }
  }

  class Request extends Body {
    constructor(input, init = {}) {
      const from = input instanceof Request ? input : null;
      const supplied = init.body;
      const transfer = supplied == null && from?.body;
      const body = transfer ? from[copyBody]() : supplied;
      check(!(body instanceof ReadableStream));
      super(body, !!transfer);
      this.url = from?.url ?? String(input);
      this.method = String(init.method ?? from?.method ?? "GET").toUpperCase();
      this.headers = new Headers(init.headers ?? from?.headers);
      this.signal = init.signal ?? from?.signal ?? new AbortSignal();
      this.credentials = init.credentials ?? from?.credentials ?? "same-origin";
      check(this.method === "POST" || (this.method === "GET" && !this.body));
      if (transfer) transfer[consumeBuffer]();
    }
    clone() {
      return new Request(this.url, {
        method:this.method, headers:this.headers, body:this[copyBody](),
        signal:this.signal, credentials:this.credentials,
      });
    }
  }

  class Response extends Body {
    constructor(body = null, init = {}) {
      super(body);
      this.status = init.status ?? 200;
      check(Number.isInteger(this.status) && this.status >= 200 && this.status <= 599);
      this.headers = new Headers(init.headers);
      this.statusText = init.statusText ?? "";
      this.url = init.url ?? "";
      this.redirected = false;
    }
    get ok() { return this.status >= 200 && this.status < 300; }
    clone() { return new Response(this[copyBody](), this); }
    static json(value, init = {}) {
      const headers = new Headers(init.headers);
      if (!headers.has("Content-Type")) headers.set("Content-Type", "application/json");
      return new Response(stringify(value), {...init, headers});
    }
  }

  function fields(params) {
    const out = Object.create(null);
    for (const [key, value] of params) {
      check(!Object.hasOwn(out, key));
      out[key] = value;
    }
    return out;
  }

  // 只匹配唯一的清单路由。route:<id> 可区分同一地址上的多条声明，
  // 也可以沿用与路由完全相同的 URL。没有按字符串前缀透传 URL 的入口。
  function target(req) {
    const url = req.url;
    check(!url.includes("#"));
    const pivot = url.indexOf("?");
    const address = pivot < 0 ? url : url.slice(0, pivot);
    let found;
    for (const route of routes) {
      if (req.method !== route.method || route.stream === "websocket") continue;
      const base = address.startsWith("route:") ? "route:" + route.id : route.endpoint;
      const wire = {route:route.id};
      if (route.pathKeys?.length) {
        const prefix = base.endsWith("/") ? base : base + "/";
        if (!address.startsWith(prefix)) continue;
        const parts = address.slice(prefix.length).split("/");
        if (parts.length !== route.pathKeys.length) continue;
        wire.path = Object.create(null);
        parts.forEach((part, i) => {
          const segment = decodeURIComponent(part);
          check(segment && segment !== "." && segment !== ".." && !/[/\\%]/.test(segment));
          wire.path[route.pathKeys[i]] = segment;
        });
      } else if (address !== base) continue;
      check(!found);
      found = {route, wire};
    }
    check(found);
    if (pivot !== -1) found.wire.query = fields(new URLSearchParams(url.slice(pivot)));
    return found;
  }

  async function prepare(req) {
    const {route, wire} = target(req);
    check(req.credentials !== "omit" || (!route.useAccount && !route.cookies));
    const contentType = route.bodyFormat === "binary" ? "application/octet-stream" :
      route.bodyFormat === "form" ? "application/x-www-form-urlencoded" : "application/json";
    for (const [key, value] of req.headers) {
      // 固定的媒体类型由宿主设置。绝不把认证、Cookie 或任意头原样转发。
      if (key === "content-type") {
        check(req.method === "POST" && value.toLowerCase().replace(/;\s*charset=utf-8$/, "") === contentType);
      } else if (key === "accept") {
        check(value === "*/*" || (route.stream ? ["text/event-stream", "application/x-ndjson", "text/plain"].includes(value) : value === "application/json"));
      } else {
        check(route.headerKeys?.some((name) => name.toLowerCase() === key));
        (wire.headers ??= Object.create(null))[key] = value;
      }
    }
    if (req.method === "POST") {
      check(req.body);
      const data = await req.bytes();
      if (route.bodyFormat === "binary") wire.binary = Buffer.from(data).toString("base64");
      else {
        const text = new TextDecoder("utf-8", {fatal:true}).decode(data);
        if (route.bodyFormat === "form") wire.form = fields(new URLSearchParams(text));
        else wire.body = parse(text);
      }
    }
    return {wire, stream:route.stream === "http"};
  }

  async function fetch(input, init) {
    // 捕获本次调用的 step，旧 reader 即使被客体保存也不能控制下一次请求。
    const step = dispatch;
    check(step);
    const req = new Request(input, init);
    req.signal.throwIfAborted();
    const {wire, stream} = await prepare(req);
    // abort() 是同步通知，不能脱离 run 另发步骤。若调用方放弃读取又发起
    // 请求，先释放这次调用中的上一条流，避免宿主把新请求当作并发开流。
    if (activeStream?.step === step && activeStream.signal.aborted) await activeStream.close();
    req.signal.throwIfAborted();
    if (!stream) {
      const {response} = await step({http:wire});
      req.signal.throwIfAborted();
      const init = {url:req.url, status:response.status};
      return [204, 205].includes(response.status) ? new Response(null, init) : Response.json(response.body, init);
    }
    const {stream:opened} = await step({stream:{op:"open", request:wire}});
    let ended = false;
    function finish() {
      ended = true;
      if (activeStream?.close === close) activeStream = null;
    }
    async function close() {
      if (ended) return;
      finish();
      await step({stream:{op:"close"}});
    }
    async function checkAbort() {
      if (req.signal.aborted) {
        await close();
        req.signal.throwIfAborted();
      }
    }
    await checkAbort();
    if ([204, 205].includes(opened.status)) {
      await close();
      return new Response(null, {url:req.url, status:opened.status});
    }
    activeStream = {close, finish, step, signal:req.signal};
    const body = new ReadableStream({
      async pull(controller) {
        await checkAbort();
        if (ended) return controller.close();
        const {stream:chunk} = await step({stream:{op:"read"}});
        if (chunk.done) finish();
        await checkAbort();
        if (ended) controller.close();
        else controller.enqueue(encoder.encode(chunk.text));
      },
      cancel: close,
    });
    return new Response(body, {url:req.url, status:opened.status});
  }

  Object.assign(globalThis, {Headers, Request, Response, ReadableStream, AbortSignal, AbortController, fetch});
  return (step) => {
    dispatch = step;
    activeStream = null;
    if (!step) return;
    // fetch 和原始 stream 步骤共享一条流。原始步骤若已关闭或读完该流，
    // 旧 reader 后续不能再读写此次调用中新开的连接。
    return (request) => {
      const previous = activeStream;
      if (previous?.step !== step) return step(request);
      if (previous.signal.aborted && request?.stream?.op === "open") {
        return previous.close().then(() => step(request));
      }
      return step(request).then((reply) => {
        if (reply.stream?.done || reply.stream?.status) previous.finish();
        return reply;
      });
    };
  };
})
