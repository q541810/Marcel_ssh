// 单文件示例遵循 https://usemagpie.ai/docs/zh/plugins 的 Acme 钩子。
// 只有外层持有 host。内层只看见占位符，不能读取密钥、账号列表或普通存储。
const DEMO = `
const BASE = 'https://api.acme.example/v1';
export const AcmeAuthPlugin = async ({ client }) => ({
  async config(cfg) {
    cfg.provider ??= {};
    cfg.provider.acme = {
      name: 'Acme', npm: '@ai-sdk/openai-compatible', api: BASE,
      models: { 'acme-coder': { name: 'Acme Coder', tool_call: true } }
    };
  },
  auth: {
    provider: 'acme', methods: [{ type: 'api', label: 'Acme API key' }],
    async loader(getAuth) {
      const auth = await getAuth();
      return { baseURL: BASE, async fetch(input, init) {
        const headers = new Headers(init.headers);
        headers.set('authorization', 'Bearer ' + auth.key);
        headers.set('x-acme-client', 'opencode-acme-auth/0.1.0');
        return fetch(input, { ...init, headers });
      }};
    },
    async usage(getAuth) {
      const auth = await getAuth();
      const res = await fetch(BASE + '/usage', { headers: { authorization: 'Bearer ' + auth.key } });
      if (!res.ok) return { error: 'usage', windows: [] };
      const usage = await res.json();
      return { plan: usage.plan, windows: [{ name: '5 hours', used: usage.percent }] };
    }
  },
  provider: {
    id: 'acme',
    async models(provider, { auth }) {
      if (auth?.type !== 'api') return provider.models;
      const res = await fetch(BASE + '/models', { headers: { authorization: 'Bearer ' + auth.key } });
      if (!res.ok) return provider.models;
      const { data } = await res.json();
      return Object.fromEntries(data.map(m => [m.id, { id: m.id, name: m.name ?? m.id }]));
    }
  }
});`;

const KEY = '__MARCEL_MAGPIE_API_KEY__';
const CATALOG = 20;
const REGISTRY = 'magpie.modules';

class InputError extends Error {}

function check(ok, message) {
  if (!ok) throw new InputError(message);
}

