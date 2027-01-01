// js.compat 的值类型。QuickJS 自带 atob/btoa 和 Uint8Array 的十六进制、Base64 编解码。
// 只有上层提供的纯转换函数会离开 JS，不把原生函数或解码器状态挂到全局。
((encodeUtf8, createDecoder, parseUrl, blockSize) => {
  "use strict";
  const Bytes = Uint8Array;
  const usv = (s) => String(s).toWellFormed();
  function asBytes(value) {
    if (value instanceof ArrayBuffer) return new Bytes(value);
    if (ArrayBuffer.isView(value)) return new Bytes(value.buffer, value.byteOffset, value.byteLength);
    throw new TypeError("Expected an ArrayBuffer or view");
  }

  class TextEncoder {
    get encoding() { return "utf-8"; }
    encode(value = "") { return encodeUtf8(usv(value)); }
    encodeInto(value, destination) {
      if (!(destination instanceof Bytes)) throw new TypeError("Expected a Uint8Array");
      const text = usv(value);
      // UTF-16 中每个单元至少需要一个字节，保留多一个单元以免截断代理对。
      const bytes = this.encode(text.slice(0, destination.length + 1));
      let written = Math.min(bytes.length, destination.length);
      while (written < bytes.length && (bytes[written] & 0xc0) === 0x80) written--;
      const prefix = bytes.subarray(0, written);
      destination.set(prefix);
      const read = written === bytes.length ? text.length
        : new TextDecoder("utf-8", { ignoreBOM: true }).decode(prefix).length;
      return { read, written };
    }
  }

  class TextDecoder {
    #decode;
    #fatal;
    #ignoreBOM;
    #start = true;
    constructor(label = "utf-8", options) {
      if (!["utf-8", "utf8", "unicode-1-1-utf-8", "unicode11utf8", "unicode20utf8", "x-unicode20utf8"]
        .includes(String(label).trim().toLowerCase())) throw new RangeError("Only UTF-8 is available");
      this.#fatal = !!options?.fatal;
      this.#ignoreBOM = !!options?.ignoreBOM;
      this.#decode = createDecoder(this.#fatal);
    }
    get encoding() { return "utf-8"; }
    get fatal() { return this.#fatal; }
    get ignoreBOM() { return this.#ignoreBOM; }
    decode(input = new Bytes(), options) {
      const stream = !!options?.stream;
      const bytes = asBytes(input);
      let text = "";
      try {
        // 大输入逐块处理，空输入也必须送给宿主，让未闭合的字符在 flush 时交付。
        for (let start = 0; ; start += blockSize) {
          const end = start + blockSize;
          text += this.#decode(bytes.subarray(start, end), stream || end < bytes.length);
          if (end >= bytes.length) break;
        }
      } catch (err) {
        this.#start = true;
        throw err;
      }
      if (this.#start && text.length) {
        this.#start = false;
        if (!this.#ignoreBOM && text.charCodeAt(0) === 0xfeff) text = text.slice(1);
      }
      if (!stream) this.#start = true;
      return text;
    }
  }

  function encoding(name) {
    switch (String(name ?? "utf8").toLowerCase()) {
      case "": case "utf8": case "utf-8": return "utf8";
      case "binary": case "latin1": return "latin1";
      case "ascii": return "ascii";
      case "base64": return "base64";
      case "base64url": return "base64url";
      case "hex": return "hex";
      case "ucs2": case "ucs-2": case "utf16le": case "utf-16le": return "utf16le";
      default: throw new TypeError("Unsupported Buffer encoding");
    }
  }

  function fromText(text, name) {
    switch (encoding(name)) {
      case "utf8": return encodeUtf8(usv(text));
      case "hex": {
        const invalid = text.search(/[^0-9a-f]/i);
        const length = invalid < 0 ? text.length : invalid;
        return Bytes.fromHex(text.slice(0, length - length % 2));
      }
      case "base64": case "base64url": {
        const data = text.split("=", 1)[0].replace(/-/g, "+").replace(/_/g, "/")
          .replace(/[^A-Za-z0-9+/]/g, "");
        return Bytes.fromBase64(data.length % 4 === 1 ? data.slice(0, -1) : data);
      }
      case "utf16le": {
        const out = new Bytes(text.length * 2);
        const view = new DataView(out.buffer);
        for (let i = 0; i < text.length; i++) view.setUint16(i * 2, text.charCodeAt(i), true);
        return out;
      }
      default: {
        const out = new Bytes(text.length);
        for (let i = 0; i < text.length; i++) out[i] = text.charCodeAt(i);
        return out;
      }
    }
  }

  function allocSize(n) {
    if (!Number.isSafeInteger(n) || n < 0) throw new RangeError("Invalid Buffer length");
    return n;
  }

  function copyBytes(target, bytes, offset) {
    const source = bytes.subarray(0, target.length - offset);
    target.set(source, offset);
    return source.length;
  }

  class Buffer extends Bytes {
    static from(value, nameOrOffset, length) {
      if (typeof value === "string") return Object.setPrototypeOf(fromText(value, nameOrOffset), Buffer.prototype);
      if (value instanceof ArrayBuffer) return new Buffer(value, nameOrOffset, length);
      if (value instanceof DataView) return new Buffer(asBytes(value));
      if (value?.type === "Buffer" && Array.isArray(value.data)) return new Buffer(value.data);
      if (value && typeof value === "object") return new Buffer(value);
      throw new TypeError("Invalid Buffer input");
    }
    static alloc(length, fill = 0, name) {
      const out = new Buffer(allocSize(length));
      return fill === 0 ? out : out.fill(fill, 0, length, name);
    }
    // 即使调用方沿用 Node 的快速分配接口，也只交付本实例内全新、清零的字节。
    static allocUnsafe(length) { return new Buffer(allocSize(length)); }
    static isBuffer(value) { return value instanceof Buffer; }
    static isEncoding(name) {
      if (!name || typeof name !== "string") return false;
      try { encoding(name); return true; } catch { return false; }
    }
    static byteLength(value, name) {
      if (value instanceof ArrayBuffer || ArrayBuffer.isView(value)) return value.byteLength;
      return fromText(value, name).length;
    }
    static concat(list, length) {
      if (!Array.isArray(list) || !list.every((item) => item instanceof Bytes)) {
        throw new TypeError("Expected a list of byte arrays");
      }
      const out = new Buffer(allocSize(length ?? list.reduce((n, bytes) => n + bytes.length, 0)));
      let offset = 0;
      for (const item of list) {
        if (offset === out.length) break;
        offset += copyBytes(out, item, offset);
      }
      return out;
    }
    slice(start, end) { return this.subarray(start, end); }
    equals(other) {
      return other instanceof Bytes && this.length === other.length && this.every((b, i) => b === other[i]);
    }
    copy(target, targetStart = 0, start = 0, end = this.length) {
      if (!(target instanceof Bytes)) throw new TypeError("Expected Uint8Array");
      if (targetStart >= target.length) return 0;
      return copyBytes(target, this.subarray(start, end), targetStart);
    }
    fill(value, offset = 0, end = this.length, name) {
      if (typeof offset === "string") { name = offset; offset = 0; end = this.length; }
      if (typeof end === "string") { name = end; end = this.length; }
      if (typeof value !== "string" && !(value instanceof Bytes)) return super.fill(value, offset, end);
      const pattern = Buffer.from(value, name);
      if (!pattern.length) return super.fill(0, offset, end);
      const part = this.subarray(offset, end);
      // 先写入一个周期，再倍增已有区域，避免在手机上逐字节执行 JS。
      copyBytes(part, pattern, 0);
      for (let i = pattern.length; i < part.length; i *= 2) part.copyWithin(i, 0, i);
      return this;
    }
    write(text, offset = 0, length, name) {
      if (typeof offset === "string") { name = offset; offset = 0; }
      if (typeof length === "string") { name = length; length = undefined; }
      if (allocSize(offset) > this.length) throw new RangeError("Buffer offset out of range");
      const end = length === undefined ? this.length : offset + allocSize(length);
      const target = this.subarray(offset, end);
      const type = encoding(name);
      if (type === "utf8") return new TextEncoder().encodeInto(text, target).written;
      return copyBytes(type === "utf16le" && target.length % 2 ? target.subarray(0, -1) : target,
        fromText(text, type), 0);
    }
    toJSON() { return { type: "Buffer", data: Array.from(this) }; }
    toString(name, start = 0, end = this.length) {
      const bytes = this.subarray(Math.max(0, start), Math.max(0, end));
      const type = encoding(name);
      switch (type) {
        case "hex": return bytes.toHex();
        case "base64": return bytes.toBase64();
        case "base64url": return bytes.toBase64({ alphabet: "base64url", omitPadding: true });
        case "utf8": return new TextDecoder("utf8", { ignoreBOM: true }).decode(bytes);
        default: {
          const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
          let text = "";
          if (type === "utf16le") {
            for (let i = 0; i + 1 < bytes.length; i += 2) text += String.fromCharCode(view.getUint16(i, true));
          } else {
            const mask = type === "ascii" ? 127 : 255;
            for (const byte of bytes) text += String.fromCharCode(byte & mask);
          }
          return text;
        }
      }
    }
  }

  function decodeForm(raw) {
    const text = raw.replace(/\+/g, " ");
    try { return decodeURIComponent(text); } catch {
      // 表单中的残缺转义应原样保留，非法 UTF-8 使用与 TextDecoder 相同的替换规则。
      const bytes = encodeUtf8(text);
      let count = 0;
      for (let i = 0; i < bytes.length; i++) {
        if (bytes[i] === 37 && i + 2 < bytes.length) {
          const hex = String.fromCharCode(bytes[i + 1], bytes[i + 2]);
          if (/^[0-9a-f]{2}$/i.test(hex)) {
            bytes[count++] = parseInt(hex, 16);
            i += 2;
            continue;
          }
        }
        bytes[count++] = bytes[i];
      }
      return new TextDecoder("utf8", { ignoreBOM: true }).decode(bytes.subarray(0, count));
    }
  }
  const encodeForm = (text) => encodeURIComponent(text)
    .replace(/[!'()~]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase()).replace(/%20/g, "+");
  const serialize = (pairs) => pairs.map(([k, v]) => encodeForm(k) + "=" + encodeForm(v)).join("&");
  function parseForm(search) {
    const pairs = [];
    for (const item of search.replace(/^\?/, "").split("&")) {
      if (!item) continue;
      const i = item.indexOf("=");
      pairs.push(i < 0 ? [decodeForm(item), ""] : [decodeForm(item.slice(0, i)), decodeForm(item.slice(i + 1))]);
    }
    return pairs;
  }

  let bindQuery, resetQuery;
  class URLSearchParams {
    #pairs = [];
    #update;
    static {
      bindQuery = (params, update) => { params.#update = update; };
      resetQuery = (params, search) => { params.#pairs = parseForm(search); };
    }
    constructor(input = "") {
      if (input == null) return;
      if (typeof input !== "object") {
        this.#pairs = parseForm(usv(input));
        return;
      }
      const list = typeof input[Symbol.iterator] === "function" ? input : Object.entries(input);
      for (const pair of list) {
        const tuple = [...pair];
        if (tuple.length !== 2) throw new TypeError("Expected key/value pairs");
        this.#pairs.push([usv(tuple[0]), usv(tuple[1])]);
      }
    }
    #replace(pairs) {
      this.#update?.(serialize(pairs));
      this.#pairs = pairs;
    }
    get size() { return this.#pairs.length; }
    append(key, value) {
      const pair = [usv(key), usv(value)];
      if (this.#update) this.#replace([...this.#pairs, pair]);
      else this.#pairs.push(pair);
    }
    delete(key, value) {
      key = usv(key);
      if (value !== undefined) value = usv(value);
      this.#replace(this.#pairs.filter(([k, v]) => k !== key || (value !== undefined && v !== value)));
    }
    get(key) {
      key = usv(key);
      return this.#pairs.find(([k]) => key === k)?.[1] ?? null;
    }
    getAll(key) {
      key = usv(key);
      return this.#pairs.filter(([k]) => key === k).map(([, value]) => value);
    }
    has(key, value) {
      key = usv(key);
      if (value !== undefined) value = usv(value);
      return this.#pairs.some(([k, v]) => k === key && (value === undefined || v === value));
    }
    set(key, value) {
      key = usv(key);
      value = usv(value);
      const index = this.#pairs.findIndex(([k]) => k === key);
      const pairs = this.#pairs.filter(([k]) => k !== key);
      pairs.splice(index < 0 ? pairs.length : index, 0, [key, value]);
      this.#replace(pairs);
    }
    sort() { this.#replace([...this.#pairs].sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0)); }
    *entries() { for (let i = 0; i < this.size; i++) yield [...this.#pairs[i]]; }
    *keys() { for (const [key] of this) yield key; }
    *values() { for (const [, value] of this) yield value; }
    [Symbol.iterator]() { return this.entries(); }
    forEach(callback, receiver) { for (const [k, v] of this) callback.call(receiver, v, k, this); }
    toString() { return serialize(this.#pairs); }
  }

  class URL {
    #parts;
    #query;
    constructor(input, base) {
      this.#parts = parseUrl(usv(input), "", base === undefined ? null : usv(base));
    }
    static canParse(input, base) { return URL.parse(input, base) !== null; }
    static parse(input, base) {
      try { return new URL(input, base); } catch (err) {
        if (err instanceof TypeError) return null;
        throw err;
      }
    }
    get origin() { return this.#parts.origin; }
    get href() { return this.#parts.href; }
    set href(value) {
      this.#parts = parseUrl(usv(value), "", null);
      if (this.#query) resetQuery(this.#query, this.search);
    }
    get searchParams() {
      if (!this.#query) {
        this.#query = new URLSearchParams(this.search);
        bindQuery(this.#query, (query) => { this.#parts = parseUrl(this.href, "search", query); });
      }
      return this.#query;
    }
    static {
      for (const name of ["protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash"]) {
        Object.defineProperty(this.prototype, name, {
          configurable: true, enumerable: true,
          get() { return this.#parts[name]; },
          set(value) {
            this.#parts = parseUrl(this.href, name, usv(value));
            if (name === "search" && this.#query) resetQuery(this.#query, this.search);
          },
        });
      }
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
  }

  for (const ctor of [TextEncoder, TextDecoder, Buffer, URLSearchParams, URL]) {
    Object.defineProperty(globalThis, ctor.name, { value: ctor, writable: true, configurable: true });
  }
})
