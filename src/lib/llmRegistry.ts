// 多渠道多模型注册表 —— 前端共享辅助（桌面端 / 移动端共用）。
//
// 职责：把 AppSettings.llmRegistry（渠道 / 模型 / 槽位）上的纯函数操作收敛到
// 一处，避免桌面与移动端各自实现一套「找默认模型」「级联删除」「生成 ID」等
// 逻辑。所有函数都是不可变的（返回新对象），配合 settingsStore.update 使用。

import type {
  ApiProtocol,
  ChannelConfig,
  LlmRegistry,
  ModelEntry,
  ModelSlots,
  NetPolicy,
} from '@/lib/types';

/** 接口协议的取值（与后端 `llm::registry::ApiProtocol::as_str` 同值）。 */
export const API_PROTOCOL_CHAT: ApiProtocol = 'chat-completions';
export const API_PROTOCOL_RESPONSES: ApiProtocol = 'responses';
export const API_PROTOCOL_PLUGIN: ApiProtocol = 'plugin';

export const MODEL_ROUTING_SETTING = {
  label: '插件路由候选',
  description: '仅此设备，其他设备需单独选择。在「本机插件」或「插件组合」里选用模型路由后，插件可建议切换到勾选的模型。每次切换都要你确认，只影响本次主对话任务。',
};

// 老客户端只接受 HTTP(S) 渠道配置。保留地址只用作本地绑定标识，不是真实服务地址。
const PLUGIN_HOST = 'marcel-plugin.invalid';
const PLUGIN_PREFIX = `https://${PLUGIN_HOST}/`;
const MODEL_BINDING_PREFIX = 'marcel-model-v26-';
const PLUGIN_IDENTIFIER = /^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/;

/** 2.5 只接受单段标识。使用 ASCII 插件 ID 的字节长度分隔两段，允许双方各自包含连字符。 */
export function pluginChannelUrl(id: string, providerId?: string): string {
  return PLUGIN_PREFIX + (providerId === undefined ? id : `${MODEL_BINDING_PREFIX}${id.length}-${id}-${providerId}`);
}

/** 保留前缀只接受规范编码，不能把损坏或嵌套的绑定解释成某个插件的默认模型。 */
export function pluginChannelParts(id: string) {
  if (!PLUGIN_IDENTIFIER.test(id)) return null;
  if (!id.startsWith(MODEL_BINDING_PREFIX)) return { id, pluginId: id, providerId: undefined };
  const separator = id.indexOf('-', MODEL_BINDING_PREFIX.length);
  if (separator < 0) return null;
  const size = id.slice(MODEL_BINDING_PREFIX.length, separator);
  if (!/^[1-9][0-9]*$/.test(size)) return null;
  const end = separator + 1 + Number(size);
  if (!Number.isSafeInteger(end) || id[end] !== '-') return null;
  const pluginId = id.slice(separator + 1, end);
  const providerId = id.slice(end + 1);
  if (!PLUGIN_IDENTIFIER.test(pluginId) || !PLUGIN_IDENTIFIER.test(providerId) ||
      pluginId.startsWith(MODEL_BINDING_PREFIX) || providerId.startsWith(MODEL_BINDING_PREFIX)) return null;
  return { id, pluginId, providerId };
}

export function pluginChannelBinding(baseUrl: string | null | undefined) {
  // 与后端 plugin_channel_id 一样按原字符串核对，拒绝空白、端口、转义和路径归一化。
  return baseUrl?.startsWith(PLUGIN_PREFIX) ? pluginChannelParts(baseUrl.slice(PLUGIN_PREFIX.length)) : null;
}

export function pluginChannelId(baseUrl: string | null | undefined): string | null {
  return pluginChannelBinding(baseUrl)?.id ?? null;
}

export function isPluginAddress(baseUrl: string | null | undefined): boolean {
  if (!baseUrl) return false;
  try {
    return new URL(baseUrl).hostname.replace(/\.+$/, '').toLowerCase() === PLUGIN_HOST;
  } catch {
    return false;
  }
}

