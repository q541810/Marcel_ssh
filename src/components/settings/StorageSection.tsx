import { useCallback, useEffect, useId, useRef, useState, type ComponentType, type ReactNode } from 'react';
import { ChevronRight, FolderOpen, RefreshCw } from 'lucide-react';
import Button from '@/components/ui/Button';
import Reveal from '@/components/ui/Reveal';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { APP_NAME } from '@/lib/constants';
import { getErrorMessage } from '@/lib/errors';
import { formatSize } from '@/lib/sftp-helpers';
import { onPluginArtifactRemoved } from '@/lib/pluginArtifacts';
import {
  deviceStorageUsage,
  revealLocalPath,
  sftpPreviewCleanup,
  type StorageFolder,
  type StorageUsage,
} from '@/lib/tauri';
import type { SettingsPageId } from '@/lib/settingsCatalog';
import { MobileSettingRow } from '@/mobile/settings/MobileSettingRow';
import { Card, SettingItem } from './helpers';
import PluginArtifactManager from './PluginArtifactManager';

const groups = {
  chat: ['聊天记录', 'bg-indigo-500'],
  attachments: ['图片附件', 'bg-sky-500'],
  pluginArtifacts: ['插件附件', 'bg-violet-500'],
  memory: ['长期记忆', 'bg-emerald-500'],
  linux: ['本机 Linux', 'bg-amber-500'],
  other: ['其他', 'bg-fg-tertiary/60'],
} as const;

type Category = Exclude<keyof StorageUsage, 'partial' | 'folders' | 'linuxStatus'>;
const categories = {
  conversations: ['聊天记录', 'chat'],
  images: ['图片附件', 'attachments'],
  pluginArtifacts: ['本机插件附件', 'pluginArtifacts'],
  memory: ['长期记忆', 'memory'],
  previews: ['SFTP 预览缓存', 'other'],
  sync: ['同步数据', 'other'],
  updates: ['更新安装包', 'other'],
  temporary: ['任务与临时文件', 'other'],
  settings: ['设置与连接', 'other'],
  linux: ['本机 Linux 环境', 'linux'],
} satisfies Record<Category, [string, keyof typeof groups]>;

const linuxStatusMessages: Record<NonNullable<StorageUsage['linuxStatus']>, string> = {
  cached: '本机 Linux 显示的是上次统计值。更新运行组件后可刷新实际占用。',
  partial: '本机 Linux 的部分文件无法读取，已显示可统计的大小。',
  updateRequired: '请在「本机 Linux」检查组件更新，以查看环境占用。',
  unavailable: '暂时无法读取本机 Linux 占用，请检查组件连接后刷新。',
};

const folderNames = {
  application: '应用数据文件夹',
  transfers: '临时文件夹',
  cache: '缓存文件夹',
} satisfies Record<StorageFolder['kind'], string>;

interface Props {
  History: ComponentType<{ open: boolean; onClose: () => void }>;
  onNavigate: (page: SettingsPageId) => void;
  desktop?: boolean;
  active?: boolean;
}

function StorageGroup({
  desktop,
  title,
  children,
}: {
  desktop: boolean;
  title: string;
  children: ReactNode;
}) {
  if (desktop) return <Card title={title}>{children}</Card>;
  return (
    <section>
      <h2 className="mb-2 px-1 text-meta font-medium text-fg-tertiary">{title}</h2>
      <div className="space-y-2">{children}</div>
    </section>
  );
}

function StorageRow({
  desktop,
  id,
  label,
  description,
  children,
}: {
  desktop: boolean;
  id: string;
  label: string;
  description?: string;
  children: ReactNode;
}) {
  return desktop ? (
    <SettingItem
      id={id}
      label={label}
      description={description}
      sectionId="settings-storage"
      density="compact"
    >
      {children}
    </SettingItem>
  ) : (
    <MobileSettingRow label={label} description={description} trailing={children} />
  );
}

function FolderList({ folders, desktop }: { folders: StorageFolder[]; desktop: boolean }) {
  const privacy = usePrivacyMode();
  const [error, setError] = useState('');
  async function browse(path: string) {
    setError('');
    try {
      await revealLocalPath(path);
    } catch (err) {
      setError(getErrorMessage(err));
    }
  }
  if (!folders.length) return null;
  return (
    <StorageGroup desktop={desktop} title="存储位置">
      {folders.map(({ kind, path, bytes }) => (
        <StorageRow
          desktop={desktop}
          id={'storage-folder-' + kind}
          key={path}
          label={folderNames[kind]}
          description={desktop && !privacy ? path : undefined}
        >
          <div className="flex items-center gap-3">
            <span className="text-body text-fg-secondary tabular-nums">{formatSize(bytes)}</span>
            {desktop && (
              <Button
                variant="secondary"
                aria-label={'浏览' + folderNames[kind]}
                title="在文件管理器中定位此文件夹"
                onClick={() => void browse(path)}
              >
                <FolderOpen size={14} aria-hidden />
                浏览
              </Button>
            )}
          </div>
        </StorageRow>
      ))}
      {error && (
        <p role="alert" className="px-4 py-3 text-meta text-red-400">
          {error}
        </p>
      )}
    </StorageGroup>
  );
}

