import { createElement, type ChangeEvent, type MouseEvent, type ReactNode } from 'react';
import { defaultTreeAdapter, html, parseFragment, type DefaultTreeAdapterTypes } from 'parse5';
import type { UiValues } from '@/lib/pluginUi';
import { webDrawing } from './pluginWebDrawing';

type Node = DefaultTreeAdapterTypes.ChildNode;
type Element = DefaultTreeAdapterTypes.Element;
type Bridge = {
  pending: boolean;
  notify?: (event: string) => void;
} & ({
  output: string;
  actions: readonly string[];
  run: (action: string, input?: string) => void;
} | {
  emit: (event: string, value: Record<string, unknown>) => void;
});
type Render = (bridge: Bridge) => ReactNode;

// 不把字符串交给浏览器解析。源 HTML 和脚本返回的 HTML 都只能生成以下控件，
// 不支持地址、内联样式、事件属性、自定义元素或可导航元素。组件绘图另按几何白名单重建。
const containers = new Set([
  'main', 'section', 'nav', 'article', 'aside', 'header', 'footer', 'div', 'span',
  'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'p', 'hr', 'br', 'strong', 'em', 'b', 'i', 's',
  'u', 'del', 'ins', 'sub', 'sup', 'small', 'mark', 'time', 'abbr', 'pre', 'code',
  'kbd', 'samp', 'blockquote', 'figure', 'figcaption', 'ol', 'ul', 'li', 'dl', 'dt', 'dd',
  'table', 'caption', 'thead', 'tbody', 'tfoot', 'tr', 'th', 'td', 'details', 'summary',
  'label', 'fieldset', 'legend', 'output', 'progress', 'meter',
]);
const inputTypes = new Set(['text', 'search', 'number', 'range', 'checkbox']);

function attrsOf(element: Element): Record<string, string | undefined> {
  const attrs = Object.create(null);
  for (const attr of element.attrs) {
    if (!attr.namespace) attrs[attr.name] = attr.value;
  }
  return attrs;
}

function textOf(node: Element) {
  return node.childNodes.map(child => 'value' in child ? child.value : '').join('');
}

// data-value 只能是可交给父组件按 Schema 校验的 JSON 对象，不能由超深对象耗尽宿主栈。
function eventValue(source: string): Record<string, unknown> | null {
  function valid(value: unknown, depth: number): boolean {
    if (depth > 64) return false;
    if (value && typeof value === 'object') return Object.values(value).every(v => valid(v, depth + 1));
    return typeof value !== 'number' || Number.isFinite(value);
  }
  try {
    const value = JSON.parse(source);
    return value && typeof value === 'object' && !Array.isArray(value) && valid(value, 0) ? value : null;
  } catch {
    return null;
  }
}

