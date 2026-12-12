import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { purgeZXingModule } from 'zxing-wasm/reader';
import readerUrl from 'zxing-wasm/reader/zxing_reader.wasm?url';
import { buildQrMatrix } from '@/components/settings/sync/qrMatrix';

/** 像长 SFTP 同步码一样密，内容全是测试数据。 */
const payload = {
  root: 'marcel-sync',
  sftpConnection: { name: 'work', host: 'example.com' },
  padding: 'mock_data0123456789_'.repeat(37),
};
const code = 'MSYNC1-' + Buffer.from(JSON.stringify(payload)).toString('base64url');

/** 二维码占拍摄宽度的 65%，带透视、轻微旋转和 3×3 的镜头模糊。 */
function tiltedFrame(): ImageData {
  const { path, size } = buildQrMatrix(code)!;
  const modules = new Uint8Array(size * size);
  for (const [, x, y, width] of path.matchAll(/M(\d+) (\d+)h(\d+)/g)) {
    const start = Number(y) * size + Number(x);
    modules.fill(1, start, start + Number(width));
  }
  const side = 720;
  const data = new Uint8ClampedArray(side * side * 4).fill(255);
  for (let y = 0; y < side; y++) {
    for (let x = 0; x < side; x++) {
      const dx = x - side / 2;
      const dy = y - side / 2;
      const scale = size / (side * 0.65 + 0.12 * dx);
      let black = 0;
      for (let j = -1; j <= 1; j++) {
        for (let i = -1; i <= 1; i++) {
          const col = Math.floor((dx + dy * 0.03 + i) * scale + size / 2);
          const row = Math.floor((dy - dx * 0.03 + j) * scale + size / 2);
          if (col >= 0 && col < size && row >= 0 && row < size) black += modules[row * size + col];
        }
      }
      const offset = (y * side + x) * 4;
      data.fill(239 - black * 24, offset, offset + 3);
    }
  }
  return { data, width: side, height: side, colorSpace: 'srgb' };
}

const blank: ImageData = {
  data: new Uint8ClampedArray(64 * 64 * 4),
  width: 64,
  height: 64,
  colorSpace: 'srgb',
};

/** 每个用例像重新打开扫码页一样，启动独立的 Worker，走真实的消息处理函数。 */
async function startReader() {
  const scope = {
    onmessage: vi.fn<(event: { data: ImageData }) => Promise<void>>(),
    postMessage: vi.fn(),
  };
  vi.stubGlobal('self', scope);
  await import('./qrReader.worker');
  return scope;
}

describe('二维码识别', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    purgeZXingModule();
    vi.resetModules();
  });

  it('使用随包的离线识别器，完整读回倾斜、轻微模糊的长同步码', async () => {
    // Node 下没有应用静态资源服务器。拦下资源请求，交回同一份真实 wasm。
    const require = createRequire(import.meta.url);
    const wasm = readFileSync(require.resolve('zxing-wasm/reader/zxing_reader.wasm'));
    const load = vi.fn(
      async () => new Response(wasm, { headers: { 'Content-Type': 'application/wasm' } }),
    );
    vi.stubGlobal('fetch', load);
    const worker = await startReader();
    await worker.onmessage({ data: blank });
    await worker.onmessage({ data: tiltedFrame() });
    expect(worker.postMessage.mock.calls).toEqual([[null], [code]]);
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith(readerUrl, expect.anything());
  });

  it('加载失败通知主线程切换备用识别器', async () => {
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('unavailable')));
    const worker = await startReader();
    await worker.onmessage({ data: blank });
    expect(worker.postMessage).toHaveBeenCalledWith(false);
  });
});