/** 只要一边命中就隔离普通渠道凭据，实际使用还需核对协议与插件标识。 */
export function isPluginChannel(channel: ChannelConfig | undefined): boolean {
  return channelApiProtocol(channel) === API_PROTOCOL_PLUGIN || isPluginAddress(channel?.baseUrl);
}

/**
 * 渠道实际使用的协议：**缺失或不认识的值一律当 Chat Completions**（与后端
 * `ApiProtocol::from_config_value` 同口径——渠道配置跨设备同步，别的设备可能用更新的
 * 版本写来新的取值）。界面与提交都走这里，别在别处比较字面量。
 */
export function channelApiProtocol(channel: Pick<ChannelConfig, 'apiProtocol'> | undefined): ApiProtocol {
  const protocol = channel?.apiProtocol?.trim();
  if (protocol === API_PROTOCOL_PLUGIN) return API_PROTOCOL_PLUGIN;
  return protocol === API_PROTOCOL_RESPONSES
    ? API_PROTOCOL_RESPONSES
    : API_PROTOCOL_CHAT;
}

/** 「接口协议」下拉的一项（桌面 `ui/Select` 与手机 `MobileSelect` 都接受这个形状）。 */
export interface ApiProtocolOption {
  value: ApiProtocol;
  label: string;
  /** 选项下方的一行小字：选了会怎样。 */
  hint?: string;
}

/** 「接口协议」下拉的选项（桌面 / 手机共用一份文案）。 */
export const API_PROTOCOL_OPTIONS: ApiProtocolOption[] = [
  {
    value: API_PROTOCOL_CHAT,
    label: 'Chat Completions',
    hint: 'OpenAI 兼容接口，绝大多数渠道用这个',
  },
  {
    value: API_PROTOCOL_RESPONSES,
    label: 'Responses',
    hint: 'OpenAI 新接口；GPT-5.4 起的推理模型带思考强度调工具需要它',
  },
];

/** 该协议接在 Base URL 后面的路径（后端 `LlmHttp::url` 拼的是同一段）。 */
export function apiProtocolPath(protocol: ApiProtocol): string {
  if (protocol === API_PROTOCOL_PLUGIN) return '';
  return protocol === API_PROTOCOL_RESPONSES ? '/responses' : '/chat/completions';
}

/** 给人看的完整请求地址：Base URL 去掉末尾斜杠 + 协议路径。
 *  「协议」这个词太抽象，界面上直接让人看到请求会发到哪。 */
export function apiProtocolEndpoint(baseUrl: string, protocol: ApiProtocol): string {
  if (protocol === API_PROTOCOL_PLUGIN || isPluginAddress(baseUrl)) return '';
  return baseUrl.trim().replace(/\/+$/, '') + apiProtocolPath(protocol);
}

/** 生成稳定唯一 ID（uuid v4）。 */
export function newId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  // 兜底（非安全上下文等场景）
  return 'id-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 10);
}

/** 默认全局网络与重试策略（与后端 NetPolicy serde default 对齐）。 */
export function defaultNetPolicy(): NetPolicy {
  return {
    maxRetries: 1,
    retryDelaySecs: 5,
    retryHttpStatuses: '408, 429, 500-599',
    firstByteTimeoutSecs: 60,
    retryOnTimeout: true,
  };
}

export function emptyRegistry(): LlmRegistry {
  return {
    channels: [],
    models: [],
    slots: emptySlots(),
    // 子agent 候选清单：默认空（不向 LLM 暴露 model 参数，子agent 恒继承会话模型）
    subagentModels: [],
    routingModelIds: [],
    netPolicy: defaultNetPolicy(),
  };
}

export function emptySlots(): ModelSlots {
  return { modelApprovalModelId: '', summarizerModelId: '', memoryModelId: '' };
}

export function findChannel(r: LlmRegistry, channelId: string): ChannelConfig | undefined {
  return r.channels.find((c) => c.id === channelId);
}

export function findModel(r: LlmRegistry, modelId: string): ModelEntry | undefined {
  return r.models.find((m) => m.id === modelId);
}

/** 模型展示标签：displayName 优先，否则 modelName。 */
export function modelLabel(model: ModelEntry | undefined): string {
  if (!model) return '';
  return (model.displayName ?? '').trim() !== '' ? model.displayName!.trim() : model.modelName;
}