/** 每次解析生成一组独立控件。保留同名字段的用户编辑，不向脚本暴露 DOM。 */
export function parseWebMarkup(source: string, previous: UiValues = {}) {
  const values: UiValues = Object.create(null);
  let outputs = 0;
  // 动态页面可能由极短的脚本生成。先限解析器建树开销，再限制 React 递归深度。
  let remaining = 4096;
  const fragment = parseFragment(source, {
    treeAdapter: {
      ...defaultTreeAdapter,
      createElement(...args) {
        if (--remaining < 0) throw new Error('插件页面的元素过多，请减少内容。');
        return defaultTreeAdapter.createElement(...args);
      },
    },
  });

  function field(name: string, initial: string | boolean) {
    if (name in values) throw new Error('插件页面中有重名的输入项，请检查插件。');
    values[name] = Object.prototype.hasOwnProperty.call(previous, name) &&
      typeof previous[name] === typeof initial ? previous[name] : initial;
    return values[name];
  }

  function read(node: Node, index: number, depth: number): Render {
    if (depth > 64) throw new Error('插件页面嵌套过深，请简化布局。');
    if ('value' in node) {
      const text = node.value;
      return () => text;
    }
    if (!('tagName' in node)) return () => null;
    if (node.namespaceURI === html.NS.SVG && node.tagName === 'svg') {
      let drawing: ReactNode;
      return bridge => {
        if (!('emit' in bridge)) return null;
        if (drawing === undefined) drawing = webDrawing(node, index, attrsOf);
        return drawing;
      };
    }
    if (node.namespaceURI !== html.NS.HTML) return () => null;
    const tag = node.tagName === 'form' ? 'div' : node.tagName;
    const attr = attrsOf(node);
    const common = {
      id: attr.id, className: attr.class, title: attr.title,
      hidden: 'hidden' in attr, 'aria-label': attr['aria-label'],
    };
    const disabled = 'disabled' in attr;
    const name = attr.name || attr.id;
    const key = name ? `field:${name}` : index;
    if (tag === 'input' || tag === 'textarea') {
      const type = tag === 'textarea' ? 'text' : (attr.type ?? 'text').toLowerCase();
      if (!inputTypes.has(type)) return () => null;
      const initial = type === 'checkbox' ? 'checked' in attr
        : tag === 'textarea' ? textOf(node) : attr.value ?? '';
      if (name) field(name, initial);
      // 浏览器会按 min/max/step 校正 range，非法的 number 显示为空。
      // 即使没拖动过，提交值也须和用户眼前的一致。脚本重绘后重新同步。
      const sync = (control: HTMLInputElement | HTMLTextAreaElement | null) => {
        if (name && control) values[name] = type === 'checkbox'
          ? (control as HTMLInputElement).checked : control.value;
      };
      const mount = (control: HTMLInputElement | HTMLTextAreaElement | null) => {
        // 部分内核修改 max 时不会立刻校正已编辑的值，让原生控件按新范围再处理一次。
        if (name && control && type === 'range') control.value = String(values[name]);
        sync(control);
      };
      const props = {
        ...common, disabled, autoComplete: 'off', ref: mount,
        onChange: (event: ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => sync(event.currentTarget),
        placeholder: attr.placeholder, readOnly: 'readonly' in attr, spellCheck: false,
      };
      return () => {
        const current = name ? values[name] : initial;
        if (tag === 'textarea') return <textarea key={key} {...props} defaultValue={String(current)} />;
        if (type === 'checkbox') return <input key={key} {...props} type={type} defaultChecked={!!current} />;
        return <input key={key} {...props} type={type} defaultValue={String(current)}
          min={attr.min} max={attr.max} step={attr.step} />;
      };
    }
    if (tag === 'select') {
      // 跨文档弹出的系统菜单会遮住宿主。单选组留在页面内，键盘也可操作。
      const options = node.childNodes.flatMap(child => {
        if (!('tagName' in child) || child.namespaceURI !== html.NS.HTML || child.tagName !== 'option') return [];
        const option = attrsOf(child);
        const label = textOf(child);
        return [{ label, value: option.value ?? label, selected: 'selected' in option, disabled: 'disabled' in option }];
      });
      if (!name || !options.length) return () => null;
      const initial = options.find(o => o.selected) ?? options.find(o => !o.disabled) ?? options[0];
      const current = field(name, initial.value);
      if (!options.some(o => o.value === current)) values[name] = initial.value;
      return () => (
        <fieldset key={key} {...common} disabled={disabled} role="radiogroup">
          {options.map((o, i) => (
            <label key={JSON.stringify([i, o.value])}>
              <input type="radio" name={key.toString()} value={o.value} disabled={o.disabled}
                defaultChecked={values[name] === o.value} onChange={() => { values[name] = o.value; }} />
              {o.label}
            </label>
          ))}
        </fieldset>
      );
    }
    if (!containers.has(tag) && tag !== 'button') return () => null;
    if (tag === 'output') outputs++;
    const parts = node.childNodes.map((n, i) => read(n, i, depth + 1));
    if (tag === 'button') {
      const action = attr['data-action'];
      const event = attr['data-event'];
      const emit = attr['data-emit'];
      const value = emit && 'data-value' in attr ? eventValue(attr['data-value']!) : undefined;
      return bridge => {
        const allowed = 'emit' in bridge
          ? !('data-action' in attr) && ('data-emit' in attr
            ? !!emit && !('data-event' in attr) && value !== null
            : !!event && !!bridge.notify)
          : action ? !event && bridge.actions.includes(action) : !!event && !!bridge.notify;
        const click = (e: MouseEvent<HTMLButtonElement>) => {
          e.stopPropagation();
          if (!e.isTrusted || disabled || !allowed || bridge.pending) return;
          if ('emit' in bridge && emit) bridge.emit(emit, value ?? { ...values });
          else if ('run' in bridge && action) bridge.run(action, attr['data-input']);
          else if (event) bridge.notify?.(event);
        };
        const pressed = attr['aria-pressed'];
        return (
          <button key={index} {...common} type="button" disabled={disabled || !allowed}
            aria-pressed={pressed === 'true' || pressed === 'false' ? pressed : undefined}
            aria-disabled={bridge.pending || undefined} onClick={click}>
            {parts.map(part => part(bridge))}
          </button>
        );
      };
    }
    const props = {
      key: index, ...common,
      ...(tag === 'label' && { htmlFor: attr.for }),
      ...(tag === 'details' && { open: 'open' in attr }),
      ...(tag === 'td' || tag === 'th' ? { colSpan: attr.colspan, rowSpan: attr.rowspan } : {}),
      ...(tag === 'progress' || tag === 'meter' ? { value: attr.value, max: attr.max, min: attr.min } : {}),
    };
    if (tag === 'hr' || tag === 'br') return () => createElement(tag, props);
    return bridge => createElement(tag, props,
      tag === 'output' && 'output' in bridge && bridge.output ? bridge.output : parts.map(part => part(bridge)));
  }

  const parts = fragment.childNodes.map((child, i) => read(child, i, 0));
  return {
    values,
    hasOutput: outputs > 0,
    // 一次操作可返回 1 MiB，不能让页面通过重复占位把它扩展数千倍。
    accepts: (output: string) => output.length * outputs <= 4 * 1024 * 1024,
    render: (bridge: Bridge) => parts.map(part => part(bridge)),
  };
}
