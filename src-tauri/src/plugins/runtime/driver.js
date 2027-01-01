// 在客体求值前捕获内建函数。这里没有原生回调，step 只产出一条待宿主审核的消息。
(() => {
  "use strict";
  delete globalThis.Atomics;
  delete globalThis.SharedArrayBuffer;
  const { parse, stringify } = JSON;
  const { create, freeze, hasOwn, keys } = Object;
  const { isArray } = Array;
  const { apply } = Reflect;
  const NativeError = Error;
  const NativePromise = Promise;
  const resolved = Promise.resolve.bind(Promise);
  const then = Function.prototype.call.bind(Promise.prototype.then);
  function encode(value) {
    const wire = stringify(value);
    if (typeof wire !== "string") throw null;
    return wire;
  }

  // 外部模块只拿到名字。索引对应的是调用时快照中的自有函数，不查原型或后续改动。
  function receive(turn, index, json) {
    const frame = turn.module;
    if (!frame || frame.wire || frame.calling || turn.done || turn.resume) throw null;
    if (index == null) {
      turn.module = frame.previous;
      if (json == null) frame.reject(new NativeError("External module failed"));
      else frame.resolve(parse(json));
      return;
    }
    const args = parse(json);
    if (!hasOwn(frame.callbacks, index) || !isArray(args)) throw null;
    frame.calling = true;
    const answer = (wire) => {
      // 回调可以等待宿主步骤或另一层模块，但不能丢下未完成的操作自行返回。
      if (turn.module !== frame || turn.resume || turn.done) {
        turn.failed = true;
        return;
      }
      frame.calling = false;
      frame.wire = [wire];
    };
    try {
      const result = apply(frame.callbacks[index], undefined, args);
      then(resolved(result), (value) => {
        turn.encoding = true;
        try { answer(encode(value)); }
        catch { answer(null); }
        finally { turn.encoding = false; }
      }, () => answer(null));
    } catch { answer(null); }
  }

  return (run, infoJson, bindWeb, bindStorage, external) => {
    const info = infoJson === undefined ? null : freeze(parse(infoJson));
    let active = null;
    return function drive(op, input, workflow) {
      // 两个参数只用于运行时内部回递，不把子模块的消息当作宿主步骤。
      if (arguments.length === 2) return receive(active, op, input);
      if (arguments.length === 0) {
        if (!active || active.failed) throw null;
        if (active.module) {
          const frame = active.module;
          if (active.done) throw null;
          if (!frame.calling) {
            if (!frame.wire || active.resume) throw null;
            const wire = frame.wire;
            frame.wire = null;
            return wire;
          }
        }
        if (active.resume && !active.done) return active.wire;
        if (!active.done || active.resume || typeof active.output !== "string") throw null;
        const output = active.output;
        bindWeb?.(null);
        bindStorage?.(null, info);
        active = null;
        return output;
      }
      if (active) {
        if (!workflow || active.op !== op || !active.resume) throw null;
        const resume = active.resume;
        active.resume = active.wire = null;
        resume(parse(input));
        return;
      }
      const turn = active = {
        op, done: false, failed: false, resume: null, encoding: false, wire: null, output: null, module: null,
      };
      const begin = () => {
        if (active !== turn || turn.done || turn.resume || turn.encoding ||
            (turn.module && !turn.module.calling)) {
          turn.failed = true;
          throw null;
        }
        turn.encoding = true;
      };
      const module = (source, context = null, api = {}) => {
        begin();
        try {
          if (typeof source !== "string" || !api || typeof api !== "object" || isArray(api)) throw null;
          const names = keys(api);
          const callbacks = create(null);
          for (let i = 0; i < names.length; i++) {
            const fn = api[names[i]];
            if (typeof fn !== "function") throw null;
            callbacks[i] = fn;
          }
          const wire = [source, encode(context), encode(names)];
          return new NativePromise((resolve, reject) => {
            turn.module = { previous: turn.module, callbacks, resolve, reject, wire, calling: false };
          });
        } finally {
          turn.encoding = false;
        }
      };
      const step = (request) => {
        begin();
        try {
          const wire = stringify(request);
          const body = parse(wire);
          // 显式 resume 会释放整个实例，无法保存 Promise。需要它时仍可直接返回原协议的步骤。
          if (hasOwn(body, "result") || hasOwn(body, "useOriginalRequest") || hasOwn(body, "tool") ||
              (body.call && hasOwn(body.call, "resume")) || (body.emit && hasOwn(body.emit, "resume")) ||
              (body.wrap && hasOwn(body.wrap, "resume")) || (body.network && hasOwn(body.network, "resume")) ||
              (body.service?.capability && hasOwn(body.service.capability, "resume"))) {
            throw null;
          }
          turn.wire = wire;
          return new NativePromise((resolve) => { turn.resume = resolve; });
        } finally {
          turn.encoding = false;
        }
      };
      // 每次 run 仅绑定当前的 step，异步恢复时沿用原绑定。离线转换和
      // 流式 eventOp 没有步骤权限，兼容接口也不能在这些入口借用旧步骤。
      const current = workflow ? step : null;
      const publicStep = bindWeb?.(current) ?? current;
      const storage = bindStorage?.(current, info);
      const modules = external ? { module } : null;
      const host = freeze(workflow ? { info, step: publicStep, ...storage, ...modules } : { info, ...storage, ...modules });
      then(resolved(run(op, input, host)), (value) => {
        turn.done = true;
        turn.output = typeof value === "string" ? value : stringify(value);
      }, () => { turn.failed = true; });
    };
  };
})()
