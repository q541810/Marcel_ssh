import { useState, useEffect, useCallback } from 'react';
import { getVersion } from '@tauri-apps/api/app';
import { checkUpdate } from '@/lib/tauri';
import type { UpdateCheckResult } from '@/lib/types';
import { getErrorMessage } from '@/lib/errors';
import { openExternalLink, SUPPORT_URL } from '@/lib/externalLinks';
import { updatePercent } from '@/lib/updateProgress';
import { compareVersions } from '@/lib/semver';
import { APP_NAME } from '@/lib/constants';
import Button from '@/components/ui/Button';
import SegmentedControl from '@/components/ui/SegmentedControl';
import Toggle from '@/components/ui/Toggle';
import EasterEggLogo from '@/components/effects/EasterEggLogo';
import ReleaseNotes from '@/components/update/ReleaseNotes';
import { Card, SettingItem } from './helpers';
import {
  availableUpdateModes,
  displayUpdateMode,
  UPDATE_MODE_HINTS,
  UPDATE_MODE_LABELS,
  updateModeDescription,
} from '@/lib/updateMode';
import { useSettingsStore } from '@/stores/settingsStore';
import { useUpdateStore } from '@/stores/updateStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { useViewStore } from '@/stores/viewStore';
import { useDebugUnlock } from '@/hooks/useDebugUnlock';
import { useSupremeEffects } from '@/hooks/useSupremeEffects';
import { prefersReducedMotion } from '@/lib/confetti';

