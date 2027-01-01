import { useEffect, useMemo, useRef, useState } from 'react';
import Button from '@/components/ui/Button';
import {
  activePluginAccount, grantedRoutes, jobPermission, jobWaitDescription, jobWaitLabels, notifyPluginUiAction, pluginAccountIssue,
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
const active = (job: PluginJob) => running(job) || job.listening || job.otherListener || job.suspended;
const pollJobs = (items: PluginJob[]) => items.some(active);

function stateLabel(record: PluginJob, service: boolean) {
  if (service && record.status === 'cancelled') return '已停止';
  if (record.suspended) return '服务已挂起';
  if (!record.waitFor || record.status !== 'paused') return states[record.status];
  if (record.waitFor === 'input' || record.listening) return `等待${jobWaitLabels[record.waitFor]}`;
  if (record.otherListener) return '本窗口未监听';
  return '等待已暂停';
}

function jobActions(record?: PluginJob): JobAction[] {
  if (!record) return ['start'];
  if (record.listening) return ['pause', 'cancel'];
  if (record.suspended) return ['resume', 'pause', 'cancel'];
  if (record.otherListener) return ['resume', 'pause', 'cancel'];
  switch (record.status) {
    case 'running': return ['pause', 'cancel'];
    case 'pausing': return ['cancel'];
    case 'completed':
    case 'cancelled': return ['start', 'clear'];
    default: return ['resume', 'cancel', 'clear'];
  }
}

function actionLabel(action: JobAction, job: JobSpec, record?: PluginJob) {
  if (job.service && action === 'cancel') return '停止服务';
  if (record?.suspended && action === 'pause') return '保持暂停';
  if ((record?.listening || record?.otherListener) && action === 'pause') return '暂停等待';
  if (record?.otherListener && action === 'resume') return '接管等待';
  if (record?.waitFor && action === 'resume') {
    return record.waitFor === 'input' ? '提交并继续' : '恢复等待';
  }
  return actions[action];
}

function confirmation(action: JobAction, job: JobSpec, record?: PluginJob) {
  if (job.service && action === 'cancel') return '停止后清除进度，不会自动重启。已发送的请求无法撤回。';
  if (record?.otherListener && action === 'resume') return '接管后只在本窗口等待下一次事件，原窗口不再继续此任务。';
  if (record?.otherListener && action === 'pause') return '暂停后，其他窗口也不会自动继续此任务。';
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

function JobControls({ job, record, disabled, incomplete, change }: {
  job: JobSpec; record?: PluginJob; disabled: boolean; incomplete: boolean;
  change: (action: JobAction, input?: string) => void;
}) {
  const [pending, setPending] = useState<JobAction | null>(null);
  const [text, setText] = useState('');
  const writing = record?.waitFor === 'input';
  const canResume = !incomplete && (!writing || !!text.trim());

  function submit(action: JobAction) {
    setPending(null);
    change(action, action === 'resume' && writing ? text : undefined);
  }

  return (
    <fieldset disabled={disabled} className="min-w-0 space-y-2">
      {job.service || (job.waitFor?.length && jobActions(record).includes('start')) ? (
        <p className="text-meta text-fg-secondary">{jobWaitDescription(job)}</p>
      ) : null}
      {writing && (
        <label className="block space-y-1 text-meta text-fg-secondary">
          <span>提交给本次任务的文字可能被插件保存或发送给已授权的服务，请勿输入密钥。</span>
          <textarea
            aria-label={`继续${job.name}的输入`} rows={2} className="field w-full resize-y px-3 py-2 text-body"
            autoComplete="off" spellCheck={false} readOnly={!!pending}
            value={text} onChange={(event) => setText(event.currentTarget.value)}
          />
        </label>
      )}
      {record?.waitFor && record.waitFor !== 'input' && (
        <p className="text-meta text-fg-secondary">
          {record.suspended
            ? '请检查前台状态、网络和账号。选择「保持暂停」可阻止服务自行恢复。'
            : record.listening
            ? job.service ? '离开设置后仍在等待。' : '离开设置后仍在等待，应用重启后需手动恢复。'
            : record.otherListener
              ? '其他窗口可能仍在等待并自动继续此任务。若原窗口已关闭，请接管等待。'
              : `恢复后等待下一次${jobWaitLabels[record.waitFor]}，不会补跑错过的事件。`}
        </p>
      )}
      {pending && <p className="text-meta text-amber-500">{confirmation(pending, job, record)}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        {pending ? (
          <>
            <Button size="sm" variant="secondary" className="hit-area" onClick={() => setPending(null)}>
              返回
            </Button>
            <Button
              size="sm" variant={pending === 'resume' ? 'primary' : 'danger'}
              className="hit-area" disabled={!canResume && pending === 'resume'}
              onClick={() => submit(pending)}
            >
              确认{actionLabel(pending, job, record)}
            </Button>
          </>
        ) : jobActions(record).map((action) => (
          <Button
            key={action} size="sm" className="hit-area"
            variant={action === 'clear' ? 'ghost' : writing && action === 'resume' ? 'primary' : 'secondary'}
            disabled={(action === 'start' && incomplete) || (action === 'resume' && !canResume)}
            onClick={() => {
              if (record && confirmation(action, job, record)) setPending(action);
              else submit(action);
            }}
          >
            {actionLabel(action, job, record)}
          </Button>
        ))}
      </div>
    </fieldset>
  );
}

export function PluginJobs({ plugin, target, incomplete, open, onConflict }: Props) {
  const jobs = plugin.manifest.services?.jobs ?? [];
  const grants = new Set(plugin.grants);
  const authorized = (job: JobSpec) => grants.has(STORAGE_LOCAL) && grants.has(jobPermission(job)) &&
    (!job.service?.route || grants.has(`network:${job.service.route}`));
  const hasAccess = jobs.some(authorized);
  const enabled = plugin.enabled && !plugin.problem && !plugin.needsRegrant && !!plugin.services;
  const { data, error, busy, load } = usePluginReport(
    target, open && enabled && hasAccess, listPluginJobs, onConflict, pollJobs,
  );
  const records = useMemo(() => new Map(data?.map((job) => [job.jobId, job])), [data]);
  const previous = useRef<PluginJob[] | null>(null);
  // 网络调用可能令账号失效。只更新对应插件的服务摘要，不随每次进度查询重读插件库。
  useEffect(() => {
    if (!data) return;
    const before = previous.current;
    const settled = before?.some((job) => {
      const next = records.get(job.jobId);
      return active(job) && (!next || next.attempt !== job.attempt || !active(next));
    });
    if (before && (!!before.length !== !!data.length || settled)) notifyPluginUiAction(target);
    previous.current = data;
  }, [data, records, target]);

  if (!jobs.length || !enabled) return null;
  const routes = grantedRoutes(plugin.manifest, plugin.grants);
  const account = activePluginAccount(plugin);
  const issue = pluginAccountIssue(plugin);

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
          const needsAccount = !!issue && routes.some((route) => route.id === job.service?.route && route.useAccount);
          return (
            <li key={job.id} className="space-y-2 py-2">
              <div className="flex flex-wrap items-center justify-between gap-1">
                <span className="text-body font-medium text-fg">
                  <bdi>{job.name}</bdi> <bdi className="text-meta font-normal text-fg-secondary">{job.id}</bdi>
                </span>
                {allowed && data && (
                  <span role="status" className="text-meta text-fg-secondary tabular-nums">
                    {needsAccount ? (account?.needsLogin ? '需重新登录' : '需要可用账号')
                      : record ? stateLabel(record, !!job.service) : '尚未启动'}
                    {record?.progress != null && ` · ${record.progress}%`}
                  </span>
                )}
              </div>
              {!allowed ? (
                <p className="text-meta text-fg-secondary">{job.service
                  ? '请在「管理」中允许本机存储、这项后台服务及所需网络权限。'
                  : '请在「管理」中允许本机存储和这项长任务。'}</p>
              ) : data && (
                <>
                  {record && (
                    <p className="text-meta text-fg-secondary">上次更新 {new Date(record.updatedAt).toLocaleString()}</p>
                  )}
                  {record?.progress != null && running(record) && (
                    <progress className="block h-1.5 w-full accent-indigo-500" aria-label={job.name} max={100} value={record.progress} />
                  )}
                  {/* 修订、运行或状态变化时一起丢弃旧确认和未提交输入。 */}
                  {open && <JobControls
                    key={JSON.stringify([target.revision, record?.attempt, record?.status, record?.waitFor, record?.listening, record?.otherListener, record?.suspended, needsAccount])}
                    job={job} record={record} disabled={busy || !!error} incomplete={incomplete || needsAccount}
                    change={(action, input) => void load((item) =>
                      changePluginJob(item, job.id, record?.attempt ?? null, action, input))}
                  />}
                </>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
