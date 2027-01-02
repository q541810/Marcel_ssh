import type { ReactNode } from 'react';
import Toggle from '@/components/ui/Toggle';
import {
  canShareFiles, dispatchModes, hasExchange, publishedPermission, subscribedPermission,
  type ExchangeDeclaration, type EventDispatch,
} from '@/lib/pluginExchange';
import { CATALOG_PUBLISH } from '@/lib/pluginCatalog';
import { CREDENTIALS_LOCAL, NETWORK_REQUEST, NETWORK_RESPONSE_HEADERS } from '@/lib/pluginResources';
import { routeCanSend, routeMayWrite } from '@/lib/pluginNetwork';
import { serviceLabels, type ServiceOperation } from '@/lib/pluginServices';
import { filterServiceGrants, serviceGrants } from '@/lib/pluginServiceGrants';
import { uiSharesChoices, uiStoreKeys, type UiContribution } from '@/lib/pluginUi';
import assets from '@/lib/pluginUiAssets.json';
import { formatPluginShortcut } from '@/lib/pluginUiShortcuts';
import {
  ACCOUNT_USE,
  ACCOUNT_QUOTA,
  AGENT_ENGINE_PERMISSION,
  automationLabels,
  automationPermission,
  CODE_EXECUTE,
  ENGINE_TOOL_RESULTS,
  engineTextAccess,
  FILES_READ,
  FILES_SHARE,
  FILES_WRITE,
  hasTaskEngine,
  hookPermission,
  importerFileTypes,
  importerPermission,
  jobPermission,
  jobWaitDescription,
  MODEL_NETWORK_ROUTE,
  MODEL_PROVIDER_PERMISSION,
  OUTPUT_SHARE,
  profileHookLabels,
  providerLabels,
  providerPermission,
  requestedOperation,
  routePermission,
  STORAGE_LOCAL,
  supportsPluginFiles,
  supportsPluginGrant,
  supportsPluginResource,
  toolProviderLabels,
  toolPermission,
  type HookEvent,
  type PluginManifest,
  type ProviderKind,
} from '@/lib/localPlugins';
import { PluginAccountDisclosure, PluginModelDisclosure, RouteDisclosure } from './PluginModelDisclosure';
import {
  uiActions, uiPlatforms, uiPosition, type pluginHostPermissions, type pluginUiPermissions,
} from './pluginUiPermissions';

const providerAccess: Record<ProviderKind, string> = {
  memory: '可向 Agent 提供记忆内容，处理查询和新增、修改、删除记忆的请求。内置记忆不会自动导入。',
  webSearch: '接收搜索词和结果数量，搜索结果会交给 Agent。',
  webFetch: '接收待访问的公开网址，包括网址中的查询参数。网页内容会交给 Agent。',
  imageGeneration: '接收绘图描述和尺寸。调用图片服务可能消耗额度或产生费用。',
  conversationTitle: '自动命名时，读取首条用户消息中可核对的正文，生成对话标题。',
  historySummary: '手动或自动压缩对话时，读取待压缩的用户和助手可见文字，生成摘要。',
  modelRouting: '手动发起对话时，读取候选编号、视觉能力、上下文窗口、当前编号及重试原因类别。切换候选模型前会请你确认。',
  historySearch: '读取搜索词、筛选范围内的会话标题和正文命中统计，可筛选或排序结果。包括未命中的标题，不含正文。获准联网时，这些信息可能发送到相应服务。',
  filePreview: '每次确认后，读取当前文本文件名和编辑器全文，生成只读预览。',
  fileEdit: '每次确认后，读取当前文本文件名和编辑器全文，建议替换草稿。保存时另行确认。',
  fileTransfer: '每次确认后，读取手选单文件的文件名和传输方向，可阻止传输或建议目标文件名。不读取文件内容。',
  notification: '开启提醒后，可静音或改写主任务的成功通知。只收到完成事件，不处理失败、安全、审批或提问通知。',
  taskPolicy: '打开任务与作业中心时，读取当前页的任务类型和状态，调整显示顺序。不读取任务内容，不能隐藏、取消、审批或执行任务。',
  'tool.search_files': '接收搜索内容、目录和搜索选项。',
  'tool.read_file': '接收文件路径、行号和读取选项。插件返回的文字不能作为远程文件原文。若要编辑或覆盖远程文件，请切回内置工具并启动新任务。',
  'tool.list_directory': '接收目录路径、分页和排序选项。',
  'tool.system_info': '接收模型要查询的系统信息类别。',
  'tool.connection_info': '仅接收查询请求，不提供当前连接的账号或地址。',
};

