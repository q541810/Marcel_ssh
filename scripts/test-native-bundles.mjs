import assert from 'node:assert/strict';
import { log } from 'node:console';
import { env } from 'node:process';
import { build } from 'vite';

// 只在内存中构建，避免覆盖正在打包的 dist。检查产物才能发现已移除页面留下的 Worker / WASM。
delete env.TAURI_DEBUG;
for (const platform of ['windows', 'android']) {
  env.TAURI_ENV_PLATFORM = platform;
  const { output } = await build({ logLevel: 'error', build: { write: false } });
  const mobile = platform === 'android';
  const modules = output.flatMap((item) => (item.type === 'chunk' ? item.moduleIds : []));
  const hasModule = (path) => modules.some((id) => id.endsWith('/src/' + path));
  const names = output.map((item) => item.fileName);
  assert.equal(hasModule('App.tsx'), !mobile, platform + ' 桌面入口');
  assert.equal(hasModule('mobile/App.tsx'), mobile, platform + ' 手机入口');
  assert.ok(hasModule('components/settings/PluginSection.tsx'), platform + ' 缺少本机插件入口');
  assert.ok(hasModule('lib/localPlugins.ts'), platform + ' 缺少本机插件调用');
  assert.ok(hasModule('components/plugins/PluginUiProvider.tsx'), platform + ' 缺少界面扩展管理器');
  assert.ok(hasModule('components/plugins/PluginWebPage.tsx'), platform + ' 缺少插件自定义页面');
  assert.equal(hasModule('components/plugins/DesktopPluginShell.tsx'), !mobile, platform + ' 桌面插件页面外壳');
  assert.equal(hasModule('components/plugins/DesktopPluginFloat.tsx'), !mobile, platform + ' 桌面插件浮动入口');
  assert.equal(hasModule('mobile/MobilePluginShell.tsx'), mobile, platform + ' 手机插件页面外壳');
  assert.ok(names.some((name) => name.includes('pluginUiScript.worker')), platform + ' 缺少插件脚本运行线程');
  assert.ok(hasModule('components/agent/PluginApproval.tsx'), platform + ' 缺少插件审批');
  assert.ok(hasModule('components/agent/PluginArtifacts.tsx'), platform + ' 缺少插件附件展示');
  assert.ok(hasModule('components/settings/PluginArtifactManager.tsx'), platform + ' 缺少本机附件管理');
  assert.ok(hasModule('components/settings/PluginProviderPicker.tsx'), platform + ' 缺少插件服务选择');
  assert.ok(hasModule('stores/agentInputReceipt.ts'), platform + ' 缺少发送前检查回执');
  assert.ok(hasModule('lib/useModelPlugins.ts'), platform + ' 缺少模型插件状态');
  assert.ok(hasModule('components/settings/ChannelFields.tsx'), platform + ' 缺少模型渠道配置');
  assert.equal(hasModule('mobile/MobileQrScanner.tsx'), mobile, platform + ' 扫码页');
  assert.equal(names.some((name) => name.includes('qrReader.worker')), mobile, platform + ' 扫码线程');
  assert.equal(
    names.some((name) => name.endsWith('.wasm') && name.includes('zxing')),
    mobile,
    platform + ' 扫码解码器',
  );
  assert.ok(names.some((name) => /KaTeX_.*\.woff2$/.test(name)), platform + ' 缺少公式字体');
  assert.ok(!names.some((name) => /KaTeX_.*\.(woff|ttf)$/.test(name)), platform + ' 带有重复公式字体');
  log(platform + ' 平台入口、本机插件、扫码资源和公式字体检查通过');
}
