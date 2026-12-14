import { useEffect, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { phoneFolders, type PhoneFolder } from '@/lib/tauri';

/** Android 的持久授权是唯一来源。只在用户进入位置菜单或授权管理时查询。 */
export function usePhoneFolders(enabled: boolean) {
  const [folders, setFolders] = useState<PhoneFolder[]>([]);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    let stale = false;
    setError('');
    void phoneFolders({ op: 'list' })
      .then(({ folders }) => {
        if (!stale) setFolders(folders);
      })
      .catch((err) => {
        if (stale) return;
        setFolders([]);
        setError(getErrorMessage(err));
      });
    return () => {
      stale = true;
    };
  }, [enabled, revision]);
  return { folders, error, refresh: () => setRevision((n) => n + 1) };
}
