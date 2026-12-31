/**
 * 架构图纸——「谁是模块、谁可以依赖谁」的唯一来源。门卫 `architectureBoundaries.test.ts` 读它核对代码。
 *
 * ## 三件事
 *
 * 1. **模块**：一个目录（含其下全部子路径）或一个文件，归一个 id，放在某一**层**。
 *    规矩只有一条：**只能依赖同层与更低层的模块**。层号越小越底层。`layer: 'shared'` 表示
 *    谁都可以依赖它、它自己依赖谁都行（crate 根 `AppState` 就是这种：全仓都在用，不参与分层）。
 * 2. **枢纽封闭清单** `requires：被很多模块使用的模块不该随意再长出新依赖（它多认识一个模块，
 *    用它的所有模块就跟着多认识一个）。声明了 `requires` 的模块只能依赖清单里的模块。
 * 3. **正门** `facade`：别的模块只能引用它的 `mod.rs` 与文件型根，不许直接伸进内部文件
 *    （`crate::x::internal_file::Foo`）。要把内部的东西给别人用，在 `mod.rs` 里 `pub use` 转出来。
 *
 * ## 两张欠账表：只许减，不许增
 *
 * 图纸画下来那天已经存在的违规冻结在这两张表里，不要求马上修；每一条都必须**真实存在**
 * ——修掉了却不删条目，测试会红着提醒你删。新增的违规没有条目可躲，直接红。
 * - `upward`：下层依赖上层。
 * - `deepAccess`：没走正门、直接进了 facade 模块的内部文件。
 *
 * ## 测试红了怎么办
 *
 * | 报错 | 怎么办 |
 * |---|---|
 * | 新文件不属于任何模块 | 给它所在的目录登记一个模块（层号 + 一句话职责）；或把它挪进已有的模块目录 |
 * | 下层依赖上层 | 把两边都要用的东西**下沉**到两者都能用的模块。确实要保留：在 `upward` 里登记并写清原因 |
 * | 枢纽模块新增依赖 | 确认它真的需要认识那个模块；需要就在 `requires` 里加上，不需要就换条路 |
 * | 没走正门 | 改用对方 `mod.rs` 里转出来的名字；或在自己的 `mod.rs` 里加一行转出 |
 * | 欠账条目已不存在 | 删掉那条——欠账还了一部分 |
 *
 * 前端模块目前没有 `index.ts` 正门的惯例，所以没有 `facade`；那条规矩只在后端生效。
 */

export type Side = 'backend' | 'frontend';

export interface Layer {
  name: string;
  note: string;
}

export interface Module {
  /** 同一侧内唯一。子目录模块用点连接（`agent.tools`）。 */
  id: string;
  /** 一句话职责。 */
  about: string;
  /** 管哪些目录（含其下全部子路径）或文件。根路径相对、以 `/` 开头、`/` 分隔。 */
  roots: string[];
  /** 层号：只能依赖同层与更低层的模块。`'shared'` = 谁都可以依赖，不参与分层。 */
  layer: number | 'shared';
  /** 走正门：别的模块只能引用它的 `mod.rs`（目录型根）或它本身（文件型根）。 */
  facade?: true;
  /** 封闭清单：只能依赖这些模块（`shared` 模块与 `upward` 里登记过的另算）。 */
  requires?: string[];
}

export interface UpwardDebt {
  from: string;
  to: string;
  /** 引用了对方的什么（给以后还债的人看）。 */
  note: string;
}

export interface DeepAccessDebt {
  /** 引用方模块。 */
  module: string;
  /** 被直接引用的内部文件。 */
  file: string;
  note: string;
}

export interface SidePolicy {
  layers: Layer[];
  modules: Module[];
  /** 已知的「下层依赖上层」。 */
  upward: UpwardDebt[];
  /** 已知的「没走正门」。 */
  deepAccess: DeepAccessDebt[];
}

const B = '/src-tauri/src';
const W = '/src';