function summarize(usage: StorageUsage) {
  const rows = (Object.keys(categories) as Category[])
    .filter((key) => usage[key] > 0)
    .sort((a, b) => usage[b] - usage[a]);
  const segments = (Object.keys(groups) as (keyof typeof groups)[])
    .filter((group) => group !== 'linux' || usage.linux > 0)
    .filter((group) => group !== 'pluginArtifacts' || usage.pluginArtifacts > 0)
    .map((group) => {
      const [label, color] = groups[group];
      const bytes = rows.reduce((sum, key) => (categories[key][1] === group ? sum + usage[key] : sum), 0);
      return { label, color, bytes };
    });
  return { rows, segments, total: segments.reduce((sum, item) => sum + item.bytes, 0) };
}

function UsageChart({
  usage,
  stats,
  desktop,
  onNavigate,
}: {
  usage: StorageUsage;
  stats: ReturnType<typeof summarize>;
  desktop: boolean;
  onNavigate: Props['onNavigate'];
}) {
  const [expanded, setExpanded] = useState(false);
  const detailsId = useId();
  const destinations: Partial<Record<Category, [string, SettingsPageId]>> = {
    memory: ['管理记忆', 'memory'],
    sync: ['同步设置', 'sync'],
    updates: ['查看更新', 'about'],
  };
  if (!stats.total) return null;
  const columns = stats.segments.length === 6
    ? '@xl:grid-cols-3 @3xl:grid-cols-6'
    : stats.segments.length === 5 ? '@xl:grid-cols-5' : '@xl:grid-cols-4';
  return (
    <>
      <div aria-hidden className="mt-3 flex h-2 overflow-hidden rounded-full bg-fill">
        {stats.segments.map(({ label, color, bytes }) => (
          <div key={label} className={color} style={{ width: (bytes / stats.total) * 100 + '%' }} />
        ))}
      </div>
      <dl
        className={`mt-3 grid grid-cols-2 gap-x-5 gap-y-2 text-meta ${columns}`}
      >
        {stats.segments.map(({ label, color, bytes }) => (
          <div key={label} className="flex flex-wrap items-center gap-x-2">
            <dt className="flex items-center gap-1.5 text-fg-secondary">
              <span className={'size-2 rounded-full ' + color} />
              {label}
            </dt>
            <dd className="tabular-nums text-fg">{formatSize(bytes)}</dd>
          </div>
        ))}
      </dl>
      <div className="mt-3 border-t border-edge-subtle">
        <button
          type="button"
          aria-expanded={expanded}
          aria-controls={detailsId}
          onClick={() => setExpanded((open) => !open)}
          className="focus-ring flex w-full items-center gap-1.5 pt-3 text-body text-fg-secondary hover:text-fg active:text-fg"
        >
          <ChevronRight
            size={14}
            aria-hidden
            className={`motion-safe:transition-transform duration-200 ease-(--spring-smooth) ${expanded ? 'rotate-90' : ''}`}
          />
          占用明细
        </button>
        <div id={detailsId} className={expanded ? undefined : 'pointer-events-none'}>
          <Reveal show={expanded}>
            <ul className="divide-y divide-edge-subtle pt-2">
              {stats.rows.map((key) => {
                const [name, group] = categories[key];
                const target = destinations[key];
                return (
                  <li key={key} className="flex min-h-10 items-center gap-2 py-1 text-body">
                    <span className={'size-2 shrink-0 rounded-full ' + groups[group][1]} />
                    <span className="flex-1">{name}</span>
                    {target && (
                      <Button
                        variant="ghost"
                        size={desktop ? 'sm' : 'lg'}
                        tabIndex={expanded ? undefined : -1}
                        onClick={() => onNavigate(target[1])}
                      >
                        {target[0]}
                      </Button>
                    )}
                    <span className="min-w-18 text-right tabular-nums text-fg-secondary">
                      {formatSize(usage[key])}
                    </span>
                  </li>
                );
              })}
            </ul>
          </Reveal>
        </div>
      </div>
    </>
  );
}

function previewHint(usage: StorageUsage | undefined) {
  if (usage?.previews) return `可清理 ${formatSize(usage.previews)}，不影响远程文件`;
  if (usage && !usage.partial) return '暂无可清理的预览文件';
  return '仅清理本机的图片预览';
}

