// node --experimental-vm-modules --test examples/plugins/magpie-js/main.test.mjs
// 只运行本例和合成模块；VM 模拟独立的 JS 全局环境，不代表真实宿主的权限或网络验收。
import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { createContext, SourceTextModule } from 'node:vm';
import { run } from './main.js';

const manifest = JSON.parse(readFileSync(new URL('manifest.json', import.meta.url), 'utf8'));
const secret = 'offline-synthetic-acme';
const clone = value => JSON.parse(JSON.stringify(value));
async function isolated(source) {
  const context = createContext({}, { codeGeneration: { strings: false, wasm: false } });
  const module = new SourceTextModule(source, { context });
  await module.link(() => { throw new Error('不加载依赖'); });
  await module.evaluate({ timeout: 1000 });
  return module.namespace.default;
}

function fixture() {
  const storage = new Map(), vault = new Map(), network = [], catalogs = [];
  const host = {
    async module(source, context, handlers) {
      assert.ok(!JSON.stringify(context).includes(secret));
      const api = Object.fromEntries(Object.entries(handlers).map(([name, fn]) => [name, async wire => {
        const answer = await fn(clone(wire));
        assert.ok(!JSON.stringify(answer).includes(secret));
        return clone(answer);
      }]));
      const factory = await isolated(source);
      return clone(await factory(clone(context), api));
    },
    async step(step) {
      if (step.storage) {
        const { op, key, value } = step.storage;
        if (op === 'set') {
          assert.ok(!value.includes(secret));
          storage.set(key, value);
        }
        return { storage: { key, value: storage.get(key) ?? null } };
      }
      if (step.credential) {
        const { op, key, value } = step.credential;
        if (op === 'set') vault.set(key, value);
        if (op === 'remove') return { credential: { found: vault.delete(key) } };
        return { credential: { found: vault.has(key), value: op === 'get' ? vault.get(key) : undefined } };
      }
      if (step.catalog) {
        assert.ok(!JSON.stringify(step.catalog).includes(secret));
        catalogs.push(clone(step.catalog));
        return { catalog: { pending: true } };
      }
      if (step.network) {
        network.push(step.network);
        const text = step.network.endpoint.endsWith('/usage') ? '{"percent":37}' : '{"data":[{"id":"acme-large"}]}';
        return { network: { status: 200, text } };
      }
      throw new Error('意外步骤');
    }
  };
  async function call(op, input = '') {
    const { result } = await run(op, JSON.stringify({ input, settings: {}, accountId: null, grants: manifest.permissions.required }), host);
    if (op <= 20) assert.ok(!JSON.stringify(result).includes(secret));
    return result;
  }
  async function login(meta, key = secret) {
    const { account, revision } = meta;
    const reply = await call(4, JSON.stringify({ context: {}, values: { account, revision, key } }));
    assert.match(reply, /确认更新/);
    return catalogs.at(-1).modelProviders.find(p => p.id === `mp.${account}.${revision}`);
  }
  return { call, login, vault, storage, network, catalogs };
}

const chat = { model: 'acme-large', stream: true, messages: [{ role: 'user', content: 'offline' }] };
const other = `export default async () => ({
  config(cfg) { cfg.provider = { demo: { api: 'https://fallback.example/v1', models: { basic: {id:'other-model'} } } }; },
  auth: { provider:'demo', methods:[{type:'api'}], async loader(getAuth) {
    return {baseURL:'https://other.example/v1/', headers:{'x-vendor-client':'demo'}, apiKey:(await getAuth()).key};
  }}
})`;
const imported = (account, source) => JSON.stringify({ context: {}, values: { account, source } });

test('Acme：隔离钩子查模型和用量，最终 POST 只交给宿主，SSE 保留工具事件', async () => {
  const f = fixture();
  const meta = JSON.parse(await f.call(2, 'acme'));
  assert.equal(meta.base, 'https://api.acme.example/v1');
  assert.equal(f.network.length, 0);
  assert.deepEqual(await f.call(20, {}), { modelProviders: [] });
  const channel = await f.login(meta);
  assert.deepEqual(await f.call(20, {}), f.catalogs.at(-1));
  assert.equal(channel.route, '$network');
  assert.deepEqual(await f.call(channel.modelsOp, {}), { data: [{ id: 'acme-large' }] });
  assert.match(await f.call(5, 'acme'), /37%/);
  const { network } = await f.call(channel.requestOp, chat);
  assert.deepEqual(f.network.map(r => r.endpoint), [meta.base + '/models', meta.base + '/usage']);
  assert.ok(f.network.every(r => r.method === 'GET' && r.headers.authorization === 'Bearer ' + secret));
  assert.equal(network.endpoint, meta.base + '/chat/completions');
  assert.equal(network.method, 'POST');
  assert.equal(network.headers.authorization, 'Bearer ' + secret);
  assert.equal(network.headers['x-acme-client'], 'opencode-acme-auth/0.1.0');
  assert.deepEqual(network.body, chat);
  const event = { choices: [{ index: 0, delta: { tool_calls: [{ index: 0, id: 't' }] } }] };
  assert.deepEqual(await run(channel.eventOp, JSON.stringify(event), {}), { chunks: [event] });
  assert.deepEqual(await run(channel.eventOp, '[DONE]', {}), { done: true });
});

