import type { PluginModelProvider } from '@/lib/localPlugins';

/** 地址来自已校验的清单。窄屏优先在域名后换行，保留可完整选取的原文。 */
export function ModelEndpoint({ endpoint }: { endpoint: string }) {
  const path = endpoint.indexOf('/', endpoint.indexOf('://') + 3);
  return (
    <bdi dir="ltr" className="block select-text font-mono text-fg wrap-anywhere">
      {path < 0 ? endpoint : <>{endpoint.slice(0, path)}<wbr />{endpoint.slice(path)}</>}
    </bdi>
  );
}

/** 安装、回退、管理和绑定模型渠道时，同步说明将发送的数据和确切目的地。 */
export function PluginModelDisclosure({ provider, hasModelKey }: {
  provider: PluginModelProvider;
  hasModelKey?: boolean;
}) {
  return (
    <div className="space-y-2 rounded-lg bg-fill-soft p-3 text-meta text-fg-secondary">
      <p>
        插件会处理模型请求和回复，可能包括对话历史、系统提示、工具结果、图片、命令审批和摘要材料。
      </p>
      <p>
        Marcel 将转换后的请求发往
        <ModelEndpoint endpoint={provider.endpoint} />
      </p>
      <p>
        {provider.auth === 'none' ? 'Marcel 不会附加密钥。' : (
          <>
            Marcel 会向此地址发送专属密钥（Bearer），插件无法读取密钥。
            {hasModelKey === false && '可先获取模型列表，发送消息前需设置插件密钥。'}
            {hasModelKey === true && '此设备已保存密钥。'}
          </>
        )}
      </p>
    </div>
  );
}