export function StorageSection({ History, onNavigate, desktop = false, active = true }: Props) {
  const [usage, setUsage] = useState<StorageUsage>();
  const [busy, setBusy] = useState(true);
  const [history, setHistory] = useState(false);
  const [artifacts, setArtifacts] = useState(false);
  const [message, setMessage] = useState('');
  const [error, setError] = useState('');
  const lastScan = useRef(0);
  const cleaning = useRef<Promise<void> | null>(null);
  const refresh = useCallback(async (clean = false) => {
    const scan = ++lastScan.current;
    setBusy(true);
    setError('');
    setMessage('');
    try {
      // 清缓存期间也可能收到附件删除通知。共用清理任务，最后触发的扫描接管反馈。
      if (clean && !cleaning.current) {
        cleaning.current = sftpPreviewCleanup().finally(() => { cleaning.current = null; });
      }
      const cleanup = cleaning.current;
      if (cleanup) await cleanup;
      if (lastScan.current !== scan) return;
      const next = await deviceStorageUsage();
      if (lastScan.current !== scan) return;
      setUsage(next);
      if (cleanup)
        setMessage(
          next.previews || next.partial ? '部分文件可能仍在使用，请稍后刷新查看。' : '预览缓存已清理',
        );
    } catch (err) {
      if (lastScan.current === scan) setError(getErrorMessage(err));
    } finally {
      if (lastScan.current === scan) setBusy(false);
    }
  }, []);

  // 桌面搜索会挂载全部设置行来登记关键词。只在本分区可见时扫描本机文件。
  useEffect(() => {
    if (!active) return;
    void refresh();
    return onPluginArtifactRemoved(() => void refresh());
  }, [active, refresh]);

  const size = desktop ? 'md' : 'lg';
  const artifactSize = usage?.pluginArtifacts;
  const stats = usage && summarize(usage);
  const total = stats
    ? `${APP_NAME} 已使用 ${formatSize(stats.total)}`
    : busy
      ? '正在统计本机用量…'
      : '本机用量暂不可用';
  const refreshButton = (
    <Button size={size} variant="secondary" disabled={busy} onClick={() => void refresh()}>
      <RefreshCw size={14} aria-hidden className={busy ? 'motion-safe:animate-spin' : ''} />
      刷新
    </Button>
  );
  const chart = (
    <div className="@container" aria-busy={busy}>
      {error && (
        <p role="alert" className="mt-2 text-meta text-red-400">
          {error}
        </p>
      )}
      {usage?.partial && (
        <p className="mt-2 text-meta text-fg-secondary">部分文件无法读取，仅显示已统计的大小。</p>
      )}
      {usage?.linuxStatus && (
        <p className="mt-2 text-meta text-fg-secondary">{linuxStatusMessages[usage.linuxStatus]}</p>
      )}
      {usage && stats && (
        <UsageChart usage={usage} stats={stats} desktop={desktop} onNavigate={onNavigate} />
      )}
    </div>
  );

  return (
    <div id="settings-storage" className={desktop ? 'space-y-6 wrap-anywhere' : 'space-y-4'}>
      {desktop ? (
        <Card title="空间占用">
          <div className="px-4 py-3">
            <div className="flex items-center justify-between gap-3">
              <p aria-live="polite" className="text-body font-medium text-fg">
                {total}
              </p>
              {refreshButton}
            </div>
            {chart}
          </div>
        </Card>
      ) : (
        <MobileSettingRow label={total} trailing={refreshButton}>
          {chart}
        </MobileSettingRow>
      )}

      <StorageGroup desktop={desktop} title="数据管理">
        <StorageRow
          desktop={desktop}
          id="storage-chat-history"
          label="聊天记录管理"
          description="查看对话和图片附件，归档、恢复或永久删除对话"
        >
          <Button variant="secondary" size={size} onClick={() => setHistory(true)}>
            查看聊天历史
          </Button>
        </StorageRow>
        <StorageRow
          desktop={desktop}
          id="storage-plugin-artifacts"
          label="本机插件附件"
          description={`${artifactSize != null ? `占用 ${formatSize(artifactSize)}。` : ''}删除对话或卸载插件后，附件仍保留在本机。`}
        >
          <Button variant="secondary" size={size} aria-haspopup="dialog" onClick={() => setArtifacts(true)}>
            管理附件
          </Button>
        </StorageRow>
        <StorageRow
          desktop={desktop}
          id="storage-preview-cache"
          label="SFTP 预览缓存"
          description={message || previewHint(usage)}
        >
          <Button
            size={size}
            variant="secondary"
            aria-label="清理预览缓存"
            disabled={busy || !usage?.previews}
            onClick={() => void refresh(true)}
          >
            清理缓存
          </Button>
        </StorageRow>
      </StorageGroup>

      {usage && <FolderList folders={usage.folders} desktop={desktop} />}
      {active && (
        <PluginArtifactManager desktop={desktop} open={artifacts} onClose={() => setArtifacts(false)} />
      )}
      {active && (
        <History
          open={history}
          onClose={() => {
            setHistory(false);
            void refresh();
          }}
        />
      )}
    </div>
  );
}
