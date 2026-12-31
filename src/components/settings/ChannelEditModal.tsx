import Modal from '@/components/ui/Modal';
import Button from '@/components/ui/Button';
import Select from '@/components/ui/Select';
import ChannelFields from './ChannelFields';
import { useChannelEditor, type ChannelEditActions } from './useChannelEditor';
import type { ChannelCredentialDraft } from '@/lib/channelCredentials';
import ModelListModal from './ModelListModal';
import ModelEditModal, { type ModelDraft } from './ModelEditModal';
import type { ChannelConfig, LlmRegistry, ModelEntry } from '@/lib/types';
import {
  modelLabel,
  createModel,
  duplicateModelName,
} from '@/lib/llmRegistry';

interface Props {
  open: boolean;
  onClose: () => void;
  /** 编辑的渠道；undefined = 新建。 */
  channel?: ChannelConfig;
  registry: LlmRegistry;
  /** 该渠道的密钥是否存在（掩码占位显示用）。 */
  channelHasKey: boolean;
  /** 保存渠道 + 该渠道的模型列表（本地草稿，一次性提交，避免孤儿模型）。 */
  onSave: ChannelEditActions['onSave'];
  pending?: ChannelCredentialDraft;
  persisted?: boolean;
  /** 级联删除渠道（含其模型与密钥）。 */
  onDelete: Required<ChannelEditActions>['onDelete'];
}