export function ProviderDisclosure({ kind, grants }: { kind: ProviderKind; grants?: string[] }) {
  return (
    <>
      {providerAccess[kind]}
      {kind in toolProviderLabels && (
        <>在主对话的非计划模式下代替内置工具，插件返回的文字会交给模型。不会自动获得 SSH、文件内容或内置工具的结果。</>
      )}
      {kind === 'memory' && grants?.map((key) => memoryAccess.get(key)?.[1])}
    </>
  );
}

const hooks: Record<HookEvent, [string, string]> = {
  userMessage: ['发送消息时', '读取本次消息正文，可阻止发送，或改写记录和发给模型的正文。'],
  beforeModel: ['请求模型前', '读取本次消息正文，可补充模型参考内容或阻止请求。'],
  beforeTool: ['执行工具前', '通过审批后读取工具名和参数，可阻止执行，不能改写或放行已拒绝的操作。参数可能包含命令和敏感信息。'],
  afterTool: ['执行工具后', '仅读取工具名和执行成败。'],
  taskFinished: ['任务结束时', '读取任务完成、失败或取消状态，以及最后的公开回复。'],
  conversationEnd: ['会话结束时', '空闲、在同一机器的另一对话发起任务或断开时，读取最近的用户消息、任务状态和最终公开回复。'],
  agentMode: [profileHookLabels.agentMode, '读取当前模式和可用工具名称，可添加系统指令，限制本轮可用工具。不能跳过命令审批或扩大工具权限。'],
  agentContext: [profileHookLabels.agentContext, '读取旧轮次的消息数、长度和上下文窗口大小，可筛选历史，加入摘要与参考内容。不会收到历史原文，也不会删除原记录。'],
  workflow: [profileHookLabels.workflow, '读取轮次、上轮工具名称与成败、重试原因类别。可暂停任务等待确认、提前结束并给出结论、减少或推迟重试、申请可能产生费用的子任务。'],
  promptSections: [profileHookLabels.promptSections, '可以查看、排序和改写内置语言与表达风格段落，不能替换审批和安全规则。'],
  historyText: [profileHookLabels.historyText, '可读取已完成旧轮次的用户和助手可见文字，筛选历史或提供摘要。正文可能含有敏感信息，请核对网络和存储授权。'],
  requestTransform: [profileHookLabels.requestTransform, '可读取并改写本次用户输入或插话发给模型的副本，也可添加参考资料。对话中保留原输入。'],
  replyTransform: [profileHookLabels.replyTransform, '可读取和改写模型公开回复。将等待处理完成后再显示正文，不开放内部推理或工具指令。'],
  toolPlan: [profileHookLabels.toolPlan, '可读取工具名和参数并提议修改参数或换用可用插件工具。实际变更须经确认，命令仍要通过风险检查。'],
  toolResult: [profileHookLabels.toolResult, '工具执行后可读取工具名、成败和超时状态，并添加给模型的说明。不会收到原始命令输出。'],
  agentDriver: [profileHookLabels.agentDriver, '可决定请求模型、提议调用工具、申请带角色的子任务、暂停或完成。工具和模型调用可能产生费用。'],
  modelRequest: [profileHookLabels.modelRequest, '请求前读取消息数、工具数、预计用量和重试设置，不读取正文。可减少重试、补充参考内容或阻止请求。'],
  replyStream: [profileHookLabels.replyStream, '可在显示前分段读取和改写模型的公开回复，不提供内部推理。若同时允许改写完整回复，会等整篇处理完再显示。'],
  toolPolicy: [profileHookLabels.toolPolicy, '只可为支持的本机只读查询设置超时和重试。不能借此重跑命令、写入或计费操作。'],
  toolOutput: [profileHookLabels.toolOutput, '可读取下列工具允许分享的文字，改写交给模型的内容。原始记录保留。'],
  agentTeam: [profileHookLabels.agentTeam, '可安排多个角色按优先级执行子任务。每项都要你确认，使用模型或工具可能产生费用。'],
  agentEngine: [profileHookLabels.agentEngine, '能看到工具名、执行状态和回复字数，读取正文需另行授权。可保留任务状态、补充资料、决定下一步或结束。调用工具、委派和答复后继续须确认，可能产生额外费用。每个组合只能选一个任务引擎。'],
  historyView: [profileHookLabels.historyView, '可读取已完成旧轮次中用户和助手的可见正文，按轮次重排、摘要或省略。只影响本次请求，原记录保留。'],
  contextAssembly: [profileHookLabels.contextAssembly, '可读取上下文窗口大小、分组、类型、编号和估算长度，不读取正文。能调整本次请求中历史、摘要和参考资料的位置，插入参考文字。'],
  toolRegistry: [profileHookLabels.toolRegistry, '可读取模式、轮次、工具名称和调用顺序，缩减可用工具、分批安排执行顺序。子任务继承限制，原有审批仍有效。'],
  toolChain: [profileHookLabels.toolChain, '可按组合顺序读取、改写内置查询参数或拒绝调用，执行后可加工交给模型的公开结果。改写参数需确认，不会收到服务器原文。'],
};

