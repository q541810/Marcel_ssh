import { prepareZXingModule, readBarcodes } from 'zxing-wasm/reader';
import readerUrl from 'zxing-wasm/reader/zxing_reader.wasm?url';

// 扫码必须能在离线环境使用。覆盖库默认的 CDN 地址，只加载随应用打包的识别器。
prepareZXingModule({
  overrides: {
    locateFile: () => readerUrl,
    print: () => {},
    printErr: () => {},
  },
});

/** null 表示这一帧没有读到码，false 表示识别器不可用，应换用备用解码器。 */
export type QrReadResult = string | null | false;

export async function readQrFrame(frame: ImageData): Promise<QrReadResult> {
  try {
    const [result] = await readBarcodes(frame, {
      formats: ['QRCode'],
      maxNumberOfSymbols: 1,
      tryInvert: false,
      textMode: 'Plain',
    });
    return result?.text.trim() || null;
  } catch {
    // 画面和识别内容可能包含同步密钥，不记录异常详情。
    return false;
  }
}