// 不解析任意 ESM。只改写一个工厂的导出，仍由 host.module 编译整份隔离模块。
function adapter(source) {
  check(typeof source === 'string' && source.trim(), '请提供不含密钥的模块源码。');
  const exports = [...source.matchAll(/(?:^|[;\n])\s*export\s+(?:(default)\b|(?:const\s+|(?:async\s+)?function\s+)([A-Za-z_$][\w$]*))/g)];
  check(exports.length === 1, '只支持一个 default、具名 const 或函数工厂导出。');
  const [declaration, isDefault, name] = exports[0];
  const start = exports[0].index + declaration.indexOf('export');
  const replacement = isDefault ? 'const __magpieFactory =' : '';
  const end = isDefault ? exports[0].index + declaration.length : start + 'export'.length;
  const body = source.slice(0, start) + replacement + source.slice(end);
  return `export default async function (ctx, api) {
    // 独立上下文不继承外层 js.compat。这里只实现钩子实际使用的 Headers 和 fetch 子集。
    class Headers extends Map {
      constructor(init) {
        super();
        if (init) for (const [k,v] of init[Symbol.iterator] ? init : Object.entries(init)) this.set(k,v);
      }
      set(k,v) { return super.set(String(k).toLowerCase(), String(v)); }
      get(k) { return super.get(String(k).toLowerCase()) ?? null; }
      has(k) { return super.has(String(k).toLowerCase()); }
      delete(k) { return super.delete(String(k).toLowerCase()); }
      append(k,v) { this.set(k, this.has(k) ? this.get(k) + ', ' + v : v); }
    }
    let forwarded;
    const receipt = Object.freeze({});
    async function fetch(input, init = {}) {
      const request = {
        endpoint: String(input), method: String(init.method ?? 'GET').toUpperCase(),
        headers: Object.fromEntries(new Headers(init.headers)), body: init.body
      };
      if (ctx.kind === 'request') {
        if (forwarded) throw new Error();
        forwarded = request;
        return receipt;
      }
      const {status, text} = await api.read(request);
      return { status, ok: status >= 200 && status < 300,
        async text() { return text; }, async json() { return JSON.parse(text); } };
    }
    Object.assign(globalThis, { fetch, Headers });
    const factory = (() => {
      ${body}
      ;return ${name ?? '__magpieFactory'};
    })();
    const hooks = await (typeof factory === 'function' ? factory : factory.server)({ client: {} });
    const config = {};
    await hooks.config(config);
    const auth = hooks.auth;
    const id = auth?.provider;
    const provider = config.provider?.[id];
    const method = auth?.methods?.find(m => m.type === 'api');
    if (!provider || !method || method.authorize || method.prompts?.length ||
        (hooks.provider?.id && hooks.provider.id !== id)) return { error: 'auth' };
    if ((provider.npm && provider.npm !== '@ai-sdk/openai-compatible') || hooks['chat.headers']) {
      return { error: 'protocol' };
    }
    const login = { type: 'api', key: ctx.marker };
    const getAuth = async () => login;
    const options = await auth.loader?.(getAuth, provider) ?? {};
    const base = (options.baseURL ?? provider.api ?? provider.options?.baseURL ?? '').replace(/\\/+$/, '');
    const info = { provider: id, base };
    if (ctx.kind === 'inspect') return info;
    // 模型可以单独指定协议和地址。不能把不支持的模型悄悄改投供应商默认地址。
    const modelId = (alias, m) => m?.api?.id ?? m?.id ?? alias;
    const blocked = new Set();
    function checkModels(models) {
      for (const [alias, m] of Object.entries(models)) {
        const route = m?.provider;
        if (!m || m.disabled || m.status === 'deprecated' || m.decides || ['embedding','rerank'].includes(m.serves) ||
            (route?.npm && route.npm !== '@ai-sdk/openai-compatible') || (route?.api && route.api !== base) ||
            (m.api?.npm && m.api.npm !== '@ai-sdk/openai-compatible') || (m.api?.url && m.api.url !== base)) {
          blocked.add(alias);
          blocked.add(modelId(alias, m));
        }
      }
    }
    checkModels(provider.models ?? {});
    if (ctx.kind === 'models') {
      const models = hooks.provider?.models ? await hooks.provider.models(provider, {auth: login}) : provider.models;
      if (!models || typeof models !== 'object' || Array.isArray(models)) return {error:'models'};
      checkModels(models);
      const ids = Object.entries(models).filter(([k]) => !blocked.has(k))
        .map(([k,m]) => modelId(k, m)).filter(id => !blocked.has(id));
      return { ...info, ids };
    }
    if (ctx.kind === 'usage') {
      if (!auth.usage) return { error: 'usage' };
      const usage = await auth.usage(getAuth, provider);
      if (usage?.error) return {error:'usage'};
      return { ...info, used: usage?.windows?.map(w => w.used) };
    }
    if (blocked.has(ctx.body.model)) return {error:'protocol'};
    const headers = new Headers({ 'content-type': 'application/json', authorization: 'Bearer ' + (options.apiKey ?? login.key) });
    for (const [k,v] of new Headers(options.headers)) headers.set(k,v);
    const send = options.fetch ?? fetch;
    const result = await send(base + '/chat/completions', {
      method: 'POST', headers: Object.fromEntries(headers), body: JSON.stringify(ctx.body)
    });
    if (!forwarded || result !== receipt) return { error: 'forward' };
    if (blocked.has(JSON.parse(forwarded.body).model)) return {error:'protocol'};
    return { ...info, request: forwarded };
  }`;
}

function accountName(value) {
  const account = typeof value === 'string' ? value.trim() : '';
  check(/^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/.test(account), '账号别名须以小写字母开头，以字母或数字结尾，可含点、短横线和下划线。');
  return account;
}

