import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import Button from '@/components/ui/Button';
import { getErrorMessage } from '@/lib/errors';
import { choosePlugin, type InstalledPlugin, type PluginPreview } from '@/lib/localPlugins';
import {
  inspectPluginReload, pluginDiagnostics, reloadPlugin, runtimeFeatureLabel, runtimeLabel, type PluginDiagnostics, type PluginTarget,
} from '@/lib/pluginRuntime';
import { formatSize } from '@/lib/sftp-helpers';
import type { PluginControls } from './PluginDialog';
import { PluginJobs } from './PluginJobs';
import { uiPlatforms } from './pluginUiPermissions';
import { usePluginReport } from './usePluginReport';
import { usePluginRequest } from './usePluginRequest';

interface Props extends Pick<PluginControls, 'Sheet'> {
  plugin: InstalledPlugin;
  incomplete: boolean;
  platform: string;
  keepAlive: boolean;
  open: boolean;
  onClose: () => void;
  onConflict: (message: string) => void;
  onReplace: (path: string, preview: PluginPreview) => void;
  onChanged: (id: string, next: InstalledPlugin, message: string) => void;
}

function Capabilities({ report }: { report: PluginDiagnostics }) {
  const { catalog, compatible, issue } = report;
  const { limits, externalCode, modules, eventDispatch, around, resources } = catalog;
  const { network, credentials, responseHeaders } = resources ?? {};
  return (
    <section aria-label="本机能力" className="space-y-1 text-meta text-fg-secondary">
      <p>
        <span className={compatible ? 'font-medium text-fg' : 'text-red-500'}>
          {compatible ? '与本机兼容' : '与本机不兼容'}
        </span>
        {' · '}{uiPlatforms([catalog.platform])} · Marcel {catalog.appVersion} · 插件接口 {catalog.apiVersion}
      </p>
      {issue && <p className="text-amber-500">{issue}</p>}
      <details>
        <summary className="focus-ring cursor-pointer py-1 text-body text-fg">查看本机能力和限制</summary>
        <div className="select-text space-y-2 py-1">
          <p>以下是本机支持的能力。插件实际获得的权限请在「管理」中查看。</p>
          <p>运行环境 {catalog.runtimes.map(runtimeLabel).join('、')}</p>
          {!!catalog.runtimeFeatures?.length && (
            <p>可用功能 {catalog.runtimeFeatures.map(runtimeFeatureLabel).join('、')}</p>
          )}
          <p>
            最多同时运行 {limits.executionSlots} 个实例 · 单实例 WASM 线性内存 {formatSize(limits.wasmLinearMemoryBytes)}
          </p>
          <p>
            JavaScript 堆内存 {formatSize(limits.jsHeapBytes)} · 调用栈 {formatSize(limits.jsStackBytes)} · 导入链最多 {limits.jsImportDepth} 层
          </p>
          <p>
            插件包 {formatSize(limits.maxPackageBytes)} · 清单 {formatSize(limits.maxManifestBytes)}
            {' · '}缓冲区 {formatSize(limits.maxBufferBytes)}
            {' · '}工作文件 {formatSize(limits.maxFileBytes)}
          </p>
          {externalCode && <p>外部代码 {externalCode.entry} · {externalCode.engine} · 必需权限 {externalCode.requiredPermission}</p>}
          {modules && <p>协作查询 {modules.step} · 仅返回本次获准且可用的服务版本和事件监听数。</p>}
          {!!eventDispatch?.length && <p>扩展点处理方式 {eventDispatch.join('、')}</p>}
          {around && (
            <p>环绕调用 {around.step} · 原服务 {around.servicePermission} · 发起方 {around.publisherPermission} · 处理方 {around.responderPermission}</p>
          )}
          {network && (
            <>
              <p>按需联网 {network.step} · {network.permission} 只允许申请，首次访问每个来源和请求方法时另行确认。</p>
              <p>按需模型渠道 {network.modelRoute} · 必需权限 {network.modelRequires.join('、')}，不使用固定路由。</p>
            </>
          )}
          {responseHeaders && (
            <p>
              读取响应头 {responseHeaders.permission} · 须同时声明 {responseHeaders.requiresResource} 资源并授权 {responseHeaders.requires.join('、')}。
              {responseHeaders.explicitNames && <>在 {responseHeaders.step} 步骤的 {responseHeaders.field} 中逐项指定头名。</>}
              {!responseHeaders.modelRequest && '模型最终请求不支持。'}
            </p>
          )}
          {credentials && (
            <p>
              自管凭据 credentials · {credentials.step} 步骤需授权 {credentials.permission}。
              默认范围 {credentials.defaultScope}；使用 {credentials.accountScope} 范围还须选中账号并授权 {credentials.accountRequires.join('、')}。
            </p>
          )}
          <p>权限类别 {catalog.permissions.join('、')}</p>
          <p>服务 {catalog.providers.join('、')}</p>
          <p>事件 {catalog.hooks.join('、')}</p>
          <p>仅限对话组合 {catalog.profileOnlyHooks.join('、')}</p>
          <p>本机自动化 {catalog.automationEvents.join('、')}</p>
          <p>长任务 {catalog.jobs.permission} · 需要 {catalog.jobs.requires.join('、')}</p>
          {catalog.jobs.service && <p>后台服务 {catalog.jobs.service.start.join('、')} · 托管连接使用路由 {catalog.jobs.service.route}，需授权 {catalog.jobs.service.routePermission}</p>}
          {catalog.uiComponents && <p>组件 {catalog.uiComponents.slot} · {catalog.uiComponents.import} · {catalog.uiComponents.export}</p>}
          <p>模型鉴权 {catalog.modelAuth.join('、')} · 响应格式 {catalog.modelStreamFormats.join('、')}</p>
          {([
            ['界面位置', catalog.uiSlots], ['应用操作', catalog.hostOperations],
            ['界面状态', catalog.uiAssets.states], ['图标', catalog.uiAssets.icons],
          ] as const).map(([title, items]) => (
            <details key={title}>
              <summary className="focus-ring cursor-pointer py-1 text-fg">{title} · {Object.keys(items).length}</summary>
              <ul className="space-y-1">
                {Object.entries(items).map(([id, item]) => (
                  <li key={id}>{typeof item === 'string' ? item : item.label} · <code>{id}</code></li>
                ))}
              </ul>
            </details>
          ))}
        </div>
      </details>
    </section>
  );
}

