import { Fragment, useLayoutEffect, useMemo, useState, type ReactNode } from 'react';
import type { PluginControls } from '@/components/settings/PluginDialog';
import Button from '@/components/ui/Button';
import Select from '@/components/ui/Select';
import Toggle from '@/components/ui/Toggle';
import type { UiContext, UiNode, UiRegistration, UiState } from '@/lib/pluginUi';
import { PluginState } from './PluginState';
import { PluginStoreField } from './PluginStoreField';
import { PluginDataWidget, StoreWidget } from './PluginDataWidget';
import type { SourceNode } from './PluginSource';
import type { WidgetChannels } from './pluginWidgetChannels';
import type { SharedChoices } from './pluginChoices';
import type { PaneLayout } from './pluginWorkspace';
import { hostOperationLabels as labels, type HostOperation } from '@/lib/pluginHost';
import { useMessagePluginState } from '@/hooks/messagePluginState';
import { actionInput, inspectView, parseResult, referencesResult, viewTemplate } from './pluginViewModel';
import type { HostButtons } from './usePluginHostAction';

interface Props {
  cacheKey?: string;
  resetPrivate?: boolean;
  states?: readonly UiState[];
  openIcon?: ReactNode;
  node: UiNode;
  context: UiContext;
  output: string;
  resultVersion?: number;
  busy: boolean;
  run: (action: string, input: string, publish?: string) => void;
  channels?: WidgetChannels;
  storeEntry?: UiRegistration;
  choices?: SharedChoices;
  choicesStale?: boolean;
  pluginName?: string;
  onReset?: () => void;
  host?: HostButtons;
  outputResult?: (text: string, origin: HostOperation) => void;
  outputOrigin?: HostOperation;
  open: () => void;
  renderSlot: (id: string) => ReactNode;
  renderNative?: (id: string) => ReactNode;
  renderPane?: (id: string, inRow: boolean) => ReactNode;
  panes?: PaneLayout;
  narrowPanes?: boolean;
  renderSource?: (node: SourceNode, label?: string) => ReactNode;
  content?: ReactNode;
  compact?: boolean;
  singleLine?: boolean;
  Picker?: PluginControls['Picker'];
}

// 状态栏只留一行。长标签先省略，在窄屏上仍给控件留出大半宽度。
const compactField = 'flex w-48 min-w-0 max-w-full items-center gap-1.5 text-meta text-fg';
const compactLabel = 'max-w-[36%] shrink-0 truncate text-fg-secondary';
const compactPicker = 'min-w-0 flex-1 [&_.field]:h-8 [&_.field]:min-h-0 [&_.field]:gap-1 [&_.field]:px-1.5 [&_.field]:py-0 [&_.field]:text-meta';
const singleText = 'block min-w-0 max-w-full truncate';

// 写入成功后 output 是回执。再次点击不能把「已替换草稿文字」当成用户要写入的内容。
const writes = new Set<HostOperation>([
  'draft.insert', 'draft.replace', 'chat.send', 'memory.add', 'terminal.insert', 'terminal.execute',
  'terminal.inspect', 'files.mkdir', 'files.rename',
]);

/** 组件只接收宿主已校验的声明。除标明联动的字段外，表单只在本视图内保留。
 * 原始内容与子位置分别委托宿主渲染，不进入模板或操作参数。 */
