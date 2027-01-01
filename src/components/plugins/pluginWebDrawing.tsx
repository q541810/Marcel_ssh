import type { ReactNode } from 'react';
import { html, type DefaultTreeAdapterTypes } from 'parse5';

type Element = DefaultTreeAdapterTypes.Element;
type Attributes = Record<string, string | undefined>;

type AttributesOf = (node: Element) => Attributes;

function number(value?: string) {
  if (!value || !/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i.test(value)) return;
  const n = Number(value);
  return Number.isFinite(Math.fround(n)) ? n : undefined;
}

function numbers(value: string) {
  const parts: number[] = [];
  for (const token of value.trim().split(/[\s,]+/)) {
    const n = number(token);
    if (n === undefined) return;
    parts.push(n);
  }
  return parts;
}

// 只在宿主拼装路径指令与已解析的坐标。不能用对原始 d/points 做字符替换的方式过滤。
const arity = new Map([
  ['M', 2], ['L', 2], ['H', 1], ['V', 1], ['C', 6], ['S', 4], ['Q', 4], ['T', 2], ['A', 7], ['Z', 0],
]);
function path(value: string) {
  const tokens = value.replace(/([mlhvcsqtaz])/gi, ' $1 ').trim().split(/[\s,]+/);
  if (tokens[0].toUpperCase() !== 'M') return;
  const output: (string | number)[] = [];
  let i = 0;
  while (i < tokens.length) {
    const command = tokens[i++];
    const count = arity.get(command.toUpperCase());
    if (count === undefined) return;
    output.push(command);
    if (count === 0) continue;
    do {
      for (let j = 0; j < count; j++) {
        const n = number(tokens[i++]);
        if (n === undefined) return;
        if (command === 'A' || command === 'a') {
          if (j < 2 && n < 0) return;
          if ((j === 3 || j === 4) && n !== 0 && n !== 1) return;
        }
        output.push(n);
      }
    } while (i < tokens.length && !arity.has(tokens[i].toUpperCase()));
  }
  return output.join(' ');
}

function paint(value?: string) {
  if (value === 'none' || value === 'currentColor') return value;
  return value && /^#(?:[\da-f]{3,4}|[\da-f]{6}|[\da-f]{8})$/i.test(value) ? value : undefined;
}

function shape(node: DefaultTreeAdapterTypes.ChildNode, index: number, attributes: AttributesOf): ReactNode {
  if (!('tagName' in node) || node.namespaceURI !== html.NS.SVG) return null;
  const attr = attributes(node);
  const style = {
    fill: paint(attr.fill), stroke: paint(attr.stroke),
    strokeWidth: number(attr['stroke-width']), opacity: number(attr.opacity),
  };
  const x = number(attr.x), y = number(attr.y);
  const cx = number(attr.cx), cy = number(attr.cy);
  const rx = number(attr.rx), ry = number(attr.ry);
  switch (node.tagName) {
    case 'rect': return <rect key={index} {...style} x={x} y={y} rx={rx} ry={ry}
      width={number(attr.width)} height={number(attr.height)} />;
    case 'line': return <line key={index} {...style} x1={number(attr.x1)} y1={number(attr.y1)}
      x2={number(attr.x2)} y2={number(attr.y2)} />;
    case 'circle': return <circle key={index} {...style} cx={cx} cy={cy} r={number(attr.r)} />;
    case 'ellipse': return <ellipse key={index} {...style} cx={cx} cy={cy} rx={rx} ry={ry} />;
    case 'polyline':
    case 'polygon': {
      const coords = numbers(attr.points ?? '');
      if (!coords || coords.length < 4 || coords.length % 2) return null;
      const points = coords.join(' ');
      return node.tagName === 'polygon' ? <polygon key={index} {...style} points={points} />
        : <polyline key={index} {...style} points={points} />;
    }
    case 'path': {
      const d = path(attr.d ?? '');
      return d && <path key={index} {...style} d={d} />;
    }
    case 'text': return <text key={index} {...style} x={x} y={y} fontSize={number(attr['font-size'])}>
      {node.childNodes.map(n => 'value' in n ? n.value : '').join('')}
    </text>;
    default: return null;
  }
}

/** 仅组件支持独立画布，不递归透传外来命名空间、链接、样式、引用或动画。 */
export function webDrawing(node: Element, index: number, attributes: AttributesOf) {
  const attr = attributes(node);
  const box = numbers(attr.viewBox ?? `0 0 ${attr.width} ${attr.height}`);
  if (!box || box.length !== 4 || box[2] <= 0 || box[3] <= 0) return null;
  return (
    <svg key={index} role="img" aria-label={attr['aria-label']} viewBox={box.join(' ')}
      width="100%" fill={paint(attr.fill) ?? 'currentColor'} stroke={paint(attr.stroke)}>
      {node.childNodes.map((child, i) => shape(child, i, attributes))}
    </svg>
  );
}