export function HookLabel({ event }: { event: HookEvent }) {
  return <>{hooks[event][0]}</>;
}

const serviceAccess: Record<ServiceOperation, string> = {
  'objects.current': '插件会收到当前主对话、连接和进行中任务的引用，不包含对话正文。',
  'objects.list': '插件会收到所选连接下可用主对话的标题和引用。标题可能含有敏感信息。',
  'objects.open': '在所选连接中切换到指定的主对话。你需要逐次核对目标对话。',
  'objects.create': '在所选连接中新建主对话，并将引用交给插件。',
  'task.context': '仅限已连接的远程终端。可为所选主对话设置或清除工作目录和附加文字。新值只影响当前会话中同一连接上的后续任务，不改变正在运行的任务所用的目录或文字。替换或清除后，使用旧设置的任务会在下次复核时停止。',
  'chat.create': '在选定的主机下新建空白对话。',
  'chat.send': '向对话提交插件提供的消息，可能触发模型或工具调用并产生费用。',
  'model.list': '插件会收到所选对话可用的模型列表。',
  'model.ask': '把插件提供的内容单独发送给当前模型。公开回复会交给插件，可能产生费用。',
  'memory.search': '匹配的记忆会交给插件，可能含有敏感信息。',
  'memory.add': '将插件提供的内容写入记忆库，可能影响今后的回答。',
  'web.search': '搜索词会交给联网搜索服务，结果会返回插件，可能产生费用。',
  'web.fetch': '向所选服务提交网址，网页内容会返回插件，可能产生费用。',
  'image.generate': '绘图描述会交给图片生成服务，可能消耗额度或产生费用。生成的图片交给你，服务返回的文字交给插件。',
  'task.status': '插件可获知任务运行状态。',
  'task.cancel': '停止任务不能撤回已经提交的操作或费用。',
  'terminal.execute': '命令须通过风险检查并由你确认，可能改动远程数据。只返回执行状态，不交出命令输出。',
  'terminal.inspect': '命令须通过风险检查并由你确认，可能改动远程数据。执行后由你另行确认要分享的指标。',
  'files.list': '插件会收到所选目录的条目信息，文件名可能包含敏感信息。',
  'files.mkdir': '在你选定的远程目录下创建文件夹。',
  'files.rename': '更改所选文件或目录的名称，可能影响使用原路径的程序。',
  'files.upload': '由你选择要上传的文件，文件交给所选服务器。',
  'files.download': '把所选的远程文件下载到你指定的位置。',
};

const memoryAccess = new Map<string, [string, string]>([
  ['memory.manage', ['管理与迁移记忆', '允许在记忆管理和整理助手中查看、更改插件记忆，并在你选择迁移时接收已有记忆。']],
  ['memory.reflect', ['后台复盘记忆', '允许后台复盘自动向此插件写入记忆，内容可能包括对话中的敏感信息。']],
  ['memory.external', ['对外提供记忆', '允许已获准的外部 MCP 客户端通过 Marcel 访问此插件的记忆，仍受设备上的读写设置限制。']],
]);

function dependency(id: string, dynamicPermissions?: string[]) {
  if (dynamicPermissions?.includes(id)) return { id: CATALOG_PUBLISH, label: '更新动态能力' };
  if (id.startsWith('job:')) return { id: STORAGE_LOCAL, label: '在本机保存和读取数据' };
  if (id === FILES_SHARE) return { id: FILES_READ, label: '读取文件' };
  if (engineTextAccess.has(id)) return { id: AGENT_ENGINE_PERMISSION, label: '对话组合 · ' + profileHookLabels.agentEngine };
  if (memoryAccess.has(id)) return { id: providerPermission('memory'), label: '提供服务 · 长期记忆' };
  return null;
}

