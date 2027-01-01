// 在客体求值前捕获内建函数。这里没有原生回调，step 只产出一条待宿主审核的消息。
(() => {
  "use strict";
  delete globalThis.Atomics;
  delete globalThis.SharedArrayBuffer;
  const { parse, stringify } = JSON;
  const { freeze, hasOwn } = Object;
  const NativePromise = Promise;
  const resolved = Promise.resolve.bind(Promise);
  const then = Function.prototype.call.bind(Promise.prototype.then);
  return (run, infoJson, bindWeb, bindStorage) => {
    const info = infoJson === undefined ? null : freeze(parse(infoJson));
    let active = null;
    return function drive(op, input, workflow) {
      // 微任务已经排空。只能交出一个待处理步骤或一个已完成的结果。
      if (arguments.length === 0) {
        if (!active || active.failed) throw null;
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
        op, done: false, failed: false, resume: null, encoding: false, wire: null, output: null,
      };
      const step = (request) => {
        if (active !== turn || turn.done || turn.resume || turn.encoding) {
          turn.failed = true;
          throw null;
        }
        turn.encoding = true;
        try {
          const wire = stringify(request);
          const body = parse(wire);
          // 显式 resume 会释放整个实例，无法保存 Promise。需要它时仍可直接返回原协议的步骤。
          if (hasOwn(body, "result") || hasOwn(body, "useOriginalRequest") || hasOwn(body, "tool") ||
              (body.call && hasOwn(body.call, "resume")) || (body.emit && hasOwn(body.emit, "resume")) ||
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
      const host = freeze(workflow ? { info, step: publicStep, ...storage } : { info, ...storage });
      then(resolved(run(op, input, host)), (value) => {
        turn.done = true;
        turn.output = typeof value === "string" ? value : stringify(value);
      }, () => { turn.failed = true; });
    };
  };
})()