/** 槽位选择器用的完整标签：`展示名 · 渠道名`。 */
export function modelFullLabel(r: LlmRegistry, modelId: string): string {
  const m = findModel(r, modelId);
  if (!m) return '';
  const label = modelLabel(m);
  const ch = findChannel(r, m.channelId);
  return ch ? `${label} · ${ch.name}` : label;
}

/**
 * 子agent 候选行「已选模型」的完整显示名 + 状态标注（桌面/移动端共享，
 * 两端用同一套话解释「这条候选为什么不参与派发」）。
 *
 * - 被其他候选行占用 → `（与其他候选重复）`
 * - 渠道已禁用 → `（渠道已禁用）`
 * - 模型不存在（手改配置的悬挂引用）→ null（调用方显示「已失效的模型」）
 */
export function candidateRowModelLabel(
  r: LlmRegistry,
  modelId: string,
  occupiedElsewhere: ReadonlySet<string>,
): string | null {
  const m = findModel(r, modelId);
  if (!m) return null;
  const base = modelFullLabel(r, modelId);
  if (occupiedElsewhere.has(modelId)) return `${base}（与其他候选重复）`;
  const ch = findChannel(r, m.channelId);
  if (ch && !ch.enabled) return `${base}（渠道已禁用）`;
  return base;
}

/**
 * 当前模型名是否在其它渠道存在同名模型。
 *
 * 用于输入框触发器消歧：跨渠道同名时（如「DeepSeek 官方」与「硅基流动」
 * 都有 deepseek-chat），只显示模型名会无法区分，需要带渠道名前缀。
 */
export function modelNameDuplicatedInOtherChannels(
  r: LlmRegistry,
  model: ModelEntry | undefined,
): boolean {
  if (!model) return false;
  const name = model.modelName.trim();
  if (!name) return false;
  return r.models.some(
    (m) =>
      m.id !== model.id &&
      m.modelName.trim() === name &&
      m.channelId !== model.channelId,
  );
}

/**
 * 输入框触发器的模型标签：仅当模型名在其它渠道也有同名时才显示
 * `渠道名/模型名` 消歧；否则只显示模型名（窄空间不重复供应商名）。
 */
export function modelPickerTriggerLabel(
  r: LlmRegistry,
  model: ModelEntry | undefined,
): string {
  if (!model) return '';
  if (modelNameDuplicatedInOtherChannels(r, model)) {
    const ch = findChannel(r, model.channelId);
    return ch ? `${ch.name}/${modelLabel(model)}` : modelLabel(model);
  }
  return modelLabel(model);
}

export function modelsOfChannel(r: LlmRegistry, channelId: string): ModelEntry[] {
  return r.models.filter((m) => m.channelId === channelId);
}

/**
 * 当前会话/全局生效的主模型：
 * `sessionModelId`（会话级内存记忆，可选）> 全局最近使用 lastUsedModelId > 第一个模型。
 * 与后端解析优先级一致：会话记忆 → last_used → 首个可用。
 */
export function effectiveModel(
  r: LlmRegistry,
  sessionModelId?: string | null,
): ModelEntry | undefined {
  if (sessionModelId) {
    const m = findModel(r, sessionModelId);
    if (m) return m;
  }
  return effectiveDefaultModel(r);
}

/** 有效主模型 ID（会话记忆 → lastUsed → 首个；无模型 = ''）。 */
export function effectiveModelId(
  r: LlmRegistry,
  sessionModelId?: string | null,
): string {
  return effectiveModel(r, sessionModelId)?.id ?? '';
}

/**
 * 全局兜底主模型：全局最近使用（lastUsedModelId）优先；为空/失效回落
 * 第一个模型（与后端 default_model 一致）。只依赖全局设置，不感知会话。
 */
export function effectiveDefaultModel(r: LlmRegistry): ModelEntry | undefined {
  if (r.lastUsedModelId) {
    const m = findModel(r, r.lastUsedModelId);
    if (m) return m;
  }
  return r.models[0];
}