function exchangePermission(manifest: PluginManifest, id: string) {
  const services = manifest.services;
  if (!services) return null;
  const info = (item: ExchangeDeclaration & { dispatch?: EventDispatch }, action: string, detail: string) => ({
    label: `${action} · ${item.name} · ${item.id}`,
    detail: (
      <p className="text-meta text-fg-secondary">
        接口版本 <bdi>{item.version}</bdi>。{detail}
        {item.dispatch && dispatchModes[item.dispatch].detail}
      </p>
    ),
  });
  const provided = services.provides?.find((item) => 'provide:' + item.id === id);
  if (provided) return info(provided, '提供能力', '其他插件可在你选择后交给本插件处理数据，并取得返回结果。');
  const required = services.requires?.find((item) => 'require:' + item.id === id);
  if (required) return info(required, '调用能力', '你选择提供方后，本插件可将输入交给对方处理。');
  const sent = services.publishes?.find((item) => publishedPermission(item) === id);
  if (sent?.dispatch === 'around') return info(sent, '开放扩展点',
    '本插件可对你已选择的原服务发起环绕调用。处理方须另行授权并选择本插件作为发起方。');
  if (sent) return sent.dispatch
    ? info(sent, '开放扩展点', '本插件可把输入发给已连接的处理方，并收到处理结果。')
    : info(sent, '发布事件', '本插件可自动把事件内容交给你选择的订阅插件。');
  const received = services.subscribes?.find((item) => subscribedPermission(item) === id);
  if (received?.dispatch === 'around') return info(received, '响应扩展点',
    '你选择发起方后，本插件可自动参与对方发起的环绕调用。');
  if (received) return received.dispatch
    ? info(received, '响应扩展点', '本插件可自动处理你选定的发起方传来的输入，结果会交回发起方。')
    : info(received, '订阅事件', '你选择事件来源后，本插件可自动收到事件内容并运行。');
  return null;
}

