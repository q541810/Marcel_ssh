// 此闭包在新的上下文中、外部源码求值之前创建。不接收父上下文的对象或函数。
(() => {
  "use strict";
  delete globalThis.Atomics;
  delete globalThis.SharedArrayBuffer;
  const { parse, stringify } = JSON;
  const NativePromise = Promise;
  const NativeError = Error;
  const resolved = Promise.resolve.bind(Promise);
  const then = Function.prototype.call.bind(Promise.prototype.then);
  return (contextJson, namesJson) => {
    const context = parse(contextJson);
    const names = parse(namesJson);
    if (!Array.isArray(names)) throw null;
    const api = Object.create(null);
    let started = false, done = false, failed = false, encoding = false;
    let pending = null, output = null;
    for (let index = 0; index < names.length; index++) {
      api[names[index]] = (...args) => {
        if (done || failed || pending || encoding) {
          failed = true;
          throw null;
        }
        encoding = true;
        try {
          const wire = stringify(args);
          if (typeof wire !== "string") throw null;
          return new NativePromise((resolve, reject) => {
            pending = { index, wire, resolve, reject };
          });
        } finally {
          encoding = false;
        }
      };
    }
    Object.freeze(api);
    return function drive(value) {
      if (arguments.length === 0) {
        // 只交付一个待处理回调或最终结果，禁止并发、悬空回调和无来源的等待。
        if (failed || (done && pending) || (!done && !pending)) return [null, null];
        return pending ? [pending.index, pending.wire] : [null, output];
      }
      if (!started) {
        started = true;
        try {
          then(resolved(value(context, api)), (result) => {
            done = true;
            output = stringify(result);
          }, () => { failed = true; });
        } catch { failed = true; }
        return;
      }
      if (!pending || done || failed) throw null;
      const call = pending;
      pending = null;
      if (value == null) call.reject(new NativeError("Module API call failed"));
      else call.resolve(parse(value));
    };
  };
})()
