import { create } from 'zustand';
import type { FileClipboard } from '@/lib/fileClipboard';

export type { FileClipboard, FileClipboardItem } from '@/lib/fileClipboard';

interface FileClipboardState {
  clipboard: FileClipboard | null;
  set: (clipboard: FileClipboard) => void;
  clear: () => void;
}

export const useFileClipboardStore = create<FileClipboardState>((set) => ({
  clipboard: null,
  set: (clipboard) => set({ clipboard }),
  clear: () => set({ clipboard: null }),
}));
