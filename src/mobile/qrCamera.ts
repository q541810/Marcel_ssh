import type { QrReadResult } from '@/lib/qrReader';
import { cameraErrorMessage, decodeQrFromImageData } from '@/lib/qrScan';

const DECODE_INTERVAL_MS = 120;
const PREVIEW_TIMEOUT_MS = 8000;
// 竖屏视频若先被内核裁成正方形，再按 object-cover 铺满，会丢掉两边的定位标记。
// 只表达偏好，旧相机仍能选用最接近的原始分辨率。
const VIDEO_CONSTRAINTS = {
  facingMode: { ideal: 'environment' },
  width: { ideal: 1920 },
  height: { ideal: 1080 },
  resizeMode: { ideal: 'none' },
};

type Point = { x: number; y: number };
type CameraCapabilities = MediaTrackCapabilities & {
  focusMode?: string[];
  exposureMode?: string[];
  zoom?: { min: number; max: number };
};

export interface QrCameraControls {
  focus?: (point: Point) => Promise<void>;
  zoom?: (value: number) => Promise<number>;
}

// video 用 object-cover 居中铺满。取景和点按都要扣掉被裁掉的两边，才能对应到原始画面。
function coverScale(video: HTMLVideoElement, width: number, height: number) {
  return Math.max(width / video.videoWidth, height / video.videoHeight);
}

export function cameraPoint(video: HTMLVideoElement, x: number, y: number): Point {
  const rect = video.getBoundingClientRect();
  const scale = coverScale(video, rect.width, rect.height);
  return {
    x: 0.5 + (x - rect.left - rect.width / 2) / (scale * video.videoWidth),
    y: 0.5 + (y - rect.top - rect.height / 2) / (scale * video.videoHeight),
  };
}

/** 只向相机申请它支持的控制项。对焦和变焦都是可选的，缺了也要能扫。 */
async function configureCamera(track: MediaStreamTrack): Promise<QrCameraControls> {
  const controls: QrCameraControls = {};
  try {
    const caps = track.getCapabilities?.() as CameraCapabilities | undefined;
    if (!caps || !track.applyConstraints) return controls;
    const supported = navigator.mediaDevices.getSupportedConstraints?.() as
      | (MediaTrackSupportedConstraints & { pointsOfInterest?: boolean })
      | undefined;
    const continuous = caps.focusMode?.includes('continuous');
    const options = {
      ...(continuous && { focusMode: 'continuous' }),
      ...(caps.exposureMode?.includes('continuous') && { exposureMode: 'continuous' }),
    };
    if (caps.zoom && caps.zoom.min <= 1 && caps.zoom.max >= 2) {
      controls.zoom = async (value) => {
        await track.applyConstraints({ zoom: { exact: value } } as MediaTrackConstraints);
        const actual = (track.getSettings() as MediaTrackSettings & { zoom?: number }).zoom;
        if (actual == null || Math.abs(actual - value) > 0.05) throw new Error('Zoom unavailable');
        return value;
      };
    }
    if (continuous && supported?.pointsOfInterest) {
      const focus = (point: Point) =>
        track.applyConstraints({ ...options, pointsOfInterest: [point] } as MediaTrackConstraints);
      try {
        await focus({ x: 0.5, y: 0.5 });
        controls.focus = focus;
        return controls;
      } catch {
        // 内核识别点按参数，镜头却拒绝指定区域时，只开连续对焦。
      }
    }
    if (Object.keys(options).length && track.readyState !== 'ended') {
      await track.applyConstraints(options as MediaTrackConstraints);
    }
  } catch {
    // 旧内核可能不提供相机能力查询。
  }
  return controls;
}

