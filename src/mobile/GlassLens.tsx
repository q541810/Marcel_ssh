import { useId } from 'react';

// 同一条轮廓承载玻璃、反光与边缘。阴影跟着轮廓走，不给整个底栏加滤镜。
export function GlassLens() {
  const id = useId();
  return (
    <span className="mono-lens" aria-hidden="true">
      <svg width="100%" height="100%" overflow="visible">
        <defs>
          <linearGradient id={id + '-body'} x1="0" x2=".1" y1="0" y2="1">
            <stop stopColor="var(--dock-light)" offset="0" stopOpacity=".7" />
            <stop stopColor="var(--lens-tone)" offset=".21" />
            <stop stopColor="var(--lens-tone)" offset=".68" />
            <stop stopColor="var(--lens-tone)" offset=".9" stopOpacity=".3" />
            <stop stopColor="var(--dock-light)" offset="1" stopOpacity=".88" />
          </linearGradient>
          <linearGradient id={id + '-edge'} x1="0" x2=".15" y1="0" y2="1">
            <stop stopColor="var(--lens-reflect)" offset="0" />
            <stop stopColor="var(--dock-light)" offset=".12" />
            <stop stopColor="var(--dock-sheen)" offset=".35" />
            <stop stopColor="var(--lens-rim)" offset=".7" />
            <stop stopColor="var(--lens-reflect)" offset="1" />
          </linearGradient>
          <radialGradient id={id + '-light'} cx=".36" cy="-.12" r=".67">
            <stop stopColor="var(--lens-reflect)" offset="0" stopOpacity=".9" />
            <stop stopColor="var(--dock-sheen)" offset=".42" stopOpacity=".38" />
            <stop stopColor="var(--dock-sheen)" offset="1" stopOpacity="0" />
          </radialGradient>
          <path id={id} />
        </defs>
        <g>
          <use href={'#' + id} stroke="var(--lens-rim)" strokeWidth="2" fill="var(--lens-base)" />
          <use
            href={'#' + id}
            fill={'url(#' + id + '-body)'}
            stroke={'url(#' + id + '-edge)'}
            strokeWidth="1.35"
          />
          <use href={'#' + id} fill={'url(#' + id + '-light)'} stroke="none" />
        </g>
      </svg>
    </span>
  );
}