export default function ChannelEditModal({
  open,
  onClose,
  channel,
  registry,
  channelHasKey,
  pending,
  persisted,
  onSave,
  onDelete,
}: Props) {
  const editor = useChannelEditor({
    open, channel, registry, hasKey: channelHasKey, onSave, onDelete, onClose, pending, persisted,
  });
  const {
    draft, draftChannelId, setLocalModels, modelEditor, setModelEditor,
    canFetch, setFetchOpen, error: localError, setError: setLocalError,
    isNew, pluginMode, confirmDelete, handleDelete, handleSave, saving,
  } = editor;
  const models = draft.models;
  const notice = localError ?? editor.deleteNotice;

  const handleSaveModel = (m: ModelDraft) => {
    const dup = duplicateModelName(
      { ...registry, models },
      draftChannelId,
      m.modelName,
      modelEditor.initial?.id,
    );
    if (dup) {
      setLocalError(`该渠道下模型「${dup}」已存在`);
      return;
    }
    if (modelEditor.initial) {
      // 编辑已有模型：保持 id / channelId
      const updated: ModelEntry = {
        ...modelEditor.initial,
        modelName: m.modelName,
        displayName: m.displayName,
        vision: m.vision,
        contextWindow: m.contextWindow,
        extraBody: m.extraBody,
        reasoningEfforts: m.reasoningEfforts,
        demoteNonLeadingSystem: m.demoteNonLeadingSystem,
      };
      setLocalModels((prev) =>
        prev.map((x) => (x.id === updated.id ? updated : x)),
      );
    } else {
      const full: ModelEntry = {
        ...createModel(draftChannelId, m.modelName),
        displayName: m.displayName,
        vision: m.vision,
        contextWindow: m.contextWindow,
        extraBody: m.extraBody,
        reasoningEfforts: m.reasoningEfforts,
        demoteNonLeadingSystem: m.demoteNonLeadingSystem,
      };
      setLocalModels((prev) => [...prev, full]);
    }
    setModelEditor({ open: false });
  };

  const handleDeleteModel = (model: ModelEntry) => {
    setLocalModels((prev) => prev.filter((m) => m.id !== model.id));
  };

  return (
    <Modal
      open={open}
      onClose={() => { if (!saving) onClose(); }}
      title={isNew ? '添加渠道' : `编辑渠道：${channel?.name}`}
      size="lg"
      contentClassName="[&>div>h2]:truncate"
    >
      <fieldset disabled={saving} className="flex min-w-0 max-h-[min(80dvh,calc(100dvh-6rem))] flex-col">
        <div className="min-h-0 space-y-5 overflow-y-auto px-5 py-4">
          <ChannelFields editor={editor} Picker={Select} />

          {/* ── 模型列表 ── */}
          <div>
            <div className="flex items-center justify-between mb-2">
              <div className="text-body font-medium text-fg">
                模型列表 <span className="text-fg-tertiary">（{models.length}）</span>
              </div>
              <div className="flex gap-2">
                <Button variant="secondary" size="sm" disabled={!canFetch} onClick={() => setFetchOpen(true)}>
                  获取模型列表
                </Button>
                <Button size="sm" onClick={() => setModelEditor({ open: true })}>
                  + 添加模型
                </Button>
              </div>
            </div>

            {models.length === 0 ? (
              <p className="text-meta text-fg-tertiary py-3 text-center border border-dashed border-edge-subtle rounded-lg">
                {pluginMode ? '可从插件获取模型列表，也可以手动添加。' : '还没有模型。点击「获取模型列表」从供应商拉取，或手动添加。'}
              </p>
            ) : (
              <ul className="divide-y divide-edge-subtle overflow-hidden rounded-xl border border-edge-subtle">
                {models.map((m) => (
                  <li key={m.id} className="flex items-center gap-2 px-3 py-2 bg-surface/40">
                    <div className="min-w-0 flex-1">
                      <div className="text-body text-fg truncate">
                        {modelLabel(m)}
                        {m.vision && (
                          <span className="ml-2 text-caption px-2 py-0.5 rounded bg-indigo-600/20 text-indigo-300">
                            视觉
                          </span>
                        )}
                        {(m.reasoningEfforts?.length ?? 0) > 0 && (
                          <span className="ml-2 text-caption px-2 py-0.5 rounded bg-amber-600/20 text-amber-300">
                            思考{m.reasoningEfforts!.join('/')}
                          </span>
                        )}
                      </div>
                      {m.displayName && m.displayName !== m.modelName && (
                        <div className="text-caption text-fg-tertiary font-mono truncate">{m.modelName}</div>
                      )}
                    </div>
                    <button
                      type="button"
                      onClick={() => setModelEditor({ open: true, initial: m })}
                      className="px-2 py-1 rounded text-meta text-fg-secondary hover:bg-state-soft transition-colors flex-shrink-0"
                    >
                      编辑
                    </button>
                    <button
                      type="button"
                      onClick={() => handleDeleteModel(m)}
                      className="px-2 py-1 rounded text-meta text-fg-tertiary hover:text-red-400 hover:bg-state-soft transition-colors flex-shrink-0"
                    >
                      删除
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        </div>

        {/* 只滚动表单。窄窗口里选完插件、添加模型后仍能直接保存。 */}
        {notice && <p role="alert" className="px-5 pb-2 text-body text-red-400 wrap-anywhere">{notice}</p>}
        <div className="flex shrink-0 items-center justify-between gap-2 border-t border-edge-subtle px-5 py-3">
          {!isNew ? (
            <Button variant="danger" size="sm" onClick={handleDelete}>
              {confirmDelete ? '确认删除渠道？' : '删除渠道'}
            </Button>
          ) : (
            <span />
          )}
          <div className="flex gap-2">
            <Button variant="secondary" onClick={onClose}>取消</Button>
            <Button disabled={saving || (isNew && pluginMode && !canFetch)} onClick={handleSave}>保存渠道</Button>
          </div>
        </div>
      </fieldset>

      {/* 模型编辑弹窗 */}
      <ModelEditModal
        open={modelEditor.open}
        onClose={() => setModelEditor({ open: false })}
        initial={modelEditor.initial}
        presetModelName={modelEditor.preset}
        apiProtocol={draft.apiProtocol}
        onSave={handleSaveModel}
      />

      <ModelListModal
        editor={editor}
        onSelect={(modelId) => {
          setFetchOpen(false);
          setModelEditor({ open: true, preset: modelId });
        }}
      />
    </Modal>
  );
}
