import { describe, expect, it } from 'vitest';
import {
  pluginPermissionIssue, pluginResourceIssue, supportsPluginGrant, supportsPluginResource,
  type PluginManifest, type Services,
} from './localPlugins';
import { modelPlugin } from './modelPlugin.test-fixture';
import type { PluginResource } from './pluginResources';

function fixture(services: Partial<Services>, required: string[], optional: string[] = []): PluginManifest {
  return {
    ...modelPlugin().manifest, api: '^2.16', modelProvider: null,
    services: { settings: [], routes: [], ...services }, permissions: { required, optional },
  };
}

const network = 'network.request';
const credentials = 'credentials.local';
const headers = 'network.responseHeaders';
const engine = 'hook:agentEngine';
const results = 'engine.toolResults';
const hooks = [{ event: 'agentEngine' as const, op: 1 }];

describe('资源与权限一一对应', () => {
  const valid: [PluginResource[], string[]][] = [
    [[], []], [['network'], [network]], [['credentials'], [credentials]],
    [['network', 'credentials'], [network, credentials]], [['responseHeaders', 'network'], [headers, network]],
    [['credentials', 'network', 'responseHeaders'], [credentials, network, headers]],
  ];
  it.each(valid)('资源顺序不影响必需或可选授权：%j', (resources, keys) => {
    for (const order of [resources, [...resources].reverse()]) {
      for (const manifest of [fixture({ resources: order }, keys), fixture({ resources: order }, [], keys)]) {
        expect(pluginPermissionIssue(manifest)).toBeNull();
        for (const permission of [network, credentials, headers]) {
          expect(supportsPluginResource(manifest, permission)).toBe(keys.includes(permission));
        }
      }
      for (const omission of keys) {
        expect(pluginResourceIssue(fixture({ resources: order }, keys.filter((key) => key !== omission)))).toContain(omission);
      }
    }
  });

  it.each([
    ['responseHeaders'], ['responseHeaders', 'credentials'], ['network', 'network'],
    ['network', 'responseHeaders', 'responseHeaders'], ['credentials', 'credentials'], ['network', 'unknown'],
  ].map((resources) => ({ resources })))('拒绝缺少联网、重复或未知资源：$resources', ({ resources }) => {
    const manifest = fixture({ resources: resources as PluginResource[] }, [], [network, headers, credentials]);
    expect(pluginResourceIssue(manifest)).toBeTruthy();
    expect(supportsPluginResource(manifest, network)).toBe(false);
  });

  it.each([credentials, headers, results, 'invoke:task.context', 'invoke:objects.current'])('只有预留的 %s 不构成授权', (id) => {
    const services: Partial<Services> = { resources: ['network'], hooks };
    const manifest = fixture(services, [engine, network], [id]);
    expect(pluginPermissionIssue(manifest)).toBeNull();
    expect(supportsPluginGrant(manifest, id, [engine, network, id])).toBe(false);
    expect(pluginPermissionIssue(fixture(services, [engine, network, id]))).toBeTruthy();
  });
});

describe('引擎和对话操作须有对应声明', () => {
  it('允许独立引擎不申请正文和工具结果，不因工具列表自动启用独立模式', () => {
    expect(pluginPermissionIssue(fixture({ hooks, independentEngine: true }, [], [engine]))).toBeNull();
    const manifest = fixture({ hooks, engineTools: ['mcp__local__index', 'plugin:demo.tool:find', 'job_list'] }, [engine, results]);
    expect(pluginPermissionIssue(manifest)).toBeNull();
    expect(supportsPluginGrant(manifest, results, [results])).toBe(false);
    expect(supportsPluginGrant(manifest, results, [engine, results])).toBe(true);
  });

  it('独立引擎和工具列表都不能借用未声明的钩子或权限', () => {
    expect(pluginPermissionIssue(fixture({ independentEngine: true }, [], [engine]))).toContain('agentEngine');
    expect(pluginPermissionIssue(fixture({ hooks, independentEngine: true }, []))).toContain('agentEngine');
    expect(pluginPermissionIssue(fixture({ engineTools: ['job_list'] }, [engine, results]))).toContain('agentEngine');
    expect(pluginPermissionIssue(fixture({ hooks, engineTools: ['job_list'] }, [engine]))).toContain(results);
  });

  it.each(['*', 'job_*', 'plugin:demo:*', 'plugin::lookup', 'plugin:demo:lookup:extra', 'bad name', '', 'job_list'])(
    '拒绝不明确或重复的工具名 %j', (name) => {
      const manifest = fixture({ hooks, engineTools: ['job_list', name] }, [engine, results]);
      expect(pluginPermissionIssue(manifest)).toContain('engineTools');
      expect(supportsPluginGrant(manifest, results, [engine, results])).toBe(false);
    },
  );

  it('主动申请不能借用界面权限、通配符、重复或其他操作的权限', () => {
    for (const id of ['host:objects.open', 'invoke:*', 'invoke:objects.current']) {
      expect(pluginPermissionIssue(fixture({ hostOperations: ['objects.open'] }, [], [id]))).toContain('hostOperations');
    }
    expect(pluginPermissionIssue(fixture({ hostOperations: ['objects.open', 'objects.open'] }, ['invoke:objects.open']))).toBeTruthy();
  });
});
