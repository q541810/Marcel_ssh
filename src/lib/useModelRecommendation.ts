import { useCallback, useEffect, useRef } from 'react';
import type { ApiProtocol } from '@/lib/types';
import {
  applyModelRecommendation,
  recommendModel,
  type ModelFieldEdits,
  type ModelRecommendation,
  type ModelRecommendationDraft,
  type RecommendedField,
} from './modelCatalog';

export const MODEL_RECOMMENDATION_IDLE_MS = 1_200;

/** 一次匹配的结果：草稿 + 真正填出可见内容的字段。 */
export interface ModelRecommendationOutcome {
  draft: ModelRecommendationDraft;
  filled: RecommendedField[];
}

/** 新增模型的共享草稿协调器；只处理三个推荐字段，不管理保存。 */
export function useModelRecommendation({
  open,
  enabled,
  immediate = false,
  modelName,
  apiProtocol,
  current,
  onApply,
}: {
  open: boolean;
  enabled: boolean;
  immediate?: boolean;
  modelName: string;
  apiProtocol?: ApiProtocol;
  current: ModelRecommendationDraft;
  onApply: (outcome: ModelRecommendationOutcome) => void;
}) {
  const latest = useRef({ modelName, apiProtocol, current, onApply });
  latest.current = { modelName, apiProtocol, current, onApply };
  const previous = useRef<{
    modelName: string;
    apiProtocol?: ApiProtocol;
    recommendation: ModelRecommendation | null;
  } | null>(null);
  const edits = useRef<ModelFieldEdits>({});
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    if (open) {
      previous.current = null;
      edits.current = {};
    }
  }, [open]);

  const apply = useCallback((): ModelRecommendationDraft => {
    const state = latest.current;
    const last = previous.current;
    if (
      !open || !enabled ||
      (last?.modelName === state.modelName && last.apiProtocol === state.apiProtocol)
    ) {
      return state.current;
    }
    const recommendation = recommendModel(state.modelName, state.apiProtocol);
    const result = applyModelRecommendation(
      state.current,
      edits.current,
      last?.recommendation ?? null,
      recommendation,
    );
    previous.current = { modelName: state.modelName, apiProtocol: state.apiProtocol, recommendation };
    latest.current.current = result.draft;
    state.onApply(result);
    return result.draft;
  }, [open, enabled]);

  useEffect(() => {
    if (!open || !enabled || (!modelName && !previous.current?.modelName)) return;
    // 列表选择已带完整模型名，立即填；手动输入停顿后再查。
    if (immediate && !previous.current?.modelName && modelName.trim()) apply();
    else timer.current = setTimeout(apply, MODEL_RECOMMENDATION_IDLE_MS);
    return () => {
      if (timer.current) clearTimeout(timer.current);
      timer.current = null;
    };
  }, [open, enabled, immediate, modelName, apiProtocol, apply]);

  const flush = (): ModelRecommendationDraft => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
    return apply();
  };

  return {
    flush,
    markEdited: (field: keyof ModelFieldEdits) => {
      edits.current[field] = true;
    },
  };
}
