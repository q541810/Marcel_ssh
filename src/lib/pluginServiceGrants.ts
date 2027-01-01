import { componentExchange } from './pluginExchange';
import callTools from './pluginCallTools.json';
import {
  hookPermission, jobWaitDescription, profileHookLabels, STORAGE_LOCAL, toolProviderLabels,
  type HookSpec, type InstalledPlugin, type PluginManifest,
} from './localPlugins';

const toolDisclosure: Record<keyof typeof callTools, string> = {
  search_files: '可申请查看匿名文件编号、匹配行号和扩展名，不含匹配行正文。',
  read_file: '可申请查看文件概况。一次读完的文本文件还可能分享文件正文，请确认不含密码等敏感信息。',
  list_directory: '可申请查看文件名、类型、大小和分页信息。文件名可能包含敏感信息。',
  system_info: '可申请查看系统类别、处理器和内存等信息。',
  connection_info: '可申请查看连接状态和端口。',
  web_search: '搜索词会交给联网搜索服务，可能产生费用。可申请查看公开网页标题和搜索摘要。',
  http_get: '网址会交给网页获取服务，可能产生费用。可申请查看公开网页标题和 HTTP 状态。',
  job_list: '可申请查看本机后台作业的数量和状态统计。',
};
const targets = new Map<string, { label: string; chain: boolean; detail: string }>(
  (Object.keys(callTools) as (keyof typeof callTools)[]).map((name) => [
    name, { ...callTools[name], detail: toolDisclosure[name] },
  ]),
);
const identifier = /^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/;
const chainPermission = hookPermission({ event: 'toolChain' });

export interface ServiceGrant {
  kind: 'call' | 'chain' | 'store' | 'share' | 'read' | 'component' | 'service';
  label: string;
  detail: string;
  needs: string[];
}

export function queryLabel(tool: string) {
  return targets.get(tool)?.label ?? tool;
}

export function canChainTool(name: unknown): name is string {
  return typeof name === 'string' && targets.get(name)?.chain === true;
}

export function isToolCallTarget(name: unknown, caller: string): name is string {
  if (typeof name !== 'string') return false;
  if (targets.has(name)) return true;
  const [prefix, plugin, id, extra] = name.split(':');
  return prefix === 'plugin' && extra === undefined && !!plugin && !!id && plugin !== caller &&
    identifier.test(plugin) && identifier.test(id);
}

function toolAccess(tool: string, caller: string) {
  if (!isToolCallTarget(tool, caller)) return null;
  const target = targets.get(tool);
  if (target) return { label: '申请调用工具 · ' + target.label, detail: target.detail };
  const [, plugin, id] = tool.split(':');
  return {
    label: '申请调用插件工具 · ' + plugin + ' · ' + id,
    detail: '参数会交给目标插件。对方可使用自己的已授权服务，可能更改数据或产生费用。只能申请接收对方主动公开的文字。',
  };
}