/** 有效默认模型 ID（lastUsed 为空时 = 第一个模型的 id；无模型 = ''）。 */
export function effectiveDefaultModelId(r: LlmRegistry): string {
  return effectiveDefaultModel(r)?.id ?? '';
}

/** 当前主模型是否支持图片输入（AgentPanel / taskStore 的 vision 来源）。 */
export function currentVision(r: LlmRegistry, sessionModelId?: string | null): boolean {
  return effectiveModel(r, sessionModelId)?.vision ?? false;
}

/** 新建一个渠道（生成 ID，默认启用）。网络策略走全局，渠道不再持有。 */
export function createChannel(name: string, baseUrl: string): ChannelConfig {
  return {
    id: newId(),
    name,
    baseUrl,
    apiKey: '',
    enabled: true,
    apiProtocol: API_PROTOCOL_CHAT,
  };
}

/** 新建一个模型条目（归属指定渠道）。
 *  采样温度不在这里：请求体默认不发送 temperature，需要固定就用
 *  `extraBody` 写 `{"temperature": 0.7}`。 */
export function createModel(channelId: string, modelName: string): ModelEntry {
  return {
    id: newId(),
    channelId,
    modelName,
    displayName: '',
    vision: false,
    contextWindow: 0,
    extraBody: null,
    reasoningEfforts: [],
    demoteNonLeadingSystem: false,
  };
}

/** 模型声明的可用思考强度档位（归一化去重；空 = 未启用）。 */
export function modelReasoningEfforts(model: ModelEntry | undefined): string[] {
  if (!model) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const e of model.reasoningEfforts ?? []) {
    const t = e.trim();
    if (t && !seen.has(t)) {
      seen.add(t);
      out.push(t);
    }
  }
  return out;
}

/** 会话当前生效模型的思考档位是否可用（即模型声明了且含该档位）。 */
export function effortValidForModel(
  model: ModelEntry | undefined,
  effort: string | null | undefined,
): boolean {
  if (!effort) return false;
  return modelReasoningEfforts(model).includes(effort);
}

/**
 * 按 id 去重模型条目（保留每个 id 的「最后一次出现」并维持原有相对顺序）。
 *
 * 语义说明：历史「保存渠道」合并逻辑（已修复，见 mergeChannelModels）曾把
 * 该渠道仍保留在草稿里的旧模型原样保留、又整体追加草稿，产生同 id 重复
 * 条目。重复中靠后的条目通常是草稿中较新的编辑版本（编辑 = 保留原 id 的
 * 新对象），因此去重保留最后出现者，避免丢掉用户最近的编辑。
 * 无 id 的条目不丢弃（保持原样，交由后端校验拦截）。
 */
export function dedupeModelEntries(models: ModelEntry[]): ModelEntry[] {
  const lastSeen = new Map<string, number>();
  models.forEach((m, i) => {
    if (m && m.id) lastSeen.set(m.id, i);
  });
  return models.filter((m, i) => !m || !m.id || lastSeen.get(m.id) === i);
}

/** 保留候选顺序。仅删除已不存在的模型，渠道禁用或本机插件不可用时仍能看到并撤销选择。 */
export function normalizeRoutingModelIds(
  ids: LlmRegistry['routingModelIds'],
  models: readonly ModelEntry[],
): string[] {
  if (!Array.isArray(ids) || !ids.length) return [];
  const remaining = new Set(models.map((m) => m.id));
  return ids.filter((id) => typeof id === 'string' && id.trim() !== '' && remaining.delete(id));
}

/** 与后端 retain_local_routing 一致。同步发生在勾选与保存之间时，后端还看不到这次选择。 */
export function retainRoutingModelIds(previous: LlmRegistry, next: LlmRegistry): string[] {
  if (!previous.routingModelIds?.length) return [];
  const before = new Map(previous.models.map((m) => [m.id, m]));
  const after = new Map(next.models.map((m) => [m.id, m]));
  // 旧版空协议等同于 Chat。未知的新协议仍按原值比较，避免兼容回退误判为原协议。
  const protocol = (c: ChannelConfig) => c.apiProtocol?.trim() || API_PROTOCOL_CHAT;
  return normalizeRoutingModelIds(previous.routingModelIds, next.models).filter((id) => {
    const old = before.get(id);
    const model = after.get(id);
    if (!old || !model || old.channelId !== model.channelId || old.modelName !== model.modelName ||
      old.extraBody?.model !== model.extraBody?.model) return false;
    const a = findChannel(previous, old.channelId);
    const b = findChannel(next, model.channelId);
    return !!a && !!b && a.baseUrl.trim() === b.baseUrl.trim() && protocol(a) === protocol(b);
  });
}