function validateBase(base) {
  check(typeof base === 'string' && !/[?#\\\s]/.test(base) && !base.includes(KEY), '请提供无查询参数、片段和密钥的 API 基地址。');
  let url;
  try { url = new URL(base); } catch { throw new InputError('请在 config 或 loader 中提供完整的 API 基地址。'); }
  const local = url.protocol === 'http:' && ['127.0.0.1', '[::1]'].includes(url.hostname);
  check((url.protocol === 'https:' || local) && !url.username && !url.password &&
    url.href.replace(/\/$/, '') === base, '仅支持不含凭据的规范 HTTPS 地址或本机回环地址。');
}

// 只在核对过的方法、完整路径和鉴权头内替换占位符。内层返回的其他字段不能成为宿主步骤。
function network(record, kind, wire, key) {
  const chat = kind === 'request';
  const endpoint = record.base + (chat ? '/chat/completions' : '/' + kind);
  const method = chat ? 'POST' : 'GET';
  check(wire?.endpoint === endpoint && wire.method === method && (chat || wire.body === undefined),
    '模块请求与已核对的服务地址或方法不一致，请检查源码。');
  const headers = Object.create(null);
  let authenticated = false;
  for (const [name, value] of Object.entries(wire.headers)) {
    const lower = name.toLowerCase();
    check(typeof value === 'string' && !Object.hasOwn(headers, lower), '无效的请求头。');
    if (lower === 'authorization' && value === 'Bearer ' + KEY) {
      headers[lower] = 'Bearer ' + key;
      authenticated = true;
    } else if ((lower === 'authorization' || lower.startsWith('x-')) && value === KEY) {
      headers[lower] = key;
      authenticated = true;
    } else {
      check(lower !== 'authorization' && !value.includes(KEY), '仅支持原始 API Key 或 Bearer 鉴权头。');
      headers[lower] = value;
    }
  }
  const request = { endpoint, method, headers };
  if (chat) {
    check(authenticated && typeof wire.body === 'string' && !wire.body.includes(KEY), '缺少鉴权头或请求正文格式不支持。');
    const body = JSON.parse(wire.body);
    check(body?.stream === true && typeof body.model === 'string' && Array.isArray(body.messages), '仅支持流式 Chat Completions 请求。');
    request.body = body;
  }
  return request;
}

async function invoke(host, record, kind, key, body) {
  const source = adapter(record.source);
  const api = {};
  if (kind === 'models' || kind === 'usage') {
    api.read = async wire => {
      const request = network(record, kind, wire, key);
      const { network: reply } = await host.step({ network: request });
      check(!reply.text.includes(key), '服务响应包含凭据，已停止处理。');
      return { status: reply.status, text: reply.text };
    };
  }
  let output;
  try {
    output = await host.module(source, { kind, marker: KEY, body }, api);
  } catch {
    throw new InputError('模块运行失败。请检查单文件 JavaScript 的导出和钩子；不支持导入依赖、Bun、Node 或自定义签名。');
  }
  const errors = {
    auth: '需要 config、匹配的 auth.provider 和无需额外授权的 API Key 登录方式。',
    protocol: '仅支持 OpenAI 兼容对话，不支持其他 SDK 或 chat.headers。',
    models: 'provider.models 必须返回按模型 ID 索引的对象。',
    usage: '模块没有提供可用的 auth.usage 用量窗口。',
    forward: 'loader.fetch 必须原样返回单次 fetch 的响应。'
  };
  if (output?.error) throw new InputError(errors[output.error] ?? '模块不兼容。');
  check(typeof output?.provider === 'string' && /^[a-zA-Z0-9._-]+$/.test(output.provider), '无效的供应商标识。');
  validateBase(output.base);
  check(kind === 'inspect' || (output.provider === record.provider && output.base === record.base),
    '供应商或地址已改变，请重新导入并登录。');
  return output;
}

async function load(host) {
  const { storage } = await host.step({ storage: { op: 'get', key: REGISTRY } });
  return storage.value === null ? [] : JSON.parse(storage.value);
}

async function save(host, records) {
  await host.step({ storage: { op: 'set', key: REGISTRY, value: JSON.stringify(records) } });
}

function catalog(records) {
  return { modelProviders: records.filter(r => r.enabled).map(r => ({
    id: 'mp.' + r.account + '.' + r.revision,
    name: `Magpie · ${r.account} (${r.provider} · ${new URL(r.base).host})`,
    route: '$network', modelsOp: r.op, requestOp: r.op + 1, eventOp: r.op + 2, streamFormat: 'sse'
  })) };
}

// 操作编号不是权限。每次绑定换一组编号，让仍在等待确认的旧目录无法调用新来源。
function allocate(records) {
  let op;
  do { op = 21 + 3 * Math.floor(Math.random() * 1_000_000_000); }
  while (records.some(r => r.op === op));
  return op;
}

function credential(record, op, key) {
  const step = { op, key: 'magpie:' + record.account };
  if (op === 'set') step.value = JSON.stringify({ revision: record.revision, key });
  return { credential: step };
}

async function getKey(host, record) {
  check(record?.enabled, '账号未登录或模块已停用。');
  const { credential: stored } = await host.step(credential(record, 'get'));
  const entry = stored.found && JSON.parse(stored.value);
  check(entry?.revision === record.revision, '密钥不属于当前源码，请重新登录。');
  return entry.key;
}

function inspect({ account, revision, provider, base, enabled }) {
  return JSON.stringify({ account, revision, provider, base, enabled });
}

function form(input) {
  const parsed = JSON.parse(input);
  return parsed.values ?? parsed;
}

function find(records, name) {
  const account = accountName(name);
  const record = records.find(r => r.account === account);
  check(record, '未找到这个账号，请先导入模块或查看全部账号。');
  return record;
}

async function install(host, account, source) {
  const { provider, base } = await invoke(host, { source }, 'inspect');
  const records = await load(host);
  const previous = records.find(r => r.account === account);
  const op = allocate(records);
  const revision = Date.now().toString(36) + '-' + op.toString(36);
  const record = { account, source, provider, base, revision, op, enabled: false };
  const next = [...records.filter(r => r !== previous), record];
  // 宿主清除普通存储不清除插件范围凭据；即使别名看似全新也先解除旧绑定。
  await host.step(credential(record, 'remove'));
  await save(host, next);
  if (previous?.enabled) await host.step({ catalog: catalog(next) });
  return inspect(record);
}

async function manage(host, op, input) {
  if (op === 1) {
    const values = form(input);
    return install(host, accountName(values.account), values.source);
  }
  if (op === 2) return install(host, accountName(input), DEMO);
  const records = await load(host);
  if (op === 3) return inspect(find(records, input));
  if (op === 7) return records.map(r => `${r.account} · ${r.provider} · ${r.enabled ? '已绑定' : '未登录'}\n${r.base}`).join('\n\n') || '还没有导入模块。';
  if (op === 5) {
    const record = find(records, input);
    const key = await getKey(host, record);
    const { used } = await invoke(host, record, 'usage', key);
    const percentages = Array.isArray(used) && used.filter(Number.isFinite);
    check(percentages?.length, '模块未返回可显示的用量百分比。');
    return percentages.map((value, i) => `窗口 ${i + 1}：已用 ${value}%`).join('\n');
  }
  if (op === 4) {
    const { account, revision, key } = form(input);
    const record = find(records, account);
    check(record.revision === revision, '模块已更新，请重新检查账号和目标地址。');
    check(typeof key === 'string' && /^[!-~]+$/.test(key), '请输入不含空白字符的 API Key。');
    if (record.enabled) record.op = allocate(records);
    await host.step(credential(record, 'set', key));
    record.enabled = true;
    await save(host, records);
    await host.step({ catalog: catalog(records) });
    return '密钥已保存。请在「本机插件」中打开「查看待确认更新」，核对模型后点「确认更新」。';
  }
  if (op === 6) {
    const [account, revision] = input.split(':');
    const record = find(records, account);
    check(record.revision === revision, '模块已更新，请重新检查账号。');
    await host.step(credential(record, 'remove'));
    record.enabled = false;
    record.op = allocate(records);
    await save(host, records);
    await host.step({ catalog: catalog(records) });
    return '已停用并删除本机密钥。请在「本机插件」中确认更新以移除旧渠道。';
  }
  throw new InputError('未知操作。');
}

async function model(host, op, input) {
  const records = await load(host);
  if (op === CATALOG) return catalog(records);
  const record = records.find(r => r.op === op || r.op + 1 === op);
  const key = await getKey(host, record);
  if (op === record.op) {
    const { ids } = await invoke(host, record, 'models', key);
    check(Array.isArray(ids) && ids.every(id => typeof id === 'string' && id && id.trim() === id && !id.includes(KEY)), '模型标识无效。');
    return { data: [...new Set(ids)].map(id => ({ id })) };
  }
  const { request } = await invoke(host, record, 'request', key, input);
  return { network: network(record, 'request', request, key) };
}

export async function run(op, raw, host) {
  // SSE 不走多步协议；最终 POST 只交给宿主发送一次，事件阶段无 host.step。
  if (op > CATALOG && op % 3 === 2) {
    return raw.trim() === '[DONE]' ? { done: true } : { chunks: [JSON.parse(raw)] };
  }
  const { input } = JSON.parse(raw);
  if (op >= CATALOG) return { result: await model(host, op, input) };
  try {
    return { result: await manage(host, op, input) };
  } catch (error) {
    // 不向界面转交内层异常、响应正文、源码或凭据。
    return { result: error instanceof InputError ? error.message : '操作失败，请核对输入和模块格式。' };
  }
}
