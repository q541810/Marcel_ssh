import type { ServiceRoute } from '@/lib/localPlugins';

/** 只读清单或授权快照中的参数名，保留空格并隔离双向文字。 */
export function PluginQueryDisclosure({ queryKeys }: Pick<ServiceRoute, 'queryKeys'>) {
  if (!queryKeys?.length) return null;
  return (
    <p className="wrap-anywhere text-meta text-fg-secondary">
      服务请求可在固定地址后追加查询参数
      {queryKeys.map((key, index) => (
        <span key={key}>
          {index > 0 && '、'}<bdi className="whitespace-pre-wrap font-mono text-fg">{JSON.stringify(key)}</bdi>
        </span>
      ))}。参数值可能写入服务日志。
    </p>
  );
}
