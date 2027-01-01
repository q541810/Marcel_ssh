import { useEffect, useMemo, useRef, useState } from 'react';
import Button from '@/components/ui/Button';
import {
  activePluginAccount, grantedRoutes, jobPermission, notifyPluginUiAction, pluginAccountIssue,
  STORAGE_LOCAL, type InstalledPlugin, type JobSpec,
} from '@/lib/localPlugins';
import {
  changePluginJob, listPluginJobs, type JobAction, type PluginJob, type PluginTarget,
} from '@/lib/pluginRuntime';
import { usePluginReport } from './usePluginReport';
import { RouteDisclosure } from './PluginModelDisclosure';

const states: Record<PluginJob['status'], string> = {
  running: '运行中', pausing: '当前步骤结束后暂停', paused: '已暂停', interrupted: '已中断',
  failed: '运行失败', completed: '已完成', cancelled: '已取消',
};

const actions: Record<JobAction, string> = {
  start: '启动', pause: '暂停', resume: '恢复', cancel: '取消任务', clear: '清除记录',
};

const running = ({ status }: PluginJob) => status === 'running' || status === 'pausing';
const pollJobs = (items: PluginJob[]) => items.some(running);

function jobActions(record?: PluginJob): JobAction[] {
  if (!record) return ['start'];
  switch (record.status) {
    case 'running': return ['pause', 'cancel'];
    case 'pausing': return ['cancel'];
    case 'completed':
    case 'cancelled': return ['start', 'clear'];
    default: return ['resume', 'cancel', 'clear'];
  }
}

function confirmation(action: JobAction, record?: PluginJob) {
  if (action === 'cancel') return '取消后无法从当前进度恢复。已发送的请求和已完成的写入无法撤回。';
  if (action === 'clear') return '将删除这次运行的记录和进度，无法恢复。';
  if (action === 'resume' && (record?.status === 'interrupted' || record?.status === 'failed')) {
    return '上一次外部操作可能已完成。恢复可能重复执行或扣费，请先核对服务方的处理结果。';
  }
  return null;
}

interface Props {
  plugin: InstalledPlugin;
  target: PluginTarget;
  incomplete: boolean;
  open: boolean;
  onConflict: (message: string) => void;
}