/** 只显示清单中真正声明的工具和状态。旧包预留的权限名和动态目录不能凭空开启共享。 */
export function serviceGrants({ id: plugin, permissions, services, ui }: PluginManifest, dynamic: string[] = [], platform?: string) {
  const rows = new Map<string, ServiceGrant>();
  const required = new Set(permissions.required);
  const declared = new Set([...permissions.required, ...permissions.optional]);
  const add = (id: string, grant: ServiceGrant) => {
    const parents = required.has(id) ? required : declared;
    if (declared.has(id) && grant.needs.every((key) => parents.has(key) && !dynamic.includes(key))) {
      rows.set(id, grant);
    }
  };
  const { imports, offers } = componentExchange(ui, platform);
  for (const [id, version] of imports) add('component.use:' + id, {
    kind: 'component', label: '使用组件 · ' + id, needs: [],
    detail: `接口版本 ${version}。在「插件协作」中选择提供方后，可将指定的参数交给组件，并接收组件返回的事件。`,
  });
  for (const { id, name, version } of offers) add('component.share:' + id, {
    kind: 'component', label: '共享组件 · ' + name + ' · ' + id, needs: [],
    detail: `接口版本 ${version}。还需允许对应的界面入口。其他插件可在你选择后显示此组件、传入参数并接收事件。`,
  });
  if (!services) return rows;
  for (const job of services.jobs ?? []) {
    if (!job.service) continue;
    const route = job.service.route;
    add('job:' + job.id, {
      kind: 'service', label: `后台服务 · ${job.name} · ${job.id}`,
      needs: [STORAGE_LOCAL, ...(route ? ['network:' + route] : [])],
      detail: jobWaitDescription(job) + '可使用已授权的服务，可能产生费用。可在「任务与诊断」中暂停或停止。',
    });
  }
  if (services.tools?.length || services.catalog || services.providers?.some(({ kind }) => kind in toolProviderLabels)) {
    for (const tool of services.callTools ?? []) {
      const access = toolAccess(tool, plugin);
      if (access) add('invoke:tool.' + tool, { kind: 'call', ...access, needs: [] });
    }
  }
  const { chainTools } = services;
  if (chainTools?.length && chainTools.every(canChainTool) && new Set(chainTools).size === chainTools.length &&
      services.hooks?.some(({ event }) => event === 'toolChain')) {
    add(chainPermission, {
      kind: 'chain', label: '对话组合 · ' + profileHookLabels.toolChain, needs: [],
      detail: '适用于' + chainTools.map(queryLabel).join('、') + '。' +
        (chainTools.includes('search_files') ? '文件搜索的参数和结果分别征求同意。' : ''),
    });
  }
  for (const store of services.stores ?? []) {
    const key = 'store:' + store.id;
    const title = store.name + ' · ' + store.id;
    add(key, {
      kind: 'store', label: '读写状态 · ' + title, needs: store.persist ? [STORAGE_LOCAL] : [],
      detail: store.persist ? '本插件可在本机按账号保存这项状态，重启后仍可读取。' : '本插件可读写这项临时状态，退出应用、切换账号或更改授权后清空。',
    });
    if (store.share && rows.has(key) && services.provides?.some(({ id }) => id === store.id)) {
      add('store.share:' + store.id, {
        kind: 'share', label: '共享状态 · ' + title, needs: [key, 'provide:' + store.id],
        detail: '已连接并获准读取的插件可查看这项状态，不能修改。对方可能保存数据或转发给已授权的服务。',
      });
    }
  }
  for (const key of services.storeImports ?? []) {
    const source = services.requires?.find(({ id }) => id === key);
    if (source) add('store.read:' + key, {
      kind: 'read', label: '读取共享状态 · ' + source.name + ' · ' + key, needs: ['require:' + key],
      detail: '请在「插件协作」中选择提供方。对方允许共享后，本插件可读取这项状态，并可能保存或转发其内容。',
    });
  }
  return rows;
}

/** 撤销本机存储时，持久状态及依赖它的共享权限要一起移除，和清单排列顺序无关。 */
export function filterServiceGrants(rows: Map<string, ServiceGrant>, grants: string[]) {
  const chosen = new Set(grants);
  function allowed(id: string): boolean {
    if (!chosen.has(id)) return false;
    const grant = rows.get(id);
    if (grant) return grant.needs.every(allowed);
    return !id.startsWith('component.use:') && !id.startsWith('component.share:') && id !== chainPermission && !id.startsWith('invoke:tool.') && !id.startsWith('store:') &&
      !id.startsWith('store.share:') && !id.startsWith('store.read:');
  }
  return grants.filter(allowed);
}

export function grantedServices({ manifest, dynamicPermissions, grants }: InstalledPlugin) {
  const rows = serviceGrants(manifest, dynamicPermissions);
  const active = new Set(filterServiceGrants(rows, grants));
  for (const key of rows.keys()) if (!active.has(key)) rows.delete(key);
  return rows;
}

export function grantedHook(plugin: InstalledPlugin, hook: HookSpec) {
  const id = hookPermission(hook);
  return plugin.grants.includes(id) && (hook.event !== 'toolChain' || grantedServices(plugin).has(id));
}
