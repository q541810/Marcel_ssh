import { describe, expect, it } from 'vitest';
import { emptyRegistry } from './llmRegistry';
import { modelPlugin } from './modelPlugin.test-fixture';
import { newProfile, profileIssue, saveProfile } from './pluginProfiles';

function independent(id: string) {
  const plugin = modelPlugin(id);
  plugin.manifest.api = '^2.16';
  plugin.manifest.modelProvider = null;
  plugin.manifest.services = {
    routes: [], settings: [], hooks: [{ event: 'agentEngine', op: 1 }], independentEngine: true,
  };
  plugin.manifest.permissions = { required: [], optional: ['hook:agentEngine'] };
  plugin.services = { accounts: [], activeAccount: null, settings: {}, hasData: false };
  plugin.grants = ['hook:agentEngine'];
  return plugin;
}

describe('无应用模型的独立引擎组合', () => {
  const profile = () => {
    const plugin = independent('demo.engine');
    const catalog = { registry: emptyRegistry(), plugins: [plugin], bindings: [] };
    const draft = newProfile();
    draft.name = '独立流程';
    draft.plugins.push({ id: plugin.manifest.id, revision: plugin.revision, name: plugin.manifest.name });
    return { plugin, catalog, draft };
  };

  it('模型目录为空仍可保存组合，不替用户选模型，已移除的显式模型仍需修正', () => {
    const { draft, catalog } = profile();
    expect(profileIssue(draft, catalog)).toBeNull();
    expect(saveProfile(draft)).toMatchObject({ op: 'save', profile: { modelId: null } });
    expect(profileIssue({ ...draft, modelId: 'removed' }, catalog)?.message).toContain('指定的模型已移除');
  });

  it('不能以独立模式绕开引擎授权和单引擎约束', () => {
    const { draft, plugin, catalog } = profile();
    plugin.grants = [];
    expect(profileIssue(draft, catalog)?.message).toContain('已失效');
    plugin.grants = ['hook:agentEngine'];
    const second = independent('demo.other');
    catalog.plugins.push(second);
    draft.plugins.push({ id: second.manifest.id, revision: second.revision, name: '另一个引擎' });
    expect(profileIssue(draft, catalog)?.message).toContain('请只选择其中一个');
  });
});
