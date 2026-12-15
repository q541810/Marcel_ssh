import { useState, useEffect } from 'react';
import { useModelRecommendation } from '@/lib/useModelRecommendation';
import { RECOMMENDED_FIELD_LABELS, type RecommendedField } from '@/lib/modelCatalog';
import { ChevronRight } from 'lucide-react';
import Modal from '@/components/ui/Modal';
import Button from '@/components/ui/Button';
import Toggle from '@/components/ui/Toggle';
import type { ApiProtocol, ModelEntry } from '@/lib/types';
import {
  validateExtraBodyJson,
  extraBodyToText,
  textToExtraBody,
  contextWindowToText,
  textToContextWindow,
  effortsToText,
  textToEfforts,
} from '@/lib/llmParams';

interface Props {
  open: boolean;
  onClose: () => void;
  /** 初始值。undefined = 新建（空表单）。 */
  initial?: ModelEntry;
  /** 保存校验：返回错误文案或 null。 */
  validate?: (draft: ModelDraft) => string | null;
  onSave: (draft: ModelDraft) => void;
  /** 新建时的默认模型名（如从 /models 列表点选带入）。 */
  presetModelName?: string;
  apiProtocol?: ApiProtocol;
}

/** 模型编辑草稿（与 ModelEntry 对齐，便于复用）。 */
export interface ModelDraft {
  modelName: string;
  displayName: string;
  vision: boolean;
  contextWindow: number;
  extraBody: Record<string, unknown> | null;
  /** 可用思考强度档位（每项为 trim 后的非空字符串）。 */
  reasoningEfforts: string[];
  /** 非首位系统消息转为普通消息（严格模板后端兼容）。 */
  demoteNonLeadingSystem: boolean;
}

/** 高级参数占位示例：采样参数（temperature/top_p 等）默认不发送，
 *  要固定就写在这里——它们会合并进请求体顶层。 */
const EXTRA_BODY_PLACEHOLDER = `{
  "temperature": 0.7,
  "thinking": { "type": "enabled" },
  "top_p": 0.9
}`;