function permissionInfo(manifest: PluginManifest, id: string) {
  if (id === 'host.info') return { label: '读取系统类型、处理器架构和 Marcel 版本' };
  if (id === MODEL_PROVIDER_PERMISSION && manifest.modelProvider) {
    return { label: '提供模型服务', detail: <PluginModelDisclosure provider={manifest.modelProvider} /> };
  }
  const { services } = manifest;
  if (!services) return null;
  if (id === CODE_EXECUTE && supportsPluginResource(manifest, id)) return {
    label: '运行外部 JavaScript 代码',
    detail: (
      <p className="text-meta text-fg-secondary">
        插件可在 QuickJS 中运行自行提供的外部代码，并决定向它开放哪些数据和接口。外部代码不会自动继承权限，可用资源不超过本插件获准的范围。
      </p>
    ),
  };
  if (id === NETWORK_REQUEST && supportsPluginResource(manifest, id)) {
    const models = services.modelProviders?.filter(({ route }) => route === MODEL_NETWORK_ROUTE);
    return {
      label: '申请按需联网',
      detail: (
        <div className="space-y-1 text-meta text-fg-secondary">
          <p>只允许申请，不代表已获准联网。首次访问时按来源（协议、主机和端口）和请求方法询问。可拒绝、仅允许一次或允许到应用进程退出。后者适用于同一来源和方法下的所有路径。</p>
          <p>获准后可发送输入和设置，也可能更改服务端数据。请求不会自动携带插件账号或渠道密钥。</p>
          {!!models?.length && (
            <p>以下模型渠道没有固定地址。插件决定请求目标和方法，获准后可发送对话和工具信息：
              {models.map((model) => <bdi key={model.id}>「{model.name}（{model.id}）」</bdi>)}
            </p>
          )}
        </div>
      ),
    };
  }
  if (id === CREDENTIALS_LOCAL && supportsPluginResource(manifest, id)) return {
    label: '管理插件的本机凭据',
    detail: (
      <p className="text-meta text-fg-secondary">
        插件可在本机保存、读取和删除自己的凭据。另行授权并选用账号后，也可管理该账号下的凭据。插件能读取明文并发给已授权的服务，但不能读取应用的模型密钥或登录令牌。
      </p>
    ),
  };
  if (id === NETWORK_RESPONSE_HEADERS && supportsPluginResource(manifest, id)) return {
    label: '读取指定的网络响应头',
    detail: (
      <p className="text-meta text-fg-secondary">
        插件可按名称读取按需请求的响应头，可能包含 Set-Cookie 等敏感信息。仍需另行允许「申请按需联网」并确认访问目标。
      </p>
    ),
  };
  const engine = engineTextAccess.get(id);
  if (engine) {
    const { required, optional } = manifest.permissions;
    if (!supportsPluginGrant(manifest, id, required.includes(id) ? required : [...required, ...optional])) return null;
    return {
      label: '任务引擎 · ' + engine[0],
      detail: (
        <p className="text-meta text-fg-secondary">
          {engine[1]}仅交给当前组合选用的本插件。正文可能含敏感信息，插件可将其转交给已授权的服务。
          {id === ENGINE_TOOL_RESULTS && <bdi className="block select-text font-mono">{services.engineTools?.join('、')}</bdi>}
        </p>
      ),
    };
  }
  if (id.startsWith('importer:')) {
    const format = services.importers?.find((item) => importerPermission(item) === id);
    if (!format) return null;
    return {
      label: `兼容导入 · ${format.name} · ${format.id}`,
      detail: (
        <p className="text-meta text-fg-secondary">
          {importerFileTypes(format)}。你选择文件后，此插件可在本机读取并转换它。安装前还需单独核对新插件的权限。
        </p>
      ),
    };
  }
  if (id === OUTPUT_SHARE && services.shareOutput === true && services.tools?.length) return {
    label: '向处理插件分享工具文字',
    detail: (
      <p className="text-meta text-fg-secondary">
        本插件可向组合中获准加工该工具输出的插件或获准接收该工具结果的任务引擎提供公开文字。其他插件申请调用此工具时，分享文字需另行确认。
        接收方可能保存或转发这些文字。
      </p>
    ),
  };
  if (id.startsWith('invoke:')) {
    const operation = requestedOperation(manifest, id);
    if (!operation) return null;
    return {
      label: `主动申请 · ${serviceLabels[operation]}`,
      detail: <p className="text-meta text-fg-secondary">{serviceAccess[operation]}</p>,
    };
  }
  if (id === CATALOG_PUBLISH && services.catalog) {
    return {
      label: '更新动态能力',
      detail: (
        <p className="text-meta text-fg-secondary">
          手动刷新时，插件可使用已授权的服务，提交工具、协作服务、界面入口{services.catalog.models && '和模型供应商'}供你确认。
          {services.catalog.live && (
            <>
              插件还可主动请求更新目录，包括动态组件在内的变更仍需你审核通过后才生效。
              若已声明动态模型和按需联网，模型可使用 {MODEL_NETWORK_ROUTE}，联网需另行授权。
            </>
          )}
          撤销此授权、停用、切换账号或换包会清除本机的动态能力。
        </p>
      ),
    };
  }
  if (id === MODEL_PROVIDER_PERMISSION && (services.modelProviders?.length || services.catalog?.models)) {
    return {
      label: '提供模型服务',
      detail: (
        <p className="text-meta text-fg-secondary">
          选用后插件可读取和转换模型请求与响应，包括对话内容和工具信息。
          {((services.catalog?.models && services.routes.some(({ method }) => method === 'POST')) ||
            services.modelProviders?.some(({ route }) => route !== MODEL_NETWORK_ROUTE)) &&
            '请逐项确认下方的模型服务地址。'}
        </p>
      ),
    };
  }
  const exchange = exchangePermission(manifest, id);
  if (exchange) return exchange;
  const memory = memoryAccess.get(id);
  if (memory && services.providers?.some(({ kind }) => kind === 'memory')) {
    return { label: memory[0], detail: <p className="text-meta text-fg-secondary">{memory[1]}</p> };
  }
  if (id === ACCOUNT_USE && services.accounts) {
    return { label: '使用插件账号', detail: <PluginAccountDisclosure manifest={manifest} /> };
  }
  if (id === ACCOUNT_QUOTA && services.quotaOp && services.accounts) {
    return {
      label: '查询当前账号额度',
      detail: <p className="text-meta text-fg-secondary">在插件设置中点「查询额度」时运行。可使用已授权的网络服务。</p>,
    };
  }
  const job = services.jobs?.find((item) => jobPermission(item) === id);
  if (job) return {
    label: `${job.service ? '后台服务' : '长任务'} · ${job.name} · ${job.id}`,
    detail: <p className="text-meta text-fg-secondary">
      {job.service ? '启动时不再询问，可在「任务与诊断」中暂停或停止。' : '手动启动后可在离开设置时继续运行。'}会在本机保存进度，可调用已授权的服务，可能产生费用。
      {jobWaitDescription(job)}
    </p>,
  };
  const task = services.automations?.find((item) => automationPermission(item) === id);
  if (task) {
    const trigger = task.event === 'timer' ? `每 ${task.intervalSeconds} 秒` : automationLabels[task.event];
    return {
      label: `自动运行 · ${task.name} · ${task.id}`,
      detail: <p className="text-meta text-fg-secondary">
        {trigger}触发。启动时不再询问，可使用已授权的服务，可能产生费用。
        {task.event === 'timer' ? '应用休眠或退出期间不保证触发。' : '不提供主机地址、文件路径或内容。'}
      </p>,
    };
  }
  if (id === STORAGE_LOCAL) {
    return {
      label: '在本机保存和读取数据',
      detail: <p className="text-meta text-fg-secondary">重启后仍会保留，可在「插件设置」清除。卸载会删除这些数据。</p>,
    };
  }
  const tool = services.tools?.find((item) => toolPermission(item) === id);
  if (tool) {
    return {
      label: `Agent 工具 · ${tool.name} · ${tool.id}`,
      detail: <p className="text-meta text-fg-secondary">插件说明 <bdi>{tool.description}</bdi></p>,
    };
  }
  if (supportsPluginFiles(services)) {
    if (id === FILES_READ) return {
      label: hasExchange(services) ? '读取文件' : '读取你选择的文件',
      detail: (
        <p className="text-meta text-fg-secondary">
          {hasExchange(services) ? '可读取本次调用中由你选择或其他插件交给它的文件。'
            : '工具或图片服务只能读取你为本次调用手动选择的文件。'}
          {services.routes.some(routeCanSend) && '文件内容可能上传到已授权的服务。'}
        </p>
      ),
    };
    if (id === FILES_WRITE) return {
      label: '在本机生成文件',
      detail: (
        <p className="text-meta text-fg-secondary">
          {hasExchange(services) ? '可生成工作文件，提供能力时还可将结果文件交给调用方。'
            : '工具或图片服务可把结果保存为对话附件，占用本机空间。'}
          插件不能指定设备路径。
        </p>
      ),
    };
    if (id === FILES_SHARE && canShareFiles(services)) return {
      label: '向协作插件转交文件',
      detail: (
        <p className="text-meta text-fg-secondary">
          可将本次调用中的文件交给已连接的服务提供方、事件订阅方或扩展点处理方。对方可能把内容上传到其获准访问的服务。
        </p>
      ),
    };
  }
  const provider = services.providers?.find((item) => providerPermission(item.kind) === id);
  if (provider) return {
    label: `提供服务 · ${providerLabels[provider.kind]}`,
    detail: (
      <p className="text-meta text-fg-secondary">
        在「服务提供方」中手动选用后生效。<ProviderDisclosure kind={provider.kind} />
      </p>
    ),
  };
  const hook = services.hooks?.find((item) => hookPermission(item) === id);
  if (hook?.event === 'toolChain' || (hook?.event === 'toolOutput' && !services.outputTools?.length)) return null;
  if (hook) return {
    label: `${hook.event in profileHookLabels ? '对话组合' : '自动运行'} · ${hooks[hook.event][0]}`,
    detail: (
      <p className="text-meta text-fg-secondary">
        {hooks[hook.event][1]}
        {hook.event === 'agentEngine' && services.independentEngine &&
          '这是独立任务引擎。选用包含它的对话组合后，主任务只由插件处理，无需配置应用模型，也不会自动回退到模型。'}
        {hook.event === 'toolOutput' && <bdi className="select-text font-mono">{services.outputTools?.join('、')}</bdi>}
      </p>
    ),
  };
  const route = services.routes.find((item) => routePermission(item) === id);
  if (!route) return null;
  const duplicate = services.routes.some((item) => item.id !== route.id && item.name === route.name);
  const models = services.modelProviders?.filter((provider) => provider.route === route.id);
  return {
    label: `访问服务 · ${route.name}${duplicate ? ' · ' + route.id : ''}`,
    detail: models?.length ? (
      <>
        <p className="text-meta text-fg-secondary">
          可作为模型渠道接收对话和工具信息 · {models.map((p) => <bdi key={p.id}>{p.name}（{p.id}）</bdi>)}
        </p>
        <RouteDisclosure route={route} />
      </>
    ) : <RouteDisclosure route={route} />,
  };
}

