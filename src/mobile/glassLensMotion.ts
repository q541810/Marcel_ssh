import { clamp, smoothstep, softLimit, springStep } from '@/lib/motion';

// 位置直接跟手。拖动时独立估算拉伸量和方向，只有松手或点按落位时才把收缩转成回弹。
// p 以页签宽度为单位，v 为每毫秒的变化量。
export function createLensMotion(lens: HTMLElement, initial: number, last: number) {
  const path = lens.querySelector('path')!;
  const shine = lens.querySelector('radialGradient')!;
  const tail = { p: initial, v: 0 };
  const squash = { p: 0, v: 0 };
  let previous = initial;
  let load = 0;
  let extension = 0;
  let heading = 0;
  let transfer = 0;
  let speed = 0;
  let velocity = 0;
  let reversing = 0;
  let sliding = false;

  function reset(x: number) {
    previous = tail.p = x;
    tail.v = squash.p = squash.v = 0;
    heading = transfer = extension = load = 0;
    speed = velocity = reversing = 0;
    sliding = false;
  }

  function follow(x: number, dt: number) {
    // 同一时间窗内，路程明显大于净位移时，手指在来回扫动。越频繁折返，
    // 越靠近由平均速率决定的稳定轮廓。单次快拖仍保留明显的拉伸和拖尾。
    const v = (x - previous) / dt;
    // 短暂换向保留速度历史，停住时更快忘记刚才的来回滑动。
    const mix = 1 - Math.exp(-dt / (Math.abs(v) < 0.0002 ? 70 : 215));
    speed += (Math.abs(v) - speed) * mix;
    velocity += (v - velocity) * mix;
    reversing = smoothstep((speed - Math.abs(velocity)) / 0.0024);
    const fast = softLimit(Math.max(0, Math.abs(v) - 0.00055) * 110, 1);
    const steady = 0.42 * softLimit(Math.max(0, speed - 0.00055) * 300, 1);
    const stretch = fast + (steady - fast) * reversing;
    const response = stretch > load ? 40 : 155;
    load += (stretch - load) * (1 - Math.exp(-dt / response));
    // 拖尾随走过的距离换边。极快横扫时限制换边速率，短暂停顿保持当前朝向。
    // heading 从 -1 连续经过 0 到 +1，两端换手时不重置弹簧，也不向回弹施力。
    const rate = softLimit(Math.abs(v) * 2.05, 0.0165);
    heading += (Math.sign(v) - heading) * (1 - Math.exp(-dt * rate));
    const weight = smoothstep(load / 0.4);
    extension = weight * heading * 0.87;
    // 反向初段把运动主要分给新前缘。后缘先留在原处，随后逐渐追上。
    transfer = weight * (1 - heading * heading);
    springStep(squash, 0, 0.18, 1, dt);
  }

  function advance(x: number, dt: number, dragging: boolean) {
    if (!dt) return false;
    if (dragging) {
      sliding = true;
      follow(x, dt);
      previous = tail.p = x;
      tail.v = 0;
      return load < 0.002 && Math.abs(extension) < 0.002 && Math.abs(squash.p) < 0.002;
    }
    // 回弹途中重新抓住时，先前的扫动只保留最近一小段。
    if (sliding) {
      const fade = Math.exp(-dt / 70);
      speed *= fade;
      velocity *= fade;
    }
    let t = 0;
    while (t < dt) {
      const step = Math.min(4, dt - t);
      t += step;
      const head = previous + ((x - previous) * t) / dt;
      const before = load;
      if (sliding) {
        // 手指离开后只释放已有的形变，吸附时的位置修正不再给形状施力。
        const decay = Math.exp(-step / 43);
        load *= decay;
        extension *= decay;
        transfer *= decay;
        tail.p = head;
      } else {
        springStep(tail, head, 0.33, 0.77, step);
        extension = softLimit((head - tail.p) * 2.15, 1);
        load = Math.abs(extension);
      }
      const closing = Math.max(0, before - load);
      squash.v = clamp(squash.v + closing * (sliding ? 0.045 : 0.034), -0.04, 0.04);
      springStep(squash, 0, 0.263, sliding ? 0.4 : 0.43, step);
    }
    previous = x;
    return (
      Math.abs(tail.p - x) < 0.001 &&
      Math.abs(tail.v) < 0.00004 &&
      load < 0.003 &&
      Math.abs(squash.p) < 0.003 &&
      Math.abs(squash.v) < 0.00008
    );
  }

  function release() {
    // 即使在目标上停住后才松手，也保留指腹卸力的回弹。跨页点按由尾部的追赶驱动。
    squash.v = 0.022 * (1 - load);
  }

  function draw(
    x: number,
    pitch: number,
    height: number,
    left: number,
    down: number,
    offset: number,
  ) {
    const squeeze = softLimit(squash.p, 0.9);
    const held = clamp(down, 0, 1);
    const tall = clamp((1 + 0.29 * down) * (1 - 0.274 * load) + 0.5 * squeeze, 0.72, 1.43);
    const width =
      pitch * clamp(1 + 0.12 * down + 0.66 * load + 0.118 * transfer - 0.53 * squeeze, 0.706, 1.79);
    const lift = clamp(2.9 * down + 1.3 * load + 1.6 * squeeze, -1, 4);
    const h = height / 2;
    const center = pitch / 2;
    const bound = clamp(x, 0, last);
    const pull = softLimit(x - bound, 0.112);
    const anchor = bound + pull;

    // 保留一个凸轮廓。上下切线连续，两端各一段圆肩，任何阶段都不在中间增加控制点。
    // 前后缘分配不同的伸长量。靠近屏幕边缘时让外侧先停下，余量由内侧吸收。
    const bias = pitch * 0.155 * extension;
    const a = clamp(
      center - width / 2 - bias,
      -anchor * pitch - left - 11,
      (last + 1 - anchor) * pitch + left + 11 - width,
    );
    const b = a + width;
    const half = (b - a) / 2;
    const radius = h * tall;
    const shoulder = (sliding ? 0.19 : 0.12) * extension;
    const leftRadius = Math.min(half, radius * (1 + 0.4 * load + shoulder));
    const rightRadius = Math.min(half, radius * (1 + 0.4 * load - shoulder));
    const k = 0.552285 + 0.13 * held + 0.048 * load;
    const top = a + leftRadius,
      end = b - rightRadius;
    const xy = (px: number, py: number) => px.toFixed(2) + ' ' + py.toFixed(2);
    const arc = (x1: number, y1: number, x2: number, y2: number, x3: number, y3: number) =>
      'C' + xy(x1, y1) + ' ' + xy(x2, y2) + ' ' + xy(x3, y3);
    const d =
      'M' +
      xy(a, h) +
      arc(a, h * (1 - k), top - k * leftRadius, 0, top, 0) +
      'L' +
      xy(end, 0) +
      arc(end + k * rightRadius, 0, b, h * (1 - k), b, h) +
      arc(b, h * (1 + k), end + k * rightRadius, height, end, height) +
      'L' +
      xy(top, height) +
      arc(top - k * leftRadius, height, a, h * (1 + k), a, h) +
      'Z';
    path.setAttribute('d', d);
    shine.setAttribute(
      'cx',
      clamp(
        0.31 + (0.34 * x) / last + (0.25 - 0.1 * reversing) * extension + 0.2 * offset,
        0.1,
        0.9,
      ).toFixed(3),
    );
    const pressure = clamp(down + load + Math.abs(squeeze), 0, 1);
    lens.style.setProperty('--pressed', pressure.toFixed(3));
    lens.style.transform =
      'translate3d(' +
      (left + anchor * pitch).toFixed(2) +
      'px,' +
      (-lift).toFixed(2) +
      'px,0) scaleY(' +
      tall.toFixed(4) +
      ')';
    // 外框轻微让位，页签中心和实际触控范围保持不变。
    const edge = clamp((bound - last / 2) / (last / 2), -1, 1);
    // 连续横扫时减少外围和图标的联动，让视觉重心留在手指下方。
    const emphasis = 1 - 0.85 * reversing;
    const follow = (pitch * pull * 0.56 + held * edge * 2.4 + extension * 1.9) * emphasis;
    const stretch = 1 + Math.abs(pull) * 0.16 + 0.011 * held + load * 0.006;
    const thickness = 1 + 0.042 * held - 0.05 * load + 0.048 * squeeze;
    const rim =
      'translate3d(' +
      follow.toFixed(2) +
      'px,' +
      (-1.5 * held).toFixed(2) +
      'px,0) scale(' +
      stretch.toFixed(4) +
      ',' +
      thickness.toFixed(4) +
      ')';
    return { load, anchor, rim, emphasis };
  }
  return { advance, reset, release, draw };
}
