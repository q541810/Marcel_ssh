// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { createLensMotion } from './glassLensMotion';

const pitch = 86;

function simulate(hz: number) {
  const lens = document.createElement('span');
  lens.innerHTML = '<svg><defs><radialGradient/><path/></defs></svg>';
  const path = lens.querySelector('path')!;
  const motion = createLensMotion(lens, 0, 3);
  function frame(x: number, held = true) {
    motion.advance(x, 1000 / hz, held);
    const { anchor } = motion.draw(x, pitch, 50, 5, Number(held), 0);
    // jsdom 没有 SVG 布局。四段圆肩的控制点都在轮廓两端之间，取横坐标极值。
    const coords = path
      .getAttribute('d')!
      .match(/-?\d+\.\d+/g)!
      .map(Number);
    const xs = coords.filter((_, i) => i % 2 === 0);
    const left = Math.min(...xs) + anchor * pitch;
    const right = Math.max(...xs) + anchor * pitch;
    return { left, right, width: right - left };
  }
  return { frame, motion };
}

describe.each([60, 120])('玻璃底栏 %i Hz', (hz) => {
  it('连续折返时前缘先走、后缘追上，两端不反向弹跳', () => {
    const { frame } = simulate(hz);
    const steps = hz / 4;
    const trace = Array.from({ length: 9 * steps + 1 }, (_, i) =>
      frame(1.5 - 0.7 * Math.cos((Math.PI * i) / steps)),
    );
    for (let leg = 4; leg < 9; leg++) {
      const turn = trace.slice(leg * steps, (leg + 1) * steps + 1);
      const sign = leg % 2 ? -1 : 1;
      const front = sign > 0 ? 'right' : 'left';
      const rear = sign > 0 ? 'left' : 'right';
      const early = turn[hz / 20];
      const lead = sign * (early[front] - turn[0][front]);
      const lag = sign * (early[rear] - turn[0][rear]);
      expect(lead - lag).toBeGreaterThan(3);
      expect(Math.abs(turn[steps].width - turn[0].width)).toBeLessThan(1);
      for (let i = 1; i <= steps; i++) {
        for (const side of [front, rear] as const) {
          expect(sign * (turn[i][side] - turn[i - 1][side])).toBeGreaterThan(-0.5);
        }
      }
    }
  });

  it('快速横扫时保持完整，松手归位，关闭动效会清掉拖尾', () => {
    const { frame, motion } = simulate(hz);
    const widths = Array.from(
      { length: hz * 2 },
      (_, i) => frame(1.5 - 1.5 * Math.cos((8 * Math.PI * i) / hz)).width,
    ).slice(hz);
    expect(Math.max(...widths) - Math.min(...widths)).toBeLessThan(12);
    expect(Math.min(...widths)).toBeGreaterThan(pitch);
    motion.release();
    for (let i = 0; i < hz; i++) frame(0, false);
    expect(frame(0, false).width).toBeCloseTo(pitch, 1);
    frame(2);
    motion.reset(2);
    expect(frame(2, false).width).toBe(pitch);
  });
});
