import type { UiContext, UiNode, UiValues } from '@/lib/pluginUi';
import { isLocalHostOperation } from '@/lib/pluginHost';

/** 只收集当前入口的字段。content 和 slot 所在的另一个表单各自保管输入。 */
function describeView(root: UiNode) {
  const defaults: UiValues = Object.create(null);
  const contentPath = new Set<UiNode>();
  const sharedFields = new Map<string, string>();
  const displays = new Set<string>();
  let allowsPublish = true;
  function visit(node: UiNode) {
    switch (node.kind) {
      case 'stack':
      case 'row':
        for (const child of node.children) {
          visit(child);
          if (contentPath.has(child)) contentPath.add(node);
        }
        break;
      case 'content':
      case 'native':
        contentPath.add(node);
        break;
      case 'host':
        // 与安装校验同源。含宿主私有结果的表单不能将后续回声发布给其他入口。
        if (!isLocalHostOperation(node.operation)) allowsPublish = false;
        break;
      case 'input':
        if (node.shared) sharedFields.set(node.id, node.shared);
        defaults[node.id] = node.initial ?? '';
        break;
      case 'select':
        if (node.shared) sharedFields.set(node.id, node.shared);
        defaults[node.id] = node.initial ?? node.options[0];
        break;
      case 'toggle':
        if (node.shared) sharedFields.set(node.id, node.shared);
        defaults[node.id] = node.initial ?? false;
        break;
      case 'shared':
        displays.add(node.key);
        break;
    }
  }
  visit(root);
  return { defaults, contentPath, allowsPublish, sharedFields, displays };
}

const views = new WeakMap<UiNode, ReturnType<typeof describeView>>();

/** 同一份不可变声明可同时挂在数十条消息上，表单和共享状态共用解析结果。 */
export function inspectView(root: UiNode) {
  let view = views.get(root);
  if (!view) {
    view = describeView(root);
    views.set(root, view);
  }
  return view;
}

export function parseResult(output: string): unknown {
  if (!output) return '';
  try {
    return JSON.parse(output);
  } catch {
    return output;
  }
}

export function readField(value: unknown, key: string): unknown {
  if (!value || typeof value !== 'object') return undefined;
  // 只读 JSON 的自有数据字段。不能沿着 constructor 等名字去取原型或执行 getter。
  return Object.getOwnPropertyDescriptor(value, key)?.value;
}

/** 与后端 valid_pointer 一致，JSON Pointer 只读取自有数据属性。 */
export function readPointer(root: unknown, path = ''): unknown {
  if (path === '') return root;
  if (!path.startsWith('/') || /~(?![01])/.test(path)) return undefined;
  let value = root;
  for (const part of path.slice(1).split('/')) {
    const key = part.replace(/~1/g, '/').replace(/~0/g, '~');
    if (Array.isArray(value) && !/^(?:0|[1-9]\d*)$/.test(key)) return undefined;
    value = readField(value, key);
  }
  return value;
}

export function readResultPath(value: unknown, path: string): unknown {
  for (const key of path.split('.')) value = readField(value, key);
  return value;
}

interface Bindings {
  context: UiContext;
  values: UiValues;
  result: unknown;
  output: string;
}

// 与 WASM 共享缓冲区上限相同。更小的实际 bufferBytes 由宿主按本次修订核对。
const MAX_INPUT_BYTES = 1024 * 1024;
const expression = /\{\{\s*(context|values|result|output)(?:\.([^\s{}]+))?\s*\}\}/g;

/** 用同一套模板语法阻止用户把过期结果写入草稿或提交给其他服务。 */
export function referencesResult(input?: string) {
  if (!input) return false;
  for (const [, name] of input.matchAll(expression)) {
    if (name === 'output' || name === 'result') return true;
  }
  return false;
}

/** 一次替换，不求值也不再解析插入的字符串。只在 JSON 结果中按点分层，
 * 表单 ID 本身允许带点。累计检查展开量，避免一份 1 MiB 回包被模板复制几千次。 */
export function viewTemplate(data: Bindings, remaining = MAX_INPUT_BYTES * 4) {
  return (source: string) => source.replace(
    expression,
    (_, name: keyof Bindings, path?: string) => {
      let value: unknown = data[name];
      if (path) value = name === 'result' ? readResultPath(value, path) : readField(value, path);
      const text = value == null ? '' : typeof value === 'object' ? JSON.stringify(value) : String(value);
      remaining -= text.length;
      if (remaining < 0) throw new Error('插件界面展开的文本过长');
      return text;
    },
  );
}

/** 不截断用户输入。过大时保留表单供用户编辑，避免提交残缺的请求。 */
export function actionInput(template: string | undefined, data: Bindings): string | null {
  try {
    const text = template === undefined
      ? JSON.stringify({ context: data.context, values: data.values })
      : viewTemplate(data, MAX_INPUT_BYTES)(template);
    return text.length <= MAX_INPUT_BYTES && new TextEncoder().encode(text).length <= MAX_INPUT_BYTES
      ? text : null;
  } catch {
    return null;
  }
}
