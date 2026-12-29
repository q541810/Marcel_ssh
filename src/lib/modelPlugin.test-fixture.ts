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