export default function ModelEditModal({
  open,
  onClose,
  initial,
  validate,
  onSave,
  presetModelName,
  apiProtocol,
}: Props) {
  const [modelName, setModelName] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [vision, setVision] = useState(false);
  // 文本态而非数字态：清空时不能立刻变回 0，否则删不掉那个 0。
  const [contextWindowText, setContextWindowText] = useState('');
  const contextWindow = textToContextWindow(contextWindowText);
  const [extraBodyText, setExtraBodyText] = useState('');
  const [extraBodyError, setExtraBodyError] = useState<string | null>(null);
  const [effortsText, setEffortsText] = useState('');
  const [demoteNonLeadingSystem, setDemoteNonLeadingSystem] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const [recommendationFilled, setRecommendationFilled] = useState<RecommendedField[]>([]);
  const [recommendationReady, setRecommendationReady] = useState(false);
  const recommendation = useModelRecommendation({
    open,
    enabled: !initial && recommendationReady,
    immediate: Boolean(presetModelName),
    modelName,
    apiProtocol,
    current: {
      vision,
      contextWindow,
      reasoningEfforts: textToEfforts(effortsText),
    },
    onApply: ({ draft, filled }) => {
      setVision(draft.vision);
      setContextWindowText(contextWindowToText(draft.contextWindow));
      setEffortsText(effortsToText(draft.reasoningEfforts));
      setRecommendationFilled(filled);
      // 思考档位在「更多」里；不展开的话用户只看得到窗口/视觉，以为没填。
      if (filled.includes('reasoningEfforts')) setMoreOpen(true);
    },
  });
  // 「更多」折叠区：高级参数默认收起；编辑已有模型且已有自定义参数时默认展开
  const [moreOpen, setMoreOpen] = useState(false);

  // 打开时按 initial 填充（新建 = 默认值）
  useEffect(() => {
    if (open) {
      setModelName(initial?.modelName ?? presetModelName ?? '');
      setDisplayName(initial?.displayName ?? '');
      setVision(initial?.vision ?? false);
      setContextWindowText(contextWindowToText(initial?.contextWindow));
      const body = extraBodyToText(initial?.extraBody);
      setExtraBodyText(body);
      const efforts = effortsToText(initial?.reasoningEfforts);
      setEffortsText(efforts);
      setDemoteNonLeadingSystem(initial?.demoteNonLeadingSystem ?? false);
      // 编辑已有模型且已设高级参数/思考档位/兼容开关时默认展开，让用户直接看到
      setMoreOpen(
        body.trim() !== '' ||
          efforts.trim() !== '' ||
          (initial?.demoteNonLeadingSystem ?? false),
      );
      setExtraBodyError(null);
      setLocalError(null);
      setRecommendationFilled([]);
      setRecommendationReady(true);
    } else {
      // 再次打开时，等本次表单初始化后再匹配模型。
      setRecommendationReady(false);
    }
  }, [open, initial, presetModelName]);

  const handleSave = () => {
    const recommended = recommendation.flush();
    const trimmed = modelName.trim();
    if (!trimmed) {
      setLocalError('模型名称（API 模型名）不能为空');
      return;
    }
    const err = validateExtraBodyJson(extraBodyText);
    if (err) {
      setExtraBodyError(err);
      setLocalError('高级参数 JSON 不合法，请修正后再保存');
      return;
    }
    const draft: ModelDraft = {
      modelName: trimmed,
      displayName: displayName.trim(),
      vision: recommended.vision,
      contextWindow: Math.max(0, Math.trunc(recommended.contextWindow)),
      extraBody: textToExtraBody(extraBodyText),
      reasoningEfforts: recommended.reasoningEfforts,
      demoteNonLeadingSystem,
    };
    const checkErr = validate?.(draft);
    if (checkErr) {
      setLocalError(checkErr);
      return;
    }
    onSave(draft);
    onClose();
  };

  const inputClass =
    'flex-1 rounded-lg field px-3 py-2 text-body font-mono text-fg';

  return (
    <Modal open={open} onClose={onClose} title={initial ? '编辑模型' : '添加模型'} size="md">
      <div className="px-4 py-4 space-y-4">
        <div>
          <label className="block text-meta text-fg-secondary mb-1">API 模型名 *</label>
          <input
            type="text"
            value={modelName}
            onChange={(e) => setModelName(e.target.value)}
            placeholder="deepseek-ai/DeepSeek-V3"
            list="model-name-suggestions"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            className={`${inputClass} w-full`}
            onBlur={recommendation.flush}
          />
          {recommendationFilled.length > 0 && !initial && (
            <p className="text-caption text-fg-tertiary mt-1">
              已自动填充：
              {recommendationFilled.map((f) => RECOMMENDED_FIELD_LABELS[f]).join('、')}
              （可在保存前修改）
            </p>
          )}
          <datalist id="model-name-suggestions">
            <option value="deepseek-ai/DeepSeek-V3" />
            <option value="deepseek-chat" />
            <option value="deepseek-reasoner" />
            <option value="gpt-4o" />
            <option value="claude-opus-4-7" />
          </datalist>
        </div>

        <div>
          <label className="block text-meta text-fg-secondary mb-1">展示名（可选）</label>
          <input
            type="text"
            value={displayName}
            onChange={(e) => setDisplayName(e.target.value)}
            placeholder="DeepSeek V3"
            className={`${inputClass} w-full`}
          />
          <p className="text-caption text-fg-tertiary mt-1">
            不填则用 API 模型名展示。
          </p>
        </div>

        <div className="flex items-center justify-between gap-4">
          <div className="min-w-0">
            <div className="text-body text-fg">视觉 / 支持图片</div>
            <div className="text-caption text-fg-tertiary">模型支持多模态图片输入时开启</div>
          </div>
          <Toggle checked={vision} onChange={(value) => {
            recommendation.markEdited('vision');
            setVision(value);
          }} label="" />
        </div>

        <div>
          <label className="block text-meta text-fg-secondary mb-1">
            模型上下文窗口 (tokens) <span className="text-fg-disabled">（留空 = 跟随全局设置）</span>
          </label>
          <input
            type="text"
            inputMode="numeric"
            autoComplete="off"
            value={contextWindowText}
            onChange={(e) => {
              recommendation.markEdited('contextWindow');
              setContextWindowText(e.target.value.replace(/\D/g, ''));
            }}
            onBlur={() => setContextWindowText(contextWindowToText(contextWindow))}
            placeholder="留空 = 仅超限后压缩"
            className={`${inputClass} w-full`}
          />
        </div>

        {/* ── 更多：高级参数（默认收起） ── */}
        <div>
          <button
            type="button"
            onClick={() => setMoreOpen((o) => !o)}
            className="flex items-center gap-2 w-full text-body font-medium text-fg hover:text-fg transition-colors"
            aria-expanded={moreOpen}
          >
            <ChevronRight size={14} strokeWidth={1.5} className={`transition-transform ${moreOpen ? 'rotate-90' : ''}`} />
            <span>更多</span>
            {(extraBodyText.trim() !== '' ||
              effortsText.trim() !== '' ||
              demoteNonLeadingSystem) && (
              <span className="text-caption text-fg-tertiary font-normal">
                已设置高级参数
              </span>
            )}
          </button>
          {moreOpen && (
            <div className="mt-3 space-y-4">
              <div>
                <label className="block text-meta text-fg-secondary mb-1">
                  思考强度档位 <span className="text-fg-disabled">（从低到高，每行一个；留空不启用）</span>
                </label>
                <textarea
                  value={effortsText}
                  onChange={(e) => {
                    recommendation.markEdited('reasoningEfforts');
                    setEffortsText(e.target.value);
                  }}
                  placeholder={'low\nmedium\nhigh'}
                  spellCheck={false}
                  rows={3}
                  className="w-full rounded-lg field px-3 py-2 text-meta font-mono text-fg resize-y"
                />
                <p className="text-caption text-fg-tertiary mt-1">
                  填写该模型支持的推理档位（如 OpenAI o 系 low/medium/high、DeepSeek low/high/max）。填了之后，
                  会话输入条模型名旁会出现强度选择器，所选档位原样作为请求体顶层{' '}
                  <code className="text-fg-secondary">reasoning_effort</code> 透传。留空则该模型不参与强度选择。
                </p>
              </div>

              <div>
                <label className="block text-meta text-fg-secondary mb-1">
                  高级：自定义请求参数（可选）
                </label>
                <textarea
                  value={extraBodyText}
                  onChange={(e) => {
                    setExtraBodyText(e.target.value);
                    setExtraBodyError(validateExtraBodyJson(e.target.value));
                  }}
                  placeholder={EXTRA_BODY_PLACEHOLDER}
                  spellCheck={false}
                  rows={5}
                  className={`w-full rounded-lg px-3 py-2 text-meta font-mono text-fg placeholder:text-fg-disabled focus:outline-none focus:border-indigo-500 resize-y ${
                    extraBodyError
                      ? 'bg-red-900/20 border border-red-500/50'
                      : 'bg-surface border border-edge'
                  }`}
                />
                {extraBodyError && <p className="text-meta text-red-400 mt-1">{extraBodyError}</p>}
                <p className="text-caption text-fg-tertiary mt-1">
                  以 JSON 对象形式追加到请求体（如 thinking、top_p）。执行前模型审批不会携带这些参数。
                </p>
              </div>

              <div className="flex items-center justify-between gap-4">
                <div className="min-w-0">
                  <div className="text-body text-fg">非首位系统消息转为普通消息</div>
                  <div className="text-caption text-fg-tertiary">
                    严格模板后端兼容：对话中后段的系统消息（如当前计划状态）会以普通消息身份发送，
                    并在开头注明「系统消息，非用户发言」；开启后每条多一行声明的开销
                  </div>
                </div>
                <Toggle
                  checked={demoteNonLeadingSystem}
                  onChange={setDemoteNonLeadingSystem}
                  label=""
                />
              </div>
            </div>
          )}
        </div>

        {localError && <p className="text-body text-red-400">{localError}</p>}

        <div className="flex justify-end gap-2 pt-1">
          <Button variant="secondary" onClick={onClose}>取消</Button>
          <Button onClick={handleSave}>保存</Button>
        </div>
      </div>
    </Modal>
  );
}