function UiDisclosure({ item, manifest, platform }: {
  item: UiContribution;
  manifest: PluginManifest;
  platform: string;
}) {
  const actions = uiActions(item, manifest);
  const stores = uiStoreKeys(item);
  const mobile = platform === 'android' || platform === 'ios';
  const replaces = item.mode === 'replace';
  return (
    <div className="space-y-0.5 text-meta text-fg-secondary">
      <p>
        {uiPlatforms(item.platforms ?? manifest.platforms)}
        {' · '}{replaces ? '优先级' : '顺序'} {item.order ?? 0}
        {' · '}<bdi>{item.id}</bdi>
      </p>
      {item.shortcut && (
        <p>
          {mobile ? '桌面快捷键' : '快捷键'}{' '}
          <kbd>{formatPluginShortcut(item.shortcut, platform)}</kbd>
        </p>
      )}
      {replaces && (
        <p className="text-amber-500">
          {item.slot === 'agent.model.label'
            ? '插件可改变显示的模型名称。请在选择菜单中确认实际模型。'
            : '原内容可能被隐藏。多个插件替换同一位置时，优先级高的生效。'}
        </p>
      )}
      {item.mode === 'wrap' && <p>保留现有内容，在周围添加插件界面。</p>}
      {uiSharesChoices(item) && (
        <p>此入口可与同一插件的其他已授权入口共享指定的手动输入、开关和选项。请勿在共享输入框填写密码等敏感内容。</p>
      )}
      {stores.length > 0 && (
        <p>可显示已授权的状态「<bdi>{stores.join('」、「')}</bdi>」。此显示区不会将数据交给页面脚本或填入表单。</p>
      )}
      {item.icon && Object.prototype.hasOwnProperty.call(assets.icons, item.icon) && (
        <p>内置图标 · {assets.icons[item.icon]}</p>
      )}
      {item.slot === 'app.theme' && <p>在外观设置中选用后才会更改本机界面和终端配色，可随时恢复。</p>}
      {item.slot === 'ui.component' && <p>组件版本 {item.version}，只接收传入的参数和组件内的输入。跨插件使用需另行授权和选择。</p>}
      {item.web?.script && <p>{item.slot === 'ui.component' ? '渲染时在隔离环境运行脚本，可返回已声明的事件。' : '打开页面时运行插件脚本，可处理页面输入和操作结果。'}</p>}
      {actions.length > 0 && (
        <p>可点击运行 {actions.map(({ value, label }) => <bdi key={value}>「{label}」</bdi>)}</p>
      )}
    </div>
  );
}

