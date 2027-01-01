import type { ServiceRoute } from '@/lib/localPlugins';

function Names({ names }: { names: string[] }) {
  return names.map((key, index) => (
    <span key={key}>
      {index > 0 && '、'}<bdi className="whitespace-pre-wrap font-mono text-fg">{JSON.stringify(key)}</bdi>
    </span>
  ));
}

type RouteOptions = Pick<ServiceRoute, 'queryKeys' | 'pathKeys' | 'headerKeys' | 'bodyFormat' | 'cookies' | 'stream'>;

/** 清单与工具审批快照共用。只列参数名，不能从运行时输入补全值。 */
export function PluginQueryDisclosure({ route }: { route: RouteOptions }) {
  const { queryKeys, pathKeys, headerKeys, bodyFormat, cookies, stream } = route;
  const path = !!pathKeys?.length;
  if (!path && !queryKeys?.length && !headerKeys?.length && !bodyFormat && !cookies && !stream) return null;
  return (
    <div className="space-y-1 wrap-anywhere text-meta text-fg-secondary">
      {stream && (
        <p>
          <span className="font-medium text-fg">
            {stream === 'websocket' ? 'WebSocket 双向连接' : 'HTTP 流式接收'}
          </span>
          {stream === 'websocket' ? '，可持续收发文字。' : '，可持续接收文字。'}
          可能消耗流量并产生费用。
        </p>
      )}
      {(path || !!queryKeys?.length) && (
        <p>
          {path && <>插件可在此地址后按顺序追加路径段 <Names names={pathKeys} />。</>}
          {!!queryKeys?.length && (
            <>{path ? '还可追加查询参数' : '服务请求可在固定地址后追加查询参数'} <Names names={queryKeys} />。</>
          )}
          参数值可能写入服务日志。
        </p>
      )}
      {!!headerKeys?.length && <p>插件可填写请求头 <Names names={headerKeys} />。</p>}
      {bodyFormat === 'form' && <p>可提交表单数据。</p>}
      {bodyFormat === 'binary' && <p>可发送二进制数据。</p>}
      {cookies && <p>Marcel 仅在本次操作中为此服务保留并回送 Cookie，插件不能直接读取。</p>}
    </div>
  );
}
