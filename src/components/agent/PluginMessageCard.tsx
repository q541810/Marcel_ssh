import { useCallback } from 'react';
import { PluginSlot } from '@/components/plugins/PluginSlot';
import type { PluginMessageCard as Card } from '@/lib/pluginCards';

/** 标题、来源、失效后的静态正文都在宿主内呈现。显示字段只能由原位 source 读取。 */
export function PluginMessageCard({ card, original }: { card: Card; original?: boolean }) {
  const { pluginId, renderer, title, text, type, fields, ref } = card;
  const source = useCallback(() => JSON.stringify({ type, title, text, fields }), [type, title, text, fields]);
  const fallback = <p className="whitespace-pre-wrap text-body text-fg" dir="auto">{text}</p>;
  return (
    <section aria-label={title} className="my-1.5 min-w-0 max-w-full rounded-xl bg-fill-soft px-3 py-2 wrap-anywhere">
      <div className="mb-1 flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
        <bdi className="text-body font-medium text-fg">{title}</bdi>
        <span className="text-caption text-fg-tertiary">插件 · <bdi>{pluginId}</bdi></span>
      </div>
      {original ? fallback : (
        <PluginSlot name="agent.card" slotKey={pluginId + ':' + type + ':' + renderer} className="min-w-0 text-fg"
          context={ref ? { cardType: type, cardRef: ref } : { cardType: type }} sourceText={source}>
          {fallback}
        </PluginSlot>
      )}
    </section>
  );
}
