import Modal from '@/components/ui/Modal';
import Button from '@/components/ui/Button';
import type { useChannelEditor } from './useChannelEditor';
import { useChannelModelList } from './useChannelModelList';

interface Props {
  editor: ReturnType<typeof useChannelEditor>;
  onSelect: (modelId: string) => void;
}

export default function ModelListModal({ editor, onSelect }: Props) {
  const { loading, error, models, filter, setFilter, filterText, filtered, retry, fetchingLabel, emptyLabel } =
    useChannelModelList(editor);

  return (
    <Modal open={editor.fetchOpen} onClose={() => editor.setFetchOpen(false)} title="获取模型列表">
      <div className="px-4 py-3 space-y-3">
        <input
          type="text"
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder="过滤模型 ID…"
          className="w-full rounded-lg field px-3 py-2 text-body font-mono text-fg"
        />

        <div className="max-h-80 overflow-y-auto rounded-lg border border-edge bg-surface/40">
          {loading && (
            <div className="px-3 py-10 text-center text-body text-fg-tertiary">
              {fetchingLabel}
            </div>
          )}

          {!loading && error && (
            <div className="px-3 py-6 space-y-3">
              <div className="text-body text-red-400 break-words">{error}</div>
              <Button variant="secondary" size="sm" onClick={retry}>
                重试
              </Button>
            </div>
          )}

          {!loading && !error && filtered.length === 0 && (
            <div className="px-3 py-10 text-center text-body text-fg-tertiary">
              {models.length === 0 ? emptyLabel : '无匹配模型'}
            </div>
          )}

          {!loading && !error && filtered.length > 0 && (
            <div className="divide-y divide-edge-subtle">
              {filtered.map((m) => (
                <button
                  key={m.id}
                  type="button"
                  onClick={() => onSelect(m.id)}
                  className="w-full truncate px-3 py-2 text-left font-mono text-body text-fg transition-colors hover:bg-state-mid/40"
                >
                  {m.id}
                </button>
              ))}
            </div>
          )}
        </div>

        {!loading && !error && models.length > 0 && (
          <div className="text-meta text-fg-tertiary">
            共 {models.length} 个模型
            {filterText !== '' && ` · 匹配 ${filtered.length} 个`}
          </div>
        )}
      </div>
    </Modal>
  );
}