/** 一次前台预览独占相机、画布与识别器。退出时同步停掉，晚到的授权只释放、不复用。 */
export function startQrCamera(
  video: HTMLVideoElement,
  finder: HTMLElement,
  callbacks: {
    ready: (controls: QrCameraControls) => void;
    detected: (text: string) => void;
    failed: (message: string) => void;
  },
): () => void {
  const canvas = document.createElement('canvas');
  let stopped = false;
  let stream: MediaStream | null = null;
  let reader: Worker | null = null;
  let timer: ReturnType<typeof setTimeout>;
  let previewTimeout: ReturnType<typeof setTimeout>;

  function stop() {
    if (stopped) return;
    stopped = true;
    clearTimeout(timer);
    clearTimeout(previewTimeout);
    reader?.terminate();
    reader = null;
    stream?.getTracks().forEach((track) => track.stop());
    video.srcObject = null;
    canvas.width = canvas.height = 0;
  }

  function fail(message: string) {
    if (stopped) return;
    stop();
    callbacks.failed(message);
  }

  function schedule() {
    clearTimeout(timer);
    if (!stopped) timer = setTimeout(scan, DECODE_INTERVAL_MS);
  }

  function fallback() {
    reader?.terminate();
    reader = null;
    schedule();
  }

  function receive(result: QrReadResult) {
    if (stopped) return;
    if (result === false) return fallback();
    if (!result) return schedule();
    stop();
    callbacks.detected(result);
  }

  function scan() {
    if (stopped) return;
    const { videoWidth: width, videoHeight: height, clientWidth, clientHeight } = video;
    if (!width || !height) return schedule();
    const context = canvas.getContext('2d', { willReadFrequently: true });
    if (!context) return fail('无法读取相机画面，请重试或手动粘贴同步码。');

    // 框外留一圈余量，轻微偏移时仍能读到二维码的白边。保留长同步码的细节。
    const scale = coverScale(video, clientWidth, clientHeight);
    const side =
      scale && finder.clientWidth
        ? Math.min(width, height, Math.ceil((finder.clientWidth * 1.16) / scale))
        : Math.min(width, height);
    const size = Math.min(side, 1080);
    if (canvas.width !== size || canvas.height !== size) canvas.width = canvas.height = size;
    let frame: ImageData;
    try {
      context.drawImage(video, (width - side) / 2, (height - side) / 2, side, side, 0, 0, size, size);
      frame = context.getImageData(0, 0, size, size);
    } catch {
      // 旋转屏幕、相机切换分辨率时当前帧可能还不可读。
      return schedule();
    }
    clearTimeout(previewTimeout);
    if (!reader) {
      receive(decodeQrFromImageData(frame.data, frame.width, frame.height));
      return;
    }
    // 只在上一帧返回后再采样，慢手机上不排队、不积压画面。
    try {
      timer = setTimeout(fallback, 5000);
      reader.postMessage(frame, [frame.data.buffer]);
    } catch {
      fallback();
    }
  }

  async function start() {
    const media = navigator.mediaDevices;
    if (!media?.getUserMedia) return fail('这个环境不允许使用相机。可以返回上一页手动粘贴同步码。');
    try {
      const camera = await media.getUserMedia({ video: VIDEO_CONSTRAINTS, audio: false });
      if (stopped) {
        camera.getTracks().forEach((track) => track.stop());
        return;
      }
      stream = camera;
      const track = camera.getVideoTracks()[0];
      if (!track) return fail(cameraErrorMessage({ name: 'NotFoundError' }));
      track.addEventListener('ended', () => fail('相机已中断，请重试。'), { once: true });
      // 只在授权完成后计时，不限制用户在系统权限弹窗里停留的时间。
      previewTimeout = setTimeout(
        () => fail('相机没有返回画面，请重试或手动粘贴同步码。'),
        PREVIEW_TIMEOUT_MS,
      );
      video.srcObject = camera;
      try {
        await video.play();
      } catch {
        return fail('无法启动相机预览，请重试或手动粘贴同步码。');
      }
      if (stopped) return;
      // 等待相机参数生效时，已有的视频帧仍然可以识别。
      void configureCamera(track).then((controls) => {
        if (!stopped) callbacks.ready(controls);
      });
      try {
        reader = new Worker(new URL('../lib/qrReader.worker.ts', import.meta.url), { type: 'module' });
        reader.onmessage = ({ data }: MessageEvent<QrReadResult>) => receive(data);
        reader.onerror = (event) => {
          event.preventDefault();
          fallback();
        };
        reader.onmessageerror = fallback;
      } catch {
        // 老 WebView 不支持 Worker 时沿用 jsQR。
        reader = null;
      }
      schedule();
    } catch (error) {
      fail(cameraErrorMessage(error));
    }
  }

  void start();
  return stop;
}