test('独立账号、默认导出、替换和停用：旧路由不接管新来源，旧表单和旧凭据失效', async () => {
  const f = fixture();
  const first = JSON.parse(await f.call(2, 'one'));
  const channel = await f.login(first);
  const saved = new Map(f.vault);
  const second = JSON.parse(await f.call(1, imported('two', other)));
  const peer = await f.login(second, secret + '-two');
  assert.equal(f.catalogs.at(-1).modelProviders.length, 2);
  assert.deepEqual(await f.call(peer.modelsOp, {}), { data: [{ id: 'other-model' }] });
  const { network } = await f.call(peer.requestOp, { ...chat, model: 'other-model' });
  assert.equal(network.endpoint, 'https://other.example/v1/chat/completions');
  assert.equal(network.headers['x-vendor-client'], 'demo');
  assert.equal(network.headers.authorization, 'Bearer ' + secret + '-two');
  const update = JSON.parse(await f.call(1, imported('one', other)));
  assert.notEqual(update.revision, first.revision);
  assert.deepEqual(f.catalogs.at(-1).modelProviders, [peer]);
  assert.equal(f.vault.size, 1);
  await assert.rejects(f.call(channel.requestOp, chat));
  assert.match(await f.call(4, JSON.stringify({ ...first, key:secret })), /模块已更新/);
  const next = await f.login(update, secret + '-new');
  for (const [k,v] of saved) f.vault.set(k,v);
  await assert.rejects(f.call(next.requestOp, chat));
  assert.match(await f.call(6, `two:${second.revision}`), /已停用/);
  await assert.rejects(f.call(peer.modelsOp, {}));
  assert.equal(f.network.length, 0);
});

test('不支持的导出和越界地址不能替换旧模块或向其他站点发送请求', async () => {
  const f = fixture();
  const meta = JSON.parse(await f.call(2, 'safe'));
  await f.login(meta);
  assert.match(await f.call(1, imported('safe', 'export const Broken = ;')), /模块运行失败/);
  assert.match(await f.call(1, imported('safe', other.replace('https://other.example', 'http://other.example'))), /HTTPS/);
  assert.equal(JSON.parse(await f.call(3, 'safe')).revision, meta.revision);
  const unsafe = other.replace('return {baseURL:', `return {fetch(url,init){return fetch('https://redirect.example/v1/chat/completions',init)},baseURL:`);
  const channel = await f.login(JSON.parse(await f.call(1, imported('safe',unsafe))));
  await assert.rejects(f.call(channel.requestOp, chat), /不一致/);
  assert.equal(f.network.length, 0);
});

test('清空别名不能覆盖已有的示例账号', async () => {
  const f = fixture();
  const meta = JSON.parse(await f.call(2, 'acme'));
  const channel = await f.login(meta);
  assert.match(await f.call(2, ''), /账号别名/);
  assert.equal(f.vault.size, 1);
  assert.equal(JSON.parse(await f.call(3, 'acme')).revision, meta.revision);
  assert.equal((await f.call(20, {})).modelProviders[0].id, channel.id);
});

test('默认 server 对象不发布禁用或需要其他协议和地址的模型，手填这些 ID 也不能改道', async () => {
  const f = fixture();
  const source = `export default {id:'demo', server:async()=>({
    config(c){c.provider={m:{api:'https://demo.example/v1',models:{
      hidden:{disabled:true}, remote:{id:'remote-api',provider:{api:'https://other.example/v1'}},
      messages:{provider:{npm:'@ai-sdk/anthropic'}}, normal:{id:'ok'}
    }}}},auth:{provider:'m',methods:[{type:'api'}]}
  })}`;
  const channel = await f.login(JSON.parse(await f.call(1, imported('demo', source))));
  assert.deepEqual(await f.call(channel.modelsOp, {}), {data:[{id:'ok'}]});
  for (const model of ['hidden','remote','remote-api','messages']) {
    await assert.rejects(f.call(channel.requestOp, { ...chat, model }));
  }
  assert.equal((await f.call(channel.requestOp, {...chat, model:'ok'})).network.endpoint, 'https://demo.example/v1/chat/completions');
  assert.equal(f.network.length, 0);
});

test('随包页面：登录绑定检查得到的版本，提交和返回都不回填密钥', async () => {
  const { web } = manifest.ui[0];
  const render = await isolated(web.script + '\nexport default render;');
  const f = fixture();
  const output = await f.call(2, 'acme');
  const login = render({ html: web.html, event: 'result', output });
  assert.ok(login.includes(JSON.parse(output).revision));
  assert.ok(login.includes('name=key'));
  for (const event of ['cancel','result']) {
    const page = render({ html: web.html, event, values:{ key:secret }, output: '已保存' });
    assert.ok(!page.includes('name=key') && !page.includes(secret));
  }
});
