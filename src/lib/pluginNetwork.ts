import type { ServiceRoute } from './localPlugins';

/** 工具审批只使用本轮授权快照，不依赖安装列表里的路由名称和标识。 */
export type PluginRouteSnapshot = Omit<ServiceRoute, 'id' | 'name'>;

/** WebSocket 的握手是 GET，连接建立后仍可向服务提交数据。 */
export function routeMayWrite(route: PluginRouteSnapshot) {
  return route.method === 'POST' || route.stream === 'websocket';
}

export function routeCanSend(route: PluginRouteSnapshot) {
  return routeMayWrite(route) || !!route.queryKeys?.length || !!route.pathKeys?.length || !!route.headerKeys?.length;
}