export default function AboutSection() {
  const [appVersion, setAppVersion] = useState('');
  const [checking, setChecking] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [result, setResult] = useState<UpdateCheckResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const update = useSettingsStore((s) => s.update);
  const updateMode = useSettingsStore((s) => s.settings?.updateMode ?? 'auto');
  // 本机平台能力：决定「自动更新」这一档是否可选、以及结果区给不给「后台下载」
  // （macOS/Linux 没有可静默安装的包，展示出来只会让用户点了必然失败）
  const capabilities = useUpdateStore((s) => s.capabilities);
  const supportsSilentDownload = capabilities?.silentDownload === true;
  const isApk = capabilities?.installKind === 'apk';
  // 展示用的模式：平台不支持后台下载时，已存的 auto 按等价的 notify 显示
  const shownMode = displayUpdateMode(updateMode, supportsSilentDownload);
  const modeOptions = availableUpdateModes(supportsSilentDownload).map((m) => ({
    value: m,
    label: UPDATE_MODE_LABELS[m],
    title: UPDATE_MODE_HINTS[m],
  }));
  const downloadInBackground = useUpdateStore((s) => s.download);
  const installNowUpdate = useUpdateStore((s) => s.installNow);
  // 后端实时更新状态：决定「检查更新」结果区该给哪个动作。
  // 下载中/已就绪时不能再给「后台下载」—— 后端对这两种情况是幂等 no-op，
  // 点了会「什么都没发生」；已就绪时用户真正要做的是安装。
  const updateState = useUpdateStore((s) => s.state);
  const [installing, setInstalling] = useState(false);
  const fetchConnections = useConnectionStore((s) => s.fetchConnections);
  const setActiveView = useViewStore((s) => s.setActiveId);
  const handleVersionTap = useDebugUnlock(() => setActiveView('builtin.debug'));
  const supreme = useSupremeEffects();

  useEffect(() => {
    getVersion().then(setAppVersion).catch(() => setAppVersion('0.1.3'));
    fetchConnections();
  }, [fetchConnections]);

  const handleCheck = useCallback(async () => {
    setChecking(true);
    setError(null);
    setResult(null);
    try {
      const res = await checkUpdate();
      setResult(res);
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setChecking(false);
    }
  }, []);

  // 手动触发后台下载（无感更新路径）：成功后标题栏药丸接管进度展示
  const handleSilentDownload = useCallback(async () => {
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
      // 成功即进入安装（退出应用 / 拉起系统安装器），不需要收尾
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setInstalling(false);
    }
  }, [installNowUpdate]);

  const handleResetOnboarding = useCallback(async () => {
    try {
      await update({ hasCompletedOnboarding: false });
      window.location.reload();
    } catch (err) {
      console.error('Failed to reset onboarding:', err);
    }
  }, [update]);

  // 已就绪的包可能是**旧**版本（上次下好 1.5.0，这次检查到 1.6.0）：
  // 「立即安装」必须说清装的是哪个版本，发现更新的版本时优先给「下载」——
  // 否则用户会以为装的是同一屏里写着的那个新版本。
  const readyVersion = updateState.status === 'ready' ? updateState.version : null;
  const readyIsLatest =
    !readyVersion || !result
      ? true
      : (compareVersions(readyVersion, result.latestVersion) ?? 1) >= 0;

  return (
    <>
      <div className="flex justify-center mb-6">
        <EasterEggLogo className="w-56 h-56 object-contain select-none" />
      </div>
      <Card id="settings-about" title="应用信息">
        <SettingItem id="about-name" label="应用名称" sectionId="settings-about">
          <span className="text-body text-fg-secondary">{APP_NAME}</span>
        </SettingItem>
        <SettingItem id="about-version" label="当前版本" sectionId="settings-about">
          <button
            type="button"
            onClick={handleVersionTap}
            className="-mx-1 rounded-md px-1 text-left text-body text-fg-secondary transition-colors hover:bg-fill-soft hover:text-fg focus-ring"
            title="版本信息"
          >
            {appVersion}
          </button>
        </SettingItem>
        <SettingItem
          id="about-update"
          label="检查更新"
          description="查看是否有新版本可用"
          sectionId="settings-about"
          keywords={['update', 'version', '升级']}
        >
          <div className="flex items-center gap-3">
            <Button variant="secondary" onClick={handleCheck} loading={checking}>
              检查更新
            </Button>
            {result && !result.hasUpdate && (
              <span className="text-body text-emerald-400">已是最新版本</span>
            )}
            {error && <span className="text-body text-red-400">{error}</span>}
          </div>
          {result && result.hasUpdate && (
            <div className="mt-3 rounded-lg border border-edge bg-surface-raised/50 p-4 space-y-3">
              <p className="text-body text-fg">
                新版本 <span className="text-indigo-400 font-medium">{result.latestVersion}</span> 可用！
              </p>
              {updateState.status === 'downloading' ? (
                /* 已在下载：后端对重复触发是幂等 no-op，所以这里不给按钮，
                   改成展示进度（后台继续下载，关掉设置页也不受影响） */
                <p className="text-body text-indigo-300">
                  正在后台下载 {updateState.version} ·{' '}
                  {updatePercent(updateState.downloaded, updateState.total)}%
                  <span className="block text-meta text-fg-tertiary">
                    下载在后台继续，关掉设置页也不受影响。
                  </span>
                </p>
              ) : updateState.status === 'ready' ? (
                readyIsLatest ||
                !supportsSilentDownload ||
                updateMode === 'off' ||
                !result.installerUrl ? (
                  <>
                    <Button
                      variant="primary"
                      loading={installing}
                      onClick={handleInstallNow}
                    >
                      立即安装 {updateState.version}
                    </Button>
                    <p className="text-meta text-fg-tertiary">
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
                      <Button
                        variant="primary"
                        loading={downloading}
                        onClick={handleSilentDownload}
                      >
                        后台下载 {result.latestVersion}
                      </Button>
                      <Button
                        variant="secondary"
                        loading={installing}
                        onClick={handleInstallNow}
                      >
                        先装 {updateState.version}
                      </Button>
                    </div>
                    <p className="text-meta text-fg-tertiary">
                      已就绪的是旧版本 {updateState.version}；
                      {result.latestVersion} 下载完成后会替换它，也可以先装旧版本。
                    </p>
                  </>
                )
              ) : supportsSilentDownload && updateMode !== 'off' && result.installerUrl ? (
                <>
                  <Button
                    variant="primary"
                    loading={downloading}
                    onClick={handleSilentDownload}
                  >
                    后台下载
                  </Button>
                  <p className="text-meta text-fg-tertiary">
                    {capabilities.installKind === 'apk'
                      ? '下载完成后在提示里点「立即安装」即可；也可以在下面把更新方式设为「自动更新」。'
                      : '下载完成后可留意标题栏进度；应用退出时会自动安装新版本。'}
                  </p>
                </>
              ) : (
                <>
                  <Button variant="primary" onClick={() => openExternalLink(result.releaseUrl)}>
                    去下载
                  </Button>
                  {updateMode === 'off' && (
                    <p className="mt-3 text-meta text-fg-tertiary">
                      当前更新方式是「关闭」，本机不下载也不缓存安装包；想在这里直接后台下载，把下面的更新方式改成「自动更新」或「仅提醒」。
                    </p>
                  )}
                </>
              )}
            </div>
          )}
        </SettingItem>
        {/* 最新一版的更新内容：紧跟在「检查更新」的结果下面、占满整行（挤进右边的控件列
            只有 280px 宽，四十来行说明会又窄又长）。没有说明时不出现，这一页与从前一致。 */}
        {result?.hasUpdate && result.notes?.trim() && (
          <div className="px-4 py-3">
            <ReleaseNotes notes={result.notes} version={result.latestVersion} />
          </div>
        )}
        <SettingItem
          id="about-update-mode"
          label="更新方式"
          description={updateModeDescription(shownMode, isApk)}
          sectionId="settings-about"
          keywords={[
            'auto',
            'update',
            '自动更新',
            '无感更新',
            '升级',
            '仅提醒',
            '关闭更新',
            '不检查更新',
          ]}
        >
          <SegmentedControl
            ariaLabel="更新方式"
            options={modeOptions}
            value={shownMode}
            onChange={(mode) => {
              setError(null);
              update({ updateMode: mode }).catch((e) => setError(getErrorMessage(e)));
            }}
          />
        </SettingItem>
        <SettingItem
          id="about-onboarding"
          label="重新引导"
          description="重新运行初次使用引导流程"
          sectionId="settings-about"
          keywords={['onboarding', 'guide', '引导', '新手', '教程']}
        >
          <Button variant="secondary" onClick={handleResetOnboarding}>
            重新运行引导
          </Button>
        </SettingItem>
      <SettingItem
          id="about-support"
          label="技术支持 / Bug 反馈"
          description="遇到问题或想反馈建议？加入官方交流群"
          sectionId="settings-about"
          keywords={['support', 'feedback', 'bug', 'QQ', '群', '帮助', '技术', '反馈', '问题']}
        >
          <Button variant="secondary" onClick={() => openExternalLink(SUPPORT_URL)}>
            加入交流群
          </Button>
        </SettingItem>
        {/* 彩蛋解锁后才出现；刚解锁时带入场动画并滚进视野（见 useSupremeEffects） */}
        {supreme.unlocked && (
          <div ref={supreme.rowRef} className={supreme.justRevealed ? 'supreme-reveal' : undefined}>
            <SettingItem
              id="about-supreme-effects"
              label="至尊无敌特效"
              description={
                prefersReducedMotion()
                  ? '输入框每输入新内容就放一发礼炮。系统开启了「减少动态效果」，目前不会播放'
                  : '输入框每输入新内容，就在光标处放一发礼炮'
              }
              sectionId="settings-about"
              keywords={['特效', '礼炮', '彩带', '彩蛋', '至尊', 'confetti', 'effects']}
            >
              <Toggle
                checked={supreme.enabled}
                onChange={supreme.setEnabled}
                label={supreme.enabled ? '已开启' : '已关闭'}
              />
            </SettingItem>
          </div>
        )}
      </Card>
    </>
  );
}