export function PluginPermissions({
  manifest,
  grants,
  platform,
  ui,
  host,
  dynamicPermissions,
  services = serviceGrants(manifest, dynamicPermissions),
  catalogOnly = false,
  onChange,
}: {
  manifest: PluginManifest;
  grants: string[];
  platform: string;
  ui: ReturnType<typeof pluginUiPermissions>;
  host: ReturnType<typeof pluginHostPermissions>;
  dynamicPermissions?: string[];
  services?: ReturnType<typeof serviceGrants>;
  catalogOnly?: boolean;
  onChange: (grants: string[]) => void;
}) {
  const { required, optional }: PluginManifest['permissions'] = catalogOnly
    ? { required: [], optional: manifest.permissions.optional.filter((id) => dynamicPermissions?.includes(id)) }
    : manifest.permissions;
  if (!required.length && !optional.length) {
    if (catalogOnly) return null;
    return <p className="text-meta text-fg-secondary">此插件无需额外权限。</p>;
  }
  return (
    <section aria-label="插件权限" className="min-w-0 space-y-3 wrap-anywhere">
      <h3 className="text-body font-medium text-fg">{required.length ? '插件权限' : '可选权限'}</h3>
      {!catalogOnly && !!manifest.services?.routes.length && (
        <p className="text-meta text-fg-secondary">
          插件可以把输入、设置{manifest.modelProvider || manifest.services.modelProviders?.length || manifest.services.catalog?.models ? '和模型请求内容' : ''}发送给获准访问的服务。请逐项核对地址。
          {manifest.services.routes.some(routeMayWrite) &&
            '发送请求可能在服务端写入或更改数据。'}
        </p>
      )}
      {!catalogOnly && !!manifest.services?.hostOperations?.length && (
        <p className="text-meta text-fg-secondary">
          允许「主动申请」后，插件无需等你点击界面按钮就能提出请求。每次仍需你核对目标并确认。
          这与按钮的「应用操作」权限分开。插件收到的结果可能被保存或转发。
          {manifest.services.hostOperations.some((op) => op.startsWith('objects.')) &&
            '对象引用 {kind,id} 仅用于标识对象，不代表访问授权。'}
        </p>
      )}
      {!catalogOnly && [...services.values()].some(({ kind }) => kind === 'call') && (
        <p className="text-meta text-fg-secondary">
          仅主任务中运行的插件工具或替换工具可以申请调用下列工具。即使开启 Auto，每次执行前都需你批准，分享结果时另行确认。
          拒绝分享不会撤回已经执行的操作。插件收到的内容可能被保存或转发。
        </p>
      )}
      {!catalogOnly && !!manifest.services?.hooks?.length && (
        <p className="text-meta text-fg-secondary">
          {manifest.services.hooks.some(({ event }) => event in profileHookLabels) &&
            '标有「对话组合」的权限还需把插件加入组合，并在对话中选用才会生效。'}
          {hasTaskEngine(manifest, [...required, ...optional]) && [...required, ...optional].some((id) => engineTextAccess.has(id)) &&
            '任务引擎的正文权限不包含内部推理、原始工具输出和附件。'}
          {manifest.services.hooks.some(({ event }) => !(event in profileHookLabels)) &&
            '标有「自动运行」的事件会在已启用该插件的 Agent 主任务中自动触发，无需逐次确认。'}
          {manifest.services.hooks.some(({ event }) => [
            'userMessage', 'beforeModel', 'conversationEnd', 'historyText', 'historyView', 'requestTransform', 'replyTransform', 'replyStream',
          ].includes(event)) &&
            '消息正文可能包含你粘贴的敏感信息。'}
          {(!!manifest.services.routes.length || supportsPluginResource(manifest, NETWORK_REQUEST)) && '事件内容可能发送给已授权的服务。'}
        </p>
      )}
      {!!manifest.services?.tools?.length && (!catalogOnly || optional.some((id) => id.startsWith('tool:'))) && (
        <p className="text-meta text-fg-secondary">
          Agent 可按当前审批规则调用已授权的工具。插件会收到调用参数，可能包含对话内容。
        </p>
      )}
      {hasExchange(manifest.services, manifest.ui) && (!catalogOnly || optional.some((id) => id.startsWith('provide:'))) && (
        <p className="text-meta text-fg-secondary">
          在本机插件列表的「插件协作」中选择后生效。对方可按自己的权限保存或转发数据。未选齐必需项时无法使用依赖它的操作。
        </p>
      )}
      {ui.size > 0 && (!catalogOnly || optional.some((id) => ui.has(id))) && (
        <p className="text-meta text-fg-secondary">
          插件可按位置获得模型名、工具名、文件类型等信息。界面授权不提供消息原文或文件内容。
          请勿在插件页面输入密码或密钥。
          {manifest.ui?.some(({ shortcut }) => shortcut) && '桌面快捷键冲突时可通过原入口打开。'}
          {manifest.ui?.some(({ slot }) => slot.startsWith('plugin:')) &&
            '其他插件内的入口仅在对应插件提供该位置时出现。'}
        </p>
      )}
      {[...required, ...optional].map((id) => {
        const entry = ui.get(id);
        const operation = host.get(id);
        const service = services.get(id);
        const info: { label: string; detail?: ReactNode } | null = entry ? {
          label: `界面 · ${uiPosition(entry.item)} · ${entry.item.label}`,
          detail: <UiDisclosure item={entry.item} manifest={manifest} platform={platform} />,
        } : operation && id.startsWith('state:') ? {
          label: '显示状态 · ' + operation.label,
          detail: operation.supported && (
            <p className="text-meta text-fg-secondary">
              仅在「<bdi>{[...operation.entries].join('」、「')}</bdi>」中实时显示，不交给插件脚本或操作。
            </p>
          ),
        } : operation ? {
          label: '应用操作 · ' + operation.label,
          detail: operation.supported && (
            <p className="text-meta text-fg-secondary">
              由你点击「<bdi>{[...operation.entries].join('」、「')}</bdi>」中的按钮触发。返回内容可能交给本插件处理。
              {optional.includes(id) && '关闭长期授权后，点击按钮时仍可临时允许。'}
            </p>
          ),
        } : service ? {
          label: service.label,
          detail: <p className="text-meta text-fg-secondary">
            {service.kind === 'chain' && hooks.toolChain[1]}{service.detail}
          </p>,
        } : permissionInfo(manifest, id);
        const mandatory = required.includes(id);
        const depends = info && !service && dependency(id, dynamicPermissions);
        const missing = depends ? (grants.includes(depends.id) ? [] : [depends.label])
          : service?.needs.filter((key) => !grants.includes(key))
            .map((key) => services.get(key)?.label ?? permissionInfo(manifest, key)?.label ?? key) ?? [];
        return (
          <div key={id} className="space-y-1">
            <div className="flex items-center justify-between gap-3 text-body text-fg">
              <span className="min-w-0">
                <span dir="auto">{info?.label ?? id}</span>
                {!mandatory && required.length > 0 && <span className="ml-1 whitespace-nowrap text-meta text-fg-secondary">可选</span>}
              </span>
              {(entry && !entry.supported) || (operation && !operation.supported) ? (
                <span className="shrink-0 text-meta text-fg-tertiary">本机不支持</span>
              ) : mandatory ? (
                <span className="shrink-0 text-meta text-fg-secondary">必需</span>
              ) : info ? (
                <Toggle
                  ariaLabel={info.label}
                  checked={grants.includes(id)}
                  disabled={missing.length > 0}
                  onChange={(checked) => onChange(
                    checked ? [...grants, id] : filterServiceGrants(services,
                      grants.filter((item) => item !== id && dependency(item, dynamicPermissions)?.id !== id)),
                  )}
                />
              ) : (
                <span className="shrink-0 text-meta text-fg-tertiary">当前版本不支持</span>
              )}
            </div>
            {info?.detail}
            {missing.length > 0 && <p className="text-meta text-fg-secondary">请先允许「{missing.join('」、「')}」。</p>}
          </div>
        );
      })}
    </section>
  );
}
