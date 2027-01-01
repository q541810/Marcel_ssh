import type { UiComponentNode, UiContribution, UiField, UiValues } from '@/lib/pluginUi';
import { acceptsComponentValue } from './pluginComponentSchema';
import { inspectView, MAX_INPUT_BYTES, readField, readPointer, readResultPath } from './pluginViewModel';

export interface ComponentInputs {
  props?: Record<string, unknown>;
  values: UiValues;
}

/** 只传可显式引用的本层字段。绝不把外层 context、操作结果、状态或整份表单交给脚本。 */
export function componentInputs(view: ReturnType<typeof inspectView>, local: UiValues, props?: Record<string, unknown>): ComponentInputs {
  const values: UiValues = Object.create(null);
  for (const [id, field] of view.fields) {
    if (!field.shared && !view.privateFields.has(id)) values[id] = local[id];
  }
  return { values, props };
}

const token = /\{\{\s*(props|values)\.([^\s{}]+)\s*\}\}/g;
const exact = /^\{\{\s*(props|values)\.([^\s{}]+)\s*\}\}$/;

/** 只解释清单中的模板，插入的数据永不二次展开。单独引用保留 JSON 类型；拼接时转文字。
 * 每次引用按展开后的大小扣费，防止多层组件将同一对象指数复制。 */
export function componentPayload(template: Record<string, unknown> | undefined, input: ComponentInputs) {
  let remaining = MAX_INPUT_BYTES;
  function resolve(name: string, path: string) {
    const value = name === 'props' ? readResultPath(input.props, path) : readField(input.values, path);
    if (value === undefined || (remaining -= JSON.stringify(value).length) < 0) throw new Error('组件参数不可用');
    return value;
  }
  function expand(data: unknown): unknown {
    if (typeof data === 'string') {
      const single = exact.exec(data);
      if (single) return resolve(single[1], single[2]);
      return data.replace(token, (_, name: string, path: string) => {
        const value = resolve(name, path);
        return value === null ? '' : typeof value === 'object' ? JSON.stringify(value) : String(value);
      });
    }
    if (Array.isArray(data)) return data.map(expand);
    if (data && typeof data === 'object') {
      return Object.fromEntries(Object.keys(data).map((key) => [key, expand(readField(data, key))]));
    }
    return data;
  }
  try {
    const value = expand(template ?? {});
    const text = JSON.stringify(value);
    if (text.length <= MAX_INPUT_BYTES && new TextEncoder().encode(text).length <= MAX_INPUT_BYTES) return value;
  } catch {
    // 仅向用户提示参数不符合声明，不显示原始内容。
  }
  return undefined;
}

export function fieldAccepts(field: UiField | undefined, value: unknown): value is string | boolean {
  if (!field || field.shared) return false;
  if (field.kind === 'toggle') return typeof value === 'boolean';
  if (typeof value !== 'string') return false;
  if (field.kind === 'select') return field.options.includes(value);
  return !!field.multiline || !/[\r\n]/.test(value);
}

/** 校验整个事件而非只检查选中的字段。脚本和原生控件共用同一个回填边界。 */
export function receiveComponentEvent(definition: UiContribution, node: UiComponentNode, event: string,
  payload: unknown, fields: ReadonlyMap<string, UiField>, update: (field: string, value: string | boolean) => void) {
  const schema = definition.events && readField(definition.events, event) !== undefined
    ? definition.events[event] : undefined;
  if (!schema || !acceptsComponentValue(schema, payload)) return false;
  if (!node.on || !readField(node.on, event)) return true;
  const { field, path } = node.on[event];
  const value = readPointer(payload, path ?? '/value');
  if (!fieldAccepts(fields.get(field), value)) return false;
  update(field, value);
  return true;
}
