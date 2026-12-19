import { memo } from 'react';
import { Check, Moon, PanelLeft, Sun, Terminal } from 'lucide-react';
import { MONO_THEME_PRESETS } from '@/lib/uiTheme';

export const Ridge = memo(function Ridge() {
  let seed = 19;
  const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647 - 0.5;
  const levels = [
    [105, 88, 79, 64, 74, 68, 53, 70, 57, 36, 50, 66, 47, 70, 58, 79],
    [94, 82, 90, 72, 83, 88, 70, 64, 72, 56, 36, 52, 73, 66, 45, 66],
    [116, 95, 90, 81, 92, 81, 94, 79, 84, 62, 71, 65, 76, 79, 68, 52],
    [120, 95, 87, 67, 82, 96, 99, 104, 90, 100, 89, 83, 70, 61, 57, 84],
    [127, 121, 102, 112, 99, 112, 120, 112, 101, 107, 94, 96, 87, 82, 75, 64],
  ];
  return (
    <svg viewBox="0 0 420 150" aria-hidden="true" className="mono-ridge">
      <circle cx="153" cy="43" r="16" />
      {levels.map((points, layer) => {
        for (let i = 0; i < 5; i++) {
          const next = [points[0]];
          for (let k = 1; k < points.length; k++)
            next.push((points[k] + points[k - 1]) / 2 + (random() * 16) / 1.7 ** i, points[k]);
          points = next;
        }
        const d =
          'M0 150 L' +
          points.map((y, x) => (x * 0.875).toFixed(2) + ' ' + y.toFixed(1)).join(' ') +
          ' V150 Z';
        return (
          <g key={layer}>
            <path d={d} fill="var(--color-surface)" />
            <path d={d} fill="currentColor" />
          </g>
        );
      })}
    </svg>
  );
});

export function MonoThemePair({
  value,
  selectPreset,
}: {
  value: string;
  selectPreset: (id: string) => void;
}) {
  return (
    <div className="mono-themes" role="group" aria-label="黑白主题">
      {MONO_THEME_PRESETS.map(({ id, zones, name, scheme }) => {
        const Icon = scheme === 'light' ? Sun : Moon;
        return (
          <button
            key={id}
            type="button"
            className="focus-ring"
            aria-pressed={value === id}
            onClick={() => selectPreset(id)}
          >
            <span
              className="mono-mini"
              data-scheme={scheme}
              style={
                {
                  '--color-surface': zones.surface,
                  '--rail': zones.bg,
                  '--rule': zones.edgeSubtle,
                  '--ink': zones.textBody,
                  '--tint': zones.selected,
                } as React.CSSProperties
              }
            >
              <span>
                <PanelLeft />
                <i />
                <i />
                <i />
              </span>
              <span>
                <Terminal />
                <Ridge />
                <i />
                <i />
                <i />
              </span>
              <span>
                <i />
                <i />
                <i />
                <b />
              </span>
            </span>
            <span>
              <Icon size={16} />
              {name}
              <span>{value === id && <Check size={12} strokeWidth={3} />}</span>
            </span>
          </button>
        );
      })}
    </div>
  );
}
