import { describe, it, expect } from 'vitest';
import uiSlots from './pluginUiSlots.json';

/**
 * 过期措辞表：这些说法曾经是对的，后来代码改了、话没改，留着会把人（和 agent）往沟里带。
 * 出现在「描述当前事实」的文档里就判红，并给出现在的正确说法。
 *
 * 覆盖范围：各目录的 AGENTS.md、docs/ 下的用户文档、README。
 * 注意 AGENTS.md 被 .gitignore 排除、只在本机存在，所以这一半只在本地跑 `pnpm test` 时生效，
 * CI 里只能盯 docs/ 与 README。
 *
 * 发现文档过时时：先把原文改对，再来这里登记一条，防止旧说法被从记忆或别处抄回来。
 */
const DOCS = import.meta.glob(
  [
    '/AGENTS.md',
    '/src/**/AGENTS.md',
    '/src-tauri/src/**/AGENTS.md',
    '/evals/**/AGENTS.md',
    '/docs/**/*.md',
    '/README.md',
    '!**/node_modules/**',
  ],
  { query: '?raw', import: 'default', eager: true },
) as Record<string, string>;

const STALE_PHRASES: { pattern: RegExp; current: string }[] = [
  {
    pattern: /插件接口 2\.16\.0\*\*|到 `\^2\.15` 范围都包含 2\.16\.0|"app":"1\.18\.0","api":"2\.16\.0"/,
    current: '接口 2.17 支持主导航布局和文件列表排序服务。',
  },
  {
    pattern: /依赖下文两项 Marcel 内置服务|这两项服务只在当前设备作决定|调用和提供下列两项\[普通服务\]|依赖内置服务时建议写 `"api":"\^2\.15"`/,
    current: '编辑器保存和新对话选模从接口 2.15 起可用，文件列表排序从 2.17 起可用。',
  },
  {
    pattern: /从 2\.7 起，以下五个位置都能用 `wrap`|可暂时恢复这五个区域/,
    current: '接口 2.17 新增主导航布局，和原有布局一样保留内置恢复入口。',
  },
  {
    pattern: /插件接口 2\.15\.0\*\*|到 `\^2\.14` 范围都包含 2\.15\.0|"app":"1\.18\.0","api":"2\.15\.0"/,
    current: '接口 2.16 支持对话与任务引用、任务上下文、独立引擎、工具结果分享、本机凭据和按需响应头。',
  },
  {
    pattern: /插件接口 2\.14\.0\*\*|到 `\^2\.13` 范围都包含 2\.14\.0|"app":"1\.18\.0","api":"2\.14\.0"/,
    current: '接口 2.15 支持接管内置服务和调用原实现、在运行时申请更新动态目录，以及换包时离线迁移。',
  },
  {
    pattern: /的模型仍要预留固定路由，不能使用 `\$network`|动态注册模型时也须预留固定的 JSON POST 路由|动态模型需要预先声明[^。\n]*和固定的 POST 路由/,
    current: '未开启 live 的动态模型只用固定路由。开启 live 和 models 后，声明 network 资源和必需的 network.request 也可使用 $network。',
  },
  {
    pattern: /插件接口 2\.13\.0\*\*|到 `\^2\.12` 范围都包含 2\.13\.0/,
    current: '接口 2.14 支持环绕调用、在受限环境执行外部模块和按需申请网络。',
  },
  {
    pattern: /插件接口 2\.10\.0\*\*|到 `\^2\.9` 范围都包含 2\.10\.0|同一次操作的全部插件共享 32 步宿主操作预算/,
    current: '接口 2.11 新增工具调用申请、按序处理和结构化状态。单独批准的工具调用有自己的步骤预算。',
  },
  {
    pattern: /插件接口 2\.9\.0\*\*|本文开头列出的 2\.9 新能力|到 `\^2\.8` 范围都包含 2\.9\.0|每棵树独立保存表单值|跨入口联动仅用同修订公开的显示数据/,
    current: '接口 2.10 可按服务替换指定的内置查询工具。控件默认独立，手动输入、开关和下拉框可以显式共享。',
  },
  {
    pattern: /正文投影只在准备请求模型时执行|引擎不读取用户正文/,
    current: '历史只在准备请求时临时投影。任务引擎可按独立授权读取已接收的输入和最终可见回复。',
  },
  {
    pattern: /插件接口 2\.8\.0\*\*|本文开头列出的 2\.8 新接口|到 `\^2\.7` 范围都包含 2\.8\.0/,
    current: '接口 2.9 新增本机转换导入、JavaScript 兼容接口、双向扩展点和对话组合控制。兼容范围还要核对实际声明。',
  },
  {
    pattern: /^- 仅支持包内同层的静态导入|多个文件时，把全部 `\.js` 按文件名 ASCII 升序排列/m,
    current: '启用 js.compat 可以导入包内子目录和 .mjs 模块。多文件摘要按完整的包内路径排序。',
  },
  {
    pattern: /(?:^|。)订阅者的最终结果必须是空对象/m,
    current: '普通事件的订阅者只返回空对象。双向扩展点需要双方单独授权，可以按声明返回数据。',
  },
  {
    pattern: /调整对话布局时，可在 .*? 中用 `native` 摆放下列宿主控件/,
    current: '原生控件也可用于消息正文和主工作区，主工作区可用 pane 嵌入面板。',
  },
  {
    pattern: /插件接口 2\.7\.0\*\*|本文开头列出的新增能力请填写 `\^2\.7`|路由不可改写地址、方法、请求头|结果只接受普通文本 `text` 和文件句柄列表/,
    current: '接口 2.8 可按声明填写路由参数和元数据头。工具可在授权范围内交付会话卡片或声明共享的公开正文。',
  },
  {
    pattern: /同一事件按插件 ID 升序处理|按插件 ID 升序检查|按插件标识顺序处理|同一阶段按插件 ID|下文新增的七项控制事件要求|同一步的 `workflow` 和 `agentDriver` 合计也只能有一个非空决定|同一步的 `workflow`、`agentDriver` 和 `agentTeam` 合计只允许一个非空决定/,
    current: '插件组合可调整同一事件的处理顺序。workflow、agentDriver、agentTeam 和 agentEngine 同一步只能有一个决定，选用的 agentEngine 须明确决定。',
  },
  {
    pattern: /只有消息、工具和文件位置支持按|只在 `agent\.message\.body`、`agent\.tool\.body` 的 `inline` 中|成功的 `render_html` 和有宿主附件的插件结果保留在折叠外/,
    current: '接口 2.8 的 agent.card 需要 key，支持原位展示。工具交付的会话卡片与宿主附件一样保留在折叠外。',
  },
  {
    pattern: /插件接口 2\.6\.0\*\*|两种包的清单都包含界面源码|仅供 WASM 包点击运行已声明的手动操作|要用 `data-action` 调用手动操作，需要 WASM 包|手机同时最多使用两个 WASM 运行名额|仅 WASM 包必填|WASM 包中的按钮可以调用本插件声明的手动操作/,
    current: '接口 2.7 的 JavaScript 和 WASM 模块可使用相同的手动操作和服务协议，两种运行时共用设备名额。',
  },
  {
    pattern: /只有声明宿主操作按钮时才需要额外的|在已连接且可交互的主对话中，从输入区 `agent\.input\.left`|分别选择记忆、联网搜索、网页获取、图片生成的提供方|`agentMode`、`agentContext`、`workflow` 也用/,
    current: '界面位置、操作、状态分别授权，布局可以恢复。对话组合也可以选标题、压缩、模型路由和新的任务控制事件。',
  },
  {
    pattern: /purge_orphan_channel_secrets|孤儿渠道密钥启动时清理|预热渠道 Key 之后调用|config_(?:save|delete)_llm_channel_(?:api_key|headers)/,
    current: '渠道凭据与设置一起提交。启动核对已保存的地址和未完成的操作，不枚举或按渠道名单猜测删除。',
  },
  {
    pattern: /对话和机密不受影响，之后打开那两档时再选/,
    current: '以云端为准时，被删除的连接密码、渠道密钥和自定义请求头会一并清理。',
  },
  {
    pattern: /点击左上角 \+ 新建会话/,
    current: '电脑点助手顶部的「+」新建会话，手机点「新对话」。',
  },
  {
    pattern: /原始消息和工具输出只由宿主展示|界面本身拿不到聊天正文|没有任何位置会把终端输出|文件步骤仅对插件工具和图片生成开放/,
    current: '插件界面只有通过授权的宿主按钮和用户确认，才能接收指定输入。文件可以经单独授权转交本次调用的句柄。',
  },
  {
    pattern: /独立启动的 MCP 服务不会加载本机插件|MCP 和历史对话读取仍访问原来的本机数据|remote_subagent 使用内置记忆库|内置后台复盘暂停|设置 → 记忆 → Agent 使用的记忆库/,
    current: '「设置 → 记忆 → 默认记忆库」用于管理和外部 MCP。对话与复盘可以按组合选库。各自核对授权，缺少的能力不会转投内置。',
  },
  {
    pattern: /根目录只放两个文件|仍需提供合规的 `plugin\.wasm`/,
    current: '纯界面插件只含 manifest.json，WASM 包另附 plugin.wasm，JavaScript 包另附 plugin.js 和使用的包内模块。',
  },
  {
    pattern: /目前唯一可申请的额外权限|此入口尚未接入真实模型|模型渠道、长期记忆、SSH 工具和生图服务还没有向插件开放|插件接口 2\.[01234]\.0\*\*。应用版本|不能注入 HTML 或执行前端脚本|替换长期记忆、直接操作 SSH 和提供独立生图服务的接口尚未开放|现为 render_html 可视化图表|当前未提供账号登录、长期存储|列模型在本机完成，不验证账号或额度|模型插件只做协议转换/,
    current: '插件接口 2.7 支持按设备授权界面、宿主操作、Agent 扩展、服务、跨插件调用和本机自动化。脚本在独立环境运行。',
  },
  {
    pattern: /插件接口 2\.5\.0\*\*|保存权限或停用会清除该插件原有账号|重新导入、保存权限、停用|并清除它的原有账号、密钥和账号数据|停用、替换、回退和重新授权会移除|停用、重新授权、替换或回退会移除账号|卸载、换包、停用、重新授权会撤销原账号|安装、重新授权和回退都先用选定的权限试启动/,
    current: '启用中的同一包调整权限会保留账号、密钥和账号数据。停用、换包、回退或修复失效授权会移除原账号及其数据。',
  },
  {
    pattern: /卸载清除全部本机插件数据/,
    current: '卸载清除插件自身的数据，原始安装文件和已交付的附件会保留。附件由用户在设备存储中单独管理。',
  },
  {
    pattern: /plugin_guarded_handler!|plugins\/ipc\/commandRegistry\.ts|插件市场不是页|插件窗口清理挂|重扫插件|插件 `kind=ssh`/,
    current: '本机插件从设置的「工具与扩展」进入。宿主管理命令通过 tauri::generate_handler! 登记，WASM 没有窗口、通用 IPC 或 SSH 接口。',
  },
  {
    pattern: /图片必须 `image_store::copy_image` 真复制/,
    current: '分叉时复制已缓存的图片。若有未缓存图片，整组同步引用按原序号改写到新会话，不能跳过缺图。',
  },
  {
    pattern: /才允许从旧共用槽位一次性迁移到空的 Tavily 槽位/,
    current: '仅本机明确选用 Tavily 的旧配置会启动迁移。失败按本机标记重试，用户或同步改动 Brave 或 Tavily 的搜索密钥后停止重试。',
  },
  {
    pattern: /只是标题写成「子agent已交回|流式阶段那张 `hand_back` 调用卡换成交回的内容/,
    current: '本机和远端子 Agent 交回时，主模型收到的工具正文标明未完成和 continue_id。实时显示只移除本轮交回卡，在同批工具后追加报告。',
  },
  {
    pattern: /`api_key` 这类不进序列化的字段要生效|预热.*回填到渠道配置/,
    current: '渠道 Key 在密钥链模块中预热，设置快照不持有凭据。',
  },
  {
    pattern: /只有回合 `completed` 才自动发下一条|任务运行中只能排队/,
    current: '普通队列等自然完成，手动插入等当前操作完成，强制插入只在匹配的终态后续发选中的一条。',
  },
  {
    pattern: /从未切过的会话.{0,10}自动跟随全局最后一次选择|未手动选过模型的对话跟随全局最近使用/,
    current: '已有对话记住启动或新建时继承的模型，手选只改当前对话，重启后重新统一。',
  },
  {
    pattern: /首事件明确拒绝续传或 Lite 时可回退完整 HTTP/,
    current: '同一渠道按模型保留连接。首事件明确拒绝模型分配也可回退一次完整 HTTP，收到 2xx 后仅该会话和路由的当前模型冷却。',
  },
  {
    pattern: /Responses 永远无状态|不发 .previous_response_id. \/ conversation|回程票被拒 → 丢票重发一次」是唯一例外|每轮重新生成的 plan 上下文|调用方每轮重新生成的临时注入|非 tool 行不携带 toolCallId/,
    current: 'Responses 可在同一条连接上续传，明确拒绝时可回退 HTTP。任务内的计划变化随工具结果追加。',
  },
  {
    pattern: /单色布局只对明确选择的新预设生效|手机(?:切换主题时)?用局部过渡/,
    current: '所有配色共用 A 版布局。桌面和手机都从点击处圆形揭开新主题，手机只截取旧画面，保留底栏拖动。',
  },
  {
    pattern: /后台标签静默 60 秒后，把整份 xterm 缓冲|触摸、输入和画布由 .* 在挂载和唤醒时装配|回滚估算达到 4 MiB 时，隐藏满 15 秒且停更 5 秒就可以休眠|备用屏幕（vim\/tmux）、有选区、调试会话不休眠。|此类休眠期间遇到其他控制序列/,
    current: '后台画布独立释放，大回滚在隐藏后短暂停更或长期只有低速日志时可休眠。普通屏幕自定义滚动区期间不休眠。所有休眠途径遇到需要应答的控制序列都恢复解析，快照和积压输出解析完才适配当前尺寸。触摸与输入跟随终端实例。',
  },
  {
    pattern: /从 `installer_url` 开始逐个尝试|GitHub 直链优先，installer_mirrors 逐个 fallback/,
    current: '安装包直链和镜像并发试读，慢分段可切换到实测更快的源。',
  },
  {
    pattern: /写入并发仅用于独立的检查点分包和提交快照后的本机旧配置文件清理/,
    current: '图片也可以并行上传，SFTP 增量可并发写隐藏文件，正式文件仍按序发布。',
  },
  {
    pattern: /只查询已知设备发生变化的档位目录|不超过它的段只读两次|已知设备的对话或机密档已有基线，且该目录只有一条通知/,
    current: '开启机密同步且已有渠道时，配置和机密通知会触发两档联合检查。对话仍可直接读取紧邻的下一段。SFTP 首块与长度提示一致时可省去末尾确认，仍须验密。',
  },
  {
    pattern: /打开本机环境或连接服务器|连接列表顶部的「本机 Linux」|在手机上使用 Linux」/,
    current: '本机环境与 SSH 共用连接分组，安装和更新从新建菜单或设置里的「本机 Linux」进入。',
  },
  {
    pattern: /只有一个 SSH 会话且未安装组件时，直接点|服务器文件保存到手机\s*\|\s*长按文件点 \*\*复制到|⋯ → 保存到手机/,
    current: '文件页的「下载」适用于服务器和 Debian。本机 Linux 也支持用其他应用直接打开普通文件。',
  },
  {
    pattern: /粘贴和传输都使用.*sftp_atomic::SftpSession/,
    current: '共享元数据会话和独占传输会话都通过 sftp_atomic 识别手机挂载并分流改名。',
  },
  {
    pattern: /手机共享文件须用 user_pick=true|不能操作远端服务器或直接访问手机共享存储|直接点「新建」仍然添加 SSH 连接|在服务器的文件页下载，选/,
    current: 'Android 可单独开启手机互传目录，其他手机文档仍由用户选择。文件页按位置复制，新建菜单可选本机 Linux。',
  },
  {
    pattern: /客户端依次尝试 GitHub raw 和 jsDelivr|只能全拉回来再比版本|检查更新必须等所有源返回/,
    current: '主应用并发检查各源，收到 3 份有效版本或首份有效版本到达 1 秒后停止等待，取已收到的最高版本。',
  },
  {
    pattern: /手机端只有一个 xterm|移动端(无|没有)传输中心|upload\/download 仍为桌面专属工具|桌面支持多标签，还能查看进程|Android 没有本机文件上传\/下载|Android 仍可手动用 SFTP 传文件|\|\s*Agent 本机工具\s*\|\s*支持\s*\|\s*不提供\s*\|/,
    current: 'Android 支持多会话。内置 Agent 可在安装并准备好本机 Linux 后使用本机工具，对外 MCP 不提供手机文件传输。',
  },
  {
    pattern: /手动压缩拿它占位|phases\.rs::record_task_failure|loop 同时把 .AgentTask\.handed_back. 置真/,
    current: 'ConversationActivity 统一占用会话，manager 收尾时记录失败或交回，释放后再通知前端。',
  },
  {
    pattern: /自动同步[^。\n]{0,36}(?:每 60 秒一轮|2 秒防抖|停下 500 毫秒后上传)|2 秒防抖后捕获并上传|通知只能提前安排完整同步/,
    current: '本机改动停下 150 毫秒后上传。SSH 通知合并 50 毫秒后优先检查变化目录，保留定时完整检查。',
  },
  {
    pattern: /轮跑到一半不能被打断，用户命令要等它结束/,
    current: '停止 SSH 同步可中止等待建连，已经提交的进度仍会记录。',
  },
  {
    pattern: /记忆只保存在本机|机密本期不参与同步/,
    current: '对话与记忆、机密都可以单独开启同步，默认关闭。',
  },
  {
    pattern: /驱动\*\*不持有 DK\*\*去捕获|机密流的 .merge. 首次导出用的是当前时间戳/,
    current: '机密捕获前必须解锁镜像，首次合并时同名 Key 以云端为准。',
  },
  {
    pattern: /在任何模式下都会被拦下/,
    current: '内置 Agent 按当前风险规则拦截命令，用户可以修改规则。',
  },
  {
    pattern: /设置页?\s*→\s*(?:工具能力|MCP 服务|长期记忆)/,
    current: '对外 MCP 服务在「设置 → 工具与扩展」，记忆权限在「设置 → 记忆」。',
  },
  {
    pattern: /\|\s*接入外部 MCP\s*\|\s*✓\s*\|\s*—\s*\||Android 不支持接入外部 MCP/,
    current: 'Android 可在「设置 → 工具与扩展 → 外部 MCP」接入 HTTP 服务。',
  },
  {
    pattern: /stdio 可以不审批，HTTP 不行/,
    current: 'HTTP 要求访问令牌。两种接入方式下，外部 Agent 的命令都不经过 Marcel 审批。',
  },
  {
    // 2026-12-01：MobileSheet / MobileFullscreenPage / MobileStackPage 三个原语早已自带登记，
    // 这句旧规矩实际诱导出了同一层登记两次（MobileMultiHostPicker）。
    pattern: /新增浮层[^。\n]{0,40}同步注册[^。\n]{0,16}back handler/,
    current:
      '浮层建在 MobileSheet / MobileFullscreenPage / MobileStackPage 上会自动登记返回键，不要再手动登记；只有手搓浮层才要自己 registerBackHandler。',
  },
  {
    // 2026-12-05：正文上限跟着注入方式走，不再是一刀切的 600 字。
    pattern: /正文最多 600 字/,
    current: '正文上限看档位：全文带入（inject=full）最多 600 字，仅标题（inject=title）最多 2000 字。',
  },
  {
    pattern: /续派行被吸收|拿到结果才并回卡|续派卡吸收进第一张/,
    current: '首次派发处汇总完整时间线，各次续派在原位保留本次指令和结果。',
  },
  {
    // 2026-12-09：子 agent 向主 agent「提问」（ask_parent：暂停 → 回答写成工具结果 → 重开原锚点）
    // 整套换成 hand_back：以交回收尾这一轮、走正常收尾链路，续派复用普通续派。下面这些说法 /
    // 标识符只属于旧机制，别再抄回文档。
    pattern:
      /subagentAsk|parentAnswer|answersAsk|apply_parent_answer|pending_parent_ask|source_subagent|「提问中」徽标|问过 N 次|向主 agent 提问 `ask_parent`/,
    current:
      '子 agent 做不下去时用 hand_back 交回主 agent（这一轮以交回收尾），主 agent 用普通的 continue_id 续派接着做；见 agent/AGENTS.md 与 src/components/agent/AGENTS.md 里「子 agent 交回」那一条。',
  },
];

