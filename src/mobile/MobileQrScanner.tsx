import { useEffect, useRef, useState } from 'react';
import { CameraOff, Check, Keyboard, LoaderCircle, RefreshCw, ScanLine, X } from 'lucide-react';
import { useAnimatedClose } from '@/hooks/useAnimatedPresence';
import { prefersReducedMotion } from '@/lib/motion';
import { acceptScannedSyncCode, maskSyncCode } from '@/lib/qrScan';
import { cameraPoint, startQrCamera, type QrCameraControls } from './qrCamera';
import MobileFullscreenPage from './ui/MobileFullscreenPage';

interface ScannerProps {
  open: boolean;
  onClose: () => void;
  onAccept: (code: string) => void;
}

type Result =
  | { kind: 'confirming'; code: string }
  | { kind: 'error'; source: 'camera' | 'code'; message: string };

export default function MobileQrScanner({ open, onClose, onAccept }: ScannerProps) {
  const { closing, requestClose, onAnimationEnd } = useAnimatedClose(onClose);
  if (!open) return null;
  return (
    <MobileFullscreenPage
      region="mobile-qr-scanner"
      className="bg-black"
      closing={closing}
      onExitAnimationEnd={onAnimationEnd}
      onBack={requestClose}
    >
      <ScannerContent closing={closing} onClose={requestClose} onAccept={onAccept} />
    </MobileFullscreenPage>
  );
}

