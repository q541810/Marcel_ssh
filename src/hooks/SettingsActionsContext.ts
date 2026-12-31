import { createContext, useContext, useCallback, useRef } from 'react';
import type { AppSettings } from '@/lib/types';
import type { ChannelEdit } from '@/lib/channelCredentials';

export type ValidatorFn = (draft: AppSettings) => string | null;

interface SettingsActionsContextValue {
  settings: AppSettings;
  /** 渠道编辑器提交时带上凭据草稿（无凭据改动传空数组），手机和引导等待保存结果。 */
  update: (patch: Partial<AppSettings>, edits?: readonly ChannelEdit[]) => void | Promise<void>;
  channelEdits?: readonly ChannelEdit[];
  setPreview: (preview: Partial<AppSettings>) => void;
  saving: boolean;
  saveError: string | null;
  validationErrors: string[];
  registerValidator: (id: string, fn: ValidatorFn) => () => void;
  clearValidationErrors: () => void;
}

const SettingsActionsContext = createContext<SettingsActionsContextValue | null>(null);

export const SettingsActionsProvider = SettingsActionsContext.Provider;

export function useSettingsActions() {
  const ctx = useContext(SettingsActionsContext);
  if (!ctx) throw new Error('useSettingsActions must be used within SettingsActionsProvider');
  return ctx;
}

export function useValidators() {
  const validatorsRef = useRef<Map<string, ValidatorFn>>(new Map());

  const registerValidator = useCallback((id: string, fn: ValidatorFn) => {
    validatorsRef.current.set(id, fn);
    return () => {
      validatorsRef.current.delete(id);
    };
  }, []);

  const runValidators = useCallback((draft: AppSettings): string[] => {
    const errors: string[] = [];
    for (const [, fn] of validatorsRef.current) {
      const err = fn(draft);
      if (err) errors.push(err);
    }
    return errors;
  }, []);

  return { registerValidator, runValidators };
}
