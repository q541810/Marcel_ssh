import { useEffect, useRef, useState } from 'react';
import { secretSaveFailedMessage } from '@/lib/connectionFormModel';
import { getErrorMessage } from '@/lib/errors';
import type { SavedConnection } from '@/lib/types';

export interface ConnectionSaveProps {
  /** 写入失败时拒绝；成功后若仅刷新失败，返回警告，不能让用户重提。 */
  onSave: (connection: SavedConnection) => Promise<void | string> | void;
  onSaved?: () => void;
  onSavingChange?: (saving: boolean) => void;
}

interface Options extends ConnectionSaveProps {
  open?: boolean;
  validate: () => boolean;
  buildSaved: (draftId?: string) => SavedConnection;
  persistSecrets: (id: string) => Promise<void>;
  onWarning: (message: string) => void;
}

/** 两端共用的提交边界：写连接 → 写凭据 → 关闭；只有第一步失败才保留草稿重试。 */
export function useConnectionSave({
  open = true, validate, buildSaved, persistSecrets, onSave, onSaved, onSavingChange, onWarning,
}: Options) {
  const locked = useRef(false);
  const draftId = useRef<string>();
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    locked.current = false;
    draftId.current = undefined;
    setSaving(false);
    setSaveError(null);
  }, [open]);

  const handleSave = async () => {
    // 禁用按钮要到下一帧才生效。同步上锁，并在成功后的退场动画期间保持锁定。
    if (!open || locked.current || !validate()) return;
    locked.current = true;
    setSaving(true);
    setSaveError(null);
    onSavingChange?.(true);

    const warnings: string[] = [];
    let saved: SavedConnection;
    try {
      // 同一草稿重试仍用同一 id，IPC 应答丢失时也只是原位替换。
      saved = buildSaved(draftId.current);
      draftId.current = saved.id;
      const warning = await onSave(saved);
      if (warning) warnings.push(warning);
    } catch (err) {
      setSaveError(`保存连接失败：${getErrorMessage(err)}`);
      locked.current = false;
      setSaving(false);
      onSavingChange?.(false);
      return;
    }

    // 不提前改写或清除旧连接的密钥链；写凭证失败也不能重建已经落盘的连接。
    try {
      await persistSecrets(saved.id);
    } catch (err) {
      warnings.push(secretSaveFailedMessage('凭证', err, 'form'));
    }
    onSavingChange?.(false);
    onSaved?.();
    if (warnings.length) onWarning(warnings.join(' '));
  };

  return { saving, saveError, handleSave };
}