describe('文档不过时：已知过期措辞不得再出现在描述当前事实的文档里', () => {
  it('插件文档标出的当前接口与宿主实际版本一致', () => {
    const sources = import.meta.glob('/src-tauri/src/plugins/package/mod.rs', {
      query: '?raw', import: 'default', eager: true,
    }) as Record<string, string>;
    const api = Object.values(sources)[0]?.match(/pub const API_VERSION: &str = "([^"]+)"/)?.[1];
    expect(api).toBeDefined();
    expect(DOCS['/docs/plugin-api.md'].match(/插件接口 (\d+\.\d+\.\d+)/)?.[1]).toBe(api);
  });

  it('插件界面指南列出每个公开位置', () => {
    const guide = DOCS['/docs/plugin-ui.md'];
    for (const id of Object.keys(uiSlots)) expect(guide).toContain(`\`${id}\``);
  });

  it('插件手册列出 Marcel 当前通过普通协作开放的内置服务', () => {
    const sources = import.meta.glob('/src-tauri/src/plugins/native.rs', {
      query: '?raw', import: 'default', eager: true,
    }) as Record<string, string>;
    const contracts = Object.values(sources)[0]?.matchAll(/\bid:\s*"(marcel\.[^"]+)"/g);
    const ids = Array.from(contracts ?? [], ([, id]) => id);
    expect(ids.length).toBeGreaterThan(0);
    for (const file of ['/docs/plugin-api.md', '/docs/plugin-composition.md', '/docs/plugin-development.md']) {
      for (const id of ids) expect(DOCS[file], file).toContain(id);
    }
  });

  it('至少读到了 docs 与 README（glob 没坏）', () => {
    const tracked = Object.keys(DOCS).filter((f) => f.startsWith('/docs/') || f === '/README.md');
    expect(tracked.length, 'glob 没读到 docs/ 与 README.md').toBeGreaterThan(0);
  });

  it('过期措辞表里的说法都没有再出现', () => {
    const hits: string[] = [];
    for (const [file, content] of Object.entries(DOCS)) {
      for (const { pattern, current } of STALE_PHRASES) {
        const m = pattern.exec(content);
        if (!m) continue;
        const line = content.slice(0, m.index).split('\n').length;
        hits.push(`${file}:${line}  「${m[0]}」\n      现在的说法：${current}`);
      }
    }
    expect(hits, `文档里出现过期说法，请改成现在的说法：\n  ${hits.join('\n  ')}`).toEqual([]);
  });
});