export function PluginJobs({ plugin, target, incomplete, open, onConflict }: Props) {
  const jobs = plugin.manifest.services?.jobs ?? [];
  const grants = new Set(plugin.grants);
  const authorized = (job: JobSpec) => grants.has(STORAGE_LOCAL) && grants.has(jobPermission(job));
  const hasAccess = jobs.some(authorized);
  const enabled = plugin.enabled && !plugin.problem && !plugin.needsRegrant && !!plugin.services;
  const { data, error, busy, load } = usePluginReport(
    target, open && enabled && hasAccess, listPluginJobs, onConflict, pollJobs,
  );
  const records = useMemo(() => new Map(data?.map((job) => [job.jobId, job])), [data]);
  const [confirm, setConfirm] = useState<{ id: string; record: PluginJob; action: JobAction } | null>(null);
  const previous = useRef<PluginJob[] | null>(null);
  // 网络调用可能令账号失效。只更新对应插件的服务摘要，不随每次进度查询重读插件库。
  useEffect(() => {
    if (!data) return;
    const before = previous.current;
    const settled = before?.some((job) => {
      const next = records.get(job.jobId);
      return running(job) && (!next || next.attempt !== job.attempt || !running(next));
    });
    if (before && (!!before.length !== !!data.length || settled)) notifyPluginUiAction(target);
    previous.current = data;
  }, [data, records, target]);

  if (!jobs.length || !enabled) return null;
  const routes = grantedRoutes(plugin.manifest, plugin.grants);
  const account = activePluginAccount(plugin);
  const issue = pluginAccountIssue(plugin);
  function change(id: string, action: JobAction, record?: PluginJob) {
    setConfirm(null);
    void load((plugin) => changePluginJob(plugin, id, record?.attempt ?? null, action));
  }

  return (
    <section aria-label="本机长任务" className="space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-body font-medium text-fg">本机长任务</h3>
        {hasAccess && (
          <Button size="sm" variant="ghost" className="hit-area" loading={busy} onClick={() => void load()}>
            刷新任务
          </Button>
        )}
      </div>
      <p className="text-meta text-fg-secondary">
        离开设置后任务会继续，调用已授权的服务可能产生费用。应用退出或手机休眠后，请回来核对进度。
        更改插件权限、账号或设置后，原任务和进度会被清除。
      </p>
      {hasAccess && issue && <p className="text-meta text-amber-500">{issue}。需要账号的步骤可能失败。</p>}
      {hasAccess && (!!routes.length || account) && (
        <details className="space-y-2 text-meta text-fg-secondary">
          <summary className="focus-ring cursor-pointer py-1">
            {account && <>当前账号 <bdi>{account.label}</bdi> · </>}查看已授权的服务
          </summary>
          {routes.map((route) => <RouteDisclosure key={route.id} route={route} />)}
          {!routes.length && <p>尚未授权网络服务。</p>}
        </details>
      )}
      {incomplete && <p className="text-meta text-amber-500">请先在「插件协作」选齐必需的提供方，再启动或恢复。</p>}
      {error && <p role="alert" className="text-meta text-red-500">{error} 请刷新任务。</p>}
      <ul className="divide-y divide-edge-subtle">
        {jobs.map((job) => {
          const record = records.get(job.id);
          const allowed = authorized(job);
          // 再次刷新后，只能确认同一次、同一状态的操作，不能把旧确认套到新任务。
          const pending = record && confirm?.id === job.id && confirm.record.attempt === record.attempt &&
            confirm.record.status === record.status ? confirm.action : null;
          return (
            <li key={job.id} className="space-y-2 py-2">
              <div className="flex flex-wrap items-center justify-between gap-1">
                <span className="text-body font-medium text-fg">
                  <bdi>{job.name}</bdi> <bdi className="text-meta font-normal text-fg-secondary">{job.id}</bdi>
                </span>
                {allowed && data && (
                  <span role="status" className="text-meta text-fg-secondary tabular-nums">
                    {record ? states[record.status] : '尚未启动'}
                    {record?.progress != null && ` · ${record.progress}%`}
                  </span>
                )}
              </div>
              {!allowed ? (
                <p className="text-meta text-fg-secondary">请在「管理」中允许本机存储和这项长任务。</p>
              ) : data && (
                <>
                  {record && (
                    <p className="text-meta text-fg-secondary">上次更新 {new Date(record.updatedAt).toLocaleString()}</p>
                  )}
                  {record?.progress != null && running(record) && (
                    <progress className="block h-1.5 w-full accent-indigo-500" aria-label={job.name} max={100} value={record.progress} />
                  )}
                  <fieldset disabled={busy || !!error} className="min-w-0 space-y-2">
                    {pending && <p className="text-meta text-amber-500">{confirmation(pending, record)}</p>}
                    <div className="flex flex-wrap justify-end gap-2">
                      {pending ? (
                        <>
                          <Button size="sm" variant="secondary" className="hit-area" onClick={() => setConfirm(null)}>
                            返回
                          </Button>
                          <Button
                            size="sm" variant={pending === 'resume' ? 'primary' : 'danger'}
                            className="hit-area" disabled={incomplete && pending === 'resume'}
                            onClick={() => change(job.id, pending, record)}
                          >
                            确认{actions[pending]}
                          </Button>
                        </>
                      ) : jobActions(record).map((action) => (
                        <Button
                          key={action} size="sm" className="hit-area"
                          variant={action === 'clear' ? 'ghost' : 'secondary'}
                          disabled={incomplete && (action === 'start' || action === 'resume')}
                          onClick={() => {
                            if (record && confirmation(action, record)) setConfirm({ id: job.id, record, action });
                            else change(job.id, action, record);
                          }}
                        >
                          {actions[action]}
                        </Button>
                      ))}
                    </div>
                  </fieldset>
                </>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