function RuntimeReports({ target, plugin, open, incomplete, onConflict, children }: Pick<Props,
  'plugin' | 'open' | 'incomplete' | 'onConflict'
> & { target: PluginTarget; children: ReactNode }) {
  const { data, busy, error, load } = usePluginReport(target, open, pluginDiagnostics, onConflict);
  const [clear, setClear] = useState(false);
  const available = !data || (data.compatible && !data.issue);
  return (
    <>
      {error && <p role="alert" className="text-meta text-red-500">{error}</p>}
      {data && <Capabilities report={data} />}
      {available && children}
      {available && <PluginJobs target={target} plugin={plugin} open={open} incomplete={incomplete} onConflict={onConflict} />}
      <section aria-label="运行记录" className="space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="text-body font-medium text-fg">运行记录</h3>
          <div className="flex flex-wrap gap-2">
            {!!data?.records.length && !clear && (
              <Button size="sm" className="hit-area" variant="ghost" disabled={busy} onClick={() => setClear(true)}>
                清空记录
              </Button>
            )}
            <Button size="sm" className="hit-area" variant="secondary" loading={busy} onClick={() => void load()}>
              刷新诊断
            </Button>
          </div>
        </div>
        {clear && (
          <div className="flex flex-wrap items-center justify-end gap-2 rounded-lg bg-fill-soft p-2">
            <p className="mr-auto text-meta text-fg">清空此插件的运行记录？任务和进度会保留。</p>
            <Button size="sm" className="hit-area" variant="secondary" onClick={() => setClear(false)}>取消</Button>
            <Button size="sm" className="hit-area" variant="danger" disabled={busy} onClick={() => {
              setClear(false);
              void load((plugin) => pluginDiagnostics(plugin, true));
            }}>确认清空</Button>
          </div>
        )}
        <p className="text-meta text-fg-secondary">
          仅在本次应用运行期间保留，不含输入、输出和错误原文。耗时包含排队和服务等待时间。
          峰值为运行中采样的 WASM 线性内存或脚本堆估值，不含宿主开销。
        </p>
        {data?.records.some(({ outcome }) => outcome === '已返回') && (
          <p className="text-meta text-fg-secondary">
            长任务按步骤记录。「已返回」表示插件已交回结果，后续校验或任务仍可能失败。
          </p>
        )}
        {data && !data.records.length && <p role="status" className="text-meta text-fg-secondary">暂无运行记录</p>}
        <ol className="divide-y divide-edge-subtle text-meta tabular-nums text-fg-secondary">
          {data?.records.map(({ at, kind, outcome, elapsedMs, peakBytes }, index) => (
            <li key={`${at}-${index}`} className="space-y-1 py-2">
              <div className="flex flex-wrap justify-between gap-1">
                <span className="text-body text-fg">{kind} · {outcome}</span>
                <span>{new Date(at).toLocaleString()}</span>
              </div>
              <p>耗时 {elapsedMs} ms · 峰值内存 {peakBytes == null ? '未采集' : formatSize(peakBytes)}</p>
            </li>
          ))}
        </ol>
      </section>
    </>
  );
}

