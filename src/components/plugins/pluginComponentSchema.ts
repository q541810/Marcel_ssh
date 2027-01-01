import type { UiSchema } from '@/lib/pluginUi';
import { MAX_INPUT_BYTES, readField } from './pluginViewModel';

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function matchesType(type: unknown, value: unknown) {
  switch (type) {
    case 'null': return value === null;
    case 'array': return Array.isArray(value);
    case 'object': return record(value);
    case 'integer': return Number.isInteger(value);
    case 'number': return Number.isFinite(value);
    case 'string': return typeof value === 'string';
    case 'boolean': return typeof value === 'boolean';
    default: return false;
  }
}

function within(length: number, min: unknown, max: unknown) {
  return (min === undefined || (typeof min === 'number' && length >= min)) &&
    (max === undefined || (typeof max === 'number' && length <= max));
}

/** Schema 在安装时已由 package/parameters.rs 检查。事件和动态参数在本机按同一子集校验，
 * 预算耗尽必须直接中止，不能被 not 或 oneOf 解释成一次普通的不匹配。 */
export function acceptsComponentValue(schema: UiSchema | undefined, value: unknown): value is Record<string, unknown> {
  if (!record(value) || (schema !== undefined && schema.type !== 'object')) return false;
  let remaining = MAX_INPUT_BYTES * 16;
  const spend = (work = 1) => (remaining -= work) > 0;
  // 同一个对象可能与上千枚举项逐个比较，不能反复枚举大对象的全部属性。
  const keyCache = new WeakMap<object, string[]>();
  function keysOf(data: object) {
    let keys = keyCache.get(data);
    if (!keys) {
      keys = Object.keys(data);
      keyCache.set(data, keys);
    }
    return keys;
  }

  function json(data: unknown, depth: number): boolean {
    if (!spend() || depth > 128) return false;
    if (typeof data === 'string') return spend(data.length);
    if (data === null || typeof data === 'boolean' || Number.isFinite(data)) return true;
    if (Array.isArray(data)) return data.every((item) => json(item, depth + 1));
    if (!record(data)) return false;
    return keysOf(data).every((key) => spend(key.length) && json(readField(data, key), depth + 1));
  }

  function equal(a: unknown, b: unknown): boolean {
    if (!spend()) return false;
    if (Array.isArray(a)) {
      return Array.isArray(b) && a.length === b.length && a.every((v, i) => equal(v, b[i]));
    }
    if (record(a)) {
      if (!record(b)) return false;
      const keys = keysOf(a);
      return spend(keys.length) && keys.length === keysOf(b).length &&
        keys.every((key) => spend(key.length) && equal(a[key], readField(b, key)));
    }
    if (typeof a === 'string' && typeof b === 'string' && a.length === b.length && !spend(a.length)) return false;
    return a === b;
  }

  function matches(rule: unknown, data: unknown): boolean {
    if (!spend()) return false;
    if (!record(rule)) return rule === true;
    const types = rule.type;
    if (types !== undefined && !(Array.isArray(types)
      ? types.some((type) => spend() && matchesType(type, data)) : matchesType(types, data))) return false;
    if (record(data)) {
      if (rule.required !== undefined && (!Array.isArray(rule.required) ||
        !rule.required.every((key) => typeof key === 'string' && spend(key.length + 1) && readField(data, key) !== undefined))) return false;
      if (rule.properties !== undefined || rule.additionalProperties !== undefined ||
          rule.minProperties !== undefined || rule.maxProperties !== undefined) {
        const keys = keysOf(data);
        if (!spend(keys.length) || !within(keys.length, rule.minProperties, rule.maxProperties)) return false;
        for (const key of keys) {
          if (!spend(key.length)) return false;
          const child = readField(rule.properties, key) ?? rule.additionalProperties;
          if (child !== undefined && !matches(child, readField(data, key))) return false;
        }
      }
    } else if (Array.isArray(data)) {
      if (!within(data.length, rule.minItems, rule.maxItems) ||
          (rule.items !== undefined && !data.every((item) => matches(rule.items, item)))) return false;
    } else if (typeof data === 'string' && (rule.minLength !== undefined || rule.maxLength !== undefined)) {
      if (!spend(data.length)) return false;
      let points = 0;
      // 与 Rust chars().count() 一致，代理对只算一个码点。
      for (let i = 0; i < data.length; ++i, ++points) if (data.codePointAt(i)! > 0xffff) ++i;
      if (!within(points, rule.minLength, rule.maxLength)) return false;
    } else if (typeof data === 'number') {
      if (!within(data, rule.minimum, rule.maximum) ||
          (typeof rule.exclusiveMinimum === 'number' && data <= rule.exclusiveMinimum) ||
          (typeof rule.exclusiveMaximum === 'number' && data >= rule.exclusiveMaximum)) return false;
    }
    if (rule.const !== undefined && !equal(rule.const, data)) return false;
    if (rule.enum !== undefined && (!Array.isArray(rule.enum) || !rule.enum.some((v) => equal(v, data)))) return false;
    if (rule.not !== undefined && matches(rule.not, data)) return false;
    if (rule.allOf !== undefined && (!Array.isArray(rule.allOf) || !rule.allOf.every((r) => matches(r, data)))) return false;
    if (rule.anyOf !== undefined && (!Array.isArray(rule.anyOf) || !rule.anyOf.some((r) => matches(r, data)))) return false;
    if (rule.oneOf !== undefined) {
      if (!Array.isArray(rule.oneOf)) return false;
      let count = 0;
      for (const child of rule.oneOf) if (matches(child, data) && ++count > 1) return false;
      if (count !== 1) return false;
    }
    return remaining > 0;
  }

  return json(value, 0) && (!schema || matches(schema, value)) && remaining > 0;
}
