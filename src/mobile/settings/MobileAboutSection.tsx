import { useCallback, useEffect, useState } from 'react';
import { getVersion } from '@tauri-apps/api/app';
import { DownloadCloud, ExternalLink, Loader2, MessageCircle, RotateCcw } from 'lucide-react';
import { checkUpdate } from '@/lib/tauri';
import type { UpdateCheckResult } from '@/lib/types';
import { getErrorMessage } from '@/lib/errors';
import { openExternalLink, SUPPORT_URL } from '@/lib/externalLinks';
import { updatePercent } from '@/lib/updateProgress';
import { compareVersions } from '@/lib/semver';
import { APP_NAME } from '@/lib/constants';
import { prefersReducedMotion } from '@/lib/confetti';
import {
  availableUpdateModes,
  displayUpdateMode,
  UPDATE_MODE_HINTS,
  UPDATE_MODE_LABELS,
  updateModeDescription,
} from '@/lib/updateMode';
import { MobileChoiceGroup } from '@/mobile/ui/MobileChoiceGroup';
import Toggle from '@/components/ui/Toggle';
import EasterEggLogo from '@/components/effects/EasterEggLogo';
import ReleaseNotes from '@/components/update/ReleaseNotes';
import { useSettingsStore } from '@/stores/settingsStore';
import { useUpdateStore } from '@/stores/updateStore';
import { MobileSettingRow } from './MobileSettingRow';
import { useDebugUnlock } from '@/hooks/useDebugUnlock';
import { useSupremeEffects } from '@/hooks/useSupremeEffects';

const REPO_URL = 'https://github.com/q541810/Marcel_ssh';