/**
 * 保存渠道后合并模型列表（桌面端 / 移动端共用，替代两处重复的手写合并）。
 *
 * 规则：
 * - 该渠道的模型**整体替换**为草稿（旧列表里被删掉的模型不再保留）；
 * - 其它渠道的模型原样保留，相对顺序不变；
 * - 合并结果按 id 去重（保留最后出现者，防御旧损坏数据/草稿自带重复）；
 * - 清理指向被删除模型的槽位引用与全局最近使用；
 * - 新建渠道且尚无最近使用模型时，把草稿第一个模型设为最近使用（与旧行为一致）。
 *
 * 修复背景：旧实现 `otherModels` 用 `keptModelIds.has(m.id)` 把本渠道仍在
 * 草稿中的旧模型也保留，随后又整体追加草稿 → 每次保存渠道都会把该渠道
 * 每个保留模型复制成同 id 两条（表现为模型选择器里同一模型出现两次）。
 */
export function mergeChannelModels(
  r: LlmRegistry,
  channel: ChannelConfig,
  draftModels: ModelEntry[],
): LlmRegistry {
  const isNew = !r.channels.some((c) => c.id === channel.id);
  const channels = isNew
    ? [...r.channels, channel]
    : r.channels.map((c) => (c.id === channel.id ? channel : c));

  // 本渠道模型整体替换为草稿；其余渠道原样保留；同 id 只留最后一条。
  const merged = [
    ...r.models.filter((m) => m.channelId !== channel.id),
    ...draftModels,
  ];
  const models = dedupeModelEntries(merged);

  // 槽位清理：被删除的模型若被槽位引用则清空
  const slotTargets = new Set(models.map((m) => m.id));
  const slots = { ...r.slots };
  if (!slotTargets.has(slots.modelApprovalModelId)) slots.modelApprovalModelId = '';
  if (!slotTargets.has(slots.summarizerModelId)) slots.summarizerModelId = '';
  if (slots.memoryModelId && !slotTargets.has(slots.memoryModelId)) slots.memoryModelId = '';

  // 子agent 候选清理：指向被删模型的候选整条移除（与槽位清理同批发生）
  const subagentModels = (r.subagentModels ?? []).filter((c) => slotTargets.has(c.modelId));

  // 最近使用清理：被删模型若是全局最近使用则清空（解析回落第一个模型）
  let lastUsedModelId =
    r.lastUsedModelId && !slotTargets.has(r.lastUsedModelId)
      ? ''
      : r.lastUsedModelId;
  // 新建第一个渠道且尚无全局最近使用模型时，自动把第一个模型设为最近使用
  if (isNew && !lastUsedModelId && draftModels[0]) {
    lastUsedModelId = draftModels[0].id;
  }

  const next = { ...r, channels, models, slots, subagentModels, lastUsedModelId };
  return { ...next, routingModelIds: retainRoutingModelIds(r, next) };
}

/**
 * 把渠道在数组里上移/下移一位（影响设置页列表、模型选择器分组顺序）。
 * 数组顺序就是展示顺序（与连接列表同口径），无需 position 字段。
 * 到边界或 id 不存在时原样返回（不触发落盘）。
 */
export function shiftChannel(
  r: LlmRegistry,
  channelId: string,
  delta: -1 | 1,
): LlmRegistry {
  const index = r.channels.findIndex((c) => c.id === channelId);
  if (index < 0) return r;
  const to = index + delta;
  if (to < 0 || to >= r.channels.length) return r;
  const channels = r.channels.slice();
  const [moved] = channels.splice(index, 1);
  channels.splice(to, 0, moved);
  return { ...r, channels };
}