export function PluginView({
  states, openIcon, resetPrivate, channels, choices, choicesStale, storeEntry, onReset, pluginName,
  node, context, output, resultVersion = 0, busy, run, open, renderSlot, renderSource, renderNative,
  renderPane, panes, narrowPanes,
  cacheKey, content, compact, singleLine, host, outputResult, outputOrigin, Picker = Select,
}: Props) {
  const { defaults, contentPath, allowsPublish, sharedFields } = useMemo(() => inspectView(node), [node]);
  const [local, setValues] = useMessagePluginState(cacheKey, 'values', defaults);
  const values = choices ? { ...local, ...choices.values } : local;
  const [tooLarge, setTooLarge] = useState(false);
  // 下一步操作可能会引用上次回包。输入改变只标记旧结果，成功后才解除，
  // 不能凭 busy 结束（也可能是取消）或两次输出文字不同来判断。
  const [staleVersion, setStaleVersion] = useMessagePluginState<number | undefined>(cacheKey, 'stale', undefined);
  const stale = choicesStale || staleVersion === resultVersion;
  useLayoutEffect(() => {
    if (!resetPrivate) return;
    setValues(defaults);
    setStaleVersion(undefined);
    setTooLarge(false);
  }, [resetPrivate, defaults, setValues, setStaleVersion]);
  const result = useMemo(() => parseResult(output), [output]);
  const bindings = { context, values, result, output };
  const text = viewTemplate(bindings);
  const Group = compact ? 'span' : 'div';

  function changeLocal(id: string, value: string | boolean) {
    if (busy || values[id] === value) return;
    if (output) setStaleVersion(resultVersion);
    setTooLarge(false);
    setValues((previous) => ({ ...previous, [id]: value }));
  }

  // 宿主操作和数据列表的回填始终走此通路，不得冒充用户手动输入。
  function update(id: string, value: string | boolean) {
    if (!sharedFields.has(id)) changeLocal(id, value);
  }

  function choose(item: Extract<UiNode, { kind: 'toggle' | 'select' | 'input' }>, value: string | boolean) {
    if (busy || values[item.id] === value) return;
    if (!item.shared || !choices) return changeLocal(item.id, value);
    setTooLarge(false);
    choices.choose(item, value);
  }

  function submit(button: Extract<UiNode, { kind: 'button' | 'open' | 'host' }>) {
    if (busy) return;
    if (button.kind === 'open') {
      open();
      return;
    }
    const input = actionInput(button.kind === 'host' ? button.input ?? '' : button.input, bindings);
    setTooLarge(input === null);
    if (input === null) return;
    if (button.kind === 'host') {
      host?.run(button.operation, input, (value) => {
        if (button.field) update(button.field, value);
        else outputResult?.(value, button.operation);
      });
    } else if (button.publish && allowsPublish) run(button.action, input, button.publish);
    else run(button.action, input);
  }

  function render(item: UiNode, inRow = false): ReactNode {
    if (panes?.empty.has(item)) return null;
    // 长模型名按剩余宽度截断，短徽章不被挤到只剩背景色。
    const modelRow = singleLine && inRow;
    const flowText = compact
      ? modelRow ? `${singleText} flex-1` : singleText
      : 'min-w-0 max-w-full whitespace-pre-wrap [overflow-wrap:anywhere] text-body text-fg leading-relaxed';
    switch (item.kind) {
      case 'stack':
      case 'row': {
        // 模型选择器本身就是单行按钮，纵向声明也要避免把真实名称挤到按钮外。
        // 窄屏下只改变同时包含面板和原生主区的一行，面板按钮仍可横向排列。
        const stacked = narrowPanes && panes?.populated.has(item) && contentPath.has(item);
        const row = (item.kind === 'row' && !stacked) || !!singleLine;
        // 文件画布占据剩余高度。即使在多层包裹下也要把 flex 尺寸传到原组件。
        const fill = !compact && (contentPath.has(item) || (!narrowPanes && panes?.embedded.has(item)));
        const layout = row
          ? fill ? 'items-stretch' : compact ? 'items-center' : 'flex-wrap items-center'
          : 'flex-col';
        return (
          <Group className={`flex min-h-0 min-w-0 max-w-full ${layout} ${fill ? 'flex-1' : ''} ${compact ? 'gap-1' : 'gap-3'}`}>
            {item.children.map((child, index) => (
              <Fragment key={index}>{render(child, row)}</Fragment>
            ))}
          </Group>
        );
      }
      case 'title':
        return compact
          ? <span className={`${flowText} font-medium`}>{text(item.text)}</span>
          : <h3 className="text-title font-semibold text-fg [overflow-wrap:anywhere]">{text(item.text)}</h3>;
      case 'text':
        return <span className={flowText}>{text(item.text)}</span>;
      case 'state':
        return <PluginState signal={item.signal} allowed={states?.includes(item.signal) === true} />;
      case 'store':
        return (
          <PluginStoreField entry={storeEntry} name={item.key} path={item.path}
            label={text(item.label) || '状态'} className={compact ? flowText : 'block max-h-64 overflow-auto ' + flowText} />
        );
      case 'shared': {
        const value = choices?.display(item.key);
        const status = typeof value === 'boolean' ? value ? '开启' : '关闭' : value === '' ? '空' : value ?? '未设置';
        return (
          <span className={flowText}>
            <span className="text-fg-secondary">{text(item.label)} </span><bdi>{status}</bdi>
          </span>
        );
      }
      case 'list':
      case 'tree':
      case 'table':
      case 'chart':
        if (item.from === 'source') return renderSource?.(item, text(item.label) || '数据');
        if (item.from === 'store') {
          const label = text(item.label) || '数据';
          return (
            <PluginStoreField entry={storeEntry} name={item.store} path={item.path} label={label}>
              {(value) => <StoreWidget item={item} label={label} value={value}
                compact={compact} busy={busy} pluginName={pluginName} />}
            </PluginStoreField>
          );
        }
        return (
          <PluginDataWidget item={item} label={text(item.label) || '数据'} result={result} channels={channels}
            compact={compact} busy={busy} update={update} pluginName={pluginName} />
        );
      case 'reset':
        return (
          <Button type="button" size={compact ? 'sm' : 'lg'} className="hit-area w-fit max-w-full"
            disabled={busy} variant="secondary"
            onClick={(event) => {
              event.stopPropagation();
              choices?.reset();
              setValues(defaults);
              setStaleVersion(undefined);
              setTooLarge(false);
              onReset?.();
            }}>
            <span className="truncate">{text(item.label) || '重置'}</span>
          </Button>
        );
      case 'badge':
        return (
          <span className={`inline-block w-fit truncate rounded-sm bg-indigo-500/15 px-1.5 py-0.5 text-caption font-medium text-indigo-400 ${modelRow ? 'max-w-[50%]' : 'max-w-full'}`}>
            {text(item.text)}
          </span>
        );
      case 'code':
        return (
          <code className={compact ? `${flowText} font-mono` : `${flowText} block max-h-64 overflow-auto rounded-lg bg-fill-soft p-3 font-mono select-text`}>
            {text(item.text)}
          </code>
        );
      case 'input': {
        const label = text(item.label) || item.id;
        const marker = item.shared && choices && (
          <span className="shrink-0 rounded-sm bg-fill px-1 py-0.5 text-caption text-fg-secondary">
            同插件共享
          </span>
        );
        const control = {
          'aria-label': marker ? label + '（同插件共享）' : label,
          autoComplete: 'off',
          spellCheck: false,
          disabled: busy,
          placeholder: item.placeholder ? text(item.placeholder) : undefined,
          value: String(values[item.id]),
          onChange: (event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) =>
            choose(item, event.currentTarget.value),
          onKeyDown: (event: React.KeyboardEvent) => {
            if (event.key !== 'Enter') return;
            event.stopPropagation();
            if (!item.multiline && !event.nativeEvent.isComposing) event.preventDefault();
          },
        };
        if (compact && !item.multiline) {
          return (
            <label className={compactField}>
              <span className={compactLabel} title={label}>{label}</span>
              {marker}
              <input {...control} type="text"
                className="field h-8 min-w-0 flex-1 rounded-lg px-2 text-meta text-fg disabled:opacity-60" />
            </label>
          );
        }
        const field = 'field w-full rounded-lg px-3 text-body text-fg disabled:opacity-60';
        return (
          <label className={`flex min-w-0 flex-col gap-1.5 text-body text-fg [overflow-wrap:anywhere] ${inRow ? 'flex-auto basis-48' : ''}`}>
            {marker ? <span>{label} {marker}</span> : label}
            {item.multiline
              ? <textarea {...control} rows={3} className={`${field} resize-y py-2`} />
              : <input {...control} type="text" className={`${field} h-9`} />}
          </label>
        );
      }
      case 'toggle': {
        const label = text(item.label) || item.id;
        return (
          <Group className={compact
            ? 'flex min-w-0 items-center gap-1.5 py-1 text-meta text-fg'
            : 'flex min-w-0 items-center justify-between gap-3 py-1 text-body text-fg'}>
            <span className={compact ? 'truncate' : '[overflow-wrap:anywhere]'}>{label}</span>
            <Toggle
              ariaLabel={label} checked={values[item.id] === true}
              onChange={(checked) => choose(item, checked)} disabled={busy}
            />
          </Group>
        );
      }
      case 'select': {
        const label = text(item.label) || item.id;
        const picker = (
          <Picker
            ariaLabel={label}
            value={String(values[item.id])}
            options={item.options.map((value) => ({ value, label: value }))}
            onChange={(value) => choose(item, value)}
            disabled={busy}
          />
        );
        return (
          <Group
            data-plugin-ui-picker="true"
            className={compact ? compactField
              : `flex min-w-0 flex-col gap-1.5 text-body text-fg [overflow-wrap:anywhere] ${inRow ? 'flex-auto basis-40' : ''}`}
          >
            <span className={compact ? compactLabel : undefined} title={compact ? label : undefined}>{label}</span>
            {compact ? <span className={compactPicker}>{picker}</span> : picker}
          </Group>
        );
      }
      case 'host': {
        const operation = labels[item.operation];
        const revoke = host?.revoke?.(item.operation);
        const label = text(item.label);
        let disabled = host ? host.unavailable(item.operation) : '当前位置不可用';
        if (!disabled && referencesResult(item.input)) {
          if (!output) disabled = '等待操作结果';
          else if (stale) disabled = '请先重新运行';
          else if (outputOrigin === item.operation && writes.has(item.operation)) disabled = '请先取得新结果';
        }
        return (
          <span className="inline-flex min-w-0 max-w-full flex-col gap-1">
            <Button type="button" size={compact ? 'sm' : 'lg'} variant="secondary"
              className="hit-area w-fit max-w-full" disabled={busy || !!disabled}
              title={operation}
              onClick={(event) => { event.stopPropagation(); submit(item); }}>
              <span className="max-w-full shrink-0 truncate">{operation}</span>
              {label && label !== operation && <bdi className="truncate text-meta text-fg-secondary">· {label}</bdi>}
            </Button>
            {disabled && <span className="text-meta text-fg-tertiary">{disabled}</span>}
            {revoke && (
              <button type="button" aria-label={'撤销临时授权 · ' + operation}
                className="focus-ring pressable w-fit rounded-md px-1 py-1 text-meta text-fg-secondary hover:bg-fill"
                onClick={(event) => { event.stopPropagation(); revoke(); }}>
                撤销临时授权
              </button>
            )}
          </span>
        );
      }
      case 'button':
      case 'open': {
        const label = text(item.label) || (item.kind === 'open' ? '打开' : item.action);
        return (
          <Button
            type="button"
            size={compact ? 'sm' : 'lg'}
            variant={compact || item.kind === 'open' ? 'secondary' : 'primary'}
            className="hit-area w-fit max-w-full"
            disabled={busy}
            onClick={(event) => {
              event.stopPropagation();
              submit(item);
            }}
          >
            {item.kind === 'open' && openIcon}
            <span className="truncate">{label}</span>
          </Button>
        );
      }
      case 'progress': {
        const label = text(item.label) || '进度';
        const raw = text(item.value).trim();
        const value = raw && Number.isFinite(Number(raw))
          ? Math.max(0, Math.min(100, Number(raw))) : undefined;
        return (
          <Group className="flex min-w-0 flex-col gap-1 text-meta text-fg-secondary">
            <span className="flex items-center justify-between gap-2">
              <span className="[overflow-wrap:anywhere]">{label}</span>
              {value !== undefined && <span className="tabular-nums">{value}%</span>}
            </span>
            <progress aria-label={label} max={100} value={value} className="h-1.5 w-full accent-indigo-500" />
          </Group>
        );
      }
      case 'content':
        return compact ? <span className={flowText}>{content}</span> : content;
      case 'source':
        return renderSource?.(item);
      case 'slot':
        return renderSlot(item.id);
      case 'native':
        return renderNative?.(item.id);
      case 'pane':
        return renderPane?.(item.id, inRow);
      case 'output':
        return output && (
          <Group role="status" className="max-h-64 min-w-0 select-text overflow-auto whitespace-pre-wrap rounded-lg bg-fill-soft p-3 text-body leading-relaxed text-fg [overflow-wrap:anywhere]">
            {text('{{output}}')}
          </Group>
        );
    }
  }

  return (
    <>
      {render(node)}
      {output && stale && (
        <span role="status" className="block text-meta text-fg-secondary">
          输入已修改，当前显示上次结果。
        </span>
      )}
      {tooLarge && (
        <span role="alert" className="text-meta text-red-500">
          这次操作的输入过长，请缩短内容后重试。
        </span>
      )}
    </>
  );
}
