import type { PluginHost } from './pluginHost';

/** 图片展示不拥有来源：SFTP 临时文件由读取层回收，本地 URL 由调用方保管。 */
export type ImagePreviewSource =
  | { kind: 'sftp'; sessionId: string; filePath: string }
  | { kind: 'local'; src: string; fallbackSrc?: string; fallbackBlob?: Blob };

/** 文件管理器与 Agent 附件使用同一组平台预览入口。 */
export interface ImagePreviewProps {
  open: boolean;
  source: ImagePreviewSource;
  /** 仅文件管理器的 SFTP 预览持有，聊天附件没有文件操作上下文。 */
  fileHost?: PluginHost;
  fileName: string;
  /** 历史附件可能没有大小信息；缺失时不展示大小。 */
  fileSize?: number;
  onClose: () => void;
  /** 关闭开始的那一刻（退出动画之前）；见 `useAnimatedClose`。 */
  onCloseStart?: () => void;
}
