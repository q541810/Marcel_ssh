import { useLayoutEffect, useRef, useState } from 'react';
import Button from '@/components/ui/Button';
import {
  pluginAccountIssue,
  pluginActionOptions,
  runPlugin,
  type InstalledPlugin,
  type PluginResult,
} from '@/lib/localPlugins';
import { formatSize } from '@/lib/sftp-helpers';
import type { PluginControls } from './PluginDialog';
import { PluginAccessSummary } from './PluginModelDisclosure';
import type { usePluginRequest } from './usePluginRequest';

export function PluginRunForm({ plugin, Picker, request, initialAction, onRun }: {
  initialAction?: string;
  onRun: () => void;
  plugin: InstalledPlugin;
  Picker: PluginControls['Picker'];
  request: ReturnType<typeof usePluginRequest>;
}) {
  const { manifest } = plugin;
  const [action, setAction] = useState(initialAction ?? manifest.actions[0].id);
  const [input, setInput] = useState('');
  const [result, setResult] = useState<PluginResult | null>(null);
  const accountIssue = pluginAccountIssue(plugin);
  const output = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (result) output.current?.scrollIntoView?.({ block: 'nearest' });
  }, [result]);
  const tooLarge = input.length > manifest.bufferBytes ||
    new TextEncoder().encode(input).byteLength > manifest.bufferBytes;
  const clearResult = () => {
    setResult(null);
    request.clear();
  };
  return (
    <>
      <div>
        <h3 className="text-title text-fg">{manifest.name}</h3>
        <p className="mt-0.5 text-meta text-fg-secondary">{manifest.id} · {manifest.version}</p>
      </div>
      {initialAction && (
        <p className="text-meta text-fg-secondary">仅使用已保存的设置。未保存的修改不会参与本次运行。</p>
      )}
      <Picker
        ariaLabel="选择插件操作"
        options={pluginActionOptions(manifest)}
        value={action}
        onChange={(next) => { clearResult(); setAction(next); }}
        disabled={request.busy}
      />
      <div className="space-y-2">
        <textarea
          className="field w-full resize-y rounded-lg px-3 py-2 text-body text-fg"
          aria-label="试运行输入"
          aria-invalid={tooLarge}
          spellCheck={false}
          autoComplete="off"
          placeholder="输入要交给插件的文本，可留空"
          rows={4}
          value={input}
          onChange={(e) => { clearResult(); setInput(e.target.value); }}
        />
        {tooLarge && (
          <p role="alert" className="text-meta text-red-500">
            输入超过此插件的上限 {manifest.bufferBytes} 字节，请缩短后再试。
          </p>
        )}
        <p className="text-meta text-fg-secondary">
          {!manifest.services && '仅在本机试运行，临时状态可能随时释放。'}请勿输入密码或密钥。
        </p>
        <PluginAccessSummary plugin={plugin} />
        {accountIssue && <p className="text-meta text-amber-500">需要账号的操作暂不可用。{accountIssue}。</p>}
      </div>
      <div className="flex justify-end">
        <Button
          className="hit-area"
          disabled={tooLarge}
          loading={request.busy}
          onClick={() => {
            onRun();
            setResult(null);
            void request.run((id) => runPlugin(plugin, action, input, id), setResult);
          }}
        >
          {request.busy ? '运行中…' : '运行'}
        </Button>
      </div>
      {result && (
        <div ref={output} className="space-y-2">
          <p role="status" className="text-meta text-fg-secondary">
            已完成 · {result.elapsedMs.toFixed(2)} ms · {manifest.runtime === 'javascript' ? 'JavaScript 堆内存估值' : '线性内存'} {formatSize(result.memoryBytes)}
          </p>
          <pre className="max-h-56 select-text overflow-auto overscroll-contain whitespace-pre-wrap rounded-lg bg-fill-soft p-3 text-body text-fg">
            {result.output || '插件未返回文本'}
          </pre>
        </div>
      )}
    </>
  );
}