// 全屏页先播放展开动画，下一帧才挂载内容。相机跟着实际预览节点启动。
function ScannerContent({
  closing,
  onClose,
  onAccept,
}: Omit<ScannerProps, 'open'> & { closing: boolean }) {
  const [result, setResult] = useState<Result | null>(null);
  const video = useRef<HTMLVideoElement>(null);
  const finder = useRef<HTMLDivElement>(null);
  const focusRing = useRef<HTMLDivElement>(null);
  const [controls, setControls] = useState<(QrCameraControls & { zoomLevel?: number }) | null>(null);
  const [hint, setHint] = useState(false);
  const zoom = controls?.zoomLevel ?? 1;

  useEffect(() => {
    if (closing || result) return;
    const preview = video.current!;
    const frame = finder.current!;
    let stop: (() => void) | undefined;
    const update = () => {
      stop?.();
      setControls(null);
      setHint(false);
      if (document.visibilityState === 'hidden') return;
      stop = startQrCamera(preview, frame, {
        ready: setControls,
        failed: (message) => setResult({ kind: 'error', source: 'camera', message }),
        detected: (raw) => {
          const verdict = acceptScannedSyncCode(raw);
          if (!verdict.ok) {
            setResult({ kind: 'error', source: 'code', message: verdict.reason });
            return;
          }
          try {
            navigator.vibrate?.(30);
          } catch {
            // 不支持振动不影响确认。
          }
          setResult({ kind: 'confirming', code: verdict.code });
        },
      });
    };
    update();
    document.addEventListener('visibilitychange', update);
    return () => {
      document.removeEventListener('visibilitychange', update);
      stop?.();
    };
  }, [closing, result]);

  useEffect(() => {
    if (!controls || result) return;
    const timer = setTimeout(() => setHint(true), 4500);
    return () => clearTimeout(timer);
  }, [controls, result]);

  function focusAt(x: number, y: number) {
    const preview = video.current;
    if (!preview?.videoWidth || !preview.videoHeight || !controls?.focus || closing) return;
    const rect = preview.getBoundingClientRect();
    const ring = focusRing.current;
    if (ring) {
      ring.style.left = `${x - rect.left}px`;
      ring.style.top = `${y - rect.top}px`;
      ring.getAnimations?.().forEach((animation) => animation.cancel());
      ring.animate?.(
        [
          { scale: prefersReducedMotion() ? 1 : 1.35, opacity: 1 },
          { scale: 1, opacity: 1, offset: 0.25 },
          { scale: 1, opacity: 0 },
        ],
        { duration: 850, easing: 'ease-out' },
      );
    }
    void controls.focus(cameraPoint(preview, x, y)).catch(() => {
      setControls((current) =>
        current?.focus === controls.focus ? { ...current, focus: undefined } : current,
      );
    });
  }

  async function changeZoom(value: number) {
    if (!controls?.zoom || closing || zoom === value) return;
    try {
      const zoomLevel = await controls.zoom(value);
      setControls((current) => (current?.zoom === controls.zoom ? { ...current, zoomLevel } : current));
    } catch {
      setControls((current) =>
        current?.zoom === controls.zoom ? { ...current, zoom: undefined } : current,
      );
    }
  }

  return (
    <div className="relative min-h-0 flex-1 overflow-hidden text-white [container-type:size]">
      {!result && (
        <>
          <video
            ref={video}
            autoPlay
            playsInline
            muted
            aria-label="相机预览"
            className="absolute inset-0 h-full w-full touch-manipulation object-cover"
            onClick={(event) => focusAt(event.clientX, event.clientY)}
          />
          <div className="pointer-events-none absolute inset-0 grid place-items-center">
            <div
              ref={finder}
              className="relative aspect-square w-[min(78vw,54vh,25rem)] max-w-[max(8rem,100cqh_-_18rem)] rounded-2xl landscape:w-[min(46vw,72vh,25rem)] landscape:max-w-none"
              style={{ boxShadow: '0 0 0 100vmax rgb(0 0 0 / 0.56)' }}
            >
              {[
                '-left-0.5 -top-0.5',
                '-right-0.5 -top-0.5 rotate-90',
                '-bottom-0.5 -right-0.5 rotate-180',
                '-bottom-0.5 -left-0.5 -rotate-90',
              ].map((corner) => (
                <svg
                  key={corner}
                  aria-hidden
                  viewBox="0 0 40 40"
                  className={`absolute h-10 w-10 drop-shadow-[0_1px_3px_rgb(0_0_0/0.7)] ${corner}`}
                >
                  <path
                    d="M2 38V20Q2 2 20 2H38"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="4"
                    strokeLinecap="round"
                  />
                </svg>
              ))}
              <div
                role="status"
                className="absolute left-1/2 top-full mt-4 flex w-max max-w-[90vw] -translate-x-1/2 flex-col items-center gap-1 rounded-xl bg-black/35 px-4 py-2 text-center text-body font-medium backdrop-blur-md landscape:left-full landscape:top-1/2 landscape:ml-4 landscape:mt-0 landscape:max-w-[22vw] landscape:translate-x-0 landscape:-translate-y-1/2"
              >
                {!controls ? (
                  <span className="inline-flex items-center gap-2">
                    <LoaderCircle aria-hidden className="h-4 w-4 motion-safe:animate-spin" />
                    正在打开相机…
                  </span>
                ) : (
                  <>
                    <p className="text-balance">对准电脑上的同步二维码</p>
                    <p className="text-balance text-meta font-normal text-white/85">
                      {hint
                        ? '画面模糊时，稍微离远一点'
                        : controls.focus
                          ? '轻点二维码对焦'
                          : '保持手机平稳'}
                    </p>
                  </>
                )}
              </div>
            </div>
          </div>
          <div
            ref={focusRing}
            aria-hidden
            className="pointer-events-none absolute h-16 w-16 -translate-x-1/2 -translate-y-1/2 rounded-xl border-2 border-amber-300 opacity-0"
          />
          <div className="pointer-events-none absolute inset-x-0 bottom-0 flex items-center justify-center gap-5 bg-gradient-to-t from-black/65 to-transparent px-3 pb-[clamp(0.75rem,15cqh_-_5.25rem,2rem)] pt-8 landscape:justify-between landscape:bg-none landscape:pb-4">
            {controls?.zoom && (
              <div
                aria-label="相机倍率"
                role="group"
                className="pointer-events-auto flex gap-3 rounded-full bg-black/45 p-1 backdrop-blur-md"
              >
                {[1, 2].map((value) => (
                  <button
                    key={value}
                    type="button"
                    aria-pressed={value === zoom}
                    onClick={() => void changeZoom(value)}
                    className="hit-area pressable focus-ring h-8 w-8 rounded-full text-meta font-semibold aria-pressed:bg-white aria-pressed:text-black"
                  >
                    {value}×
                  </button>
                ))}
              </div>
            )}
            <button
              type="button"
              onClick={onClose}
              className="hit-area pressable focus-ring pointer-events-auto inline-flex items-center gap-2 rounded-full bg-white/15 px-4 py-2 text-body font-medium backdrop-blur-md active:bg-white/25 landscape:ml-auto"
            >
              <Keyboard aria-hidden className="h-4 w-4" />
              手动粘贴
            </button>
          </div>
        </>
      )}

      <div
        className="pointer-events-none absolute inset-x-0 top-0 flex items-center bg-gradient-to-b from-black/60 to-transparent px-4 pb-8 landscape:gap-3"
        style={{ paddingTop: 'max(1rem, env(safe-area-inset-top, 0px))' }}
      >
        <button
          type="button"
          onClick={onClose}
          aria-label="关闭"
          className="hit-area pressable focus-ring pointer-events-auto grid h-8 w-8 place-items-center rounded-full bg-white/15 backdrop-blur-md active:bg-white/25"
        >
          <X aria-hidden className="h-5 w-5" />
        </button>
        <h1 className="flex-1 pr-8 text-center text-title font-medium landscape:text-left">
          扫描同步码
        </h1>
      </div>

      {result && (
        <div className="absolute inset-x-0 bottom-0 top-16 flex overflow-y-auto px-5 pb-6">
          <div
            className="m-auto w-full max-w-sm rounded-2xl bg-surface-raised p-5 text-center text-fg"
            role={result.kind === 'error' ? 'alert' : 'status'}
          >
            {result.kind === 'confirming' ? (
              <>
                <div className="mx-auto grid h-12 w-12 place-items-center rounded-full bg-emerald-500/15 text-emerald-400">
                  <Check aria-hidden className="h-6 w-6" />
                </div>
                <h2 className="mt-3 text-title font-semibold">扫到了同步码</h2>
                <p
                  data-testid="scanned-code"
                  className="mt-2 break-all font-mono text-body text-fg-secondary"
                >
                  {maskSyncCode(result.code)}
                </p>
                <p className="mt-3 text-meta leading-relaxed text-fg-secondary">
                  同步码包含解锁数据的密钥。请确认二维码来自你自己的电脑。
                </p>
              </>
            ) : (
              <>
                {result.source === 'camera' ? (
                  <CameraOff aria-hidden className="mx-auto h-7 w-7 text-fg-secondary" />
                ) : (
                  <ScanLine aria-hidden className="mx-auto h-7 w-7 text-fg-secondary" />
                )}
                <h2 className="mt-3 text-title font-semibold">
                  {result.source === 'camera' ? '相机不可用' : '无法使用这张二维码'}
                </h2>
                <p className="mt-2 text-body leading-relaxed text-fg-secondary">{result.message}</p>
              </>
            )}
            <div className="mt-5 flex flex-wrap items-center gap-3">
              <button
                type="button"
                onClick={result.kind === 'error' ? onClose : () => setResult(null)}
                className="hit-area pressable focus-ring flex-1 whitespace-nowrap rounded-lg bg-fill px-3 py-2 text-body active:bg-fill-strong"
              >
                {result.kind === 'error' ? '手动粘贴' : '重新扫'}
              </button>
              <button
                type="button"
                className="hit-area pressable focus-ring inline-flex flex-auto items-center justify-center gap-2 whitespace-nowrap rounded-lg bg-indigo-600 px-3 py-2 text-body font-medium text-white active:bg-indigo-500"
                disabled={closing}
                onClick={() => {
                  if (result.kind === 'error') return setResult(null);
                  onAccept(result.code);
                  onClose();
                }}
              >
                {result.kind === 'error' ? (
                  <>
                    <RefreshCw aria-hidden className="h-4 w-4" />
                    重试
                  </>
                ) : (
                  '使用这个同步码'
                )}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