export const ARCHITECTURE: Record<Side, SidePolicy> = {
  backend: {
    layers: [
      { name: '基座', note: '不认识任何领域，谁都可以用' },
      { name: '领域', note: '各自独立的能力（配置、连接、同步、记忆……），彼此可以互用' },
      { name: 'agent', note: '编排层：把领域能力组织成 agent 的任务循环' },
      { name: '入口', note: '对外的门：Tauri 命令、MCP server、更新器' },
    ],
    modules: [
      {
        id: 'core',
        about: '根层公共件：错误类型、路径工具、UTF-8 跨块解码、取消登记、子资源记账、系统通知',
        roots: ['util.rs', 'android_native.rs', 'error.rs', 'utf8_carry.rs', 'cancel.rs', 'child_resources.rs', 'notification.rs'].map(
          (f) => `${B}/${f}`,
        ),
        layer: 0,
        facade: true,
      },
      {
        id: 'data',
        about: '落盘位置登记（DataSourceId）与配置写盘的唯一出口 JsonStore',
        roots: [`${B}/data`],
        layer: 0,
        facade: true,
      },
      {
        id: 'config',
        about: '连接 / 设置 / 快捷命令等配置的结构与读写，密钥链存取',
        roots: [`${B}/config`],
        layer: 1,
        requires: ['agent.risk', 'core', 'data', 'llm'],
      },
      {
        id: 'prompts',
        about: '提示词模板注册表与渲染：整份 agent 提示词、审批、片段与多机段',
        roots: [`${B}/prompts.rs`],
        layer: 0,
        facade: true,
      },
      {
        id: 'conversation_rows',
        about: '会话行的共享形状：消息行、token 用量、压缩卡片前缀',
        roots: [`${B}/conversation_rows.rs`],
        layer: 0,
        facade: true,
      },
      {
        id: 'image_store',
        about: '对话图片的落盘路径与数据 URL 缓存',
        roots: [`${B}/image_store.rs`],
        layer: 1,
        facade: true,
        requires: ['data'],
      },
      {
        id: 'llm',
        about: '模型渠道与流式请求',
        roots: [`${B}/llm`],
        layer: 1,
        requires: ['config', 'core', 'image_store', 'plugins'],
      },
      {
        id: 'linux_runtime',
        about: '安卓本机 Linux 组件的身份、协议和私有会话通道',
        roots: [`${B}/linux_runtime.rs`],
        layer: 1,
        facade: true,
        requires: ['core'],
      },
      {
        id: 'ssh',
        about: 'SSH 会话、认证与密钥库，SFTP 底层封装',
        roots: [`${B}/ssh`],
        layer: 1,
        requires: ['command_exec', 'config', 'core', 'data', 'linux_runtime'],
      },
      {
        id: 'command_exec',
        about: '命令执行的唯一出口：票据、执行器、作业、sudo',
        roots: [`${B}/command_exec`],
        layer: 1,
        facade: true,
        requires: ['config', 'core', 'data', 'ssh'],
      },
      {
        id: 'multi_host',
        about: '多机操控：把 host 参数解析成目标会话',
        roots: [`${B}/multi_host`],
        layer: 1,
        facade: true,
      },
      {
        id: 'port_forward',
        about: '本地端口转发',
        roots: [`${B}/port_forward`],
        layer: 1,
        facade: true,
      },
      {
        id: 'mcp',
        about: 'MCP 客户端：发现并调用外部 MCP server 的工具',
        roots: [`${B}/mcp`],
        layer: 1,
      },
      {
        id: 'plugins',
        about: '本机插件的兼容与授权、界面声明和调用、工具和服务选择、账号与存储、文件交付、受控网络和可中断的 WASM 实例',
        roots: [`${B}/plugins`],
        layer: 1,
        facade: true,
        requires: ['config', 'core', 'data'],
      },
      {
        id: 'skills',
        about: '用户 Skill 的发现与加载',
        roots: [`${B}/skills`],
        layer: 1,
      },
      {
        id: 'memory',
        about: '长期记忆：存取、注入、复盘',
        roots: [`${B}/memory`],
        layer: 1,
      },
      {
        id: 'sync',
        about: '同步运行时：引擎、调度、来源与账本',
        roots: [`${B}/sync`],
        layer: 1,
      },
      {
        id: 'sync.core',
        about: '同步核心的纯逻辑：时钟、镜像、差异与合并',
        roots: [`${B}/sync/core`],
        layer: 1,
      },
      {
        id: 'sync.rows',
        about: '按行同步的行格式与编解码',
        roots: [`${B}/sync/rows`],
        layer: 1,
        facade: true,
      },
      {
        id: 'sync.streams',
        about: '三条流：配置 / 对话 / 机密',
        roots: [`${B}/sync/streams`],
        layer: 1,
        facade: true,
      },
      {
        id: 'sync.storage',
        about: '远端存储适配器（WebDAV / SFTP）',
        roots: [`${B}/sync/storage`],
        layer: 1,
        facade: true,
      },
      {
        id: 'agent.risk',
        about: '命令风险评估（只做静态判定，不做隔离）',
        roots: [`${B}/agent/risk`],
        layer: 1,
        facade: true,
        requires: ['config'],
      },
      {
        id: 'agent',
        about: 'agent 核心：任务、循环、派发、审批、提示词、上下文窗口',
        roots: [`${B}/agent`],
        layer: 2,
      },
      {
        id: 'agent.conversation',
        about: '会话库：消息、分叉、归档边界',
        roots: [`${B}/agent/conversation`],
        layer: 2,
        facade: true,
      },
      {
        id: 'agent.tools',
        about: 'agent 工具实现与声明表',
        roots: [`${B}/agent/tools`],
        layer: 2,
      },
      {
        id: 'commands',
        about: 'Tauri 命令层：前端 invoke 的入口',
        roots: [`${B}/commands`],
        layer: 3,
      },
      {
        id: 'mcp_server',
        about: '对外提供服务的 MCP server',
        roots: [`${B}/mcp_server`],
        layer: 3,
      },
      {
        id: 'updater',
        about: '无感更新与 Android APK 安装',
        roots: [`${B}/updater`],
        layer: 3,
        facade: true,
      },
      {
        id: 'download',
        about: '分段下载、动态选源与续传',
        roots: [`${B}/download`],
        layer: 3,
        facade: true,
      },
      {
        id: 'root',
        about: 'crate 根：AppState 与应用装配。`eval_runner.rs` 只在测试时编译，也归这里',
        roots: [`${B}/lib.rs`, `${B}/main.rs`, `${B}/eval_runner.rs`],
        layer: 'shared',
      },
    ],
    upward: [],
    deepAccess: [
      { module: 'sync', file: `${B}/data/legacy.rs`, note: '同步启动时调 `cleanup_legacy_sync_files` 清理旧版同步文件' },
      { module: 'agent.tools', file: `${B}/command_exec/executor.rs`, note: '工具声明表用 `timeout_preview`' },
      { module: 'commands', file: `${B}/command_exec/executor.rs`, note: 'ssh 命令用 `timeout_preview`' },
      { module: 'ssh', file: `${B}/command_exec/executor.rs`, note: 'ssh/manager.rs 用 `run_raw` / `ExecOutcome` / `timeout_preview`' },
      { module: 'agent.conversation', file: `${B}/sync/rows/apply.rs`, note: '会话库经 `sync::rows::apply` 套用按行同步的差异' },
      { module: 'memory', file: `${B}/sync/rows/apply.rs`, note: '记忆库经 `sync::rows::apply` 套用按行同步的差异' },
      { module: 'agent.conversation', file: `${B}/sync/streams/conv.rs`, note: '会话库读对话流的名字常量 `CONV_STREAM`' },
      { module: 'memory', file: `${B}/sync/streams/conv.rs`, note: '记忆库读对话流的名字常量 `CONV_STREAM`' },
      { module: 'memory', file: `${B}/sync/streams/memory.rs`, note: '记忆库读记忆流的表清单 `MEMORY_TABLES`' },
      { module: 'sync', file: `${B}/sync/streams/memory.rs`, note: '同步运行时调 `memory_database` 取记忆库路径' },
      { module: 'sync', file: `${B}/sync/streams/sec.rs`, note: '同步运行时用 `SecretStreamFactory` / `SecretFactoryDeps` 组装机密流' },
    ],
  },

  frontend: {
    layers: [
      { name: '基座', note: '平台能力差异收在这一处，谁都可以用' },
      { name: 'lib', note: '领域逻辑的唯一来源：与后端通信、错误、导航、工具目录' },
      { name: '状态', note: 'store' },
      { name: 'hooks', note: 'React hooks' },
      { name: '界面', note: '桌面与移动端组件' },
    ],
    modules: [
      { id: 'platform', about: '平台服务：桌面 / 移动的能力差异', roots: [`${W}/platform`], layer: 0 },
      { id: 'lib', about: '各领域唯一来源：与后端通信、错误、导航、工具目录', roots: [`${W}/lib`], layer: 1 },
      { id: 'stores', about: 'zustand 状态仓', roots: [`${W}/stores`], layer: 2 },
      { id: 'hooks', about: 'React hooks', roots: [`${W}/hooks`], layer: 3 },
      { id: 'components', about: '桌面界面组件', roots: [`${W}/components`], layer: 4 },
      { id: 'pluginUi', about: '两端共用的插件界面位置、组合、操作和隔离页面', roots: [`${W}/components/plugins`], layer: 4 },
      { id: 'mobile', about: '移动端界面、桥接与返回键', roots: [`${W}/mobile`], layer: 4 },
      {
        id: 'root',
        about: '应用入口装配',
        roots: [`${W}/App.tsx`, `${W}/main.tsx`, `${W}/vite-env.d.ts`],
        layer: 'shared',
      },
    ],
    upward: [],
    deepAccess: [],
  },
};
