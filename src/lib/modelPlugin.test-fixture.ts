import type { InstalledPlugin } from './localPlugins';

/** 双端渠道设置测试共用同一份已授权的模型插件清单。 */
export function modelPlugin(id = 'local.demo', name = '本机示例'): InstalledPlugin {
  return {
    manifest: {
      formatVersion: 1,
      id,
      name,
      version: '1.0.0',
      description: '',
      api: '^2.1',
      runtime: 'wasm32-wasip1',
      platforms: ['windows', 'android'],
      actions: [],
      permissions: { required: ['model.provider'], optional: [] },
      modelProvider: {
        auth: 'bearer',
        endpoint: 'https://models.example.com/v1/chat',
        modelsOp: 1,
        requestOp: 2,
        eventOp: 3,
      },
      bufferBytes: 65536,
      moduleSha256: 'a'.repeat(64),
    },
    digest: 'b'.repeat(64),
    revision: 'one',
    enabled: true,
    grants: ['model.provider'],
    needsRegrant: false,
    hasModelKey: false,
    previous: null,
    problem: null,
  };
}

/** 有一个登录账号，只允许读取模型目录。查询余额和存储须另行授权。 */
export function accountPlugin(id = 'local.demo', name = '账号示例'): InstalledPlugin {
  const base = modelPlugin(id, name);
  const required = ['model.provider', 'account.use', 'network:models'];
  return {
    ...base,
    manifest: {
      ...base.manifest,
      api: '^2.2',
      actions: [{ id: 'quota', name: '查询额度', op: 4 }],
      permissions: { required, optional: ['network:quota', 'storage.local'] },
      modelProvider: { ...base.manifest.modelProvider!, auth: 'account' },
      services: {
        accounts: {
          header: 'X-Api-Key',
          prefix: '',
          oauth: {
            clientId: 'marcel-public',
            scopes: ['models', 'usage'],
            issuer: 'https://login.example.com/tenant',
            authorizationEndpoint: 'https://login.example.com/authorize',
            tokenEndpoint: 'https://token.example.com/token',
          },
        },
        routes: [
          { id: 'models', name: '模型目录', method: 'GET', useAccount: true, endpoint: 'https://models.example.com/catalog' },
          { id: 'quota', name: '查询额度', method: 'POST', useAccount: true, endpoint: 'https://usage.example.com/quota' },
        ],
        settings: [{ id: 'nickname', label: '昵称', kind: 'text', default: '', options: [] }],
      },
    },
    grants: required,
    services: {
      settings: { nickname: '' },
      accounts: [{ id: 'acct-a', label: '个人', needsLogin: false }],
      activeAccount: 'acct-a',
      hasData: false,
    },
  };
}

/** 同一插件除默认模型外还有独立的账号、免密和未授权供应商。 */
export function multiModelPlugin(): InstalledPlugin {
  const plugin = accountPlugin('local.multi', '多渠道');
  const { manifest } = plugin;
  const services = manifest.services!;
  manifest.api = '^2.6';
  services.modelProviders = [
    { id: 'team', name: '团队', route: 'work', modelsOp: 5, requestOp: 6, eventOp: 7, streamFormat: 'ndjson' },
    { id: 'public', name: '公共', route: 'free', modelsOp: 8, requestOp: 9, eventOp: 10, streamFormat: 'json' },
    { id: 'paid', name: '付费', route: 'billing', modelsOp: 11, requestOp: 12, eventOp: 13 },
  ];
  services.routes.push(
    { id: 'work', name: '团队模型', method: 'POST', useAccount: true, endpoint: 'https://work.example.com/chat' },
    { id: 'free', name: '公共模型', method: 'POST', useAccount: false, endpoint: 'https://free.example.com/chat' },
    { id: 'billing', name: '付费模型', method: 'POST', useAccount: true, endpoint: 'https://paid.example.com/chat' },
  );
  manifest.permissions.optional.push('network:work', 'network:free', 'network:billing');
  plugin.grants = [...plugin.grants, 'network:work', 'network:free'];
  return plugin;
}