/** 删除渠道：级联删除其模型，并清理指向被删模型的槽位与最近使用。返回新 registry。 */
export function removeChannel(r: LlmRegistry, channelId: string): LlmRegistry {
  const removedModelIds = new Set(
    r.models.filter((m) => m.channelId === channelId).map((m) => m.id),
  );
  return clearModelReferences(
    {
      ...r,
      channels: r.channels.filter((c) => c.id !== channelId),
      models: r.models.filter((m) => m.channelId !== channelId),
    },
    removedModelIds,
  );
}

/** 删除单个模型：清理指向它的槽位与最近使用。返回新 registry。 */
export function removeModel(r: LlmRegistry, modelId: string): LlmRegistry {
  return clearModelReferences(
    {
      ...r,
      models: r.models.filter((m) => m.id !== modelId),
    },
    new Set([modelId]),
  );
}

function clearSlotsForRemoved(slots: ModelSlots, removedIds: Set<string>): ModelSlots {
  const next = { ...slots };
  if (removedIds.has(next.modelApprovalModelId)) next.modelApprovalModelId = '';
  if (removedIds.has(next.summarizerModelId)) next.summarizerModelId = '';
  if (next.memoryModelId && removedIds.has(next.memoryModelId)) next.memoryModelId = '';
  return next;
}

/** 删除模型后清理 registry 顶层引用（lastUsed + 槽位 + 子agent 与路由候选）。 */
export function clearModelReferences(
  r: LlmRegistry,
  removedIds: Set<string>,
): LlmRegistry {
  return {
    ...r,
    lastUsedModelId:
      r.lastUsedModelId && removedIds.has(r.lastUsedModelId) ? '' : r.lastUsedModelId,
    slots: clearSlotsForRemoved(r.slots, removedIds),
    // 指向被删模型的候选整条移除（与槽位清理同口径）
    subagentModels: (r.subagentModels ?? []).filter((c) => !removedIds.has(c.modelId)),
    routingModelIds: (r.routingModelIds ?? []).filter((id) => !removedIds.has(id)),
  };
}

/** 设置槽位后自动清理失效引用（防悬挂）。返回新 registry。 */
export function setSlot(r: LlmRegistry, key: keyof ModelSlots, modelId: string): LlmRegistry {
  const slots = { ...r.slots, [key]: modelId };
  return { ...r, slots };
}

/**
 * 按渠道（提供商）分组的模型选择项，供模型选择列表/下拉使用。
 *
 * 结构：`[{ label: 渠道名, options: [{ value: 模型id, label: 模型展示名 }] }]`。
 * 只包含启用渠道（禁用渠道的模型不可选，避免选到解析会失败的模型）。
 * 渠道内保持注册顺序；无模型的渠道不出现。
 */
export function modelOptionsByChannel(r: LlmRegistry): {
  label: string;
  options: { value: string; label: string }[];
}[] {
  return r.channels
    .filter((c) => c.enabled)
    .map((c) => ({
      label: c.name,
      options: modelsOfChannel(r, c.id).map((m) => ({
        value: m.id,
        label: modelLabel(m),
      })),
    }))
    .filter((g) => g.options.length > 0);
}

/** 校验渠道名是否重复（排除自身）。返回重复的渠道名或 null。 */
export function duplicateChannelName(
  r: LlmRegistry,
  name: string,
  excludeId?: string,
): string | null {
  const trimmed = name.trim();
  if (!trimmed) return null;
  const hit = r.channels.find((c) => c.name.trim() === trimmed && c.id !== excludeId);
  return hit ? hit.name : null;
}

/** 校验渠道下模型名是否重复（排除自身）。返回重复的模型名或 null。 */
export function duplicateModelName(
  r: LlmRegistry,
  channelId: string,
  modelName: string,
  excludeId?: string,
): string | null {
  const trimmed = modelName.trim();
  if (!trimmed) return null;
  const hit = r.models.find(
    (m) => m.channelId === channelId && m.modelName.trim() === trimmed && m.id !== excludeId,
  );
  return hit ? hit.modelName : null;
}
