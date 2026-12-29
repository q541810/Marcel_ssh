import { useEffect, useState } from 'react';
import { ChevronRight, File, Film, Image, Music } from 'lucide-react';
import { PluginArtifactCard } from '@/components/agent/PluginArtifacts';
import Button from '@/components/ui/Button';
import Input from '@/components/ui/Input';
import Modal from '@/components/ui/Modal';
import MobileSheet from '@/mobile/ui/MobileSheet';
import { getErrorMessage } from '@/lib/errors';
import { formatSize } from '@/lib/sftp-helpers';
import { listPluginArtifacts, onPluginArtifactRemoved, type PluginArtifact } from '@/lib/pluginArtifacts';

const icons = { image: Image, video: Film, audio: Music, file: File };
const pageSize = 24;

function ArtifactList({ desktop, open }: { desktop: boolean; open: boolean }) {
  const [files, setFiles] = useState<PluginArtifact[] | null>(null);
  const [error, setError] = useState('');
  const [attempt, setAttempt] = useState(0);
  const [query, setQuery] = useState('');
  const [limit, setLimit] = useState(pageSize);
  const [selected, setSelected] = useState<string | null>(null);
  const [removed, setRemoved] = useState(false);

  useEffect(() => {
    if (!open) return;
    let active = true;
    const deleted = new Set<string>();
    const unsubscribe = onPluginArtifactRemoved((id) => {
      deleted.add(id);
      setSelected((value) => value === id ? null : value);
      setFiles((current) => current?.filter((file) => file.id !== id) ?? null);
      setRemoved(true);
    });
    setFiles(null);
    setError('');
    setSelected(null);
    setRemoved(false);
    void listPluginArtifacts().then(
      (items) => {
        // 读取列表期间也可能从另一张对话卡删文件，旧快照不能把它加回来。
        if (active) setFiles(items.filter((item) => !deleted.has(item.id)));
      },
      (err) => { if (active) setError(getErrorMessage(err) || '暂时无法读取本机附件'); },
    );
    return () => {
      active = false;
      unsubscribe();
    };
  }, [attempt, open]);

  if (error) {
    return (
      <div className="flex flex-wrap items-center gap-3">
        <p role="alert" className="text-red-400 [overflow-wrap:anywhere]">{error}</p>
        <Button variant="secondary" className="hit-area" onClick={() => setAttempt((n) => n + 1)}>
          重试
        </Button>
      </div>
    );
  }
  if (!files) return <p role="status">正在读取本机附件…</p>;
  if (!files.length) {
    return <p role="status">{removed && '已从本机删除。'}本机暂无插件附件。</p>;
  }

  const needle = query.trim().toLowerCase();
  const matches = needle ? files.filter(({ name }) => name.toLowerCase().includes(needle)) : files;
  return (
    <>
      <p role="status" className="text-meta text-fg-secondary">
        {removed && '已从本机删除。'}共 {files.length} 个附件，点击文件名预览或管理。
      </p>
      <Input
        type="search"
        aria-label="搜索本机插件附件"
        placeholder="搜索文件名"
        value={query}
        onChange={(event) => {
          setQuery(event.target.value);
          setLimit(pageSize);
          setSelected(null);
          setRemoved(false);
        }}
      />
      {matches.length === 0 && <p role="status">没有匹配的文件</p>}
      <ul className="divide-y divide-edge-subtle">
        {matches.slice(0, limit).map((file) => {
          const expanded = file.id === selected;
          const Icon = icons[file.kind] ?? File;
          return (
            <li key={file.id} className="min-w-0 py-1">
              <button
                type="button"
                aria-expanded={expanded}
                className="pressable focus-ring flex min-h-11 w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left hover:bg-fill-soft"
                onClick={() => {
                  setSelected(expanded ? null : file.id);
                  setRemoved(false);
                }}
              >
                <Icon size={17} aria-hidden className="shrink-0 text-fg-tertiary" />
                <bdi className="min-w-0 flex-1 [overflow-wrap:anywhere]">{file.name}</bdi>
                <span className="shrink-0 text-meta tabular-nums text-fg-secondary">{formatSize(file.size)}</span>
                <ChevronRight
                  size={15}
                  aria-hidden
                  className={`shrink-0 text-fg-tertiary motion-safe:transition-transform ${expanded ? 'rotate-90' : ''}`}
                />
              </button>
              {expanded && (
                <div className="pb-2 pt-1 text-meta text-fg-secondary">
                  <PluginArtifactCard id={file.id} label="附件" listedName={file.name} mobile={!desktop} />
                </div>
              )}
            </li>
          );
        })}
      </ul>
      {matches.length > limit && (
        <Button variant="secondary" className="hit-area w-full" onClick={() => setLimit(limit + pageSize)}>
          加载更多
        </Button>
      )}
    </>
  );
}

/** 与聊天历史共用交付卡。只在用户打开管理器时列文件，展开一项才读取该文件。 */
export default function PluginArtifactManager({ open, desktop, onClose }: {
  open: boolean;
  desktop: boolean;
  onClose: () => void;
}) {
  const Sheet = desktop ? Modal : MobileSheet;
  return (
    <Sheet title="本机插件附件" open={open} onClose={onClose}>
      <div className="min-w-0 space-y-3 px-4 pb-4 text-body text-fg">
        <ArtifactList desktop={desktop} open={open} />
      </div>
    </Sheet>
  );
}