/** About page for mobile: version, manual update check, re-run onboarding, project link. */
export function MobileAboutSection({ onOpenDebug }: { onOpenDebug?: () => void }) {
  const handleVersionTap = useDebugUnlock(() => onOpenDebug?.());
  const supreme = useSupremeEffects();
  const [appVersion, setAppVersion] = useState('');
  const [checking, setChecking] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [result, setResult] = useState<UpdateCheckResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const update = useSettingsStore((s) => s.update);
  const updateMode = useSettingsStore((s) => s.settings?.updateMode ?? 'auto');
  // 本机能力：Android 支持「后台下载 + 一键安装」，其他平台只提示；
  // 不支持时「自动更新」这一档不给（避免出现点了必然失败的入口）
  const capabilities = useUpdateStore((s) => s.capabilities);
  const supportsSilentDownload = capabilities?.silentDownload === true;
  const isApk = capabilities?.installKind === 'apk';
  // 展示用的模式：平台不支持后台下载时，已存的 auto 按等价的 notify 显示
  const shownMode = displayUpdateMode(updateMode, supportsSilentDownload);
  const modeOptions = availableUpdateModes(supportsSilentDownload).map((m) => ({
    value: m,
    label: UPDATE_MODE_LABELS[m],
    desc: UPDATE_MODE_HINTS[m],
  }));
  const downloadInBackground = useUpdateStore((s) => s.download);
  const installNowUpdate = useUpdateStore((s) => s.installNow);
  // 后端实时状态：下载中/已就绪时换成对应的动作（后端对这两种情况是幂等 no-op，
  // 再点「后台下载」会「什么都没发生」）
  const updateState = useUpdateStore((s) => s.state);
  const [installing, setInstalling] = useState(false);

  // 已就绪的包可能是**旧**版本（上次下好 1.5.0，这次检查到 1.6.0）：「立即安装」
  // 必须说清装的是哪个版本，发现更新的版本时优先给「下载」—— 否则用户会以为装
  // 的是同一屏里写着的那个新版本（与桌面 AboutSection 同一口径）。
  const readyVersion = updateState.status === 'ready' ? updateState.version : null;
  const readyIsLatest =
    !readyVersion || !result
      ? true
      : (compareVersions(readyVersion, result.latestVersion) ?? 1) >= 0;

  useEffect(() => {
    getVersion()
      .then(setAppVersion)
      .catch(() => setAppVersion('—'));
  }, []);

  const handleCheck = useCallback(async () => {
    setChecking(true);
    setError(null);
    setResult(null);
    try {
      setResult(await checkUpdate());
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setChecking(false);
    }
  }, []);

  const handleResetOnboarding = useCallback(async () => {
    try {
      await update({ hasCompletedOnboarding: false });
      // Same as desktop: reload so the shell re-evaluates the flag cleanly.
      window.location.reload();
    } catch (err) {
      console.error('Failed to reset onboarding:', err);
    }
  }, [update]);

  const handleBackgroundDownload = useCallback(async () => {
    setDownloading(true);
    setError(null);
    try {
      await downloadInBackground();
      setResult(null);
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setDownloading(false);
    }
  }, [downloadInBackground]);

  const handleInstallNow = useCallback(async () => {
    setInstalling(true);
    setError(null);
    try {
      await installNowUpdate();
      // 成功即拉起系统安装器（桌面则退出安装），不需要收尾
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setInstalling(false);
    }
  }, [installNowUpdate]);

  return (
    <div className="flex flex-col gap-2">
      {/* App identity */}
      <div className="flex flex-col items-center py-4">
        <EasterEggLogo className="h-24 w-24 select-none object-contain" />
        <div className="mt-2 text-title font-semibold text-fg">
          {APP_NAME}
        </div>
        <button
          type="button"
          onClick={handleVersionTap}
          aria-label="当前版本"
          className="mt-0.5 min-h-9 rounded px-2 font-mono text-meta text-fg-tertiary active:bg-state-soft focus-visible:outline-2 focus-visible:outline-indigo-400"
        >
          {appVersion ? `v${appVersion}` : ''}
        </button>
      </div>

      {/* Update check */}
      <MobileSettingRow label="检查更新" description="查看是否有新版本可用">
        <button
          type="button"
          onClick={() => void handleCheck()}
          disabled={checking}
          className="mt-2 flex w-full items-center justify-center gap-2 rounded-lg bg-fill px-3 py-2.5 text-body text-fg active:bg-state-mid disabled:opacity-50"
        >
          {checking && <Loader2 className="h-4 w-4 animate-spin" />}
          {checking ? '检查中…' : '检查更新'}
        </button>
        {result && !result.hasUpdate && (
          <p className="mt-2 text-center text-body text-emerald-400">
            已是最新版本
          </p>
        )}
        {error && (
          <p className="mt-2 break-words text-center text-body text-red-400">
            {error}
          </p>
        )}
        {result?.hasUpdate && (
          <div className="mt-2 space-y-2 rounded-xl border border-indigo-800/60 bg-indigo-950/30 p-3">
            <p className="text-body text-fg">
              新版本{' '}
              <span className="font-medium text-indigo-300">
                {result.latestVersion}
              </span>{' '}
              可用
            </p>
            {updateState.status === 'downloading' ? (
              /* 已在下载：后端对重复触发是幂等 no-op，这里不给按钮，改为展示进度 */
              <p className="rounded-lg bg-indigo-500/10 px-3 py-2.5 text-center text-body text-indigo-300">
                正在后台下载 {updateState.version} ·{' '}
                {updatePercent(updateState.downloaded, updateState.total)}%
                <span className="mt-0.5 block text-caption text-fg-tertiary">
                  下载在后台继续，离开这一页也不受影响。
                </span>
              </p>
            ) : updateState.status === 'ready' ? (
              readyIsLatest ||
              !supportsSilentDownload ||
              updateMode === 'off' ||
              !result.installerUrl ? (
                <>
                  <button
                    type="button"
                    disabled={installing}
                    onClick={() => void handleInstallNow()}
                    className="flex w-full items-center justify-center gap-2 rounded-lg bg-indigo-600 px-3 py-2.5 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-50"
                  >
                    {installing ? (
                      <Loader2 className="h-4 w-4 animate-spin motion-reduce:animate-none" />
                    ) : (
                      <DownloadCloud className="h-4 w-4" />
                    )}
                    立即安装 {updateState.version}
                  </button>
                  <p className="text-center text-caption leading-relaxed text-fg-tertiary">
                    {capabilities?.installKind === 'apk'
                      ? '安装包已下载完成，点击后在系统安装界面确认即可。'
                      : updateMode === 'off'
                        ? '安装包已下载完成。当前更新方式是「关闭」，不会自动安装 —— 点「立即安装」才会装上。'
                        : '安装包已下载完成；不点也会在你退出应用时自动安装。'}
                  </p>
                </>
              ) : (
                <>
                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      disabled={downloading}
                      onClick={() => void handleBackgroundDownload()}
                      className="flex flex-1 items-center justify-center gap-2 rounded-lg bg-indigo-600 px-3 py-2.5 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-50"
                    >
                      {downloading ? (
                        <Loader2 className="h-4 w-4 animate-spin motion-reduce:animate-none" />
                      ) : (
                        <DownloadCloud className="h-4 w-4" />
                      )}
                      后台下载 {result.latestVersion}
                    </button>
                    <button
                      type="button"
                      disabled={installing}
                      onClick={() => void handleInstallNow()}
                      className="flex items-center justify-center gap-2 rounded-lg bg-fill px-3 py-2.5 text-body text-fg active:bg-state-mid disabled:opacity-50"
                    >
                      先装 {updateState.version}
                    </button>
                  </div>
                  <p className="text-center text-caption leading-relaxed text-fg-tertiary">
                    已就绪的是旧版本 {updateState.version}；下载 {result.latestVersion}{' '}
                    完成后再安装才是最新版。
                  </p>
                </>
              )
            ) : supportsSilentDownload && updateMode !== 'off' && result.installerUrl ? (
              <>
                <button
                  type="button"
                  disabled={downloading}
                  onClick={() => void handleBackgroundDownload()}
                  className="flex w-full items-center justify-center gap-2 rounded-lg bg-indigo-600 px-3 py-2.5 text-body font-medium text-white active:bg-indigo-500 disabled:opacity-50"
                >
                  {downloading ? (
                    <Loader2 className="h-4 w-4 animate-spin motion-reduce:animate-none" />
                  ) : (
                    <DownloadCloud className="h-4 w-4" />
                  )}
                  后台下载
                </button>
                <p className="text-center text-caption leading-relaxed text-fg-tertiary">
                  下载完成后会提示你安装；也可以在下面把更新方式设为「自动更新」。
                </p>
              </>
            ) : (
              <>
                <button
                  type="button"
                  onClick={() => openExternalLink(result.releaseUrl)}
                  className="w-full rounded-lg bg-indigo-600 px-3 py-2.5 text-body font-medium text-white active:bg-indigo-500"
                >
                  去下载
                </button>
                {updateMode === 'off' && (
                  <p className="text-center text-caption leading-relaxed text-fg-tertiary">
                    当前更新方式是「关闭」，本机不下载也不缓存安装包；想在这里直接后台下载，把下面的更新方式改成「自动更新」或「仅提醒」。
                  </p>
                )}
              </>
            )}
            {/* 最新一版的更新内容放在操作按钮之后：先看得到「装 / 下载」，再往下读改了什么 */}
            {result.notes?.trim() && (
              <div className="border-t border-edge-subtle pt-3 text-left">
                <ReleaseNotes notes={result.notes} version={result.latestVersion} />
              </div>
            )}
          </div>
        )}
      </MobileSettingRow>

      {/* 更新方式三态（自动更新 / 仅提醒 / 关闭）：两端同一语义，移动端用竖排选项 */}
      <MobileSettingRow
        label="更新方式"
        description={updateModeDescription(shownMode, isApk)}
      >
        <MobileChoiceGroup
          ariaLabel="更新方式"
          options={modeOptions}
          value={shownMode}
          columns={1}
          onChange={(mode) => {
            setError(null);
            update({ updateMode: mode }).catch((e) => setError(getErrorMessage(e)));
          }}
        />
      </MobileSettingRow>

      {/* Re-run onboarding */}
      <MobileSettingRow label="重新引导" description="重新运行初次使用引导流程">
        <button
          type="button"
          onClick={() => void handleResetOnboarding()}
          className="mt-2 flex w-full items-center justify-center gap-2 rounded-lg bg-fill px-3 py-2.5 text-body text-fg active:bg-state-mid"
        >
          <RotateCcw className="h-4 w-4" />
          重新运行引导
        </button>
      </MobileSettingRow>

      {/* Support / feedback */}
      <MobileSettingRow label="技术支持 / Bug 反馈" description="遇到问题或想反馈建议？加入官方交流群">
        <button
          type="button"
          onClick={() => openExternalLink(SUPPORT_URL)}
          className="mt-2 flex w-full items-center justify-center gap-2 rounded-lg bg-fill px-3 py-2.5 text-body text-fg active:bg-state-mid"
        >
          <MessageCircle className="h-4 w-4" />加入交流群
        </button>
      </MobileSettingRow>

      {/* Project link */}
      <MobileSettingRow label="项目主页" description="GitHub 仓库与问题反馈">
        <button
          type="button"
          onClick={() => openExternalLink(REPO_URL)}
          className="mt-2 flex w-full items-center justify-center gap-2 rounded-lg bg-fill px-3 py-2.5 text-body text-fg active:bg-state-mid"
        >
          <ExternalLink className="h-4 w-4" />在 GitHub 上查看
        </button>
      </MobileSettingRow>

      {/* 彩蛋解锁后才出现（与桌面同一规则）：刚解锁时带入场动画并滚进视野 */}
      {supreme.unlocked && (
        <div ref={supreme.rowRef} className={supreme.justRevealed ? 'supreme-reveal rounded-xl' : undefined}>
          <MobileSettingRow
            label="至尊无敌特效"
            description={
              prefersReducedMotion()
                ? '输入框每输入新内容就放一发礼炮。系统开启了「减少动态效果」，目前不会播放'
                : '输入框每输入新内容，就在光标处放一发礼炮'
            }
            trailing={<Toggle checked={supreme.enabled} onChange={supreme.setEnabled} />}
          />
        </div>
      )}
    </div>
  );
}
