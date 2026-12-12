import { readQrFrame, type QrReadResult } from './qrReader';

const scope = self as unknown as {
  onmessage: (event: MessageEvent<ImageData>) => void;
  postMessage: (message: QrReadResult) => void;
};

scope.onmessage = async ({ data }) => {
  scope.postMessage(await readQrFrame(data));
};
