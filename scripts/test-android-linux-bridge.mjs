// 在支持 WebView 调试的模拟器上打开 Marcel SSH，等连接列表显示后运行
// node scripts/test-android-linux-bridge.mjs（多设备时用 ANDROID_SERIAL 选定模拟器）。
// 走真实的 WebView → Rust → MainActivity，即使未装 Linux 组件也应返回设备状态。
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { log } from 'node:console';
import { once } from 'node:events';

const { AbortSignal, fetch, WebSocket } = globalThis;
const adb = (...args) => execFileSync('adb', args, { encoding: 'utf8', timeout: 10000 }).trim();
const pid = adb('shell', 'pidof', 'com.marcel.ssh');
assert.match(pid, /^\d+$/, '请先打开 Marcel SSH');
const port = adb('forward', 'tcp:0', `localabstract:webview_devtools_remote_${pid}`);
let socket;
try {
  const signal = AbortSignal.timeout(30000);
  const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal });
  const page = (await response.json()).find((target) => target.type === 'page');
  assert.ok(page?.webSocketDebuggerUrl, '未找到 Marcel SSH 的 WebView');
  socket = new WebSocket(page.webSocketDebuggerUrl);
  await once(socket, 'open', { signal });
  socket.send(JSON.stringify({
    id: 1,
    method: 'Runtime.evaluate',
    params: {
      expression: `window.__TAURI__?.core ? window.__TAURI__.core.invoke('linux_control', {request: {action: 'status'}})
        .then(({state, hostMin}) => ({state, hostMin}), err => ({error: err.message ?? err}))
        : {error: '请等连接列表显示后重试'}`,
      awaitPromise: true,
      returnByValue: true,
    },
  }));
  for (;;) {
    const [event] = await once(socket, 'message', { signal });
    const reply = JSON.parse(event.data);
    if (reply.id !== 1) continue;
    assert.ifError(reply.error);
    assert.ifError(reply.result.exceptionDetails);
    const status = reply.result.result.value;
    assert.ifError(status.error);
    assert.ok(status.state && status.hostMin > 0, '未收到安卓原生组件状态');
    log(`linux_control → linuxRuntime OK (${status.state})`);
    break;
  }
} finally {
  socket?.close();
  adb('forward', '--remove', `tcp:${port}`);
}
