// js.compat 的文件名只映射成插件自己的键。这里没有主机路径、环境变量或同步 I/O。
((codec, byteLimit, storageGranted, infoJson) => {
  "use strict";
  const { freeze } = Object;
  const { Buffer } = globalThis;
  const info = infoJson === undefined ? null : JSON.parse(infoJson);

  function error(code) {
    const err = new Error(code);
    err.code = code;
    return err;
  }

  // 在手机和电脑上统一用 POSIX 文本路径，不依赖工作目录或系统盘符。
  function stringPath(value) {
    if (typeof value !== "string") throw new TypeError("Expected string path");
    return value;
  }
  function normalize(value) {
    const input = stringPath(value);
    if (!input) return ".";
    const rooted = input.startsWith("/");
    const parts = [];
    for (const part of input.split("/")) {
      if (!part || part === ".") continue;
      if (part === "..") {
        if (parts.length && parts[parts.length - 1] !== "..") parts.pop();
        else if (!rooted) parts.push(part);
      } else {
        parts.push(part);
      }
    }
    if (!parts.length && rooted) return "/";
    return (rooted ? "/" : "") + (parts.join("/") || ".") + (input.endsWith("/") ? "/" : "");
  }
  function basename(value, suffix) {
    const input = stringPath(value);
    let end = input.length;
    while (end && input[end - 1] === "/") end--;
    const name = input.slice(input.lastIndexOf("/", end - 1) + 1, end);
    return suffix !== undefined && stringPath(suffix) && name.endsWith(suffix)
      ? name.slice(0, -suffix.length) : name;
  }
  const path = freeze({
    sep: "/", delimiter: ":",
    join: (...parts) => normalize(parts.map(stringPath).filter(Boolean).join("/")),
    normalize, basename,
    isAbsolute: (value) => stringPath(value).startsWith("/"),
    dirname(value) {
      const input = stringPath(value);
      let end = input.length;
      while (end && input[end - 1] === "/") end--;
      const slash = input.lastIndexOf("/", end - 1);
      if (slash <= 0) return input.startsWith("/") ? "/" : ".";
      return slash === 1 && input.startsWith("/") ? "//" : input.slice(0, slash);
    },
    extname(value) {
      const name = basename(value);
      const dot = name.lastIndexOf(".");
      return dot <= 0 || name === ".." ? "" : name.slice(dot);
    },
  });

  function fileKey(value) {
    const input = stringPath(value);
    const name = normalize(input);
    if (!input || /[\\:\u0000]/.test(input) || input.startsWith("/") ||
        input.endsWith("/") || input.endsWith("/.") || input.endsWith("/..") ||
        name === "." || name === ".." || name.startsWith("../")) {
      throw error("EINVAL");
    }
    return "js.fs:" + name;
  }

  function bytes(data, encoding) {
    if (typeof data === "string") return Buffer.from(data, encoding || "utf8");
    if (data instanceof ArrayBuffer) return Buffer.from(data);
    // 只在当前同步调用内读取输入，直接使用视图，避免在手机上复制整份数据。
    if (ArrayBuffer.isView(data)) return Buffer.from(data.buffer, data.byteOffset, data.byteLength);
    throw new TypeError("Expected text or bytes");
  }

  const constants = freeze({ F_OK: 0, R_OK: 4, W_OK: 2 });
  function fileSystem(send) {
    async function request(operation) {
      const reply = (await send({ storage: operation }))?.storage;
      if (reply?.key !== operation.key ||
          (reply.value !== null && typeof reply.value !== "string")) throw error("EIO");
      return reply.value;
    }
    async function existing(key) {
      const value = await request({ op: "get", key });
      if (value === null) throw error("ENOENT");
      return value;
    }
    async function remove(key, force) {
      if (!force) await existing(key);
      await request({ op: "delete", key });
    }
    function options(value, flag) {
      if (value == null || typeof value === "string") return value;
      if (typeof value !== "object" ||
          Object.keys(value).some((key) => key !== "encoding" && key !== "flag") ||
          (value.flag !== undefined && value.flag !== flag)) throw error("EINVAL");
      return value.encoding;
    }
    return freeze({
      constants,
      async readFile(name, opts) {
        const encoding = options(opts, "r");
        const value = await existing(fileKey(name));
        if (!value.startsWith("b64:")) throw error("EIO");
        const encoded = value.slice(4);
        const data = Buffer.from(encoded, "base64");
        // 同一个插件可以直接用 storage 步骤写入。拒绝被截断或带杂字符的非规范值。
        if (data.toString("base64") !== encoded) throw error("EIO");
        return encoding == null ? data : data.toString(encoding);
      },
      async writeFile(name, data, opts) {
        const key = fileKey(name);
        const value = "b64:" + bytes(data, options(opts, "w")).toString("base64");
        await request({ op: "set", key, value });
      },
      async exists(name) {
        return (await request({ op: "get", key: fileKey(name) })) !== null;
      },
      async access(name, mode = constants.F_OK) {
        if (![0, 2, 4, 6].includes(mode)) throw error("EINVAL");
        await existing(fileKey(name));
      },
      async unlink(name) {
        await remove(fileKey(name), false);
      },
      async rm(name, opts = {}) {
        if (!opts || typeof opts !== "object" ||
            Object.keys(opts).some((key) => key !== "force") ||
            (opts.force !== undefined && typeof opts.force !== "boolean")) throw error("EINVAL");
        await remove(fileKey(name), opts.force);
      },
    });
  }

  function system(key, names) {
    if (!info) throw error("EACCES");
    return names[info[key]] ?? info[key];
  }
  const os = freeze({
    platform: () => system("platform", { windows: "win32", macos: "darwin" }),
    arch: () => system("arch", { x86_64: "x64", x86: "ia32", aarch64: "arm64" }),
  });

  function transform(op) {
    return (data, options = {}) => {
      const level = options.level ?? -1;
      const limit = options.maxOutputLength ?? byteLimit;
      if (typeof options !== "object" ||
          Object.keys(options).some((key) => key !== "level" && key !== "maxOutputLength") ||
          !Number.isInteger(level) || level < -1 || level > 9 ||
          !Number.isSafeInteger(limit) || limit < 1) throw error("EINVAL");
      return bytes(codec(op, bytes(data), level, Math.min(byteLimit, limit)));
    };
  }
  const zlib = freeze({
    gzipSync: transform(0), gunzipSync: transform(1),
    deflateSync: transform(2), inflateSync: transform(3),
    deflateRawSync: transform(4), inflateRawSync: transform(5),
  });

  // 静态导入没有原生文件访问权。只允许在本次宿主步骤内转交存储协议。
  // host.fs 则捕获这一轮的 step，上一轮保存的引用不能在下一轮继续请求。
  let current = null;
  const fs = fileSystem((request) => {
    if (!current) throw error("EACCES");
    return current(request);
  });
  Object.defineProperty(globalThis, Symbol.for("marcel.compat.local"), {
    value: freeze({ fs, os, path, zlib }),
  });
  return (step) => {
    current = storageGranted && step ? step : null;
    return { fs: current && fileSystem(current), os: info && os, path, zlib };
  };
})