export function PluginRuntimeDialog({
  plugin, Sheet, platform, keepAlive, open, incomplete, onClose, onChanged, onReplace, onConflict,
}: Props) {
  const { manifest, revision } = plugin;
  const target = useMemo(() => ({ id: manifest.id, revision }), [manifest.id, revision]);
  const enabled = plugin.enabled && !plugin.problem && !plugin.needsRegrant;
  const request = usePluginRequest(onConflict, open);
  const lifetime = useRef<AbortController | null>(null);
  const [picking, setPicking] = useState(false);
  const [error, setError] = useState('');
  const [reloadPath, setReloadPath] = useState<string | null>(null);

  useEffect(() => {
    if (!open) {
      setReloadPath(null);
      return;
    }
    const token = new AbortController();
    lifetime.current = token;
    return () => token.abort();
  }, [open]);

  async function pick() {
    const token = lifetime.current;
    if (!token || token.signal.aborted) return;
    request.clear();
    setError('');
    setPicking(true);
    try {
      const path = await choosePlugin(platform === 'android' || platform === 'ios', keepAlive);
      if (!path || token.signal.aborted) return;
      void request.run((id) => inspectPluginReload(plugin, path, id), (preview) => {
        if (preview.digest === plugin.digest) setReloadPath(path);
        else onReplace(path, preview);
      });
    } catch (err) {
      if (!token.signal.aborted) setError(getErrorMessage(err));
    } finally {
      if (!token.signal.aborted) setPicking(false);
    }
  }

  const title = reloadPath ? '确认热重载' : enabled && manifest.services?.jobs?.length ? '任务与诊断' : '运行诊断';
  return (
    <Sheet open={open} title={title} onClose={() => onClose()} dismissible={!request.busy}>
      <div className="space-y-3 px-4 pb-4 wrap-anywhere">
        <header className="space-y-1">
          <h3 className="text-title text-fg"><bdi>{manifest.name}</bdi></h3>
          <p className="text-meta text-fg-secondary">{manifest.id} · {manifest.version} · {runtimeLabel(manifest.runtime)}</p>
        </header>
        {error && <p role="alert" className="text-meta text-red-500">{error}</p>}
        {request.feedback && <p role={request.feedback.error ? 'alert' : 'status'}
          className={request.feedback.error ? 'text-meta text-red-500' : 'text-meta text-fg-secondary'}>
          {request.feedback.message}
        </p>}
        {request.busy && (
          <div className="flex items-center justify-between gap-2">
            <p role="status" className="text-meta text-fg-secondary">{reloadPath ? '正在重载插件…' : '正在检查插件包…'}</p>
            <Button size="sm" className="hit-area" variant="secondary" disabled={request.cancelling} onClick={request.cancel}>
              {request.cancelling ? '正在取消…' : '取消操作'}
            </Button>
          </div>
        )}
        <fieldset className="min-w-0 space-y-4" disabled={!open || picking || request.busy}>
          {reloadPath ? (
            <>
              <p className="text-body text-fg">所选文件与已安装的插件包相同。重载后会保留账号、数据、动态能力和授权。</p>
              <p className="select-text font-mono text-meta text-fg-secondary">SHA-256 {plugin.digest}</p>
              <p className="text-meta text-amber-500">
                将停止正在运行的请求并重置插件实例。
                {!!manifest.services?.jobs?.length && '此插件的长任务和已保存的进度也会被清除。'}
                已发出的请求无法撤回。
              </p>
              <div className="flex flex-wrap justify-end gap-2">
                <Button variant="secondary" className="hit-area" onClick={() => { request.clear(); setReloadPath(null); }}>
                  取消
                </Button>
                <Button className="hit-area" onClick={() => void request.run(
                  (id) => reloadPlugin(plugin, reloadPath, id),
                  (next) => onChanged(manifest.id, next, manifest.name + ' 已热重载'),
                )}>确认重载</Button>
              </div>
            </>
          ) : (
            <RuntimeReports target={target} plugin={plugin} open={open} incomplete={incomplete} onConflict={onConflict}>
              {enabled && manifest.imported ? (
                <p className="text-meta text-fg-secondary">
                  要更新此插件，请在「<bdi>{manifest.imported.adapterName}</bdi>」点「兼容导入」，使用
                  <bdi>{manifest.imported.format}</bdi> 格式重新选择原始文件。
                </p>
              ) : enabled && (
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <p className="min-w-0 flex-1 basis-36 text-meta text-fg-secondary">
                    手选本机插件包，核对后生效，无需重启。文件有变化时需要重新确认权限。若新包支持迁移，可单独选择是否迁移旧版数据。
                  </p>
                  <Button size="sm" variant="secondary" className="hit-area" loading={picking} onClick={pick}>
                    从文件热重载
                  </Button>
                </div>
              )}
            </RuntimeReports>
          )}
        </fieldset>
      </div>
    </Sheet>
  );
}
